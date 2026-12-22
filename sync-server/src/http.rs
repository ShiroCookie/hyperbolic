//! Verbindungen annehmen. Alles hat eine Grenze: Anzahl, Dauer und Größe. So kann niemand
//! ohne Schlüssel den Server mit offenen oder tröpfelnden Verbindungen blockieren.

use crate::app::{App, Head, Reply, Side};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, header, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::convert::Infallible;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Gleichzeitige Verbindungen je Port
const CONNECTIONS: usize = 128;
/// Für die Kopfzeilen
const HEADER_TIME: Duration = Duration::from_secs(10);
/// Für eine Verbindung insgesamt, auch über eine langsame Mobilfunkleitung
const TOTAL_TIME: Duration = Duration::from_secs(60);
/// Pause vor der Antwort auf einen falschen Schlüssel. Belegt keinen Thread.
const WRONG_KEY: Duration = Duration::from_secs(1);

/// Verbindung, die alles Ausgehende verschluckt, bis `open` gesetzt ist. So bleibt der Server im
/// stillen Betrieb auch bei kaputten Anfragen stumm, die hyper selbst beantworten würde.
struct Quiet {
    stream: TcpStream,
    open: Arc<AtomicBool>,
}

impl AsyncRead for Quiet {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context, buf: &mut ReadBuf) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Quiet {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context, buf: &[u8]) -> Poll<io::Result<usize>> {
        if self.open.load(Ordering::Relaxed) { Pin::new(&mut self.stream).poll_write(cx, buf) } else { Poll::Ready(Ok(buf.len())) }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

/// `silent`: ohne gültigen Schlüssel kommt gar keine Antwort
pub async fn serve(listener: TcpListener, app: Arc<App>, side: Side, silent: bool) {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let Ok(slot) = slots.clone().acquire_owned().await else { return };
        let (stream, peer) = match listener.accept().await {
            Ok(c) => c,
            Err(_) => {
                // Zum Beispiel keine freien Dateinummern: kurz warten statt im Kreis zu laufen
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let app = app.clone();
        tokio::spawn(async move {
            let open = Arc::new(AtomicBool::new(!silent));
            let stream = Quiet { stream, open: open.clone() };
            let service = service_fn(move |req| answer(app.clone(), side, peer.ip(), open.clone(), req));
            let conn = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADER_TIME).keep_alive(false).max_buf_size(32 << 10).serve_connection(TokioIo::new(stream), service);
            let _ = tokio::time::timeout(TOTAL_TIME, conn).await;
            drop(slot);
        });
    }
}

async fn answer(app: Arc<App>, side: Side, ip: IpAddr, open: Arc<AtomicBool>, req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let (parts, body) = req.into_parts();
    let head = Head {
        method: parts.method,
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        bearer: parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()?.strip_prefix("Bearer ")).unwrap_or_default().to_string(),
        ip,
    };
    // Ohne gültigen Schlüssel wird der Inhalt gar nicht erst gelesen
    let limit = app.body_limit(side, &head);
    if limit > 0 {
        open.store(true, Ordering::Relaxed);
    }
    let body = if limit == 0 {
        Bytes::new()
    } else {
        match Limited::new(body, limit).collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) if e.is::<http_body_util::LengthLimitError>() => return Ok(respond(Reply::error(413, "Anfrage zu groß"))),
            Err(_) => return Ok(respond(Reply::error(400, "Anfrage unvollständig"))),
        }
    };
    let reply = tokio::task::spawn_blocking(move || app.handle(side, &head, &body)).await.unwrap_or_else(|_| Reply::error(500, "Interner Fehler"));
    if reply.status == 401 {
        tokio::time::sleep(WRONG_KEY).await;
    }
    Ok(respond(reply))
}

fn respond(r: Reply) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(r.status)
        .header(header::CONTENT_TYPE, if r.html { "text/html; charset=utf-8" } else { "application/json" })
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer");
    if r.html {
        b = b
            .header(header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'")
            .header("X-Robots-Tag", "noindex");
    }
    b.body(Full::new(r.body.into())).expect("feste Kopfzeilen")
}

//! Verbindungen annehmen. Alles hat eine Grenze: Anzahl, Dauer und Größe. So kann niemand
//! ohne Schlüssel den Server mit offenen oder tröpfelnden Verbindungen blockieren.

use crate::app::{App, HTML, Head, Reply, Side};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::{Request, Response, header, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::convert::Infallible;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Gleichzeitige Verbindungen je Port
const CONNECTIONS: usize = 128;
/// Davon je fremder Adresse, damit nicht eine allein alle belegt
const PER_ADDRESS: usize = 16;
/// Für die Kopfzeilen
const HEADER_TIME: Duration = Duration::from_secs(5);
/// Für eine Verbindung insgesamt, auch über eine langsame Mobilfunkleitung
const TOTAL_TIME: Duration = Duration::from_secs(60);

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

/// Offene Verbindungen je Adresse. Im eigenen Netz ohne Grenze: Hinter einem Reverse-Proxy kommt alles von einer.
#[derive(Clone, Default)]
struct Guests(Arc<Mutex<HashMap<IpAddr, usize>>>);

struct Guest(Guests, IpAddr);

impl Guests {
    fn enter(&self, ip: IpAddr) -> Option<Guest> {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = open.entry(ip).or_default();
        if *n >= PER_ADDRESS && !own_network(ip) {
            return None;
        }
        *n += 1;
        Some(Guest(self.clone(), ip))
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let mut open = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = open.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.1);
            }
        }
    }
}

fn own_network(ip: IpAddr) -> bool {
    match ip {
        // 100.64.0.0/10: Tailscale und ähnliche
        IpAddr::V4(a) => a.is_private() || a.is_loopback() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

/// `silent`: ohne gültigen Schlüssel kommt gar keine Antwort
pub async fn serve(listener: TcpListener, app: Arc<App>, side: Side, silent: bool) {
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let guests = Guests::default();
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
        let Some(guest) = guests.enter(peer.ip()) else { continue };
        let app = app.clone();
        tokio::spawn(async move {
            let open = Arc::new(AtomicBool::new(!silent));
            let stream = Quiet { stream, open: open.clone() };
            let service = service_fn(move |req| answer(app.clone(), side, peer.ip(), open.clone(), req));
            let conn = hyper::server::conn::http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(HEADER_TIME).keep_alive(false).max_buf_size(32 << 10).serve_connection(TokioIo::new(stream), service);
            let _ = tokio::time::timeout(TOTAL_TIME, conn).await;
            drop((slot, guest));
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
        json: parts.headers.get(header::CONTENT_TYPE).is_some_and(|v| v.as_bytes().starts_with(b"application/json")),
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
    Ok(respond(reply))
}

fn respond(r: Reply) -> Response<Full<Bytes>> {
    let mut b = Response::builder()
        .status(r.status)
        .header(header::CONTENT_TYPE, r.kind)
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header("Cross-Origin-Resource-Policy", "same-origin");
    if r.kind == HTML {
        b = b
            .header(header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; script-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'")
            .header("Cross-Origin-Opener-Policy", "same-origin")
            .header("X-Robots-Tag", "noindex");
    }
    b.body(Full::new(r.body.into())).expect("feste Kopfzeilen")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_address_cannot_take_all_connections() {
        let (g, far, near) = (Guests::default(), IpAddr::from([203, 0, 113, 5]), IpAddr::from([172, 18, 0, 1]));
        let mut open: Vec<_> = (0..PER_ADDRESS).map(|_| g.enter(far).unwrap()).collect();
        assert!(g.enter(far).is_none() && g.enter([203, 0, 113, 6].into()).is_some());
        assert!((0..CONNECTIONS).map(|_| g.enter(near)).collect::<Vec<_>>().iter().all(Option::is_some), "Reverse-Proxy");
        open.pop();
        assert!(g.enter(far).is_some());
        drop(open);
        assert!(g.0.lock().unwrap().is_empty());
        assert!(own_network([100, 100, 1, 1].into()) && !own_network([100, 200, 1, 1].into()));
    }
}

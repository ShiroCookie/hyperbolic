FROM rust:1-alpine AS build
RUN apk add --no-cache build-base cmake perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY vendor ./vendor
RUN cargo build --release --locked && chmod 555 target/release/hyperbolic-player

FROM alpine:latest
# yt-dlp braucht für YouTube eine JavaScript-Laufzeit. Deno ist dabei etwa viermal so schnell wie QuickJS,
# das kleine QuickJS springt ein, falls Deno scheitert (zum Beispiel am Speicher)
RUN apk add --no-cache ca-certificates python3 deno quickjs \
 && python3 -m venv /opt/yt-dlp && /opt/yt-dlp/bin/pip install --no-cache-dir "yt-dlp[default]" \
 && ln -s /opt/yt-dlp/bin/yt-dlp /usr/local/bin/yt-dlp && yt-dlp --version > /yt-dlp-version
RUN mkdir /data && chown 1000:1000 /data
COPY --from=build /src/target/release/hyperbolic-player /
USER 1000:1000
ARG BUILD=""
ENV BUILD=$BUILD HOME=/tmp XDG_CACHE_HOME=/tmp
EXPOSE 8082
# Kein HEALTHCHECK: Docker gibt jedem geprüften Prozess Passwort und Schlüssel mit, und yt-dlp läuft als derselbe Benutzer
ENTRYPOINT ["/hyperbolic-player"]

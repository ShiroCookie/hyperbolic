FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && mkdir /data && chmod 555 target/release/hyperbolic-sync

# Nur das eine Programm, sonst nichts
FROM scratch
# Das Programm gehört root und ist nicht änderbar, nur der Datenordner gehört dem Benutzer
COPY --from=build /src/target/release/hyperbolic-sync /
COPY --from=build --chown=1000:1000 /data /data
USER 1000:1000
ARG BUILD=""
ENV DATA_DIR=/data BUILD=$BUILD
VOLUME /data
EXPOSE 8080 8081
HEALTHCHECK --interval=60s --timeout=5s CMD ["/hyperbolic-sync", "--health"]
ENTRYPOINT ["/hyperbolic-sync"]

FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked && mkdir -p /out/data && cp target/release/hyperbolic-sync /out/

# Nur das eine Programm, sonst nichts
FROM scratch
COPY --from=build --chown=1000:1000 /out/ /
USER 1000:1000
ENV DATA_DIR=/data
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=60s --timeout=5s CMD ["/hyperbolic-sync", "--health"]
ENTRYPOINT ["/hyperbolic-sync"]

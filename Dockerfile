# Deck server image.
#
# Build:  docker build -t deck .
# Run:    docker compose --env-file deck.env up -d --build   (see compose.yaml)

FROM rust:1.100 AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --bin deck

FROM debian:bookworm-slim
RUN adduser --disabled-password --gecos "" deck
WORKDIR /app
RUN mkdir -p /app/.deck/state && chown -R deck:deck /app
COPY --from=builder /build/target/release/deck /usr/local/bin/deck
USER deck
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/deck", "serve"]

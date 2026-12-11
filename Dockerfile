# Deck server image.
#
# Build:  docker build -t deck .
# Run:    docker compose --env-file deck.env up -d --build   (see compose.yaml)

FROM node:26-alpine AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1.100 AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --bin deck

FROM debian:bookworm-slim
RUN adduser --disabled-password --gecos "" deck
WORKDIR /app
# The server serves the built web UI from <cwd>/web/dist (DECK_WEB_DIST);
# without it the API silently degrades to API-only mode.
COPY --from=web /web/dist ./web/dist
COPY --from=builder /build/target/release/deck /usr/local/bin/deck
RUN mkdir -p /app/.deck/state && chown -R deck:deck /app
USER deck
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/deck", "serve"]

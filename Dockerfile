# Weboberfläche bauen (Node nur in dieser Stage, nicht im fertigen Image)
FROM node:22-bookworm-slim AS ui
WORKDIR /ui
COPY ui/package.json ui/package-lock.json ./
RUN npm ci
COPY ui/ ./
RUN npm run build

FROM rust:1-bookworm AS build
WORKDIR /src

# Abhängigkeiten separat bauen (Layer-Cache)
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main() {}" > src/main.rs && cargo build --release && rm -rf src

COPY VERSION ./
COPY migrations ./migrations
COPY src ./src
# Die gebaute UI wird per rust-embed ins Binary übernommen
COPY --from=ui /ui/dist ./ui/dist
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 ausfallnix
COPY --from=build /src/target/release/ausfallnix /usr/local/bin/ausfallnix
USER ausfallnix
EXPOSE 8080
ENV RUST_LOG=info,sqlx=warn
CMD ["ausfallnix"]

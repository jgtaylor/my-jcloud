# syntax=docker/dockerfile:1

# --- Stage 1: Build Rust Binary ---
FROM docker.io/library/rust:1.99-slim-trixie AS builder

WORKDIR /app

# Install build dependencies for OpenSSL/SQLite if needed
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src templates static migrations && \
    echo "fn main() {}" > src/main.rs && \
    cargo build --release && \
    rm -rf src

# Copy actual source, embedded templates, static assets, and SQLite migrations
COPY src ./src
COPY templates ./templates
COPY static ./static
COPY migrations ./migrations

# Touch main.rs so Cargo rebuilds the application crate
RUN touch src/main.rs && cargo build --release

# --- Stage 2: Minimal Runtime Image ---
FROM docker.io/library/debian:trixie-slim

# Install rsync (required for ssh_rsync subprocess), ca-certificates, and zstd/sqlite3 CLI utilities
RUN apt-get update && apt-get install -y --no-install-recommends \
    rsync \
    ca-certificates \
    sqlite3 \
    zstd \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user (UID/GID 1000) for rootless Podman compatibility
RUN groupadd -g 1000 jcloud && \
    useradd -u 1000 -g 1000 -d /data -s /usr/sbin/nologin jcloud && \
    mkdir -p /data /config && \
    chown -R 1000:1000 /data /config

COPY --from=builder /app/target/release/my-jcloud /usr/local/bin/my-jcloud

USER 1000:1000
WORKDIR /data

ENV MYJCLOUD_SERVER__BIND_ADDRESS=0.0.0.0
ENV MYJCLOUD_SERVER__PORT=8080
ENV MYJCLOUD_SERVER__DATA_DIR=/data

EXPOSE 8080 2222

ENTRYPOINT ["/usr/local/bin/my-jcloud"]
CMD ["--config", "/config/config.toml"]


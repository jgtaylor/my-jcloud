# syntax=docker/dockerfile:1

# --- Stage 1: Build Rust Binary ---
FROM docker.io/library/rust:1.99-slim-trixie AS builder

WORKDIR /app

# Install build dependencies for the C parts of the dependency tree
# (ring/sqlite/zstd via cc). No OpenSSL: the build is TLS-free — russh uses
# ring, sqlite3 links its bundled amalgamation, and `ldd` on the finished
# binary shows no libssl/libcrypto (verified 2026-12-19).
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation (stub sources; real sources land below).
# The workspace root has a lib and a bin target, and the jcloud-media member
# crate has a lib target; all three stubs must exist for `cargo build` to run.
COPY Cargo.toml Cargo.lock ./
COPY crates/jcloud-media/Cargo.toml ./crates/jcloud-media/Cargo.toml
RUN mkdir -p src templates migrations crates/jcloud-media/src && \
    echo "fn main() {}" > src/main.rs && \
    touch src/lib.rs crates/jcloud-media/src/lib.rs && \
    cargo build --release --locked && \
    rm -rf src crates/jcloud-media/src

# Copy actual source, embedded templates, SQLite migrations, and workspace
# member crates
COPY src ./src
COPY crates ./crates
COPY templates ./templates
COPY migrations ./migrations

# Rebuild the workspace. `COPY` preserves source mtimes, which can be older
# than the cached dependency build, so touch every .rs file to force cargo to
# treat them as changed.
RUN find src crates -name '*.rs' -exec touch {} + && cargo build --release --locked

# --- Stage 2: Minimal Runtime Image ---
FROM docker.io/library/debian:trixie-slim

# Install rsync (required for the ssh_rsync `rsync --server` subprocess),
# ca-certificates, and the sqlite3/zstd CLI utilities for administration.
# bash is needed for the compose healthcheck's /dev/tcp probe — /bin/sh
# in debian-slim is dash, which has no /dev/tcp.
RUN apt-get update && apt-get install -y --no-install-recommends \
    rsync \
    ca-certificates \
    sqlite3 \
    zstd \
    bash \
    && rm -rf /var/lib/apt/lists/*

# Create non-root user (UID/GID 1000) for rootless Podman compatibility
RUN groupadd -g 1000 jcloud && \
    useradd -u 1000 -g 1000 -d /data -s /usr/sbin/nologin jcloud && \
    mkdir -p /data /config && \
    chown -R 1000:1000 /data /config

COPY --from=builder /app/target/release/my-jcloud /usr/local/bin/my-jcloud
COPY healthcheck.sh /usr/local/bin/healthcheck.sh
RUN chmod +x /usr/local/bin/healthcheck.sh

USER 1000:1000
WORKDIR /data

ENV MYJCLOUD_SERVER__BIND_ADDRESS=0.0.0.0
ENV MYJCLOUD_SERVER__PORT=8080
ENV MYJCLOUD_SERVER__DATA_DIR=/data

EXPOSE 8080 2222

# /config/config.toml is optional: the binary auto-detects it when mounted
# (see docs/CONFIG_AND_PODMAN.md), falls back to built-in defaults otherwise,
# and MYJCLOUD_* env vars override everything. Pass `--config <path>` as a
# command argument to use a non-default location.
ENTRYPOINT ["/usr/local/bin/my-jcloud"]


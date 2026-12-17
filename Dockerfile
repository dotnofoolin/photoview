# syntax=docker/dockerfile:1
# Debian trixie: its libheif (1.19) is new enough for HEIC support.

# ---- build ----
FROM rust:1-slim-trixie AS build
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libheif-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src

# Build dependencies first so they're cached across source-only changes.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs \
 && cargo build --release --locked \
 && rm -rf src

COPY src src
COPY templates templates
COPY static static
RUN touch src/main.rs && cargo build --release --locked

# ---- runtime ----
FROM debian:trixie-slim
# libheif plus its HEVC decoder plugin (HEIC files are HEVC-encoded).
RUN apt-get update \
 && apt-get install -y --no-install-recommends libheif1 libheif-plugin-libde265 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 65532 --no-create-home photoview \
 && mkdir /cache && chown photoview /cache
COPY --from=build /src/target/release/photoview /usr/local/bin/photoview

ENV PHOTOVIEW_ROOT=/photos \
    PHOTOVIEW_CACHE=/cache \
    PHOTOVIEW_BIND=0.0.0.0:3000
VOLUME ["/cache"]
EXPOSE 3000
USER photoview
ENTRYPOINT ["/usr/local/bin/photoview"]

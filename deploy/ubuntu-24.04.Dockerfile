# Builds a photoview binary for Ubuntu 24.04 (glibc 2.39, libheif 1.17).
# Used by deploy/build-ubuntu.sh; the output is just the binary.

FROM ubuntu:24.04 AS build
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl build-essential pkg-config libheif-dev \
      zlib1g-dev `# libheif.pc requires zlib, but libheif-dev does not pull it in` \
 && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain 1.86.0
ENV PATH=/root/.cargo/bin:$PATH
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

FROM scratch
COPY --from=build /src/target/release/photoview /photoview

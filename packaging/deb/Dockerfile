# Where build.sh compiles the .deb: Ubuntu 22.04 has the oldest glibc (2.35) of
# the systems that ship WebKitGTK 4.1, so what is linked here starts on all of them.
# nasm: without it the video code compiles all the same, but as plain C, several times slower.
# The compiler is the one rust-toolchain.toml pins; the build passes both versions in.
FROM ubuntu:22.04
ARG RUST_VERSION
ARG TAURI_CLI_VERSION
ARG CARGO_BUILD_JOBS
ENV DEBIAN_FRONTEND=noninteractive RUSTUP_HOME=/opt/rustup CARGO_HOME=/opt/cargo PATH=/opt/cargo/bin:/usr/bin:/bin
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential ca-certificates clang cmake curl file git libclang-dev nasm pkg-config \
      libasound2-dev libayatana-appindicator3-dev libdbus-1-dev libgtk-3-dev \
      libjavascriptcoregtk-4.1-dev librsvg2-dev libsoup-3.0-dev libwebkit2gtk-4.1-dev \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain "$RUST_VERSION"
RUN cargo install --locked tauri-cli --version "$TAURI_CLI_VERSION" && rm -rf "$CARGO_HOME/registry" \
    && chmod -R a+rX /opt

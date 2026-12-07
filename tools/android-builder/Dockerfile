# Axon 移动端 Android 双架构构建镜像（Linux x86_64）。
# 通过容器隔离 JDK / Android SDK / NDK / Rust Android Target，避免污染开发机本机环境。
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive

# 国内直连 deb.debian.org 拉索引与包很慢；改用清华镜像（纯 http 直出，不像腾讯镜像会 302 跳到 https，
# 而 bookworm-slim 未装 ca-certificates，https 一定证书校验失败）
RUN sed -i 's|http://deb.debian.org|http://mirrors.tuna.tsinghua.edu.cn|g' /etc/apt/sources.list.d/debian.sources

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    git \
    unzip \
    xz-utils \
    build-essential \
    pkg-config \
    clang \
    cmake \
    ninja-build \
    nasm \
    perl \
    python3 \
    libssl-dev \
    openjdk-17-jdk-headless \
    && rm -rf /var/lib/apt/lists/*

# 与工作区及 CI 对齐的 Node.js LTS（仅用于前端脚本与工具兼容性）
ARG NODE_VERSION=22.22.1
RUN curl -fsSL "https://mirrors.tuna.tsinghua.edu.cn/nodejs-release/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" -o /tmp/node.tar.xz \
    && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 \
    && rm -f /tmp/node.tar.xz

# Java 与 Android SDK / NDK 环境
ENV JAVA_HOME=/usr/lib/jvm/java-17-openjdk-amd64
ENV ANDROID_HOME=/opt/android-sdk
ENV ANDROID_SDK_ROOT=/opt/android-sdk
ENV ANDROID_NDK_VERSION=27.2.12479018
ENV NDK_HOME=/opt/android-sdk/ndk/27.2.12479018
ENV PATH="${ANDROID_HOME}/cmdline-tools/latest/bin:${ANDROID_HOME}/platform-tools:/usr/local/cargo/bin:${PATH}"

# dl.google.com 在部分网络不可达，统一走腾讯镜像；SDK_TEST_BASE_URL 同时改写 sdkmanager 的仓库根
ENV SDK_TEST_BASE_URL=https://mirrors.cloud.tencent.com/AndroidSDK/
ARG ANDROID_CMDLINE_URL=https://mirrors.cloud.tencent.com/AndroidSDK/commandlinetools-linux-13114758_latest.zip
RUN mkdir -p "${ANDROID_HOME}/cmdline-tools" \
    && curl -fsSL "${ANDROID_CMDLINE_URL}" -o /tmp/cmdline-tools.zip \
    && unzip -q /tmp/cmdline-tools.zip -d /tmp/ct-extract \
    && mv /tmp/ct-extract/cmdline-tools "${ANDROID_HOME}/cmdline-tools/latest" \
    && rm -rf /tmp/cmdline-tools.zip /tmp/ct-extract \
    && yes | sdkmanager --sdk_root="${ANDROID_HOME}" --licenses >/dev/null \
    && sdkmanager --sdk_root="${ANDROID_HOME}" \
        "platform-tools" \
        "platforms;android-35" \
        "platforms;android-36" \
        "build-tools;35.0.0" \
        "build-tools;36.0.0" \
        "ndk;${ANDROID_NDK_VERSION}"

# 与工作区 rust-toolchain.toml 严格对齐的 Rust 工具链与 Android 双目标
ENV RUSTUP_HOME=/usr/local/rustup
ENV CARGO_HOME=/usr/local/cargo
ARG RUST_TOOLCHAIN=1.98.1
RUN mkdir -p "${CARGO_HOME}" \
    && printf '%s\n' '[source.crates-io]' 'replace-with = "tuna"' '' '[source.tuna]' 'registry = "sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/"' > "${CARGO_HOME}/config.toml" \
    && curl -fsSL https://mirrors.ustc.edu.cn/rust-static/rustup/dist/x86_64-unknown-linux-gnu/rustup-init -o /tmp/rustup-init \
    && chmod +x /tmp/rustup-init \
    && RUSTUP_DIST_SERVER=https://mirrors.ustc.edu.cn/rust-static /tmp/rustup-init -y --no-modify-path --profile minimal --default-toolchain "${RUST_TOOLCHAIN}" \
    && rm -f /tmp/rustup-init \
    && rustup component add rustfmt clippy \
    && rustup target add aarch64-linux-android x86_64-linux-android \
    && cargo install tauri-cli --version "^2" --locked

WORKDIR /workspace

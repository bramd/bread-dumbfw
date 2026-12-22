# Build and test environment for the dumb firmware: C and Rust cross toolchains, QEMU and
# armhf Debian packages for BRLTTY in the test VM.
FROM debian:trixie@sha256:db311a288aef4e4e0a3c2c1de9a948150774c7a16ac449fc117c899faff8902c
ENV DEBIAN_FRONTEND=noninteractive
RUN dpkg --add-architecture armhf \
 && sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
    ca-certificates curl xz-utils bzip2 lzop jq python3 gcc libc6-dev make bc bison flex \
    libssl-dev cpio file kmod dpkg-dev \
    gcc-arm-linux-gnueabihf binutils-arm-linux-gnueabihf libc6-dev-armhf-cross \
    qemu-system-arm dosfstools e2fsprogs mtools \
    rustc cargo rust-clippy libstd-rust-dev:armhf \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src/dumbfw

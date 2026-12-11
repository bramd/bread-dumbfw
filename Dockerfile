# Build and test environment for the dumb firmware: C and Rust cross toolchains, QEMU and
# armhf Debian packages for BRLTTY in the test VM.
FROM debian:trixie@sha256:9c6e381421d0f48d1b8133e573f33c185ee16cbf505eda9c4a8a4791b25ea8a6
ENV DEBIAN_FRONTEND=noninteractive
RUN dpkg --add-architecture armhf \
 && sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
    ca-certificates curl xz-utils bzip2 lzop jq python3 gcc libc6-dev make bc bison flex \
    libssl-dev cpio file kmod dpkg-dev \
    gcc-arm-linux-gnueabihf binutils-arm-linux-gnueabihf libc6-dev-armhf-cross \
    qemu-system-arm dosfstools e2fsprogs mtools \
    rustc cargo libstd-rust-dev:armhf \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src/dumbfw

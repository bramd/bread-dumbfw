#!/bin/sh
# Extracts Debian's armhf BRLTTY, libbrlapi and their dependencies into $1 without
# running maintainer scripts. Only files later copied into the VM matter.
set -eu
DEST=$1
DEBS=$DEST.debs
[ -f "$DEST.done" ] && exit 0
rm -rf "$DEST" "$DEBS"
mkdir -p "$DEST" "$DEBS"
apt-get update >/dev/null
pkgs=$(apt-cache depends --recurse --no-recommends --no-suggests --no-conflicts \
    --no-breaks --no-replaces --no-enhances brltty:armhf libbrlapi-dev:armhf libc6:armhf busybox-static:armhf \
    | grep -E '^[a-z0-9]' | grep ':armhf$' | sort -u)
cd "$DEBS"
apt-get download $pkgs >/dev/null
for deb in ./*.deb; do dpkg-deb -x "$deb" "$DEST"; done
touch "$DEST.done"

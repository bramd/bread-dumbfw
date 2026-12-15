# Sourced by the build scripts.

# fix_hci_uart LINUX: when Bluetooth goes off, this kernel may cancel work that was about to
# send, and then never sends again: the next time on fails after 2 s.
fix_hci_uart() {
    f=$1/drivers/bluetooth/hci_ldisc.c
    grep -q 'dumbfw' "$f" ||
        sed -i '/^static int hci_uart_close/,/^}/s|^\tcancel_work_sync(&hu->write_work);|&\n\tclear_bit(HCI_UART_SENDING, \&hu->tx_state); /* dumbfw */|' "$f"
    [ "$(grep -c dumbfw "$f")" = 1 ] || { echo "hci_uart patch did not apply" >&2; return 1; }
}

# A newer 6.6 than leaven's pin, for the stable fixes, Bluetooth's above all. From
# https://cdn.kernel.org/pub/linux/kernel/v6.x/sha256sums.asc.
LINUX_VERSION=6.6.164
LINUX_SHA256=ec336ffa3bea57563b6ef880f7b2c4fa34b1ecb3e99a0fa5c70e2f5091111aa9

# fetch_source NAME DIR [BUILD]: unpacks source NAME of
# third_party/leaven/sources.lock.json (SHA-256 checked) into DIR, and prints DIR. For
# another archive it does so again, and removes the build directory BUILD, as its objects
# would look newer than the new sources.
fetch_source() {
    lock=$LEAVEN/sources.lock.json
    url=$(jq -r ".sources.$1.url" "$lock")
    sha=$(jq -r ".sources.$1.sha256" "$lock")
    if [ "$1" = linux ]; then
        url=https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$LINUX_VERSION.tar.xz
        sha=$LINUX_SHA256
    fi
    archive=$WORK/downloads/${url##*/}
    if [ "$(cat "$2.unpacked" 2>/dev/null)" != "$sha" ]; then
        [ -z "${3:-}" ] || rm -rf "$3"
        mkdir -p "$WORK/downloads"
        [ -f "$archive" ] || curl -fsSL -o "$archive" "$url" >&2
        echo "$sha  $archive" | sha256sum -c --quiet - >&2
        rm -rf "$2" "$2.tmp"
        mkdir -p "$2.tmp"
        tar -xf "$archive" -C "$2.tmp" --strip-components=1
        mv "$2.tmp" "$2"
        echo "$sha" >"$2.unpacked"
    fi
    echo "$2"
}

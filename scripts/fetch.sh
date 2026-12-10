# Sourced by the build scripts.

# fix_hci_uart LINUX: when Bluetooth goes off, this kernel may cancel work that was about to
# send, and then never sends again: the next time on fails after 2 s.
fix_hci_uart() {
    f=$1/drivers/bluetooth/hci_ldisc.c
    grep -q 'dumbfw' "$f" ||
        sed -i '/^static int hci_uart_close/,/^}/s|^\tcancel_work_sync(&hu->write_work);|&\n\tclear_bit(HCI_UART_SENDING, \&hu->tx_state); /* dumbfw */|' "$f"
    [ "$(grep -c dumbfw "$f")" = 1 ] || { echo "hci_uart patch did not apply" >&2; return 1; }
}

# fetch_source NAME DIR: unpacks source NAME of
# third_party/leaven/sources.lock.json (SHA-256 checked) into DIR once, and prints DIR.
fetch_source() {
    lock=$LEAVEN/sources.lock.json
    url=$(jq -r ".sources.$1.url" "$lock")
    sha=$(jq -r ".sources.$1.sha256" "$lock")
    archive=$WORK/downloads/${url##*/}
    if [ ! -f "$2.unpacked" ]; then
        mkdir -p "$WORK/downloads"
        [ -f "$archive" ] || curl -fsSL -o "$archive" "$url" >&2
        echo "$sha  $archive" | sha256sum -c --quiet - >&2
        rm -rf "$2" "$2.tmp"
        mkdir -p "$2.tmp"
        tar -xf "$archive" -C "$2.tmp" --strip-components=1
        mv "$2.tmp" "$2"
        touch "$2.unpacked"
    fi
    echo "$2"
}

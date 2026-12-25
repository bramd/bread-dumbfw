# Sourced by the build scripts.

# fix_hci_uart LINUX: when Bluetooth goes off, this kernel may cancel work that was about to
# send, and then never sends again: the next time on fails after 2 s.
fix_hci_uart() {
    f=$1/drivers/bluetooth/hci_ldisc.c
    grep -q 'dumbfw' "$f" ||
        sed -i '/^static int hci_uart_close/,/^}/s|^\tcancel_work_sync(&hu->write_work);|&\n\tclear_bit(HCI_UART_SENDING, \&hu->tx_state); /* dumbfw */|' "$f"
    [ "$(grep -c dumbfw "$f")" = 1 ] || { echo "hci_uart patch did not apply" >&2; return 1; }
}

# download FILE URL: unless it is there. An interrupted one leaves no FILE.
download() {
    [ -f "$1" ] || { curl -fsSL -o "$1.part" "$2" && mv "$1.part" "$1"; }
}

# fetch_source NAME DIR [BUILD]: unpacks source NAME (SHA-256 checked) into DIR, and prints
# DIR. For another archive it does so again, and removes the build directory BUILD, as its
# objects would look newer than the new sources.
fetch_source() {
    case $1 in
    linux) # From https://cdn.kernel.org/pub/linux/kernel/v6.x/sha256sums.asc.
        url=https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.6.164.tar.xz
        sha=ec336ffa3bea57563b6ef880f7b2c4fa34b1ecb3e99a0fa5c70e2f5091111aa9 ;;
    uboot) # From https://lists.buildroot.org/pipermail/buildroot/2025-January/770299.html.
        url=https://sources.buildroot.net/uboot/u-boot-2025.01.tar.bz2
        sha=cdef7d507c93f1bbd9f015ea9bc21fa074268481405501945abc6f854d5b686f ;;
    esac
    archive=$WORK/downloads/${url##*/}
    if [ "$(cat "$2.unpacked" 2>/dev/null)" != "$sha" ]; then
        [ -z "${3:-}" ] || rm -rf "$3"
        mkdir -p "$WORK/downloads"
        download "$archive" "$url" >&2
        echo "$sha  $archive" | sha256sum -c --quiet - >&2
        rm -rf "$2" "$2.tmp"
        mkdir -p "$2.tmp"
        tar -xf "$archive" -C "$2.tmp" --strip-components=1
        mv "$2.tmp" "$2"
        echo "$sha" >"$2.unpacked"
    fi
    echo "$2"
}

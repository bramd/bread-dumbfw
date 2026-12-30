# Sourced by the build scripts.

# fix_hci_uart LINUX: when Bluetooth goes off, this kernel may cancel work that was about to
# send, and then never sends again: the next time on fails after 2 s.
fix_hci_uart() {
    f=$1/drivers/bluetooth/hci_ldisc.c
    grep -q 'dumbfw' "$f" ||
        sed -i '/^static int hci_uart_close/,/^}/s|^\tcancel_work_sync(&hu->write_work);|&\n\tclear_bit(HCI_UART_SENDING, \&hu->tx_state); /* dumbfw */|' "$f"
    [ "$(grep -c dumbfw "$f")" = 1 ] || { echo "hci_uart patch did not apply" >&2; return 1; }
}

# fix_hci_h5 LINUX: for the RTL8723DS the driver waits 100 ms for a reset, with a pin we don't
# give it, and 500 ms for the start. The chip is on by then and needs 132 ms, as measured.
# When Bluetooth goes off, unsent bytes can hold up closing the port for 30 s: dropped.
fix_hci_h5() {
    f=$1/drivers/bluetooth/hci_h5.c
    ! grep -q 'msleep(500)' "$f" ||
        sed -i '/^static void h5_btrtl_open/,/^}/{/^\tmsleep(100);$/d; s/^\tmsleep(500);$/\tmsleep(250);/}' "$f"
    [ "$(grep 'msleep(' "$f")" = "$(printf '\tmsleep(250);')" ] || { echo "hci_h5 patch did not apply" >&2; return 1; }
    f=$1/drivers/bluetooth/hci_serdev.c
    grep -q 'dumbfw' "$f" ||
        sed -i '/^void hci_uart_unregister_device/,/^}/s|^\t\tserdev_device_close(hu->serdev);|\t\tserdev_device_write_flush(hu->serdev), serdev_device_close(hu->serdev); /* dumbfw */|' "$f"
    [ "$(grep -c dumbfw "$f")" = 1 ] || { echo "hci_serdev patch did not apply" >&2; return 1; }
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
        url=https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.6.167.tar.xz
        sha=94a2885bbe3b5d7aa70936b3682bca0bb8d0012426d88a93bc517ab9cb431c29 ;;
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

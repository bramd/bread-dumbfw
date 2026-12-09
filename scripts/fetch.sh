# Sourced by the build scripts. fetch_source NAME DIR: unpacks source NAME of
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

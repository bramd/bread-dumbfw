#!/bin/sh
# Builds the container and runs a make target in it: scripts/docker.sh [test|device|all]
# Expects leaven next to this checkout (../leaven). Caches downloads and kernel builds in
# the dumbfw-work volume. Works from Linux, WSL and Git Bash.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
top=$(cd "$here/.." && pwd)
case "$(uname -s)" in
    MINGW*|MSYS*) here=$(cd "$here" && pwd -W); top=$(cd "$top" && pwd -W); export MSYS_NO_PATHCONV=1 ;;
esac
docker build -q -t dumbfw-build "$here" >/dev/null
exec docker run --rm -v "$top:/src" -v dumbfw-work:/work -w "/src/$(basename "$here")" dumbfw-build make "${@:-all}"

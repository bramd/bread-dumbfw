#!/bin/sh
# Builds the container and runs a make target in it: scripts/docker.sh [check|test|device|all]
# Uses Docker, or WSL's own wslc where there is no Docker; CONTAINER=... picks another.
# Caches downloads and kernel builds in the dumbfw-work volume. Works from Linux, WSL and Git Bash.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
case "$(uname -s)" in
    MINGW*|MSYS*) here=$(cd "$here" && pwd -W); export MSYS_NO_PATHCONV=1 ;;
esac
if ! command -v docker >/dev/null && command -v wslc >/dev/null; then
    container=${CONTAINER:-wslc}
else
    container=${CONTAINER:-docker}
fi
# The Dockerfile copies nothing from the checkout, so only it goes in.
$container build --progress quiet -t dumbfw-build - <"$here/Dockerfile" >/dev/null
# Each checkout has its own Cargo target folder: Cargo goes by file dates, and would take
# the program of another checkout for up to date.
checkout=$(printf %s "$here" | cksum | cut -d ' ' -f 1)
# One build or VM test run at a time, as they share files in the volume. check does not.
run='exec make "$@"'
[ "$*" = check ] || run='exec 9>/work/lock; flock -n 9 || { echo "waiting for another build"; flock 9; }; '$run
exec $container run --rm -e "CHECKOUT=$checkout" -v "$here:/src" -v dumbfw-work:/work -w /src dumbfw-build sh -c "$run" sh "${@:-all}"

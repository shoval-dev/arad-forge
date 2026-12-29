#!/usr/bin/env bash
set -euo pipefail

exe="$(realpath "$1")/arad-forge"
test -x "$exe"
"$exe" --version

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export ARAD_SMOKE_EXE="$exe" ARAD_SMOKE_LOG="$scratch/gui.log"
export XDG_CONFIG_HOME="$scratch/config" XDG_CACHE_HOME="$scratch/cache"
env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_SESSION_TYPE=x11 LC_ALL=C xvfb-run -a -e /dev/stderr bash <<'BASH'
set -euo pipefail
"$ARAD_SMOKE_EXE" >"$ARAD_SMOKE_LOG" 2>&1 &
pid=$!
cleanup() {
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
}
trap cleanup EXIT
for ((attempt=0; attempt<60; attempt++)); do
    if ! kill -0 "$pid" 2>/dev/null; then break; fi
    if xwininfo -name AradForge 2>/dev/null | grep -F 'Map State: IsViewable'; then exit 0; fi
    sleep 0.25
done
cat "$ARAD_SMOKE_LOG"
echo 'The extracted GUI did not open a visible X11 window' >&2
exit 1
BASH

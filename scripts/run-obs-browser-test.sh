#!/usr/bin/env bash
set -euo pipefail

mode="${1:-acceptance}"
artifact_dir="${2:-target/obs-browser-$mode}"
port="${OBS_WS_PORT:-4458}"
password="${OBS_WS_PASSWORD:-obsntsc-test}"

command -v obs >/dev/null || {
    echo "OBS Studio is required" >&2
    exit 1
}

artifact_dir="$(realpath -m "$artifact_dir")"
mkdir -p "$artifact_dir"
config_root="$(mktemp -d)"
obs_pid=""

cleanup() {
    if [[ -n "$obs_pid" ]] && kill -0 "$obs_pid" 2>/dev/null; then
        kill -INT "$obs_pid"
        wait "$obs_pid" || true
    fi
    if [[ "${KEEP_OBS_TEST_CONFIG:-0}" == 1 ]]; then
        echo "Kept disposable OBS config at $config_root"
    else
        rm -rf "$config_root"
    fi
}
trap cleanup EXIT INT TERM

mkdir -p "$config_root/obs-studio"
cp -R tests/fixtures/obs-config/. "$config_root/obs-studio/"
if [[ "${OBS_TEST_SKIP_PLUGIN:-0}" != 1 ]]; then
    install -Dm755 target/release/libobs_ntsc.so \
        "$config_root/obs-studio/plugins/obs-ntsc/bin/64bit/obs-ntsc.so"
fi

# OBS 32.1.2 can crash in libobs's Wayland/xkb teardown when an automated
# SIGINT lands while Qt still has pending Wayland events. Xwayland keeps the
# real GPU/browser path but makes this noninteractive runner deterministic.
if [[ -z "${QT_QPA_PLATFORM:-}" && "${XDG_SESSION_TYPE:-}" == wayland && -n "${DISPLAY:-}" ]]; then
    export QT_QPA_PLATFORM=xcb
fi

env XDG_CONFIG_HOME="$config_root" obs \
    --multi \
    --minimize-to-tray \
    --verbose \
    --disable-missing-files-check \
    --websocket_port "$port" \
    --websocket_password "$password" \
    >"$artifact_dir/obs.log" 2>&1 &
obs_pid=$!

env \
    OBS_WS_PORT="$port" \
    OBS_WS_PASSWORD="$password" \
    OBS_TEST_MODE="$mode" \
    node scripts/obs-browser-test.mjs "$artifact_dir"

if [[ "$mode" == acceptance ]]; then
    scripts/check-browser-captures.sh "$artifact_dir"
fi

kill -INT "$obs_pid"
wait "$obs_pid"
obs_pid=""

if [[ "${OBS_TEST_SKIP_PLUGIN:-0}" != 1 ]]; then
    grep -q "obs-ntsc loaded; synchronous filter registered" "$artifact_dir/obs.log"
    if grep -E "Failed to load.*obs-ntsc|undefined symbol|obs_source_draw: no active effect|Double destroy" \
        "$artifact_dir/obs.log"; then
        echo "OBS logged a plugin load/render/lifecycle error" >&2
        exit 1
    fi
fi

echo "OBS $mode run passed; artifacts: $artifact_dir"

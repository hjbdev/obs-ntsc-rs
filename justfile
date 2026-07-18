plugin_dir := env_var_or_default("OBS_PLUGIN_DIR", env_var("HOME") + "/.config/obs-studio/plugins/obs-ntsc")
plugin_file := plugin_dir + "/bin/64bit/obs-ntsc.so"

default:
    @just --list

fmt:
    cargo fmt -- --check

test:
    cargo test --all-targets

build:
    cargo build --release

check: fmt test build

# Create the standard Linux OBS plugin layout and a release tarball.
package: build
    #!/usr/bin/env bash
    set -euo pipefail
    package_root="target/package/obs-ntsc"
    install -Dm755 target/release/libobs_ntsc.so "$package_root/bin/64bit/obs-ntsc.so"
    tar -C target/package -czf target/obs-ntsc-linux-x86_64.tar.gz obs-ntsc
    echo "Packaged target/obs-ntsc-linux-x86_64.tar.gz"

# Set OBS_PLUGIN_DIR to install into an alternate OBS config tree.
install: build
    install -Dm755 target/release/libobs_ntsc.so "{{plugin_file}}"
    @echo "Installed {{plugin_file}}"

uninstall:
    #!/usr/bin/env bash
    set -euo pipefail
    plugin_file="{{plugin_file}}"
    rm -f "$plugin_file"
    rmdir --ignore-fail-on-non-empty "$(dirname "$plugin_file")"
    rmdir --ignore-fail-on-non-empty "$(dirname "$(dirname "$plugin_file")")"
    rmdir --ignore-fail-on-non-empty "{{plugin_dir}}"
    echo "Removed $plugin_file"

# Run the full disposable-profile OBS acceptance test from a graphical session.
acceptance: build
    scripts/run-obs-browser-test.sh acceptance target/obs-browser-acceptance

# Run only the websocket client against an already running test OBS on port 4458.
acceptance-client:
    OBS_WS_PORT="${OBS_WS_PORT:-4458}" node scripts/obs-browser-test.mjs target/obs-browser-acceptance
    scripts/check-browser-captures.sh target/obs-browser-acceptance

benchmark-720p: build
    OBS_TEST_WIDTH=1280 OBS_TEST_HEIGHT=720 scripts/run-obs-browser-test.sh benchmark target/obs-browser-benchmark-720p

benchmark-1080p: build
    OBS_TEST_WIDTH=1920 OBS_TEST_HEIGHT=1080 scripts/run-obs-browser-test.sh benchmark target/obs-browser-benchmark-1080p

clean:
    cargo clean

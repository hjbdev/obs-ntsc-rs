# obs-ntsc-rs

An OBS Studio effect filter which runs the real
[ntsc-rs](https://github.com/ntsc-rs/ntsc-rs) CPU implementation on synchronous
OBS video sources, including Browser Source.

This is based on [AdamIsrael/obs-ntsc](https://github.com/AdamIsrael/obs-ntsc),
with its preset and descriptor-driven settings UI retained. The frame path was
rewritten because the reference plugin used OBS's asynchronous raw-frame
callback, which Browser Source never enters.

## Status

Linux is the supported first platform. The current build has been tested
end-to-end with OBS Studio 32.1.2, libobs 32.1.2, and obs-browser 2.26.8 on
x86_64 Linux. The filter was exercised in native Wayland OBS and through
Xwayland/EGL-X11 in the repeatable acceptance runner.

The automated acceptance test creates a live animated Browser Source, attaches
the filter, exercises every preset, resizes the source, removes and re-adds the
filter, switches scenes, and checks the resulting screenshots. Windows and
macOS packaging are not implemented yet.

## Features

- **Browser Source support** through an OBS synchronous `video_render` filter.
- **Real ntsc-rs processing**, pinned to revision
  `73c695dfc4c851436e8d27084d2fdcbd74d9aae0`.
- **Three built-in presets:** VHS, Broadcast, and Composite.
- **Custom presets:** load and save the standard ntsc-rs JSON format.
- **Complete settings UI:** the NTSC parameter controls are generated from
  ntsc-rs's own setting descriptors.
- **Intensity control:** `0` is an exact bypass; `1` is the full selected
  effect.
- **Alpha preservation** for transparent and partially transparent browser
  content.

## Installation on Linux

Build and install into the normal per-user OBS plugin directory:

```sh
cargo build --release
install -Dm755 target/release/libobs_ntsc.so \
  "$HOME/.config/obs-studio/plugins/obs-ntsc/bin/64bit/obs-ntsc.so"
```

If [`just`](https://github.com/casey/just) is installed, `just install` performs
the same operation. Set `OBS_PLUGIN_DIR` to install into a different OBS plugin
tree. `just package` creates `target/obs-ntsc-linux-x86_64.tar.gz` in the
standard plugin layout, and `just uninstall` removes only this plugin's `.so`.

Restart OBS after installing. Right-click a Browser Source, choose **Filters**,
add an **Effect Filter**, and select **NTSC / VHS Effect**.

## Settings

The properties panel keeps the reference plugin's controls:

- **Preset** selects VHS, Broadcast, Composite, or Custom. Changing the preset
  populates every detailed parameter; subsequent slider edits are preserved
  until a different preset is selected.
- **Custom preset JSON** loads a file exported by ntsc-rs or this plugin.
- **Intensity** scales the selected effect. Below `0.01` the plugin calls OBS's
  filter bypass directly, avoiding readback and CPU processing.
- **Save preset as...** writes the current settings as ntsc-rs JSON.
- **NTSC parameters** exposes the full descriptor tree (more than 50 controls),
  including chroma, ringing, noise, head switching, tracking, and VHS settings.

Invalid custom JSON is left unapplied and reported in the OBS log.

## How Browser Source processing works

Browser Source renders on the GPU and does not provide frames to OBS's async
`filter_video` callback. This plugin instead runs in `video_render`:

```text
Browser Source / upstream filter texture
  -> OBS render texture
  -> GPU staging surface
  -> tightly packed RGBA CPU buffer
  -> ntsc-rs YIQ processing
  -> dynamic GPU texture
  -> OBS output
```

The resources are reused and recreated when the source size changes. Mapped row
pitch is handled explicitly, and source alpha is restored after ntsc-rs writes
RGB. Repeated renders at the same OBS video-frame key reuse the processed
texture instead of running ntsc-rs twice.

All filter instances share one module-owned ntsc-rs context. Its Rayon workers
are joined during `obs_module_unload`, before OBS unloads the plugin shared
object.

## Measured cost

Release build, OBS 32.1.2 at 30 fps, Ryzen 7 7800X3D and Radeon RX 9070 XT:

| Browser Source | Plugin average | Plugin worst | OBS average render | Skipped render frames |
|---|---:|---:|---:|---:|
| 1280×720 | 4.322 ms | 6.233 ms | 4.673 ms | 0 / 323 observed |
| 1920×1080 | 9.198 ms | 13.905 ms | 9.542 ms | 0 / 323 observed |

Both runs requested a 300-frame measurement window and stayed below the 33.3 ms
budget, so the implementation intentionally has no asynchronous frame worker or
frame queue. Results depend on CPU, GPU readback, selected preset, and OBS
scene.

## Development and verification

Requirements are Rust, OBS Studio with obs-browser and obs-websocket, Node.js
with the built-in WebSocket client, and ImageMagick.

```sh
cargo test --all-targets
cargo build --release
scripts/run-obs-browser-test.sh acceptance target/obs-browser-acceptance

OBS_TEST_WIDTH=1280 OBS_TEST_HEIGHT=720 \
  scripts/run-obs-browser-test.sh benchmark target/obs-browser-benchmark-720p
OBS_TEST_WIDTH=1920 OBS_TEST_HEIGHT=1080 \
  scripts/run-obs-browser-test.sh benchmark target/obs-browser-benchmark-1080p
```

The OBS runner must be started from a graphical Linux session. It builds an
isolated config under `/tmp`, installs the plugin there, runs the browser fixture
through obs-websocket, saves screenshots/logs under `target/`, shuts OBS down,
and removes the temporary config. It never reads or modifies the user's normal
OBS profile. Set `KEEP_OBS_TEST_CONFIG=1` to retain the disposable profile.
On a Wayland desktop with Xwayland available, the runner selects Qt's XCB
backend: OBS 32.1.2 has a reproducible Wayland/xkb crash when a noninteractive
SIGINT arrives during teardown, including in the no-plugin control case. This
does not change the Browser Source GPU path or normal plugin operation.

Equivalent `just` recipes are `check`, `acceptance`, `benchmark-720p`, and
`benchmark-1080p`.

## Known limitations

- Linux/x86_64 is the only verified platform so far.
- Processing is synchronous and CPU-based. Multiple high-resolution instances
  add their costs to OBS's render thread.
- Browser Source audio is outside the current scope; the acceptance fixture is
  video-only.
- The release binary is not stripped by the default build.

## Acknowledgments

- [AdamIsrael/obs-ntsc](https://github.com/AdamIsrael/obs-ntsc) for the original
  OBS plugin, settings UI, and preset integration used as the reference.
- [ntsc-rs](https://github.com/ntsc-rs/ntsc-rs) by valadaptive for the effect
  implementation.
- [rust-obs-plugins / obs-wrapper](https://github.com/bennetthardwick/rust-obs-plugins)
  for the Rust libobs wrapper.

## License

GPL-2.0. See [LICENSE](LICENSE).

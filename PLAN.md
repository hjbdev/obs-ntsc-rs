# obs-ntsc-rs plan

## Goal

Build a Linux OBS Studio effect filter which runs the real
[ntsc-rs](https://github.com/ntsc-rs/ntsc-rs) effect on Browser Sources.

Keep the useful parts of [AdamIsrael/obs-ntsc](https://github.com/AdamIsrael/obs-ntsc):
the complete descriptor-driven settings UI, built-in presets, intensity control,
and ntsc-rs JSON preset import/export.

The finished result is an OBS-loadable `.so` with a visibly working NTSC effect
on an animated Browser Source. A successful Cargo build is not enough.

## Agreed scope

- Linux first. Build and test against the installed OBS Studio 32.1.2 and libobs.
- The Browser Source will not carry audio. A small video-only latency is acceptable
  if measurements show it is needed to keep OBS responsive.
- Preserve the reference plugin's full settings UI and preset behaviour.
- Use the ntsc-rs CPU implementation. Do not replace it with a vaguely similar
  shader.
- Keep the first implementation as small as possible. Measure before adding a
  worker or buffering pipeline.
- Windows and macOS packaging can follow once the Linux plugin works. They are not
  part of the first completion gate.

## Root cause

The reference plugin is registered as an asynchronous raw-frame filter using
`OBS_SOURCE_ASYNC_VIDEO` and `filter_video`. Browser Source is a synchronous,
GPU-rendered custom-draw source, so its frames never enter that callback.

The new plugin must be an OBS synchronous video filter with a `video_render`
callback. It still runs ntsc-rs on the CPU, so each frame has to travel through:

```text
Browser Source GPU texture
  -> OBS filter render texture
  -> GPU staging surface
  -> packed RGBA CPU buffer
  -> ntsc-rs
  -> dynamic GPU texture
  -> OBS output
```

## Implementation plan

### 1. Import the reference implementation

- Bring in the reference Cargo project and retain its GPL-2.0 licence and
  attribution.
- Keep its pinned ntsc-rs revision initially. Do not mix this work with an
  ntsc-rs upgrade.
- Keep the settings, properties, presets, and preset JSON code.
- Establish a clean `cargo test` and `cargo build --release` baseline before
  changing the filter callback.

### 2. Build the feedback loop first

- Add a local HTML fixture with:
  - animated frame counter;
  - colour bars and sharp edges which make the NTSC effect obvious;
  - transparent and partially transparent regions;
  - asymmetric top/bottom markers to catch vertical flipping.
- Launch OBS with a disposable config and profile under `/tmp`.
- Use the bundled obs-websocket plugin and Node's built-in WebSocket client to:
  - create a scene and Browser Source using the fixture;
  - attach the NTSC filter;
  - capture screenshots with the filter disabled, at intensity `0`, and at
    intensity `1`;
  - resize the Browser Source and capture it again.
- Save OBS logs and screenshots as test artefacts. Do not touch the user's real
  OBS profile.

### 3. Replace the async filter with a synchronous render filter

- Remove `FilterVideoSource`, `filter_video`, and the manual
  `OBS_SOURCE_ASYNC_VIDEO` flag.
- Register `VideoRenderSource`/`video_render` as an `OBS_SOURCE_VIDEO` filter.
  Set `OBS_SOURCE_CUSTOM_DRAW` because this filter owns the final base-effect
  loop after rendering upstream into its private texture; do not set any async
  output flag.
- Store the filter's OBS source pointer so `video_render` can access the current
  filter target.
- Lazily create and reuse:
  - one `gs_texrender_t` for the upstream source;
  - one `gs_stagesurf_t` for GPU readback;
  - one tightly packed RGBA `Vec<u8>`;
  - one dynamic `gs_texture_t` for processed output.
- Recreate size-dependent resources when the source dimensions change.
- Destroy graphics resources inside the OBS graphics context.

### 4. Implement the frame path

- At intensity `0`, call `obs_source_skip_video_filter` and do no readback or
  ntsc-rs work.
- Render the upstream filter chain into the plugin's render texture using OBS's
  filter begin/end API with direct rendering disabled. This is what makes
  custom-draw sources such as Browser Source work.
- Stage the rendered texture and map it for reading.
- Copy each row using the mapped pitch. Do not assume `width * 4` equals the
  staging surface line size.
- Save the alpha channel before ntsc-rs and restore it afterwards. The pinned
  ntsc-rs `Rgbx` writer replaces alpha with `255`.
- Check OBS's premultiplied-alpha behaviour with the fixture. Unpremultiply and
  repremultiply around ntsc-rs only if the screenshots show edge halos.
- Run the existing YIQ conversion and `NtscEffect::apply_effect_to_yiq` path on
  packed RGBA.
- Upload the result with `gs_texture_set_image` and draw it with
  `obs_source_draw`.
- Deduplicate repeated `video_render` calls for the same OBS video-frame time so
  preview and output do not run ntsc-rs twice for one frame.
- On a null target, zero dimensions, allocation failure, failed render begin,
  failed map, or invalid buffer size, skip the filter. Never emit a black frame.

### 5. Delete the async-only code

- Remove UYVY/NV12 conversion and colour-matrix code once the synchronous RGBA
  path is proven.
- Remove scratch fields, flags, imports, and dependencies which only served
  `filter_video`.
- Keep the settings implementation local. Do not introduce a second plugin
  abstraction or a generic graphics framework for one filter.

### 6. Test the processing seam

Add focused tests for:

- pitched input rows being copied without reading padding as pixels;
- alpha surviving the ntsc-rs round trip;
- intensity `0` being an exact passthrough;
- deterministic frame numbering and no duplicate processing at one OBS frame
  time;
- resource-size calculations rejecting zero and overflowing dimensions;
- settings defaults, built-in presets, and JSON import/export continuing to
  round-trip.

### 7. Measure before adding latency

Start with immediate stage/map/process/upload in `video_render`. Measure release
builds at 720p and 1080p instead of assuming it is too slow.

For each resolution, record:

- average and worst filter processing time;
- OBS average frame-render time;
- render-lagged frames over a 300-frame run;
- whether Browser Source animation remains smooth.

If the 720p30 acceptance run has sustained render lag or exceeds its 33.3 ms
frame budget, the blocking version is not done. Optimise in this order:

1. Use two alternating staging surfaces so the GPU gets a frame to finish the
   readback.
2. If that is still too slow, add one bounded CPU worker and display the latest
   completed frame.
3. Drop stale input rather than growing a queue.

Do not add the worker unless the measurements require it. Browser audio is out of
scope, so a small fixed video latency does not need audio compensation.

### 8. Package and document the Linux build

- Produce the release `.so` in the standard OBS plugin layout.
- Add build, install, uninstall, and test commands which work on this Linux
  machine without editing system files during normal development.
- Document the supported OBS version, install path, known CPU cost, and current
  Linux-first status.
- Keep the reference preset and settings documentation, corrected for Browser
  Source support and the synchronous render path.

## Success criteria

All of these must pass:

- `cargo test` passes.
- `cargo build --release` produces a loadable Linux plugin shared object.
- OBS Studio 32.1.2 loads the plugin without missing symbols, crashes, or plugin
  errors in the log.
- `NTSC / VHS Effect` appears in the Effect Filters list for a Browser Source.
- The automated Browser Source fixture remains animated with the filter enabled.
- At intensity `1`, the captured RGB output differs from the unfiltered capture
  and visibly contains the selected ntsc-rs effect.
- At intensity `0`, the capture matches the unfiltered source apart from any
  explicitly documented screenshot encoding noise.
- Transparent and partially transparent regions retain their alpha without black
  boxes or obvious edge halos.
- Changing between VHS, Broadcast, Composite, and a custom JSON preset changes
  the output and survives closing/reopening the properties dialog.
- Saving a preset produces JSON which the plugin can load again with the same
  settings.
- Resizing the Browser Source recreates resources and continues rendering without
  a crash, black frame, or stale-size output.
- Removing and re-adding the filter, switching scenes, and closing OBS cleanly do
  not crash or hang.
- A 300-frame 720p30 run on this machine has no sustained OBS render lag. If the
  blocking implementation misses this gate, the bounded buffered path is part of
  the required work.
- 1080p results are measured and reported, even if 1080p is not made a hard gate
  for the first Linux build.

## Recorded Linux verification (2026-07-18)

- Eight focused Rust tests pass, including libobs property-dialog callback
  reapplication and ntsc-rs JSON import/export.
- The release ELF loads in OBS Studio 32.1.2 and the disposable-profile Browser
  Source acceptance command passes repeatedly. Its static-region checks prove a
  changed RGB result at intensity `1`, exact passthrough at `0`, and exact alpha
  preservation; lifecycle captures cover resize, filter removal/re-addition, and
  a scene switch.
- The final module-owned ntsc-rs context joins its Rayon workers before plugin
  unload, and OBS shuts down cleanly in the repeatable XCB runner.
- 1280×720 at 30 fps: 4.322 ms plugin average, 6.233 ms worst, 4.673 ms OBS
  average render time, and 0 skipped frames across 323 observed frames.
- 1920×1080 at 30 fps: 9.198 ms plugin average, 13.905 ms worst, 9.542 ms OBS
  average render time, and 0 skipped frames across 323 observed frames.
- Native Wayland rendering was also verified. The noninteractive runner uses
  Xwayland because an OBS 32.1.2 no-plugin control reproduces a Wayland/xkb
  teardown crash when OBS is stopped by SIGINT.

## Definition of done

Done means there is a Linux build installed into an isolated OBS test profile and
the automated Browser Source acceptance run proves that ntsc-rs is visibly
processing its live frames. Compiling, loading the plugin, or passing unit tests
without that Browser Source result does not count.

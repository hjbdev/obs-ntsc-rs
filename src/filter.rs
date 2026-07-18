use std::{
    os::raw::c_char,
    ptr::null_mut,
    sync::Arc,
    time::{Duration, Instant},
};

use obs_wrapper::{
    data::DataObj,
    obs_string,
    obs_sys::{
        GS_CLEAR_COLOR, GS_DYNAMIC, gs_blend_function, gs_blend_state_pop, gs_blend_state_push,
        gs_blend_type_GS_BLEND_ONE, gs_blend_type_GS_BLEND_ZERO, gs_clear, gs_color_format_GS_RGBA,
        gs_effect_loop, gs_ortho, gs_stage_texture, gs_stagesurf_t, gs_stagesurface_create,
        gs_stagesurface_destroy, gs_stagesurface_map, gs_stagesurface_unmap, gs_texrender_begin,
        gs_texrender_create, gs_texrender_destroy, gs_texrender_end, gs_texrender_get_texture,
        gs_texrender_reset, gs_texrender_t, gs_texture_create, gs_texture_destroy,
        gs_texture_set_image, gs_texture_t, gs_zstencil_format_GS_ZS_NONE,
        obs_allow_direct_render_OBS_NO_DIRECT_RENDERING, obs_base_effect_OBS_EFFECT_DEFAULT,
        obs_data_get_double, obs_data_get_int, obs_data_get_string, obs_data_has_user_value,
        obs_data_set_int, obs_data_set_string, obs_data_t, obs_filter_get_target,
        obs_get_base_effect, obs_get_video_frame_time, obs_properties_get, obs_properties_t,
        obs_property_set_visible, obs_property_t, obs_source_draw, obs_source_get_base_height,
        obs_source_get_base_width, obs_source_process_filter_begin, obs_source_process_filter_end,
        obs_source_t, vec4,
    },
    prelude::*,
    properties::Properties,
    source::{
        CreatableSourceContext, GetDefaultsSource, GetNameSource, GetPropertiesSource,
        SourceContext, SourceType, Sourceable, UpdateSource, VideoRenderSource,
    },
    wrapper::PtrWrapper,
};

use ntsc_rs::{
    ctx,
    settings::standard::NtscEffect,
    yiq_fielding::{BlitInfo, DeinterlaceMode, PixelFormat, Rgbx, YiqOwned, YiqView},
};

use crate::effect_context;
use crate::presets::{self, PresetId};
use crate::properties as ui;
use crate::settings_io;

const PROP_PRESET: &str = "preset";
const PROP_INTENSITY: &str = "intensity";

// Hidden sentinels: prevent re-overwriting user-tweaked sliders every time
// OBS reopens the properties dialog. The modified callback only re-applies
// preset values when the selection has actually changed since the last apply.
const SENTINEL_LAST_PRESET: &core::ffi::CStr = c"_last_applied_preset";
const SENTINEL_LAST_JSON: &core::ffi::CStr = c"_last_applied_json";

pub struct NtscFilter {
    // OBS owns the filter source for exactly as long as this context exists.
    // Keeping a SourceContext here would add a strong reference to ourselves,
    // preventing destroy from ever running.
    source: *mut obs_source_t,
    effect_context: Arc<ctx::Context>,
    base_effect: NtscEffect,
    intensity: f32,
    frame_num: u64,
    last_frame: Option<u64>,
    width: u32,
    height: u32,
    capture: *mut gs_texrender_t,
    staging: *mut gs_stagesurf_t,
    output: *mut gs_texture_t,
    rgba_scratch: Vec<u8>,
    alpha_scratch: Vec<u8>,
    processing_samples: u32,
    processing_total: Duration,
    processing_max: Duration,
    processing_reported: bool,
}

impl NtscFilter {
    fn read_settings(&mut self, settings: &mut DataObj) {
        // Apply a newly selected preset here as well as in the properties
        // callback. This keeps websocket updates and scene loads consistent
        // with changes made through the OBS properties dialog.
        unsafe { apply_selected_preset(settings.as_ptr_mut()) };
        self.base_effect = settings_io::read_effect(settings.as_ptr_mut());
        self.intensity = read_intensity(settings.as_ptr_mut());
        self.last_frame = None;
    }
}

impl Sourceable for NtscFilter {
    fn get_id() -> ObsString {
        obs_string!("obs_ntsc_filter")
    }

    fn get_type() -> SourceType {
        SourceType::FILTER
    }

    fn create(create: &mut CreatableSourceContext<Self>, source: SourceContext) -> Self {
        let mut filter = NtscFilter {
            source: source.id() as *mut obs_source_t,
            effect_context: effect_context(),
            base_effect: presets::for_id(PresetId::Vhs),
            intensity: 1.0,
            frame_num: 0,
            last_frame: None,
            width: 0,
            height: 0,
            capture: null_mut(),
            staging: null_mut(),
            output: null_mut(),
            rgba_scratch: Vec::new(),
            alpha_scratch: Vec::new(),
            processing_samples: 0,
            processing_total: Duration::ZERO,
            processing_max: Duration::ZERO,
            processing_reported: false,
        };
        filter.read_settings(&mut create.settings);
        filter
    }
}

impl GetNameSource for NtscFilter {
    fn get_name() -> ObsString {
        obs_string!("NTSC / VHS Effect")
    }
}

impl GetDefaultsSource for NtscFilter {
    fn get_defaults(settings: &mut DataObj) {
        let default_effect = presets::for_id(PresetId::Vhs);
        settings_io::set_defaults(&default_effect, settings.as_ptr_mut());
        settings.set_default::<i64>(PROP_PRESET, PresetId::Vhs.to_i64());
        settings.set_default::<f64>(PROP_INTENSITY, 1.0);
    }
}

impl GetPropertiesSource for NtscFilter {
    fn get_properties(&mut self) -> Properties {
        ui::build_properties(
            settings_io::settings_list(),
            Some(on_preset_changed),
            Some(on_custom_json_changed),
            Some(on_export_path_changed),
        )
    }
}

unsafe fn current_preset(settings: *mut obs_data_t) -> PresetId {
    PresetId::from_i64(unsafe { obs_data_get_int(settings, c"preset".as_ptr()) })
}

unsafe fn current_json_path(settings: *mut obs_data_t) -> Option<String> {
    let ptr = unsafe { obs_data_get_string(settings, c"custom_json".as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    let cstr = unsafe { std::ffi::CStr::from_ptr(ptr) };
    match cstr.to_str() {
        Ok(s) if !s.is_empty() => Some(s.to_owned()),
        _ => None,
    }
}

unsafe fn set_json_visibility(props: *mut obs_properties_t, visible: bool) {
    let p = unsafe { obs_properties_get(props, c"custom_json".as_ptr() as *const c_char) };
    if !p.is_null() {
        unsafe { obs_property_set_visible(p, visible) };
    }
}

unsafe fn last_applied_preset(settings: *mut obs_data_t) -> Option<i64> {
    unsafe { obs_data_has_user_value(settings, SENTINEL_LAST_PRESET.as_ptr()) }
        .then(|| unsafe { obs_data_get_int(settings, SENTINEL_LAST_PRESET.as_ptr()) })
}

unsafe fn last_applied_json(settings: *mut obs_data_t) -> Option<String> {
    if !unsafe { obs_data_has_user_value(settings, SENTINEL_LAST_JSON.as_ptr()) } {
        return None;
    }
    let ptr = unsafe { obs_data_get_string(settings, SENTINEL_LAST_JSON.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    unsafe { std::ffi::CStr::from_ptr(ptr) }
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// Apply a built-in preset or a changed custom JSON path exactly once. The
/// sentinels let later slider edits survive source updates and dialog reopen.
unsafe fn apply_selected_preset(settings: *mut obs_data_t) -> bool {
    let preset = unsafe { current_preset(settings) };
    let path = (preset == PresetId::Custom)
        .then(|| unsafe { current_json_path(settings) })
        .flatten();
    let preset_changed = unsafe { last_applied_preset(settings) } != Some(preset.to_i64());
    let json_changed = preset == PresetId::Custom
        && path.as_deref() != unsafe { last_applied_json(settings) }.as_deref();
    if !preset_changed && !json_changed {
        return false;
    }

    let effect = if preset == PresetId::Custom {
        path.as_deref().and_then(settings_io::load_preset_from_path)
    } else {
        Some(presets::for_id(preset))
    };
    let Some(effect) = effect else {
        return false;
    };

    settings_io::apply_effect_to_settings(&effect, settings);
    unsafe { obs_data_set_int(settings, SENTINEL_LAST_PRESET.as_ptr(), preset.to_i64()) };
    if let Some(path) = path
        && let Ok(path) = std::ffi::CString::new(path)
    {
        unsafe { obs_data_set_string(settings, SENTINEL_LAST_JSON.as_ptr(), path.as_ptr()) };
    }
    true
}

/// C callback: preset dropdown changed. Writes the chosen preset's NtscEffect
/// values into settings only if the preset actually changed since the last
/// apply (so customized sliders survive scene reopen).
unsafe extern "C" fn on_preset_changed(
    props: *mut obs_properties_t,
    _property: *mut obs_property_t,
    settings: *mut obs_data_t,
) -> bool {
    let preset = unsafe { current_preset(settings) };
    let is_custom = preset == PresetId::Custom;
    unsafe { set_json_visibility(props, is_custom) };

    unsafe { apply_selected_preset(settings) };
    true
}

/// C callback: user picked a save path for the current settings. Reads the
/// current effect from settings, writes it to the picked path, then clears
/// the field so the widget behaves as a one-click "save now" trigger.
unsafe extern "C" fn on_export_path_changed(
    _props: *mut obs_properties_t,
    _property: *mut obs_property_t,
    settings: *mut obs_data_t,
) -> bool {
    let path_ptr = unsafe { obs_data_get_string(settings, c"export_path".as_ptr()) };
    if path_ptr.is_null() {
        return false;
    }
    let path = match unsafe { std::ffi::CStr::from_ptr(path_ptr) }.to_str() {
        Ok(s) if !s.is_empty() => s.to_owned(),
        _ => return false,
    };

    let effect = settings_io::read_effect(settings);
    match settings_io::save_effect_to_path(&effect, &path) {
        Ok(()) => log::info!("obs-ntsc: saved preset to {path:?}"),
        Err(e) => log::warn!("obs-ntsc: failed to save preset: {e}"),
    }

    // Clear the path so picking the same file again still triggers a save.
    unsafe { obs_data_set_string(settings, c"export_path".as_ptr(), c"".as_ptr()) };
    true
}

/// C callback: custom JSON path changed. Reloads + writes into settings only
/// when the path differs from the last applied one (same survival rule as
/// the preset callback).
unsafe extern "C" fn on_custom_json_changed(
    _props: *mut obs_properties_t,
    _property: *mut obs_property_t,
    settings: *mut obs_data_t,
) -> bool {
    if unsafe { current_preset(settings) } != PresetId::Custom {
        return false;
    }
    if unsafe { current_json_path(settings) }.is_none() {
        return false;
    }

    unsafe { apply_selected_preset(settings) }
}

impl UpdateSource for NtscFilter {
    fn update(&mut self, settings: &mut DataObj, _context: &mut GlobalContext) {
        self.read_settings(settings);
    }
}

impl NtscFilter {
    fn source_ptr(&self) -> *mut obs_source_t {
        self.source
    }

    unsafe fn destroy_graphics(&mut self) {
        if !self.output.is_null() {
            unsafe { gs_texture_destroy(self.output) };
            self.output = null_mut();
        }
        if !self.staging.is_null() {
            unsafe { gs_stagesurface_destroy(self.staging) };
            self.staging = null_mut();
        }
        if !self.capture.is_null() {
            unsafe { gs_texrender_destroy(self.capture) };
            self.capture = null_mut();
        }
        self.width = 0;
        self.height = 0;
        self.last_frame = None;
        self.processing_samples = 0;
        self.processing_total = Duration::ZERO;
        self.processing_max = Duration::ZERO;
        self.processing_reported = false;
    }

    unsafe fn ensure_resources(&mut self, width: u32, height: u32) -> bool {
        if self.width == width
            && self.height == height
            && !self.capture.is_null()
            && !self.staging.is_null()
            && !self.output.is_null()
        {
            return true;
        }

        unsafe { self.destroy_graphics() };
        let Some(rgba_len) = packed_rgba_len(width as usize, height as usize) else {
            return false;
        };
        let alpha_len = rgba_len / 4;
        self.rgba_scratch.clear();
        self.alpha_scratch.clear();
        if self.rgba_scratch.try_reserve_exact(rgba_len).is_err()
            || self.alpha_scratch.try_reserve_exact(alpha_len).is_err()
        {
            return false;
        }
        self.rgba_scratch.resize(rgba_len, 0);
        self.alpha_scratch.resize(alpha_len, 0);

        self.capture =
            unsafe { gs_texrender_create(gs_color_format_GS_RGBA, gs_zstencil_format_GS_ZS_NONE) };
        self.staging = unsafe { gs_stagesurface_create(width, height, gs_color_format_GS_RGBA) };
        self.output = unsafe {
            gs_texture_create(
                width,
                height,
                gs_color_format_GS_RGBA,
                1,
                null_mut(),
                GS_DYNAMIC,
            )
        };
        if self.capture.is_null() || self.staging.is_null() || self.output.is_null() {
            unsafe { self.destroy_graphics() };
            return false;
        }
        self.width = width;
        self.height = height;
        true
    }

    unsafe fn render_upstream(&mut self, width: u32, height: u32) -> bool {
        unsafe { gs_texrender_reset(self.capture) };
        if !unsafe { gs_texrender_begin(self.capture, width, height) } {
            return false;
        }

        let clear: vec4 = unsafe { std::mem::zeroed() };
        unsafe {
            gs_clear(GS_CLEAR_COLOR, &clear, 0.0, 0);
            gs_ortho(0.0, width as f32, 0.0, height as f32, -100.0, 100.0);
            gs_blend_state_push();
            gs_blend_function(gs_blend_type_GS_BLEND_ONE, gs_blend_type_GS_BLEND_ZERO);
        }

        let source = self.source_ptr();
        let began = unsafe {
            obs_source_process_filter_begin(
                source,
                gs_color_format_GS_RGBA,
                obs_allow_direct_render_OBS_NO_DIRECT_RENDERING,
            )
        };
        if began {
            let effect = unsafe { obs_get_base_effect(obs_base_effect_OBS_EFFECT_DEFAULT) };
            unsafe { obs_source_process_filter_end(source, effect, width, height) };
        }

        unsafe {
            gs_blend_state_pop();
            gs_texrender_end(self.capture);
        }
        began
    }

    unsafe fn download_process_upload(&mut self, effect: &NtscEffect, frame_num: usize) -> bool {
        let texture = unsafe { gs_texrender_get_texture(self.capture) };
        if texture.is_null() {
            return false;
        }
        unsafe { gs_stage_texture(self.staging, texture) };

        let mut data = null_mut();
        let mut linesize = 0;
        if !unsafe { gs_stagesurface_map(self.staging, &mut data, &mut linesize) } || data.is_null()
        {
            return false;
        }
        let mapped_len = (linesize as usize).checked_mul(self.height as usize);
        let copied = mapped_len.is_some_and(|len| {
            let mapped = unsafe { std::slice::from_raw_parts(data, len) };
            copy_pitched_rgba(
                mapped,
                linesize as usize,
                &mut self.rgba_scratch,
                self.width as usize,
                self.height as usize,
            )
        });
        unsafe { gs_stagesurface_unmap(self.staging) };
        if !copied || !save_alpha(&self.rgba_scratch, &mut self.alpha_scratch) {
            return false;
        }

        process_in_place::<Rgbx>(
            &self.effect_context,
            &mut self.rgba_scratch,
            self.width as usize * 4,
            self.width as usize,
            self.height as usize,
            effect,
            frame_num,
        );
        if !restore_alpha(&mut self.rgba_scratch, &self.alpha_scratch) {
            return false;
        }
        unsafe {
            gs_texture_set_image(
                self.output,
                self.rgba_scratch.as_ptr(),
                self.width * 4,
                false,
            )
        };
        true
    }

    unsafe fn draw_output(&self, width: u32, height: u32) -> bool {
        let effect = unsafe { obs_get_base_effect(obs_base_effect_OBS_EFFECT_DEFAULT) };
        if effect.is_null() || self.output.is_null() {
            return false;
        }
        let mut drew = false;
        while unsafe { gs_effect_loop(effect, c"Draw".as_ptr()) } {
            unsafe { obs_source_draw(self.output, 0, 0, width, height, false) };
            drew = true;
        }
        drew
    }

    fn record_processing_time(&mut self, elapsed: Duration) {
        if self.processing_reported {
            return;
        }
        self.processing_samples += 1;
        self.processing_total += elapsed;
        self.processing_max = self.processing_max.max(elapsed);
        if self.processing_samples == 300 {
            let average_ms = self.processing_total.as_secs_f64() * 1_000.0 / 300.0;
            log::info!(
                "obs-ntsc: processed 300 frames at {}x{}: average {:.3} ms, worst {:.3} ms",
                self.width,
                self.height,
                average_ms,
                self.processing_max.as_secs_f64() * 1_000.0,
            );
            self.processing_samples = 0;
            self.processing_total = Duration::ZERO;
            self.processing_max = Duration::ZERO;
            self.processing_reported = true;
        }
    }
}

impl VideoRenderSource for NtscFilter {
    fn video_render(&mut self, _context: &mut GlobalContext, _render: &mut VideoRenderContext) {
        let source = self.source_ptr();
        if self.intensity < 0.01 {
            unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
            return;
        }

        let target = unsafe { obs_filter_get_target(source) };
        if target.is_null() {
            unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
            return;
        }
        let width = unsafe { obs_source_get_base_width(target) };
        let height = unsafe { obs_source_get_base_height(target) };
        if width == 0 || height == 0 || !unsafe { self.ensure_resources(width, height) } {
            unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
            return;
        }

        let frame = unsafe { obs_get_video_frame_time() };
        if is_duplicate_frame(self.last_frame, frame) {
            if !unsafe { self.draw_output(width, height) } {
                unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
            }
            return;
        }

        let started = Instant::now();
        let effect = presets::apply_intensity(&self.base_effect, self.intensity);
        let frame_num = self.frame_num as usize;
        if !unsafe { self.render_upstream(width, height) }
            || !unsafe { self.download_process_upload(&effect, frame_num) }
        {
            unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
            return;
        }

        self.frame_num = self.frame_num.wrapping_add(1);
        self.last_frame = Some(frame);
        if !unsafe { self.draw_output(width, height) } {
            unsafe { obs_wrapper::obs_sys::obs_source_skip_video_filter(source) };
        } else {
            self.record_processing_time(started.elapsed());
        }
    }
}

impl Drop for NtscFilter {
    fn drop(&mut self) {
        unsafe {
            obs_wrapper::obs_sys::obs_enter_graphics();
            self.destroy_graphics();
            obs_wrapper::obs_sys::obs_leave_graphics();
        }
    }
}

fn packed_rgba_len(width: usize, height: usize) -> Option<usize> {
    width
        .checked_mul(height)?
        .checked_mul(4)
        .filter(|len| *len > 0)
}

fn read_intensity(settings: *mut obs_data_t) -> f32 {
    // OBS converts integer and floating-point number values here. That matters
    // for obs-websocket, whose JSON `0` arrives as OBS_DATA_NUM_INT.
    (unsafe { obs_data_get_double(settings, c"intensity".as_ptr()) } as f32).clamp(0.0, 1.0)
}

fn is_duplicate_frame(last_frame: Option<u64>, frame: u64) -> bool {
    last_frame == Some(frame)
}

fn copy_pitched_rgba(
    src: &[u8],
    src_linesize: usize,
    dst: &mut [u8],
    width: usize,
    height: usize,
) -> bool {
    let Some(row_bytes) = width.checked_mul(4) else {
        return false;
    };
    let Some(dst_len) = row_bytes.checked_mul(height) else {
        return false;
    };
    let Some(src_len) = src_linesize.checked_mul(height) else {
        return false;
    };
    if row_bytes > src_linesize || dst.len() != dst_len || src.len() < src_len {
        return false;
    }
    for row in 0..height {
        let src_start = row * src_linesize;
        let dst_start = row * row_bytes;
        dst[dst_start..dst_start + row_bytes]
            .copy_from_slice(&src[src_start..src_start + row_bytes]);
    }
    true
}

fn save_alpha(rgba: &[u8], alpha: &mut [u8]) -> bool {
    if rgba.len() != alpha.len().saturating_mul(4) {
        return false;
    }
    for (pixel, alpha) in rgba.chunks_exact(4).zip(alpha) {
        *alpha = pixel[3];
    }
    true
}

fn restore_alpha(rgba: &mut [u8], alpha: &[u8]) -> bool {
    if rgba.len() != alpha.len().saturating_mul(4) {
        return false;
    }
    for (pixel, alpha) in rgba.chunks_exact_mut(4).zip(alpha) {
        pixel[3] = *alpha;
    }
    true
}

fn process_in_place<S: PixelFormat>(
    context: &ctx::Context,
    buf: &mut [u8],
    row_bytes: usize,
    width: usize,
    height: usize,
    effect: &NtscEffect,
    frame_num: usize,
) {
    let field = effect.use_field.to_yiq_field(frame_num);
    let mut yiq =
        YiqOwned::from_strided_buffer::<S, u8>(context, &*buf, row_bytes, width, height, field);
    let mut view = YiqView::from(&mut yiq);
    effect.apply_effect_to_yiq(context, &mut view, frame_num, [1.0, 1.0]);
    view.write_to_strided_buffer::<S, u8, _>(
        context,
        buf,
        BlitInfo::from_full_frame(width, height, row_bytes),
        DeinterlaceMode::Bob,
        (),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use obs_wrapper::obs_sys::{
        obs_data_create, obs_data_get_string, obs_data_release, obs_data_set_default_int,
        obs_data_set_double, obs_data_set_string, obs_properties_apply_settings,
    };

    fn effect_json(effect: &NtscEffect) -> String {
        settings_io::settings_list()
            .to_json_string(effect)
            .expect("effect should serialize")
    }

    fn temporary_json_path(label: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock should follow Unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "obs-ntsc-{label}-{}-{unique}.json",
            std::process::id()
        ))
    }

    #[test]
    fn rejects_zero_and_overflowing_buffer_sizes() {
        assert_eq!(packed_rgba_len(0, 10), None);
        assert_eq!(packed_rgba_len(10, 0), None);
        assert_eq!(packed_rgba_len(10, 20), Some(800));
        assert_eq!(packed_rgba_len(usize::MAX, 2), None);
    }

    #[test]
    fn reads_integer_and_double_intensity_values() {
        unsafe {
            let settings = obs_data_create();
            assert!(!settings.is_null());

            obs_data_set_int(settings, c"intensity".as_ptr(), 0);
            assert_eq!(read_intensity(settings), 0.0);

            obs_data_set_double(settings, c"intensity".as_ptr(), 0.25);
            assert_eq!(read_intensity(settings), 0.25);

            obs_data_release(settings);
        }
    }

    #[test]
    fn applies_each_preset_once_and_preserves_slider_edits() {
        unsafe {
            let settings = obs_data_create();
            assert!(!settings.is_null());
            let vhs = presets::for_id(PresetId::Vhs);
            settings_io::set_defaults(&vhs, settings);
            obs_data_set_default_int(settings, c"preset".as_ptr(), PresetId::Vhs.to_i64());
            let properties = ui::build_properties(
                settings_io::settings_list(),
                Some(on_preset_changed),
                Some(on_custom_json_changed),
                Some(on_export_path_changed),
            );
            let properties_ptr = properties.as_ptr() as *mut obs_properties_t;

            obs_properties_apply_settings(properties_ptr, settings);
            assert_eq!(
                effect_json(&settings_io::read_effect(settings)),
                effect_json(&vhs)
            );

            obs_data_set_double(settings, c"luma_smear".as_ptr(), 0.123);
            // OBS applies property callbacks each time the dialog opens. A
            // second application must not overwrite direct slider edits.
            obs_properties_apply_settings(properties_ptr, settings);
            assert_eq!(settings_io::read_effect(settings).luma_smear, 0.123);

            obs_data_set_int(settings, c"preset".as_ptr(), PresetId::Broadcast.to_i64());
            obs_properties_apply_settings(properties_ptr, settings);
            assert_eq!(
                effect_json(&settings_io::read_effect(settings)),
                effect_json(&presets::for_id(PresetId::Broadcast))
            );
            obs_data_release(settings);
        }
    }

    #[test]
    fn custom_json_import_and_export_round_trip() {
        let import_path = temporary_json_path("import");
        let export_path = temporary_json_path("export");
        let composite = presets::for_id(PresetId::Composite);
        settings_io::save_effect_to_path(&composite, import_path.to_str().unwrap()).unwrap();

        unsafe {
            let settings = obs_data_create();
            assert!(!settings.is_null());
            settings_io::set_defaults(&presets::for_id(PresetId::Vhs), settings);
            obs_data_set_int(settings, c"preset".as_ptr(), PresetId::Custom.to_i64());
            let import = std::ffi::CString::new(import_path.to_str().unwrap()).unwrap();
            obs_data_set_string(settings, c"custom_json".as_ptr(), import.as_ptr());

            assert!(on_custom_json_changed(null_mut(), null_mut(), settings));
            assert_eq!(
                effect_json(&settings_io::read_effect(settings)),
                effect_json(&composite)
            );

            let export = std::ffi::CString::new(export_path.to_str().unwrap()).unwrap();
            obs_data_set_string(settings, c"export_path".as_ptr(), export.as_ptr());
            assert!(on_export_path_changed(null_mut(), null_mut(), settings));
            assert_eq!(
                std::ffi::CStr::from_ptr(obs_data_get_string(settings, c"export_path".as_ptr()))
                    .to_bytes(),
                b""
            );
            obs_data_release(settings);
        }

        let exported = settings_io::load_preset_from_path(export_path.to_str().unwrap()).unwrap();
        assert_eq!(effect_json(&exported), effect_json(&composite));
        std::fs::remove_file(import_path).unwrap();
        std::fs::remove_file(export_path).unwrap();
    }

    #[test]
    fn detects_duplicate_obs_frame_keys() {
        let frame = 123_456;
        assert!(!is_duplicate_frame(None, frame));
        assert!(is_duplicate_frame(Some(frame), frame));
        assert!(!is_duplicate_frame(Some(frame), 123_457));
    }

    #[test]
    fn copies_pitched_rows_without_padding() {
        let src = [
            1, 2, 3, 4, 5, 6, 7, 8, 90, 91, 92, 93, // row 1 + padding
            9, 10, 11, 12, 13, 14, 15, 16, 94, 95, 96, 97, // row 2 + padding
        ];
        let mut dst = [0; 16];
        assert!(copy_pitched_rgba(&src, 12, &mut dst, 2, 2));
        assert_eq!(dst, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(!copy_pitched_rgba(&src, 7, &mut dst, 2, 2));
    }

    #[test]
    fn restores_alpha_after_ntsc_processing() {
        let width = 64;
        let height = 48;
        let mut rgba = vec![0; width * height * 4];
        for (index, pixel) in rgba.chunks_exact_mut(4).enumerate() {
            pixel[0] = (index % 251) as u8;
            pixel[1] = (index % 239) as u8;
            pixel[2] = (index % 227) as u8;
            pixel[3] = (index % 256) as u8;
        }
        let expected_alpha: Vec<_> = rgba.chunks_exact(4).map(|pixel| pixel[3]).collect();
        let mut alpha = vec![0; width * height];
        assert!(save_alpha(&rgba, &mut alpha));

        let effect = presets::for_id(PresetId::Vhs);
        let context = ctx::Context::new();
        process_in_place::<Rgbx>(&context, &mut rgba, width * 4, width, height, &effect, 0);
        assert!(restore_alpha(&mut rgba, &alpha));

        let actual_alpha: Vec<_> = rgba.chunks_exact(4).map(|pixel| pixel[3]).collect();
        assert_eq!(actual_alpha, expected_alpha);
    }
}

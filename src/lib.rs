mod filter;
mod presets;
mod properties;
mod settings_io;

use std::sync::{Arc, Mutex, Weak};

use ntsc_rs::ctx;
use obs_wrapper::{
    log::Logger, obs_register_module, obs_string, obs_sys::OBS_SOURCE_CUSTOM_DRAW, prelude::*,
};

use filter::NtscFilter;

struct ObsNtscModule {
    context: ModuleContext,
    effect_context: Option<Arc<ctx::Context>>,
}

static EFFECT_CONTEXT: Mutex<Weak<ctx::Context>> = Mutex::new(Weak::new());

fn context_slot() -> std::sync::MutexGuard<'static, Weak<ctx::Context>> {
    EFFECT_CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn effect_context() -> Arc<ctx::Context> {
    context_slot()
        .upgrade()
        .expect("ntsc-rs context must exist while OBS creates filters")
}

impl Module for ObsNtscModule {
    fn new(context: ModuleContext) -> Self {
        let effect_context = Arc::new(ctx::Context::new());
        *context_slot() = Arc::downgrade(&effect_context);
        Self {
            context,
            effect_context: Some(effect_context),
        }
    }

    fn get_ctx(&self) -> &ModuleContext {
        &self.context
    }

    fn load(&mut self, load_context: &mut LoadContext) -> bool {
        // Best-effort logger init; ignore Err if a logger was somehow already set.
        let _ = Logger::new().with_promote_debug(true).init();

        let mut source = load_context
            .create_source_builder::<NtscFilter>()
            .enable_get_name()
            .enable_get_defaults()
            .enable_get_properties()
            .enable_update()
            .enable_video_render()
            .build();
        source.as_mut().output_flags |= OBS_SOURCE_CUSTOM_DRAW;
        load_context.register_source(source);
        log::info!("obs-ntsc loaded; synchronous filter registered");
        true
    }

    fn unload(&mut self) {
        // ntsc-rs's Rayon pool owns worker threads whose entry points live in
        // this shared object. Drop and join them before OBS calls dlclose.
        *context_slot() = Weak::new();
        self.effect_context.take();
        log::info!("obs-ntsc unloaded; ntsc-rs worker pool stopped");
    }

    fn name() -> ObsString {
        obs_string!("obs-ntsc")
    }

    fn description() -> ObsString {
        obs_string!("NTSC / VHS video artifact filter (ntsc-rs)")
    }

    fn author() -> ObsString {
        obs_string!("Adam Israel and contributors")
    }
}

obs_register_module!(ObsNtscModule);

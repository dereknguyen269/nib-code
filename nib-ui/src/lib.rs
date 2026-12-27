//! nib-ui: winit + wgpu + cosmic-text (glyphon) editor window.
//! Depends on `nib-core` for the buffer/selection/undo model; this crate
//! owns shaping (per visible line, cached), rendering, and input.

mod definition;
pub mod editor;
pub mod find;
mod gpu;
mod inline_input;
mod macos_open;
#[cfg(target_os = "macos")]
mod macos_settings;
#[cfg(target_os = "macos")]
mod macos_update;
mod quick_open;
mod safety;
mod session;
mod settings;
mod syntax;
mod terminal;
mod workspace;

use std::sync::OnceLock;
use std::time::Instant;

static T0: OnceLock<Instant> = OnceLock::new();
pub(crate) fn t0() -> Instant {
    *T0.get_or_init(Instant::now)
}
pub(crate) fn elapsed_ms() -> f64 {
    t0().elapsed().as_secs_f64() * 1000.0
}
pub(crate) fn mark(label: &str) {
    eprintln!("[{:9.3} ms] {}", elapsed_ms(), label);
}
pub(crate) fn bench_frames() -> Option<u32> {
    std::env::var("NIB_BENCH_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
}
pub(crate) fn perf_enabled() -> bool {
    std::env::var_os("NIB_PERF").is_some()
}

pub use editor::run;

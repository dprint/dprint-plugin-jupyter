pub mod configuration;
mod format_text;
mod python;
mod text_changes;

pub use format_text::FormatTextError;
pub use format_text::format_text;
pub use format_text::format_text_range;

#[cfg(feature = "wasm")]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm_plugin;

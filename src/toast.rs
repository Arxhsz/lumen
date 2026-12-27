//! "Text copied", in the corner with the other notifications.
use crate::image::copy_text;
use windows::core::Result;

/// Copies `text` to the clipboard and says so.
pub fn show(text: &str) -> Result<()> {
    let (symbol, message) = if text.is_empty() { ("\u{E946}", "No text found") } else { ("\u{E73E}", "Text copied") };
    if !text.is_empty() {
        crate::chime::play(crate::chime::Chime::Copy);
    }
    crate::hud::pill("Lumen pill", symbol, message, |window| if text.is_empty() { Ok(()) } else { copy_text(window, text) })
}

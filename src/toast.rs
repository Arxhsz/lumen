//! Small notice at the bottom of the screen that does not take focus.
use crate::draw::{rect, Dib, Painter};
use crate::image::copy_text;
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Copies `text` to the clipboard and says so.
pub fn show(text: &str) -> Result<()> {
    notice(text)
}

fn notice(text: &str) -> Result<()> {
    unsafe {
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"), w!("SnipText notice"), WS_POPUP, 0, 0, 0, 0, None, None, None, None,
        )?;
        let message = if text.is_empty() {
            "No text found"
        } else {
            copy_text(window, text)?;
            "Text copied"
        };

        let scale = GetDpiForSystem() as f32 / 96.0;
        let size = SIZE { cx: (180.0 * scale) as i32, cy: (44.0 * scale) as i32 };
        let dib = Dib::new(size.cx, size.cy)?;
        let painter = Painter::new(true)?;
        painter.begin(&dib, &dib.bounds())?;
        let area = rect(0.0, 0.0, size.cx as f32, size.cy as f32);
        painter.fill(area, 14.0 * scale, crate::hud::CARD, 0.97)?;
        let tick = if text.is_empty() { "\u{E946}" } else { "\u{E73E}" };
        painter.text(tick, rect(14.0 * scale, 0.0, 24.0 * scale, size.cy as f32), &painter.icons(14.0 * scale)?, true, 0xFFFFFF, 1.0)?;
        painter.text(message, area, &painter.font(14.0 * scale, false)?, true, 0xFFFFFF, 1.0)?;
        painter.end()?;

        let mut work = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut work as *mut RECT).cast()), Default::default())?;
        let position = POINT { x: work.right - size.cx - (16.0 * scale) as i32, y: crate::hud::free_spot(work, size.cy, (16.0 * scale) as i32) };
        // `t` runs from 0 (hidden) to 1 (in place).
        let draw = |t: f32| {
            let ease = 1.0 - (1.0 - t).powi(3);
            let at = POINT { x: position.x, y: position.y + ((1.0 - ease) * 18.0 * scale) as i32 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: (ease * 255.0) as u8,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                window, None, Some(&at), Some(&size), Some(dib.dc), Some(&POINT::default()),
                COLORREF(0), Some(&blend), ULW_ALPHA,
            )
        };
        draw(0.0)?;
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        for step in 1..=14 {
            draw(step as f32 / 14.0)?;
            std::thread::sleep(std::time::Duration::from_millis(14));
        }

        SetTimer(Some(window), 1, 1600, None);
        let mut next = MSG::default();
        while GetMessageW(&mut next, None, 0, 0).as_bool() {
            if next.message == WM_TIMER {
                break;
            }
            DispatchMessageW(&next);
        }
        for step in (0..14).rev() {
            draw(step as f32 / 14.0)?;
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        DestroyWindow(window)
    }
}

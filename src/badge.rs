//! The logo in the corner while clipping is on. Clicks go straight through it,
//! and it never appears in recordings or screenshots.
use crate::draw::{rect, Dib, Painter};
use windows::core::{w, Result};
use windows::Win32::Foundation::SIZE as SIZE_;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: f32 = 30.0;

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(window, message, wparam, lparam)
}

/// Keeps the logo up until the program ends.
pub fn show() {
    std::thread::spawn(|| {
        if let Err(error) = run() {
            crate::log(&format!("clipping logo: {}", error.message()));
        }
    });
}

fn run() -> Result<()> {
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.0;
        let side = (SIZE * scale) as i32;
        let mut work = RECT::default();
        crate::hud::corner(&mut work)?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenBadge"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // Layered and transparent is what lets clicks reach whatever is under it.
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            class.lpszClassName, w!("Lumen clipping"), WS_POPUP,
            work.right - side - 16, work.top + 16, side, side, None, None, Some(instance), None,
        )?;
        let painter = Painter::new(true)?;
        let dib = Dib::new(side, side)?;
        painter.begin(&dib, &dib.bounds())?;
        painter.target.Clear(None);
        // A dark edge, so the white logo shows on white pages too.
        painter.fill(rect(0.0, 0.0, side as f32, side as f32), side as f32 / 2.0, 0x000000, 0.7)?;
        painter.logo(6.0 * scale, 6.0 * scale, 18.0 * scale)?;
        painter.end()?;
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let size = SIZE_ { cx: side, cy: side };
        UpdateLayeredWindow(window, None, None, Some(&size), Some(dib.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)?;
        let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

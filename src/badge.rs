//! The logo in the corner while clipping is on. Clicks go straight through it,
//! and it never appears in recordings or screenshots.
use crate::draw::{Dib, Painter};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{w, Result};
use windows::Win32::Foundation::SIZE as SIZE_;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: f32 = 40.0; // the window, with room round the logo for its glow
const LOGO: f32 = 28.0;
const FAINT: f32 = 0.42; // how solid it is at rest
const EVERY: u64 = 6000; // milliseconds between glints
const GLINT: f32 = 1.1; // how long one lasts

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(window, message, wparam, lparam)
}

/// How far into a glint both logos are, going by the PC's own clock so they
/// shine together. They only shine while clipping is really recording.
pub fn glint() -> f32 {
    if !crate::clip::writing() {
        return GLINT; // at rest
    }
    unsafe { (GetTickCount64() % EVERY) as f32 / 1000.0 }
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
        let mut dib = Dib::new(side, side)?;
        draw(window, &painter, &mut dib, scale, GLINT)?;
        let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        // It makes way while a video is being recorded, countdown included, so
        // the two indicators are never up together.
        SetTimer(Some(window), 1, 100, None);
        let mut hidden = false;
        let mut glinting = false;
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_TIMER {
                if crate::record::running() != hidden {
                    hidden = !hidden;
                    let _ = ShowWindow(window, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                let time = glint();
                // Drawn only while a glint runs, and once more to come to rest.
                let now = !hidden && time < GLINT;
                if now || glinting {
                    if now != glinting {
                        SetTimer(Some(window), 1, if now { 33 } else { 100 }, None);
                    }
                    glinting = now;
                    let _ = draw(window, &painter, &mut dib, scale, if now { time } else { GLINT });
                }
            }
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

/// The logo, `time` seconds into a glint: faint at rest, brighter as the light passes.
unsafe fn draw(window: HWND, painter: &Painter, dib: &mut Dib, scale: f32, time: f32) -> Result<()> {
    painter.begin(dib, &dib.bounds())?;
    painter.target.Clear(None);
    let inset = (SIZE - LOGO) / 2.0 * scale;
    painter.glare(inset, inset, LOGO * scale, time)?;
    painter.end()?;
    // A soft dark edge, so the white logo can still be seen on a white page.
    let (width, height) = (dib.width as usize, dib.height as usize);
    let pixels = dib.pixels();
    let light: Vec<u8> = pixels.chunks_exact(4).map(|p| p[3]).collect();
    for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % width, i / width);
        let mut near = 0u32;
        for ny in y.saturating_sub(1)..(y + 2).min(height) {
            for nx in x.saturating_sub(1)..(x + 2).min(width) {
                near += light[ny * width + nx] as u32;
            }
        }
        let shade = (near / 6).min(150);
        pixel[3] = (pixel[3] as u32 + shade * (255 - pixel[3] as u32) / 255) as u8;
    }
    let lift = (time / GLINT).clamp(0.0, 1.0);
    let lift = (lift * std::f32::consts::PI).sin().max(0.0);
    let solid = ((FAINT + (0.95 - FAINT) * lift) * 255.0) as u8;
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: solid, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
    let size = SIZE_ { cx: width as i32, cy: height as i32 };
    UpdateLayeredWindow(window, None, None, Some(&size), Some(dib.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)
}

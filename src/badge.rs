//! The logo in the corner while clipping is on. Clicking it saves a clip, as
//! the key does, and it never appears in recordings or screenshots. It comes
//! fully alive when Lumen hears its name, clipping or not.
use crate::draw::{Dib, Painter};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{w, Result};
use windows::Win32::Foundation::SIZE as SIZE_;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: f32 = 40.0; // the window, with room round the logo for its glow
const LOGO: f32 = 28.0;
const FAINT: f32 = 0.42; // how solid it is at rest
const EVERY: u64 = 6000; // milliseconds between glints
const GLINT: f32 = 1.1; // how long one lasts

const FLASH: u64 = 800; // how long a click shows, in milliseconds
static CLICKED: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        // The game or program in front keeps the keyboard.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // Held and moved, the logo is dragged; let go where it was, it saves a clip.
        WM_LBUTTONDOWN => {
            let (mut from, mut at) = (POINT::default(), RECT::default());
            if GetCursorPos(&mut from).is_ok() && GetWindowRect(window, &mut at).is_ok() {
                HELD.set(Some((from, POINT { x: at.left, y: at.top }, false)));
                SetCapture(window);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut now = POINT::default();
            if let Some((from, at, dragged)) = HELD.get().filter(|_| GetCursorPos(&mut now).is_ok()) {
                let (x, y) = (now.x - from.x, now.y - from.y);
                // A little give, so a shaky click is still a click.
                if dragged || x.abs() > 5 || y.abs() > 5 {
                    HELD.set(Some((from, at, true)));
                    let _ = SetWindowPos(window, None, at.x + x, at.y + y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let held = HELD.take();
            let _ = ReleaseCapture();
            match held {
                Some((_, _, true)) => remember(window),
                // Once per flash, so a double click is one clip.
                Some(_) if flash().is_none() && crate::clip::is_running() => {
                    CLICKED.store(GetTickCount64(), Ordering::Relaxed);
                    crate::clip::save_now();
                    SetTimer(Some(window), 1, 16, None);
                }
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

thread_local! {
    /// While the button is down: where the mouse and the logo were, and whether
    /// it has been dragged.
    static HELD: Cell<Option<(POINT, POINT, bool)>> = const { Cell::new(None) };
}

fn place_file() -> Option<std::path::PathBuf> {
    crate::config::data_folder().ok().map(|f| f.join("logo-place.txt"))
}

/// Keeps where the logo was dragged to.
unsafe fn remember(window: HWND) {
    let mut at = RECT::default();
    if let (Ok(()), Some(file)) = (GetWindowRect(window, &mut at), place_file()) {
        let _ = std::fs::write(file, format!("{} {}", at.left, at.top));
    }
}

/// Where it was last left, if that is still on a screen.
unsafe fn remembered(side: i32) -> Option<POINT> {
    let text = std::fs::read_to_string(place_file()?).ok()?;
    let (x, y) = text.trim().split_once(' ')?;
    let at = POINT { x: x.parse().ok()?, y: y.parse().ok()? };
    let middle = POINT { x: at.x + side / 2, y: at.y + side / 2 };
    (!MonitorFromPoint(middle, MONITOR_DEFAULTTONULL).is_invalid()).then_some(at)
}

/// How white the logo is after a click: all the way, then fading back.
fn flash() -> Option<f32> {
    let clicked = CLICKED.load(Ordering::Relaxed);
    let since = unsafe { GetTickCount64() }.saturating_sub(clicked);
    (clicked != 0 && since < FLASH).then(|| ((FLASH - since) as f32 / (FLASH / 2) as f32).min(1.0))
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
/// `clipping` false: it shows only while Lumen is listening.
pub fn show(clipping: bool) {
    std::thread::spawn(move || {
        if let Err(error) = run(clipping) {
            crate::log(&format!("clipping logo: {}", error.message()));
        }
    });
}

fn run(clipping: bool) -> Result<()> {
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.0;
        let side = (SIZE * scale) as i32;
        let mut work = RECT::default();
        crate::hud::corner(&mut work)?;
        // A little in from the top right corner, until it is dragged elsewhere.
        let gap = (8.0 * scale) as i32;
        let at = remembered(side).unwrap_or(POINT { x: work.right - side - gap, y: work.top + gap });
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenBadge"),
            hCursor: LoadCursorW(None, IDC_HAND)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        // Only the round logo takes clicks; the clear corners let them through.
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.lpszClassName, w!("Lumen clipping"), WS_POPUP,
            at.x, at.y, side, side, None, None, Some(instance), None,
        )?;
        let painter = Painter::new(true)?;
        let mut dib = Dib::new(side, side)?;
        draw(window, &painter, &mut dib, scale, GLINT, false)?;
        let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
        if clipping {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
        // It makes way while a video is being recorded, countdown included, so
        // the two indicators are never up together.
        SetTimer(Some(window), 1, 100, None);
        let mut hidden = !clipping;
        let mut glinting = false;
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_TIMER {
                crate::hud::raise(window);
                let listening = crate::voice::listening();
                // With clipping on, its own logo is there to show it.
                let hide = if clipping { crate::record::running() } else { !listening || crate::clip::is_running() };
                if hide != hidden {
                    hidden = hide;
                    let _ = ShowWindow(window, if hidden { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
                // While listening the light goes round again and again.
                let time = if listening { (GetTickCount64() % 1300) as f32 / 1000.0 } else { glint() };
                // Drawn only while a glint or a click shows, and once more to rest.
                let now = !hidden && (listening || time < GLINT || flash().is_some());
                if now || glinting {
                    if now != glinting {
                        SetTimer(Some(window), 1, if now { 33 } else { 100 }, None);
                    }
                    glinting = now;
                    let _ = draw(window, &painter, &mut dib, scale, if now { time } else { GLINT }, listening);
                }
            }
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

/// The logo, `time` seconds into a glint: faint at rest, brighter as the light passes.
unsafe fn draw(window: HWND, painter: &Painter, dib: &mut Dib, scale: f32, time: f32, listening: bool) -> Result<()> {
    painter.begin(dib, &dib.bounds())?;
    painter.target.Clear(None);
    let lit = flash().unwrap_or(0.0);
    let half = SIZE / 2.0 * scale;
    // All but invisible, so the whole circle can be clicked; white on a click.
    painter.round(crate::draw::rect(0.0, 0.0, half * 2.0, half * 2.0), half, 0xFFFFFF, 0.008 + 0.3 * lit)?;
    // A white ring of light that breathes while it listens.
    if listening {
        let beat = (GetTickCount64() % 900) as f32 / 900.0;
        let breathe = 0.5 - 0.5 * (beat * std::f32::consts::TAU).cos();
        let reach = half * (0.72 + 0.28 * breathe);
        painter.round(crate::draw::rect(half - reach, half - reach, reach * 2.0, reach * 2.0), reach, 0xFFFFFF, 0.12 + 0.2 * breathe)?;
    }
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
    let rest = FAINT + (0.95 - FAINT) * lift;
    let solid = if listening { 255 } else { ((rest + (1.0 - rest) * lit) * 255.0) as u8 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: solid, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
    let size = SIZE_ { cx: width as i32, cy: height as i32 };
    UpdateLayeredWindow(window, None, None, Some(&size), Some(dib.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)
}

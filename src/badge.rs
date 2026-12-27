//! The small pill that shows clipping is on, with buttons for Lumen and its
//! menu. It can be dragged anywhere and never appears in recordings.
use crate::draw::{rect, Dib, Painter};
use std::cell::RefCell;
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

const WIDTH: f32 = 164.0;
const HEIGHT: f32 = 36.0;
const OPEN: f32 = 96.0; // where the two buttons start
const MORE: f32 = 128.0;

struct State {
    painter: Painter,
    scale: f32,
    hover: Option<usize>,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

fn button(x: f32) -> Option<usize> {
    match x {
        x if (OPEN..OPEN + 30.0).contains(&x) => Some(0),
        x if (MORE..MORE + 30.0).contains(&x) => Some(1),
        _ => None,
    }
}

impl State {
    fn paint(&self, dc: HDC) -> Result<()> {
        let s = self.scale;
        let dib = Dib::new((WIDTH * s) as i32, (HEIGHT * s) as i32)?;
        let painter = &self.painter;
        let r = |x: f32, y: f32, w: f32, h: f32| rect(x * s, y * s, w * s, h * s);
        painter.begin(&dib, &dib.bounds())?;
        painter.fill(r(0.0, 0.0, WIDTH, HEIGHT), 0.0, 0x121212, 1.0)?;
        painter.fill(r(13.0, 14.0, 8.0, 8.0), 4.0 * s, 0xFFFFFF, 1.0)?;
        painter.text("Clipping", r(29.0, 0.0, 64.0, HEIGHT), &painter.font(12.0 * s, true)?, false, 0xFFFFFF, 0.95)?;
        for (i, x) in [OPEN, MORE].into_iter().enumerate() {
            let lit = if self.hover == Some(i) { 0.22 } else { 0.08 };
            painter.fill(r(x, 4.0, 30.0, 28.0), 14.0 * s, 0xFFFFFF, lit)?;
        }
        painter.logo((OPEN + 8.0) * s, 11.0 * s, 14.0 * s)?;
        painter.text("\u{E712}", r(MORE, 4.0, 30.0, 28.0), &painter.icons(14.0 * s)?, true, 0xFFFFFF, 1.0)?;
        painter.end()?;
        unsafe { BitBlt(dc, 0, 0, (WIDTH * s) as i32, (HEIGHT * s) as i32, Some(dib.dc), 0, 0, SRCCOPY) }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let mut clicked = None;
    let handled = STATE.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let _ = state.paint(dc);
                let _ = EndPaint(window, &paint);
            }
            // Anywhere but the buttons can be dragged.
            WM_NCHITTEST => {
                let mut at = POINT { x, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(window, &mut at);
                let on = button(at.x as f32 / state.scale).is_some();
                return Some(LRESULT(if on { HTCLIENT } else { HTCAPTION } as isize));
            }
            WM_MOUSEACTIVATE => return Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let now = (message == WM_MOUSEMOVE).then(|| button(x as f32 / state.scale)).flatten();
                if now != state.hover {
                    state.hover = now;
                    let _ = InvalidateRect(Some(window), None, false);
                }
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut track);
            }
            WM_LBUTTONUP => clicked = button(x as f32 / state.scale),
            _ => return None,
        }
        Some(LRESULT(0))
    });
    // The menu has a message loop of its own, so the state is free by now.
    match clicked {
        Some(0) => crate::start(Some("--app")),
        Some(1) => {
            let items = vec![(1, '\u{E8A7}', "Open Lumen"), (2, '\u{E713}', "Clip settings"), (3, '\u{E71A}', "Stop clipping")];
            match crate::menu::popup(items) {
                1 => crate::start(Some("--app")),
                2 => crate::app::open_at(3),
                3 => crate::clip::turn_off(),
                _ => {}
            }
        }
        _ => {}
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

/// Keeps the pill up until the program ends.
pub fn show() {
    std::thread::spawn(|| {
        if let Err(error) = run() {
            crate::log(&format!("clipping pill: {}", error.message()));
        }
    });
}

fn run() -> Result<()> {
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
        let mut work = RECT::default();
        crate::hud::corner(&mut work)?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenBadge"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        STATE.with(|c| -> Result<()> {
            *c.borrow_mut() = Some(State { painter: Painter::new(false)?, scale, hover: None });
            Ok(())
        })?;
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.lpszClassName, w!("Lumen clipping"), WS_POPUP,
            work.right - width - 16, work.top + 16, width, height, None, None, Some(instance), None,
        )?;
        // Left out of screenshots, videos and clips (tests need to see it).
        if std::env::var_os("LUMEN_SCREEN").is_none() {
            let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
        }
        let round = DWMWCP_ROUND.0;
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&round as *const i32).cast(), 4);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

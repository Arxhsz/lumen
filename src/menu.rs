//! A right-click menu that looks like the rest of Lumen.
use crate::draw::{rect, Dib, Painter};
use std::cell::RefCell;
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

const WIDTH: f32 = 204.0;
const ROW: f32 = 36.0;
const EDGE: f32 = 6.0;

/// The number to return, an icon and the words.
pub type Item = (u32, char, &'static str);

struct State {
    painter: Painter,
    items: Vec<Item>,
    scale: f32,
    hover: Option<usize>,
    chosen: u32,
    done: bool,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

impl State {
    fn row(&self, y: f32) -> Option<usize> {
        let i = ((y / self.scale - EDGE) / ROW).floor();
        (i >= 0.0 && (i as usize) < self.items.len()).then_some(i as usize)
    }

    fn paint(&self, window: HWND, dc: HDC) -> Result<()> {
        let mut client = RECT::default();
        unsafe { GetClientRect(window, &mut client)? };
        let dib = Dib::new(client.right, client.bottom)?;
        let (s, painter) = (self.scale, &self.painter);
        painter.begin(&dib, &dib.bounds())?;
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x161616, 1.0)?;
        let body = painter.font(12.5 * s, false)?;
        for (i, (_, glyph, label)) in self.items.iter().enumerate() {
            let y = (EDGE + i as f32 * ROW) * s;
            if self.hover == Some(i) {
                painter.fill(rect(EDGE * s, y + 2.0 * s, (WIDTH - 2.0 * EDGE) * s, (ROW - 4.0) * s), 8.0 * s, 0xFFFFFF, 0.12)?;
            }
            painter.text(&glyph.to_string(), rect(14.0 * s, y, 26.0 * s, ROW * s), &painter.icons(14.0 * s)?, true, 0xFFFFFF, 0.95)?;
            painter.text(label, rect(48.0 * s, y, (WIDTH - 56.0) * s, ROW * s), &body, false, 0xFFFFFF, 0.95)?;
        }
        painter.end()?;
        unsafe { BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY) }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = STATE.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let _ = state.paint(window, dc);
                let _ = EndPaint(window, &paint);
            }
            WM_MOUSEMOVE => {
                let now = state.row(y);
                if now != state.hover {
                    state.hover = now;
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                if let Some(i) = state.row(y) {
                    (state.chosen, state.done) = (state.items[i].0, true);
                }
            }
            // Clicking anywhere else closes it.
            WM_ACTIVATE if wparam.0 & 0xFFFF == 0 => state.done = true,
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => state.done = true,
            WM_CLOSE => state.done = true,
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

/// Shows the menu at the mouse. The number of the choice, or 0 for none.
pub fn popup(items: Vec<Item>) -> u32 {
    show(items).unwrap_or(0)
}

fn show(items: Vec<Item>) -> Result<u32> {
    unsafe {
        if STATE.with(|c| c.borrow().is_some()) {
            return Ok(0);
        }
        let scale = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((WIDTH * scale) as i32, ((items.len() as f32 * ROW + 2.0 * EDGE) * scale) as i32);
        let mut at = POINT::default();
        GetCursorPos(&mut at)?;
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info);
        let work = info.rcWork;
        // Opens towards wherever there is room.
        let x = if at.x + width > work.right { at.x - width } else { at.x }.max(work.left);
        let y = if at.y + height > work.bottom { at.y - height } else { at.y }.clamp(work.top, work.bottom - height);

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenMenu"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let state = State { painter: Painter::new(false)?, items, scale, hover: None, chosen: 0, done: false };
        STATE.with(|c| *c.borrow_mut() = Some(state));
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class.lpszClassName, w!("Lumen menu"), WS_POPUP, x, y, width, height,
            None, None, Some(instance), None,
        )?;
        let round = DWMWCP_ROUND.0;
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&round as *const i32).cast(), 4);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        let mut message = MSG::default();
        while !STATE.with(|c| c.borrow().as_ref().is_none_or(|s| s.done)) && GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
        let chosen = STATE.with(|c| c.borrow_mut().take()).map_or(0, |s| s.chosen);
        DestroyWindow(window)?;
        Ok(chosen)
    }
}

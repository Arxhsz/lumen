//! The result window: Mica background, soft cards and Windows' own title bar.
use crate::draw::{rect, Dib, Painter};
use crate::image::{copy_text, Shot};
use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{SetWindowTheme, MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

const TEXT_READY: u32 = WM_APP + 1;
const CARD: u32 = 0x141414;
const WHITE: u32 = 0xFFFFFF;
const TITLE: f32 = 40.0; // height of the title bar
const GLYPHS: [&str; 6] = ["\u{E8C8}", "\u{E8B9}", "\u{E7A8}", "\u{E838}", "\u{E722}", "\u{E8A9}"]; // copy, picture, crop, folder, camera, grid
const BUTTONS: [&str; 6] = ["Copy text", "Copy image", "Crop", "Folder", "New snip", "Open Lumen"];
// What each button does, shown once the mouse rests on it. The last three are the title bar's.
const TIPS: [&str; 9] = [
    "All of it, or what you highlight", "Copy the picture", "Keep just a part", "Show the file", "Take another",
    "All your screenshots", "Minimise", "Maximise", "Close",
];
const EM_GETSEL: u32 = 0x00B0;

struct State {
    shot: Shot,
    path: String,
    painter: Painter,
    edit: HWND,
    brush: HBRUSH,
    font: HFONT,
    hover: Option<usize>,
    rested: bool, // the mouse has stayed on that button
    pressed: Option<usize>,
    done: Option<usize>, // button that last succeeded
    again: bool,
    cropping: bool,
    from: Option<(f32, f32)>, // where the crop box was started
    to: (f32, f32),
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

struct Layout {
    scale: f32,
    header: D2D_RECT_F,
    caption: [D2D_RECT_F; 3], // minimise, maximise, close
    picture: D2D_RECT_F,
    buttons: [D2D_RECT_F; 6],
    text: D2D_RECT_F,
}

fn layout(window: HWND) -> Layout {
    let mut client = RECT::default();
    let scale = unsafe {
        let _ = GetClientRect(window, &mut client);
        GetDpiForWindow(window) as f32 / 96.0
    };
    let (width, height) = (client.right as f32, client.bottom as f32);
    let margin = 20.0 * scale;
    let inner = width - 2.0 * margin;
    let header = rect(margin, TITLE * scale, inner, 62.0 * scale);
    let caption = std::array::from_fn(|i| rect(width - (3 - i) as f32 * 46.0 * scale, 0.0, 46.0 * scale, TITLE * scale));
    let body = (height - header.bottom - 36.0 * scale - 2.0 * 14.0 * scale - margin).max(0.0);
    let picture = rect(margin, header.bottom, inner, body * 0.56);
    let top = picture.bottom + 14.0 * scale;
    let gap = 8.0 * scale;
    let each = (inner - 5.0 * gap) / 6.0;
    let buttons = std::array::from_fn(|i| rect(margin + i as f32 * (each + gap), top, each, 36.0 * scale));
    let text = rect(margin, top + 50.0 * scale, inner, body * 0.44);
    Layout { scale, header, caption, picture, buttons, text }
}

/// Where the screenshot is drawn inside its card.
fn placed(card: D2D_RECT_F, scale: f32, shot: &Shot) -> D2D_RECT_F {
    let pad = 12.0 * scale;
    let (room_w, room_h) = (card.right - card.left - 2.0 * pad, card.bottom - card.top - 2.0 * pad);
    let fit = (room_w / shot.width as f32).min(room_h / shot.height as f32).min(1.0).max(0.0);
    let (w, h) = (shot.width as f32 * fit, shot.height as f32 * fit);
    rect(card.left + pad + (room_w - w) / 2.0, card.top + pad + (room_h - h) / 2.0, w, h)
}

impl State {
    /// The boxed part of the picture, in its own pixels. `None` if too small.
    fn cropped(&self, window: HWND) -> Option<Shot> {
        let l = layout(window);
        let area = placed(l.picture, l.scale, &self.shot);
        let (from, to) = (self.from?, self.to);
        let scale = self.shot.width as f32 / (area.right - area.left).max(1.0);
        let x = |v: f32| ((v - area.left) * scale).clamp(0.0, self.shot.width as f32) as u32;
        let y = |v: f32| ((v - area.top) * scale).clamp(0.0, self.shot.height as f32) as u32;
        let (left, right) = (x(from.0.min(to.0)), x(from.0.max(to.0)));
        let (top, bottom) = (y(from.1.min(to.1)), y(from.1.max(to.1)));
        if right < left + 8 || bottom < top + 8 {
            return None;
        }
        let row = self.shot.width as usize * 4;
        let pixels = (top..bottom)
            .flat_map(|line| &self.shot.pixels[line as usize * row + left as usize * 4..line as usize * row + right as usize * 4])
            .copied()
            .collect();
        Some(Shot { width: right - left, height: bottom - top, pixels })
    }

    fn paint(&mut self, window: HWND, dc: HDC) -> Result<()> {
        let mut client = RECT::default();
        unsafe { GetClientRect(window, &mut client)? };
        if client.right <= 0 || client.bottom <= 0 {
            return Ok(());
        }
        let dib = Dib::new(client.right, client.bottom)?; // starts transparent: Mica shows
        let l = layout(window);
        let s = l.scale;
        let painter = &self.painter;
        painter.begin(&dib, &dib.bounds())?;
        // Black glass over the blurred desktop.
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x000000, 0.66)?;
        let icons = painter.icons(10.0 * s)?;
        for (i, area) in l.caption.iter().enumerate() {
            let maximised = unsafe { IsZoomed(window) }.as_bool();
            let glyph = ["\u{E921}", if maximised { "\u{E923}" } else { "\u{E922}" }, "\u{E8BB}"][i];
            if self.hover == Some(BUTTONS.len() + i) {
                let (rgb, alpha) = if i == 2 { (0xC42B1C, 1.0) } else { (WHITE, 0.1) };
                painter.fill(*area, 0.0, rgb, alpha)?;
            }
            painter.text(glyph, *area, &icons, true, WHITE, 1.0)?;
        }
        painter.text("Lumen", rect(42.0 * s, 0.0, 200.0 * s, TITLE * s), &painter.font(13.0 * s, true)?, false, WHITE, 1.0)?;

        let title = D2D_RECT_F { bottom: l.header.top + 40.0 * s, ..l.header };
        painter.text("Screenshot", title, &painter.font(24.0 * s, true)?, false, 0xFFFFFF, 1.0)?;
        let sub = D2D_RECT_F { top: title.bottom - 2.0 * s, bottom: title.bottom + 16.0 * s, ..l.header };
        let note = format!("{} \u{00D7} {}  \u{00B7}  saved in your screenshots", self.shot.width, self.shot.height);
        painter.text(&note, sub, &painter.font(12.0 * s, false)?, false, 0xFFFFFF, 0.62)?;

        painter.fill(l.picture, 8.0 * s, WHITE, 0.06)?;
        let pad = 12.0 * s;
        let place = placed(l.picture, s, &self.shot);
        if l.picture.bottom - l.picture.top > 2.0 * pad {
            let size = D2D_SIZE_U { width: self.shot.width, height: self.shot.height };
            let properties = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            unsafe {
                // Fails only for pictures larger than the graphics card allows.
                if let Ok(bitmap) = painter.target.CreateBitmap(size, Some(self.shot.pixels.as_ptr().cast()), self.shot.width * 4, &properties) {
                    painter.target.DrawBitmap(&bitmap, Some(&place), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                }
            }
        }

        if let Some(from) = self.from {
            let (x, y) = (from.0.min(self.to.0), from.1.min(self.to.1));
            let (w, h) = ((from.0 - self.to.0).abs(), (from.1 - self.to.1).abs());
            painter.fill(rect(x, y, w, h), 0.0, WHITE, 0.18)?;
            for edge in [rect(x, y, w, 2.0 * s), rect(x, y + h - 2.0 * s, w, 2.0 * s), rect(x, y, 2.0 * s, h), rect(x + w - 2.0 * s, y, 2.0 * s, h)] {
                painter.fill(edge, 0.0, WHITE, 1.0)?;
            }
        }

        let font = painter.font(12.5 * s, false)?;
        let glyphs = painter.icons(14.0 * s)?;
        for (i, area) in l.buttons.iter().enumerate() {
            let lit = if self.pressed == Some(i) { 2 } else if self.hover == Some(i) { 1 } else { 0 };
            // "Copy text" is solid white, the rest are glass.
            let (alpha, ink) = if i == 0 { ([1.0, 0.86, 0.72][lit], 0x000000) } else { ([0.08, 0.16, 0.05][lit], WHITE) };
            painter.fill(*area, 6.0 * s, WHITE, alpha)?;
            let done = self.done == Some(i);
            let glyph = if done { "\u{E73E}" } else { GLYPHS[i] };
            let label = if done { "Copied" } else if i == 2 && self.cropping { "Drag on it" } else { BUTTONS[i] };
            // The icon and its words are centred together.
            let start = (area.left + area.right - 24.0 * s - painter.width(label, &font)) / 2.0;
            let left = D2D_RECT_F { left: start, right: start + 20.0 * s, ..*area };
            painter.text(glyph, left, &glyphs, true, ink, 1.0)?;
            painter.text(label, D2D_RECT_F { left: start + 24.0 * s, ..*area }, &font, false, ink, 1.0)?;
        }

        painter.fill(l.text, 8.0 * s, CARD, 1.0)?;
        painter.logo(14.0 * s, 11.0 * s, 18.0 * s)?;
        if let Some(i) = self.hover.filter(|_| self.rested && self.from.is_none()) {
            let area = l.buttons.iter().chain(&l.caption).nth(i).copied().unwrap_or_default();
            let small = painter.font(11.0 * s, false)?;
            let wide = painter.width(TIPS[i], &small) + 18.0 * s;
            let x = ((area.left + area.right - wide) / 2.0).clamp(6.0 * s, client.right as f32 - wide - 6.0 * s);
            let tip = rect(x, area.bottom + 3.0 * s, wide, 20.0 * s);
            painter.fill(tip, 6.0 * s, 0x2A2A2A, 1.0)?;
            painter.text(TIPS[i], tip, &small, true, WHITE, 1.0)?;
        }
        painter.end()?;
        unsafe { BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY) }
    }

    fn arrange(&mut self, window: HWND) {
        let l = layout(window);
        let pad = 10.0 * l.scale;
        unsafe {
            let _ = MoveWindow(
                self.edit,
                (l.text.left + pad) as i32,
                (l.text.top + pad) as i32,
                (l.text.right - l.text.left - 2.0 * pad).max(0.0) as i32,
                (l.text.bottom - l.text.top - 2.0 * pad).max(0.0) as i32,
                true,
            );
            let _ = InvalidateRect(Some(window), None, false);
        }
    }

    fn set_text(&self, text: &str) {
        unsafe {
            let _ = SetWindowTextW(self.edit, &HSTRING::from(text));
        }
    }

    fn click(&mut self, window: HWND, button: usize) {
        match button {
            0 => unsafe {
                // Copies the highlighted part if there is one, otherwise everything.
                let selection = SendMessageW(self.edit, EM_GETSEL, None, None).0 as u32;
                let copied = if selection & 0xFFFF != selection >> 16 {
                    SendMessageW(self.edit, WM_COPY, None, None);
                    true
                } else {
                    let mut buffer = vec![0u16; GetWindowTextLengthW(self.edit) as usize + 1];
                    let length = GetWindowTextW(self.edit, &mut buffer) as usize;
                    length > 0 && copy_text(window, &String::from_utf16_lossy(&buffer[..length])).is_ok()
                };
                self.done = copied.then_some(0);
                if copied {
                    crate::chime::play(crate::chime::Chime::Copy);
                }
            },
            1 => {
                self.done = self.shot.copy(window).is_ok().then_some(1);
                if self.done.is_some() {
                    crate::chime::play(crate::chime::Chime::Copy);
                }
            }
            2 => self.cropping = !self.cropping,
            3 => {
                let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", self.path)).spawn();
            }
            4 => self.again = true,
            _ => {
                // This window stays on top; step aside so Lumen is not hidden behind it.
                unsafe {
                    let _ = SetWindowPos(window, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
                }
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).arg("--app").spawn();
                }
            }
        }
    }
}

fn button_at(window: HWND, lparam: LPARAM) -> Option<usize> {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let l = layout(window);
    l.buttons.iter().chain(&l.caption).position(|b| x >= b.left && x < b.right && y >= b.top && y < b.bottom)
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // The whole window is ours to draw, title bar included.
    if message == WM_NCCALCSIZE && wparam.0 != 0 {
        let area = &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
        let top = area.top;
        let result = DefWindowProcW(window, message, wparam, lparam);
        // A maximised window hangs past the screen edge by its border.
        let border = if IsZoomed(window).as_bool() { GetSystemMetrics(SM_CYSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER) } else { 0 };
        area.top = top + border;
        return result;
    }
    if message == WM_NCHITTEST {
        let hit = DefWindowProcW(window, message, wparam, lparam);
        if hit.0 != HTCLIENT as isize {
            return hit;
        }
        let mut at = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
        let _ = ScreenToClient(window, &mut at);
        let l = layout(window);
        let edge = (6.0 * l.scale) as i32;
        let zone = if at.y < edge && !IsZoomed(window).as_bool() {
            HTTOP
        } else if (at.y as f32) < TITLE * l.scale && (at.x as f32) < l.caption[0].left {
            HTCAPTION
        } else {
            HTCLIENT
        };
        return LRESULT(zone as isize);
    }
    if message == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    if message == WM_GETMINMAXINFO {
        let info = &mut *(lparam.0 as *mut MINMAXINFO);
        let s = GetDpiForWindow(window) as f32 / 96.0;
        info.ptMinTrackSize = POINT { x: (700.0 * s) as i32, y: (460.0 * s) as i32 };
        return LRESULT(0);
    }
    let mut close = false;
    let handled = STATE.with(|cell| {
        // Messages sent while the state is in use fall through to the default.
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let _ = state.paint(window, dc);
                let _ = EndPaint(window, &paint);
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_SIZE => state.arrange(window),
            WM_MOUSEMOVE => {
                if state.from.is_some() {
                    state.to = ((lparam.0 & 0xFFFF) as i16 as f32, ((lparam.0 >> 16) & 0xFFFF) as i16 as f32);
                    let _ = InvalidateRect(Some(window), None, false);
                }
                let now = button_at(window, lparam);
                if now != state.hover {
                    state.hover = now;
                    state.rested = false;
                    if now.is_some() {
                        SetTimer(Some(window), 1, 500, None);
                    }
                    let _ = InvalidateRect(Some(window), None, false);
                }
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut track);
            }
            WM_TIMER => {
                let _ = KillTimer(Some(window), 1);
                state.rested = true;
                let _ = InvalidateRect(Some(window), None, false);
            }
            // Alt+Tab or a prompt took the mouse: forget the half drawn box.
            WM_CAPTURECHANGED => {
                state.from = None;
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_MOUSELEAVE => {
                state.hover = None;
                state.pressed = None;
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_LBUTTONDOWN => {
                state.pressed = button_at(window, lparam);
                let l = layout(window);
                let area = placed(l.picture, l.scale, &state.shot);
                let at = ((lparam.0 & 0xFFFF) as i16 as f32, ((lparam.0 >> 16) & 0xFFFF) as i16 as f32);
                if state.cropping && at.0 >= area.left && at.0 < area.right && at.1 >= area.top && at.1 < area.bottom {
                    (state.from, state.to) = (Some(at), at);
                    SetCapture(window);
                }
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_LBUTTONUP => {
                let pressed = state.pressed.take();
                if state.from.is_some() {
                    let _ = ReleaseCapture();
                    // The cut-out is saved as a new screenshot and takes this window's place.
                    if let Some(shot) = state.cropped(window) {
                        let saved = crate::image::new_path().and_then(|path| shot.save_png(&path).map(|()| path));
                        if let (Ok(path), Ok(exe)) = (saved, std::env::current_exe()) {
                            let _ = std::process::Command::new(exe).arg("--open").arg(path).spawn();
                        }
                        state.cropping = false;
                    }
                    state.from = None;
                }
                if let Some(button) = button_at(window, lparam).filter(|b| Some(*b) == pressed) {
                    match button {
                        6 => {
                            let _ = ShowWindowAsync(window, SW_MINIMIZE);
                        }
                        7 => {
                            let _ = ShowWindowAsync(window, if IsZoomed(window).as_bool() { SW_RESTORE } else { SW_MAXIMIZE });
                        }
                        8 => close = true,
                        _ => {
                            state.click(window, button);
                            close = state.again;
                        }
                    }
                }
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_CTLCOLOREDIT => {
                let dc = HDC(wparam.0 as *mut _);
                SetTextColor(dc, COLORREF(0x00FFFFFF));
                SetBkColor(dc, COLORREF(bgr(CARD)));
                return Some(LRESULT(state.brush.0 as isize));
            }
            TEXT_READY => {
                let text = Box::from_raw(lparam.0 as *mut String);
                state.set_text(&text);
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    if close {
        let _ = DestroyWindow(window);
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

fn bgr(rgb: u32) -> u32 {
    (rgb >> 16) | (rgb & 0x00FF00) | ((rgb & 0xFF) << 16)
}

fn attribute(window: HWND, which: DWMWINDOWATTRIBUTE, value: i32) {
    unsafe {
        let _ = DwmSetWindowAttribute(window, which, (&value as *const i32).cast(), 4);
    }
}

/// Shows the snip and its text. Returns true if the user wants another snip.
/// `fresh` is a screenshot just taken; otherwise it was opened from the app.
pub fn show(shot: Shot, path: String, fresh: bool) -> Result<bool> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        // Icon number 1 in the exe is the logo.
        let logo = PCWSTR(1 as *const u16);
        let class = WNDCLASSW {
            hIcon: LoadIconW(Some(instance), logo)?,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenWindow"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);

        let s = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((720.0 * s) as i32, (640.0 * s) as i32);
        // Keep a single window: the new one takes the old one's place.
        let (mut left, mut top) = ((GetSystemMetrics(SM_CXSCREEN) - width) / 2, ((GetSystemMetrics(SM_CYSCREEN) - height) / 2).max(0));
        let (mut width, mut height) = (width, height);
        while let Ok(old) = FindWindowW(class.lpszClassName, w!("Lumen")) {
            let mut place = RECT::default();
            if !IsIconic(old).as_bool() && !IsZoomed(old).as_bool() && GetWindowRect(old, &mut place).is_ok() {
                (left, top, width, height) = (place.left, place.top, place.right - place.left, place.bottom - place.top);
            }
            // Waits for the old window to go; gives up if it is stuck.
            let sent = SendMessageTimeoutW(old, WM_CLOSE, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
            if sent.0 == 0 || IsWindow(Some(old)).as_bool() {
                break;
            }
        }
        let window = CreateWindowExW(
            WS_EX_TOPMOST, class.lpszClassName, w!("Lumen"),
            // No system menu: Windows would draw its own buttons under ours.
            WS_CAPTION | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN,
            left, top, width, height, None, None, Some(instance), None,
        )?;
        crate::draw::set_icons(window);
        attribute(window, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
        attribute(window, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0); // see-through blur
        let _ = SetWindowPos(window, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER);
        DwmExtendFrameIntoClientArea(window, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;

        // Layered so the normal Windows text box stays solid on top of Mica.
        let edit = CreateWindowExW(
            WS_EX_LAYERED, w!("EDIT"), w!("Reading text..."),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_NOHIDESEL) as u32),
            0, 0, 0, 0, Some(window), None, Some(instance), None,
        )?;
        SetLayeredWindowAttributes(edit, COLORREF(0), 255, LWA_ALPHA)?;
        let _ = SetWindowTheme(edit, w!("DarkMode_Explorer"), None);
        let font = CreateFontW(
            -(14.0 * s) as i32, 0, 0, 0, 500, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY, 0, w!("Segoe UI Variable Text"),
        );
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));

        // Save and read in the background so the window appears at once.
        let (work, handle) = (shot.clone(), window.0 as usize);
        let reader = std::thread::spawn(move || {
            let text = match work.read_text() {
                Err(error) => format!("Reading the text failed: {error}"),
                Ok(text) if text.is_empty() => "No text found".to_string(),
                Ok(text) => text,
            };
            let raw = Box::into_raw(Box::new(text));
            if PostMessageW(Some(HWND(handle as *mut _)), TEXT_READY, WPARAM(0), LPARAM(raw as isize)).is_err() {
                drop(Box::from_raw(raw));
            }
        });

        if fresh {
            let _ = shot.copy(window);
        }
        STATE.with(|cell| -> Result<()> {
            let mut state = State {
                shot,
                path,
                painter: Painter::new(true)?,
                edit,
                brush: CreateSolidBrush(COLORREF(bgr(CARD))),
                font,
                hover: None,
                rested: false,
                pressed: None,
                done: None,
                again: false,
                cropping: false,
                from: None,
                to: (0.0, 0.0),
            };
            state.arrange(window);
            *cell.borrow_mut() = Some(state);
            Ok(())
        })?;
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                let _ = DestroyWindow(window);
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = reader.join();

        let state = STATE.with(|c| c.borrow_mut().take());
        Ok(state.is_some_and(|s| {
            let _ = DeleteObject(s.brush.into());
            let _ = DeleteObject(s.font.into());
            s.again
        }))
    }
}

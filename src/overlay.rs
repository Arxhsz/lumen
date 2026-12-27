//! Freezes the screen and lets the user drag a box with a moving glow.
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use crate::draw::{rect, Dib, Painter};
use crate::image::Shot;
use std::cell::RefCell;
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Room around the selection that the glow paints into.
const HALO: i32 = 64;

struct State {
    screen: Dib,
    dimmed: Dib,
    back: Dib,
    painter: Painter,
    start: Option<POINT>,
    selection: RECT,
    clock: std::time::Instant,
    hint: (f32, f32), // centre x and top of the hint pill
    scale: f32,
    label: &'static str,
    done: bool,
    over: bool, // the mouse is on the cross
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

fn empty(area: &RECT) -> bool {
    area.right <= area.left || area.bottom <= area.top
}

fn grown(area: RECT, by: i32) -> RECT {
    RECT { left: area.left - by, top: area.top - by, right: area.right + by, bottom: area.bottom + by }
}

impl State {
    fn paint(&mut self, window: HDC, dirty: RECT) -> Result<()> {
        let (x, y, width, height) = (dirty.left, dirty.top, dirty.right - dirty.left, dirty.bottom - dirty.top);
        unsafe {
            BitBlt(self.back.dc, x, y, width, height, Some(self.dimmed.dc), x, y, SRCCOPY)?;
            if empty(&self.selection) {
                self.painter.begin(&self.back, &dirty)?;
                self.draw_hint()?;
                self.painter.end()?;
            } else {
                self.draw_glow(&dirty);
            }
            let s = self.selection;
            if !empty(&s) {
                BitBlt(self.back.dc, s.left, s.top, s.right - s.left, s.bottom - s.top, Some(self.screen.dc), s.left, s.top, SRCCOPY)?;
            }
            BitBlt(window, x, y, width, height, Some(self.back.dc), x, y, SRCCOPY)
        }
    }

    /// The pill at the top, and the cross in it, in the overlay's pixels.
    fn hint_areas(&self) -> (D2D_RECT_F, D2D_RECT_F) {
        let s = self.scale;
        let pill = rect(self.hint.0 - 170.0 * s, self.hint.1, 340.0 * s, 48.0 * s);
        let cross = rect(pill.right - 42.0 * s, pill.top + 7.0 * s, 34.0 * s, 34.0 * s);
        (pill, cross)
    }

    fn over_cross(&self, at: POINT) -> bool {
        let a = self.hint_areas().1;
        let (x, y) = (at.x as f32, at.y as f32);
        x >= a.left && x < a.right && y >= a.top && y < a.bottom
    }

    fn draw_hint(&self) -> Result<()> {
        let s = self.scale;
        let (pill, cross) = self.hint_areas();
        let (what, how) = self.label.split_once("   ").unwrap_or((self.label, ""));
        self.painter.fill(pill, 24.0 * s, 0x0C0C0C, 0.96)?;
        self.painter.logo(pill.left + 18.0 * s, pill.top + 14.0 * s, 20.0 * s)?;
        let title = D2D_RECT_F { left: pill.left + 48.0 * s, top: pill.top + 5.0 * s, right: cross.left, bottom: pill.top + 26.0 * s };
        self.painter.text(what, title, &self.painter.font(13.5 * s, true)?, false, 0xFFFFFF, 1.0)?;
        let under = D2D_RECT_F { top: pill.top + 25.0 * s, bottom: pill.top + 43.0 * s, ..title };
        self.painter.text(how, under, &self.painter.font(11.0 * s, false)?, false, 0xFFFFFF, 0.6)?;
        self.painter.fill(cross, 17.0 * s, 0xFFFFFF, if self.over { 0.24 } else { 0.1 })?;
        self.painter.text("\u{E8BB}", cross, &self.painter.icons(10.0 * s)?, true, 0xFFFFFF, 1.0)
    }

    /// Radiant white light spilling out of the box. Every pixel gets the light it
    /// would receive at its distance from the edge, so there are no visible rings.
    fn draw_glow(&mut self, dirty: &RECT) {
        const STEPS: usize = 1024;
        let s = self.selection;
        let time = self.clock.elapsed().as_secs_f32();
        let (w, h) = ((s.right - s.left) as f32, (s.bottom - s.top) as f32);
        let around = 2.0 * (w + h);

        // Slow, uneven waves of brightness that drift along the edge.
        let breathe = 1.0 + 0.07 * (time * 1.7).sin();
        let strength: Vec<f32> = (0..STEPS)
            .map(|step| {
                let a = step as f32 / STEPS as f32 * std::f32::consts::TAU;
                // The same quick, radiating waves as the light round the search box.
                let flow = 0.34 * (a - time * 3.0).sin() + 0.14 * (2.0 * a + time * 2.0).sin() + 0.08 * (5.0 * a - time * 4.0).sin();
                (0.9 + flow) * breathe
            })
            .collect();

        let reach = HALO as f32;
        let area = grown(s, HALO);
        let (left, right) = (area.left.max(dirty.left).max(0), area.right.min(dirty.right).min(self.back.width));
        let (top, bottom) = (area.top.max(dirty.top).max(0), area.bottom.min(dirty.bottom).min(self.back.height));
        let stride = self.back.width as usize * 4;
        let pixels = self.back.pixels();

        for y in top..bottom {
            let py = y as f32 + 0.5;
            let inside_rows = y >= s.top && y < s.bottom;
            let mut x = left;
            while x < right {
                // The picture itself is copied over the middle afterwards.
                if inside_rows && x >= s.left && x < s.right {
                    x = s.right;
                    continue;
                }
                let px = x as f32 + 0.5;
                let near_x = px.clamp(s.left as f32, s.right as f32);
                let near_y = py.clamp(s.top as f32, s.bottom as f32);
                let distance = (px - near_x).hypot(py - near_y);
                let along = if y < s.top {
                    near_x - s.left as f32
                } else if y >= s.bottom {
                    w + h + (s.right as f32 - near_x)
                } else if x >= s.right {
                    w + near_y - s.top as f32
                } else {
                    2.0 * w + h + (s.bottom as f32 - near_y)
                };
                let power = strength[(along / around * STEPS as f32) as usize % STEPS];
                let d = distance / power;
                // Hot edge, warm body, long faint tail.
                let light = 0.62 * (-d / 3.0).exp() + 0.48 * (-d / 13.0).exp() + 0.24 * (-d / 32.0).exp();
                let fade = (1.0 - distance / reach).max(0.0);
                // A little grain hides colour banding in the faint tail.
                let grain = ((x.wrapping_mul(73) ^ y.wrapping_mul(151)) & 15) as f32 / 16.0;
                let amount = (light * power * fade.sqrt() * 255.0 + grain).clamp(0.0, 255.0) as u32;
                let at = y as usize * stride + x as usize * 4;
                for channel in &mut pixels[at..at + 3] {
                    *channel += ((255 - *channel as u32) * amount / 255) as u8;
                }
                x += 1;
            }
        }
    }

    /// Repaints only the four bands the glow lives in, so big selections stay smooth.
    fn animate(&mut self, window: HWND) {
        let outer = grown(self.selection, HALO);
        let inner = grown(self.selection, -HALO);
        let bands = if inner.right > inner.left && inner.bottom > inner.top {
            vec![
                RECT { bottom: inner.top, ..outer },
                RECT { top: inner.bottom, ..outer },
                RECT { top: inner.top, bottom: inner.bottom, right: inner.left, ..outer },
                RECT { top: inner.top, bottom: inner.bottom, left: inner.right, ..outer },
            ]
        } else {
            vec![outer]
        };
        unsafe {
            let dc = GetDC(Some(window));
            for mut band in bands {
                band.left = band.left.max(0);
                band.top = band.top.max(0);
                band.right = band.right.min(self.screen.width);
                band.bottom = band.bottom.min(self.screen.height);
                if !empty(&band) {
                    let _ = self.paint(dc, band);
                }
            }
            ReleaseDC(Some(window), dc);
        }
    }
}

fn point(lparam: LPARAM) -> POINT {
    POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = STATE.with(|cell| {
        // Messages sent while the state is in use fall through to the default.
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let _ = state.paint(dc, paint.rcPaint);
                let _ = EndPaint(window, &paint);
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_LBUTTONDOWN if state.over_cross(point(lparam)) => {
                state.selection = RECT::default();
                state.done = true;
            }
            WM_MOUSEMOVE if state.start.is_none() => {
                let over = state.over_cross(point(lparam));
                if over != state.over {
                    state.over = over;
                    let _ = InvalidateRect(Some(window), None, false);
                }
                // An arrow on the cross, crosshairs everywhere else.
                let _ = SetCursor(LoadCursorW(None, if over { IDC_ARROW } else { IDC_CROSS }).ok());
            }
            WM_SETCURSOR if state.over => {
                let _ = SetCursor(LoadCursorW(None, IDC_ARROW).ok());
                return Some(LRESULT(1));
            }
            WM_LBUTTONDOWN => {
                state.start = Some(point(lparam));
                SetCapture(window);
                let _ = InvalidateRect(Some(window), None, false);
            }
            WM_MOUSEMOVE => {
                let start = state.start?;
                let now = point(lparam);
                let old = state.selection;
                let area = RECT {
                    left: start.x.min(now.x).max(0),
                    top: start.y.min(now.y).max(0),
                    right: start.x.max(now.x).min(state.screen.width),
                    bottom: start.y.max(now.y).min(state.screen.height),
                };
                state.selection = area;
                if empty(&old) {
                    let _ = InvalidateRect(Some(window), None, false);
                } else {
                    let _ = InvalidateRect(Some(window), Some(&grown(old, HALO)), false);
                    let _ = InvalidateRect(Some(window), Some(&grown(area, HALO)), false);
                }
            }
            WM_TIMER => {
                let shown = (state.clock.elapsed().as_secs_f32() / 0.16).min(1.0);
                let ease = 1.0 - (1.0 - shown) * (1.0 - shown);
                let _ = SetLayeredWindowAttributes(window, COLORREF(0), (ease * 255.0) as u8, LWA_ALPHA);
                if !empty(&state.selection) {
                    state.animate(window);
                }
            }
            WM_LBUTTONUP => state.done = true,
            WM_RBUTTONDOWN | WM_CLOSE => {
                state.selection = RECT::default();
                state.done = true;
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                state.selection = RECT::default();
                state.done = true;
            }
            _ => return None,
        }
        Some(LRESULT(0))
    });
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

/// The whole of the screen the mouse is on, without any overlay.
pub fn whole() -> Result<Shot> {
    unsafe {
        let mut at = POINT::default();
        GetCursorPos(&mut at)?;
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info).ok()?;
        let area = info.rcMonitor;
        // The last screenshot's card is about to be replaced; keep it out of this one.
        if let Ok(card) = FindWindowW(w!("STATIC"), w!("Lumen shot")) {
            let _ = ShowWindowAsync(card, SW_HIDE);
            std::thread::sleep(std::time::Duration::from_millis(30));
            let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        }
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let mut picture = Dib::new(width, height)?;
        let desktop = GetDC(None);
        let copied = BitBlt(picture.dc, 0, 0, width, height, Some(desktop), area.left, area.top, SRCCOPY | CAPTUREBLT);
        ReleaseDC(None, desktop);
        copied?;
        let mut pixels = picture.pixels().to_vec();
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Ok(Shot { width: width as u32, height: height as u32, pixels })
    }
}

/// The dragged area of the screen, or `None` if cancelled.
pub fn select(label: &'static str) -> Result<Option<Shot>> {
    unsafe {
        let mut x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let mut y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let mut width = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let mut height = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        // Tests stay off the main screen with `LUMEN_SCREEN=2`.
        let test = std::env::var_os("LUMEN_SCREEN").is_some();
        if test {
            // The other screen may be on either side.
            for beside in [GetSystemMetrics(SM_CXSCREEN) + 100, -100] {
                let found = MonitorFromPoint(POINT { x: beside, y: 100 }, MONITOR_DEFAULTTONULL);
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if !found.is_invalid() && GetMonitorInfoW(found, &mut info).as_bool() {
                    let a = info.rcMonitor;
                    (x, y, width, height) = (a.left, a.top, a.right - a.left, a.bottom - a.top);
                    break;
                }
            }
        }

        let mut screen = Dib::new(width, height)?;
        let desktop = GetDC(None);
        let copied = BitBlt(screen.dc, 0, 0, width, height, Some(desktop), x, y, SRCCOPY | CAPTUREBLT);
        ReleaseDC(None, desktop);
        copied?;

        let mut dimmed = Dib::new(width, height)?;
        for (out, pixel) in dimmed.pixels().chunks_exact_mut(4).zip(screen.pixels().chunks_exact(4)) {
            for channel in 0..3 {
                out[channel] = (pixel[channel] as u32 * 165 / 255) as u8;
            }
        }

        let scale = GetDpiForSystem() as f32 / 96.0;
        let middle = if test { width / 2 } else { GetSystemMetrics(SM_CXSCREEN) / 2 - x };
        let hint = (middle as f32, if test { 0.0 } else { (-y) as f32 } + 28.0 * scale);
        STATE.with(|cell| -> Result<()> {
            *cell.borrow_mut() = Some(State {
                screen,
                dimmed,
                back: Dib::new(width, height)?,
                painter: Painter::new(false)?,
                start: None,
                selection: RECT::default(),
                clock: std::time::Instant::now(),
                hint,
                scale,
                label,
                done: false,
                over: false,
            });
            Ok(())
        })?;

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenOverlay"),
            hCursor: LoadCursorW(None, IDC_CROSS)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, class.lpszClassName, w!("Lumen"), WS_POPUP,
            x, y, width, height, None, None, Some(instance), None,
        )?;
        SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA)?;
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        SetTimer(Some(window), 1, 16, None);

        let mut message = MSG::default();
        while !STATE.with(|c| c.borrow().as_ref().is_none_or(|s| s.done)) && GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let state = STATE.with(|c| c.borrow_mut().take());
        let _ = ReleaseCapture();
        DestroyWindow(window)?;

        let Some(mut state) = state else { return Ok(None) };
        let area = state.selection;
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        if w < 5 || h < 5 {
            return Ok(None);
        }
        let stride = state.screen.width as usize * 4;
        let source = state.screen.pixels();
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for row in area.top..area.bottom {
            let from = row as usize * stride + area.left as usize * 4;
            pixels.extend_from_slice(&source[from..from + w as usize * 4]);
        }
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Ok(Some(Shot { width: w as u32, height: h as u32, pixels }))
    }
}

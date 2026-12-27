//! Small floating cards: the recording countdown and the "video saved" card.
use crate::draw::{rect, Dib, Painter};
use crate::image::Shot;
use std::os::windows::process::CommandExt;
use std::time::{Duration, Instant};
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Every pop-up in the bottom corner looks the same.
pub const CARD: u32 = 0x0C0C0C;
pub const CARD_HOVER: u32 = 0x1C1C1C;

/// Where the next pop-up of height `h` goes: at the bottom of `screen`, or just
/// above the ones already showing there (they may belong to other processes).
pub fn free_spot(screen: RECT, h: i32, gap: i32) -> i32 {
    let mut y = screen.bottom - h - gap;
    for title in [w!("SnipText shot"), w!("SnipText saved"), w!("Lumen notice"), w!("SnipText notice")] {
        let mut after = None;
        while let Ok(window) = unsafe { FindWindowExW(None, after, w!("STATIC"), title) } {
            after = Some(window);
            let mut other = RECT::default();
            let showing = unsafe { IsWindowVisible(window).as_bool() && GetWindowRect(window, &mut other).is_ok() };
            if showing && other.right > screen.left && other.left < screen.right && other.bottom <= screen.bottom {
                y = y.min(other.top - h - gap / 2);
            }
        }
    }
    y.max(screen.top)
}

struct Card {
    window: HWND,
    dib: Dib,
    painter: Painter,
    at: POINT,
    scale: f32,
}

impl Card {
    /// Slides in, waits (longer while the mouse is on it) and slides out.
    /// True if it was clicked.
    fn stay(&self, wait: Duration, draw: impl Fn(bool) -> Result<()>, inside: impl Fn(f32, f32) -> bool) -> Result<bool> {
        draw(false)?;
        for step in 0..=14 {
            self.present(step as f32 / 14.0, 18.0)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut until = Instant::now() + wait;
        let (mut hovered, mut clicked) = (false, false);
        unsafe {
            'open: while Instant::now() < until {
                let mut at = POINT::default();
                let _ = GetCursorPos(&mut at);
                let hover = inside((at.x - self.at.x) as f32, (at.y - self.at.y) as f32);
                if hover {
                    until = Instant::now() + Duration::from_secs(2);
                }
                if hover != hovered {
                    hovered = hover;
                    draw(hover)?;
                    self.present(1.0, 0.0)?;
                }
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    match message.message {
                        WM_LBUTTONUP => {
                            clicked = true;
                            break 'open;
                        }
                        WM_CLOSE => break 'open,
                        _ => {
                            DispatchMessageW(&message);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        for step in (0..10).rev() {
            self.present(step as f32 / 10.0, 18.0)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe { DestroyWindow(self.window)? };
        Ok(clicked)
    }

    /// `width` and `height` are unscaled. It sits in the right-hand corner of
    /// `screen`, the top one if `top`.
    fn new(title: &str, screen: RECT, width: f32, height: f32, top: bool, style: WINDOW_EX_STYLE) -> Result<Card> {
        unsafe {
            let scale = GetDpiForSystem() as f32 / 96.0;
            let (w, h) = ((width * scale) as i32, (height * scale) as i32);
            let gap = (16.0 * scale) as i32;
            let at = POINT {
                x: screen.right - w - gap,
                y: if top { screen.top + gap } else { free_spot(screen, h, gap) },
            };
            let window = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | style,
                w!("STATIC"), &HSTRING::from(title), WS_POPUP | WINDOW_STYLE(0x100), // SS_NOTIFY: takes clicks
                at.x, at.y, w, h, None, None, None, None,
            )?;
            Ok(Card { window, dib: Dib::new(w, h)?, painter: Painter::new(true)?, at, scale })
        }
    }

    /// Puts what was painted on screen. `shown` runs from 0 (hidden) to 1.
    fn present(&self, shown: f32, slide: f32) -> Result<()> {
        let ease = 1.0 - (1.0 - shown.clamp(0.0, 1.0)).powi(3);
        let at = POINT { x: self.at.x, y: self.at.y + ((1.0 - ease) * slide * self.scale) as i32 };
        let size = SIZE { cx: self.dib.width, cy: self.dib.height };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (ease * 255.0) as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                self.window, None, Some(&at), Some(&size), Some(self.dib.dc), Some(&POINT::default()),
                COLORREF(0), Some(&blend), ULW_ALPHA,
            )?;
            let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
        }
        Ok(())
    }
}

/// A slim "Recording in 3" pill at the top of the screen. False if cancelled.
pub fn countdown(screen: RECT, stop: HANDLE) -> Result<bool> {
    const TOTAL: f32 = 2.4;
    let card = Card::new("SnipText countdown", screen, 188.0, 40.0, true, WS_EX_TRANSPARENT)?;
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);
    let started = Instant::now();
    let go = loop {
        let time = started.elapsed().as_secs_f32();
        if time >= TOTAL {
            break true;
        }
        let number = 3 - (time / (TOTAL / 3.0)) as u32;
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width, height), height / 2.0, 0x0A0A0A, 0.94)?;
        painter.fill(rect(16.0 * s, height / 2.0 - 4.5 * s, 9.0 * s, 9.0 * s), 4.5 * s, 0xFFFFFF, 1.0)?;
        painter.text("Recording in", rect(34.0 * s, 0.0, 110.0 * s, height), &painter.font(13.0 * s, false)?, false, 0xFFFFFF, 0.85)?;
        painter.text(&number.to_string(), rect(width - 44.0 * s, 0.0, 28.0 * s, height), &painter.font(16.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
        // A hairline that runs out as the time does.
        let line = (width - 40.0 * s) * (1.0 - time / TOTAL);
        painter.fill(rect(20.0 * s, height - 3.0 * s, line, 1.5 * s), 0.75 * s, 0xFFFFFF, 0.9)?;
        painter.end()?;
        card.present((time / 0.2).min((TOTAL - time) / 0.15), -12.0)?;
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            if WaitForSingleObject(stop, 15) == WAIT_OBJECT_0 {
                break false;
            }
        }
    };
    unsafe {
        DestroyWindow(card.window)?;
        let _ = DwmFlush(); // make sure it is off the screen before recording
    }
    Ok(go)
}

/// "Screenshot saved", with a small picture of it. Copies it too. Returns true
/// if it was clicked. It stays while the mouse is on it.
pub fn captured(shot: &Shot, path: &str) -> Result<bool> {
    // A newer screenshot replaces the older notification.
    unsafe {
        if let Ok(old) = FindWindowW(w!("STATIC"), w!("SnipText shot")) {
            let _ = PostMessageW(Some(old), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let mut work = RECT::default();
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut work as *mut RECT).cast()), Default::default())? };
    let card = Card::new("SnipText shot", work, 360.0, 108.0, false, WINDOW_EX_STYLE(0))?;
    shot.copy(card.window)?;
    let name = path.rsplit_once('\\').map_or(path, |p| p.1);
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);

    let draw = |hover: bool| -> Result<()> {
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.97)?;
        let frame = rect(12.0 * s, 12.0 * s, 124.0 * s, 84.0 * s);
        painter.fill(frame, 8.0 * s, 0xFFFFFF, 0.08)?;
        painter.picture(&shot.pixels, shot.width, shot.height, frame, false)?;
        painter.text("Screenshot saved", rect(150.0 * s, 20.0 * s, 200.0 * s, 22.0 * s), &painter.font(14.0 * s, true)?, false, 0xFFFFFF, 1.0)?;
        painter.text("Copied to the clipboard", rect(150.0 * s, 43.0 * s, 200.0 * s, 18.0 * s), &painter.font(11.5 * s, false)?, false, 0xFFFFFF, 0.65)?;
        let hint = if hover { "Click to open and copy text" } else { name };
        painter.text(hint, rect(150.0 * s, 68.0 * s, 200.0 * s, 18.0 * s), &painter.font(11.0 * s, false)?, false, 0xFFFFFF, if hover { 0.95 } else { 0.4 })?;
        painter.end()
    };
    card.stay(Duration::from_secs(6), draw, |x, y| x >= 0.0 && y >= 0.0 && x < width && y < height)
}

/// A small two-line card in the bottom right corner, shown until dropped.
pub struct Notice(Card);

impl Notice {
    pub fn window(&self) -> HWND {
        self.0.window
    }

    /// Stays for a while, then slides away.
    pub fn linger(self, time: Duration) {
        std::thread::sleep(time);
        for step in (0..10).rev() {
            let _ = self.0.present(step as f32 / 10.0, 18.0);
            std::thread::sleep(Duration::from_millis(12));
        }
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0.window);
        }
    }
}

pub fn notice(title: &str, detail: &str) -> Result<Notice> {
    let mut work = RECT::default();
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((&mut work as *mut RECT).cast()), Default::default())? };
    let card = Card::new("Lumen notice", work, 340.0, 66.0, false, WINDOW_EX_STYLE(0))?;
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);
    painter.begin(&card.dib, &card.dib.bounds())?;
    unsafe { painter.target.Clear(None) };
    painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, CARD, 0.97)?;
    painter.logo(18.0 * s, 23.0 * s, 20.0 * s)?;
    painter.text(title, rect(52.0 * s, 12.0 * s, width - 60.0 * s, 22.0 * s), &painter.font(13.5 * s, true)?, false, 0xFFFFFF, 1.0)?;
    painter.text(detail, rect(52.0 * s, 35.0 * s, width - 60.0 * s, 18.0 * s), &painter.font(11.5 * s, false)?, false, 0xFFFFFF, 0.6)?;
    painter.end()?;
    for step in 0..=10 {
        card.present(step as f32 / 10.0, 18.0)?;
        std::thread::sleep(Duration::from_millis(12));
    }
    Ok(Notice(card))
}

/// The part of that screen the taskbar leaves free.
fn work_area(screen: RECT) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let found = GetMonitorInfoW(MonitorFromRect(&screen, MONITOR_DEFAULTTOPRIMARY), &mut info);
        if found.as_bool() { info.rcWork } else { screen }
    }
}

pub fn play(path: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path), None, None, SW_SHOWNORMAL);
    }
}

pub fn reveal(path: &str) {
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
}

/// "Video saved" with where it went. It stays while the mouse is on it; a click
/// plays the video, the folder button shows the file.
pub fn saved(screen: RECT, path: &str, mic_missing: bool) -> Result<()> {
    const WAIT: Duration = Duration::from_secs(5);
    // Clear of the taskbar.
    let screen = work_area(screen);
    let card = Card::new("SnipText saved", screen, 420.0, 72.0, false, WINDOW_EX_STYLE(0))?;
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);
    let (folder, name) = path.rsplit_once('\\').unwrap_or(("", path));
    let button = rect(width - 54.0 * s, 18.0 * s, 38.0 * s, 36.0 * s);

    let draw = |hover: bool, over_button: bool| -> Result<()> {
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.97)?;
        painter.fill(rect(14.0 * s, 16.0 * s, 40.0 * s, 40.0 * s), 20.0 * s, 0xFFFFFF, if hover { 1.0 } else { 0.12 })?;
        let ink = if hover { 0x000000 } else { 0xFFFFFF };
        painter.text("\u{E768}", rect(14.0 * s, 16.0 * s, 40.0 * s, 40.0 * s), &painter.icons(15.0 * s)?, true, ink, 1.0)?;
        let room = width - 130.0 * s;
        let title = if hover { "Click to play" } else if mic_missing { "Video saved (no microphone)" } else { "Video saved" };
        painter.text(title, rect(66.0 * s, 9.0 * s, room, 20.0 * s), &painter.font(13.5 * s, true)?, false, 0xFFFFFF, 1.0)?;
        painter.text(name, rect(66.0 * s, 29.0 * s, room, 17.0 * s), &painter.font(11.0 * s, false)?, false, 0xFFFFFF, 0.75)?;
        // Long folders lose their front, which matters least.
        let letters: Vec<char> = folder.chars().collect();
        let short = if letters.len() > 46 {
            format!("...{}", letters[letters.len() - 46..].iter().collect::<String>())
        } else {
            folder.to_string()
        };
        painter.text(&short, rect(66.0 * s, 45.0 * s, room, 17.0 * s), &painter.font(11.0 * s, false)?, false, 0xFFFFFF, 0.5)?;
        painter.fill(button, 8.0 * s, 0xFFFFFF, if over_button { 0.22 } else { 0.08 })?;
        painter.text("\u{E838}", button, &painter.icons(14.0 * s)?, true, 0xFFFFFF, 1.0)?;
        painter.end()
    };

    draw(false, false)?;
    for step in 0..=12 {
        card.present(step as f32 / 12.0, 16.0)?;
        std::thread::sleep(Duration::from_millis(14));
    }
    let mut until = Instant::now() + WAIT;
    let mut last = (false, false);
    unsafe {
        'open: while Instant::now() < until {
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            let (x, y) = ((at.x - card.at.x) as f32, (at.y - card.at.y) as f32);
            let hover = x >= 0.0 && y >= 0.0 && x < width && y < height;
            let over_button = x >= button.left && x < button.right && y >= button.top && y < button.bottom;
            if hover {
                until = Instant::now() + Duration::from_secs(2);
            }
            if (hover, over_button) != last {
                last = (hover, over_button);
                draw(hover, over_button)?;
                card.present(1.0, 0.0)?;
            }
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == WM_LBUTTONUP {
                    if over_button {
                        reveal(path);
                    } else {
                        play(path);
                    }
                    break 'open;
                }
                DispatchMessageW(&message);
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        for step in (0..10).rev() {
            card.present(step as f32 / 10.0, 16.0)?;
            std::thread::sleep(Duration::from_millis(14));
        }
        DestroyWindow(card.window)
    }
}

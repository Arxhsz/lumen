//! Small floating cards: the recording countdown and the "video saved" card.
use crate::draw::{rect, Dib, Painter};
use crate::image::Shot;
use std::cell::Cell;
use std::os::windows::process::CommandExt;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectWrite::{DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, MONITOR_DEFAULTTONULL, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Every pop-up in the bottom corner looks the same.
pub const CARD: u32 = 0x0C0C0C;
pub const CARD_HOVER: u32 = 0x1C1C1C;

#[allow(non_snake_case)]
fn TITLES() -> [PCWSTR; 4] {
    [w!("Lumen shot"), w!("Lumen saved"), w!("Lumen notice"), w!("Lumen pill")]
}

/// A game or a video fills the screen, so pop-ups go to the very top of it.
fn filled(screen: RECT) -> bool {
    if crate::quiet::gaming() {
        return true;
    }
    unsafe {
        let front = GetForegroundWindow();
        let mut class = [0u16; 32];
        let length = GetClassNameW(front, &mut class) as usize;
        let desktop = ["Progman", "WorkerW"].contains(&String::from_utf16_lossy(&class[..length]).as_str());
        // A title bar means an ordinary window, however large.
        let titled = GetWindowLongW(front, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        let mut at = RECT::default();
        !front.is_invalid() && !desktop && !titled && GetWindowRect(front, &mut at).is_ok()
            && at.left <= screen.left && at.top <= screen.top && at.right >= screen.right && at.bottom >= screen.bottom
    }
}

/// Keeps a pop-up above everything, including windows that also ask to be on top.
pub fn raise(window: HWND) {
    unsafe {
        let _ = SetWindowPos(window, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

/// Where a showing pop-up should rest: next to the nearest one between it and
/// the edge it stacks from, or at that edge once nothing is.
fn resting(me: HWND, screen: RECT, y: i32, h: i32, gap: i32, high: bool) -> i32 {
    let mut rest = if high { screen.top } else { screen.bottom - h - gap };
    for title in TITLES() {
        let mut after = None;
        while let Ok(window) = unsafe { FindWindowExW(None, after, w!("STATIC"), title) } {
            after = Some(window);
            let mut other = RECT::default();
            let showing = window != me && unsafe { IsWindowVisible(window).as_bool() && GetWindowRect(window, &mut other).is_ok() };
            let past = if high { other.top < y } else { other.top > y };
            let ahead = past || (other.top == y && window.0 as usize > me.0 as usize);
            if showing && ahead && other.right > screen.left && other.left < screen.right && other.bottom <= screen.bottom {
                rest = if high { rest.max(other.bottom + gap / 2) } else { rest.min(other.top - h - gap / 2) };
            }
        }
    }
    rest.clamp(screen.top, (screen.bottom - h).max(screen.top))
}

/// Where cards go: the main screen's free area. Tests can send them to another
/// screen with `LUMEN_SCREEN=2`.
pub fn corner(work: &mut RECT) -> Result<()> {
    unsafe {
        SystemParametersInfoW(SPI_GETWORKAREA, 0, Some((work as *mut RECT).cast()), Default::default())?;
        if std::env::var_os("LUMEN_SCREEN").is_some() {
            // Just past the main screen's right or left edge.
            for x in [GetSystemMetrics(SM_CXSCREEN) + 100, -100] {
                let found = MonitorFromPoint(POINT { x, y: 100 }, MONITOR_DEFAULTTONULL);
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if !found.is_invalid() && GetMonitorInfoW(found, &mut info).as_bool() {
                    *work = info.rcWork;
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Opens Lumen on a page: 0 screenshots, 1 videos, 2 clips.
fn open_lumen(page: usize) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--app").arg(page.to_string()).spawn();
    }
}

/// Where the next pop-up of height `h` goes: at the bottom of `screen`, or just
/// above the ones already showing there (they may belong to other processes).
pub fn free_spot(screen: RECT, h: i32, gap: i32, high: bool) -> i32 {
    let mut y = if high { screen.top } else { screen.bottom - h - gap };
    for title in TITLES() {
        let mut after = None;
        while let Ok(window) = unsafe { FindWindowExW(None, after, w!("STATIC"), title) } {
            after = Some(window);
            let mut other = RECT::default();
            let showing = unsafe { IsWindowVisible(window).as_bool() && GetWindowRect(window, &mut other).is_ok() };
            if showing && other.right > screen.left && other.left < screen.right && other.bottom <= screen.bottom {
                y = if high { y.max(other.bottom + gap / 2) } else { y.min(other.top - h - gap / 2) };
            }
        }
    }
    y.clamp(screen.top, (screen.bottom - h).max(screen.top))
}

pub struct Card {
    pub window: HWND,
    pub dib: Dib,
    pub painter: Painter,
    at: Cell<POINT>,
    screen: RECT,
    high: bool, // stacked from the top, over a game
    stacks: bool, // falls into place when the one under it goes
    pub scale: f32,
}

impl Card {
    /// Eases one step down towards where it belongs. True if it moved.
    fn fall(&self) -> bool {
        if !self.stacks {
            return false;
        }
        let mut at = self.at.get();
        let gap = (16.0 * self.scale) as i32;
        let rest = resting(self.window, self.screen, at.y, self.dib.height, gap, self.high);
        if rest == at.y {
            return false;
        }
        let step = (rest - at.y) / 5;
        at.y += if step == 0 { (rest - at.y).signum() } else { step };
        self.at.set(at);
        true
    }

    fn enter(&self) -> Result<()> {
        for step in 0..=14 {
            self.present(step as f32 / 14.0, 18.0)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Stays up, longer while the mouse is on it, falling into any room that
    /// opens below. Returns where it was clicked, if it was.
    fn hold(&self, wait: Duration, mut draw: impl FnMut(f32, f32, bool) -> Result<()>) -> Result<Option<(f32, f32)>> {
        let mut until = Instant::now() + wait;
        let started = Instant::now();
        let mut last = None;
        while Instant::now() < until {
            let mut cursor = POINT::default();
            let _ = unsafe { GetCursorPos(&mut cursor) };
            let at = self.at.get();
            let (x, y) = ((cursor.x - at.x) as f32, (cursor.y - at.y) as f32);
            let hover = x >= 0.0 && y >= 0.0 && x < self.dib.width as f32 && y < self.dib.height as f32;
            if hover {
                until = until.max(Instant::now() + Duration::from_secs(2));
            }
            // Repaint when the mouse moves over it, and while the logo glints.
            let now = hover.then_some((x as i32, y as i32));
            raise(self.window);
            let glinting = started.elapsed() < Duration::from_millis(1000);
            let repaint = now != last || glinting;
            if repaint {
                last = now;
                draw(x, y, hover)?;
            }
            if self.fall() || repaint {
                self.present(1.0, 0.0)?;
            }
            unsafe {
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    match message.message {
                        WM_LBUTTONUP => return Ok(Some((x, y))),
                        // Replaced by a newer card: gone at once, so they never overlap.
                        WM_CLOSE => {
                            let _ = DestroyWindow(self.window);
                            return Ok(None);
                        }
                        _ => {
                            DispatchMessageW(&message);
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        Ok(None)
    }

    fn leave(&self) -> Result<()> {
        if !unsafe { IsWindow(Some(self.window)) }.as_bool() {
            return Ok(());
        }
        for step in (0..10).rev() {
            self.present(step as f32 / 10.0, 18.0)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        unsafe { DestroyWindow(self.window) }
    }

    /// `width` and `height` are unscaled. It sits in the right-hand corner of
    /// `screen`, the top one if `top`.
    pub fn new(title: &str, screen: RECT, width: f32, height: f32, top: bool, style: WINDOW_EX_STYLE) -> Result<Card> {
        unsafe {
            let scale = GetDpiForSystem() as f32 / 96.0;
            let (w, h) = ((width * scale) as i32, (height * scale) as i32);
            let gap = (16.0 * scale) as i32;
            let high = filled(screen);
            // At the top, leave the corner to the clipping logo.
            let side = if high && crate::clip::is_running() { (44.0 * scale) as i32 } else { gap };
            let at = POINT {
                x: screen.right - w - side,
                y: match (top, high) {
                    (true, true) => screen.top,
                    (true, false) => screen.top + gap,
                    _ => free_spot(screen, h, gap, high),
                },
            };
            let window = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | style,
                w!("STATIC"), &HSTRING::from(title), WS_POPUP | WINDOW_STYLE(0x100), // SS_NOTIFY: takes clicks
                at.x, at.y, w, h, None, None, None, None,
            )?;
            let stacks = !top;
            Ok(Card { window, dib: Dib::new(w, h)?, painter: Painter::new(true)?, at: Cell::new(at), screen, stacks, high, scale })
        }
    }

    /// Puts what was painted on screen. `shown` runs from 0 (hidden) to 1.
    fn present(&self, shown: f32, slide: f32) -> Result<()> {
        let ease = 1.0 - (1.0 - shown.clamp(0.0, 1.0)).powi(3);
        let rest = self.at.get();
        // Cards at the top come down into place, the others rise.
        let from = if self.high { -slide } else { slide };
        let at = POINT { x: rest.x, y: rest.y + ((1.0 - ease) * from * self.scale) as i32 };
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
        raise(self.window);
        Ok(())
    }
}

/// The logo and 3, 2, 1 at the top of the screen. False if cancelled.
pub fn countdown(screen: RECT, stop: HANDLE) -> Result<bool> {
    const TOTAL: f32 = 2.4;
    let card = Card::new("Lumen countdown", screen, 96.0, 40.0, true, WS_EX_TRANSPARENT)?;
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
        painter.logo(16.0 * s, height / 2.0 - 9.0 * s, 18.0 * s)?;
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

/// "Screenshot saved", with a small picture of it. Copies it too. A click opens
/// Lumen. It stays while the mouse is on it.
pub fn captured(shot: &Shot, path: &str) -> Result<()> {
    crate::chime::play(crate::chime::Chime::Shot);
    // A newer screenshot replaces the older notification.
    unsafe {
        if let Ok(old) = FindWindowW(w!("STATIC"), w!("Lumen shot")) {
            // It stops counting at once, so the new one does not sit above it.
            let _ = ShowWindowAsync(old, SW_HIDE);
            let _ = PostMessageW(Some(old), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let mut work = RECT::default();
    corner(&mut work)?;
    let card = Card::new("Lumen shot", work, 360.0, 108.0, false, WINDOW_EX_STYLE(0))?;
    shot.copy(card.window)?;
    if crate::quiet::popups() {
        return Ok(()); // saved and copied, just not announced
    }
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
        let hint = if hover { "Click to open Lumen" } else { name };
        painter.text(hint, rect(150.0 * s, 68.0 * s, 200.0 * s, 18.0 * s), &painter.font(11.0 * s, false)?, false, 0xFFFFFF, if hover { 0.95 } else { 0.4 })?;
        painter.end()
    };
    draw(false)?;
    card.enter()?;
    let clicked = card.hold(Duration::from_secs(6), |_, _, hover| draw(hover))?.is_some();
    card.leave()?;
    if clicked {
        open_lumen(0);
    }
    Ok(())
}

/// Stands where the clip window is about to be, the moment the key is pressed.
/// `width` and `height` are that window's.
pub fn waiting(width: f32, height: f32, done: impl Fn() -> bool) -> Result<()> {
    let (scale, screen) = unsafe {
        let screen = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        (GetDpiForSystem() as f32 / 96.0, screen)
    };
    // A card sits in a corner of what it is given, a gap in.
    let gap = (16.0 * scale) as i32;
    let right = (screen.right + (width * scale) as i32) / 2 + gap;
    let bottom = (screen.bottom + (height * scale) as i32) / 2 + gap;
    let card = Card::new("Lumen clip wait", RECT { right, bottom, ..screen }, width, height, false, WS_EX_TOPMOST)?;
    let (s, painter) = (card.scale, &card.painter);
    let (w, h) = (card.dib.width as f32, card.dib.height as f32);
    let (bold, body) = (painter.font(16.0 * s, true)?, painter.font(12.0 * s, false)?);
    let started = Instant::now();
    let draw = || -> Result<()> {
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, w, h), 12.0 * s, CARD, 0.97)?;
        painter.loader(w / 2.0 - 24.0 * s, h / 2.0 - 56.0 * s, 48.0 * s, started.elapsed().as_secs_f32())?;
        painter.text("Your clip", rect(0.0, h / 2.0 + 8.0 * s, w, 24.0 * s), &bold, true, 0xFFFFFF, 1.0)?;
        painter.text("Putting the last 3 minutes together", rect(0.0, h / 2.0 + 34.0 * s, w, 20.0 * s), &body, true, 0xFFFFFF, 0.6)?;
        painter.end()
    };
    while !done() {
        draw()?;
        card.present(1.0, 0.0)?;
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    unsafe { DestroyWindow(card.window) }
}

/// A small two-line card in the bottom right corner, shown until dropped.
pub struct Notice {
    card: Card,
    title: String,
    detail: String,
    quiet: bool, // made, but never shown
}

impl Notice {
    /// `glint` runs from 0 to 1 as light passes over the logo.
    fn draw(&self, glint: f32, hover: bool) -> Result<()> {
        let (s, painter, card) = (self.card.scale, &self.card.painter, &self.card);
        let (width, height) = (card.dib.width as f32, card.dib.height as f32);
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.97)?;
        painter.glare(18.0 * s, 23.0 * s, 20.0 * s, glint)?;
        painter.text(&self.title, rect(52.0 * s, 12.0 * s, width - 60.0 * s, 22.0 * s), &painter.font(13.5 * s, true)?, false, 0xFFFFFF, 1.0)?;
        painter.text(&self.detail, rect(52.0 * s, 35.0 * s, width - 60.0 * s, 18.0 * s), &painter.font(11.5 * s, false)?, false, 0xFFFFFF, 0.6)?;
        painter.end()
    }

    /// Stays for a while, then slides away. A click opens Lumen.
    pub fn linger(self, time: Duration) {
        if self.quiet {
            return;
        }
        let started = Instant::now();
        let held = self.card.hold(time, |_, _, hover| self.draw(started.elapsed().as_secs_f32(), hover));
        let _ = self.card.leave();
        if matches!(held, Ok(Some(_))) {
            open_lumen(if self.title.starts_with("Update") { 3 } else if self.title.contains("lip") { 2 } else if self.title.contains("Video") { 1 } else { 0 });
        }
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.card.window);
        }
    }
}

pub fn notice(title: &str, detail: &str) -> Result<Notice> {
    let mut work = RECT::default();
    corner(&mut work)?;
    let card = Card::new("Lumen notice", work, 340.0, 66.0, false, WINDOW_EX_STYLE(0))?;
    let quiet = crate::quiet::popups();
    let notice = Notice { card, title: title.into(), detail: detail.into(), quiet };
    if !quiet {
        notice.draw(0.0, false)?;
        notice.card.enter()?;
    }
    Ok(notice)
}

/// News of a share from the thread doing it.
pub enum Update {
    Status(&'static str, &'static str),
    /// How much of the file has gone up, from 0 to 1.
    Fraction(f32),
    Link(String),
    Cancelled,
    Failed(String),
}

/// One line of at most what fits on the card; the whole reason is in the log.
fn shorten(reason: &str) -> String {
    let line = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(125) {
        Some((end, _)) => format!("{}...", &line[..end]),
        None => line,
    }
}

#[derive(PartialEq)]
enum Stage {
    Working,
    Done,
    Failed,
}

/// The one card a share keeps from start to finish. Clicking it, or anything
/// else, does not stop the upload; other cards stack above it. Once the link is
/// ready `copy` puts it on the clipboard, and a click opens Lumen on `page`.
pub fn sharing(news: Receiver<Update>, page: usize, copy: impl Fn(HWND, &str) -> Result<()>) -> Result<()> {
    const FRAME: Duration = Duration::from_millis(33);
    const FINALE: f32 = 0.9; // how long the last animation takes
    let mut work = RECT::default();
    corner(&mut work)?;
    let card = Card::new("Lumen notice", work, 340.0, 88.0, false, WINDOW_EX_STYLE(0))?;
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);
    let (title_font, detail_font, small) = (painter.font(13.5 * s, true)?, painter.font(11.5 * s, false)?, painter.font(11.0 * s, true)?);
    // Reasons for failing can be long, so they run from the top over three lines.
    let reason_font = painter.font(11.5 * s, false)?;
    unsafe {
        reason_font.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        reason_font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
    }

    let draw = |stage: &Stage, title: &str, detail: &str, fraction: Option<f32>, time: f32, hover: bool| -> Result<()> {
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.97)?;
        let (x, y, size) = (12.0 * s, height / 2.0 - 16.0 * s, 32.0 * s);
        match stage {
            Stage::Working => painter.loader(x, y, size, time)?,
            Stage::Done => painter.finished(x, y, size, time / FINALE)?,
            Stage::Failed => painter.broken(x, y, size, time / FINALE)?,
        }
        let left = 56.0 * s;
        painter.text(title, rect(left, 12.0 * s, width - left - 52.0 * s, 22.0 * s), &title_font, false, 0xFFFFFF, 1.0)?;
        if *stage == Stage::Failed {
            painter.text(detail, rect(left, 36.0 * s, width - left - 12.0 * s, 47.0 * s), &reason_font, false, 0xFFFFFF, 0.85)?;
        } else {
            painter.text(detail, rect(left, 35.0 * s, width - left - 12.0 * s, 20.0 * s), &detail_font, false, 0xFFFFFF, 0.6)?;
        }
        if let (Some(fraction), false) = (fraction, *stage == Stage::Failed) {
            let long = width - left - 16.0 * s;
            painter.fill(rect(left, 68.0 * s, long, 3.0 * s), 1.5 * s, 0xFFFFFF, 0.14)?;
            painter.fill(rect(left, 68.0 * s, long * fraction, 3.0 * s), 1.5 * s, 0xFFFFFF, 0.95)?;
            // Never says 100 before the link is there.
            let percent = if *stage == Stage::Done { 100 } else { ((fraction * 100.0) as u32).min(99) };
            painter.text(&format!("{percent}%"), rect(width - 50.0 * s, 12.0 * s, 40.0 * s, 22.0 * s), &small, true, 0xFFFFFF, 0.85)?;
        }
        painter.end()
    };

    let (mut title, mut detail) = ("Getting ready to share".to_string(), String::new());
    let (mut real, mut shown) = (None::<f32>, 0.0f32);
    let mut stage = Stage::Working;
    let mut whole: Option<String> = None; // a reason too long for the card
    let started = Instant::now();
    // A frame that cannot be drawn (the screen locking, say) must not end the
    // upload, so those failures are passed over until there is a result.
    let _ = draw(&stage, &title, &detail, None, 0.0, false);
    let _ = card.enter();
    while stage == Stage::Working {
        let frame = Instant::now();
        loop {
            match news.try_recv() {
                Ok(Update::Status(new_title, new_detail)) => (title, detail) = (new_title.into(), new_detail.into()),
                // The bar only fills once the link is there.
                Ok(Update::Fraction(fraction)) => real = Some(fraction.clamp(0.0, 0.99)),
                Ok(Update::Link(link)) => {
                    // Copied at once: the link's few minutes are already running.
                    match copy(card.window, &link) {
                        Ok(()) => {
                            stage = Stage::Done;
                            (title, detail) = ("Link copied".into(), "Anyone with it can view for 4 minutes".into());
                        }
                        Err(error) => {
                            stage = Stage::Failed;
                            (title, detail) = ("Sharing failed".into(), format!("Could not copy the link: {}", error.message()));
                        }
                    }
                }
                Ok(Update::Failed(reason)) => {
                    stage = Stage::Failed;
                    if reason.chars().count() > 125 {
                        whole = Some(reason.clone());
                    }
                    (title, detail) = ("Sharing failed".into(), shorten(&reason));
                }
                Ok(Update::Cancelled) => return card.leave(),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if stage == Stage::Working {
                        stage = Stage::Failed;
                        (title, detail) = ("Sharing failed".into(), "It stopped unexpectedly".into());
                    }
                    break;
                }
            }
            if stage != Stage::Working {
                break;
            }
        }
        if stage != Stage::Working {
            break;
        }
        // The bar glides up to what has really been sent, never past it. After
        // a dropped connection it goes straight back.
        if let Some(real) = real {
            shown = if real < shown { real } else { shown + (real - shown) * 0.25 };
        }
        let _ = draw(&stage, &title, &detail, real.map(|_| shown), started.elapsed().as_secs_f32(), false);
        card.fall();
        let _ = card.present(1.0, 0.0);
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if !matches!(message.message, WM_LBUTTONUP | WM_CLOSE) {
                    DispatchMessageW(&message);
                }
            }
        }
        std::thread::sleep(FRAME.saturating_sub(frame.elapsed()));
    }

    let full = (stage == Stage::Done).then_some(1.0);
    let ended = Instant::now();
    loop {
        let time = ended.elapsed().as_secs_f32().min(FINALE);
        // The bar runs the rest of the way as the tick draws itself.
        let bar = full.map(|_| shown + (1.0 - shown) * (time / 0.3).min(1.0));
        let _ = draw(&stage, &title, &detail, bar, time, false);
        card.fall();
        let _ = card.present(1.0, 0.0);
        if time >= FINALE {
            break;
        }
        std::thread::sleep(FRAME);
    }
    // Clicks made while it was still working are not meant for the result.
    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if !matches!(message.message, WM_LBUTTONUP | WM_CLOSE) {
                DispatchMessageW(&message);
            }
        }
    }
    crate::chime::play(if stage == Stage::Done { crate::chime::Chime::Shared } else { crate::chime::Chime::Error });
    let wait = Duration::from_secs(if stage == Stage::Done { 5 } else { 10 });
    let more = rect(width - 94.0 * s, 10.0 * s, 84.0 * s, 24.0 * s);
    let clicked = card.hold(wait, |_, _, hover| {
        draw(&stage, &title, &detail, full, FINALE, hover)?;
        if whole.is_some() {
            painter.begin(&card.dib, &card.dib.bounds())?;
            painter.fill(more, 12.0 * s, 0xFFFFFF, 0.14)?;
            painter.text("Show more", more, &small, true, 0xFFFFFF, 1.0)?;
            painter.end()?;
        }
        Ok(())
    })?;
    card.leave()?;
    match (clicked, whole) {
        (Some((x, y)), Some(reason)) if x >= more.left && x < more.right && y >= more.top && y < more.bottom => show_whole(&reason),
        (Some(_), _) if stage == Stage::Done => {
            open_lumen(page);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// A taller card with every word of an error. A click copies it.
fn show_whole(reason: &str) -> Result<()> {
    let text = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let text: String = text.chars().take(1500).collect();
    let mut work = RECT::default();
    corner(&mut work)?;
    // About fifty letters fit across at this size.
    let lines = text.chars().count().div_ceil(48) as f32 + 1.0;
    let tall = (lines * 17.0 + 74.0).min(520.0);
    let card = Card::new("Lumen notice", work, 340.0, tall, false, WINDOW_EX_STYLE(0))?;
    let (s, painter) = (card.scale, &card.painter);
    let (width, height) = (card.dib.width as f32, card.dib.height as f32);
    let font = painter.font(11.5 * s, false)?;
    unsafe {
        font.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
    }
    let mut copied = false;
    loop {
        let draw = |hover: bool, copied: bool| -> Result<()> {
            painter.begin(&card.dib, &card.dib.bounds())?;
            unsafe { painter.target.Clear(None) };
            painter.fill(rect(0.0, 0.0, width, height), 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.98)?;
            painter.text("Sharing failed", rect(16.0 * s, 10.0 * s, width - 32.0 * s, 22.0 * s), &painter.font(13.5 * s, true)?, false, 0xFFFFFF, 1.0)?;
            painter.text(&text, rect(16.0 * s, 40.0 * s, width - 32.0 * s, height - 70.0 * s), &font, false, 0xFFFFFF, 0.85)?;
            let hint = if copied { "Copied" } else { "Click to copy" };
            painter.text(hint, rect(16.0 * s, height - 28.0 * s, width - 32.0 * s, 18.0 * s), &painter.font(11.0 * s, false)?, false, 0xFFFFFF, 0.5)?;
            painter.end()
        };
        draw(false, copied)?;
        card.enter()?;
        let clicked = card.hold(Duration::from_secs(if copied { 3 } else { 30 }), |_, _, hover| draw(hover, copied))?;
        if clicked.is_none() || copied {
            return card.leave();
        }
        copied = crate::image::copy_text(card.window, &text).is_ok();
        if copied {
            crate::chime::play(crate::chime::Chime::Copy);
        }
    }
}

/// A one-line pill such as "Text copied". A click opens Lumen.
pub fn pill(window_title: &str, symbol: &str, message: &str, before: impl FnOnce(HWND) -> Result<()>) -> Result<()> {
    let mut work = RECT::default();
    corner(&mut work)?;
    let card = Card::new(window_title, work, 180.0, 44.0, false, WINDOW_EX_STYLE(0))?;
    before(card.window)?;
    if crate::quiet::popups() {
        return Ok(()); // the copying still happened
    }
    let (s, painter) = (card.scale, &card.painter);
    let area = rect(0.0, 0.0, card.dib.width as f32, card.dib.height as f32);
    let draw = |hover: bool| -> Result<()> {
        painter.begin(&card.dib, &card.dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(area, 14.0 * s, if hover { CARD_HOVER } else { CARD }, 0.97)?;
        painter.text(symbol, rect(14.0 * s, 0.0, 24.0 * s, area.bottom), &painter.icons(14.0 * s)?, true, 0xFFFFFF, 1.0)?;
        painter.text(message, area, &painter.font(14.0 * s, false)?, true, 0xFFFFFF, 1.0)?;
        painter.end()
    };
    draw(false)?;
    card.enter()?;
    let clicked = card.hold(Duration::from_millis(1600), |_, _, hover| draw(hover))?.is_some();
    card.leave()?;
    if clicked {
        open_lumen(0);
    }
    Ok(())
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
    crate::chime::play(crate::chime::Chime::Stop);
    if crate::quiet::popups() {
        return Ok(());
    }
    const WAIT: Duration = Duration::from_secs(5);
    // Clear of the taskbar.
    let screen = work_area(screen);
    let card = Card::new("Lumen saved", screen, 420.0, 72.0, false, WINDOW_EX_STYLE(0))?;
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
        let title = if hover { "Click to open Lumen" } else if mic_missing { "Video saved (no microphone)" } else { "Video saved" };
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
    card.enter()?;
    let on_button = |x: f32, y: f32| x >= button.left && x < button.right && y >= button.top && y < button.bottom;
    let clicked = card.hold(WAIT, |x, y, hover| draw(hover, hover && on_button(x, y)))?;
    card.leave()?;
    match clicked {
        Some((x, y)) if on_button(x, y) => reveal(path),
        Some((x, _)) if x < 62.0 * s => play(path),
        Some(_) => open_lumen(1),
        None => {}
    }
    Ok(())
}

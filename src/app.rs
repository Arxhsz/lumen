//! Lumen: saved screenshots, saved videos and settings.
use crate::draw::{rect, Dib, Painter};
use crate::{config, hud, setup};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Instant, SystemTime};
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WIDTH: f32 = 920.0;
const HEIGHT: f32 = 685.0;
const SIDE: f32 = 220.0; // where the content starts
const TOP: f32 = 116.0; // where the scrolling part starts
const INNER: f32 = WIDTH - SIDE - 20.0;
const RADIUS: f32 = 10.0;
const WHITE: u32 = 0xFFFFFF;
const PAGES: [(&str, &str); 3] = [("\u{E8B9}", "Screenshots"), ("\u{E714}", "Videos"), ("\u{E713}", "Settings")];
const FPS: [u32; 3] = [15, 30, 60];
const RATES: [u32; 5] = [0, 4, 8, 16, 32];
const CODECS: [(&str, bool); 2] = [("H.264", false), ("HEVC", true)];
const SEGMENT: f32 = 48.0;
const ROW_HEIGHT: f32 = 52.0;
const SOUNDS: [&str; 4] = ["Off", "PC", "Mic", "Both"];

/// Top of settings row `i`.
fn row_at(i: usize) -> f32 {
    100.0 + i as f32 * 57.0
}

struct Item {
    path: String,
    name: String,
    bytes: u64,
    modified: SystemTime,
}

/// The mouse held down on the list. Positions are in unscaled units, with y
/// counted from the top of the whole list so scrolling does not move them.
struct Drag {
    from: (f32, f32),
    to: (f32, f32),
    pointer: f32, // where the mouse is in the window, for scrolling at the edges
    moved: bool,
    before: HashSet<String>, // what was already selected
}

/// "Made by": free to be picked up and thrown around the window.
struct Bubble {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    held: Option<Held>,
}

struct Held {
    from: (f32, f32),
    grip: (f32, f32), // where on the bubble it was picked up
    moved: bool,
    at: Instant,
}

const BUBBLE: (f32, f32) = (164.0, 36.0);

impl Bubble {
    fn area(&self) -> D2D_RECT_F {
        rect(self.x, self.y, BUBBLE.0, BUBBLE.1)
    }

    fn keep_inside(&mut self) {
        let (right, bottom) = (WIDTH - BUBBLE.0 - 8.0, HEIGHT - BUBBLE.1 - 8.0);
        if self.x < 8.0 || self.x > right {
            self.x = self.x.clamp(8.0, right);
            self.vx = -self.vx * 0.75;
        }
        if self.y < 44.0 || self.y > bottom {
            self.y = self.y.clamp(44.0, bottom);
            self.vy = -self.vy * 0.75;
        }
    }

    fn carry(&mut self, x: f32, y: f32) {
        let Some(held) = self.held.as_mut() else { return };
        held.moved |= (x - held.from.0).abs() > 5.0 || (y - held.from.1).abs() > 5.0;
        if !held.moved {
            return;
        }
        let time = held.at.elapsed().as_secs_f32().max(0.008);
        held.at = Instant::now();
        let (nx, ny) = (x - held.grip.0, y - held.grip.1);
        (self.vx, self.vy) = (((nx - self.x) / time).clamp(-2500.0, 2500.0), ((ny - self.y) / time).clamp(-2500.0, 2500.0));
        (self.x, self.y) = (nx, ny);
        self.keep_inside();
    }

    /// Lets go. True if it had been dragged, so it was not a click.
    fn drop_it(&mut self) -> bool {
        let Some(held) = self.held.take() else { return false };
        // Held still before letting go: it stays where it was put.
        if held.at.elapsed().as_millis() > 80 {
            (self.vx, self.vy) = (0.0, 0.0);
        }
        held.moved
    }

    fn glide(&mut self, dt: f32) -> bool {
        if self.held.is_some() || self.vx.abs() + self.vy.abs() < 40.0 {
            return false;
        }
        self.x += self.vx * dt;
        self.y += self.vy * dt;
        let slow = (-2.6 * dt).exp();
        self.vx *= slow;
        self.vy *= slow;
        self.keep_inside();
        true
    }
}

struct Thumb {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Close,
    Minimise,
    Page(usize),
    Open(usize),
    Reveal(usize),
    Delete(usize),
    OpenFolder,
    ChangeVideos,
    ChangePictures,
    Fps(u32),
    Rate(u32),
    Countdown,
    OpenWindow,
    Startup,
    Codec(bool),
    Select,
    SelectAll,
    DeleteSelected,
    Profile,
    Sound(u32),
    StopSharing,
    Share(usize),
}

struct State {
    painter: Painter,
    scale: f32,
    page: usize,
    settings: config::Settings,
    items: Vec<Item>,
    thumbs: HashMap<String, Option<Thumb>>,
    scroll: f32,
    target: f32,
    marker: f32, // where the sidebar highlight is, sliding towards the page
    hover: Option<Action>,
    selecting: bool,
    chosen: HashSet<String>,
    sure: Option<Instant>, // "delete selected" clicked once
    drag: Option<Drag>,
    bubble: Bubble,
    last: Instant, // the previous animation step
    sharing: Option<(usize, Instant)>, // share clicked once
    anim: [f32; 7],        // where each switch and slider is on its way
    armed: Option<(usize, Instant)>, // delete clicked once, waiting for the second
    hovered: Instant,
    turned: Instant,
}

const PROFILE: &str = "https://github.com/Arxhsz";

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

/// Files of one kind in the folder and one level below, newest first.
fn find(folder: &str, extension: &str) -> Vec<Item> {
    fn read(folder: &std::path::Path, extension: &str, deeper: bool, into: &mut Vec<Item>) {
        let Ok(entries) = std::fs::read_dir(folder) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if deeper {
                    read(&path, extension, false, into);
                }
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)) {
                let Ok(info) = entry.metadata() else { continue };
                into.push(Item {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    bytes: info.len(),
                    modified: info.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    path: path.to_string_lossy().into_owned(),
                });
            }
        }
    }
    let mut items = Vec::new();
    read(std::path::Path::new(folder), extension, true, &mut items);
    items.sort_by_key(|item| std::cmp::Reverse(item.modified));
    items
}

/// The picture Explorer would show for the file, as solid pixels.
fn thumbnail(path: &str) -> Option<Thumb> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let bitmap = factory.GetImage(SIZE { cx: 400, cy: 240 }, SIIGBF_BIGGERSIZEOK).ok()?;
        let mut shape = BITMAP::default();
        GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some((&mut shape as *mut BITMAP).cast()));
        let (width, height) = (shape.bmWidth, shape.bmHeight);
        let mut pixels = vec![0u8; (width.max(0) * height.max(0) * 4) as usize];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let lines = GetDIBits(dc, bitmap, 0, height.max(0) as u32, Some(pixels.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        let _ = DeleteObject(bitmap.into());
        if lines == 0 || pixels.is_empty() {
            return None;
        }
        // Without this the glass window adds the picture on top of the background: a white haze.
        pixels.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        Some(Thumb { width: width as u32, height: height as u32, pixels })
    }
}

fn age(modified: SystemTime) -> String {
    let seconds = modified.elapsed().map(|d| d.as_secs()).unwrap_or(0);
    match seconds {
        0..=59 => "Just now".into(),
        60..=3599 => format!("{} min ago", seconds / 60),
        3600..=86399 => format!("{} h ago", seconds / 3600),
        86400..=172799 => "Yesterday".into(),
        _ => format!("{} days ago", seconds / 86400),
    }
}

fn pick_folder(owner: HWND) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetOptions(dialog.GetOptions().ok()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.Show(Some(owner)).ok()?;
        let raw = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as _));
        path
    }
}

/// Sends files to the Recycle Bin, so they can be brought back.
fn recycle(window: HWND, paths: &[String]) -> bool {
    // The list of paths ends with two zeros.
    let mut from: Vec<u16> = paths.iter().flat_map(|p| p.encode_utf16().chain([0])).collect();
    from.push(0);
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: window,
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // Ask first if it could only be removed for good.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut operation) == 0 && !operation.fAnyOperationsAborted.as_bool() }
}

fn starts_at_sign_in() -> bool {
    setup::startup_link().is_ok_and(|link| link.exists())
}

impl State {
    fn reload(&mut self) {
        if let Ok(settings) = config::load() {
            self.settings = settings;
        }
        self.armed = None;
        self.sharing = None;
        self.items = match self.page {
            0 => find(&self.settings.pictures, "png"),
            1 => find(&self.settings.videos, "mp4"),
            _ => Vec::new(),
        };
        let items = &self.items;
        self.chosen.retain(|path| items.iter().any(|item| item.path == *path));
        self.target = self.target.clamp(0.0, self.most_scroll());
    }

    fn most_scroll(&self) -> f32 {
        let content = match self.page {
            0 => self.items.len().div_ceil(3) as f32 * 164.0,
            1 => self.items.len() as f32 * 86.0,
            _ => 0.0,
        };
        (content - (HEIGHT - TOP - 8.0)).max(0.0)
    }

    /// Where item `i` sits, after scrolling.
    fn place(&self, i: usize) -> D2D_RECT_F {
        if self.page == 0 {
            let width = (INNER - 24.0) / 3.0;
            rect(SIDE + (i % 3) as f32 * (width + 12.0), TOP + (i / 3) as f32 * 164.0 - self.scroll, width, 152.0)
        } else {
            rect(SIDE, TOP + i as f32 * 86.0 - self.scroll, INNER, 76.0)
        }
    }

    fn visible(&self) -> impl Iterator<Item = (usize, D2D_RECT_F)> + '_ {
        (0..self.items.len()).map(|i| (i, self.place(i))).filter(|(_, a)| a.bottom > TOP && a.top < HEIGHT)
    }

    fn reveal_button(&self, area: D2D_RECT_F) -> D2D_RECT_F {
        if self.page == 0 {
            rect(area.right - 38.0, area.top + 10.0, 28.0, 28.0)
        } else {
            rect(area.right - 52.0, area.top + 21.0, 38.0, 34.0)
        }
    }

    /// Left of the folder button.
    fn delete_button(&self, area: D2D_RECT_F) -> D2D_RECT_F {
        let b = self.reveal_button(area);
        let width = b.right - b.left;
        rect(b.left - width - 6.0, b.top, width, b.bottom - b.top)
    }

    /// Left of the delete button.
    fn share_button(&self, area: D2D_RECT_F) -> D2D_RECT_F {
        let b = self.delete_button(area);
        let width = b.right - b.left;
        rect(b.left - width - 6.0, b.top, width, b.bottom - b.top)
    }

    /// The choices of a segmented control, right aligned in its row.
    fn segments(row: usize, count: usize) -> impl Iterator<Item = D2D_RECT_F> {
        let start = WIDTH - 40.0 - count as f32 * SEGMENT;
        let y = row_at(row) + (ROW_HEIGHT - 28.0) / 2.0;
        (0..count).map(move |i| rect(start + i as f32 * SEGMENT, y, SEGMENT, 28.0))
    }

    /// The position every switch and slider is heading for.
    fn goals(&self) -> [f32; 7] {
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        [
            FPS.iter().position(|&v| v == self.settings.fps).unwrap_or(1) as f32,
            RATES.iter().position(|&v| v == self.settings.mbps).unwrap_or(0) as f32,
            flag(self.settings.hevc),
            flag(self.settings.countdown),
            flag(self.settings.open_window),
            flag(starts_at_sign_in()),
            self.settings.sound as f32,
        ]
    }

    /// Everything clickable, in unscaled units. Earlier entries win.
    fn areas(&self) -> Vec<(Action, D2D_RECT_F)> {
        let mut areas = vec![
            (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
            (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
        ];
        areas.push((Action::Profile, self.bubble.area()));
        for i in 0..PAGES.len() {
            areas.push((Action::Page(i), rect(20.0, 72.0 + i as f32 * 46.0, 180.0, 40.0)));
        }
        if self.page < 2 {
            if self.selecting {
                areas.push((Action::DeleteSelected, rect(WIDTH - 182.0, 60.0, 162.0, 34.0)));
                areas.push((Action::SelectAll, rect(WIDTH - 282.0, 60.0, 92.0, 34.0)));
                areas.push((Action::Select, rect(WIDTH - 374.0, 60.0, 84.0, 34.0)));
            } else {
                areas.push((Action::OpenFolder, rect(WIDTH - 152.0, 60.0, 132.0, 34.0)));
                areas.push((Action::Select, rect(WIDTH - 244.0, 60.0, 84.0, 34.0)));
            }
            for (i, area) in self.visible() {
                if !self.selecting {
                    areas.push((Action::Reveal(i), self.reveal_button(area)));
                    areas.push((Action::Delete(i), self.delete_button(area)));
                    areas.push((Action::Share(i), self.share_button(area)));
                }
                areas.push((Action::Open(i), area));
            }
        } else {
            for (i, action) in [Action::ChangeVideos, Action::ChangePictures].into_iter().enumerate() {
                areas.push((action, rect(WIDTH - 132.0, row_at(i) + 10.0, 94.0, 32.0)));
            }
            areas.extend(FPS.iter().zip(Self::segments(2, 3)).map(|(&v, a)| (Action::Fps(v), a)));
            areas.extend(RATES.iter().zip(Self::segments(3, 5)).map(|(&v, a)| (Action::Rate(v), a)));
            areas.extend(CODECS.iter().zip(Self::segments(4, 2)).map(|(&(_, v), a)| (Action::Codec(v), a)));
            for (i, action) in [Action::Countdown, Action::OpenWindow, Action::Startup].into_iter().enumerate() {
                areas.push((action, rect(WIDTH - 80.0, row_at(6 + i) + 15.0, 42.0, 22.0)));
            }
            areas.extend((0..4).zip(Self::segments(5, 4)).map(|(v, a)| (Action::Sound(v), a)));
            areas.push((Action::StopSharing, rect(WIDTH - 142.0, row_at(9) + 12.0, 104.0, 28.0)));
        }
        areas
    }

    fn hit(&self, lparam: LPARAM) -> Option<Action> {
        let x = (lparam.0 & 0xFFFF) as i16 as f32 / self.scale;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale;
        self.areas()
            .into_iter()
            .find(|(action, a)| {
                let hidden = matches!(action, Action::Open(_) | Action::Reveal(_) | Action::Delete(_) | Action::Share(_)) && y < TOP;
                !hidden && x >= a.left && x < a.right && y >= a.top && y < a.bottom
            })
            .map(|(action, _)| action)
    }

    /// One animation step. True if the window needs repainting.
    fn tick(&mut self) -> bool {
        let dt = self.last.elapsed().as_secs_f32().min(0.05);
        self.last = Instant::now();
        let ease = |rate: f32| 1.0 - (-rate * dt).exp();
        let flying = self.bubble.glide(dt);
        let mut moving = flying || self.turned.elapsed().as_secs_f32() < 0.3 || self.hovered.elapsed().as_secs_f32() < 0.2;
        for (value, goal) in [(&mut self.scroll, self.target), (&mut self.marker, self.page as f32)] {
            let gap = goal - *value;
            if gap.abs() > 0.004 {
                *value += gap * ease(17.0);
                moving = true;
            } else if gap != 0.0 {
                *value = goal;
                moving = true;
            }
        }
        if self.armed.is_some_and(|(_, at)| at.elapsed().as_secs() >= 3) {
            self.armed = None;
            moving = true;
        }
        if self.sure.is_some_and(|at| at.elapsed().as_secs() >= 3) {
            self.sure = None;
            moving = true;
        }
        let goals = self.goals();
        for (value, goal) in self.anim.iter_mut().zip(goals) {
            let gap = goal - *value;
            if gap != 0.0 {
                *value = if gap.abs() > 0.01 { *value + gap * ease(20.0) } else { goal };
                moving = true;
            }
        }
        if self.sharing.is_some_and(|(_, at)| at.elapsed().as_secs() >= 4) {
            self.sharing = None;
            moving = true;
        }
        // Dragging past the top or bottom scrolls the list.
        if let Some((x, y)) = self.drag.as_ref().filter(|d| d.moved).map(|d| (d.to.0, d.pointer)) {
            let speed = if y > HEIGHT - 30.0 { 750.0 * dt } else if y < TOP + 16.0 { -750.0 * dt } else { 0.0 };
            if speed != 0.0 {
                self.target = (self.scroll + speed).clamp(0.0, self.most_scroll());
                self.scroll = self.target;
                self.drag_to(x, y);
                moving = true;
            }
        }
        // One missing picture per step, so scrolling never stalls.
        let missing = self.visible().map(|(i, _)| self.items[i].path.clone()).find(|p| !self.thumbs.contains_key(p));
        if let Some(path) = missing {
            let thumb = thumbnail(&path);
            self.thumbs.insert(path, thumb);
            moving = true;
        }
        moving
    }

    fn paint(&self, window: HWND, dc: HDC) -> Result<()> {
        let mut client = RECT::default();
        unsafe { GetClientRect(window, &mut client)? };
        let dib = Dib::new(client.right, client.bottom)?;
        let s = self.scale;
        let painter = &self.painter;
        let at = |a: D2D_RECT_F| rect(a.left * s, a.top * s, (a.right - a.left) * s, (a.bottom - a.top) * s);
        let r = |x: f32, y: f32, w: f32, h: f32| rect(x * s, y * s, w * s, h * s);
        let heading = painter.font(24.0 * s, true)?;
        let title = painter.font(13.5 * s, true)?;
        let body = painter.font(12.5 * s, false)?;
        let small = painter.font(11.0 * s, false)?;
        let icons = painter.icons(14.0 * s)?;
        // How far the hover highlight has faded in on `action`.
        let glow = |action: Action| {
            if self.hover == Some(action) {
                (self.hovered.elapsed().as_secs_f32() / 0.14).min(1.0)
            } else {
                0.0
            }
        };
        // New pages fade and rise into place.
        let t = (self.turned.elapsed().as_secs_f32() / 0.26).min(1.0);
        let shown = 1.0 - (1.0 - t).powi(3);
        let rise = (1.0 - shown) * 14.0;

        painter.begin(&dib, &dib.bounds())?;
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x000000, 0.72)?;

        if self.page < 2 {
            // Rows scroll away under the heading.
            painter.clip(r(0.0, TOP - 4.0, WIDTH, HEIGHT));
            for (i, area) in self.visible() {
                let item = &self.items[i];
                let armed = self.armed.is_some_and(|(n, _)| n == i);
                let over = glow(Action::Open(i)).max(glow(Action::Reveal(i))).max(glow(Action::Delete(i))).max(glow(Action::Share(i)));
                let a = rect(area.left, area.top + rise, area.right - area.left, area.bottom - area.top);
                painter.fill(at(a), RADIUS * s, WHITE, (0.055 + 0.07 * over) * shown)?;
                let picture = if self.page == 0 {
                    rect(a.left + 6.0, a.top + 6.0, a.right - a.left - 12.0, 112.0)
                } else {
                    rect(a.left + 8.0, a.top + 8.0, 108.0, 60.0)
                };
                painter.fill(at(picture), 6.0 * s, 0x000000, 0.5 * shown)?;
                if let Some(Some(thumb)) = self.thumbs.get(&item.path) {
                    painter.picture(&thumb.pixels, thumb.width, thumb.height, at(picture), self.page == 0)?;
                }
                if self.page == 0 {
                    painter.text(&age(item.modified), r(a.left + 12.0, a.top + 124.0, 130.0, 22.0), &body, false, WHITE, 0.85 * shown)?;
                } else {
                    let x = a.left + 132.0;
                    painter.text(&age(item.modified), r(x, a.top + 16.0, 380.0, 22.0), &title, false, WHITE, shown)?;
                    let about = format!("{:.1} MB  \u{00B7}  {}", item.bytes as f64 / 1_048_576.0, item.name);
                    painter.text(&about, r(x, a.top + 41.0, 440.0, 18.0), &small, false, WHITE, 0.5 * shown)?;
                    painter.text("\u{E768}", at(picture), &icons, true, WHITE, (0.55 + 0.45 * over) * shown)?;
                }
                if self.selecting {
                    let picked = self.chosen.contains(&item.path);
                    let mark = if self.page == 0 {
                        rect(a.left + 16.0, a.top + 16.0, 22.0, 22.0)
                    } else {
                        rect(a.right - 40.0, a.top + 27.0, 22.0, 22.0)
                    };
                    painter.fill(at(mark), 11.0 * s, WHITE, if picked { shown } else { 0.45 * shown })?;
                    if picked {
                        painter.text("\u{E73E}", at(mark), &painter.icons(11.0 * s)?, true, 0x000000, shown)?;
                    } else {
                        let inner = rect(mark.left + 2.0, mark.top + 2.0, 18.0, 18.0);
                        painter.fill(at(inner), 9.0 * s, 0x101010, shown)?;
                    }
                }
                // The folder button: always on videos, on hover for pictures.
                let visibility = if self.selecting { 0.0 } else if self.page == 0 { over } else { shown };
                if visibility > 0.01 {
                    let b = self.reveal_button(a);
                    painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * visibility)?;
                    painter.fill(at(b), 8.0 * s, WHITE, (0.08 + 0.18 * glow(Action::Reveal(i))) * visibility)?;
                    painter.text("\u{E838}", at(b), &icons, true, WHITE, visibility)?;
                }
                // Share asks too: the second click uploads.
                let asking = self.sharing.is_some_and(|(n, _)| n == i);
                let seen = if asking { 1.0 } else { visibility };
                if seen > 0.01 {
                    let b = self.share_button(a);
                    painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * seen)?;
                    let lit = if asking { 1.0 } else { 0.08 + 0.18 * glow(Action::Share(i)) };
                    painter.fill(at(b), 8.0 * s, WHITE, lit * seen)?;
                    painter.text("\u{E72D}", at(b), &icons, true, if asking { 0x000000 } else { WHITE }, seen)?;
                    if asking {
                        let note = if self.page == 0 {
                            rect(a.left + 8.0, b.bottom + 6.0, a.right - a.left - 16.0, 30.0)
                        } else {
                            rect(b.left - 216.0, b.top, 210.0, b.bottom - b.top)
                        };
                        painter.fill(at(note), 8.0 * s, 0x000000, 0.9)?;
                        painter.text("Click again to make a link", at(note), &small, true, WHITE, 1.0)?;
                    }
                }
                // Delete turns solid white after one click; the second click does it.
                let visibility = if armed { 1.0 } else { visibility };
                if visibility > 0.01 {
                    let b = self.delete_button(a);
                    painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * visibility)?;
                    let lit = if armed { 1.0 } else { 0.08 + 0.18 * glow(Action::Delete(i)) };
                    painter.fill(at(b), 8.0 * s, WHITE, lit * visibility)?;
                    painter.text("\u{E74D}", at(b), &icons, true, if armed { 0x000000 } else { WHITE }, visibility)?;
                    if armed {
                        let note = rect(b.left - 154.0, b.top, 148.0, b.bottom - b.top);
                        painter.fill(at(note), 8.0 * s, 0x000000, 0.85)?;
                        painter.text("Click again to delete", at(note), &small, true, WHITE, 1.0)?;
                    }
                }
            }
            if let Some(drag) = self.drag.as_ref().filter(|d| d.moved) {
                let (x, y) = (drag.from.0.min(drag.to.0), drag.from.1.min(drag.to.1) - self.scroll);
                let (w, h) = ((drag.from.0 - drag.to.0).abs(), (drag.from.1 - drag.to.1).abs());
                painter.fill(r(x, y, w, h), 4.0 * s, WHITE, 0.14)?;
                for edge in [r(x, y, w, 1.0), r(x, y + h - 1.0, w, 1.0), r(x, y, 1.0, h), r(x + w - 1.0, y, 1.0, h)] {
                    painter.fill(edge, 0.0, WHITE, 0.7)?;
                }
            }
            if self.items.is_empty() {
                let empty = if self.page == 0 { "No screenshots yet. Press PrtScn." } else { "No videos yet. Hold PrtScn to record." };
                painter.text(empty, r(SIDE, 280.0, INNER, 30.0), &painter.font(14.0 * s, false)?, true, WHITE, 0.55 * shown)?;
            }
            painter.unclip();
            let count = match (self.items.len(), self.page) {
                (1, 0) => "1 screenshot".to_string(),
                (n, 0) => format!("{n} screenshots"),
                (1, _) => "1 video".to_string(),
                (n, _) => format!("{n} videos"),
            };
            painter.text(&count, r(SIDE, 86.0 + rise, 300.0, 20.0), &body, false, WHITE, 0.5 * shown)?;
            let button = |x: f32, w: f32, label: &str, action: Action, solid: bool| -> Result<()> {
                let b = r(x, 60.0, w, 34.0);
                painter.fill(b, 8.0 * s, WHITE, if solid { 1.0 } else { 0.08 + 0.1 * glow(action) })?;
                painter.text(label, b, &body, true, if solid { 0x000000 } else { WHITE }, 1.0)
            };
            if self.selecting {
                let n = self.chosen.len();
                let label = if self.sure.is_some() { format!("Confirm: delete {n}") } else { format!("Delete {n} selected") };
                button(WIDTH - 182.0, 162.0, &label, Action::DeleteSelected, self.sure.is_some())?;
                button(WIDTH - 282.0, 92.0, "Select all", Action::SelectAll, false)?;
                button(WIDTH - 374.0, 84.0, "Cancel", Action::Select, false)?;
            } else {
                button(WIDTH - 152.0, 132.0, "Open folder", Action::OpenFolder, false)?;
                button(WIDTH - 244.0, 84.0, "Select", Action::Select, false)?;
            }
        } else {
            let row = |i: usize, label: &str, hint: &str| -> Result<()> {
                let y = row_at(i) + rise;
                painter.fill(r(SIDE, y, INNER, ROW_HEIGHT), RADIUS * s, WHITE, 0.05 * shown)?;
                painter.text(label, r(SIDE + 18.0, y + 7.0, 420.0, 20.0), &title, false, WHITE, shown)?;
                painter.text(hint, r(SIDE + 18.0, y + 27.0, 420.0, 18.0), &small, false, WHITE, 0.45 * shown)
            };
            row(0, "Video folder", &self.settings.videos)?;
            row(1, "Screenshot folder", &self.settings.pictures)?;
            row(2, "Frames per second", "Higher is smoother and makes bigger files")?;
            row(3, "Video bitrate (Mbps)", "Higher is sharper")?;
            row(4, "Video codec", "H.264 is fastest and plays anywhere. HEVC makes smaller files")?;
            row(5, "Sound in videos", "What the PC plays, your microphone, or both")?;
            row(9, "Share links", "Every link works for 1 hour, then stops")?;
            row(6, "Countdown before recording", "A short 3, 2, 1 in the corner")?;
            row(7, "Open the window right away", "Off: a notification you can click")?;
            row(8, "Start when I sign in", "Keeps the screenshot keys ready")?;
            for (i, action) in [Action::ChangeVideos, Action::ChangePictures].into_iter().enumerate() {
                let b = r(WIDTH - 132.0, row_at(i) + 10.0 + rise, 94.0, 32.0);
                painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(action)) * shown)?;
                painter.text("Change", b, &body, true, WHITE, shown)?;
            }
            // One track with a white pill that slides to the choice.
            let slider = |line: usize, labels: &[String], actions: &[Action], value: f32| -> Result<()> {
                let areas: Vec<_> = Self::segments(line, labels.len()).collect();
                let (first, y) = (areas[0].left, areas[0].top + rise);
                painter.fill(r(first - 2.0, y - 2.0, labels.len() as f32 * SEGMENT + 4.0, 32.0), 16.0 * s, WHITE, 0.07 * shown)?;
                painter.fill(r(first + value * SEGMENT, y, SEGMENT, 28.0), 14.0 * s, WHITE, shown)?;
                for (i, (label, area)) in labels.iter().zip(&areas).enumerate() {
                    let under = (value - i as f32).abs() < 0.5;
                    let ink = if under { 0x000000 } else { WHITE };
                    let alpha = if under { 1.0 } else { 0.6 + 0.4 * glow(actions[i]) };
                    painter.text(label, r(area.left, y, SEGMENT, 28.0), &body, true, ink, alpha * shown)?;
                }
                Ok(())
            };
            let rates: Vec<String> = RATES.iter().map(|&v| if v == 0 { "Auto".into() } else { v.to_string() }).collect();
            slider(2, &FPS.map(|v| v.to_string()), &FPS.map(Action::Fps), self.anim[0])?;
            slider(3, &rates, &RATES.map(Action::Rate), self.anim[1])?;
            slider(4, &CODECS.map(|c| c.0.to_string()), &CODECS.map(|c| Action::Codec(c.1)), self.anim[2])?;
            slider(5, &SOUNDS.map(String::from), &[0, 1, 2, 3].map(Action::Sound), self.anim[6])?;
            let stop = r(WIDTH - 142.0, row_at(9) + 12.0 + rise, 104.0, 28.0);
            painter.fill(stop, 14.0 * s, WHITE, (0.08 + 0.1 * glow(Action::StopSharing)) * shown)?;
            painter.text("Stop all links", stop, &small, true, WHITE, shown)?;
            for (i, action) in [Action::Countdown, Action::OpenWindow, Action::Startup].into_iter().enumerate() {
                let on = self.anim[3 + i];
                let y = row_at(6 + i) + 15.0 + rise;
                let track = r(WIDTH - 80.0, y, 42.0, 22.0);
                painter.fill(track, 11.0 * s, WHITE, (0.16 + 0.08 * glow(action) + 0.84 * on) * shown)?;
                let ink = if on > 0.5 { 0x000000 } else { WHITE };
                painter.fill(r(WIDTH - 77.0 + 20.0 * on, y + 3.0, 16.0, 16.0), 8.0 * s, ink, shown)?;
            }
        }

        // Sidebar.
        painter.logo(32.0 * s, 20.0 * s, 28.0 * s)?;
        painter.text("Lumen", r(68.0, 14.0, 130.0, 40.0), &painter.font(19.0 * s, true)?, false, WHITE, 1.0)?;
        painter.fill(r(20.0, 72.0 + self.marker * 46.0, 180.0, 40.0), 8.0 * s, WHITE, 0.11)?;
        painter.fill(r(20.0, 82.0 + self.marker * 46.0, 3.0, 20.0), 1.5 * s, WHITE, 1.0)?;
        for (i, (glyph, label)) in PAGES.iter().enumerate() {
            let y = 72.0 + i as f32 * 46.0;
            painter.fill(r(20.0, y, 180.0, 40.0), 8.0 * s, WHITE, 0.06 * glow(Action::Page(i)))?;
            painter.text(glyph, r(32.0, y, 28.0, 40.0), &icons, true, WHITE, 0.95)?;
            painter.text(label, r(68.0, y, 124.0, 40.0), &body, false, WHITE, if self.page == i { 1.0 } else { 0.72 })?;
        }
        let over = glow(Action::Profile);
        let (x, y, w, h) = (self.bubble.x, self.bubble.y, BUBBLE.0, BUBBLE.1);
        for (grow, alpha) in [(7.0, 0.025), (3.0, 0.05)] {
            painter.fill(r(x - grow, y - grow, w + 2.0 * grow, h + 2.0 * grow), (h / 2.0 + grow) * s, WHITE, alpha + 0.02 * over)?;
        }
        painter.fill(r(x, y, w, h), h / 2.0 * s, 0x202020, 0.96)?;
        painter.fill(r(x, y, w, h), h / 2.0 * s, WHITE, 0.06 + 0.1 * over)?;
        painter.text("Made by Arxhsz", r(x, y, w, h), &small, true, WHITE, 0.75 + 0.25 * over)?;
        painter.text(PAGES[self.page].1, r(SIDE, 52.0 + rise, 400.0, 34.0), &heading, false, WHITE, shown)?;
        for (action, glyph, x) in [(Action::Minimise, "\u{E921}", WIDTH - 92.0), (Action::Close, "\u{E8BB}", WIDTH - 46.0)] {
            let over = glow(action);
            let (rgb, alpha) = if action == Action::Close { (0xC42B1C, over) } else { (WHITE, 0.1 * over) };
            painter.fill(r(x, 0.0, 46.0, 40.0), 0.0, rgb, alpha)?;
            painter.text(glyph, r(x, 0.0, 46.0, 40.0), &painter.icons(10.0 * s)?, true, WHITE, 1.0)?;
        }
        painter.end()?;

        unsafe {
            BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY)
        }
    }

    fn click(&mut self, window: HWND, action: Action) -> bool {
        if !matches!(action, Action::Delete(_)) {
            self.armed = None;
        }
        if !matches!(action, Action::DeleteSelected) {
            self.sure = None;
        }
        if !matches!(action, Action::Share(_)) {
            self.sharing = None;
        }
        match action {
            Action::Share(i) => {
                if self.sharing.take().is_some_and(|(n, _)| n == i) {
                    if let (Some(item), Ok(exe)) = (self.items.get(i), std::env::current_exe()) {
                        let _ = std::process::Command::new(exe).arg("--share").arg(&item.path).spawn();
                    }
                } else {
                    self.sharing = Some((i, Instant::now()));
                }
            }
            Action::Profile => hud::play(PROFILE),
            Action::Select => {
                self.selecting = !self.selecting;
                self.chosen.clear();
            }
            Action::SelectAll => self.chosen = self.items.iter().map(|item| item.path.clone()).collect(),
            Action::Open(i) if self.selecting => {
                if let Some(item) = self.items.get(i) {
                    if !self.chosen.remove(&item.path) {
                        self.chosen.insert(item.path.clone());
                    }
                }
            }
            // The second click does the deleting, in the caller.
            Action::DeleteSelected => self.sure = (!self.chosen.is_empty()).then(Instant::now),
            Action::Codec(hevc) => self.settings.hevc = hevc,
            Action::Sound(value) => self.settings.sound = value,
            Action::StopSharing => crate::start(Some("--unshare")),
            // The second click is handled by the caller, which does the deleting.
            Action::Delete(i) => self.armed = Some((i, Instant::now())),
            Action::Close => return true,
            Action::Minimise => unsafe {
                let _ = ShowWindowAsync(window, SW_MINIMIZE);
            },
            Action::Page(page) if page != self.page => {
                self.page = page;
                (self.scroll, self.target) = (0.0, 0.0);
                self.turned = Instant::now();
                self.selecting = false;
                self.chosen.clear();
                self.reload();
            }
            Action::Open(i) => {
                if let Some(item) = self.items.get(i) {
                    if self.page == 0 {
                        if let Ok(exe) = std::env::current_exe() {
                            let _ = std::process::Command::new(exe).arg("--open").arg(&item.path).spawn();
                        }
                    } else {
                        hud::play(&item.path);
                    }
                }
            }
            Action::Reveal(i) => {
                if let Some(item) = self.items.get(i) {
                    hud::reveal(&item.path);
                }
            }
            Action::OpenFolder => {
                let folder = if self.page == 0 { &self.settings.pictures } else { &self.settings.videos };
                let _ = std::fs::create_dir_all(folder);
                hud::play(folder);
            }
            Action::Fps(value) => self.settings.fps = value,
            Action::Rate(value) => self.settings.mbps = value,
            Action::Countdown => self.settings.countdown = !self.settings.countdown,
            Action::OpenWindow => self.settings.open_window = !self.settings.open_window,
            Action::Startup => {
                if let Ok(link) = setup::startup_link() {
                    if link.exists() {
                        let _ = std::fs::remove_file(link);
                    } else {
                        let _ = setup::make_shortcut(&link, "--listen");
                    }
                }
            }
            Action::Page(_) | Action::ChangeVideos | Action::ChangePictures => {}
        }
        if matches!(action, Action::Fps(_) | Action::Rate(_) | Action::Codec(_) | Action::Sound(_) | Action::Countdown | Action::OpenWindow) {
            let _ = self.settings.save();
        }
        false
    }

    fn pointer(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xFFFF) as i16 as f32 / self.scale;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale;
        (x, y)
    }

    /// Starts watching for a drag if the press was on the list.
    fn press(&mut self, lparam: LPARAM) -> bool {
        let (x, y) = self.pointer(lparam);
        if self.hit(lparam) == Some(Action::Profile) {
            let grip = (x - self.bubble.x, y - self.bubble.y);
            (self.bubble.vx, self.bubble.vy) = (0.0, 0.0);
            self.bubble.held = Some(Held { from: (x, y), grip, moved: false, at: Instant::now() });
            return true;
        }
        if self.page >= 2 || self.items.is_empty() || x < SIDE - 12.0 || y < TOP - 4.0 {
            return false;
        }
        let at = (x, y + self.scroll);
        let before = if self.selecting { self.chosen.clone() } else { HashSet::new() };
        self.drag = Some(Drag { from: at, to: at, pointer: y, moved: false, before });
        true
    }

    fn drag_to(&mut self, x: f32, y: f32) {
        let scroll = self.scroll;
        let Some(drag) = self.drag.as_mut() else { return };
        drag.pointer = y;
        drag.to = (x, y + scroll);
        if !drag.moved && (drag.to.0 - drag.from.0).abs() < 5.0 && (drag.to.1 - drag.from.1).abs() < 5.0 {
            return;
        }
        drag.moved = true;
        let (left, right) = (drag.from.0.min(drag.to.0), drag.from.0.max(drag.to.0));
        let (top, bottom) = (drag.from.1.min(drag.to.1), drag.from.1.max(drag.to.1));
        let mut chosen = drag.before.clone();
        for i in 0..self.items.len() {
            let a = self.place(i);
            if a.left < right && a.right > left && a.top + scroll < bottom && a.bottom + scroll > top {
                chosen.insert(self.items[i].path.clone());
            }
        }
        if let Some(drag) = &self.drag {
            if drag.moved {
                self.selecting = true;
                self.chosen = chosen;
                self.sure = None;
                self.armed = None;
            }
        }
    }

    fn hover_on(&mut self, now: Option<Action>) {
        if now != self.hover {
            self.hover = now;
            self.hovered = Instant::now();
        }
    }
}

fn redraw(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        // Draw the title bar ourselves.
        WM_NCCALCSIZE if wparam.0 != 0 => {
            let area = &mut (*(lparam.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0];
            let top = area.top;
            let result = DefWindowProcW(window, message, wparam, lparam);
            area.top = top;
            return result;
        }
        _ => {}
    }
    let mut close = false;
    let mut browse = None;
    let mut remove = None;
    let handled = STATE.with(|cell| {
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
            WM_NCHITTEST => {
                let mut at = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(window, &mut at);
                let title = (at.y as f32) < 40.0 * state.scale && (at.x as f32) < (WIDTH - 92.0) * state.scale;
                return Some(LRESULT(if title { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_ACTIVATE if wparam.0 & 0xFFFF != 0 => {
                state.reload();
                redraw(window);
            }
            WM_MOUSEWHEEL => {
                let turns = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                state.target = (state.target - turns * 110.0).clamp(0.0, state.most_scroll());
            }
            WM_LBUTTONDOWN => {
                if state.press(lparam) {
                    SetCapture(window);
                }
            }
            WM_CAPTURECHANGED => {
                state.drag = None;
                state.bubble.held = None;
            }
            WM_MOUSEMOVE => {
                if state.bubble.held.is_some() {
                    let (x, y) = state.pointer(lparam);
                    state.bubble.carry(x, y);
                    redraw(window);
                }
                if state.drag.is_some() {
                    let (x, y) = state.pointer(lparam);
                    state.drag_to(x, y);
                    redraw(window);
                }
                state.hover_on(state.hit(lparam));
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: window,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut track);
            }
            WM_MOUSELEAVE => {
                state.hover_on(None);
                redraw(window);
            }
            WM_LBUTTONUP => {
                // Letting go after a drag only finishes the drag.
                let dragged = state.drag.take().is_some_and(|d| d.moved) | state.bubble.drop_it();
                let _ = ReleaseCapture();
                redraw(window);
                if let Some(action) = state.hit(lparam).filter(|_| !dragged) {
                    let second = match action {
                        Action::Delete(i) if state.armed.is_some_and(|(n, _)| n == i) => state.items.get(i),
                        _ => None,
                    };
                    if let Some(item) = second {
                        remove = Some(vec![item.path.clone()]);
                        state.armed = None;
                    } else if action == Action::DeleteSelected && state.sure.is_some() {
                        remove = Some(state.chosen.iter().cloned().collect::<Vec<_>>());
                        state.sure = None;
                    } else if matches!(action, Action::ChangeVideos | Action::ChangePictures) {
                        browse = Some(action);
                    } else {
                        close = state.click(window, action);
                    }
                    redraw(window);
                }
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => close = true,
            _ => return None,
        }
        Some(LRESULT(0))
    });
    // Deleting and the folder dialog can run their own message loops, so the
    // state must be free while they do.
    if let Some(paths) = remove {
        if recycle(window, &paths) {
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    for path in &paths {
                        state.thumbs.remove(path);
                    }
                    state.selecting = false;
                    state.chosen.clear();
                    state.hover = None;
                    state.reload();
                }
            });
            redraw(window);
        }
    }
    if let Some(action) = browse {
        if let Some(folder) = pick_folder(window) {
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    if action == Action::ChangeVideos {
                        state.settings.videos = folder;
                    } else {
                        state.settings.pictures = folder;
                    }
                    let _ = state.settings.save();
                }
            });
            redraw(window);
        }
    }
    if close {
        let _ = DestroyWindow(window);
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

pub fn show() -> Result<()> {
    unsafe {
        // One window is enough: bring the open one forward.
        if let (Ok(open), None) = (FindWindowW(w!("SnipTextApp"), w!("Lumen")), std::env::var_os("LUMEN_SETTINGS")) {
            let _ = ShowWindow(open, SW_RESTORE);
            let _ = SetForegroundWindow(open);
            return Ok(());
        }
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("SnipTextApp"),
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as *const u16))?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);
        let s = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((WIDTH * s) as i32, (HEIGHT * s) as i32);
        let mut state = State {
            painter: Painter::new(true)?,
            scale: s,
            page: 0,
            settings: config::load()?,
            items: Vec::new(),
            thumbs: HashMap::new(),
            scroll: 0.0,
            target: 0.0,
            marker: 0.0,
            hover: None,
            armed: None,
            selecting: false,
            chosen: HashSet::new(),
            sure: None,
            drag: None,
            bubble: Bubble { x: 24.0, y: HEIGHT - 60.0, vx: 0.0, vy: 0.0, held: None },
            last: Instant::now(),
            sharing: None,
            anim: [0.0; 7],
            hovered: Instant::now(),
            turned: Instant::now(),
        };
        state.reload();
        state.anim = state.goals();
        STATE.with(|cell| *cell.borrow_mut() = Some(state));
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0), class.lpszClassName, w!("Lumen"), WS_CAPTION | WS_MINIMIZEBOX,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2, (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width, height, None, None, Some(instance), None,
        )?;
        for (attribute, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1), (DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0)] {
            let _ = DwmSetWindowAttribute(window, attribute, (&value as *const i32).cast(), 4);
        }
        crate::draw::set_icons(window);
        DwmExtendFrameIntoClientArea(window, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;
        SetWindowPos(window, None, 0, 0, width, height, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER)?;
        let mut client = RECT::default();
        GetClientRect(window, &mut client)?;
        SetWindowPos(window, None, 0, 0, 2 * width - client.right, 2 * height - client.bottom, SWP_NOMOVE | SWP_NOZORDER)?;
        SetTimer(Some(window), 1, 100, None); // wakes the loop for timeouts
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);

        // While something moves, draw one frame per screen refresh; otherwise sleep.
        let mut message = MSG::default();
        let mut moving = true;
        'run: loop {
            if moving {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_QUIT {
                        break 'run;
                    }
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            } else {
                if !GetMessageW(&mut message, None, 0, 0).as_bool() {
                    break;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            moving = !IsIconic(window).as_bool()
                && STATE.with(|cell| cell.borrow_mut().as_mut().is_some_and(State::tick));
            if moving {
                redraw(window);
                let _ = UpdateWindow(window);
                let _ = DwmFlush();
            }
        }
        Ok(())
    }
}

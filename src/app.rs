//! Lumen: saved screenshots, saved videos and settings.
use crate::clip;
use crate::player::{Viewer, SECOND};
use crate::search;
use crate::wipe::{self, Wipe};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use crate::field::Field;
use crate::draw::{rect, Dib, Painter};
use crate::{config, hud, setup};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};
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
const RED: u32 = 0xD93A40; // only for what erases
const SIDE: f32 = 196.0; // where the content starts
const TOP: f32 = 116.0; // where the scrolling part starts
const INNER: f32 = WIDTH - SIDE - 20.0;
const RADIUS: f32 = 10.0;
const WHITE: u32 = 0xFFFFFF;
const PAGES: [(&str, &str); 4] = [
    ("\u{E8B9}", "Screenshots"),
    ("\u{E714}", "Videos"),
    ("\u{E8C6}", "Clips"),
    ("\u{E713}", "Settings"),
];
const FPS: [u32; 3] = [15, 30, 60];
const RATES: [u32; 5] = [0, 4, 8, 16, 32];
const CODECS: [(&str, bool); 2] = [("H.264", false), ("HEVC", true)];
const SEGMENT: f32 = 48.0;
const PAGE_UP: u32 = 0x21;
const PAGE_DOWN: u32 = 0x22;
const DELETE_KEY: u32 = 0x2E;
/// How many links fit under the two sharing rows.
const LINKS: usize = 8;
/// Settings tabs, left to right: which page each shows, and its name.
const TABS: [(usize, &str); 5] = [(2, "General"), (0, "Recording"), (1, "Clipping"), (5, "Overlay"), (3, "Sharing")];
const ROW_HEIGHT: f32 = 52.0;
const VOLUME_TRACK: f32 = 92.0;
const SOUNDS: [&str; 4] = ["Off", "PC", "Mic", "Both"];
const SPLASH: f32 = 2.2; // seconds the first start's welcome lasts

/// The time now, the very first time Lumen's window opens on this PC.
fn first_start() -> Option<Instant> {
    let seen = config::data_folder().ok()?.join("welcomed");
    if seen.exists() {
        return None;
    }
    std::fs::write(seen, "").ok()?;
    Some(Instant::now())
}

/// Top of settings row `i`.
fn row_at(i: usize) -> f32 {
    100.0 + i as f32 * 57.0
}

struct Item {
    path: String,
    name: String,
    bytes: u64,
    modified: SystemTime,
    nickname: String,
    kill: bool,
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

const BUBBLE: (f32, f32) = (110.0, 24.0);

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
    Customize,
    EditSave(u8),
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
    Size(usize, u32), // which of video, clip and screenshot, and its limit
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
    Clip,
    ClipSeconds(u32),
    ClipAuto(bool),
    BindKey(usize),
    RemoveKey(usize),
    Tab(usize),
    CancelBind,
    Trim(usize),
    Rename(usize),
    SaveNickname,
    RenameFile,
    CancelEdit,
    VoiceOn,           // "Lumen, clip that"
    AutoKill,
    Stats,             // the performance panel
    StatsGames,
    StatsPin,
    Microphone,        // the next one along
    MicVolume,         // dragged along its track
    ClipScreen(usize), // 0 follows; otherwise that screen, counted from 1
    AllowFps,          // ask Windows for the true frame rate
    EditWords,
    ShareWords,
    Share(usize),
    PlayPause,
    FullScreen,
    ClosePlayer,
    Seek,
    Search,
    ClearSearch,
    BindOpen,
    ClearOpen,
    SearchOn,
    ObjectsOn,
    SoundsOn,
    Tutorial,
    News,
    CloseNews,
    Credits,
    GitHub,
    UiSoundsOn,
    QuietOn,
    NameField,
    Link(usize), // a row of the link history
    ClearLinks,
    CheckUpdate,
    AutoUpdate,
    UpdateNow,
    UpdateLater,
    AskWipe(Wipe), // the two buttons that erase, which ask first
    ConfirmWipe,
    CancelWipe,
}

struct State {
    painter: Painter,
    scale: f32,
    page: usize,
    settings: config::Settings,
    items: Vec<Item>,
    thumbs: HashMap<String, Option<Thumb>>,
    retried: Instant,       // when failed previews were last dropped
    previews: Previews,     // where pictures are made
    making: Option<String>, // the one being made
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
    editing: Option<(String, Field)>, // file being named, and the name box
    picking: bool,                    // the mouse is selecting in the name box
    links: Vec<(u64, String)>,        // files shared before, newest first
    pinned: bool,       // the performance panel, as last looked
    mics: Vec<(String, String)>,
    ear: Option<(crate::sound::Ear, crate::sound::Listening)>, // while its row is on screen
    heard: (bool, f32), // muted, and how loud
    access: Option<crate::allow::Access>, // looked up when the tab is first shown
    allowing: Option<Receiver<crate::allow::Access>>,
    tried: Instant,     // when a microphone was last looked for
    peeked: Instant,    // when the panel's pin was last looked at
    suggestion: Option<String>,       // the page offering your learned words, if any
    ticked: Instant,                  // when the countdown on a live link was last drawn
    tab: usize, // which half of Settings
    binding: Option<usize>, // which clip key is being chosen
    anim: [f32; 26],        // where each switch and slider is on its way
    armed: Option<(usize, Instant)>, // delete clicked once, waiting for the second
    hovered: Instant,
    turned: Instant,
    shine: Instant, // the drifting light round the search box
    viewer: Option<Viewer>, // the video being watched
    designing: Option<std::cell::RefCell<crate::editor::Editor>>, // the overlay editor
    full: bool,             // it covers the whole screen
    seeking: bool,
    turning: bool, // the microphone's volume is being dragged
    updating: Option<Instant>, // when Update was pressed
    size: (f32, f32),   // of the window, in unscaled units
    watched: Instant,   // when the folder was last looked at
    listed: Vec<(String, u64)>, // what was in it then
    lengths: HashMap<String, (u64, Option<u32>)>, // of videos, in seconds, by file size
    query: String,
    typing: bool, // the search box has the keyboard
    splash: Option<Instant>, // the first start's welcome, over everything
    search: Field, // its text, with the caret and selection
    marking: bool, // the mouse is selecting in it
    typed: Instant,
    index: search::Index,
    worker: Option<(Sender<search::Job>, Receiver<search::Found>)>,
    waiting: HashSet<String>, // screenshots handed to the worker and not back yet
    left: (usize, usize),     // screenshots read, and how many there are to read
    sights: search::Sights,
    asked: Option<(String, Vec<Vec<f32>>)>, // the search, as the model sees it
    others: Vec<Vec<f32>>,
    asking: bool,
    no_model: bool, // object search will not run on this PC
    account: Option<crate::share::Account>,
    update: Option<String>, // a newer version that is out
    offer: bool,            // asking whether to install it
    wiping: Option<wipe::Plan>, // asking before erasing
    news: Option<f32>,          // the change list, scrolled this far
    looking: Option<std::sync::mpsc::Receiver<std::result::Result<Option<String>, ()>>>,
    looked: &'static str, // what pressing Check found
    signing: Option<Receiver<crate::share::Account>>,
    opening: bool,        // choosing the key that opens Clips
}

const MODES: [(&str, bool); 2] = [("Let me choose", false), ("Save right away", true)];
const MODE_WIDTH: f32 = 120.0;
const PROFILE: &str = "https://github.com/Arxhsz";

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

/// A clip still being written, or one a shutdown cut off: nothing can play it.
fn unfinished(path: &std::path::Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".part.mp4") || name.ends_with(".whole.mp4")
}

/// Files of one kind in the folder and one level below, newest first.
fn find(folder: &str, extension: &str) -> Vec<Item> {
    fn read(folder: &std::path::Path, extension: &str, deeper: bool, into: &mut Vec<Item>) {
        let Ok(entries) = std::fs::read_dir(folder) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                if deeper {
                    read(&path, extension, false, into);
                }
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)) && !unfinished(&path) {
                let Ok(info) = entry.metadata() else { continue };
                into.push(Item {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    bytes: info.len(),
                    modified: info.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    path: path.to_string_lossy().into_owned(),
                    nickname: String::new(),
                    kill: false,
                });
            }
        }
    }
    let mut items = Vec::new();
    read(std::path::Path::new(folder), extension, true, &mut items);
    items.sort_by_key(|item| std::cmp::Reverse(item.modified));
    items
}

/// Nicknames, and which renamed files were kill clips: "path<TAB>name<TAB>kill".
fn names() -> HashMap<String, (String, bool)> {
    let file = config::data_folder().map(|f| f.join("names.txt"));
    let text = file.ok().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let (path, name, kill) = (parts.next()?, parts.next()?, parts.next()?);
            Some((path.to_string(), (name.to_string(), kill == "kill")))
        })
        .collect()
}

fn save_names(names: &HashMap<String, (String, bool)>) {
    let Ok(folder) = config::data_folder() else { return };
    let text: String =
        names.iter().map(|(path, (name, kill))| format!("{path}\t{name}\t{}\n", if *kill { "kill" } else { "-" })).collect();
    let _ = std::fs::create_dir_all(&folder);
    let _ = std::fs::write(folder.join("names.txt"), text);
}

/// Renames a file, keeping its folder and ending. `None` if it cannot.
fn rename_file(path: &str, to: &str) -> Option<String> {
    let clean: String = to.chars().filter(|c| !c.is_control() && !"\\/:*?\"<>|".contains(*c)).collect();
    let clean = clean.trim().trim_end_matches('.').trim();
    if clean.is_empty() {
        return None;
    }
    let old = std::path::Path::new(path);
    let folder = old.parent()?;
    let ending = old.extension()?.to_string_lossy();
    let new = (1..100)
        .map(|n| if n == 1 { format!("{clean}.{ending}") } else { format!("{clean} ({n}).{ending}") })
        .map(|name| folder.join(name))
        .find(|candidate| !candidate.exists() || candidate == old)?;
    std::fs::rename(old, &new).ok()?;
    Some(new.to_string_lossy().into_owned())
}

/// Every few pixels of a picture, so it is at most about `wide` across.
fn small_picture(shot: &crate::image::Shot, wide: u32) -> (u32, u32, Vec<u8>) {
    let step = shot.width.div_ceil(wide).max(1) as usize;
    let (width, height) = (shot.width as usize / step, shot.height as usize / step);
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let at = (y * step * shot.width as usize + x * step) * 4;
            pixels.extend_from_slice(&shot.pixels[at..at + 3]);
            pixels.push(255);
        }
    }
    (width as u32, height as u32, pixels)
}

/// Paths to picture go in, pictures come out.
type Previews = (Sender<String>, Receiver<(String, Option<Thumb>)>);

fn previewer() -> Previews {
    let (ask, wanted) = std::sync::mpsc::channel::<String>();
    let (done, made) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        for path in wanted {
            let thumb = thumbnail(&path);
            if done.send((path, thumb)).is_err() {
                break;
            }
        }
    });
    (ask, made)
}

/// The picture for a file in the list. Explorer's, or else for a video one of
/// its own frames: Windows often makes none for files on a NAS.
fn thumbnail(path: &str) -> Option<Thumb> {
    explorer_picture(path).or_else(|| {
        let (width, height, pixels) = if path.to_ascii_lowercase().ends_with(".mp4") {
            crate::trim::still(path, 400)?
        } else {
            small_picture(&crate::image::Shot::load(path).ok()?, 400)
        };
        Some(Thumb { width, height, pixels })
    })
}

/// The picture Explorer would show for the file, as solid pixels.
fn explorer_picture(path: &str) -> Option<Thumb> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let bitmap = factory.GetImage(SIZE { cx: 400, cy: 240 }, SIIGBF_BIGGERSIZEOK | SIIGBF_THUMBNAILONLY).ok()?;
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

/// How long a video is, read from its header: the `mvhd` box inside `moov`.
fn seconds_long(path: &str) -> Option<u32> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let mut end = file.metadata().ok()?.len();
    let mut at = 0u64;
    while at + 8 <= end {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 16];
        file.read_exact(&mut head[..8]).ok()?;
        let mut size = u32::from_be_bytes(head[..4].try_into().ok()?) as u64;
        let mut skip = 8;
        if size == 1 {
            file.read_exact(&mut head[8..]).ok()?;
            (size, skip) = (u64::from_be_bytes(head[8..].try_into().ok()?), 16);
        }
        if size < skip {
            return None;
        }
        match &head[4..8] {
            b"moov" => (end, at) = (at + size, at + skip),
            b"mvhd" => {
                let mut body = [0u8; 32];
                file.read_exact(&mut body).ok()?;
                let number = |from: usize, len: usize| body[from..from + len].iter().fold(0u64, |n, &b| n << 8 | b as u64);
                let (scale, length) = if body[0] == 1 { (number(20, 4), number(24, 8)) } else { (number(12, 4), number(16, 4)) };
                return (scale > 0).then(|| ((length + scale / 2) / scale) as u32);
            }
            _ => at += size,
        }
    }
    None
}

/// The name of a button, shown when the mouse rests on it.
fn tip(action: Action, page: usize, selecting: bool) -> Option<&'static str> {
    // Every button is listed, so a new one cannot be left without a name.
    Some(match action {
        Action::Close => "Close",
        Action::Minimise => "Minimise",
        Action::Reveal(_) => "Show in folder",
        Action::Delete(_) => "Delete",
        Action::Share(_) => "Copy a link for 4 minutes",
        Action::Rename(_) => "Name or rename",
        Action::Trim(_) if page == 1 => "Edit video",
        Action::Trim(_) => "Edit clip",
        Action::OpenFolder => "Open it in File Explorer",
        Action::ChangeVideos | Action::ChangePictures => "Pick another folder",
        Action::Fps(_) => "Frames per second",
        Action::Rate(0) => "Lumen picks the bitrate",
        Action::Rate(_) => "Megabits per second",
        Action::Codec(false) => "Plays anywhere",
        Action::Codec(true) => "Smaller files",
        Action::Countdown => "Count down before recording",
        Action::OpenWindow => "Skip the notification",
        Action::Startup => "Start with Windows",
        Action::Select if selecting => "Stop picking",
        Action::Select => "Pick several",
        Action::SelectAll => "Pick everything here",
        Action::DeleteSelected => "To the Recycle Bin",
        Action::Profile => "Open GitHub",
        Action::Sound(0) => "No sound",
        Action::Sound(1) => "PC sound only",
        Action::Sound(2) => "Microphone only",
        Action::Sound(_) => "PC and microphone",
        Action::StopSharing => "Every link stops working",
        Action::Clip => "Keep the last minutes ready",
        Action::ClipSeconds(_) => "How long a clip is",
        Action::ClipAuto(false) => "Trim each clip yourself",
        Action::ClipAuto(true) => "Save without asking",
        Action::BindKey(_) => "Press new keys",
        Action::BindOpen => "Choose the keys",
        Action::RemoveKey(_) | Action::ClearOpen => "Remove this key",
        Action::Tab(0) => "Videos and screenshots: folders and quality",
        Action::Tab(1) => "Clip settings",
        Action::Tab(2) => "Startup, sounds, search and updates",
        Action::Tab(3) => "Sharing and the links you have made",
        Action::Tab(_) => "FPS and graphs over your game",
        Action::StatsPin => "Pinned, it stays put and clicks go through it",
        Action::Microphone => "Click for the next microphone",
        Action::MicVolume => "Drag to set how loud your mic is in clips and videos",
        Action::AllowFps => "Adds you to Windows' Performance Log Users group",
        Action::ClipScreen(0) => "Records whichever screen you are using",
        Action::ClipScreen(_) => "Screens are numbered left to right",
        Action::Stats => "Shows or hides the panel",
        Action::StatsGames => "Only while a game is in front",
        Action::Customize => "Move, resize and colour it by hand",
        Action::EditSave(1) => "The original stays as it was",
        Action::EditSave(2) => "The original goes to the Recycle Bin",
        Action::EditSave(_) => "Choose each time you save",
        Action::Size(..) => "Lower makes smaller files",
        Action::CancelEdit | Action::CancelBind => "Cancel",
        Action::SaveNickname => "A name shown only in Lumen",
        Action::RenameFile => "Changes the file's name",
        Action::AutoKill => "Clip kills by itself",
        Action::VoiceOn => "Keeps your microphone open, listening for \"Lumen\"",
        Action::EditWords => "Opens the list in Notepad",
        Action::ShareWords => "Opens GitHub with your learned words for you to send",
        Action::PlayPause => "Play or pause (Space)",
        Action::FullScreen => "Full screen (F)",
        Action::ClosePlayer => "Close the video",
        Action::ClearSearch => "Clear the search",
        Action::SearchOn => "Search by words in pictures",
        Action::ObjectsOn => "Search by things in pictures",
        Action::SoundsOn => "Lumen's own sounds",
        Action::Tutorial => "Show the tutorial",
        Action::News => "Every change, newest first",
        Action::CloseNews => "Close",
        Action::Credits => "Open the credits",
        Action::GitHub => "For sharing videos",
        Action::UiSoundsOn => "Copy, delete and switch sounds",
        Action::QuietOn => "No popups on Do Not Disturb. Games still show them",
        Action::ClearLinks => "Forget this list",
        Action::CheckUpdate => "Asks GitHub for a newer version",
        Action::AutoUpdate => "Installs new versions while you are away",
        Action::UpdateNow | Action::UpdateLater | Action::AskWipe(_) | Action::ConfirmWipe | Action::CancelWipe => return None,
        Action::Link(_) => "Show the file",
        // The sidebar, cards, timeline and search box explain themselves.
        Action::Page(_) | Action::Open(_) | Action::Seek | Action::Search | Action::NameField => return None,
    })
}

/// The credits as Notepad should show them: no Markdown marks.
fn plain(text: &str) -> String {
    text.lines().map(|l| l.trim_start_matches("# ").trim_start_matches("## ").replace("**", "").replace('`', "")).collect::<Vec<_>>().join("\r\n")
}

/// Where a key's name goes: the middle of its button, unless it is so long that
/// it would run under the cross, and then the middle of what is left.
fn words_in(button: D2D_RECT_F, width: f32, cross: f32) -> D2D_RECT_F {
    let clear = (button.right - button.left + width) / 2.0 <= button.right - button.left - cross;
    D2D_RECT_F { right: button.right - if clear { 0.0 } else { cross }, ..button }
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
pub fn recycle(window: HWND, paths: &[String]) -> bool {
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

/// The paths of the files Lumen would list from `folder`.
pub fn files_in(folder: &str, extension: &str) -> Vec<String> {
    find(folder, extension).into_iter().map(|item| item.path).collect()
}

/// Drops the nicknames of files that are gone.
pub fn forget_names(gone: &[String]) {
    let mut all = names();
    all.retain(|path, _| !gone.contains(path));
    save_names(&all);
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
        self.items = match self.page {
            0 => find(&self.settings.pictures, "png"),
            1 => find(&self.settings.videos, "mp4"),
            2 => find(&self.settings.clips(), "mp4"),
            _ => Vec::new(),
        };
        self.listed = self.items.iter().map(|item| (item.path.clone(), item.bytes)).collect();
        let names = names();
        for item in &mut self.items {
            item.kill = item.name.starts_with("Kill");
            if let Some((nickname, kill)) = names.get(&item.path) {
                item.nickname = nickname.clone();
                item.kill |= kill;
            }
        }
        if self.page == 0 && !self.query.is_empty() {
            let query = self.query.clone();
            let asked = self.asked.as_ref().filter(|a| self.settings.objects && a.0 == query);
            let mut ranked: Vec<(f32, Item)> = std::mem::take(&mut self.items)
                .into_iter()
                .filter_map(|item| {
                    let words = self.index.get(&item.path).filter(|_| self.settings.search).map_or("", |e| e.1.as_str());
                    // Words and names first, then pictures of the thing, surest first.
                    if search::matches(&query, &format!("{} {} {words}", item.name.to_lowercase(), item.nickname.to_lowercase())) {
                        return Some((2.0, item));
                    }
                    let sight = self.sights.get(&item.path)?;
                    let score = crate::objects::score(&sight.1, &asked?.1, &self.others);
                    (score >= crate::objects::FOUND).then_some((score, item))
                })
                .collect();
            ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
            self.items = ranked.into_iter().map(|r| r.1).collect();
        }
        let items = &self.items;
        self.chosen.retain(|path| items.iter().any(|item| item.path == *path));
        self.target = self.target.clamp(0.0, self.most_scroll());
    }

    fn most_scroll(&self) -> f32 {
        let content = match self.page {
            0 => self.items.len().div_ceil(3) as f32 * 164.0,
            1 | 2 => self.items.len() as f32 * 86.0,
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

    fn tab_area(i: usize) -> D2D_RECT_F {
        rect(WIDTH - 20.0 - TABS.len() as f32 * 74.0 + i as f32 * 74.0, 60.0, 74.0, 30.0)
    }

    /// Left of the tabs, clear of their track.
    fn clear_links() -> D2D_RECT_F {
        let first = Self::tab_area(0);
        rect(first.left - 110.0, first.top, 96.0, 30.0)
    }

    /// Left of the share button, on videos and clips.
    fn rename_button(&self, area: D2D_RECT_F) -> D2D_RECT_F {
        let b = self.share_button(area);
        let width = b.right - b.left;
        rect(b.left - width - 6.0, b.top, width, b.bottom - b.top)
    }

    fn trim_button(&self, area: D2D_RECT_F) -> D2D_RECT_F {
        let b = self.rename_button(area);
        let width = b.right - b.left;
        rect(b.left - width - 6.0, b.top, width, b.bottom - b.top)
    }

    /// The rename dialog in the middle of the window: itself, the name box, then
    /// Cancel, Save nickname and Rename file.
    fn editor() -> [D2D_RECT_F; 5] {
        let (x, y) = ((WIDTH - 440.0) / 2.0, (HEIGHT - 186.0) / 2.0);
        [
            rect(x, y, 440.0, 186.0),
            rect(x + 24.0, y + 66.0, 392.0, 40.0),
            rect(x + 24.0, y + 126.0, 88.0, 36.0),
            rect(x + 146.0, y + 126.0, 134.0, 36.0),
            rect(x + 290.0, y + 126.0, 126.0, 36.0),
        ]
    }

    /// Brings the search box's editor up to date with what is searched for.
    fn sync_search(&mut self) {
        if self.search.text() != self.query {
            self.search = Field::new(&self.query);
            self.search.anchor = self.search.cursor;
        }
        self.search.limit = 40;
    }

    /// After a key in the search box: looks again if the words changed.
    fn search_typed(&mut self) {
        let text = self.search.text();
        if text != self.query {
            self.query = text;
            self.searched();
        }
    }

    /// Which letter of the search the point `x` is nearest to.
    fn search_at(&self, x: f32) -> usize {
        let Ok(font) = self.painter.font(13.0 * self.scale, false) else { return 0 };
        let width = |end: usize| self.painter.width(&self.search.until(end), &font) / self.scale;
        let box_ = self.search_box();
        let slid = (width(self.search.cursor) - (box_.right - box_.left - 70.0)).max(0.0);
        let want = x - box_.left - 36.0 + slid;
        (0..=self.search.len()).min_by(|&a, &b| (width(a) - want).abs().total_cmp(&(width(b) - want).abs())).unwrap_or(0)
    }

    /// The update question: itself, then Later and Update now.
    fn offering() -> [D2D_RECT_F; 3] {
        let (x, y) = ((WIDTH - 440.0) / 2.0, (HEIGHT - 170.0) / 2.0);
        [rect(x, y, 440.0, 170.0), rect(x + 162.0, y + 110.0, 118.0, 36.0), rect(x + 290.0, y + 110.0, 126.0, 36.0)]
    }

    /// Which letter of the name the point `x` is nearest to.
    fn letter_at(&self, x: f32) -> usize {
        let Some((_, field)) = self.editing.as_ref() else { return 0 };
        let Ok(font) = self.painter.font(14.0 * self.scale, false) else { return 0 };
        let width = |end: usize| self.painter.width(&field.until(end), &font) / self.scale;
        let box_ = Self::editor()[1];
        // A long name is slid left to keep the caret in view.
        let slid = (width(field.cursor) - (box_.right - box_.left - 24.0)).max(0.0);
        let want = x - box_.left - 12.0 + slid;
        (0..=field.len()).min_by(|&a, &b| (width(a) - want).abs().total_cmp(&(width(b) - want).abs())).unwrap_or(0)
    }

    /// Gives the named row its nickname, or with `file` renames the file.
    fn finish_edit(&mut self, file: bool) {
        let Some((path, field)) = self.editing.take() else { return };
        let text = field.text();
        let mut names = names();
        let kill = self.items.iter().any(|i| i.path == path && i.kill);
        let old = names.remove(&path);
        if file {
            match rename_file(&path, &text) {
                Some(new) => {
                    self.thumbs.remove(&path);
                    if kill {
                        names.insert(new, (String::new(), true));
                    }
                }
                None => {
                    if let Some(old) = old {
                        names.insert(path, old);
                    }
                }
            }
        } else {
            let text: String = text.trim().chars().filter(|c| !c.is_control()).collect();
            names.insert(path, (text, kill));
        }
        save_names(&names);
        self.reload();
    }

    /// The button after the clip keys: add one, or the cross while choosing.
    fn add_key() -> D2D_RECT_F {
        rect(WIDTH - 38.0 - 56.0, row_at(3) + 10.0, 56.0, 32.0)
    }

    /// One pill per clip key, and one for a key being added.
    fn key_pills(&self) -> Vec<D2D_RECT_F> {
        let keys = self.settings.clip_keys.len();
        let count = keys.max(self.binding.map_or(0, |slot| slot + 1));
        let right = Self::add_key().left - 6.0;
        (0..count).map(|i| rect(right - (count - i) as f32 * 118.0 + 6.0, row_at(3) + 10.0, 112.0, 32.0)).collect()
    }

    fn news_card() -> D2D_RECT_F {
        rect(150.0, 56.0, WIDTH - 300.0, HEIGHT - 80.0)
    }

    fn news_list() -> D2D_RECT_F {
        let card = Self::news_card();
        rect(card.left + 28.0, card.top + 56.0, card.right - card.left - 56.0, card.bottom - card.top - 122.0)
    }

    fn news_done() -> D2D_RECT_F {
        let card = Self::news_card();
        rect(card.right - 148.0, card.bottom - 52.0, 120.0, 36.0)
    }

    /// Moves the change list, stopping at its ends.
    fn scroll_news(&mut self, by: f32) {
        let list = Self::news_list();
        let most = (crate::news::height() - (list.bottom - list.top)).max(0.0);
        self.news = self.news.map(|at| (at + by).clamp(0.0, most));
    }

    fn open_pill() -> D2D_RECT_F {
        rect(WIDTH - 38.0 - 130.0, row_at(7) + 10.0, 130.0, 32.0)
    }

    /// The two ways the clip key can work.
    fn modes() -> impl Iterator<Item = D2D_RECT_F> {
        let y = row_at(1) + (ROW_HEIGHT - 28.0) / 2.0;
        (0..2).map(move |i| rect(WIDTH - 40.0 - 2.0 * MODE_WIDTH + i as f32 * MODE_WIDTH, y, MODE_WIDTH, 28.0))
    }

    /// The choices of a segmented control, right aligned in its row.
    fn segments(row: usize, count: usize) -> impl Iterator<Item = D2D_RECT_F> {
        let start = WIDTH - 40.0 - count as f32 * SEGMENT;
        let y = row_at(row) + (ROW_HEIGHT - 28.0) / 2.0;
        (0..count).map(move |i| rect(start + i as f32 * SEGMENT, y, SEGMENT, 28.0))
    }

    /// The position every switch and slider is heading for.
    fn goals(&self) -> [f32; 26] {
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        [
            FPS.iter().position(|&v| v == self.settings.fps).unwrap_or(1) as f32,
            RATES.iter().position(|&v| v == self.settings.mbps).unwrap_or(0) as f32,
            flag(self.settings.hevc),
            flag(self.settings.countdown),
            flag(self.settings.open_window),
            flag(starts_at_sign_in()),
            self.settings.sound as f32,
            flag(self.settings.clip),
            clip::LENGTHS.iter().position(|&v| v == self.settings.clip_seconds).unwrap_or(2) as f32,
            flag(self.settings.clip_auto),
            flag(self.settings.auto_kill),
            flag(self.settings.search),
            flag(self.settings.sounds),
            flag(self.settings.objects),
            flag(self.settings.ui_sounds),
            flag(self.settings.quiet),
            flag(self.settings.auto_update),
            config::SIZES.iter().position(|&v| v == self.settings.video_size).unwrap_or(0) as f32,
            config::SIZES.iter().position(|&v| v == self.settings.clip_size).unwrap_or(0) as f32,
            config::SIZES.iter().position(|&v| v == self.settings.shot_size).unwrap_or(0) as f32,
            flag(self.settings.stats),
            flag(self.settings.voice),
            flag(self.settings.stats_in_games),
            self.settings.edit_save as f32,
            0.0, // unused
            clip::screens().iter().take(4).position(|s| s.name == self.settings.clip_screen).map_or(0.0, |i| i as f32 + 1.0),
        ]
    }

    /// Update was pressed and has not failed. The first seconds cover the
    /// time it takes the downloader to start.
    fn update_under_way(&self) -> bool {
        self.updating.is_some_and(|at| at.elapsed().as_secs() < 5) || crate::update::installing()
    }

    /// New, gone or changed files show up without leaving the page.
    fn watch(&mut self) -> bool {
        // The background check may have found a new version since the window opened.
        if self.update.is_none() && self.editing.is_none() && self.wiping.is_none() && !self.update_under_way() {
            if let Some(version) = crate::update::waiting() {
                (self.update, self.offer) = (Some(version), true);
                return true;
            }
        }
        if self.page >= 3 || self.watched.elapsed().as_millis() < 700 + self.listed.len() as u128 / 2 {
            return false;
        }
        self.watched = Instant::now();
        if self.editing.is_some() || self.armed.is_some() || self.sure.is_some() || self.drag.is_some() {
            return false;
        }
        let now = find(&self.folder(), if self.page == 0 { "png" } else { "mp4" });
        let same = now.len() == self.listed.len() && now.iter().zip(&self.listed).all(|(a, b)| a.path == b.0 && a.bytes == b.1);
        if same {
            return false;
        }
        // A file still being written had no picture yet; try it again.
        for item in &now {
            if self.listed.iter().all(|old| old.0 != item.path || old.1 != item.bytes) {
                self.thumbs.remove(&item.path);
            }
        }
        self.reload();
        if self.typing || !self.query.is_empty() {
            self.read_words();
        }
        true
    }

    fn send(&mut self, job: search::Job) {
        let job = match &self.worker {
            Some((jobs, _)) => match jobs.send(job) {
                Ok(()) => return,
                Err(gone) => gone.0, // it rested; start another
            },
            None => job,
        };
        let worker = search::worker();
        let _ = worker.0.send(job);
        self.worker = Some(worker);
        self.waiting.clear();
    }

    /// Hands over the screenshots that have not been read or looked at yet.
    fn read_words(&mut self) {
        let (read, look) = (self.settings.search, self.settings.objects);
        // Loaded when first searched, with whatever the background reader added.
        if read && self.index.is_empty() {
            self.index = search::load();
        }
        if look && self.sights.is_empty() {
            self.sights = search::load_sights();
        }
        let todo: Vec<(String, u64, bool, bool)> = self
            .listed
            .iter()
            .filter(|(path, _)| self.page == 0 && !self.waiting.contains(path))
            .map(|(path, bytes)| {
                let unread = read && self.index.get(path).is_none_or(|e| e.0 != *bytes);
                let unseen = look && self.sights.get(path).is_none_or(|e| e.0 != *bytes);
                (path.clone(), *bytes, unread, unseen)
            })
            .filter(|t| (t.2 || t.3) && !search::online_only(&t.0))
            .collect();
        if self.waiting.is_empty() {
            self.left = (0, 0);
        }
        for (path, bytes, read, look) in todo {
            self.send(search::Job::Picture { path: path.clone(), bytes, read, look });
            self.waiting.insert(path);
            self.left.1 += 1;
        }
    }

    /// Takes in what the worker has found. True to draw again.
    fn take_words(&mut self) -> bool {
        let mut new = false;
        let mut gone = false;
        let mut answered = false;
        while let Some((_, found)) = &self.worker {
            match found.try_recv() {
                Ok(search::Found::Picture { path, bytes, words, sight }) => {
                    self.waiting.remove(&path);
                    self.left.0 += 1;
                    if let Some(words) = words.filter(|_| self.settings.search) {
                        self.index.insert(path.clone(), (bytes, words));
                    }
                    if let Some(sight) = sight.filter(|_| self.settings.objects) {
                        self.sights.insert(path, (bytes, sight));
                    }
                    new = true;
                }
                Ok(search::Found::Asked { query, asked, others }) => {
                    self.asking = query != self.query;
                    self.asked = Some((query, asked));
                    self.others = others;
                    answered = true;
                }
                Ok(search::Found::NoModel) => (self.asking, self.no_model) = (false, true),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.worker = None;
                    gone = true;
                }
            }
        }
        if gone {
            self.waiting.clear();
            self.asking = false;
        }
        let done = new && self.waiting.is_empty();
        if done {
            // Pictures that are gone are forgotten.
            let listed: HashSet<&str> = self.listed.iter().map(|l| l.0.as_str()).collect();
            if self.page == 0 {
                self.index.retain(|path, _| listed.contains(path.as_str()));
                self.sights.retain(|path, _| listed.contains(path.as_str()));
            }
        }
        if done || new && self.left.0 % 10 == 0 {
            if self.settings.search {
                search::save(&self.index);
            }
            if self.settings.objects {
                search::save_sights(&self.sights);
            }
        }
        // Not while a delete is waiting for its second click.
        if (new || answered) && self.page == 0 && !self.query.is_empty() && self.armed.is_none() {
            self.reload();
        }
        new || answered || gone
    }

    /// Looks up the GitHub sign-in, first opening GitHub's own if asked to.
    fn check_account(&mut self, sign_in: bool) {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if sign_in {
                let _ = crate::share::sign_in();
            }
            let _ = send.send(crate::share::account());
        });
        self.signing = Some(receive);
    }

    fn busy(&self) -> bool {
        !self.waiting.is_empty() || self.asking
    }

    /// The two halves of the switch at the top of the Clips page.
    fn search_box(&self) -> D2D_RECT_F {
        rect(SIDE + 190.0, 60.0, if self.selecting { WIDTH - 336.0 - (SIDE + 190.0) } else { 254.0 }, 34.0)
    }

    fn searched(&mut self) {
        self.typed = Instant::now();
        if self.query.is_empty() && !self.typing && self.waiting.is_empty() {
            (self.index, self.sights) = Default::default();
        }
        (self.scroll, self.target) = (0.0, 0.0);
        self.reload();
        self.read_words();
        self.asking = self.settings.objects && !self.query.is_empty();
        if self.asking {
            let query = self.query.clone();
            self.send(search::Job::Ask(query));
        }
    }

    fn folder(&self) -> String {
        match self.page {
            0 => self.settings.pictures.clone(),
            1 => self.settings.videos.clone(),
            _ => self.settings.clips(),
        }
    }

    /// Where the video goes.
    fn picture_area(&self) -> D2D_RECT_F {
        if self.full {
            rect(0.0, 0.0, self.size.0, self.size.1 - 76.0)
        } else {
            rect(SIDE, 112.0, INNER, INNER * 9.0 / 16.0)
        }
    }

    /// Play, the timeline, the time, full screen and close.
    fn controls(&self) -> [D2D_RECT_F; 5] {
        let v = self.picture_area();
        let (left, right, y) = if self.full { (24.0, self.size.0 - 24.0, self.size.1 - 55.0) } else { (v.left, v.right, v.bottom + 16.0) };
        [
            rect(left, y, 48.0, 34.0),
            rect(left + 64.0, y, right - left - 64.0 - 208.0, 34.0),
            rect(right - 200.0, y, 96.0, 34.0),
            rect(right - 100.0, y, 48.0, 34.0),
            rect(right - 48.0, y, 48.0, 34.0),
        ]
    }

    fn lay_out(&self) {
        if let Some(viewer) = &self.viewer {
            let (a, s) = (self.picture_area(), self.scale);
            viewer.place((a.left * s) as i32, (a.top * s) as i32, ((a.right - a.left) * s) as i32, ((a.bottom - a.top) * s) as i32);
        }
    }

    fn seek_to(&mut self, x: f32) {
        let bar = self.controls()[1];
        if let Some(viewer) = &mut self.viewer {
            viewer.seek((x - bar.left) / (bar.right - bar.left));
        }
    }

    /// Everything clickable, in unscaled units. Earlier entries win.
    fn areas(&self) -> Vec<(Action, D2D_RECT_F)> {
        let mut areas = vec![
            (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
            (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
        ];
        if self.viewer.is_some() {
            let [play, bar, _, full, close] = self.controls();
            let mut own = vec![
                (Action::PlayPause, play),
                (Action::Seek, bar),
                (Action::FullScreen, full),
                (Action::ClosePlayer, close),
                (Action::PlayPause, self.picture_area()),
            ];
            if !self.full {
                own.extend(areas);
                own.extend((0..PAGES.len()).map(|i| (Action::Page(i), rect(10.0, 72.0 + i as f32 * 46.0, 170.0, 40.0))));
            }
            return own;
        }
        areas.push((Action::Profile, self.bubble.area()));
        for i in 0..PAGES.len() {
            areas.push((Action::Page(i), rect(10.0, 72.0 + i as f32 * 46.0, 170.0, 40.0)));
        }
        if self.page == 3 {
            areas.extend(TABS.iter().enumerate().map(|(i, t)| (Action::Tab(t.0), Self::tab_area(i))));
        }
        if self.splash.is_some() {
            return vec![(Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0))];
        }
        if self.wiping.is_some() {
            let [_, cancel, confirm] = Self::offering();
            return vec![
                (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
                (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
                (Action::CancelWipe, cancel),
                (Action::ConfirmWipe, confirm),
            ];
        }
        if self.offer {
            let [_, later, now] = Self::offering();
            return vec![
                (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
                (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
                (Action::UpdateLater, later),
                (Action::UpdateNow, now),
            ];
        }
        if self.news.is_some() {
            return vec![
                (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
                (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
                (Action::CloseNews, Self::news_done()),
            ];
        }
        if self.editing.is_some() {
            let [_, name, cancel, nickname, file] = Self::editor();
            return vec![
                (Action::Close, rect(WIDTH - 46.0, 0.0, 46.0, 40.0)),
                (Action::Minimise, rect(WIDTH - 92.0, 0.0, 46.0, 40.0)),
                (Action::NameField, name),
                (Action::CancelEdit, cancel),
                (Action::SaveNickname, nickname),
                (Action::RenameFile, file),
            ];
        }
        if self.page == 0 {
            let b = self.search_box();
            if !self.query.is_empty() {
                areas.push((Action::ClearSearch, rect(b.right - 32.0, b.top, 32.0, 34.0)));
            }
            areas.push((Action::Search, b));
        }
        if self.page < 3 {
            if self.selecting {
                areas.push((Action::DeleteSelected, rect(WIDTH - 160.0, 60.0, 140.0, 34.0)));
                areas.push((Action::SelectAll, rect(WIDTH - 252.0, 60.0, 84.0, 34.0)));
                areas.push((Action::Select, rect(WIDTH - 328.0, 60.0, 68.0, 34.0)));
            } else {
                areas.push((Action::OpenFolder, rect(WIDTH - 152.0, 60.0, 132.0, 34.0)));
                areas.push((Action::Select, rect(WIDTH - 244.0, 60.0, 84.0, 34.0)));
            }
            for (i, area) in self.visible() {
                if !self.selecting {
                    areas.push((Action::Reveal(i), self.reveal_button(area)));
                    areas.push((Action::Delete(i), self.delete_button(area)));
                    areas.push((Action::Share(i), self.share_button(area)));
                    areas.push((Action::Rename(i), self.rename_button(area)));
                    if self.page > 0 {
                        areas.push((Action::Trim(i), self.trim_button(area)));
                    }
                }
                areas.push((Action::Open(i), area));
            }
        } else if self.tab == 3 {
            if self.signing.is_none() && !matches!(self.account, Some(crate::share::Account::In(_))) {
                areas.push((Action::GitHub, rect(WIDTH - 132.0, row_at(0) + 10.0, 94.0, 32.0)));
            }
            areas.push((Action::StopSharing, rect(WIDTH - 142.0, row_at(1) + 12.0, 104.0, 28.0)));
            areas.extend((0..self.links.len().min(LINKS)).map(|i| (Action::Link(i), rect(SIDE, row_at(i + 2), INNER, ROW_HEIGHT))));
            if !self.links.is_empty() {
                areas.push((Action::ClearLinks, Self::clear_links()));
            }
        } else if self.tab == 5 {
            // The editor looks after its own buttons.
            if self.designing.is_none() {
                for (line, action) in [(0, Action::Stats), (2, Action::StatsGames)] {
                    areas.push((action, rect(WIDTH - 80.0, row_at(line) + 15.0, 42.0, 22.0)));
                }
                areas.push((Action::Customize, rect(WIDTH - 152.0, row_at(1) + 10.0, 114.0, 32.0)));
                areas.push((Action::StatsPin, rect(WIDTH - 132.0, row_at(3) + 10.0, 94.0, 32.0)));
                if self.access == Some(crate::allow::Access::Off) && self.allowing.is_none() {
                    areas.push((Action::AllowFps, rect(WIDTH - 132.0, row_at(4) + 10.0, 94.0, 32.0)));
                }
            }
        } else if self.tab == 2 {
            for (line, action) in [(0, Action::Startup), (1, Action::OpenWindow), (2, Action::SearchOn), (3, Action::ObjectsOn), (4, Action::SoundsOn), (5, Action::UiSoundsOn), (6, Action::QuietOn), (7, Action::AutoUpdate)] {
                areas.push((action, rect(WIDTH - 80.0, row_at(line) + 15.0, 42.0, 22.0)));
            }
            areas.push((Action::CheckUpdate, rect(WIDTH - 226.0, row_at(7) + 10.0, 94.0, 32.0)));
            areas.push((Action::News, rect(WIDTH - 362.0, row_at(8) + 10.0, 120.0, 32.0)));
            areas.push((Action::Tutorial, rect(WIDTH - 232.0, row_at(8) + 10.0, 94.0, 32.0)));
            areas.push((Action::Credits, rect(WIDTH - 132.0, row_at(8) + 10.0, 94.0, 32.0)));
            for (x, what) in [(232.0, Wipe::Reset), (132.0, Wipe::Media)] {
                areas.push((Action::AskWipe(what), rect(WIDTH - x, row_at(9) + 10.0, 94.0, 32.0)));
            }
        } else if self.tab == 1 {
            if self.settings.open_key.is_some() && !self.opening {
                areas.push((Action::ClearOpen, rect(WIDTH - 66.0, row_at(7) + 10.0, 26.0, 32.0)));
            }
            areas.push((Action::BindOpen, Self::open_pill()));
            areas.push((Action::Microphone, Self::mic_button()));
            areas.push((Action::MicVolume, Self::mic_volume()));
            let count = clip::screens().len().min(4) + 1;
            areas.extend((0..count).map(Action::ClipScreen).zip(Self::segments(9, count)));
            areas.extend(config::SIZES.iter().zip(Self::segments(6, 4)).map(|(&v, a)| (Action::Size(1, v), a)));
            areas.push((Action::Clip, rect(WIDTH - 80.0, row_at(0) + 15.0, 42.0, 22.0)));
            areas.extend(MODES.iter().zip(Self::modes()).map(|(m, a)| (Action::ClipAuto(m.1), a)));
            areas.extend(clip::LENGTHS.iter().zip(Self::segments(2, 6)).map(|(&v, a)| (Action::ClipSeconds(v), a)));
            let pills = self.key_pills();
            for (i, pill) in pills.iter().enumerate() {
                if self.binding.is_none() && pills.len() > 1 {
                    areas.push((Action::RemoveKey(i), rect(pill.right - 26.0, pill.top, 26.0, 32.0)));
                }
                areas.push((Action::BindKey(i), *pill));
            }
            if self.binding.is_some() {
                areas.push((Action::CancelBind, Self::add_key()));
            } else if pills.len() < 3 {
                areas.push((Action::BindKey(pills.len()), Self::add_key()));
            }
            areas.push((Action::AutoKill, rect(WIDTH - 80.0, row_at(4) + 15.0, 42.0, 22.0)));
            areas.push((Action::VoiceOn, rect(WIDTH - 80.0, row_at(5) + 15.0, 42.0, 22.0)));
            areas.push((Action::EditWords, rect(WIDTH - 202.0, row_at(4) + 10.0, 104.0, 32.0)));
            if self.suggestion.is_some() {
                areas.push((Action::ShareWords, rect(WIDTH - 292.0, row_at(4) + 10.0, 80.0, 32.0)));
            }
        } else {
            for (i, action) in [Action::ChangeVideos, Action::ChangePictures].into_iter().enumerate() {
                areas.push((action, rect(WIDTH - 132.0, row_at(i) + 10.0, 94.0, 32.0)));
            }
            areas.extend(FPS.iter().zip(Self::segments(2, 3)).map(|(&v, a)| (Action::Fps(v), a)));
            areas.extend(RATES.iter().zip(Self::segments(3, 5)).map(|(&v, a)| (Action::Rate(v), a)));
            areas.extend(CODECS.iter().zip(Self::segments(4, 2)).map(|(&(_, v), a)| (Action::Codec(v), a)));
            areas.extend((0..4).zip(Self::segments(5, 4)).map(|(v, a)| (Action::Sound(v), a)));
            areas.push((Action::Countdown, rect(WIDTH - 80.0, row_at(6) + 15.0, 42.0, 22.0)));
            for (line, which) in [(7, 0), (8, 2)] {
                areas.extend(config::SIZES.iter().zip(Self::segments(line, 4)).map(|(&v, a)| (Action::Size(which, v), a)));
            }
            areas.extend((0..3).zip(Self::segments(9, 3)).map(|(v, a)| (Action::EditSave(v), a)));
        }
        areas
    }

    fn mic_button() -> D2D_RECT_F {
        rect(WIDTH - 230.0, row_at(8) + 10.0, 192.0, 32.0)
    }

    /// The microphone's volume: a track, with the number after it.
    fn mic_volume() -> D2D_RECT_F {
        rect(WIDTH - 510.0, row_at(8) + 10.0, 150.0, 32.0)
    }

    /// Sets the volume to where the pointer is, in steps of five.
    fn turn_to(&mut self, x: f32) {
        let along = ((x - Self::mic_volume().left - 6.0) / VOLUME_TRACK).clamp(0.0, 1.0);
        self.settings.mic_volume = (along * 40.0).round() as u32 * 5;
    }

    /// Listens to the chosen microphone only while its level is on screen.
    /// True when the picture of it should change.
    fn listen(&mut self) -> bool {
        // Not held open unless the row can be seen.
        if !(self.page == 3 && self.tab == 1) {
            self.ear = None;
            return false;
        }
        // With none to open, it is not looked for on every step.
        if self.ear.is_none() && self.tried.elapsed().as_secs() >= 2 {
            self.tried = Instant::now();
            self.mics = crate::sound::microphones();
            let wanted = &self.settings.mic;
            self.ear = crate::sound::Ear::on(wanted).zip(crate::sound::Listening::to(wanted));
        }
        let Some((ear, listening)) = self.ear.as_mut() else { return false };
        listening.discard();
        // Up at once, down over a few steps, so it can be followed.
        // As loud as it will be in the recording.
        let loud = ear.level() * self.settings.mic_volume as f32 / 100.0;
        let level = loud.min(1.0).sqrt().max(self.heard.1 * 0.82);
        let now = (ear.muted(), (level * 48.0).floor() / 48.0);
        std::mem::replace(&mut self.heard, now) != now
    }

    fn hit(&self, lparam: LPARAM) -> Option<Action> {
        let x = (lparam.0 & 0xFFFF) as i16 as f32 / self.scale;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale;
        self.areas()
            .into_iter()
            .find(|(action, a)| {
                let hidden = matches!(
                    action,
                    Action::Open(_) | Action::Reveal(_) | Action::Delete(_) | Action::Share(_) | Action::Rename(_) | Action::Trim(_)
                ) && y < TOP;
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
        moving |= self.watch();
        if let Some(since) = self.splash {
            // Pictures load underneath while it shows.
            if since.elapsed().as_secs_f32() >= SPLASH {
                self.splash = None;
            }
            moving = true;
        }
        if let Some(found) = self.looking.as_ref().and_then(|news| news.try_recv().ok()) {
            self.looking = None;
            match found {
                Ok(Some(version)) => (self.update, self.offer) = (Some(version), true),
                Ok(None) => self.looked = "You have the newest version",
                Err(()) => self.looked = "Could not check just now",
            }
            moving = true;
        }
        // The panel's own pin button changes it from outside this window.
        if self.page == 3 && self.tab == 5 && self.peeked.elapsed().as_secs() >= 1 {
            self.peeked = Instant::now();
            if crate::stats::pinned() != self.pinned {
                self.pinned = !self.pinned;
                return true;
            }
        }
        if self.page == 3 && self.tab == 3 && self.ticked.elapsed().as_secs() >= 1 {
            self.ticked = Instant::now();
            self.links = crate::share::history();
            moving = true;
        }
        moving |= self.take_words();
        moving |= self.listen();
        if self.page == 3 && self.tab == 5 && self.access.is_none() {
            (self.access, moving) = (Some(crate::allow::state()), true);
        }
        if let Some(Ok(access)) = self.allowing.as_ref().map(Receiver::try_recv) {
            (self.access, self.allowing, moving) = (Some(access), None, true);
        }
        if let Some(Ok(account)) = self.signing.as_ref().map(Receiver::try_recv) {
            (self.account, self.signing, moving) = (Some(account), None, true);
        }
        // The glow round the search box, the delete prompt and button names.
        let searching = self.busy() && self.typing || self.typed.elapsed().as_secs_f32() < 0.9;
        moving |= self.page == 0 && searching;
        moving |= self.armed.is_some_and(|(_, at)| at.elapsed().as_secs_f32() < 0.25);
        moving |= self.hover.is_some_and(|a| tip(a, self.page, self.selecting).is_some()) && (0.45..0.65).contains(&self.hovered.elapsed().as_secs_f32());
        if let Some(viewer) = &mut self.viewer {
            moving |= viewer.poll();
            return moving || self.seeking;
        }
        // One video's length per step, like the pictures below.
        if self.page == 1 || self.page == 2 {
            let unread = self.visible().map(|(i, _)| &self.items[i]).find(|item| self.lengths.get(&item.path).is_none_or(|l| l.0 != item.bytes));
            if let Some((path, bytes)) = unread.map(|item| (item.path.clone(), item.bytes)) {
                let length = seconds_long(&path);
                self.lengths.insert(path, (bytes, length));
                moving = true;
            }
        }
        if self.retried.elapsed().as_secs() >= 15 {
            self.retried = Instant::now();
            self.thumbs.retain(|_, thumb| thumb.is_some());
        }
        // One picture at a time, made on another thread: a big video on a slow
        // drive must not hold up the window.
        let mut arrived = false;
        while let Ok((path, thumb)) = self.previews.1.try_recv() {
            self.making = None;
            self.thumbs.insert(path, thumb);
            arrived = true;
        }
        if self.making.is_none() {
            let missing = self.visible().map(|(i, _)| self.items[i].path.clone()).find(|p| !self.thumbs.contains_key(p));
            if let Some(path) = missing {
                let _ = self.previews.0.send(path.clone());
                self.making = Some(path);
            }
        }
        moving |= self.making.is_some() || arrived;
        if arrived {
            // Pictures far off screen are let go, so thousands of files cost no more than a few.
            if self.thumbs.len() > 60 {
                let first = self.visible().next().map_or(0, |v| v.0);
                let near = self.items.iter().skip(first.saturating_sub(15)).take(45);
                let near: HashSet<&str> = near.map(|item| item.path.as_str()).collect();
                self.thumbs.retain(|path, _| near.contains(path.as_str()));
            }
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
        let backdrop = if self.full { 1.0 } else { 0.72 };
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x000000, backdrop)?;

        if let Some(viewer) = &self.viewer {
            let [play, bar, time, full, close] = self.controls();
            painter.fill(at(self.picture_area()), 0.0, 0x000000, 1.0)?;
            if viewer.failed {
                painter.text("This video cannot be played here", at(self.picture_area()), &body, true, WHITE, 0.6)?;
            }
            for (b, glyph, action) in [
                (play, if viewer.playing { "\u{E769}" } else { "\u{E768}" }, Action::PlayPause),
                (full, if self.full { "\u{E73F}" } else { "\u{E740}" }, Action::FullScreen),
                (close, "\u{E8BB}", Action::ClosePlayer),
            ] {
                painter.fill(at(b), 17.0 * s, WHITE, 0.11 + 0.14 * glow(action))?;
                painter.text(glyph, at(b), &icons, true, WHITE, 1.0)?;
            }
            let part = viewer.head as f32 / viewer.length.max(1) as f32;
            let reach = (bar.right - bar.left) * part.clamp(0.0, 1.0);
            painter.fill(r(bar.left, bar.top + 15.0, bar.right - bar.left, 4.0), 2.0 * s, WHITE, 0.18)?;
            painter.fill(r(bar.left, bar.top + 15.0, reach, 4.0), 2.0 * s, WHITE, 1.0)?;
            painter.fill(r(bar.left + reach - 7.0, bar.top + 10.0, 14.0, 14.0), 7.0 * s, WHITE, 1.0)?;
            let clock = |t: i64| format!("{}:{:02}", t / (60 * SECOND), t % (60 * SECOND) / SECOND);
            painter.text(&format!("{} / {}", clock(viewer.head), clock(viewer.length)), at(time), &body, true, WHITE, 0.75)?;
            if !self.full {
                painter.text(&viewer.name, r(SIDE, 86.0, INNER, 20.0), &body, false, WHITE, 0.5)?;
            }
        } else if self.page < 3 {
            // Rows scroll away under the heading.
            painter.clip(r(0.0, TOP - 4.0, WIDTH, HEIGHT));
            for (i, area) in self.visible() {
                let item = &self.items[i];
                let armed = self.armed.is_some_and(|(n, _)| n == i);
                let over = glow(Action::Open(i))
                    .max(glow(Action::Reveal(i)))
                    .max(glow(Action::Delete(i)))
                    .max(glow(Action::Share(i)))
                    .max(glow(Action::Rename(i)))
                    .max(glow(Action::Trim(i)));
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
                    let size = match item.bytes {
                        b if b < 1_048_576 => format!("{} KB", b.div_ceil(1024)),
                        b => format!("{:.1} MB", b as f64 / 1_048_576.0),
                    };
                    // The nickname, or a file name someone chose; else how old it is.
                    let stem = item.name.rsplit_once('.').map_or(item.name.as_str(), |n| n.0);
                    let name = if !item.nickname.is_empty() {
                        item.nickname.clone()
                    } else if stem.starts_with("Screenshot ") {
                        age(item.modified)
                    } else {
                        stem.chars().take(16).collect()
                    };
                    let about = format!("{name}  \u{00B7}  {size}");
                    painter.text(&about, r(a.left + 12.0, a.top + 124.0, a.right - a.left - 20.0, 22.0), &body, false, WHITE, 0.85 * shown)?;
                } else {
                    let x = a.left + 132.0;
                    let name = if item.nickname.is_empty() { age(item.modified) } else { item.nickname.clone() };
                    let name = if item.kill { format!("Kill  \u{00B7}  {name}") } else { name };
                    painter.text(&name, r(x, a.top + 16.0, 300.0, 22.0), &title, false, WHITE, shown)?;
                    let long = self.lengths.get(&item.path).and_then(|l| l.1);
                    let long = long.map_or_else(String::new, |t| format!("{}:{:02}  \u{00B7}  ", t / 60, t % 60));
                    let about = format!("{long}{:.1} MB  \u{00B7}  {}", item.bytes as f64 / 1_048_576.0, item.name);
                    painter.text(&about, r(x, a.top + 41.0, 340.0, 18.0), &small, false, WHITE, 0.55 * shown)?;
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
                let asking = self.armed.filter(|a| a.0 == i).map_or(0.0, |a| {
                    let t = (a.1.elapsed().as_secs_f32() / 0.2).min(1.0);
                    1.0 - (1.0 - t).powi(3)
                });
                let under = visibility * (1.0 - asking);
                if visibility > 0.01 {
                    let b = self.reveal_button(a);
                    painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * visibility)?;
                    painter.fill(at(b), 8.0 * s, WHITE, (0.08 + 0.18 * glow(Action::Reveal(i))) * visibility)?;
                    painter.text("\u{E838}", at(b), &icons, true, WHITE, visibility)?;
                }
                if under > 0.01 {
                    let buttons = [(self.rename_button(a), "\u{E70F}", Action::Rename(i)), (self.trim_button(a), "\u{E8C6}", Action::Trim(i))];
                    // Screenshots have no scissors.
                    for (b, glyph, action) in buttons.into_iter().take(if self.page == 0 { 1 } else { 2 }) {
                        painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * under)?;
                        painter.fill(at(b), 8.0 * s, WHITE, (0.08 + 0.18 * glow(action)) * under)?;
                        painter.text(glyph, at(b), &icons, true, WHITE, under)?;
                    }
                }
                if under > 0.01 {
                    let b = self.share_button(a);
                    painter.fill(at(b), 8.0 * s, 0x000000, 0.65 * under)?;
                    painter.fill(at(b), 8.0 * s, WHITE, (0.08 + 0.18 * glow(Action::Share(i))) * under)?;
                    painter.text("\u{E72D}", at(b), &icons, true, WHITE, under)?;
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
                        // It grows out of the bin.
                        let note = rect(b.left - 6.0 - 148.0 * asking, b.top, 148.0 * asking, b.bottom - b.top);
                        painter.fill(at(note), 8.0 * s, 0x101010, asking)?;
                        if asking > 0.7 {
                            painter.text("Click again to delete", at(note), &small, true, WHITE, (asking - 0.7) / 0.3)?;
                        }
                    }
                }
            }
            if let Some(drag) = self.drag.as_ref().filter(|d| d.moved) {
                // Kept inside the list, so the box is always whole.
                let across = |v: f32| v.clamp(SIDE - 12.0, SIDE + INNER + 12.0);
                let down = |v: f32| (v - self.scroll).clamp(TOP - 2.0, HEIGHT - 6.0);
                let (x, y) = (across(drag.from.0.min(drag.to.0)), down(drag.from.1.min(drag.to.1)));
                let (w, h) = (across(drag.from.0.max(drag.to.0)) - x, down(drag.from.1.max(drag.to.1)) - y);
                painter.fill(r(x, y, w, h), 4.0 * s, WHITE, 0.14)?;
                for edge in [r(x, y, w, 1.0), r(x, y + h - 1.0, w, 1.0), r(x, y, 1.0, h), r(x + w - 1.0, y, 1.0, h)] {
                    painter.fill(edge, 0.0, WHITE, 0.7)?;
                }
            }
            if self.items.is_empty() {
                let empty = match self.page {
                    0 => "No screenshots yet. Press PrtScn.",
                    1 => "No videos yet. Hold PrtScn to record.",
                    _ => "No clips yet. Turn clipping on under Settings.",
                };
                let empty = match () {
                    _ if self.page != 0 || self.query.is_empty() => empty,
                    _ if self.busy() => "Searching...",
                    _ if self.settings.objects && self.no_model => "No match. Object search can't run on this PC.",
                    _ if self.settings.objects => "No screenshot matches that.",
                    _ => "No match. To search for things, turn on Find objects in Settings, General.",
                };
                painter.text(empty, r(SIDE, 280.0, INNER, 30.0), &painter.font(14.0 * s, false)?, true, WHITE, 0.55 * shown)?;
            }
            painter.unclip();
            let count = match (self.items.len(), self.page) {
                (1, 0) => "1 screenshot".to_string(),
                (n, 0) => format!("{n} screenshots"),
                (1, 1) => "1 video".to_string(),
                (n, 1) => format!("{n} videos"),
                (1, _) => "1 clip".to_string(),
                (n, _) => format!("{n} clips"),
            };
            painter.text(&count, r(SIDE, 86.0 + rise, 300.0, 20.0), &body, false, WHITE, 0.5 * shown)?;
            if self.page == 0 {
                let b = self.search_box();
                let time = self.shine.elapsed().as_secs_f32();
                // The same drifting white light as the box dragged for a screenshot.
                let lively = if self.busy() && self.typing {
                    1.0
                } else {
                    (1.0 - self.typed.elapsed().as_secs_f32() / 0.9).clamp(0.0, 1.0)
                };
                if lively > 0.01 {
                    painter.halo(at(b), s, time, lively * shown)?;
                }
                painter.fill(at(b), 17.0 * s, 0x000000, 0.9 * shown)?;
                painter.fill(at(b), 17.0 * s, WHITE, (if self.typing { 0.14 } else { 0.08 + 0.06 * glow(Action::Search) }) * shown)?;
                painter.text("\u{E721}", r(b.left + 4.0, b.top, 28.0, 34.0), &painter.icons(12.0 * s)?, true, WHITE, 0.6 * shown)?;
                let start = b.left + 36.0;
                let room = b.right - b.left - 70.0;
                if self.typing {
                    let font = painter.font(13.0 * s, false)?;
                    let width = |end: usize| painter.width(&self.search.until(end), &font) / s;
                    let slid = (width(self.search.cursor) - room).max(0.0);
                    painter.clip(r(start - 2.0, b.top, room + 4.0, 34.0));
                    let (from, to) = self.search.selection();
                    if from != to {
                        painter.fill(r(start - slid + width(from), b.top + 7.0, width(to) - width(from), 20.0), 3.0 * s, WHITE, 0.3 * shown)?;
                    }
                    painter.text(&self.query, r(start - slid, b.top, room + slid + 200.0, 34.0), &font, false, WHITE, shown)?;
                    painter.fill(r(start - slid + width(self.search.cursor), b.top + 8.0, 1.5, 18.0), 0.0, WHITE, shown)?;
                    painter.unclip();
                } else {
                    let hint = match (self.settings.search, self.settings.objects) {
                        (_, true) => "Search words or things",
                        (true, false) => "Search words or names",
                        (false, false) => "Search names",
                    };
                    let (words, strength) = if self.query.is_empty() { (hint, 0.45) } else { (self.query.as_str(), 1.0) };
                    painter.text(words, r(start, b.top, room, 34.0), &body, false, WHITE, strength * shown)?;
                }
                if !self.query.is_empty() {
                    painter.text("\u{E8BB}", r(b.right - 32.0, b.top, 30.0, 34.0), &painter.icons(8.0 * s)?, true, WHITE, 0.7 * shown)?;
                }
                if !self.waiting.is_empty() && self.typing {
                    let note = format!("Looking through {} of {}", self.left.0, self.left.1);
                    painter.text(&note, r(b.left + 12.0, b.bottom + 1.0, 200.0, 16.0), &small, false, WHITE, 0.55 * shown)?;
                }
            }
            let button = |x: f32, w: f32, label: &str, action: Action, solid: bool| -> Result<()> {
                let b = r(x, 60.0, w, 34.0);
                painter.fill(b, 8.0 * s, WHITE, if solid { 1.0 } else { 0.08 + 0.1 * glow(action) })?;
                painter.text(label, b, &body, true, if solid { 0x000000 } else { WHITE }, 1.0)
            };
            if self.selecting {
                let n = self.chosen.len();
                let label = if self.sure.is_some() { "Confirm".to_string() } else { format!("Delete {n}") };
                button(WIDTH - 160.0, 140.0, &label, Action::DeleteSelected, self.sure.is_some())?;
                button(WIDTH - 252.0, 84.0, "Select all", Action::SelectAll, false)?;
                button(WIDTH - 328.0, 68.0, "Cancel", Action::Select, false)?;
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
            let toggle = |line: usize, action: Action, on: f32| -> Result<()> {
                let y = row_at(line) + 15.0 + rise;
                painter.fill(r(WIDTH - 80.0, y, 42.0, 22.0), 11.0 * s, WHITE, (0.16 + 0.08 * glow(action) + 0.84 * on) * shown)?;
                let ink = if on > 0.5 { 0x000000 } else { WHITE };
                painter.fill(r(WIDTH - 77.0 + 20.0 * on, y + 3.0, 16.0, 16.0), 8.0 * s, ink, shown)
            };
            let button = |line: usize, label: &str, action: Action| -> Result<()> {
                let b = r(WIDTH - 132.0, row_at(line) + 10.0 + rise, 94.0, 32.0);
                painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(action)) * shown)?;
                painter.text(label, b, &body, true, WHITE, shown)
            };
            if self.tab == 3 {
                let now = crate::share::now();
                use crate::share::Account;
                let (about, label) = match (&self.account, self.signing.is_some()) {
                    (_, true) => ("Checking. If a window opened, finish there".to_string(), None),
                    (Some(Account::In(name)), _) => (format!("Signed in as {name}. Sharing is ready"), None),
                    (Some(Account::Missing), _) => ("Sharing needs the free GitHub CLI".to_string(), Some("Get it")),
                    _ => ("Sign in once to share videos".to_string(), Some("Sign in")),
                };
                row(0, "GitHub", &about)?;
                if let Some(label) = label {
                    button(0, label, Action::GitHub)?;
                }
                row(1, "Share links", "Every link works for 4 minutes, then stops")?;
                let stop = r(WIDTH - 142.0, row_at(1) + 12.0 + rise, 104.0, 28.0);
                painter.fill(stop, 14.0 * s, WHITE, (0.08 + 0.1 * glow(Action::StopSharing)) * shown)?;
                painter.text("Stop all links", stop, &small, true, WHITE, shown)?;
                for (i, (time, path)) in self.links.iter().take(LINKS).enumerate() {
                    let name = std::path::Path::new(path).file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    let ago = now.saturating_sub(*time);
                    let when = age(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(*time));
                    let left = crate::share::lasts().saturating_sub(ago);
                    let state = if left > 0 { format!("link live for {}:{:02}", left / 60, left % 60) } else { "link expired".into() };
                    let gone = if std::path::Path::new(path).exists() { "" } else { "  \u{00B7}  file moved or deleted" };
                    row(i + 2, &name, &format!("{when}  \u{00B7}  {state}{gone}"))?;
                }
                if self.links.is_empty() {
                    painter.text("No links yet. Press the share button on a file.", r(SIDE, row_at(3), INNER, 30.0), &painter.font(14.0 * s, false)?, true, WHITE, 0.55 * shown)?;
                } else {
                    let a = Self::clear_links();
                    let b = r(a.left, a.top, a.right - a.left, a.bottom - a.top);
                    painter.fill(b, 15.0 * s, WHITE, (0.08 + 0.1 * glow(Action::ClearLinks)) * shown)?;
                    painter.text("Clear list", b, &body, true, WHITE, shown)?;
                }
            } else if let (5, Some(editor)) = (self.tab, &self.designing) {
                editor.borrow_mut().paint(painter, &self.settings, s)?;
            } else if self.tab == 5 {
                row(0, "Performance overlay", "FPS and graphs on screen. Never in your recordings")?;
                row(1, "Look", "Choose what it shows, move it, resize it, colour it")?;
                row(2, "Only in games", "Off: shows and counts FPS for any window")?;
                let pinned = self.pinned;
                row(3, "Position", if pinned { "Pinned. Move it to drag it somewhere else" } else { "Drag it where you like, then pin it" })?;
                toggle(0, Action::Stats, self.anim[20])?;
                let customize = r(WIDTH - 152.0, row_at(1) + 10.0 + rise, 114.0, 32.0);
                painter.fill(customize, 16.0 * s, WHITE, (0.9 + 0.1 * glow(Action::Customize)) * shown)?;
                painter.text("Customize", customize, &body, true, 0x000000, shown)?;
                toggle(2, Action::StatsGames, self.anim[22])?;
                button(3, if pinned { "Move it" } else { "Pin it" }, Action::StatsPin)?;
                use crate::allow::Access;
                row(4, "True frame rate", match (self.allowing.is_some(), self.access) {
                    (true, _) => "Waiting for Windows to ask you",
                    (_, Some(Access::On)) => "On: each game's own FPS, even above your screen's rate",
                    (_, Some(Access::AfterSignIn)) => "Allowed. Sign out of Windows and back in to finish",
                    _ => "Limited to your screen's rate. Allowing asks for an admin, once",
                })?;
                if self.access == Some(Access::Off) && self.allowing.is_none() {
                    button(4, "Allow", Action::AllowFps)?;
                }
            } else if self.tab == 2 {
                row(0, "Start when I sign in", "Keeps the screenshot keys ready")?;
                row(1, "Open the window right away", "After a screenshot. Off: a notification you can click")?;
                row(2, "Search inside screenshots", "Finds the words in them. Stays on this PC")?;
                row(3, "Find objects too", "Search for things, like car or city. Also on this PC")?;
                row(4, "Sound effects", "For screenshots, clips and recording")?;
                row(5, "Interface sounds", "Soft sounds for copy, delete, links and switches")?;
                row(6, "Follow Do Not Disturb", "No popups for it, presentations or full screen games")?;
                let about = match &self.update {
                    Some(version) => format!("Version {version} is available"),
                    None if self.looking.is_some() => "Checking...".into(),
                    None => self.looked.to_string(),
                };
                let about = if about.is_empty() { "The switch installs new ones while you are away".to_string() } else { about };
                row(7, &format!("Version {}", crate::update::CURRENT), &about)?;
                let check = r(WIDTH - 226.0, row_at(7) + 10.0 + rise, 94.0, 32.0);
                painter.fill(check, 16.0 * s, WHITE, (0.08 + 0.1 * glow(Action::CheckUpdate)) * shown)?;
                painter.text(if self.update.is_some() { "Update" } else { "Check" }, check, &body, true, WHITE, shown)?;
                toggle(0, Action::Startup, self.anim[5])?;
                toggle(1, Action::OpenWindow, self.anim[4])?;
                toggle(2, Action::SearchOn, self.anim[11])?;
                toggle(3, Action::ObjectsOn, self.anim[13])?;
                toggle(4, Action::SoundsOn, self.anim[12])?;
                toggle(5, Action::UiSoundsOn, self.anim[14])?;
                toggle(6, Action::QuietOn, self.anim[15])?;
                toggle(7, Action::AutoUpdate, self.anim[16])?;
                row(8, "Help", "How it works, and what changed")?;
                let b = r(WIDTH - 362.0, row_at(8) + 10.0 + rise, 120.0, 32.0);
                painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(Action::News)) * shown)?;
                painter.text("What's new", b, &body, true, WHITE, shown)?;
                for (x, label, action) in [(232.0, "Tutorial", Action::Tutorial), (132.0, "Credits", Action::Credits)] {
                    let b = r(WIDTH - x, row_at(8) + 10.0 + rise, 94.0, 32.0);
                    painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(action)) * shown)?;
                    painter.text(label, b, &body, true, WHITE, shown)?;
                }
                row(9, "Start over", "Reset: settings and clips. Wipe: every file")?;
                for (x, label, what) in [(232.0, "Reset", Wipe::Reset), (132.0, "Wipe", Wipe::Media)] {
                    let b = r(WIDTH - x, row_at(9) + 10.0 + rise, 94.0, 32.0);
                    painter.fill(b, 16.0 * s, RED, (0.85 + 0.15 * glow(Action::AskWipe(what))) * shown)?;
                    painter.text(label, b, &body, true, WHITE, shown)?;
                }
            } else if self.tab == 1 {
                row(7, "Key that opens Clips", if self.opening { "Press it with Ctrl, Alt or Shift. Esc cancels" } else { "Opens Lumen on your clips from anywhere" })?;
                let pill = Self::open_pill();
                let pill = rect(pill.left * s, (pill.top + rise) * s, 130.0 * s, 32.0 * s);
                let lit = if self.opening { 1.0 } else { 0.08 + 0.1 * glow(Action::BindOpen) };
                painter.fill(pill, 16.0 * s, WHITE, lit * shown)?;
                let name = if self.opening {
                    match clip::held_modifiers() {
                        0 => "Press keys".into(),
                        held => clip::modifier_names(held) + "...",
                    }
                } else {
                    self.settings.open_key.map_or_else(|| "Set a key".into(), |k| clip::key_name(k.0, k.1))
                };
                // Room is kept for the cross only when there is one.
                let cross_room = if self.settings.open_key.is_some() && !self.opening { 26.0 * s } else { 0.0 };
                let words = words_in(pill, painter.width(&name, &small), cross_room);
                painter.text(&name, words, &small, true, if self.opening { 0x000000 } else { WHITE }, shown)?;
                if self.settings.open_key.is_some() && !self.opening {
                    let cross = D2D_RECT_F { left: pill.right - 26.0 * s, right: pill.right - 2.0 * s, ..pill };
                    painter.text("\u{E8BB}", cross, &painter.icons(8.0 * s)?, true, WHITE, (0.45 + 0.55 * glow(Action::ClearOpen)) * shown)?;
                }
                row(0, "Always-on clipping", "Keeps the last 3 minutes ready to save")?;
                row(1, "When I press the key", "Pick the length, or save at once")?;
                let auto = self.settings.clip_auto;
                row(2, "Clip length", if auto { "How far back each clip goes" } else { "Where the trim starts" })?;
                row(3, "Clip keys", if self.binding.is_some() { "Press them. Esc cancels" } else { "Any of these saves a clip" })?;
                row(6, "Clip size", "Below Full, kill text is harder to read")?;
                let sizes = config::SIZES.map(|v| if v == 0 { "Full".into() } else { format!("{v}p") });
                slider(6, &sizes, &config::SIZES.map(|v| Action::Size(1, v)), self.anim[18])?;
                let screens = clip::screens();
                let chosen = screens.iter().take(4).position(|s| s.name == self.settings.clip_screen);
                let about = match chosen.map(|i| (i + 1, &screens[i])) {
                    None => "Follows the window you are using".to_string(),
                    Some((n, s)) => format!("Stays on screen {n}: {}x{}{}", s.area.right - s.area.left, s.area.bottom - s.area.top, if s.main { ", your main one" } else { "" }),
                };
                row(9, "Screen to clip", &about)?;
                let count = screens.len().min(4) + 1;
                let labels: Vec<String> = (0..count).map(|n| if n == 0 { "Auto".into() } else { n.to_string() }).collect();
                let actions: Vec<Action> = (0..count).map(Action::ClipScreen).collect();
                slider(9, &labels, &actions, self.anim[25])?;
                let (muted, level) = self.heard;
                row(8, "Microphone", if self.ear.is_none() {
                    "No microphone found"
                } else if muted {
                    "Muted. Unmute it to be heard"
                } else {
                    "Talk, and the bar should move"
                })?;
                let name = self.mics.iter().find(|m| m.0 == self.settings.mic).map_or("Windows default", |m| m.1.as_str());
                let name: String = if name.chars().count() > 26 { name.chars().take(24).chain("...".chars()).collect() } else { name.to_string() };
                let b = Self::mic_button();
                let b = r(b.left, b.top + rise, b.right - b.left, 32.0);
                painter.fill(b, 8.0 * s, WHITE, (0.08 + 0.1 * glow(Action::Microphone)) * shown)?;
                painter.text(&name, b, &small, true, WHITE, shown)?;
                let t = Self::mic_volume();
                let along = self.settings.mic_volume as f32 / 200.0 * VOLUME_TRACK;
                let (left, middle) = (t.left + 6.0, t.top + 16.0 + rise);
                painter.fill(r(left, middle - 2.0, VOLUME_TRACK, 4.0), 2.0 * s, WHITE, 0.14 * shown)?;
                painter.fill(r(left, middle - 2.0, along, 4.0), 2.0 * s, WHITE, shown)?;
                let knob = if self.turning { 7.0 } else { 5.0 + glow(Action::MicVolume) };
                painter.fill(r(left + along - knob, middle - knob, 2.0 * knob, 2.0 * knob), knob * s, WHITE, shown)?;
                painter.text(&format!("{}%", self.settings.mic_volume), r(left + VOLUME_TRACK + 8.0, t.top + rise, 44.0, 32.0), &small, true, WHITE, shown)?;
                const BARS: usize = 16;
                for n in 0..BARS {
                    // Taller to the right, lit as far as the sound reaches.
                    let tall = 6.0 + 16.0 * n as f32 / BARS as f32;
                    let bar = r(WIDTH - 344.0 + n as f32 * 6.0, row_at(8) + 37.0 - tall + rise, 4.0, tall);
                    let lit = !muted && (n as f32) < level * BARS as f32;
                    let (colour, alpha) = if muted { (RED, 0.55) } else { (WHITE, if lit { 1.0 } else { 0.14 }) };
                    painter.fill(bar, 1.0 * s, colour, alpha * shown)?;
                }
                row(4, "Auto clip kills (beta)", "Saves 30 seconds when a game says you got one")?;
                row(5, "Voice commands", if crate::voice::available() {
                    "Say \"Lumen\": clip that, share clip, record, screenshot, copy text"
                } else {
                    "Needs English (US) speech recognition from Windows"
                })?;
                toggle(0, Action::Clip, self.anim[7])?;
                let modes: Vec<_> = Self::modes().collect();
                let (first, y) = (modes[0].left, modes[0].top + rise);
                painter.fill(r(first - 2.0, y - 2.0, 2.0 * MODE_WIDTH + 4.0, 32.0), 16.0 * s, WHITE, 0.07 * shown)?;
                painter.fill(r(first + self.anim[9] * MODE_WIDTH, y, MODE_WIDTH, 28.0), 14.0 * s, WHITE, shown)?;
                for (i, (mode, area)) in MODES.iter().zip(&modes).enumerate() {
                    let under = (self.anim[9] - i as f32).abs() < 0.5;
                    let alpha = if under { 1.0 } else { 0.6 + 0.4 * glow(Action::ClipAuto(mode.1)) };
                    let at = r(area.left, y, MODE_WIDTH, 28.0);
                    painter.text(mode.0, at, &body, true, if under { 0x000000 } else { WHITE }, alpha * shown)?;
                }
                slider(2, &clip::LABELS.map(String::from), &clip::LENGTHS.map(Action::ClipSeconds), self.anim[8])?;
                let pills = self.key_pills();
                for (i, pill) in pills.iter().enumerate() {
                    let choosing = self.binding == Some(i);
                    let area = rect(pill.left * s, (pill.top + rise) * s, 112.0 * s, 32.0 * s);
                    let lit = if choosing { 1.0 } else { 0.08 + 0.1 * glow(Action::BindKey(i)) };
                    painter.fill(area, 16.0 * s, WHITE, lit * shown)?;
                    let removable = self.binding.is_none() && pills.len() > 1;
                    let name = if choosing {
                        // While choosing, the keys show as they are pressed.
                        match clip::held_modifiers() {
                            0 => "Press keys".into(),
                            held => clip::modifier_names(held) + "...",
                        }
                    } else {
                        self.settings.clip_keys.get(i).map_or_else(String::new, |k| clip::key_name(k.0, k.1))
                    };
                    let words = words_in(area, painter.width(&name, &small), if removable { 26.0 * s } else { 0.0 });
                    painter.text(&name, words, &small, true, if choosing { 0x000000 } else { WHITE }, shown)?;
                    if removable {
                        let cross = rect(area.right - 26.0 * s, area.top, 24.0 * s, 32.0 * s);
                        let alpha = 0.45 + 0.55 * glow(Action::RemoveKey(i));
                        painter.text("\u{E8BB}", cross, &painter.icons(8.0 * s)?, true, WHITE, alpha * shown)?;
                    }
                }
                let add = Self::add_key();
                let add = rect(add.left * s, (add.top + rise) * s, 56.0 * s, 32.0 * s);
                if self.binding.is_some() {
                    painter.fill(add, 16.0 * s, WHITE, (0.08 + 0.18 * glow(Action::CancelBind)) * shown)?;
                    painter.text("\u{E8BB}", add, &painter.icons(10.0 * s)?, true, WHITE, shown)?;
                } else if pills.len() < 3 {
                    painter.fill(add, 16.0 * s, WHITE, (0.08 + 0.18 * glow(Action::BindKey(pills.len()))) * shown)?;
                    painter.text("+ Add", add, &small, true, WHITE, shown)?;
                }
                toggle(4, Action::AutoKill, self.anim[10])?;
                toggle(5, Action::VoiceOn, self.anim[21])?;
                let b = r(WIDTH - 202.0, row_at(4) + 10.0 + rise, 104.0, 32.0);
                painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(Action::EditWords)) * shown)?;
                painter.text("Kill words", b, &body, true, WHITE, shown)?;
                if self.suggestion.is_some() {
                    let b = r(WIDTH - 292.0, row_at(4) + 10.0 + rise, 80.0, 32.0);
                    painter.fill(b, 16.0 * s, WHITE, (0.08 + 0.1 * glow(Action::ShareWords)) * shown)?;
                    painter.text("Share", b, &body, true, WHITE, shown)?;
                }
            } else {
            row(0, "Video folder", &self.settings.videos)?;
            row(1, "Screenshot folder", &self.settings.pictures)?;
            row(2, "Frames per second", "Higher is smoother and makes bigger files")?;
            row(3, "Video bitrate (Mbps)", "Higher is sharper")?;
            row(4, "Video codec", "H.264 plays anywhere. HEVC is smaller")?;
            row(5, "Sound in videos and clips", "PC is friends and game, Mic is you")?;
            row(6, "Countdown before recording", "A short 3, 2, 1 in the corner")?;
            row(7, "Video size", "For recordings. Full is your screen's own")?;
            row(8, "Screenshot size", "Only the saved file. The clipboard stays full")?;
            row(9, "Saving an edit", "When you trim a video or clip and press save")?;
            button(0, "Change", Action::ChangeVideos)?;
            button(1, "Change", Action::ChangePictures)?;
            let rates: Vec<String> = RATES.iter().map(|&v| if v == 0 { "Auto".into() } else { v.to_string() }).collect();
            slider(2, &FPS.map(|v| v.to_string()), &FPS.map(Action::Fps), self.anim[0])?;
            slider(3, &rates, &RATES.map(Action::Rate), self.anim[1])?;
            slider(4, &CODECS.map(|c| c.0.to_string()), &CODECS.map(|c| Action::Codec(c.1)), self.anim[2])?;
            slider(5, &SOUNDS.map(String::from), &[0, 1, 2, 3].map(Action::Sound), self.anim[6])?;
            toggle(6, Action::Countdown, self.anim[3])?;
            let sizes = config::SIZES.map(|v| if v == 0 { "Full".into() } else { format!("{v}p") });
            for (line, which) in [(7, 0), (8, 2)] {
                slider(line, &sizes, &config::SIZES.map(|v| Action::Size(which, v)), self.anim[17 + which])?;
            }
            slider(9, &["Ask", "New", "Replace"].map(String::from), &[0, 1, 2].map(Action::EditSave), self.anim[23])?;
            }
        }

        if let Some((_, field)) = self.editing.as_ref() {
            let [card, name, cancel, nickname, file] = Self::editor();
            painter.fill(r(0.0, 40.0, WIDTH, HEIGHT - 40.0), 0.0, 0x000000, 0.62)?;
            painter.fill(at(rect(card.left - 1.0, card.top - 1.0, card.right - card.left + 2.0, card.bottom - card.top + 2.0)), 17.0 * s, WHITE, 0.12)?;
            painter.fill(at(card), 16.0 * s, 0x141414, 1.0)?;
            painter.text("Rename", r(card.left + 24.0, card.top + 18.0, 300.0, 24.0), &painter.font(16.0 * s, true)?, false, WHITE, 1.0)?;
            painter.text("A nickname shows only in Lumen", r(card.left + 24.0, card.top + 40.0, 340.0, 18.0), &small, false, WHITE, 0.45)?;
            painter.fill(at(name), 10.0 * s, WHITE, 0.09)?;
            let font = painter.font(14.0 * s, false)?;
            let width = |end: usize| painter.width(&field.until(end), &font) / s;
            let room = name.right - name.left - 24.0;
            let slid = (width(field.cursor) - room).max(0.0);
            let start = name.left + 12.0 - slid;
            painter.clip(r(name.left + 8.0, name.top, room + 8.0, 40.0));
            let (from, to) = field.selection();
            if from != to {
                painter.fill(r(start + width(from), name.top + 9.0, width(to) - width(from), 22.0), 3.0 * s, WHITE, 0.3)?;
            }
            painter.text(&field.text(), r(start, name.top, room + slid + 200.0, 40.0), &font, false, WHITE, 1.0)?;
            painter.fill(r(start + width(field.cursor), name.top + 10.0, 1.5, 20.0), 0.0, WHITE, 1.0)?;
            painter.unclip();
            for (b, label, action, solid) in [
                (cancel, "Cancel", Action::CancelEdit, false),
                (nickname, "Save nickname", Action::SaveNickname, false),
                (file, "Rename file", Action::RenameFile, true),
            ] {
                let alpha = if solid { 1.0 - 0.14 * glow(action) } else { 0.09 + 0.12 * glow(action) };
                painter.fill(at(b), 18.0 * s, WHITE, alpha)?;
                painter.text(label, at(b), &body, true, if solid { 0x000000 } else { WHITE }, 1.0)?;
            }
        }

        if let (true, Some(version)) = (self.offer, &self.update) {
            let [card, later, now] = Self::offering();
            painter.fill(r(0.0, 40.0, WIDTH, HEIGHT - 40.0), 0.0, 0x000000, 0.62)?;
            painter.fill(at(rect(card.left - 1.0, card.top - 1.0, card.right - card.left + 2.0, card.bottom - card.top + 2.0)), 17.0 * s, WHITE, 0.12)?;
            painter.fill(at(card), 16.0 * s, 0x141414, 1.0)?;
            painter.text("Update available", r(card.left + 24.0, card.top + 20.0, 300.0, 24.0), &painter.font(16.0 * s, true)?, false, WHITE, 1.0)?;
            let about = format!("Lumen {version} is ready. You have {}.", crate::update::CURRENT);
            painter.text(&about, r(card.left + 24.0, card.top + 52.0, 400.0, 20.0), &body, false, WHITE, 0.75)?;
            painter.text("Lumen restarts, and clipping starts again from empty.", r(card.left + 24.0, card.top + 74.0, 400.0, 20.0), &small, false, WHITE, 0.45)?;
            for (b, label, action, solid) in [(later, "Later", Action::UpdateLater, false), (now, "Update now", Action::UpdateNow, true)] {
                let alpha = if solid { 1.0 - 0.14 * glow(action) } else { 0.09 + 0.12 * glow(action) };
                painter.fill(at(b), 18.0 * s, WHITE, alpha)?;
                painter.text(label, at(b), &body, true, if solid { 0x000000 } else { WHITE }, 1.0)?;
            }
        }

        if let Some(plan) = &self.wiping {
            let [card, cancel, confirm] = Self::offering();
            painter.fill(r(0.0, 40.0, WIDTH, HEIGHT - 40.0), 0.0, 0x000000, 0.62)?;
            painter.fill(at(rect(card.left - 1.0, card.top - 1.0, card.right - card.left + 2.0, card.bottom - card.top + 2.0)), 17.0 * s, WHITE, 0.12)?;
            painter.fill(at(card), 16.0 * s, 0x141414, 1.0)?;
            let count = |n: usize, one: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") };
            let (title, about, kept, word) = match plan.wipe {
                Wipe::Reset => (
                    "Factory reset?",
                    format!("Settings go back to new. {} to the Recycle Bin.", count(plan.clips.len(), "clip")),
                    "Clipping turns off. Screenshots and videos stay.",
                    "Reset",
                ),
                Wipe::Media => (
                    "Wipe all media?",
                    format!("{}, {} and {}", count(plan.shots.len(), "screenshot"), count(plan.videos.len(), "video"), count(plan.clips.len(), "clip")),
                    "To the Recycle Bin, even pictures other apps saved there.",
                    "Wipe all",
                ),
            };
            painter.text(title, r(card.left + 24.0, card.top + 20.0, 300.0, 24.0), &painter.font(16.0 * s, true)?, false, WHITE, 1.0)?;
            painter.text(&about, r(card.left + 24.0, card.top + 52.0, 400.0, 20.0), &body, false, WHITE, 0.8)?;
            painter.text(kept, r(card.left + 24.0, card.top + 74.0, 400.0, 20.0), &small, false, WHITE, 0.5)?;
            for (b, label, action, solid) in [(cancel, "Cancel", Action::CancelWipe, true), (confirm, word, Action::ConfirmWipe, false)] {
                let (colour, alpha) = if solid { (WHITE, 1.0 - 0.14 * glow(action)) } else { (RED, 0.85 + 0.15 * glow(action)) };
                painter.fill(at(b), 18.0 * s, colour, alpha)?;
                painter.text(label, at(b), &body, true, if solid { 0x000000 } else { WHITE }, 1.0)?;
            }
        }

        // The name of the button under the mouse, once it has rested there.
        let named = self.hover.filter(|_| self.hovered.elapsed().as_secs_f32() > 0.45 && self.armed.is_none());
        let named = named.and_then(|a| Some((tip(a, self.page, self.selecting)?, self.areas().into_iter().find(|x| x.0 == a)?.1)));
        let label = |painter: &Painter| -> Result<()> {
            let Some((text, b)) = named else { return Ok(()) };
            let small = painter.font(10.5 * s, false)?;
            let width = painter.width(text, &small) / s + 18.0;
            let x = ((b.left + b.right - width) / 2.0).clamp(6.0, self.size.0 - width - 6.0);
            // Under the button, or over it at the bottom of the window.
            let y = if b.bottom + 26.0 > self.size.1 { b.top - 23.0 } else { b.bottom + 3.0 };
            painter.fill(r(x, y, width, 20.0), 6.0 * s, 0x2A2A2A, 1.0)?;
            painter.text(text, r(x, y, width, 20.0), &small, true, WHITE, 1.0)
        };

        if self.full {
            label(painter)?;
            painter.end()?;
            return unsafe { BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY) };
        }

        if self.page == 3 {
            let first = Self::tab_area(0);
            painter.fill(r(first.left - 2.0, 58.0, TABS.len() as f32 * 74.0 + 4.0, 34.0), 17.0 * s, WHITE, 0.07)?;
            for (n, &(i, label)) in TABS.iter().enumerate() {
                let a = Self::tab_area(n);
                let on = self.tab == i;
                if on {
                    painter.fill(at(a), 15.0 * s, WHITE, 1.0)?;
                }
                let alpha = if on { 1.0 } else { 0.65 + 0.35 * glow(Action::Tab(i)) };
                painter.text(label, at(a), &body, true, if on { 0x000000 } else { WHITE }, alpha)?;
            }
        }

        // Sidebar.
        painter.glare(18.0 * s, 20.0 * s, 28.0 * s, crate::badge::glint())?;
        painter.text("Lumen", r(52.0, 14.0, 130.0, 40.0), &painter.font(19.0 * s, true)?, false, WHITE, 1.0)?;
        painter.text(&format!("v{}", crate::update::CURRENT), r(118.0, 19.0, 60.0, 34.0), &small, false, WHITE, 0.45)?;
        painter.fill(r(10.0, 72.0 + self.marker * 46.0, 170.0, 40.0), 8.0 * s, WHITE, 0.11)?;
        painter.fill(r(10.0, 82.0 + self.marker * 46.0, 3.0, 20.0), 1.5 * s, WHITE, 1.0)?;
        for (i, (glyph, label)) in PAGES.iter().enumerate() {
            let y = 72.0 + i as f32 * 46.0;
            painter.fill(r(10.0, y, 170.0, 40.0), 8.0 * s, WHITE, 0.06 * glow(Action::Page(i)))?;
            painter.text(glyph, r(18.0, y, 28.0, 40.0), &icons, true, WHITE, 0.95)?;
            painter.text(label, r(52.0, y, 124.0, 40.0), &body, false, WHITE, if self.page == i { 1.0 } else { 0.72 })?;
        }
        let (x, y, w, h) = (self.bubble.x, self.bubble.y, BUBBLE.0, BUBBLE.1);
        painter.text("Made by Arxhsz", r(x, y, w, h), &small, true, WHITE, 0.55 + 0.45 * glow(Action::Profile))?;
        painter.text(PAGES[self.page].1, r(SIDE, 52.0 + rise, 400.0, 34.0), &heading, false, WHITE, shown)?;
        for (action, glyph, x) in [(Action::Minimise, "\u{E921}", WIDTH - 92.0), (Action::Close, "\u{E8BB}", WIDTH - 46.0)] {
            let over = glow(action);
            let (rgb, alpha) = if action == Action::Close { (0xC42B1C, over) } else { (WHITE, 0.1 * over) };
            painter.fill(r(x, 0.0, 46.0, 40.0), 0.0, rgb, alpha)?;
            painter.text(glyph, r(x, 0.0, 46.0, 40.0), &painter.icons(10.0 * s)?, true, WHITE, 1.0)?;
        }
        if let Some(scroll) = self.news.filter(|_| !self.offer && self.wiping.is_none()) {
            let card = Self::news_card();
            let list = Self::news_list();
            // Everything but the window's own buttons, so the logo is not cut in half.
            painter.fill(r(0.0, 0.0, WIDTH - 92.0, 40.0), 0.0, 0x000000, 0.62)?;
            painter.fill(r(0.0, 40.0, WIDTH, HEIGHT - 40.0), 0.0, 0x000000, 0.62)?;
            painter.fill(at(rect(card.left - 1.0, card.top - 1.0, card.right - card.left + 2.0, card.bottom - card.top + 2.0)), 17.0 * s, WHITE, 0.12)?;
            painter.fill(at(card), 16.0 * s, 0x141414, 1.0)?;
            painter.text("What's new", r(card.left + 28.0, card.top + 18.0, 300.0, 30.0), &heading, false, WHITE, 1.0)?;
            painter.clip(at(list));
            let width = list.right - list.left;
            let mut y = list.top - scroll;
            let name = painter.font(15.0 * s, true)?;
            for line in crate::news::lines() {
                let height = if line.version { crate::news::VERSION_HEIGHT } else { crate::news::CHANGE_HEIGHT };
                if y + height > list.top && y < list.bottom {
                    if line.version {
                        painter.text(line.text, r(list.left, y + 10.0, width, 24.0), &name, false, WHITE, 1.0)?;
                        if line.text == crate::update::CURRENT {
                            painter.text("this version", r(list.left + 56.0, y + 11.0, 120.0, 24.0), &small, false, WHITE, 0.45)?;
                        }
                    } else {
                        painter.fill(r(list.left + 4.0, y + 9.0, 4.0, 4.0), s, WHITE, 0.45)?;
                        painter.text(line.text, r(list.left + 18.0, y, width - 18.0, height), &body, false, WHITE, 0.8)?;
                    }
                }
                y += height;
            }
            painter.unclip();
            // Where you are in the list.
            let (seen, all) = (list.bottom - list.top, crate::news::height());
            if all > seen {
                let thumb = seen * seen / all;
                painter.fill(r(card.right - 14.0, list.top + (seen - thumb) * scroll / (all - seen), 4.0, thumb), 2.0 * s, WHITE, 0.25)?;
            }
            let done = Self::news_done();
            painter.fill(at(done), 18.0 * s, WHITE, 1.0 - 0.14 * glow(Action::CloseNews))?;
            painter.text("Done", at(done), &body, true, 0x000000, 1.0)?;
        }

        if let Some(since) = self.splash {
            let time = since.elapsed().as_secs_f32();
            // Fades away at the end, showing the app already filled in.
            let shown = ((SPLASH - time) / 0.35).clamp(0.0, 1.0);
            let rise = 10.0 * (1.0 - (time / 0.6).min(1.0)).powi(3);
            painter.fill(r(0.0, 0.0, WIDTH, HEIGHT), 0.0, 0x000000, shown)?;
            if shown > 0.99 {
                let size = 120.0;
                painter.loader((WIDTH - size) / 2.0 * s, (HEIGHT / 2.0 - size + 10.0 + rise) * s, size * s, time)?;
            }
            let name = painter.font(30.0 * s, true)?;
            painter.text("Lumen", r(0.0, HEIGHT / 2.0 + 34.0 + rise, WIDTH, 40.0), &name, true, WHITE, shown * (time / 0.5).min(1.0))?;
            let hint = shown * ((time - 0.3) / 0.5).clamp(0.0, 1.0) * 0.55;
            painter.text("Getting things ready", r(0.0, HEIGHT / 2.0 + 78.0 + rise, WIDTH, 22.0), &body, true, WHITE, hint)?;
        }
        label(painter)?;
        painter.end()?;

        unsafe {
            BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY)
        }
    }

    /// The overlay editor, if it is up and the mouse is over its part of the window.
    fn designing_at(&self, lparam: LPARAM) -> bool {
        let (x, y) = self.pointer(lparam);
        let up = self.page == 3 && self.tab == 5 && !self.offer && self.wiping.is_none() && self.news.is_none() && self.splash.is_none();
        up && self.designing.is_some() && x >= SIDE - 4.0 && y >= 96.0
    }

    /// Does what the editor asks after the mouse.
    fn designed(&mut self, outcome: crate::editor::Outcome) {
        match outcome {
            crate::editor::Outcome::Save => {
                let _ = self.settings.save();
            }
            crate::editor::Outcome::Leave => {
                let _ = self.settings.save();
                self.designing = None;
            }
            _ => {}
        }
    }

    /// True while the editor has something in its grip.
    fn gripping(&self) -> bool {
        self.designing.as_ref().is_some_and(|e| e.borrow().holding())
    }

    fn click(&mut self, window: HWND, action: Action) -> bool {
        // Going anywhere else closes the editor.
        if matches!(action, Action::Page(_) | Action::Tab(_)) {
            self.designing = None;
        }
        if !matches!(action, Action::Search | Action::ClearSearch) {
            self.typing = false;
        }
        if !matches!(action, Action::Delete(_)) {
            self.armed = None;
        }
        if !matches!(action, Action::DeleteSelected) {
            self.sure = None;
        }
        match action {
            Action::AskWipe(what) => {
                if crate::update::busy() {
                    if let Ok(notice) = hud::notice("Not just now", "Finish recording, sharing or editing first") {
                        notice.linger(Duration::from_secs(4));
                    }
                } else {
                    self.wiping = Some(wipe::plan(&self.settings, what));
                }
            }
            Action::CancelWipe => self.wiping = None,
            // Carried out by the caller, which holds no state while files go.
            Action::ConfirmWipe => {}
            Action::Share(i) => {
                if let (Some(item), Ok(exe)) = (self.items.get(i), std::env::current_exe()) {
                    let _ = std::process::Command::new(exe).arg("--share").arg(&item.path).spawn();
                }
            }
            Action::Profile => hud::play(PROFILE),
            Action::Search => {
                self.typing = true;
                self.editing = None;
                self.searched();
            }
            Action::ClearSearch => {
                self.query.clear();
                self.sync_search();
                self.searched();
            }
            Action::BindOpen => {
                self.opening = true;
                self.binding = None;
            }
            Action::ClearOpen => self.settings.open_key = None,
            Action::SearchOn => {
                self.settings.search = !self.settings.search;
                if !self.settings.search {
                    // Off also means what was read is not kept.
                    self.index.clear();
                    search::forget();
                }
            }
            Action::ObjectsOn => {
                self.settings.objects = !self.settings.objects;
                if !self.settings.objects {
                    self.sights.clear();
                    self.asked = None;
                    search::forget_sights();
                }
            }
            Action::SoundsOn => self.settings.sounds = !self.settings.sounds,
            Action::Tutorial => crate::start(Some("--tutorial")),
            Action::News => self.news = Some(0.0),
            Action::CloseNews => self.news = None,
            Action::UpdateLater => self.offer = false,
            Action::UpdateNow => {
                self.offer = false;
                self.looked = "Downloading...";
                self.update = None;
                if !self.update_under_way() {
                    self.updating = Some(Instant::now());
                    crate::start(Some("--update-now"));
                }
            }
            Action::CheckUpdate if self.update_under_way() => {}
            // With one waiting, the button asks to install it.
            Action::CheckUpdate if self.update.is_some() => self.offer = true,
            Action::CheckUpdate => {
                if self.looking.is_none() {
                    let (tell, news) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = tell.send(crate::update::look().map_err(|e| crate::log(&format!("update check: {}", e.message()))));
                    });
                    self.looking = Some(news);
                }
            }
            Action::AutoUpdate => {
                self.settings.auto_update = !self.settings.auto_update;
                let _ = self.settings.save();
                if self.settings.auto_update {
                    crate::start(Some("--check-update"));
                }
                crate::chime::play(crate::chime::Chime::Toggle);
            }
            Action::GitHub => match self.account {
                Some(crate::share::Account::Missing) => {
                    hud::play("https://cli.github.com");
                    self.account = None;
                }
                _ => self.check_account(true),
            },
            Action::Credits => {
                if let Ok(folder) = crate::setup::install_folder() {
                    let file = folder.join("CREDITS.txt");
                    let _ = std::fs::create_dir_all(&folder);
                    if std::fs::write(&file, plain(include_str!("../CREDITS.md"))).is_ok() {
                        let _ = std::process::Command::new("notepad").arg(file).spawn();
                    }
                }
            }
            Action::PlayPause => {
                if let Some(viewer) = &mut self.viewer {
                    viewer.toggle();
                }
            }
            // Pressing already moved there; the window changes size in the caller.
            Action::Seek | Action::FullScreen | Action::NameField => {}
            Action::ClosePlayer => self.viewer = None,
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
            Action::Clip => {
                self.settings.clip = !self.settings.clip;
                let _ = self.settings.save();
                if self.settings.clip {
                    crate::start(Some("--clip"));
                } else {
                    clip::stop();
                }
            }
            Action::ClipSeconds(value) => self.settings.clip_seconds = value,
            Action::ClipAuto(value) => self.settings.clip_auto = value,
            Action::BindKey(slot) => self.binding = Some(slot),
            Action::RemoveKey(slot) => {
                if self.settings.clip_keys.len() > 1 && slot < self.settings.clip_keys.len() {
                    self.settings.clip_keys.remove(slot);
                }
            }
            Action::Tab(tab) => {
                if tab != self.tab {
                    self.tab = tab;
                    (self.binding, self.opening) = (None, false);
                    self.turned = Instant::now();
                    if tab == 1 {
                        self.suggestion = crate::kills::suggestion();
                    }
                    if tab == 3 && self.signing.is_none() {
                        self.check_account(false);
                    }
                }
            }
            Action::CancelBind => self.binding = None,
            Action::Trim(i) => {
                if let Some(item) = self.items.get(i) {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).arg("--trim").arg(&item.path).spawn();
                    }
                }
            }
            Action::UiSoundsOn => self.settings.ui_sounds = !self.settings.ui_sounds,
            Action::QuietOn => self.settings.quiet = !self.settings.quiet,
            Action::Link(i) => {
                if let Some((_, path)) = self.links.get(i).filter(|l| std::path::Path::new(&l.1).exists()) {
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
                }
            }
            Action::ClearLinks => {
                crate::share::clear_history();
                self.links.clear();
            }
            Action::Rename(i) => {
                if let Some(item) = self.items.get(i) {
                    let stem = item.name.rsplit_once('.').map_or(item.name.as_str(), |n| n.0);
                    let text = if item.nickname.is_empty() { stem.to_string() } else { item.nickname.clone() };
                    self.editing = Some((item.path.clone(), Field::new(&text)));
                }
            }
            Action::SaveNickname => self.finish_edit(false),
            Action::RenameFile => self.finish_edit(true),
            Action::CancelEdit => self.editing = None,
            Action::AutoKill => self.settings.auto_kill = !self.settings.auto_kill,
            Action::VoiceOn => self.settings.voice = !self.settings.voice,
            Action::Customize => self.designing = Some(std::cell::RefCell::new(crate::editor::Editor::new(&self.settings))),
            Action::Stats => {
                self.settings.stats = !self.settings.stats;
                let _ = self.settings.save();
                if self.settings.stats {
                    crate::start(Some("--stats"));
                }
            }
            Action::StatsGames => self.settings.stats_in_games = !self.settings.stats_in_games,
            // Windows default, then each microphone in turn.
            Action::Microphone => {
                self.mics = crate::sound::microphones();
                let next = self.mics.iter().position(|m| m.0 == self.settings.mic).map_or(0, |i| i + 1);
                self.settings.mic = self.mics.get(next).map_or_else(String::new, |m| m.0.clone());
                (self.ear, self.tried) = (None, Instant::now() - Duration::from_secs(9));
            }
            Action::ClipScreen(n) => {
                let screens = clip::screens();
                self.settings.clip_screen = n.checked_sub(1).and_then(|i| screens.get(i)).map_or_else(String::new, |s| s.name.clone());
            }
            Action::EditSave(value) => self.settings.edit_save = value,
            Action::AllowFps => self.allowing = Some(crate::allow::ask()),
            // Moving it needs it on the screen, so that switches it on too.
            Action::StatsPin => {
                if crate::stats::pinned() || !self.settings.stats {
                    crate::stats::unpin();
                    self.settings.stats = true;
                    let _ = self.settings.save();
                    crate::start(Some("--stats"));
                } else {
                    crate::stats::pin();
                }
                self.pinned = crate::stats::pinned();
            }
            Action::ShareWords => {
                if let Some(page) = &self.suggestion {
                    hud::play(page);
                }
            }
            Action::EditWords => {
                if let Ok(file) = clip::words_file() {
                    let _ = std::process::Command::new("notepad.exe").arg(file).spawn();
                }
            }
            // The second click is handled by the caller, which does the deleting.
            Action::Delete(i) => self.armed = Some((i, Instant::now())),
            Action::Close => return true,
            Action::Minimise => unsafe {
                let _ = ShowWindowAsync(window, SW_MINIMIZE);
            },
            Action::Page(page) if page != self.page => {
                self.viewer = None;
                self.page = page;
                self.query.clear();
                (self.typing, self.opening) = (false, false);
                self.editing = None;
                self.binding = None;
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
                        let name = if item.nickname.is_empty() { item.name.clone() } else { item.nickname.clone() };
                        match Viewer::open(window, &item.path, name) {
                            Ok(viewer) => {
                                self.viewer = Some(viewer);
                                self.selecting = false;
                                self.editing = None;
                                self.lay_out();
                            }
                            Err(_) => hud::play(&item.path),
                        }
                    }
                }
            }
            Action::Reveal(i) => {
                if let Some(item) = self.items.get(i) {
                    hud::reveal(&item.path);
                }
            }
            Action::OpenFolder => {
                let folder = match self.page {
                    0 => self.settings.pictures.clone(),
                    1 => self.settings.videos.clone(),
                    _ => self.settings.clips(),
                };
                let _ = std::fs::create_dir_all(&folder);
                hud::play(&folder);
            }
            Action::Fps(value) => self.settings.fps = value,
            Action::Size(0, value) => self.settings.video_size = value,
            Action::Size(1, value) => self.settings.clip_size = value,
            Action::Size(_, value) => self.settings.shot_size = value,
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
            // Clicking the page you are on goes back from the video to the list.
            Action::Page(_) if self.viewer.is_some() => self.viewer = None,
            Action::Page(_) | Action::ChangeVideos | Action::ChangePictures | Action::MicVolume => {}
        }
        if matches!(action, Action::Fps(_) | Action::Rate(_) | Action::Codec(_) | Action::Sound(_) | Action::Countdown | Action::OpenWindow
            | Action::ClipSeconds(_) | Action::ClipAuto(_) | Action::UiSoundsOn | Action::QuietOn | Action::RemoveKey(_) | Action::AutoKill
            | Action::ClearOpen | Action::SearchOn | Action::ObjectsOn | Action::SoundsOn | Action::Size(..)
            | Action::StatsGames | Action::EditSave(_) | Action::Microphone | Action::MicVolume | Action::ClipScreen(_) | Action::VoiceOn) {
            let _ = self.settings.save();
        }
        if matches!(action, Action::Countdown | Action::OpenWindow | Action::UiSoundsOn | Action::QuietOn | Action::AutoKill
            | Action::SearchOn | Action::ObjectsOn | Action::SoundsOn | Action::Stats | Action::StatsGames | Action::VoiceOn) {
            crate::chime::play(crate::chime::Chime::Toggle);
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
        self.turning = self.viewer.is_none() && self.hit(lparam) == Some(Action::MicVolume);
        if self.turning {
            self.turn_to(x);
            return true;
        }
        if self.viewer.is_some() {
            self.seeking = self.hit(lparam) == Some(Action::Seek);
            if self.seeking {
                self.seek_to(x);
            }
            return self.seeking;
        }
        if self.hit(lparam) == Some(Action::Profile) {
            let grip = (x - self.bubble.x, y - self.bubble.y);
            (self.bubble.vx, self.bubble.vy) = (0.0, 0.0);
            self.bubble.held = Some(Held { from: (x, y), grip, moved: false, at: Instant::now() });
            return true;
        }
        if self.splash.is_some() || self.offer || self.wiping.is_some() || self.news.is_some() || self.editing.is_some() || self.page >= 3 || self.items.is_empty() || x < SIDE - 12.0 || y < TOP - 4.0 {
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

    /// One of the pages with files on it, with nothing over it.
    fn listing(&self) -> bool {
        self.page < 3 && !self.offer && self.wiping.is_none() && self.news.is_none() && self.splash.is_none() && self.viewer.is_none() && self.editing.is_none()
    }

    /// The Delete key: the selection if there is one, else the file under the
    /// mouse, else it starts selecting. Returns the files to delete.
    fn delete_key(&mut self) -> Option<Vec<String>> {
        if self.selecting {
            if self.sure.take().is_some() {
                return Some(self.chosen.iter().cloned().collect());
            }
            self.sure = (!self.chosen.is_empty()).then(Instant::now);
            return None;
        }
        let under = match self.hover {
            Some(Action::Open(i) | Action::Reveal(i) | Action::Delete(i) | Action::Share(i) | Action::Rename(i) | Action::Trim(i)) => Some(i),
            _ => None,
        };
        match under {
            Some(i) if self.armed.is_some_and(|(n, _)| n == i) => {
                self.armed = None;
                self.items.get(i).map(|item| vec![item.path.clone()])
            }
            Some(i) => {
                self.armed = Some((i, Instant::now()));
                None
            }
            None => {
                self.selecting = true;
                None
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
    let mut fill = None; // into or out of full screen
    let mut browse = None;
    let mut remove = None;
    let mut erase = None;
    let handled = STATE.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        match message {
            GO_TO if wparam.0 < PAGES.len() => {
                state.viewer = None;
                if state.full {
                    fill = Some(false);
                }
                if wparam.0 == state.page {
                    state.reload();
                } else {
                    state.click(window, Action::Page(wparam.0));
                }
                redraw(window);
            }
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
                let title = !state.full && (at.y as f32) < 40.0 * state.scale && (at.x as f32) < (WIDTH - 92.0) * state.scale;
                return Some(LRESULT(if title { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_ACTIVATE if wparam.0 & 0xFFFF != 0 => {
                state.reload();
                redraw(window);
            }
            WM_MOUSEWHEEL if state.news.is_some() => {
                let turns = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                state.scroll_news(-turns * 66.0);
                redraw(window);
            }
            WM_MOUSEWHEEL => {
                let turns = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                state.target = (state.target - turns * 110.0).clamp(0.0, state.most_scroll());
                state.hover_on(None);
            }
            WM_LBUTTONDOWN if state.editing.is_none() && state.hit(lparam) == Some(Action::Search) => {
                state.sync_search();
                let at = state.search_at(state.pointer(lparam).0);
                state.search.place(at, state.typing && clip::held_modifiers() & 4 != 0);
                state.typing = true;
                state.marking = true;
                state.searched();
                SetCapture(window);
                redraw(window);
            }
            WM_LBUTTONDOWN if state.editing.is_some() && state.hit(lparam) == Some(Action::NameField) => {
                let x = state.pointer(lparam).0;
                let at = state.letter_at(x);
                let shift = clip::held_modifiers() & 4 != 0;
                if let Some((_, field)) = state.editing.as_mut() {
                    field.place(at, shift);
                }
                state.picking = true;
                SetCapture(window);
                redraw(window);
            }
            WM_LBUTTONDOWN if state.designing_at(lparam) => {
                let (x, y) = state.pointer(lparam);
                let outcome = state.designing.as_ref().map(|e| e.borrow_mut().down(&mut state.settings, x, y));
                if let Some(outcome) = outcome {
                    state.designed(outcome);
                }
                if state.gripping() {
                    SetCapture(window);
                }
                redraw(window);
            }
            WM_MOUSEMOVE if state.gripping() => {
                let (x, y) = state.pointer(lparam);
                let outcome = state.designing.as_ref().map(|e| e.borrow_mut().moved(&mut state.settings, x, y));
                if let Some(outcome) = outcome {
                    let still = outcome == crate::editor::Outcome::Nothing;
                    state.designed(outcome);
                    if !still {
                        redraw(window);
                    }
                }
            }
            WM_LBUTTONUP if state.gripping() => {
                let outcome = state.designing.as_ref().map(|e| e.borrow_mut().up(&state.settings));
                if let Some(outcome) = outcome {
                    state.designed(outcome);
                }
                let _ = ReleaseCapture();
                redraw(window);
            }
            WM_LBUTTONUP if state.designing_at(lparam) && state.bubble.held.is_none() => {}
            WM_KEYDOWN if state.designing.is_some() && state.page == 3 && state.tab == 5 && wparam.0 == VK_ESCAPE.0 as usize => {
                // Mid-drag: finish it first, so the button coming up presses nothing.
                if state.gripping() {
                    let _ = state.settings.save();
                    let _ = ReleaseCapture();
                }
                state.designing = None;
                redraw(window);
            }
            WM_LBUTTONDOWN => {
                if state.press(lparam) {
                    SetCapture(window);
                }
            }
            WM_CAPTURECHANGED => {
                // Taken away mid-drag: keep what was done.
                let outcome = state.designing.as_ref().map(|e| e.borrow_mut().up(&state.settings));
                if state.designing.is_some() && outcome == Some(crate::editor::Outcome::Save) {
                    let _ = state.settings.save();
                }
                state.drag = None;
                state.picking = false;
                state.marking = false;
                state.bubble.held = None;
                state.seeking = false;
                if std::mem::take(&mut state.turning) {
                    let _ = state.settings.save();
                }
            }
            WM_MOUSEMOVE => {
                if state.marking {
                    let at = state.search_at(state.pointer(lparam).0);
                    state.search.place(at, true);
                    redraw(window);
                }
                if state.picking {
                    let at = state.letter_at(state.pointer(lparam).0);
                    if let Some((_, field)) = state.editing.as_mut() {
                        field.place(at, true);
                    }
                    redraw(window);
                }
                if state.bubble.held.is_some() {
                    let (x, y) = state.pointer(lparam);
                    state.bubble.carry(x, y);
                    redraw(window);
                }
                if state.turning {
                    let (x, _) = state.pointer(lparam);
                    state.turn_to(x);
                    redraw(window);
                }
                if state.seeking {
                    let (x, _) = state.pointer(lparam);
                    state.seek_to(x);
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
                if std::mem::take(&mut state.marking) {
                    let _ = ReleaseCapture();
                    return Some(LRESULT(0));
                }
                // Letting go after selecting in the name box presses nothing.
                if std::mem::take(&mut state.picking) {
                    let _ = ReleaseCapture();
                    return Some(LRESULT(0));
                }
                // The volume is saved once, where it was let go.
                if std::mem::take(&mut state.turning) {
                    let _ = state.settings.save();
                    let _ = ReleaseCapture();
                    redraw(window);
                    return Some(LRESULT(0));
                }
                // Letting go after a drag only finishes the drag.
                let dragged = state.drag.take().is_some_and(|d| d.moved) | state.bubble.drop_it() | std::mem::take(&mut state.seeking);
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
                    } else if action == Action::ConfirmWipe {
                        erase = state.wiping.take().filter(|_| !crate::update::busy());
                    } else if matches!(action, Action::ChangeVideos | Action::ChangePictures) {
                        browse = Some(action);
                    } else if action == Action::FullScreen {
                        fill = Some(!state.full);
                    } else {
                        close = state.click(window, action);
                        // Leaving the video also leaves full screen.
                        if state.full && state.viewer.is_none() {
                            fill = Some(false);
                        }
                    }
                    redraw(window);
                }
            }
            // Over the change list the keys only move or close it.
            WM_KEYDOWN if state.news.is_some() && !state.offer => {
                match wparam.0 as u32 {
                    0x1B | 0x0D => state.news = None,
                    PAGE_UP => state.scroll_news(-300.0),
                    PAGE_DOWN => state.scroll_news(300.0),
                    0x26 => state.scroll_news(-44.0),
                    0x28 => state.scroll_news(44.0),
                    _ => {}
                }
                redraw(window);
            }
            WM_CHAR if state.news.is_some() => {}
            // While asking about a wipe, Esc cancels and other keys do nothing.
            WM_KEYDOWN if state.wiping.is_some() => {
                if wparam.0 == VK_ESCAPE.0 as usize {
                    state.wiping = None;
                    redraw(window);
                }
            }
            WM_CHAR if state.wiping.is_some() => {}
            WM_CHAR if state.typing && state.editing.is_none() => {
                state.sync_search();
                if wparam.0 == 13 {
                    state.typing = false;
                } else {
                    state.search.typed(wparam.0 as u32);
                    state.search_typed();
                }
                redraw(window);
            }
            // Esc clears the search before it closes anything.
            WM_KEYDOWN if state.typing && state.editing.is_none() && wparam.0 == VK_ESCAPE.0 as usize => {
                state.typing = false;
                state.query.clear();
                state.searched();
                redraw(window);
            }
            WM_KEYDOWN if state.typing && state.editing.is_none() => {
                state.sync_search();
                // Ctrl is 1 and Shift 4 in these.
                let held = clip::held_modifiers();
                state.search.key(window, wparam.0 as u32, held & 1 != 0, held & 4 != 0);
                state.search_typed();
                redraw(window);
            }
            WM_KEYUP | WM_SYSKEYUP if state.opening => redraw(window),
            WM_KEYDOWN | WM_SYSKEYDOWN if state.opening => {
                let vk = wparam.0 as u32;
                if !matches!(vk, 0x10..=0x12 | 0x5B | 0x5C) {
                    let mods = clip::held_modifiers();
                    if vk == u32::from(VK_ESCAPE.0) {
                        state.opening = false;
                    } else if mods != 0 || (0x70..=0x87).contains(&vk) {
                        // It is taken from every program, so a bare letter will not do.
                        state.settings.open_key = Some((vk, mods));
                        let _ = state.settings.save();
                        state.opening = false;
                    }
                }
                redraw(window);
            }
            WM_CHAR if state.editing.is_some() => {
                match wparam.0 {
                    13 => state.finish_edit(true),
                    27 => state.editing = None,
                    code => {
                        if let Some((_, field)) = state.editing.as_mut() {
                            field.typed(code as u32);
                        }
                    }
                }
                redraw(window);
            }
            WM_KEYDOWN if state.editing.is_some() => {
                // Ctrl is 1 and Shift 4 in these.
                let held = clip::held_modifiers();
                if let Some((_, field)) = state.editing.as_mut() {
                    field.key(window, wparam.0 as u32, held & 1 != 0, held & 4 != 0);
                }
                redraw(window);
            }
            WM_KEYUP | WM_SYSKEYUP if state.binding.is_some() => redraw(window),
            WM_KEYDOWN | WM_SYSKEYDOWN if state.binding.is_some() => {
                let vk = wparam.0 as u32;
                // Ctrl, Alt, Shift and Windows on their own are not the key yet.
                if !matches!(vk, 0x10..=0x12 | 0x5B | 0x5C) {
                    if vk != u32::from(VK_ESCAPE.0) {
                        let key = (vk, clip::held_modifiers());
                        let keys = &mut state.settings.clip_keys;
                        match state.binding.and_then(|slot| keys.get_mut(slot)) {
                            Some(old) => *old = key,
                            None => keys.push(key),
                        }
                        let _ = state.settings.save();
                    }
                    state.binding = None;
                }
                redraw(window);
            }
            // Space plays, F is full screen, the arrows jump 5 seconds.
            WM_KEYDOWN if state.viewer.is_some() => match wparam.0 as u32 {
                0x20 => {
                    state.click(window, Action::PlayPause);
                    redraw(window);
                }
                0x46 => fill = Some(!state.full),
                0x1B if state.full => fill = Some(false),
                0x1B => {
                    state.viewer = None;
                    redraw(window);
                }
                key @ (0x25 | 0x27) => {
                    if let Some(viewer) = &mut state.viewer {
                        let step = if key == 0x25 { -5 } else { 5 } * SECOND;
                        viewer.seek((viewer.head + step) as f32 / viewer.length.max(1) as f32);
                    }
                    redraw(window);
                }
                _ => return None,
            },
            WM_KEYDOWN if state.listing() && matches!(wparam.0 as u32, PAGE_UP | PAGE_DOWN) => {
                let page = HEIGHT - TOP - 8.0;
                let step = if wparam.0 as u32 == PAGE_UP { -page } else { page };
                state.target = (state.target + step).clamp(0.0, state.most_scroll());
                state.hover_on(None); // what was under the mouse has moved on
                redraw(window);
            }
            // Once asks, twice deletes. A held key counts once.
            WM_KEYDOWN if state.listing() && wparam.0 as u32 == DELETE_KEY => {
                if lparam.0 & (1 << 30) == 0 {
                    remove = state.delete_key();
                    redraw(window);
                }
            }
            // Esc drops a selection before it closes anything.
            WM_KEYDOWN if state.listing() && state.selecting && wparam.0 == VK_ESCAPE.0 as usize => {
                state.click(window, Action::Select);
                redraw(window);
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => close = true,
            _ => return None,
        }
        Some(LRESULT(0))
    });
    // Deleting and the folder dialog can run their own message loops, so the
    // state must be free while they do.
    if let Some(plan) = erase {
        let done = wipe::run(window, &plan);
        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.thumbs.clear();
                state.lengths.clear();
                state.index.clear();
                state.sights.clear();
                state.links.clear();
                (state.selecting, state.hover) = (false, None);
                state.chosen.clear();
                state.reload(); // picks up reset settings too
            }
        });
        if done {
            crate::chime::play(crate::chime::Chime::Delete);
        }
        let (title, detail) = match (done, plan.wipe) {
            (true, Wipe::Reset) => ("Lumen is reset", "Removed clips are in the Recycle Bin"),
            (true, Wipe::Media) => ("All media wiped", "It is in the Recycle Bin"),
            (false, _) => ("Not everything was removed", "A file may be open in another app"),
        };
        if let Ok(notice) = hud::notice(title, detail) {
            notice.linger(Duration::from_secs(4));
        }
        redraw(window);
    }
    if let Some(paths) = remove {
        if recycle(window, &paths) {
            crate::chime::play(crate::chime::Chime::Delete);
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
    // Changing the window sends messages of its own, so the state is free here.
    if let Some(on) = fill {
        fill_screen(window, on);
    }
    if close {
        let _ = DestroyWindow(window);
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

/// Covers the screen the window is on, or goes back to how it was.
fn fill_screen(window: HWND, on: bool) {
    thread_local!(static BEFORE: std::cell::Cell<RECT> = const { std::cell::Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) });
    if STATE.with(|c| c.borrow().as_ref().is_none_or(|s| s.full == on)) {
        return;
    }
    STATE.with(|c| {
        if let Some(state) = c.borrow_mut().as_mut() {
            state.full = on;
        }
    });
    unsafe {
        let (area, style) = if on {
            let mut now = RECT::default();
            let _ = GetWindowRect(window, &mut now);
            BEFORE.set(now);
            let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info);
            (info.rcMonitor, WS_POPUP)
        } else {
            (BEFORE.get(), WS_CAPTION | WS_MINIMIZEBOX)
        };
        SetWindowLongW(window, GWL_STYLE, (style | WS_CLIPCHILDREN | WS_VISIBLE).0 as i32);
        let _ = SetWindowPos(window, None, area.left, area.top, area.right - area.left, area.bottom - area.top, SWP_FRAMECHANGED | SWP_NOZORDER);
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);
        STATE.with(|c| {
            if let Some(state) = c.borrow_mut().as_mut() {
                state.size = (client.right as f32 / state.scale, client.bottom as f32 / state.scale);
                state.lay_out();
            }
        });
    }
    redraw(window);
}

const GO_TO: u32 = WM_APP + 7; // another process asks for a page

/// Lumen on a page, from another process.
pub fn open_at(page: usize) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--app").arg(page.to_string()).spawn();
    }
}

/// `page` is where to start, or to go if Lumen is already open.
pub fn show(page: Option<usize>) -> Result<()> {
    let page = page.filter(|p| *p < PAGES.len());
    unsafe {
        // One window is enough: bring the open one forward.
        if let (Ok(open), None) = (FindWindowW(w!("LumenApp"), w!("Lumen")), std::env::var_os("LUMEN_SETTINGS")) {
            let _ = ShowWindow(open, SW_RESTORE);
            let _ = SetForegroundWindow(open);
            if let Some(page) = page {
                let _ = PostMessageW(Some(open), GO_TO, WPARAM(page), LPARAM(0));
            }
            return Ok(());
        }
        // Opening Lumen also brings up the hotkeys (the listener leaves at once
        // if one is running) and clipping.
        if setup::install_folder().is_ok_and(|f| std::env::current_exe().is_ok_and(|e| e.starts_with(f))) {
            crate::start(Some("--listen"));
        }
        if config::load().is_ok_and(|s| s.clip) && !crate::clip::is_running() {
            crate::start(Some("--clip"));
        }
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenApp"),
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
            retried: Instant::now(),
            previews: previewer(),
            making: None,
            scroll: 0.0,
            target: 0.0,
            marker: 0.0,
            hover: None,
            armed: None,
            selecting: false,
            chosen: HashSet::new(),
            sure: None,
            drag: None,
            bubble: Bubble { x: (190.0 - BUBBLE.0) / 2.0, y: HEIGHT - 40.0, vx: 0.0, vy: 0.0, held: None },
            last: Instant::now(),
            editing: None,
            picking: false,
            links: Vec::new(),
            suggestion: crate::kills::suggestion(),
            pinned: crate::stats::pinned(),
            mics: crate::sound::microphones(),
            ear: None,
            heard: (false, 0.0),
            access: None,
            allowing: None,
            tried: Instant::now() - Duration::from_secs(9),
            peeked: Instant::now(),
            ticked: Instant::now(),
            tab: 2,
            binding: None,
            anim: [0.0; 26],
            hovered: Instant::now(),
            turned: Instant::now(),
            shine: Instant::now(),
            viewer: None,
            designing: None,
            full: false,
            seeking: false,
            turning: false,
            updating: None,
            size: (WIDTH, HEIGHT),
            watched: Instant::now(),
            listed: Vec::new(),
            lengths: HashMap::new(),
            query: String::new(),
            typing: false,
            splash: None,
            search: Field::new(""),
            marking: false,
            typed: Instant::now() - std::time::Duration::from_secs(9),
            index: Default::default(),
            worker: None,
            waiting: HashSet::new(),
            left: (0, 0),
            sights: Default::default(),
            asked: None,
            others: Vec::new(),
            asking: false,
            no_model: false,
            account: None,
            update: crate::update::waiting().filter(|_| !crate::update::installing()),
            offer: crate::update::waiting().is_some() && !crate::update::installing(),
            wiping: None,
            news: None,
            looking: None,
            looked: "",
            signing: None,
            opening: false,
        };
        state.page = page.unwrap_or(0);
        state.splash = first_start();
        state.news = crate::news::unseen(state.splash.is_some()).then_some(0.0);
        state.marker = state.page as f32;
        state.reload();
        state.anim = state.goals();
        STATE.with(|cell| *cell.borrow_mut() = Some(state));
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0), class.lpszClassName, w!("Lumen"), WS_CAPTION | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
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
            // The glint only plays while Lumen is the window in front.
            let front = GetForegroundWindow() == window;
            // Minimised, nothing runs, so the microphone is let go here.
            if IsIconic(window).as_bool() {
                STATE.with(|cell| {
                    if let Some(state) = cell.borrow_mut().as_mut() {
                        state.ear = None;
                    }
                });
            }
            moving = !IsIconic(window).as_bool()
                && STATE.with(|cell| {
                    cell.borrow_mut().as_mut().is_some_and(|state| {
                        let glinting = front && crate::badge::glint() < 1.05;
                        state.tick() || glinting
                    })
                });
            if moving {
                redraw(window);
                let _ = UpdateWindow(window);
                let _ = DwmFlush();
            }
        }
        STATE.with(|cell| *cell.borrow_mut() = None);
        Ok(())
    }
}

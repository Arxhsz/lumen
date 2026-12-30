//! The small window that opens on a saved clip: pick the part to keep.
use crate::config;
use crate::draw::{rect, Dib, Painter};
use std::cell::RefCell;
use std::time::Instant;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

const WIDTH: f32 = 560.0;
const HEIGHT: f32 = 508.0;
const CLOSE: usize = 7;
const DELETE: usize = 8;
const SOUND: usize = 9; // opens the sound list; its entries follow
const VIEW: (f32, f32, f32, f32) = (20.0, 48.0, 520.0, 293.0); // the preview
const STRIP: (f32, f32, f32, f32) = (30.0, 356.0, 500.0, 52.0); // the timeline
const LENGTHS: [(&str, i64); 5] = [("5s", 5), ("15s", 15), ("30s", 30), ("1m", 60), ("3m", 180)];
const SECOND: i64 = 10_000_000;
const OPEN: PCWSTR = w!("LumenClipWindow");

/// True while a clip window is on screen.
pub fn is_open() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, OPEN).map(|m| CloseHandle(m)).is_ok() }
}

/// Puts a waiting clip under Clips as it is.
pub fn keep_whole(path: &str) -> Result<String> {
    let kind = if path.rsplit('\\').next().is_some_and(|n| n.starts_with("Kill")) { "Kill" } else { "Clip" };
    let target = crate::record::new_path(&crate::config::load()?.clips(), kind)?;
    // Another drive cannot be renamed to, only copied to.
    let here = crate::store::begin(&target);
    let moved = std::fs::rename(path, &here)
        .or_else(|_| std::fs::copy(path, &here).and_then(|_| std::fs::remove_file(path)));
    moved.map_err(|e| windows::core::Error::new(E_FAIL, e.to_string()))?;
    Ok(crate::store::finish(&here, &target))
}

/// The sound choices for a file with `tracks` sound tracks: the icons, and
/// the one stream to keep (0 for none, `None` for everything).
fn choices(tracks: usize) -> &'static [(&'static str, Option<u32>)] {
    match tracks {
        0 => &[],
        1 | 2 => &[("\u{E74F}", Some(0)), ("\u{E767}", None)],
        // No sound, PC, microphone, PC and microphone.
        _ => &[("\u{E74F}", Some(0)), ("\u{E7F4}", Some(2)), ("\u{E720}", Some(3)), ("\u{E7F4}\u{E720}", None)],
    }
}

struct Picture {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

struct Trim {
    path: String,
    reader: IMFSourceReader,
    length: i64,
    from: i64,
    to: i64,
    preview: Option<Picture>,
    strip: Vec<Picture>,
    stripped: i64, // how many of the strip's pictures have been asked for
    dragging: Option<bool>, // true: the start handle
    wanted: Option<i64>,    // a preview still to be read
    note: &'static str,
    tracks: usize, // sound tracks in the file
    sound: usize,  // which of `choices` is picked
    menu: bool,    // the sound list is open
    video: bool,   // editing a video, not a clip
    opened: Instant, // when the sound list opened
    fast: bool,      // the timer is running at animation speed
    sure: Option<Instant>, // delete clicked once
    hover: Option<usize>,
    hovered: Instant,
    tipped: bool,
    painter: Painter,
    scale: f32,
    fresh: bool, // just clipped, not yet under Clips
    player: Option<IMFPMediaPlayer>,
    screen: HWND, // where the video plays, over the preview
    starting: bool,
    playing: bool,
    since: std::time::Instant, // when playing last began
    head: i64,            // where playback is, or will start
    scrub: Option<bool>,  // dragging the playhead; true to play on letting go
    mode: u8,             // `config::ASK`, `NEW` or `REPLACE`
    asking: bool,         // the save question is up
}

/// The question's buttons: as new, over the old, and never mind.
fn answers() -> [D2D_RECT_F; 3] {
    [rect(120.0, 256.0, 150.0, 38.0), rect(290.0, 256.0, 150.0, 38.0), rect(230.0, 304.0, 100.0, 28.0)]
}

thread_local!(static STATE: RefCell<Option<Trim>> = const { RefCell::new(None) });

fn open(path: &str) -> Result<IMFSourceReader> {
    unsafe {
        let mut options = None;
        MFCreateAttributes(&mut options, 1)?;
        let options = options.ok_or(E_FAIL)?;
        options.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &options).or_else(|_| {
            let bytes = MFCreateFile(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_NONE, &HSTRING::from(path))?;
            MFCreateSourceReaderFromByteStream(&bytes, &options)
        })?;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &wanted)?;
        Ok(reader)
    }
}

/// The key frame at or just before `time` (there is one every second),
/// shrunk to at most `wide` pixels.
fn frame_of(reader: &IMFSourceReader, time: i64, wide: u32) -> Option<Picture> {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        let at = PROPVARIANT::from(time);
        reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &at).ok()?;
        let (mut flags, mut sample) = (0u32, None);
        for _ in 0..8 {
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample)).ok()?;
            if sample.is_some() {
                break;
            }
        }
        // The decoder may round the size up to whole blocks; the aperture
        // says which part of that is the picture.
        let kind = reader.GetCurrentMediaType(stream).ok()?;
        let size = kind.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
        let (mut width, mut height) = ((size >> 32) as usize, size as u32 as usize);
        let coded = width;
        let mut area = [0u8; 16];
        if kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).is_ok() {
            width = width.min(i32::from_le_bytes(area[8..12].try_into().ok()?) as usize);
            height = height.min(i32::from_le_bytes(area[12..16].try_into().ok()?) as usize);
        }
        // Ask the buffer how far apart its rows are.
        let buffer = sample?.GetBufferByIndex(0).ok()?;
        let flat = buffer.cast::<IMF2DBuffer>().ok();
        let (mut data, mut pitch, mut length) = (std::ptr::null_mut(), 0i32, 0u32);
        match &flat {
            Some(flat) => flat.Lock2D(&mut data, &mut pitch).ok()?,
            None => {
                buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
                pitch = coded as i32 * 4;
                height = height.min(length as usize / pitch.max(1) as usize);
            }
        }
        let step = (width / wide as usize).max(1);
        let (small_w, small_h) = ((width / step) as u32, (height / step) as u32);
        let mut small = Vec::with_capacity((small_w * small_h * 4) as usize);
        for y in 0..small_h as usize {
            for x in 0..small_w as usize {
                let from = data.offset((y * step) as isize * pitch as isize + (x * step * 4) as isize);
                small.extend_from_slice(std::slice::from_raw_parts(from, 3));
                small.push(255);
            }
        }
        match &flat {
            Some(flat) => {
                let _ = flat.Unlock2D();
            }
            None => {
                let _ = buffer.Unlock();
            }
        }
        Some(Picture { width: small_w, height: small_h, pixels: small })
    }
}

/// A picture from a second into the video, for the list, for places where
/// Windows makes none, such as a NAS. Width, height and solid pixels.
pub fn still(path: &str, wide: u32) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL).ok()?;
        let picture = open(path).ok().and_then(|reader| frame_of(&reader, 10_000_000, wide));
        let _ = MFShutdown();
        picture.map(|p| (p.width, p.height, p.pixels))
    }
}

impl Trim {
    /// Plays the chosen part inside the window.
    fn play(&mut self) {
        if self.playing || self.starting {
            self.halt();
            return;
        }
        if self.player.is_none() {
            let mut player = None;
            let only = choices(self.tracks).get(self.sound).and_then(|c| c.1);
            let made = unsafe {
                MFPCreateMediaPlayer(PCWSTR::null(), false, MFP_OPTION_NONE, None, Some(self.screen), Some(&mut player))
                    .and_then(|()| {
                        let player = player.as_ref().ok_or(E_FAIL)?;
                        let mut item = None;
                        player.CreateMediaItemFromURL(&HSTRING::from(&self.path), true, 0, Some(&mut item))?;
                        let item = item.ok_or(E_FAIL)?;
                        let found = Streams::of(&self.reader);
                        let heard = found.heard(only);
                        for track in [found.mix, found.pc, found.mic].into_iter().flatten() {
                            item.SetStreamSelection(track, Some(track) == heard)?;
                        }
                        player.SetMediaItem(&item)
                    })
            };
            if let Err(error) = made {
                crate::log(&format!("playing a clip: {}", error.message()));
                self.note = "This clip cannot be played here";
                return;
            }
            self.player = player;
        }
        self.starting = true;
    }

    /// Play starts at the playhead, or at the front if that is outside the part.
    fn start_at(&self) -> i64 {
        if self.head >= self.from && self.head < self.to - SECOND / 5 { self.head } else { self.from }
    }

    /// Puts the playhead under `x`, inside the chosen part.
    fn scrub_to(&mut self, x: f32) {
        let time = (((x - STRIP.0) / STRIP.2).clamp(0.0, 1.0) as f64 * self.length as f64) as i64;
        self.head = time.clamp(self.from, self.to);
        self.wanted = Some(self.head);
    }

    fn halt(&mut self) {
        if self.playing {
            self.wanted = Some(self.head);
        }
        (self.starting, self.playing) = (false, false);
        unsafe {
            if let Some(player) = &self.player {
                let _ = player.Pause();
            }
            let _ = ShowWindow(self.screen, SW_HIDE);
        }
    }

    /// Starts once the file is open, and stops at the end of the chosen part.
    /// True if the window needs drawing again.
    fn follow(&mut self) -> bool {
        let Some(player) = self.player.clone() else { return false };
        unsafe {
            if self.starting {
                // Fails until the player has the file ready.
                let ready = player.GetDuration(&MFP_POSITIONTYPE_100NS).is_ok();
                if ready && player.SetPosition(&MFP_POSITIONTYPE_100NS, &PROPVARIANT::from(self.start_at())).is_ok() && player.Play().is_ok() {
                    (self.starting, self.playing) = (false, true);
                    self.since = std::time::Instant::now();
                    let _ = ShowWindow(self.screen, SW_SHOWNA);
                    return true;
                }
            } else if self.playing {
                let at = player.GetPosition(&MFP_POSITIONTYPE_100NS).ok().and_then(|p| i64::try_from(&p).ok());
                let ended = self.since.elapsed().as_millis() > 700 && player.GetState().is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_STOPPED);
                if ended || at.is_some_and(|at| at >= self.to) {
                    self.halt();
                    self.head = self.from;
                    self.wanted = Some(self.from);
                    return true;
                }
                let _ = player.UpdateVideo();
                if let Some(at) = at.filter(|at| *at != self.head && *at >= self.from) {
                    self.head = at;
                    return true;
                }
            }
        }
        false
    }

    fn pointer(&self, lparam: LPARAM) -> (f32, f32) {
        let x = (lparam.0 & 0xFFFF) as i16 as f32 / self.scale;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / self.scale;
        (x, y)
    }

    fn x_of(&self, time: i64) -> f32 {
        STRIP.0 + STRIP.2 * (time as f32 / self.length.max(1) as f32)
    }

    /// Moves the held handle to `x`, keeping at least a second between them.
    fn move_to(&mut self, x: f32) {
        let Some(start) = self.dragging else { return };
        let time = (((x - STRIP.0) / STRIP.2).clamp(0.0, 1.0) as f64 * self.length as f64) as i64;
        if start {
            self.from = time.min(self.to - SECOND).max(0);
            self.wanted = Some(self.from);
        } else {
            self.to = time.max(self.from + SECOND).min(self.length);
            self.wanted = Some(self.to);
        }
        self.note = "";
    }

    /// How many of `LENGTHS` are shorter than the video.
    fn presets(&self) -> usize {
        LENGTHS.iter().take_while(|l| l.1 * SECOND < self.length).count()
    }

    fn buttons(&self) -> Vec<D2D_RECT_F> {
        // Clips offer lengths shorter than the clip, then "All". Videos do not.
        let shown = if self.video { 0 } else { (self.presets() + 1).min(5) };
        let count = choices(self.tracks).len();
        // The sound button is only as wide as its icons.
        let sound = match choices(self.tracks).get(self.sound) {
            Some(choice) if choice.0.chars().count() > 1 => 98.0,
            Some(_) => 72.0,
            None => 0.0,
        };
        let lengths = if shown == 0 { 0.0 } else { shown as f32 * 49.0 + 9.0 };
        let total = lengths + if count == 0 { 0.0 } else { sound + 10.0 } + 48.0 * 3.0 + 12.0;
        let left = (WIDTH - total) / 2.0;
        let none = rect(0.0, 0.0, 0.0, 0.0);
        let pick = |i: usize| if i < shown { rect(left + i as f32 * 49.0, 436.0, 44.0, 34.0) } else { none };
        let from = left + lengths;
        let play = from + if count == 0 { 0.0 } else { sound + 10.0 };
        let mut all = vec![
            pick(0), pick(1), pick(2), pick(3), pick(4),
            rect(play, 436.0, 48.0, 34.0),
            rect(play + 54.0, 436.0, 48.0, 34.0),
            rect(WIDTH - 46.0, 0.0, 46.0, 40.0),
            rect(play + 108.0, 436.0, 48.0, 34.0),
            if count == 0 { none } else { rect(from, 436.0, sound, 34.0) },
        ];
        if self.menu {
            // The list opens upwards from its button.
            let top = 430.0 - 38.0 * count as f32;
            let x = from + sound / 2.0 - 49.0;
            all.extend((0..count).map(|i| rect(x, top + i as f32 * 38.0, 98.0, 34.0)));
        }
        all
    }

    /// What the button under the mouse does.
    fn tip(&self, i: usize) -> String {
        let what = if self.video { "video" } else { "clip" };
        match i {
            0..5 if i < self.presets() => format!("Last {}", LENGTHS[i].0),
            0..5 => "The whole clip".into(),
            5 if self.playing || self.starting => "Stop".into(),
            5 => "Play".into(),
            6 if self.fresh || self.mode == config::NEW => format!("Save as a new {what}"),
            6 if self.mode == config::REPLACE => format!("Save over this {what}"),
            6 => "Save".into(),
            CLOSE if self.fresh => "Close and keep the whole clip".into(),
            CLOSE => "Close".into(),
            DELETE => format!("Delete this {what}"),
            _ => {
                let chosen = if i == SOUND { self.sound } else { i - SOUND - 1 };
                match choices(self.tracks).get(chosen).map(|c| c.1) {
                    Some(Some(0)) => "No sound",
                    Some(Some(2)) => "PC sound only",
                    Some(Some(3)) => "Microphone only",
                    _ => "All the sound",
                }
                .into()
            }
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        self.buttons().iter().position(|a| x >= a.left && x < a.right && y >= a.top && y < a.bottom)
    }

    fn paint(&self, dc: HDC, width: i32, height: i32) -> Result<()> {
        let dib = Dib::new(width, height)?;
        let (s, painter) = (self.scale, &self.painter);
        let r = |x: f32, y: f32, w: f32, h: f32| rect(x * s, y * s, w * s, h * s);
        let body = painter.font(13.0 * s, false)?;
        let bold = painter.font(14.0 * s, true)?;
        painter.begin(&dib, &dib.bounds())?;
        unsafe { painter.target.Clear(None) };
        painter.fill(rect(0.0, 0.0, width as f32, height as f32), 0.0, 0x000000, 0.74)?;
        painter.logo(16.0 * s, 10.0 * s, 20.0 * s)?;
        painter.text(if self.video { "Edit video" } else { "Your clip" }, r(44.0, 0.0, 200.0, 40.0), &bold, false, 0xFFFFFF, 1.0)?;
        painter.text("\u{E8BB}", r(WIDTH - 46.0, 0.0, 46.0, 40.0), &painter.icons(10.0 * s)?, true, 0xFFFFFF, 0.9)?;

        let view = r(VIEW.0, VIEW.1, VIEW.2, VIEW.3);
        painter.fill(view, 12.0 * s, 0x000000, 1.0)?;
        if let Some(p) = &self.preview {
            painter.picture(&p.pixels, p.width, p.height, view, false)?;
        }

        let each = STRIP.2 / 8.0;
        for (i, p) in self.strip.iter().enumerate() {
            painter.picture(&p.pixels, p.width, p.height, r(STRIP.0 + i as f32 * each, STRIP.1, each, STRIP.3), true)?;
        }
        // What will be cut off is dimmed, and each end has a handle.
        let (a, b) = (self.x_of(self.from), self.x_of(self.to));
        painter.fill(r(STRIP.0, STRIP.1, a - STRIP.0, STRIP.3), 0.0, 0x000000, 0.72)?;
        painter.fill(r(b, STRIP.1, STRIP.0 + STRIP.2 - b, STRIP.3), 0.0, 0x000000, 0.72)?;
        for y in [STRIP.1 - 2.0, STRIP.1 + STRIP.3] {
            painter.fill(r(a, y, b - a, 2.0), 0.0, 0xFFFFFF, 1.0)?;
        }
        for x in [a, b] {
            painter.fill(r(x - 6.0, STRIP.1 - 4.0, 12.0, STRIP.3 + 8.0), 6.0 * s, 0xFFFFFF, 1.0)?;
            painter.fill(r(x - 1.0, STRIP.1 + 16.0, 2.0, STRIP.3 - 32.0), 1.0 * s, 0x000000, 0.6)?;
        }
        let head = self.x_of(self.head.clamp(self.from, self.to));
        painter.fill(r(head - 2.5, STRIP.1 - 7.0, 5.0, STRIP.3 + 14.0), 2.5 * s, 0x000000, 0.75)?;
        painter.fill(r(head - 1.0, STRIP.1 - 6.0, 2.0, STRIP.3 + 12.0), 1.0 * s, 0xFFFFFF, 1.0)?;
        painter.fill(r(head - 5.0, STRIP.1 - 11.0, 10.0, 10.0), 5.0 * s, 0xFFFFFF, 1.0)?;
        let seconds = |t: i64| format!("{}:{:04.1}", t / (60 * SECOND), (t % (60 * SECOND)) as f64 / SECOND as f64);
        let summary = format!("{} to {}   \u{2022}   {:.0} s", seconds(self.from), seconds(self.to), (self.to - self.from) as f64 / SECOND as f64);
        let summary = if self.sure.is_some() {
            format!("Click the bin again to delete the whole {}", if self.video { "video" } else { "clip" })
        } else if self.note.is_empty() {
            summary
        } else {
            self.note.to_string()
        };
        painter.text(&summary, r(20.0, 414.0, 520.0, 18.0), &body, true, 0xFFFFFF, 0.75)?;

        // One icon in the middle, or two side by side.
        let symbols = |chosen: usize, at: D2D_RECT_F, ink: u32| -> Result<()> {
            let glyphs: Vec<char> = choices(self.tracks)[chosen].0.chars().collect();
            let icons = painter.icons(15.0 * s)?;
            for (n, glyph) in glyphs.iter().enumerate() {
                let shift = (n as f32 - (glyphs.len() as f32 - 1.0) / 2.0) * 25.0 * s;
                let spot = D2D_RECT_F { left: at.left + shift, right: at.right + shift, ..at };
                painter.text(&glyph.to_string(), spot, &icons, true, ink, 1.0)?;
            }
            Ok(())
        };
        let scaled = |a: D2D_RECT_F| r(a.left, a.top, a.right - a.left, a.bottom - a.top);
        let buttons = self.buttons();
        for (i, area) in buttons.iter().take(CLOSE).enumerate() {
            if area.right <= area.left {
                continue;
            }
            let main = i == 6;
            let at = scaled(*area);
            painter.fill(at, 17.0 * s, 0xFFFFFF, if main { 1.0 } else { 0.11 })?;
            let ink = if main { 0x000000 } else { 0xFFFFFF };
            let label = match i {
                5 if self.playing || self.starting => "\u{E71A}",
                5 => "\u{E768}",
                6 => "\u{E74E}",
                _ if i < self.presets() => LENGTHS[i].0,
                _ => "All",
            };
            if i < 5 {
                painter.text(label, at, &body, true, ink, 1.0)?;
            } else {
                painter.text(label, at, &painter.icons(15.0 * s)?, true, ink, 1.0)?;
            }
        }
        if let Some(button) = buttons.get(DELETE) {
            let at = scaled(*button);
            let armed = self.sure.is_some();
            painter.fill(at, 17.0 * s, 0xFFFFFF, if armed { 1.0 } else { 0.11 })?;
            painter.text("\u{E74D}", at, &painter.icons(15.0 * s)?, true, if armed { 0x000000 } else { 0xFFFFFF }, 1.0)?;
        }
        if let Some(button) = buttons.get(SOUND).filter(|b| b.right > b.left) {
            let at = scaled(*button);
            painter.fill(at, 17.0 * s, 0xFFFFFF, if self.menu { 0.22 } else { 0.11 })?;
            symbols(self.sound, D2D_RECT_F { right: at.right - 22.0 * s, ..at }, 0xFFFFFF)?;
            let arrow = D2D_RECT_F { left: at.right - 30.0 * s, ..at };
            painter.text("\u{E70E}", arrow, &painter.icons(10.0 * s)?, true, 0xFFFFFF, 0.7)?;
        }
        let entries = buttons.get(SOUND + 1..).unwrap_or_default();
        if let (Some(first), Some(last)) = (entries.first(), entries.last()) {
            let t = (self.opened.elapsed().as_secs_f32() / 0.18).min(1.0);
            let shown = 1.0 - (1.0 - t).powi(3);
            let drop = (1.0 - shown) * 12.0;
            let back = r(first.left - 6.0, first.top - 6.0 + drop, first.right - first.left + 12.0, last.bottom - first.top + 12.0);
            painter.fill(back, 20.0 * s, 0x1C1C1C, 0.98 * shown)?;
            for (n, entry) in entries.iter().enumerate() {
                let at = r(entry.left, entry.top + drop, entry.right - entry.left, entry.bottom - entry.top);
                let on = n == self.sound;
                painter.fill(at, 17.0 * s, 0xFFFFFF, if on { 1.0 } else { 0.08 } * shown)?;
                if t > 0.3 {
                    symbols(n, at, if on { 0x000000 } else { 0xFFFFFF })?;
                }
            }
        }
        // The name of the button the mouse rests on, under it.
        let wait = self.hovered.elapsed().as_secs_f32() - 0.45;
        if let Some((i, button)) = self.hover.filter(|_| wait > 0.0).and_then(|i| Some((i, buttons.get(i)?))) {
            let text = self.tip(i);
            let width = text.chars().count() as f32 * 6.4 + 18.0;
            let x = ((button.left + button.right - width) / 2.0).clamp(4.0, WIDTH - width - 4.0);
            let at = r(x, button.bottom + 7.0, width, 20.0);
            painter.fill(at, 6.0 * s, 0x2A2A2A, 1.0)?;
            painter.text(&text, at, &painter.font(10.5 * s, false)?, true, 0xFFFFFF, 1.0)?;
        }
        if self.asking {
            painter.fill(r(0.0, 40.0, WIDTH, HEIGHT - 40.0), 0.0, 0x000000, 0.7)?;
            painter.fill(r(90.0, 176.0, 380.0, 172.0), 16.0 * s, 0x161616, 1.0)?;
            painter.text("Save your edit", r(90.0, 190.0, 380.0, 26.0), &painter.font(16.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
            painter.text("Replacing sends the original to the Recycle Bin", r(90.0, 218.0, 380.0, 20.0), &painter.font(11.5 * s, false)?, true, 0xFFFFFF, 0.55)?;
            let [new, over, cancel] = answers().map(|a| r(a.left, a.top, a.right - a.left, a.bottom - a.top));
            painter.fill(new, 19.0 * s, 0xFFFFFF, 1.0)?;
            painter.text("Save as new", new, &body, true, 0x000000, 1.0)?;
            painter.fill(over, 19.0 * s, 0xFFFFFF, 0.13)?;
            painter.text("Replace original", over, &body, true, 0xFFFFFF, 1.0)?;
            painter.text("Cancel", cancel, &body, true, 0xFFFFFF, 0.6)?;
        }
        painter.end()?;
        unsafe {
            let _ = BitBlt(dc, 0, 0, width, height, Some(dib.dc), 0, 0, SRCCOPY);
        }
        Ok(())
    }
}

/// Copies the chosen part into a new file without encoding it again, so it
/// takes a moment and loses nothing. Starts on the nearest second.
/// Which of a file's streams is which.
#[derive(Clone, Copy, Default)]
pub struct Streams {
    pub video: Option<u32>,
    pub mix: Option<u32>,
    pub pc: Option<u32>,
    pub mic: Option<u32>,
}

impl Streams {
    pub fn of(reader: &IMFSourceReader) -> Streams {
        let mut found = Streams::default();
        for index in 0..6u32 {
            let Ok(kind) = (unsafe { reader.GetNativeMediaType(index, 0) }) else { break };
            if unsafe { kind.GetGUID(&MF_MT_MAJOR_TYPE) }.is_ok_and(|k| k == MFMediaType_Video) {
                found.video = Some(index);
                continue;
            }
            match unsafe { kind.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND) } {
                Ok(crate::record::PC_ONLY) => found.pc = Some(index),
                Ok(crate::record::MIC_ONLY) => found.mic = Some(index),
                _ => found.mix = Some(index),
            }
        }
        found
    }

    /// The sound to play or keep for one of `choices`; `None` means the mix,
    /// or whatever single track there is.
    pub fn heard(&self, only: Option<u32>) -> Option<u32> {
        match only {
            Some(0) => None,
            Some(2) => self.pc,
            Some(3) => self.mic,
            _ => self.mix.or(self.pc).or(self.mic),
        }
    }

    fn sounds(&self) -> usize {
        [self.mix, self.pc, self.mic].iter().flatten().count()
    }
}

/// `sound` as in `choices`.
pub fn cut(source: &str, target: &str, from: i64, to: i64, sound: Option<u32>) -> Result<()> {
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(source), None)?;
        // All the picture is written before any sound. Without this the writer
        // would wait for the sound and never carry on.
        let mut options = None;
        MFCreateAttributes(&mut options, 1)?;
        let options = options.ok_or(E_FAIL)?;
        options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(target), None, &options)?;
        // The picture, then the sound wanted: all of it, one track, or none.
        let found = Streams::of(&reader);
        let wanted = match sound {
            None => vec![found.video, found.mix, found.pc, found.mic],
            Some(_) => vec![found.video, found.heard(sound)],
        };
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        let mut streams = Vec::new();
        for index in wanted.into_iter().flatten() {
            let kind = reader.GetNativeMediaType(index, 0)?;
            reader.SetStreamSelection(index, true)?;
            let out = writer.AddStream(&kind)?;
            writer.SetInputMediaType(out, &kind, None)?;
            streams.push((index, out));
        }
        reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &PROPVARIANT::from(from))?;
        writer.BeginWriting()?;
        // The next sample of each stream, written in order of time so that
        // neither runs far ahead and piles up in memory.
        let next = |index: u32| -> Result<Option<(i64, IMFSample)>> {
            loop {
                let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                reader.ReadSample(index, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
                if time >= to || flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                if let Some(sample) = sample {
                    return Ok(Some((time, sample)));
                }
            }
        };
        let mut waiting = Vec::new();
        for &(index, _) in &streams {
            waiting.push(next(index)?);
        }
        // The picture comes first and sets where the clip begins.
        let start = waiting.first().and_then(|w| w.as_ref()).map_or(from, |w| w.0);
        while let Some(i) = (0..waiting.len()).filter(|&i| waiting[i].is_some()).min_by_key(|&i| waiting[i].as_ref().map(|w| w.0)) {
            let (index, out) = streams[i];
            let Some((time, sample)) = waiting[i].take() else { break };
            if time >= start {
                sample.SetSampleTime(time - start)?;
                if let Ok(decode) = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                    sample.SetUINT64(&MFSampleExtension_DecodeTimestamp, (decode as i64 - start).max(0) as u64)?;
                }
                writer.WriteSample(out, &sample)?;
            }
            waiting[i] = next(index)?;
        }
        writer.Finalize()
    }
}

/// Saves the chosen part under Clips. The rest is let go.
/// A free name next to `path` for the edit, until it takes the original's.
fn beside(path: &str) -> String {
    let stem = path.strip_suffix(".mp4").unwrap_or(path);
    (1..)
        .map(|n| if n == 1 { format!("{stem} (edited).mp4") } else { format!("{stem} (edited {n}).mp4") })
        .find(|p| !std::path::Path::new(p).exists())
        .unwrap_or_default()
}

/// The edit takes the original's place. The new file is written whole before
/// the original goes anywhere, and the original goes to the Recycle Bin.
fn replace(window: HWND, path: &str, from: i64, to: i64, sound: Option<u32>) {
    let edited = beside(path);
    if let Err(error) = cut(path, &edited, from, to, sound) {
        crate::log(&format!("trimming: {}", error.message()));
        let _ = std::fs::remove_file(&edited);
        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.note = "That part could not be saved";
            }
        });
        redraw(window);
        return;
    }
    // Lets go of the file.
    if let Some(state) = STATE.with(|cell| cell.borrow_mut().take()) {
        let Trim { player, reader, .. } = state;
        if let Some(player) = player {
            let _ = unsafe { player.Shutdown() };
        }
        drop(reader);
    }
    // The player takes a moment to let go.
    let asked = Instant::now();
    let held = || std::os::windows::fs::OpenOptionsExt::share_mode(std::fs::OpenOptions::new().read(true), 0).open(path).is_err();
    while held() && asked.elapsed().as_secs() < 3 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let gone = !held() && crate::app::recycle(window, &[path.to_string()]);
    let _ = unsafe { ShowWindow(window, SW_HIDE) };
    // The edit is kept whatever happens to the original.
    let (title, detail) = if !gone {
        ("Saved as new", "The original could not be replaced")
    } else if std::fs::rename(&edited, path).is_err() {
        ("Saved beside it", "The original is in the Recycle Bin")
    } else {
        ("Saved over the original", "The old one is in the Recycle Bin")
    };
    if let Ok(notice) = crate::hud::notice(title, detail) {
        notice.linger(std::time::Duration::from_secs(3));
    }
    unsafe {
        let _ = DestroyWindow(window);
    }
}

fn keep(window: HWND, over: bool) {
    let Some((path, from, to, length, fresh, sound)) = STATE.with(|cell| {
        cell.borrow().as_ref().map(|s| (s.path.clone(), s.from, s.to, s.length, s.fresh, choices(s.tracks).get(s.sound).and_then(|c| c.1)))
    })
    else {
        return;
    };
    if over && !fresh {
        // The whole thing with all its sound: there is nothing to change.
        if from == 0 && to >= length && sound.is_none() {
            let _ = unsafe { DestroyWindow(window) };
            return;
        }
        replace(window, &path, from, if to >= length { i64::MAX } else { to }, sound);
        return;
    }
    // Part of a kill clip is still a kill clip.
    let kind = if path.rsplit('\\').next().is_some_and(|n| n.starts_with("Kill")) { "Kill" } else { "Clip" };
    // Part of a video stays with the videos; everything else is a clip.
    let is_video = !fresh && crate::config::load().is_ok_and(|s| path.starts_with(&format!("{}\\", s.videos.trim_end_matches('\\'))));
    let saved = crate::config::load().and_then(|settings| {
        if is_video {
            crate::record::new_path(&settings.videos, "Rec")
        } else {
            crate::record::new_path(&settings.clips(), kind)
        }
    }).and_then(|target| {
        let to = if to >= length { i64::MAX } else { to };
        let here = crate::store::begin(&target);
        cut(&path, &here, from, to, sound).inspect_err(|_| {
            let _ = std::fs::remove_file(&here);
        })?;
        Ok(crate::store::finish(&here, &target) == target)
    });
    match saved {
        Ok(arrived) => {
            let player = STATE.with(|cell| cell.borrow_mut().take().and_then(|s| s.player)); // lets go of the file
            if let Some(player) = player {
                let _ = unsafe { player.Shutdown() };
            }
            // A clip being edited stays as it was; the part is a new clip.
            if fresh {
                let _ = std::fs::remove_file(&path);
            }
            // Hidden, not closed, until the card has gone: closing ends the program.
            let _ = unsafe { ShowWindow(window, SW_HIDE) };
            let (title, detail) = if !arrived {
                ("Kept on this PC", "It moves to your folder when the drive is back")
            } else if is_video { ("Video saved", "It is under Videos in Lumen") } else { ("Clip saved", "It is under Clips in Lumen") };
            if let Ok(notice) = crate::hud::notice(title, detail) {
                notice.linger(std::time::Duration::from_secs(3));
            }
            unsafe {
                let _ = DestroyWindow(window);
            }
        }
        Err(error) => {
            crate::log(&format!("trimming: {}", error.message()));
            STATE.with(|cell| {
                if let Some(state) = cell.borrow_mut().as_mut() {
                    state.note = "That part could not be saved";
                }
            });
            redraw(window);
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
        WM_NCCALCSIZE if wparam.0 != 0 => return LRESULT(0),
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    let (mut close, mut save, mut delete) = (false, None, false);
    let handled = STATE.with(|cell| {
        let mut borrow = cell.try_borrow_mut().ok()?;
        let state = borrow.as_mut()?;
        match message {
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(window, &mut paint);
                let mut client = RECT::default();
                let _ = GetClientRect(window, &mut client);
                let _ = state.paint(dc, client.right, client.bottom);
                let _ = EndPaint(window, &paint);
            }
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_NCHITTEST => {
                let mut at = POINT { x: (lparam.0 & 0xFFFF) as i16 as i32, y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(window, &mut at);
                let title = (at.y as f32) < 40.0 * state.scale && (at.x as f32) < (WIDTH - 46.0) * state.scale;
                return Some(LRESULT(if title { HTCAPTION } else { HTCLIENT } as isize));
            }
            // While asking, only the answers can be pressed.
            WM_LBUTTONDOWN | WM_MOUSEMOVE if state.asking => {}
            WM_LBUTTONUP if state.asking => {
                let (x, y) = state.pointer(lparam);
                let hit = answers().iter().position(|a| x >= a.left && x < a.right && y >= a.top && y < a.bottom);
                if state.hit(x, y) == Some(CLOSE) {
                    close = true;
                }
                if let Some(answer) = hit {
                    state.asking = false;
                    if answer < 2 {
                        state.note = "Saving...";
                        save = Some(answer == 1);
                    }
                    redraw(window);
                }
            }
            WM_KEYDOWN if state.asking && wparam.0 == VK_ESCAPE.0 as usize => {
                state.asking = false;
                redraw(window);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = state.pointer(lparam);
                if !state.menu && y >= STRIP.1 - 8.0 && y <= STRIP.1 + STRIP.3 + 8.0 {
                    let (a, b) = ((x - state.x_of(state.from)).abs(), (x - state.x_of(state.to)).abs());
                    let was_playing = state.playing || state.starting;
                    state.halt();
                    // On a handle it trims; anywhere else it moves the playhead.
                    if a.min(b) <= 11.0 {
                        state.dragging = Some(a <= b);
                        state.move_to(x);
                    } else {
                        state.scrub = Some(was_playing);
                        state.scrub_to(x);
                    }
                    SetCapture(window);
                    redraw(window);
                }
            }
            WM_MOUSEMOVE if state.scrub.is_some() => {
                let (x, _) = state.pointer(lparam);
                state.scrub_to(x);
                redraw(window);
            }
            WM_MOUSEMOVE if state.dragging.is_some() => {
                let (x, _) = state.pointer(lparam);
                state.move_to(x);
                redraw(window);
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let now = if message == WM_MOUSEMOVE {
                    let (x, y) = state.pointer(lparam);
                    state.hit(x, y)
                } else {
                    None
                };
                if now != state.hover {
                    (state.hover, state.hovered) = (now, Instant::now());
                    if std::mem::take(&mut state.tipped) {
                        redraw(window);
                    }
                }
                // Only while it is over the window: asked for from outside, the
                // answer comes back at once, and asking again never ends.
                if message == WM_MOUSEMOVE {
                    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut track);
                }
            }
            // Something else took the mouse mid-drag, such as switching windows.
            WM_CAPTURECHANGED => (state.dragging, state.scrub) = (None, None),
            // Read the preview once the mouse has been handled, not for every move.
            WM_TIMER => {
                if !state.tipped && state.hover.is_some() && state.hovered.elapsed().as_millis() > 450 {
                    state.tipped = true;
                    redraw(window);
                }
                if state.sure.is_some_and(|at| at.elapsed().as_secs() >= 3) {
                    state.sure = None;
                    redraw(window);
                }
                if state.fast {
                    redraw(window);
                    if state.opened.elapsed().as_millis() > 220 {
                        state.fast = false;
                        SetTimer(Some(window), 1, 50, None);
                    }
                }
                if state.follow() {
                    redraw(window);
                }
                if state.stripped < 8 && state.wanted.is_none() && !state.playing {
                    let next = frame_of(&state.reader, state.length * state.stripped / 8, 160);
                    state.strip.extend(next);
                    state.stripped += 1;
                    if state.stripped == 8 {
                        SetTimer(Some(window), 1, 50, None);
                    }
                    redraw(window);
                }
                if let Some(time) = state.wanted.take() {
                    state.preview = frame_of(&state.reader, time, 960).or(state.preview.take());
                    redraw(window);
                }
            }
            WM_LBUTTONUP => {
                let (x, y) = state.pointer(lparam);
                if let Some(resume) = state.scrub.take() {
                    let _ = ReleaseCapture();
                    if resume {
                        state.play();
                    }
                } else if state.dragging.take().is_some() {
                    let _ = ReleaseCapture();
                } else {
                    let hit = state.hit(x, y);
                    if hit != Some(DELETE) {
                        state.sure = None;
                    }
                    if !matches!(hit, Some(i) if i >= SOUND) {
                        state.menu = false;
                    }
                    match hit {
                        Some(i @ 0..5) => {
                            state.halt();
                            state.to = state.length;
                            state.from = if i < state.presets() { state.length - LENGTHS[i].1 * SECOND } else { 0 };
                            state.wanted = Some(state.from);
                            state.note = "";
                        }
                        Some(5) => state.play(),
                        Some(6) => {
                            state.halt();
                            // A new clip is not saved yet: there is nothing to replace.
                            if !state.fresh && state.mode == config::ASK {
                                state.asking = true;
                            } else {
                                state.note = "Saving...";
                                save = Some(state.mode == config::REPLACE);
                            }
                        }
                        Some(CLOSE) => close = true,
                        Some(DELETE) if state.sure.is_some() => delete = true,
                        Some(DELETE) => state.sure = Some(Instant::now()),
                        Some(SOUND) => {
                            state.halt(); // the video would cover the list
                            state.menu = !state.menu;
                            if state.menu {
                                (state.opened, state.fast) = (Instant::now(), true);
                                SetTimer(Some(window), 1, 15, None);
                            }
                        }
                        Some(i) if i > SOUND => {
                            state.menu = false;
                            state.sound = i - SOUND - 1;
                            state.note = "";
                            // The player is set up again to match.
                            if let Some(player) = state.player.take() {
                                let _ = player.Shutdown();
                            }
                        }
                        _ => {}
                    }
                }
                redraw(window);
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => close = true,
            WM_CLOSE => close = true, // Alt+F4 and the taskbar
            _ => return None,
        }
        Some(LRESULT(0))
    });
    if let Some(over) = save {
        let _ = UpdateWindow(window);
        keep(window, over);
    }
    // Deleting takes the whole file, so nothing is kept first.
    if delete {
        if let Some(state) = STATE.with(|cell| cell.borrow_mut().take()) {
            let Trim { path, video, player, reader, .. } = state;
            if let Some(player) = player {
                let _ = player.Shutdown();
            }
            drop(reader);
            let _ = ShowWindow(window, SW_HIDE);
            let what = if video { "Video" } else { "Clip" };
            let (title, detail) = if crate::app::recycle(window, &[path]) {
                (format!("{what} deleted"), "It is in the Recycle Bin")
            } else {
                (format!("{what} not deleted"), "Another program may be using it")
            };
            if let Ok(notice) = crate::hud::notice(&title, detail) {
                notice.linger(std::time::Duration::from_secs(3));
            }
        }
        let _ = DestroyWindow(window);
    }
    if close {
        // Closed without saving: a new clip is kept whole.
        if let Some(state) = STATE.with(|cell| cell.borrow_mut().take()) {
            let Trim { path, fresh, player, reader, .. } = state;
            if let Some(player) = player {
                let _ = player.Shutdown();
            }
            drop(reader); // or the file cannot be moved
            if fresh {
                let _ = ShowWindow(window, SW_HIDE);
                match keep_whole(&path) {
                    Ok(_) => {
                        if let Ok(notice) = crate::hud::notice("Clip saved", "The whole clip is under Clips") {
                            notice.linger(std::time::Duration::from_secs(3));
                        }
                    }
                    Err(error) => crate::log(&format!("keeping a clip: {}", error.message())),
                }
            }
        }
        let _ = DestroyWindow(window);
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

/// Clicks on the playing video stop it, like clicks on the preview.
unsafe extern "system" fn video_procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_LBUTTONUP {
        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.halt();
            }
        });
        if let Ok(parent) = GetParent(window) {
            redraw(parent);
        }
        return LRESULT(0);
    }
    DefWindowProcW(window, message, wparam, lparam)
}

/// Waits while the clipper is still writing the file, with a window in its
/// place if `shown`. False if it never came.
fn wait_for(path: &str, shown: bool) -> Result<bool> {
    let file = std::path::Path::new(path);
    let part = format!("{path}.part.mp4");
    let started = Instant::now();
    let done = || file.exists() || !std::path::Path::new(&part).exists() || started.elapsed().as_secs() >= 30;
    if !done() {
        if shown {
            crate::hud::waiting(WIDTH, HEIGHT, done)?;
        } else {
            while !done() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Ok(file.exists())
}

/// Shows the window without taking the keyboard away from a game.
pub fn show(path: &str) -> Result<()> {
    let fresh = crate::clip::pending().is_ok_and(|folder| path.starts_with(&folder));
    unsafe {
        let is_video = !fresh && crate::config::load().is_ok_and(|s| path.starts_with(&format!("{}\\", s.videos.trim_end_matches('\\'))));
        // One clip window at a time. Another new clip goes straight to Clips.
        let _only = CreateMutexW(None, false, if is_video { w!("LumenVideoEdit") } else { OPEN })?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if fresh {
                wait_for(path, false)?;
                keep_whole(path)?;
                if let Ok(notice) = crate::hud::notice("Clip saved", "It is under Clips in Lumen") {
                    notice.linger(std::time::Duration::from_secs(3));
                }
            }
            return Ok(());
        }
        if fresh && !wait_for(path, true)? {
            return Ok(());
        }
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let reader = open(path)?;
        let length = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)?;
        let length = u64::try_from(&length)? as i64;
        let tracks = Streams::of(&reader).sounds();
        let scale = GetDpiForSystem() as f32 / 96.0;
        let mut state = Trim {
            path: path.to_string(),
            reader,
            length,
            from: 0,
            to: length,
            preview: None,
            strip: Vec::new(),
            stripped: 0,
            dragging: None,
            wanted: None,
            note: "",
            tracks,
            sound: choices(tracks).len().saturating_sub(1), // everything
            menu: false,
            video: is_video,
            opened: Instant::now(),
            fast: false,
            sure: None,
            hover: None,
            hovered: Instant::now(),
            tipped: false,
            painter: Painter::new(true)?,
            scale,
            fresh,
            player: None,
            screen: HWND::default(),
            starting: false,
            playing: false,
            since: std::time::Instant::now(),
            head: 0,
            scrub: None,
            mode: crate::config::load().map_or(config::ASK, |s| s.edit_save),
            asking: false,
        };
        let usual = crate::config::load().map_or(30, |s| s.clip_seconds as i64) * SECOND;
        if fresh {
            state.from = (length - usual).max(0);
        }
        // A new clip shows the moment the key was pressed, not the oldest one.
        state.preview = frame_of(&state.reader, if fresh { (length - SECOND / 2).max(0) } else { state.from }, 960);
        STATE.with(|cell| *cell.borrow_mut() = Some(state));

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenClip"),
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as *const u16))?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);
        let (width, height) = ((WIDTH * scale) as i32, (HEIGHT * scale) as i32);
        // A clip window floats over the game; a video editor is an ordinary window.
        let (above, name) = if is_video { (WINDOW_EX_STYLE(0), w!("Lumen video")) } else { (WS_EX_TOPMOST, w!("Lumen clip")) };
        let window = CreateWindowExW(
            above, class.lpszClassName, name, WS_CAPTION | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2, (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width, height, None, None, Some(instance), None,
        )?;
        for (attribute, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1), (DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0)] {
            let _ = DwmSetWindowAttribute(window, attribute, (&value as *const i32).cast(), 4);
        }
        crate::draw::set_icons(window);
        let video = WNDCLASSW {
            lpfnWndProc: Some(video_procedure),
            hInstance: instance,
            lpszClassName: w!("LumenClipVideo"),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&video);
        let px = |v: f32| (v * scale) as i32;
        let screen = CreateWindowExW(
            WINDOW_EX_STYLE(0), video.lpszClassName, None, WS_CHILD, px(VIEW.0), px(VIEW.1), px(VIEW.2), px(VIEW.3),
            Some(window), None, Some(instance), None,
        )?;
        STATE.with(|cell| {
            if let Some(state) = cell.borrow_mut().as_mut() {
                state.screen = screen;
            }
        });
        DwmExtendFrameIntoClientArea(window, &windows::Win32::UI::Controls::MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;
        SetWindowPos(window, None, 0, 0, width, height, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)?;
        SetTimer(Some(window), 1, 15, None);
        let _ = ShowWindow(window, if is_video { SW_SHOW } else { SW_SHOWNOACTIVATE });
        if is_video {
            let _ = SetForegroundWindow(window);
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
        // Media objects left for the thread's exit would hang the process.
        STATE.with(|cell| *cell.borrow_mut() = None);
        Ok(())
    }
}

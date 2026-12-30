//! Always-on clipping: the last little while of the screen and sound is kept in
//! memory, and the save key writes it out as a video.
//!
//! The picture is held as short, separately finished MP4 pieces in memory, so
//! saving only has to join them; nothing is encoded twice and nothing touches
//! the disk until then. Sound is kept as plain samples and encoded on saving.
use crate::gpu::Source;
use crate::image::Shot;
use crate::record::{new_path, Video};
use crate::sound::Sound;
use crate::{config, gpu, hud, kills, log};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{BOOL, w, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, MonitorFromWindow, HMONITOR, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, MapVirtualKeyW, MAPVK_VK_TO_VSC_EX, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RID_INPUT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const LENGTHS: [u32; 6] = [5, 15, 30, 60, 120, 180];
pub const LABELS: [&str; 6] = ["5s", "15s", "30s", "1m", "2m", "3m"];
const KEEP: i64 = 180 * 10_000_000; // the longest a clip can be
// Windows leaves a few handles behind for every piece it writes, so pieces are not short.
// Each piece gets a new hardware encoder, and the graphics driver keeps a few
// handles from every one, so there are no more pieces than needed.
const PIECE: i64 = 300_000_000; // 30 s in 100 ns units
const STOP: PCWSTR = w!("LumenClipStop");
const RUNNING: PCWSTR = w!("LumenClipper");

static WANTED: AtomicBool = AtomicBool::new(false);
/// Set by the listener when "Lumen, clip that" is heard.
const SAID: PCWSTR = w!("LumenClipSaid");
static KEYS: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new()); // key code, modifiers

const KILL: i64 = 30 * 10_000_000; // a kill clip is always this long

/// What the chosen key is called, as printed on the keyboard.
pub fn key_name(vk: u32, mods: u32) -> String {
    let mut name = [0u16; 64];
    let length = unsafe {
        let code = MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX);
        // Insert, the arrows and the like are "extended" keys.
        let extended = (0x21..=0x2E).contains(&vk) || code > 0xFF;
        GetKeyNameTextW((((code & 0xFF) << 16) | (u32::from(extended) << 24)) as i32, &mut name)
    };
    let key = if length > 0 { String::from_utf16_lossy(&name[..length as usize]) } else { format!("Key {vk}") };
    modifier_names(mods) + &key
}

pub fn modifier_names(mods: u32) -> String {
    [(1, "Ctrl+"), (2, "Alt+"), (4, "Shift+")].iter().filter(|m| mods & m.0 != 0).map(|m| m.1).collect()
}

/// Ctrl, Alt and Shift as they are held now.
pub fn held_modifiers() -> u32 {
    let down = |key: i32| unsafe { GetAsyncKeyState(key) < 0 };
    u32::from(down(VK_CONTROL.0 as i32)) | u32::from(down(VK_MENU.0 as i32)) << 1 | u32::from(down(VK_SHIFT.0 as i32)) << 2
}

fn listen_for(keys: &[(u32, u32)]) {
    if let Ok(mut held) = KEYS.lock() {
        *held = keys.to_vec();
    }
}

/// True while a clipper is running.
pub fn is_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, RUNNING).map(|m| CloseHandle(m)).is_ok() }
}

/// Turns clipping off for good, until it is switched on again.
pub fn turn_off() {
    if let Ok(mut settings) = config::load() {
        settings.clip = false;
        let _ = settings.save();
    }
    stop();
}

/// Asks a running clipper to stop, and waits a moment for it to.
pub fn stop() {
    unsafe {
        let Ok(stop) = OpenEventW(EVENT_MODIFY_STATE, false, STOP) else { return };
        let _ = SetEvent(stop);
        let _ = CloseHandle(stop);
        for _ in 0..50 {
            match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, RUNNING) {
                Ok(still) => {
                    let _ = CloseHandle(still);
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => break,
            }
        }
    }
}

pub fn words_file() -> Result<std::path::PathBuf> {
    let path = config::data_folder()?.join("words.txt");
    if !path.exists() {
        let _ = std::fs::create_dir_all(config::data_folder()?);
        let _ = std::fs::write(&path, crate::kills::YOURS);
    }
    Ok(path)
}

/// Four seconds of picture, as a finished MP4 of exactly its own size.
struct Piece {
    video: Arc<Held>,
    sound: Arc<Held>,
    finishing: Option<JoinHandle<Result<()>>>,
    start: i64,
    end: i64,
}

impl Piece {
    /// Lets its thread finish writing the files. `wait` waits for that.
    fn collect(&mut self, wait: bool) {
        if !self.finishing.as_ref().is_some_and(|f| wait || f.is_finished()) {
            return;
        }
        if let Some(Ok(Err(error))) = self.finishing.take().map(JoinHandle::join) {
            log(&format!("clip piece: {}", error.message()));
        }
    }
}

/// A file of the last few minutes, removed once nothing needs it.
struct Held(PathBuf);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The files for one piece: its video and its sound.
fn files() -> Result<(Held, Held)> {
    static MADE: AtomicU32 = AtomicU32::new(0);
    let folder = buffer()?;
    std::fs::create_dir_all(&folder).map_err(|_| windows::core::Error::from(E_FAIL))?;
    let n = MADE.fetch_add(1, Ordering::Relaxed);
    Ok((Held(folder.join(format!("{n}.mp4"))), Held(folder.join(format!("{n}.pcm")))))
}

/// Where the pieces wait: beside the settings, so it is never synced.
fn buffer() -> Result<PathBuf> {
    Ok(config::data_folder()?.join("buffer"))
}

/// Removes what a clipper that did not end cleanly left behind.
pub fn empty_buffer() {
    if let Ok(folder) = buffer() {
        let _ = std::fs::remove_dir_all(folder);
    }
}

/// For each sound: when, then the two lengths and the samples.
fn write_sound(path: &Path, sounds: &[Heard]) -> Result<()> {
    let mut out = Vec::new();
    for (time, first, second) in sounds {
        out.extend(time.to_le_bytes());
        out.extend((first.len() as u32).to_le_bytes());
        out.extend((second.len() as u32).to_le_bytes());
        out.extend(first.iter().chain(second).flat_map(|s| s.to_le_bytes()));
    }
    std::fs::write(path, out).map_err(|_| windows::core::Error::from(E_FAIL))
}

fn read_sound(path: &Path, into: &mut Vec<Heard>) {
    let Ok(bytes) = std::fs::read(path) else { return };
    let mut rest = bytes.as_slice();
    while let Some((head, tail)) = rest.split_first_chunk::<16>() {
        let time = i64::from_le_bytes(head[..8].try_into().unwrap_or_default());
        let length = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap_or_default()) as usize * 2;
        let (first, second) = (length(8), length(12));
        if tail.len() < first + second {
            break;
        }
        let samples = |b: &[u8]| b.chunks_exact(2).map(|p| i16::from_le_bytes([p[0], p[1]])).collect();
        into.push((time, samples(&tail[..first]), samples(&tail[first..first + second])));
        rest = &tail[first + second..];
    }
}

/// Media Foundation objects may be used from any thread here (all are in the
/// multithreaded apartment), which Rust cannot know.
struct Move<T>(T);
unsafe impl<T> Send for Move<T> {}

pub fn run() -> Result<()> {
    unsafe {
        let running = CreateMutexW(None, false, RUNNING)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(running);
            return Ok(());
        }
        let stop = CreateEventW(None, true, false, STOP)?;
        let _ = ResetEvent(stop);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        // Clips whose window never got an answer (a restart, say) are kept.
        if !crate::trim::is_open() {
            if let Ok(folder) = pending() {
                sweep(std::path::Path::new(&folder));
            }
        }

        empty_buffer();

        // Raw input hears the key even while a game has the keyboard.
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenClipKeys"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0), class.lpszClassName, w!("Lumen clipper"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None,
        )?;
        let keyboard = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: window };
        RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32)?;

        // The logo alone says clipping is on; no words.
        crate::badge::show(true);
        let mut failures = 0;
        while WaitForSingleObject(stop, 0) != WAIT_OBJECT_0 {
            match session(stop) {
                Ok(()) => failures = 0,
                // A screen that went to sleep or a driver restart: start again shortly.
                Err(error) => {
                    failures += 1;
                    log(&format!("clipping: {}", error.message()));
                    if failures == 3 {
                        let _ = hud::notice("Clipping is having trouble", "It will keep trying").map(|n| n.linger(Duration::from_secs(4)));
                    }
                    WaitForSingleObject(stop, 3000.min(1000 * failures));
                }
            }
        }
        let _ = CloseHandle(stop);
        let _ = CloseHandle(running);
        Ok(())
    }
}

/// Held while the screen is really being recorded, so the logos can show it.
struct Writing(HANDLE);

impl Drop for Writing {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// True while clipping is running and keeping the screen.
pub fn writing() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, w!("LumenClipWriting")).map(|m| CloseHandle(m)).is_ok() }
}

struct Said(HANDLE);

impl Drop for Said {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Held while a clip is being written.
const SAVING: PCWSTR = w!("LumenClipSaving");

pub fn saving() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, SAVING).map(|m| CloseHandle(m)).is_ok() }
}

/// Where the clip saved last ended up, which may not be the clips folder while
/// its drive is away.
pub fn last_saved() -> Option<std::path::PathBuf> {
    let text = std::fs::read_to_string(config::data_folder().ok()?.join("last-clip.txt")).ok()?;
    Some(text.trim().into()).filter(|p: &std::path::PathBuf| p.is_file())
}

/// Asks the running clipper to save, as said out loud. False if none is running.
pub fn say() -> bool {
    unsafe {
        let Ok(said) = OpenEventW(EVENT_MODIFY_STATE, false, SAID) else { return false };
        let done = SetEvent(said).is_ok();
        let _ = CloseHandle(said);
        done
    }
}

/// Saves a clip as the clip key does.
pub fn save_now() {
    WANTED.store(true, Ordering::Relaxed);
}

/// The screen with the window in front, and its rectangle.
fn front_screen() -> (HMONITOR, RECT) {
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        (monitor, info.rcMonitor)
    }
}

pub struct Screen {
    handle: HMONITOR,
    pub name: String, // Windows' name for it, such as \\.\DISPLAY1
    pub area: RECT,
    pub main: bool,
}

/// The screens, left to right.
pub fn screens() -> Vec<Screen> {
    unsafe extern "system" fn each(handle: HMONITOR, _: HDC, _: *mut RECT, to: LPARAM) -> BOOL {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(handle, &mut info.monitorInfo).as_bool() {
            let name = String::from_utf16_lossy(&info.szDevice);
            (*(to.0 as *mut Vec<Screen>)).push(Screen {
                handle,
                name: name.trim_end_matches('\0').to_string(),
                area: info.monitorInfo.rcMonitor,
                main: info.monitorInfo.dwFlags & 1 != 0,
            });
        }
        true.into()
    }
    let mut all: Vec<Screen> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut all as *mut _ as isize));
    }
    all.sort_by_key(|s| (s.area.left, s.area.top));
    all
}

/// The screen clipping is held to, if one is chosen and it is plugged in.
fn held(name: &str) -> Option<Screen> {
    screens().into_iter().find(|s| s.name == name)
}

/// The largest screen's size, or less if the settings ask: every picture is
/// fitted into this, so moving to another window never changes the video.
fn canvas(limit: u32, only: &str) -> (u32, u32) {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, to: LPARAM) -> BOOL {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let best = &mut *(to.0 as *mut (i32, i32));
            let area = info.rcMonitor;
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            if w * h > best.0 * best.1 {
                *best = (w, h);
            }
        }
        true.into()
    }
    let mut best = (0i32, 0i32);
    match held(only) {
        Some(screen) => best = (screen.area.right - screen.area.left, screen.area.bottom - screen.area.top),
        None => unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut best as *mut _ as isize));
        },
    }
    let (w, h) = if best.0 == 0 { (1920, 1080) } else { best };
    config::fit(((w.min(4096) & !1) as u32, (h.min(2304) & !1) as u32), limit)
}

/// The window being used. A full screen one is recorded as its screen, which
/// games handle best. `None` for the desktop, the taskbar and Lumen itself.
fn focused() -> Option<Source> {
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        let mut class = [0u16; 64];
        let length = GetClassNameW(window, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..length]);
        if ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd", "XamlExplorerHostIslandWindow"].contains(&class.as_str()) {
            return None;
        }
        let (program, full) = front_program();
        if program == "lumen.exe" {
            return None;
        }
        let mut area = RECT::default();
        let _ = GetWindowRect(window, &mut area);
        if full {
            Some(Source::Screen(front_screen().0))
        } else if area.right - area.left < 300 || area.bottom - area.top < 200 {
            None
        } else {
            Some(Source::Window(window))
        }
    }
}

/// The program that owns the window in front, lower case, without its folder.
pub(crate) fn front_program() -> (String, bool) {
    unsafe {
        let window = GetForegroundWindow();
        let mut id = 0;
        GetWindowThreadProcessId(window, Some(&mut id));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return (String::new(), false) };
        let mut name = [0u16; 600];
        let mut length = name.len() as u32;
        let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut length).is_ok();
        let _ = CloseHandle(process);
        let path = if found { String::from_utf16_lossy(&name[..length as usize]) } else { String::new() };
        // Whether it covers its whole screen, as games do.
        let (_, screen) = front_screen();
        let mut area = RECT::default();
        let _ = GetWindowRect(window, &mut area);
        let full = area.left <= screen.left && area.top <= screen.top && area.right >= screen.right && area.bottom >= screen.bottom;
        (path.rsplit('\\').next().unwrap_or_default().to_lowercase(), full)
    }
}

/// Set when you save a clip yourself in a game, to learn from what was on screen.
static SAVED: AtomicBool = AtomicBool::new(false);

/// Reads pictures on its own thread and reports when a new kill is announced.
fn reader(kills: std::sync::mpsc::Sender<()>) -> SyncSender<(Shot, String)> {
    let (send, pictures): (SyncSender<(Shot, String)>, Receiver<(Shot, String)>) = sync_channel(1);
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        // What was on screen last time, so a message that stays is counted once.
        let mut before: Vec<String> = Vec::new();
        let (mut list, mut read) = (kills::list(), kills::stamp());
        // The last few seconds' text, held in memory only, for learning.
        let mut recent: VecDeque<(Instant, String)> = VecDeque::new();
        let mut game = String::new();
        loop {
            let picture = match pictures.recv_timeout(Duration::from_millis(300)) {
                Ok(picture) => Some(picture),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if SAVED.swap(false, Ordering::Relaxed) {
                let screens: Vec<&str> = recent.iter().filter(|r| r.0.elapsed() < Duration::from_secs(20)).map(|r| r.1.as_str()).collect();
                let sure = kills::learn(&game, list.candidates(&screens, &game));
                recent.clear();
                if let Some(phrase) = sure.first() {
                    log(&format!("learned kill words: {sure:?}"));
                    let about = format!("\"{}\" now saves a clip. Change it under Kill words.", phrase.trim_start_matches('^'));
                    if let Ok(notice) = crate::hud::notice("Lumen learned a kill message", &about) {
                        notice.linger(Duration::from_secs(6));
                    }
                }
            }
            let Some((picture, program)) = picture else { continue };
            game = program;
            // Words added or downloaded while clipping count straight away.
            let stamp = kills::stamp();
            if stamp != read {
                (list, read) = (kills::list(), stamp);
            }
            let (text, lettering) = kills::read(&picture);
            let now = list.kills(&text, &lettering, &game);
            if let Some(phrase) = now.iter().find(|p| !before.contains(p)) {
                log(&format!("kill read on screen: {phrase}"));
                let _ = kills.send(());
            }
            before = now;
            recent.push_back((Instant::now(), text));
            if recent.len() > 14 {
                recent.pop_front();
            }
        }
    });
    send
}

/// Keeps clipping until told to stop or something changes that needs a fresh
/// start (another screen, new settings).
fn session(stop: HANDLE) -> Result<()> {
    let mut settings = config::load()?;
    listen_for(&settings.clip_keys);
    let pinned = held(&settings.clip_screen);
    let monitor = pinned.as_ref().map_or_else(|| front_screen().0, |s| s.handle);
    let (width, height) = canvas(settings.clip_size, &settings.clip_screen);
    let fps = settings.fps;

    let (mut current, mut current_sound) = files()?;
    // The same codec and quality as recordings, from the General settings.
    let (mbps, hevc) = (settings.mbps, settings.hevc);
    let mut card = gpu::Gpu::new(monitor, &current.0.to_string_lossy(), width, height, fps, mbps, hevc, false)?;
    let mut current_start = 0i64;
    let mut watching = Source::Screen(monitor);
    // What the focus has been followed to, noted with each clip so a wrong
    // screen can be traced.
    let mut followed: VecDeque<(Instant, String)> = VecDeque::new();
    let mut candidate = focused();
    if let Some(source) = candidate.filter(|_| pinned.is_none()) {
        if card.watch(source).is_ok() {
            watching = source;
        }
    }
    let mut aimed = Instant::now(); // when focus was last looked at
    let mut pieces: VecDeque<Piece> = VecDeque::new();
    let mut sounds: VecDeque<Heard> = VecDeque::new();
    let heard = settings.sound; // a change of this begins a new session
    let mic = settings.mic.clone();
    let open_sound = move |gain| Sound::open(heard & 1 != 0, heard & 2 != 0, &mic).map(|mut sound| {
        sound.gain = gain;
        sound
    });
    let mut sound = open_sound(settings.mic_volume);
    let said = Said(unsafe { CreateEventW(None, false, false, SAID)? });
    let started = Instant::now();
    if let Some(sound) = sound.as_mut() {
        sound.begin();
    }

    let (mut games, mut games_read) = (kills::list(), kills::stamp());
    let (kill_sender, kills) = channel();
    let pictures = settings.auto_kill.then(|| reader(kill_sender));
    let any_game = std::env::var_os("LUMEN_ANY_GAME").is_some(); // for tests

    let mut next: Option<Receiver<Move<Result<(Video, Held, Held)>>>> = None;
    let mut due = Duration::ZERO;
    let mut checked = Instant::now();
    let mut looked = Instant::now();
    let mut kill_save: Option<(Instant, Instant)> = None; // when to save, and the first kill
    let mut stamp = settings_stamp();
    let mut previous = 0i64;
    let mut quiet_until = Instant::now(); // no new kill clips before this
    WANTED.store(false, Ordering::Relaxed);
    unsafe {
        let _ = ResetEvent(said.0);
    }

    let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? };
    let mut writing = None; // set once pictures are going in
    let result = loop {
        let mut message = MSG::default();
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            if WaitForSingleObject(stop, 0) == WAIT_OBJECT_0 {
                break Ok(());
            }
        }
        let now = (started.elapsed().as_nanos() / 100) as i64;
        // The PC slept (or froze): begin again rather than fill hours of nothing.
        if now - previous > 50_000_000 {
            break Ok(());
        }
        previous = now;
        // Follow the focused window, once it has stayed focused for a moment.
        if pinned.is_none() && aimed.elapsed() >= Duration::from_millis(400) {
            aimed = Instant::now();
            let now_focused = focused();
            let gone = matches!(watching, Source::Window(w) if unsafe { !IsWindow(Some(w)).as_bool() || IsIconic(w).as_bool() });
            let next_source = match now_focused {
                Some(source) if now_focused == candidate => Some(source),
                None if gone => Some(Source::Screen(front_screen().0)),
                _ => None,
            };
            candidate = now_focused;
            if let Some(source) = next_source.filter(|s| *s != watching) {
                // Some windows refuse to be captured: take their screen instead.
                match card.watch(source).or_else(|_| card.watch(Source::Screen(front_screen().0))) {
                    Ok(()) => {
                        watching = source;
                        let what = if matches!(source, Source::Screen(_)) { "screen of" } else { "window of" };
                        followed.push_back((Instant::now(), format!("{what} {} at {:?}", front_program().0, front_screen().1.left)));
                        if followed.len() > 6 {
                            followed.pop_front();
                        }
                    }
                    Err(error) => break Err(error),
                }
            }
        }
        if let Err(error) = card.picture(now - current_start, 10_000_000 / fps as i64) {
            break Err(error);
        }
        if writing.is_none() {
            writing = unsafe { CreateMutexW(None, false, w!("LumenClipWriting")).ok().map(Writing) };
        }
        if let Some(sound) = sound.as_mut().filter(|s| s.working()) {
            if let Some((pc, mic, time, _)) = sound.apart(now - 1_500_000) {
                // The two stay apart only if both are being listened to.
                sounds.push_back(match heard {
                    3 => (time, pc, mic),
                    2 => (time, mic, Vec::new()),
                    _ => (time, pc, Vec::new()),
                });
            }
        }

        // A kill: wait a few seconds so the clip has the moment after it too.
        if kills.try_recv().is_ok() && Instant::now() >= quiet_until {
            let first = kill_save.map_or_else(Instant::now, |k| k.1);
            let when = (Instant::now() + Duration::from_secs(4)).min(first + Duration::from_secs(12));
            kill_save = Some((when, first));
        }
        let by_kill = kill_save.is_some_and(|k| Instant::now() >= k.0);
        let by_key = WANTED.swap(false, Ordering::Relaxed);
        let by_voice = unsafe { WaitForSingleObject(said.0, 0) == WAIT_OBJECT_0 };

        // Start preparing the next piece before it is needed.
        if next.is_none() && (now - current_start >= PIECE * 3 / 4 || by_key || by_voice || by_kill) {
            let (send, receive) = channel();
            let manager = Move(card.manager());
            std::thread::spawn(move || {
                let manager = manager;
                let made = files().and_then(|(file, sound)| {
                    let (video, _) = Video::create(&file.0.to_string_lossy(), width, height, fps, mbps, hevc, false, Some(&manager.0))?;
                    Ok((video, file, sound))
                });
                let _ = send.send(Move(made));
            });
            next = Some(receive);
        }
        let mut rotate = now - current_start >= PIECE;
        let saving = by_key || by_voice || by_kill;
        if (by_key || by_voice) && !by_kill && games.is_game(&front_program().0) {
            SAVED.store(true, Ordering::Relaxed);
        }
        if rotate || saving {
            let ready = next.as_ref().and_then(|n| {
                if saving { n.recv_timeout(Duration::from_secs(2)).ok() } else { n.try_recv().ok() }
            });
            if let Some(Move(made)) = ready {
                next = None;
                let (video, file, heard_file) = match made {
                    Ok(made) => made,
                    Err(error) => break Err(error),
                };
                let done = Arc::new(std::mem::replace(&mut current, file));
                let done_sound = Arc::new(std::mem::replace(&mut current_sound, heard_file));
                // What was heard during this piece goes to disk beside it.
                let split = sounds.iter().position(|s| s.0 >= now).unwrap_or(sounds.len());
                let taken: Vec<Heard> = sounds.drain(..split).collect();
                let old = Move(card.swap(video));
                let path = done_sound.0.clone();
                let finishing = std::thread::spawn(move || {
                    let old = old;
                    old.0.finish()?;
                    write_sound(&path, &taken)
                });
                pieces.push_back(Piece { video: done, sound: done_sound, finishing: Some(finishing), start: current_start, end: now });
                current_start = now;
                rotate = false;
            }
        }
        let _ = rotate;
        while pieces.front().is_some_and(|p| p.end < now - KEEP) {
            pieces.pop_front();
        }

        // Saving needs every piece; otherwise take them in as they finish.
        for piece in pieces.iter_mut() {
            piece.collect(saving);
        }
        if saving {
            if by_kill {
                quiet_until = Instant::now() + Duration::from_secs(10);
            }
            kill_save = None;
            // A kill, or "save now": the chosen length. Otherwise everything,
            // for the length to be picked in the window.
            // Said out loud, nobody wants a window opening over the game.
            save(&pieces, now, &settings, by_kill, by_voice && !by_key);
            let seen: Vec<String> = followed.iter().rev().map(|(at, what)| format!("{what}, {} s ago", at.elapsed().as_secs())).collect();
            log(&format!("clip saved; followed: {}", seen.join("; ")));
        }

        if checked.elapsed() >= Duration::from_secs(2) {
            checked = Instant::now();
            // A bigger screen was plugged in or one was taken away.
            // The chosen screen was unplugged, or has come back.
            if canvas(settings.clip_size, &settings.clip_screen) != (width, height) || held(&settings.clip_screen).map(|s| s.handle) != pinned.as_ref().map(|s| s.handle) {
                break Ok(());
            }
            if settings_stamp() != stamp {
                stamp = settings_stamp();
                let new = config::load()?;
                if (new.fps, new.mbps, new.hevc, new.sound, new.auto_kill, new.clip_size) != (settings.fps, mbps, hevc, settings.sound, settings.auto_kill, settings.clip_size) || new.mic != settings.mic || new.clip_screen != settings.clip_screen {
                    break Ok(());
                }
                // The key and lengths change without losing what is held.
                listen_for(&new.clip_keys);
                settings = new;
                if let Some(sound) = sound.as_mut() {
                    sound.gain = settings.mic_volume;
                }
            }
            if sound.as_ref().is_some_and(Sound::changed) {
                // Headphones were swapped or plugged in: listen to the new ones.
                if let (Some(old), Some(mut new)) = (sound.as_ref(), open_sound(settings.mic_volume)) {
                    new.take_over(old);
                    sound = Some(new);
                }
            }
        }
        if let Some(pictures) = pictures.as_ref().filter(|_| looked.elapsed() >= Duration::from_millis(1200)) {
            looked = Instant::now();
            if kills::stamp() != games_read {
                (games, games_read) = (kills::list(), kills::stamp());
            }
            let program = front_program().0;
            if any_game || games.is_game(&program) {
                // The whole screen: every game puts its messages somewhere else.
                if let Ok(shot) = card.crop(0.0, 0.0, 1.0, 1.0) {
                    let _ = pictures.try_send((shot, program));
                }
            }
        }

        due += Duration::from_nanos(1_000_000_000 / fps as u64);
        match due.checked_sub(started.elapsed()) {
            Some(wait) => unsafe {
                let interval = -((wait.as_nanos() / 100) as i64);
                SetWaitableTimer(timer, &interval, 0, None, None, false)?;
                WaitForSingleObject(timer, INFINITE);
            },
            None => due = started.elapsed(),
        }
    };
    unsafe {
        let _ = CloseHandle(timer);
    }
    card.close();
    result
}

fn settings_stamp() -> Option<std::time::SystemTime> {
    let path = std::env::var("LUMEN_SETTINGS")
        .map(std::path::PathBuf::from)
        .or_else(|_| crate::setup::install_folder().map(|f| f.join("settings.txt")));
    std::fs::metadata(path.ok()?).ok()?.modified().ok()
}

type Part = (Arc<Held>, Arc<Held>, i64, i64); // video, sound, start and end

/// When, then what was heard: everything in the first, unless the PC and the
/// microphone are both on, when they are the first and second.
type Heard = (i64, Vec<i16>, Vec<i16>);

/// Writes what is held as one video, on its own thread so clipping carries on.
fn save(pieces: &VecDeque<Piece>, now: i64, settings: &config::Settings, by_kill: bool, spoken: bool) {
    let ask = !by_kill && !spoken && !settings.clip_auto;
    let wanted = if by_kill {
        KILL
    } else if ask {
        KEEP
    } else {
        settings.clip_seconds as i64 * 10_000_000
    };
    let parts: Vec<Part> = pieces
        .iter()
        .filter(|p| p.end > now - wanted)
        .map(|p| (p.video.clone(), p.sound.clone(), p.start, p.end))
        .collect();
    let (Some(begin), Some(end)) = (parts.first().map(|p| p.2), parts.last().map(|p| p.3)) else { return };
    let clips = settings.clips();
    let title = if by_kill { "Kill clipped (30 seconds)" } else { "Clipped" };
    let (heard, mic) = (settings.sound, settings.mic.clone());
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let _saving = crate::chime::Mark::new(SAVING);
        // Said the moment the key is pressed; the file follows.
        let told = (!crate::record::running()).then(|| {
            crate::chime::play(crate::chime::Chime::Clip);
            std::thread::spawn(move || {
                // Better said now than found out when the clip is played.
                let muted = heard & 2 != 0 && crate::sound::Ear::on(&mic).is_some_and(|e| e.muted());
                let detail = if muted { "Your microphone is muted" } else if ask { "Opening your clip" } else { "It is under Clips in Lumen" };
                if let Ok(notice) = hud::notice(title, detail) {
                    notice.linger(Duration::from_secs(3));
                }
            })
        });
        let mut sounds = Vec::new();
        for part in &parts {
            read_sound(&part.1 .0, &mut sounds);
        }
        // What is still to be chosen from waits outside the clips folder.
        let folder = if ask { pending() } else { Ok(clips.clone()) };
        let saved = folder.and_then(|folder| {
            let target = new_path(&folder, if by_kill { "Kill" } else { "Clip" })?;
            let path = crate::store::begin(&target);
            // Written under another name, so nothing opens half a file.
            let part = format!("{path}.part.mp4");
            if ask {
                // The window comes up now and waits for the file.
                let _ = std::fs::write(&part, []);
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).arg("--trim").arg(&path).spawn();
                }
            }
            let extra = (end - begin) - wanted;
            let made = if ask || extra < 10_000_000 {
                join(&parts, &sounds, &part)
            } else {
                // Cut off the start, which only came along with its piece.
                let whole = format!("{path}.whole.mp4");
                let made = join(&parts, &sounds, &whole).and_then(|()| crate::trim::cut(&whole, &part, extra, i64::MAX, None));
                let _ = std::fs::remove_file(&whole);
                made
            };
            let made = made.and_then(|()| std::fs::rename(&part, &path).map_err(|_| windows::core::Error::from(E_FAIL)));
            if made.is_err() {
                let _ = std::fs::remove_file(&part);
            } else {
                let at = crate::store::finish(&path, &target);
                if let Some(folder) = config::data_folder().ok().filter(|_| !ask) {
                    let _ = std::fs::write(folder.join("last-clip.txt"), &at);
                }
                if at != target {
                    if let Ok(notice) = hud::notice("Clip kept on this PC", "It moves to your folder when the drive is back") {
                        notice.linger(Duration::from_secs(5));
                    }
                }
            }
            made
        });
        if let Err(error) = saved {
            log(&format!("saving a clip: {}", error.message()));
            if let Ok(notice) = hud::notice("The clip could not be saved", "See listener.log") {
                notice.linger(Duration::from_secs(4));
            }
        }
        if let Some(told) = told {
            let _ = told.join();
        }
    });
}

fn sweep(folder: &std::path::Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            sweep(&path);
        } else if path.to_string_lossy().ends_with(".part.mp4") {
            let _ = std::fs::remove_file(&path);
        } else if path.extension().is_some_and(|e| e == "mp4") {
            if let Err(error) = crate::trim::keep_whole(&path.to_string_lossy()) {
                log(&format!("keeping a waiting clip: {}", error.message()));
            }
        }
    }
}

/// Where a clip waits while its length is being picked.
pub fn pending() -> Result<String> {
    Ok(config::data_folder()?.join("pending").to_string_lossy().into_owned())
}

/// Joins finished pieces into one MP4 without encoding the picture again.
fn join(parts: &[Part], sounds: &[Heard], path: &str) -> Result<()> {
    let video = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    unsafe {
        let open = |file: &Held| -> Result<IMFSourceReader> { MFCreateSourceReaderFromURL(&HSTRING::from(file.0.as_path()), None) };
        let kind = parts
            .iter()
            .find_map(|p| open(&p.0).and_then(|r| r.GetNativeMediaType(video, 0)).ok())
            .ok_or(E_FAIL)?;
        let mut options = None;
        MFCreateAttributes(&mut options, 1)?;
        let options = options.ok_or(E_FAIL)?;
        options.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &options)?;
        let picture = writer.AddStream(&kind)?;
        writer.SetInputMediaType(picture, &kind, None)?;
        // With both, three tracks: the mix (what players play), then the PC and
        // the microphone alone, so either can be left out later.
        let apart = sounds.iter().any(|s| !s.2.is_empty());
        let mut tracks = Vec::new();
        use crate::record::{add_sound, MIC_ONLY, MIXED, PC_ONLY};
        let kinds: &[u32] = if sounds.is_empty() { &[] } else if apart { &[MIXED, PC_ONLY, MIC_ONLY] } else { &[MIXED] };
        for &kind in kinds {
            tracks.push(add_sound(&writer, kind)?);
        }
        writer.BeginWriting()?;

        let begin = parts[0].2;
        let mut heard = sounds.iter().peekable();
        for (file, _, start, end) in parts {
            let reader = match open(file) {
                Ok(reader) => reader,
                Err(error) => {
                    log(&format!("skipping part of a clip: {}", error.message()));
                    continue;
                }
            };
            loop {
                let (mut flags, mut sample) = (0u32, None);
                reader.ReadSample(video, 0, None, Some(&mut flags), None, Some(&mut sample))?;
                if let Some(sample) = sample {
                    let shift = start - begin;
                    sample.SetSampleTime(sample.GetSampleTime()? + shift)?;
                    if let Ok(decode) = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp) {
                        sample.SetUINT64(&MFSampleExtension_DecodeTimestamp, (decode as i64 + shift) as u64)?;
                    }
                    writer.WriteSample(picture, &sample)?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    break;
                }
            }
            while let Some((time, first, second)) = heard.next_if(|s| s.0 < *end) {
                let length = first.len() as i64 / 2 * 10_000_000 / crate::sound::RATE as i64;
                let mix = crate::sound::add(first, second);
                for (track, pcm) in tracks.iter().zip([&mix, first, second]) {
                    writer.WriteSample(*track, &crate::record::sound_sample(pcm, time - begin, length)?)?;
                }
            }
        }
        writer.Finalize()
    }
}

/// True if the message was the save key going down.
fn is_save_key(lparam: LPARAM) -> bool {
    static HELD: AtomicU32 = AtomicU32::new(0);
    let mut input = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as _), RID_INPUT, Some((&mut input as *mut RAWINPUT).cast()), &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || input.header.dwType != 1 {
        return false;
    }
    let keyboard = unsafe { input.data.keyboard };
    let vk = u32::from(keyboard.VKey);
    if keyboard.Flags & 1 != 0 {
        let _ = HELD.compare_exchange(vk, 0, Ordering::Relaxed, Ordering::Relaxed);
        return false;
    }
    let Ok(keys) = KEYS.lock() else { return false };
    // Keys asked for must be down; others (a game's sprint, say) do not matter.
    let held = held_modifiers();
    let hit = keys.iter().any(|&(key, mods)| key == vk && held & mods == mods);
    // Holding the key down must save only once.
    hit && HELD.swap(vk, Ordering::Relaxed) != vk
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_INPUT && is_save_key(lparam) {
        WANTED.store(true, Ordering::Relaxed);
    }
    DefWindowProcW(window, message, wparam, lparam)
}

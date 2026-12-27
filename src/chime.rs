//! Small sounds, made here rather than shipped as files.
//!
//! All of them are played by one little process of their own (`--chimes`), so
//! recordings can listen to everything the PC plays except that one process.
//! It launches nothing, and leaves after a while with nothing to do.
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy)]
#[allow(dead_code)] // the interface sounds are there for the app to call
pub enum Chime {
    Shot,
    Clip,
    Start,
    Stop,
    Copy,
    Delete,
    Shared, // a link is ready
    Error,
    Toggle, // a switch was flipped
}

const COUNT: usize = 9;
const RATE: u32 = 22_050;
const CLASS: PCWSTR = w!("LumenChimes");
const PLAY: u32 = WM_APP + 1;
const IDLE: Duration = Duration::from_secs(120);

/// Held while anything is recording what the PC plays: the helper then stays,
/// as the recording is leaving out that very process.
pub const HEARING: PCWSTR = w!("LumenHearing");
/// Held while a recording cannot leave the helper out: no chimes meanwhile.
pub const HEARING_ALL: PCWSTR = w!("LumenHearingAll");

/// A named marker other processes can see. It goes when its holder does.
pub struct Mark(HANDLE);

impl Mark {
    pub fn new(name: PCWSTR) -> Option<Mark> {
        unsafe { CreateMutexW(None, false, name).ok().map(Mark) }
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn marked(name: PCWSTR) -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name).map(|m| CloseHandle(m)).is_ok() }
}

/// Each sound: its notes (pitch, and when it is struck), how long a note rings
/// and how loud. Low, unhurried and never the same note twice, so none of them
/// sounds like a beeper.
fn notes(chime: usize) -> (&'static [(f32, f32)], f32, f32) {
    match chime {
        0 => (&[(523.3, 0.0), (659.3, 0.05)], 0.24, 0.11),                                 // Shot
        1 => (&[(392.0, 0.0), (493.9, 0.07), (587.3, 0.14)], 0.38, 0.11),                  // Clip
        2 => (&[(329.6, 0.0), (493.9, 0.08)], 0.22, 0.12),                                 // Start
        3 => (&[(493.9, 0.0), (329.6, 0.09)], 0.30, 0.12),                                 // Stop
        4 => (&[(440.0, 0.0), (587.3, 0.045)], 0.16, 0.08),                                // Copy
        5 => (&[(293.7, 0.0), (220.0, 0.08)], 0.24, 0.11),                                 // Delete
        6 => (&[(392.0, 0.0), (493.9, 0.08), (587.3, 0.16), (784.0, 0.24)], 0.42, 0.09),   // Shared
        7 => (&[(233.1, 0.0), (196.0, 0.14)], 0.34, 0.13),                                 // Error
        _ => (&[(392.0, 0.0)], 0.09, 0.07),                                                // Toggle
    }
}

/// Soft mallet strikes, as a WAV file in memory.
fn wave((notes, ring, loudness): (&[(f32, f32)], f32, f32)) -> Vec<u8> {
    let length = notes.iter().fold(0.0f32, |end, note| end.max(note.1)) + ring;
    let samples: Vec<i16> = (0..(length * RATE as f32) as usize)
        .map(|n| {
            let now = n as f32 / RATE as f32;
            let value: f32 = notes
                .iter()
                .filter(|&&(_, struck)| now >= struck && now < struck + ring)
                .map(|&(pitch, struck)| {
                    let t = now - struck;
                    // A rounded start, and down to nothing by the end: no clicks.
                    let edge = (t / 0.012).min(1.0) * ((ring - t) / (ring * 0.3)).min(1.0);
                    let body = (-t * 4.0 / ring).exp();
                    let wave = |times: f32| (t * pitch * times * std::f32::consts::TAU).sin();
                    // The upper tones die away first, as on a wooden bar.
                    edge * body * (wave(1.0) + 0.22 * body * wave(2.0) + 0.1 * body * body * body * wave(4.0))
                })
                .sum();
            (value * loudness * i16::MAX as f32) as i16
        })
        .collect();
    let data = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    for part in [&16u32.to_le_bytes()[..], &1u16.to_le_bytes(), &1u16.to_le_bytes(), &RATE.to_le_bytes(), &(RATE * 2).to_le_bytes(), &2u16.to_le_bytes(), &16u16.to_le_bytes()] {
        out.extend(part);
    }
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// The helper's hidden window, if it is running.
fn window() -> Option<HWND> {
    unsafe { FindWindowExW(Some(HWND_MESSAGE), None, CLASS, PCWSTR::null()).ok() }
}

fn start(first: Option<usize>) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    std::process::Command::new(exe).arg("--chimes").args(first.map(|n| n.to_string())).spawn().is_ok()
}

fn wait_for_window() -> Option<HWND> {
    for _ in 0..150 {
        if let Some(found) = window() {
            return Some(found);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// The helper's process, starting it first if need be.
pub fn helper() -> Option<u32> {
    let found = match window() {
        Some(found) => found,
        None => {
            start(None).then_some(())?;
            wait_for_window()?
        }
    };
    let mut id = 0;
    unsafe { GetWindowThreadProcessId(found, Some(&mut id)) };
    (id != 0).then_some(id)
}

fn ask(to: HWND, chime: usize) -> bool {
    unsafe { PostMessageW(Some(to), PLAY, WPARAM(chime), LPARAM(0)).is_ok() }
}

/// True if a sound was asked for.
pub fn play(chime: Chime) -> bool {
    let wanted = crate::config::load().is_ok_and(|s| match chime {
        Chime::Shot | Chime::Clip | Chime::Start | Chime::Stop => s.sounds,
        _ => s.ui_sounds,
    });
    if !wanted || marked(HEARING_ALL) {
        return false;
    }
    match window() {
        Some(helper) => ask(helper, chime as usize),
        None => start(Some(chime as usize)),
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(window, message, wparam, lparam)
}

/// The helper process itself.
/// Ends the helper that plays them, as Lumen quits.
pub fn stop() {
    if let Some(helper) = window() {
        unsafe {
            let _ = PostMessageW(Some(helper), WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn serve(first: Option<usize>) -> Result<()> {
    let Some(_only) = crate::Single::new(w!("LumenChimeHelper")) else {
        // Another got there first: hand it the sound.
        if let (Some(chime), Some(helper)) = (first, wait_for_window()) {
            ask(helper, chime);
        }
        return Ok(());
    };
    // Starting while something is already being recorded means it replaces
    // one that is gone: stay quiet until the recording has left this one out.
    let quiet = Instant::now() + Duration::from_secs(if marked(HEARING) { 4 } else { 0 });
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0), CLASS, w!("Lumen chimes"), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance), None,
        )?;
        if let Some(chime) = first {
            ask(window, chime);
        }
        SetTimer(Some(window), 1, 10_000, None);
        // Kept for good: Windows reads them while they play.
        static WAVES: [OnceLock<Vec<u8>>; COUNT] = [const { OnceLock::new() }; COUNT];
        let mut used = Instant::now();
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == PLAY && message.wParam.0 < COUNT {
                used = Instant::now();
                if used >= quiet && !marked(HEARING_ALL) {
                    let sound = WAVES[message.wParam.0].get_or_init(|| wave(notes(message.wParam.0)));
                    let _ = PlaySoundW(PCWSTR(sound.as_ptr().cast()), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
                }
            } else if message.message == WM_TIMER {
                if used.elapsed() >= IDLE && !marked(HEARING) {
                    break;
                }
            } else {
                DispatchMessageW(&message);
            }
        }
        let _ = DestroyWindow(window);
    }
    Ok(())
}

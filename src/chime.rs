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
    Listen, // "Lumen" was heard
}

const COUNT: usize = 10;
const RATE: u32 = 48_000;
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

/// Each sound: its notes (pitch, and when it starts), how long a note rings and
/// how loud. High, quiet and quick to fade, so they read as glass and not as a
/// beeper.
fn notes(chime: usize) -> (&'static [(f32, f32)], f32, f32) {
    match chime {
        0 => (&[(1046.5, 0.0), (1568.0, 0.038)], 0.20, 0.095),                                // Shot
        1 => (&[(784.0, 0.0), (1174.7, 0.055), (1568.0, 0.11)], 0.32, 0.090),                 // Clip
        2 => (&[(659.3, 0.0), (987.8, 0.06)], 0.20, 0.100),                                   // Start
        3 => (&[(987.8, 0.0), (659.3, 0.065)], 0.24, 0.100),                                  // Stop
        4 => (&[(1318.5, 0.0), (1760.0, 0.028)], 0.11, 0.065),                                // Copy
        5 => (&[(587.3, 0.0), (440.0, 0.055)], 0.18, 0.095),                                  // Delete
        6 => (&[(784.0, 0.0), (987.8, 0.06), (1174.7, 0.12), (1568.0, 0.18)], 0.36, 0.075),   // Shared
        7 => (&[(415.3, 0.0), (349.2, 0.10)], 0.28, 0.110),                                   // Error
        8 => (&[(1568.0, 0.0)], 0.055, 0.065),                                                // Toggle
        _ => (&[(880.0, 0.0), (1318.5, 0.07), (1760.0, 0.14)], 0.26, 0.095),                  // Listen
    }
}

/// The sound as a stereo WAV file in memory.
fn wave((notes, ring, loudness): (&[(f32, f32)], f32, f32)) -> Vec<u8> {
    // Two faint reflections, at other times in each ear, give it some room.
    const ECHOES: [[(f32, f32); 2]; 2] = [[(0.023, 0.20), (0.061, 0.08)], [(0.031, 0.18), (0.079, 0.07)]];
    let length = notes.iter().fold(0.0f32, |end, note| end.max(note.1)) + ring + 0.08;
    let dry: Vec<f32> = (0..(length * RATE as f32) as usize)
        .map(|n| {
            let now = n as f32 / RATE as f32;
            notes
                .iter()
                .filter(|&&(_, start)| now >= start && now < start + ring)
                .map(|&(pitch, start)| {
                    let t = now - start;
                    // A smooth swell in, and down to nothing by the end: no clicks.
                    let rise = (t / 0.007).min(1.0);
                    let edge = rise * rise * (3.0 - 2.0 * rise) * ((ring - t) / (ring * 0.35)).min(1.0);
                    let body = (-t * 5.5 / ring).exp();
                    let tone = |times: f32| (t * pitch * times * std::f32::consts::TAU).sin();
                    // A twin a hair sharp adds warmth; the sheen on top dies first.
                    edge * body * (0.8 * tone(1.0) + 0.2 * tone(1.004) + 0.09 * body * body * tone(2.0))
                })
                .sum::<f32>()
                * loudness
        })
        .collect();
    let data = dry.len() as u32 * 4;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    for part in [&16u32.to_le_bytes()[..], &1u16.to_le_bytes(), &2u16.to_le_bytes(), &RATE.to_le_bytes(), &(RATE * 4).to_le_bytes(), &4u16.to_le_bytes(), &16u16.to_le_bytes()] {
        out.extend(part);
    }
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for n in 0..dry.len() {
        for ear in ECHOES {
            let room: f32 = ear.iter().filter_map(|&(late, level)| n.checked_sub((late * RATE as f32) as usize).map(|at| dry[at] * level)).sum();
            out.extend((((dry[n] + room).clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes());
        }
    }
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
        Chime::Shot | Chime::Clip | Chime::Start | Chime::Stop | Chime::Listen => s.sounds,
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

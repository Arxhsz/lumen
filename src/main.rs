//! SnipText: select part of the screen, save and copy it, and read its text.
//!   sniptext            screenshot, then a window with the text
//!   sniptext --record    record the screen as video (hold a screenshot key)
//!   sniptext --app       saved clips and settings
//!   sniptext --text     copy the text only, no window
//!   SnipTextSetup        (the same file, renamed) installs or removes it
//!   sniptext --listen   stay in the background for the screenshot keys
#![windows_subsystem = "windows"]

mod app;
mod clip;
mod config;
mod draw;
mod gpu;
mod hud;
mod icons;
mod image;
mod overlay;
mod record;
mod setup;
mod share;
mod sound;
mod toast;
mod tray;
mod trim;
mod window;

use std::process::Command;
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, RegisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_SNAPSHOT};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, SetTimer, WM_TIMER, GetMessageW, MessageBoxW, MB_ICONERROR, MSG, WM_HOTKEY};

/// A named lock. `None` means another process already holds it.
struct Single(HANDLE);

impl Single {
    fn new(name: windows::core::PCWSTR) -> Option<Single> {
        unsafe {
            let handle = CreateMutexW(None, false, name).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Single(handle))
        }
    }
}

impl Drop for Single {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn start(argument: Option<&str>) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe).args(argument).spawn();
    }
}

fn listen() -> Result<()> {
    let Some(_only) = Single::new(w!("SnipTextRustListener")) else {
        return Ok(());
    };
    unsafe {
        let print = VK_SNAPSHOT.0 as u32;
        // (name, modifiers, key, copy text only)
        let keys = [
            ("PrtScn", HOT_KEY_MODIFIERS(0), print, false),
            ("Ctrl+PrtScn", MOD_CONTROL, print, true),
            ("Ctrl+Alt+S", MOD_CONTROL | MOD_ALT, b'S' as u32, false),
            ("Ctrl+Alt+C", MOD_CONTROL | MOD_ALT, b'C' as u32, true),
        ];
        let mut registered = 0;
        for (id, (name, modifiers, key, _)) in keys.iter().enumerate() {
            match RegisterHotKey(None, id as i32, *modifiers | MOD_NOREPEAT, *key) {
                Ok(()) => registered += 1,
                Err(error) => log(&format!("could not register {name}: {error}")),
            }
        }
        if registered == 0 {
            return Ok(());
        }
        let _tray = tray::Tray::new()?;
        if config::load().is_ok_and(|s| s.clip) {
            start(Some("--clip"));
        }
        // Look for expired shares now and every ten minutes.
        SetTimer(None, 0, 600_000, None);
        if share::any_expired() {
            start(Some("--cleanup"));
        }
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_HOTKEY {
                if let Some((_, _, key, text_only)) = keys.get(message.wParam.0) {
                    if *text_only {
                        start(Some("--text"));
                    } else if !record::stop_running() {
                        // A tap takes a screenshot, holding the key records.
                        start(held(*key).then_some("--record"));
                    }
                }
            } else if message.message == WM_TIMER && message.hwnd.is_invalid() {
                if share::any_expired() {
                    start(Some("--cleanup"));
                }
            } else {
                DispatchMessageW(&message);
            }
        }
    }
    Ok(())
}

/// True if the key is still down after a moment.
fn held(key: u32) -> bool {
    let pressed = std::time::Instant::now();
    while pressed.elapsed().as_millis() < 600 {
        if unsafe { GetAsyncKeyState(key as i32) } as u16 & 0x8000 == 0 {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    true
}

/// Uploads one clip, with a card in the corner saying how it is going.
fn share_file(path: String) -> Result<()> {
    let waiting = hud::notice("Encrypting and uploading...", "This can take a while for videos")?;
    let mut card = Some(waiting);
    let link = share::share(&path, &mut |part, parts| {
        if parts > 1 {
            card = None;
            card = hud::notice(&format!("Uploading part {part} of {parts}"), "Encrypted before it leaves this PC").ok();
        }
    });
    drop(card);
    let Some(link) = link? else { return Ok(()) };
    let holder = hud::notice("Link copied", "Anyone with it can view for 1 hour")?;
    image::copy_text(holder.window(), &link)?;
    holder.linger(std::time::Duration::from_secs(5));
    Ok(())
}

fn unshare() -> Result<()> {
    let removed = share::remove(true)?;
    let detail = match removed {
        0 => "Nothing was being shared".to_string(),
        1 => "1 link stops within 5 minutes".to_string(),
        n => format!("{n} links stop within 5 minutes"),
    };
    hud::notice("Sharing stopped", &detail)?.linger(std::time::Duration::from_secs(4));
    Ok(())
}

fn record() -> Result<()> {
    match record::run()? {
        Some((screen, path, mic_missing)) => hud::saved(screen, &path, mic_missing),
        None => Ok(()),
    }
}

/// Appends to listener.log next to the program.
fn log(line: &str) {
    use std::io::Write;
    let Ok(exe) = std::env::current_exe() else { return };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(exe.with_file_name("listener.log")) {
        let _ = writeln!(file, "{line}");
    }
}

fn snip(text_only: bool) -> Result<()> {
    // Only one selection overlay at a time.
    let Some(lock) = Single::new(w!("SnipTextRustCapture")) else {
        return Ok(());
    };
    let shot = overlay::select("Drag to capture   Esc to cancel")?;
    drop(lock);
    let Some(shot) = shot else { return Ok(()) };
    let path = image::new_path()?;

    if text_only {
        shot.save_png(&path)?;
        let text = shot.read_text()?;
        return toast::show(&text);
    }
    // Save in the background so the notification appears at once.
    let (work, target) = (shot.clone(), path.clone());
    let saving = std::thread::spawn(move || work.save_png(&target));
    let open = config::load()?.open_window || hud::captured(&shot, &path)?;
    if let Ok(Err(error)) = saving.join() {
        return Err(error);
    }
    if open && window::show(shot, path, true)? {
        start(None);
    }
    Ok(())
}

/// A screenshot chosen in the app.
fn open(path: String) -> Result<()> {
    let shot = image::Shot::load(&path)?;
    if window::show(shot, path, false)? {
        start(None);
    }
    Ok(())
}

/// True when the file is called something like SnipTextSetup.exe.
fn is_setup() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_stem().map(|name| name.to_string_lossy().to_lowercase().contains("setup")))
        .unwrap_or(false)
}

fn main() {
    let argument = std::env::args().nth(1);
    // The app's folder picker needs a single-threaded apartment.
    let model = if argument.as_deref() == Some("--app") { COINIT_APARTMENTTHREADED } else { COINIT_MULTITHREADED };
    let result = unsafe { CoInitializeEx(None, model).ok() }.and_then(|()| match argument.as_deref() {
        None if is_setup() => setup::show(false),
        Some("--tutorial") => setup::show(true),
        Some("--listen") => listen(),
        Some("--text") => snip(true),
        Some("--record") => record(),
        Some("--app") => app::show(),
        Some("--share") => std::env::args().nth(2).map_or(Ok(()), share_file),
        Some("--unshare") => unshare(),
        Some("--cleanup") => {
            // Runs on its own, so a problem is noted and tried again, never shown.
            if let Err(error) = share::remove(false) {
                log(&format!("cleanup: {}", error.message()));
            }
            Ok(())
        }
        Some("--clip") => clip::run(),
        Some("--trim") => std::env::args().nth(2).map_or(Ok(()), |path| trim::show(&path)),
        Some("--open") => std::env::args().nth(2).map_or(Ok(()), open),
        _ => snip(false),
    });
    if let Err(error) = result {
        unsafe {
            MessageBoxW(None, &HSTRING::from(error.message()), w!("Lumen"), MB_ICONERROR);
        }
    }
}

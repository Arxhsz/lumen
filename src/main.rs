//! Lumen: select part of the screen, save and copy it, and read its text.
//!   lumen            screenshot, then a window with the text
//!   lumen --record    record the screen as video (hold a screenshot key)
//!   lumen --app       saved clips and settings
//!   lumen --text     copy the text only, no window
//!   LumenSetup        (the same file, renamed) installs or removes it
//!   lumen --listen   stay in the background for the screenshot keys
#![windows_subsystem = "windows"]

mod news;
mod allow;
mod app;
mod badge;
mod chime;
mod clip;
mod config;
mod draw;
mod editor;
mod field;
mod gpu;
mod hud;
mod icons;
mod journal;
mod image;
mod kills;
mod look;
mod menu;
mod objects;
mod overlay;
mod player;
mod quiet;
mod record;
mod search;
mod setup;
mod share;
mod stats;
mod sound;
mod store;
mod toast;
mod trace;
mod tray;
mod trim;
mod update;
mod voice;
mod wipe;
mod window;

use std::process::Command;
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, VK_SNAPSHOT};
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

/// One small request to GitHub's releases page, which is not under the API's
/// hourly limit, so a new release is noticed within half a minute.
const LOOK_EVERY: u32 = 30_000;

/// Listens for "Lumen, ..." while that is switched on, on the chosen microphone.
fn set_voice(voice: &mut Option<voice::Voice>) {
    let Ok(settings) = config::load() else { return };
    if voice.as_ref().map(|v| v.mic.as_str()) != settings.voice.then_some(settings.mic.as_str()) {
        drop(voice.take()); // one at a time on the microphone
        *voice = settings.voice.then(|| voice::Voice::start(&settings.mic, obey)).flatten();
        // A logo to light up when clipping's own is not there.
        static LOGO: std::sync::Once = std::sync::Once::new();
        if settings.voice {
            LOGO.call_once(|| badge::show(false));
        }
    }
}

/// Does what was said.
fn obey(said: voice::Said) {
    use voice::{Command, Said};
    let command = match said {
        Said::Do(command) => command,
        Said::Wake => {
            chime::play(chime::Chime::Listen);
            return;
        }
    };
    // Clips, screenshots and recordings have sounds of their own.
    if matches!(command, Command::Stop | Command::CopyText | Command::Share | Command::ShareVideo | Command::ShareShot) {
        chime::play(chime::Chime::Listen);
    }
    match command {
        Command::Clip => {
            if !clip::say() {
                say_briefly("Nothing to clip", "Turn on Always-on clipping first");
            }
        }
        Command::Record if !record::running() => start(Some("--record")),
        Command::Record => {}
        Command::Stop => {
            record::stop_running();
        }
        Command::Screenshot => start(Some("--full")),
        Command::CopyText => start(Some("--text")),
        Command::Share => {
            std::thread::spawn(share_newest);
        }
        Command::ShareVideo => {
            std::thread::spawn(|| share_recent(false));
        }
        Command::ShareShot => {
            std::thread::spawn(|| share_recent(true));
        }
    }
}

/// A notice that does not hold up whoever asked for it.
fn say_briefly(title: &'static str, detail: &'static str) {
    std::thread::spawn(move || {
        if let Ok(notice) = hud::notice(title, detail) {
            notice.linger(std::time::Duration::from_secs(3));
        }
    });
}

/// Shares the clip just made. Its notice copies the link as soon as there is one.
fn share_newest() {
    // "Clip that" may have been said a moment ago: let it finish writing.
    for n in 0..120 {
        if n > 3 && !clip::saving() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    // Still to be trimmed, so not under Clips yet. An older one would be the wrong one.
    if trim::is_open() {
        return say_briefly("Finish your clip first", "Save it in the clip window, then ask again");
    }
    if clip::saving() {
        return say_briefly("Still saving your clip", "Ask again in a moment");
    }
    let changed = |f: &std::path::PathBuf| f.metadata().and_then(|m| m.modified()).ok();
    match newest_clip().into_iter().chain(clip::last_saved()).max_by_key(changed) {
        Some(path) => send(path),
        None => say_briefly("No clip to share", "Clip something first"),
    }
}

/// Shares the video recorded last, or the screenshot taken last.
fn share_recent(screenshot: bool) {
    if !screenshot && record::running() {
        return say_briefly("Still recording", "Say \"Lumen, stop recording\" first");
    }
    // One taken or stopped a moment ago may still be being written.
    std::thread::sleep(std::time::Duration::from_secs(1));
    let Ok(settings) = config::load() else { return };
    let (folder, kind) = if screenshot { (settings.pictures, ".png") } else { (settings.videos, ".mp4") };
    match newest_in(folder.as_ref(), kind) {
        Some(path) => send(path),
        None if screenshot => say_briefly("No screenshot to share", "Take one first"),
        None => say_briefly("No video to share", "Record one first"),
    }
}

/// Uploads it; the notice copies the link as soon as there is one.
fn send(path: std::path::PathBuf) {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).arg("--share").arg(path).spawn();
    }
}

/// The clip saved last: the newest video in the clips folder or its months.
fn newest_clip() -> Option<std::path::PathBuf> {
    newest_in(config::load().ok()?.clips().as_ref(), ".mp4")
}

/// The newest finished file of a kind in a folder or its months.
fn newest_in(folder: &std::path::Path, kind: &str) -> Option<std::path::PathBuf> {
    let inside = |folder: &std::path::Path| std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).collect::<Vec<_>>();
    let mut files = inside(folder);
    let months: Vec<_> = files.iter().filter(|f| f.is_dir()).flat_map(|f| inside(f)).collect();
    files.extend(months);
    files
        .into_iter()
        .filter(|f| {
            let name = f.to_string_lossy().to_lowercase();
            name.ends_with(kind) && !name.ends_with(".part.mp4") && !name.ends_with(".whole.mp4")
        })
        .max_by_key(|f| f.metadata().and_then(|m| m.modified()).ok())
}

fn listen() -> Result<()> {
    let Some(_only) = Single::new(w!("LumenListener")) else {
        return Ok(());
    };
    journal::started();
    unsafe {
        let print = VK_SNAPSHOT.0 as u32;
        // (name, modifiers, key, what it does)
        let keys = [
            ("PrtScn", HOT_KEY_MODIFIERS(0), print, None),
            ("Ctrl+PrtScn", MOD_CONTROL, print, Some("--text")),
            ("Ctrl+Alt+S", MOD_CONTROL | MOD_ALT, b'S' as u32, None),
            ("Ctrl+Alt+C", MOD_CONTROL | MOD_ALT, b'C' as u32, Some("--text")),
            ("Shift+PrtScn", MOD_SHIFT, print, Some("--full")),
            ("Ctrl+Alt+F", MOD_CONTROL | MOD_ALT, b'F' as u32, Some("--full")),
        ];
        let mut registered = 0;
        for (id, (name, modifiers, key, _)) in keys.iter().enumerate() {
            match RegisterHotKey(None, id as i32, *modifiers | MOD_NOREPEAT, *key) {
                Ok(()) => registered += 1,
                Err(error) => log(&format!("could not register {name}: {error}")),
            }
        }
        if registered == 0 {
            journal::stopped("every screenshot key is taken by another program");
            return Ok(());
        }
        let _tray = tray::Tray::new()?;
        if !clip::is_running() {
            clip::empty_buffer();
        }
        if config::load().is_ok_and(|s| s.clip) {
            start(Some("--clip"));
        }
        // How often to look for a new version and for expired shares.
        SetTimer(None, 0, LOOK_EVERY, None);
        // If clipping is on and has stopped for any reason, start it again.
        let watch = SetTimer(None, 0, 5_000, None);
        share::sweep();
        if share::any_expired() {
            start(Some("--cleanup"));
        }
        let mut opener = None;
        set_opener(&mut opener);
        let mut voice = None;
        set_voice(&mut voice);
        // Look for a new version now too.
        start(Some("--check-update"));
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if message.message == WM_HOTKEY && message.wParam.0 == OPENER as usize {
                app::open_at(2);
            } else if message.message == WM_HOTKEY {
                if let Some((_, _, key, action)) = keys.get(message.wParam.0) {
                    if action.is_some() {
                        start(*action);
                    } else if !record::stop_running() {
                        // A tap takes a screenshot, holding the key records.
                        start(held(*key).then_some("--record"));
                    }
                }
            } else if message.message == WM_TIMER && message.hwnd.is_invalid() && message.wParam.0 == watch {
                set_opener(&mut opener);
                set_voice(&mut voice);
                if config::load().is_ok_and(|s| s.clip) && !clip::is_running() {
                    start(Some("--clip"));
                }
                if config::load().is_ok_and(|s| s.stats) && !stats::is_running() {
                    start(Some("--stats"));
                }
            } else if message.message == WM_TIMER && message.hwnd.is_invalid() {
                journal::beat();
                start(Some("--check-update"));
                if share::any_expired() {
                    start(Some("--cleanup"));
                }
            } else {
                DispatchMessageW(&message);
            }
        }
    }
    journal::stopped("asked to close");
    Ok(())
}

const OPENER: i32 = 100;

/// Registers the chosen "open Clips" key whenever it changes.
fn set_opener(now: &mut Option<(u32, u32)>) {
    let Ok(settings) = config::load() else { return };
    if settings.open_key == *now {
        return;
    }
    *now = settings.open_key;
    unsafe {
        let _ = UnregisterHotKey(None, OPENER);
        if let Some((key, mods)) = *now {
            // Settings count Ctrl 1, Alt 2; Windows counts them the other way.
            let mut held = MOD_NOREPEAT;
            for (bit, flag) in [(1, MOD_CONTROL), (2, MOD_ALT), (4, MOD_SHIFT)] {
                if mods & bit != 0 {
                    held |= flag;
                }
            }
            if let Err(error) = RegisterHotKey(None, OPENER, held, key) {
                log(&format!("could not register the Clips key: {error}"));
                std::thread::spawn(|| {
                    if let Ok(notice) = hud::notice("That key is taken", "Pick another to open Clips, under Settings") {
                        notice.linger(std::time::Duration::from_secs(4));
                    }
                });
            }
        }
    }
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

/// Uploads one clip. One card in the corner stays up until it is done or has
/// failed, while the work goes on in the background.
fn share_file(path: String) -> Result<()> {
    // An update waits for this to finish.
    let _busy = chime::Mark::new(w!("LumenSharing"));
    let page = usize::from(path.to_lowercase().ends_with(".mp4"));
    share::listen_for_stop();
    share::sweep();
    let (tell, news) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || upload(&path, &tell));
    let shown = hud::sharing(news, page, image::copy_text);
    // Closing the program now would cut the upload off.
    let _ = worker.join();
    shown
}

/// The slow part of sharing, saying how it is going as it goes.
fn upload(path: &str, tell: &std::sync::mpsc::Sender<hud::Update>) {
    use hud::Update;
    // Making a smaller copy of a video needs this on each thread that does it.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let say = |update| {
        let _ = tell.send(update);
    };
    say(Update::Status("Checking your GitHub sign-in", "A window opens if you need to sign in"));
    let link = share::sign_in().and_then(|signed_in| {
        if !signed_in {
            return Ok(None);
        }
        say(Update::Status("Getting ready to share", "Encrypted before it leaves this PC"));
        share::share(path, &mut |step| match step {
            share::Step::SettingUp => say(Update::Status("Setting up sharing", "Only the first time; a few minutes")),
            share::Step::Preparing => say(Update::Status("Making a smaller copy", "This can take a while")),
            share::Step::Sending(done, total) => {
                say(Update::Status("Encrypting and uploading", "Encrypted before it leaves this PC"));
                say(Update::Fraction(done as f32 / total as f32));
            }
            share::Step::Finishing => say(Update::Status("Finishing", "Making your link")),
        })
    });
    say(match link {
        _ if share::cancelled() => Update::Cancelled,
        Ok(Some(link)) => {
            share::note(path);
            Update::Link(link)
        }
        Ok(None) => Update::Cancelled,
        Err(error) => {
            log(&format!("share: {}", error.message()));
            Update::Failed(error.message())
        }
    });
}

fn unshare() -> Result<()> {
    let uploading = share::cancel_all();
    let removed = share::remove(true)?;
    let detail = match removed {
        0 if uploading => "The upload was stopped".to_string(),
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

/// Adds a timed line to listener.log.
fn log(line: &str) {
    journal::note(line);
}

fn snip(text_only: bool) -> Result<()> {
    // Only one selection overlay at a time.
    let Some(lock) = Single::new(w!("LumenCapture")) else {
        return Ok(());
    };
    let shot = overlay::select("Drag to capture   Esc to cancel")?;
    drop(lock);
    let Some(shot) = shot else { return Ok(()) };
    let path = image::new_path()?;

    if text_only {
        shot.save_chosen(&path)?;
        let text = shot.read_text()?;
        index_soon();
        return toast::show(&text);
    }
    // Save in the background so the notification appears at once.
    let (work, target) = (shot.clone(), path.clone());
    let saving = std::thread::spawn(move || work.save_chosen(&target));
    let open = config::load()?.open_window;
    if !open {
        hud::captured(&shot, &path)?;
    }
    if let Ok(Err(error)) = saving.join() {
        return Err(error);
    }
    index_soon();
    if open && window::show(shot, path, true)? {
        start(None);
    }
    Ok(())
}

/// Has the new screenshot read for search, in a process of its own.
fn index_soon() {
    if config::load().is_ok_and(|s| s.search || s.objects) {
        start(Some("--index"));
    }
}

/// The whole screen at once, without getting in the way of anything.
fn full() -> Result<()> {
    let shot = overlay::whole()?;
    let path = image::new_path()?;
    let (work, target) = (shot.clone(), path.clone());
    let saving = std::thread::spawn(move || work.save_chosen(&target));
    hud::captured(&shot, &path)?;
    if let Ok(Err(error)) = saving.join() {
        return Err(error);
    }
    index_soon();
    Ok(())
}

/// A screenshot chosen in the app.
fn open(path: String) -> Result<()> {
    let shot = image::Shot::load(&path)?;
    index_soon(); // a crop arrives this way
    if window::show(shot, path, false)? {
        start(None);
    }
    Ok(())
}

/// True when the file is called something like LumenSetup.exe.
fn is_setup() -> bool {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.file_stem().map(|name| name.to_string_lossy().to_lowercase().contains("setup")))
        .unwrap_or(false)
}

fn main() {
    let argument = std::env::args().nth(1);
    // A crash ends the program at once: say what it was first.
    let part = argument.clone().unwrap_or_default();
    std::panic::set_hook(Box::new(move |crash| journal::note(&format!("crashed ({part}): {crash}"))));
    // The app's folder picker needs a single-threaded apartment.
    let model = if argument.as_deref() == Some("--app") { COINIT_APARTMENTTHREADED } else { COINIT_MULTITHREADED };
    let result = unsafe { CoInitializeEx(None, model).ok() }.and_then(|()| match argument.as_deref() {
        None if is_setup() => setup::show(false),
        Some("--tutorial") => setup::show(true),
        Some("--listen") => listen(),
        Some("--check-update") => {
            // Anything that could not reach its folder earlier.
            store::retry();
            update::check();
            Ok(())
        }
        Some("--update-now") => {
            update::now();
            Ok(())
        }
        // Run by a downloaded installer: no screens, just the new version.
        Some("--update") => setup::update(std::env::args().nth(2).is_some()),
        // After an update that ran while nobody was looking.
        Some("--updated") => {
            let title = format!("Updated to Lumen {}", update::CURRENT);
            hud::notice(&title, "Click to see what's new")?.linger(std::time::Duration::from_secs(10));
            Ok(())
        }
        // Plays the chimes, so recordings can leave this one process out.
        Some("--chimes") => {
            if let Err(error) = chime::serve(std::env::args().nth(2).and_then(|n| n.parse().ok())) {
                log(&format!("chimes: {}", error.message()));
            }
            Ok(())
        }
        Some("--full") => full(),
        Some("--text") => snip(true),
        Some("--index") => search::background(),
        Some("--record") => record(),
        Some("--app") => app::show(std::env::args().nth(2).and_then(|p| p.parse().ok())),
        Some("--share") => std::env::args().nth(2).map_or(Ok(()), share_file),
        Some("--unshare") => unshare(),
        Some("--cleanup") => {
            // Runs on its own, so a problem is noted and tried again, never shown.
            if let Err(error) = share::remove(false) {
                log(&format!("cleanup: {}", error.message()));
            }
            Ok(())
        }
        // Nobody asked for this one, and it is started again if it stops: note
        // the problem rather than put a box up each time.
        Some("--stats") => {
            if let Err(error) = stats::run() {
                log(&format!("performance panel: {}", error.message()));
            }
            Ok(())
        }
        Some("--clip") => {
            if let Err(error) = clip::run() {
                log(&format!("clipper: {}", error.message()));
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
            Ok(())
        }
        Some("--trim") => std::env::args().nth(2).map_or(Ok(()), |path| trim::show(&path)),
        Some("--open") => std::env::args().nth(2).map_or(Ok(()), open),
        _ => snip(false),
    });
    if let Err(error) = result {
        journal::note(&format!("{}: {}", argument.as_deref().unwrap_or("screenshot"), error.message()));
        if argument.as_deref() == Some("--listen") {
            journal::stopped("it could not start");
        }
        unsafe {
            MessageBoxW(None, &HSTRING::from(error.message()), w!("Lumen"), MB_ICONERROR);
        }
    }
}

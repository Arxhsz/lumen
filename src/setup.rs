//! The installer: the same program, run under a name containing "setup".
use crate::draw::{rect, Dib, Painter};
use crate::image::{known_folder, Shot};
use std::cell::RefCell;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const SNIP_KEY: PCWSTR = w!("Control Panel\\Keyboard");
const SNIP_VALUE: PCWSTR = w!("PrintScreenKeyForSnippingEnabled");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 640.0;
/// How far the install page is lifted, to leave room under Uninstall.
const LIFT: f32 = 32.0;

/// (picture, title, lines). The pictures show shots from free games (see CREDITS.md) in made-up lists.
const PAGES: [(&[u8], &str, [&str; 3]); 8] = [
    (include_bytes!("../tutorial/screenshots.png"), "Screenshot", [
        "Tap PrtScn and drag a box around what you want",
        "Shift + PrtScn grabs the whole screen at once",
        "It saves, copies, and you can search its words",
    ]),
    (include_bytes!("../tutorial/words.png"), "Copy text", [
        "Ctrl + PrtScn copies the words in a box you drag",
        "Or click a screenshot's notification",
        "and copy all of it, or just what you highlight",
    ]),
    (include_bytes!("../tutorial/videos.png"), "Record video", [
        "Hold PrtScn to record the whole screen",
        "Press it again, or click the white stop button",
        "Trim, rename or share it from Videos",
    ]),
    (include_bytes!("../tutorial/setup.png"), "Set up clipping", [
        "Turn it on under Settings, then Clipping",
        "Lumen keeps the last 3 minutes ready",
        "Pick your key, the sound, and auto kill clips",
    ]),
    (include_bytes!("../tutorial/trim.png"), "Clip what just happened", [
        "Press your clip key (F8), or click the corner logo",
        "Pick 5 seconds to 3 minutes, then Play or Save",
        "Close the window and the whole clip is kept",
    ]),
    (include_bytes!("../tutorial/clips.png"), "Your clips", [
        "Kill clips are 30 seconds and marked Kill",
        "Trim one and save it as new, or over the old",
        "Share makes a link that lasts 4 minutes (needs GitHub)",
    ]),
    (include_bytes!("../tutorial/overlay.png"), "FPS over your game", [
        "Settings, then Overlay, and switch it on",
        "Drag the panel where you want it, then pin it",
        "Customize picks what it shows",
    ]),
    (include_bytes!("../tutorial/customize.png"), "Make it yours", [
        "Press Customize, then drag and resize the numbers",
        "Simple for colour and size, Advanced for the rest",
        "Keep your designs as presets, Undo mistakes, Save",
    ]),
];

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the main button says, from the version already installed, if any.
/// Versions before this was noted count as older.
fn offer(installed: bool) -> &'static str {
    if !installed {
        return "Install";
    }
    let note = install_folder().ok().and_then(|f| std::fs::read_to_string(f.join("version.txt")).ok());
    let parts = |v: &str| v.trim().split('.').map(|n| n.parse().unwrap_or(0)).collect::<Vec<u32>>();
    match note {
        Some(old) if parts(&old) >= parts(VERSION) => "Reinstall",
        _ => "Update",
    }
}

/// Where the main button and the link under it sit.
const BUTTON: f32 = 560.0;
const LINK: f32 = 608.0;

pub fn install_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(known_folder(&FOLDERID_Profile)?).join("Lumen"))
}

/// Every shortcut the installer makes: (folder, file name, arguments).
fn shortcuts() -> Result<[(PathBuf, &'static str); 3]> {
    Ok([
        (PathBuf::from(known_folder(&FOLDERID_Desktop)?).join("Lumen.lnk"), "--app"),
        (PathBuf::from(known_folder(&FOLDERID_Programs)?).join("Lumen.lnk"), "--app"),
        (startup_link()?, "--listen"),
    ])
}

pub fn startup_link() -> Result<PathBuf> {
    Ok(PathBuf::from(known_folder(&FOLDERID_Startup)?).join("Lumen.lnk"))
}

/// Shortcuts from when the app was called SnipText.
fn remove_old_shortcuts() -> Result<()> {
    let desktop = PathBuf::from(known_folder(&FOLDERID_Desktop)?);
    for old in [
        desktop.join("SnipText.lnk"),
        desktop.join("SnipText - Copy Text.lnk"),
        PathBuf::from(known_folder(&FOLDERID_Programs)?).join("SnipText.lnk"),
        PathBuf::from(known_folder(&FOLDERID_Startup)?).join("SnipText.lnk"),
    ] {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

fn stop_running_copies() {
    // A recording is finished and saved, not cut off, and clipping lets go cleanly.
    if crate::record::stop_running() {
        // A long recording takes a while to finish writing.
        for _ in 0..80 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            if !crate::record::running() {
                break;
            }
        }
    }
    crate::clip::stop();
    crate::stats::stop();
    // Said here: a program ended this way gets no chance to say it itself.
    if crate::journal::running() {
        crate::journal::stopped("the installer, an update or uninstalling closed it");
    }
    let others = format!("PID ne {}", std::process::id());
    for program in ["lumen.exe", "sniptext.exe"] {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", program, "/FI", &others])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

/// Where the app kept its files when it was called SnipText.
fn old_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(known_folder(&FOLDERID_Profile)?).join("SnipText"))
}

/// Brings the settings and lists over from the old name and, if videos were
/// still going to the usual folder, renames that and the clips beside it.
fn move_from_old_name(folder: &std::path::Path) -> Result<()> {
    let old = old_folder()?;
    if !old.exists() {
        return Ok(());
    }
    for name in ["settings.txt", "names.txt", "words.txt", "shares.txt", "snipping-before.txt", "pending", "source"] {
        let (from, to) = (old.join(name), folder.join(name));
        if !from.exists() {
            continue;
        }
        // The old file is the user's own; anything already there is set aside.
        if to.is_file() {
            rename(&to, &folder.join(format!("{name}.new"))).map_err(failed)?;
        }
        if !to.exists() {
            rename(&from, &to).map_err(failed)?;
        }
    }
    move_videos(folder);
    for name in ["sniptext.exe", "listener.log", "record.log", "logo.ico"] {
        // A program that was just stopped can stay locked for a moment.
        for _ in 0..10 {
            if !old.join(name).exists() || std::fs::remove_file(old.join(name)).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    let _ = std::fs::remove_dir(old); // only if nothing else is in it
    Ok(())
}

/// True if version `a` came before `b`. An unknown one counts as old.
fn older(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.trim().split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>();
    parts(a) < parts(b)
}

/// A name Lumen gives a screenshot: "Screenshot 2026-12-27 15.53.19.png", maybe
/// with " (2)". Windows' own have no dots in the time, so they are left alone.
fn our_screenshot(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("Screenshot ").and_then(|n| n.strip_suffix(".png")) else { return false };
    let shape = |text: &str, like: &str| {
        text.len() == like.len() && text.bytes().zip(like.bytes()).all(|(c, l)| if l == b'0' { c.is_ascii_digit() } else { c == l })
    };
    let Some((when, more)) = rest.split_at_checked(19) else { return false };
    let numbered = more.is_empty() || more.strip_prefix(" (").and_then(|n| n.strip_suffix(')')).is_some_and(|n| n.parse::<u32>().is_ok());
    shape(when, "0000-00-00 00.00.00") && numbered
}

/// Gives screenshots a folder of Lumen's own and takes its earlier ones along.
/// A folder the user chose stays; anything that cannot move stays where it is.
fn move_pictures(folder: &std::path::Path, pictures: &str) {
    let (before, after) = (format!("{pictures}\\Screenshots"), format!("{pictures}\\Lumen"));
    let settings = folder.join("settings.txt");
    let text = std::fs::read_to_string(&settings).unwrap_or_default();
    let chosen = text.lines().find_map(|line| line.trim().strip_prefix("pictures="));
    if chosen.is_some_and(|chosen| chosen != before) || std::fs::create_dir_all(&after).is_err() {
        return;
    }
    let line = format!("pictures={after}");
    let new = match chosen {
        Some(_) => text.replace(&format!("pictures={before}"), &line),
        None => format!("{}\n{line}\n", text.trim_end()),
    };
    if std::fs::write(&settings, new).is_err() {
        return;
    }
    // Nicknames are filed by where the file is.
    let names = folder.join("names.txt");
    let mut list = std::fs::read_to_string(&names).unwrap_or_default();
    for file in std::fs::read_dir(&before).into_iter().flatten().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let to = std::path::Path::new(&after).join(&name);
        if our_screenshot(&name) && !to.exists() && std::fs::rename(file.path(), &to).is_ok() {
            list = list.replace(&format!("{before}\\{name}"), &format!("{after}\\{name}"));
        }
    }
    if !list.is_empty() {
        let _ = std::fs::write(&names, list);
    }
}

/// Both folders move or neither does; a file in use just leaves them be.
fn move_videos(folder: &std::path::Path) {
    let Ok(videos) = known_folder(&FOLDERID_Videos) else { return };
    let settings = folder.join("settings.txt");
    let text = std::fs::read_to_string(&settings).unwrap_or_default();
    let before = [format!("{videos}\\SnipText"), format!("{videos}\\SnipText Clips")];
    let after = [format!("{videos}\\Lumen"), format!("{videos}\\Lumen Clips")];
    let chosen = text.lines().find_map(|line| line.trim().strip_prefix("videos="));
    if chosen.is_some_and(|chosen| chosen != before[0]) {
        return; // a folder of the user's own choosing stays where it is
    }
    let exists = |path: &str| std::path::Path::new(path).exists();
    // Settings that name no folder mean the old usual one.
    let keep_old = |text: &str| {
        if chosen.is_none() && (exists(&before[0]) || exists(&before[1])) {
            let _ = std::fs::write(&settings, format!("{}\nvideos={}\n", text.trim_end(), before[0]));
        }
    };
    let pairs = [(&before[0], &after[0]), (&before[1], &after[1])];
    if after.iter().any(|path| exists(path)) {
        return keep_old(&text);
    }
    let mut moved = Vec::new();
    for (from, to) in pairs {
        if exists(from) {
            if rename(from.as_ref(), to.as_ref()).is_err() {
                for (from, to) in moved {
                    let _ = rename(to, from);
                }
                return keep_old(&text);
            }
            moved.push((std::path::Path::new(from), std::path::Path::new(to)));
        }
    }
    let line = format!("videos={}", after[0]);
    let new = match chosen {
        Some(_) => text.replace(&format!("videos={}", before[0]), &line),
        None => format!("{}\n{line}\n", text.trim_end()),
    };
    if std::fs::write(&settings, new).is_err() {
        for (from, to) in moved {
            let _ = rename(to, from);
        }
        return;
    }
    // Nicknames are filed by where the file is.
    {
        let file = folder.join("names.txt");
        if let Ok(mut list) = std::fs::read_to_string(&file) {
            for (from, to) in before.iter().zip(&after) {
                list = list.replace(&format!("{from}\\"), &format!("{to}\\"));
            }
            let _ = std::fs::write(&file, list);
        }
    }
}

/// Renames, trying again while a program that was just stopped lets go.
fn rename(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    let mut done = std::fs::rename(from, to);
    for _ in 0..10 {
        if done.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        done = std::fs::rename(from, to);
    }
    done
}

fn failed(error: std::io::Error) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, error.to_string())
}

/// A shortcut to the installed program.
pub fn make_shortcut(link: &std::path::Path, arguments: &str) -> Result<()> {
    let folder = install_folder()?;
    let program = folder.join("lumen.exe");
    unsafe {
        let shortcut: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shortcut.SetPath(&HSTRING::from(program.as_os_str()))?;
        shortcut.SetArguments(&HSTRING::from(arguments))?;
        shortcut.SetWorkingDirectory(&HSTRING::from(folder.as_os_str()))?;
        shortcut.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
    }
}

/// The PrtScn setting as Windows has it now. `None` means never changed.
fn snipping_setting() -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    let read = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, SNIP_KEY, SNIP_VALUE, RRF_RT_REG_DWORD, None, Some((&mut value as *mut u32).cast()), Some(&mut size))
    };
    read.is_ok().then_some(value)
}

/// Notes the setting before the first install, so uninstall can put it back.
fn remember_snipping(folder: &std::path::Path, upgrade: bool) -> Result<()> {
    let note = folder.join("snipping-before.txt");
    if note.exists() {
        return Ok(());
    }
    // An older version already changed it without noting, so assume Windows' own default.
    let before = if upgrade { None } else { snipping_setting() };
    std::fs::write(note, before.map_or("default".to_string(), |v| v.to_string())).map_err(failed)
}

fn restore_snipping(folder: &std::path::Path) {
    let note = folder.join("snipping-before.txt");
    let before = std::fs::read_to_string(&note).ok().and_then(|text| text.trim().parse::<u32>().ok());
    unsafe {
        match before {
            Some(value) => {
                let _ = RegSetKeyValueW(HKEY_CURRENT_USER, SNIP_KEY, SNIP_VALUE, REG_DWORD.0, Some((&value as *const u32).cast()), 4);
            }
            // Default: PrtScn opens the Snipping Tool.
            None => {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, SNIP_KEY, SNIP_VALUE);
            }
        }
    }
    let _ = std::fs::remove_file(note);
}

fn install(at_sign_in: bool) -> Result<()> {
    let folder = install_folder()?;
    let program = folder.join("lumen.exe");
    let upgrade = program.exists() || old_folder()?.join("sniptext.exe").exists();
    stop_running_copies();
    std::fs::create_dir_all(&folder).map_err(failed)?;
    move_from_old_name(&folder)?;
    remember_snipping(&folder, upgrade)?;
    // Once, coming from a version that shared Windows' Screenshots folder.
    let was = std::fs::read_to_string(folder.join("version.txt")).unwrap_or_default();
    if upgrade && older(&was, "1.7.2") {
        if let Ok(pictures) = known_folder(&FOLDERID_Pictures) {
            move_pictures(&folder, &pictures);
        }
    }
    let this = std::env::current_exe().map_err(failed)?;
    if this != program {
        // A program that was just stopped can stay locked for a moment.
        let mut copied = std::fs::copy(&this, &program);
        for _ in 0..10 {
            if copied.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
            copied = std::fs::copy(&this, &program);
        }
        copied.map_err(failed)?;
    }
    remove_old_shortcuts()?;
    for (link, arguments) in shortcuts()? {
        if arguments == "--listen" && !at_sign_in {
            let _ = std::fs::remove_file(link);
        } else {
            make_shortcut(&link, arguments)?;
        }
    }
    std::fs::write(folder.join("version.txt"), VERSION).map_err(failed)?;
    // Give PrtScn to Lumen instead of the Snipping Tool.
    let off = 0u32;
    unsafe {
        RegSetKeyValueW(HKEY_CURRENT_USER, SNIP_KEY, SNIP_VALUE, REG_DWORD.0, Some((&off as *const u32).cast()), 4).ok()?;
    }
    // Makes Windows reload icons it has cached.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Command::new(&program).arg("--listen").current_dir(&folder).spawn().map_err(failed)?;
    Ok(())
}

/// Puts a downloaded version in place, keeping how it was set up.
pub fn update(reopen: bool) -> Result<()> {
    let done = install(startup_link()?.exists());
    let program = install_folder()?.join("lumen.exe");
    if done.is_err() {
        // Whatever is there carries on.
        let _ = Command::new(&program).arg("--listen").spawn();
    }
    if reopen {
        let _ = Command::new(&program).arg("--app").spawn();
    } else if done.is_ok() {
        let _ = Command::new(&program).arg("--updated").spawn();
    }
    let _ = std::fs::remove_file(install_folder()?.join("update.txt"));
    done
}

/// Opens Lumen's window: the installed copy, which an installer is not.
fn open_app() {
    let installed = install_folder().ok().map(|f| f.join("lumen.exe")).filter(|p| p.exists());
    if let Some(program) = installed.or_else(|| std::env::current_exe().ok()) {
        let _ = Command::new(program).arg("--app").spawn();
    }
}

fn uninstall() -> Result<()> {
    stop_running_copies();
    remove_old_shortcuts()?;
    for (link, _) in shortcuts()? {
        let _ = std::fs::remove_file(link);
    }
    let folder = install_folder()?;
    // Windows asks first, as it did when this was allowed.
    crate::allow::undo(&folder);
    restore_snipping(&folder);
    // Shared links stop working too; if GitHub cannot be reached they expire on their own page.
    if crate::share::remove(true).is_ok() {
        let _ = std::fs::remove_file(folder.join("shares.txt"));
    }
    let _ = std::fs::remove_file(folder.join("listener.log"));
    for name in ["CREDITS.txt", "version.txt", "record.log", "search-index.txt", "object-index.txt", "links.txt", "update.txt", "seen.txt", "welcomed", "logo-place.txt", "stats-place.txt", "learned.txt", "database.txt", "database.json", "database.checked", "logo.ico", "settings.txt.new", "names.txt.new", "words.txt.new", "shares.txt.new"] {
        let _ = std::fs::remove_file(folder.join(name));
    }
    let _ = std::fs::remove_dir_all(folder.join("source"));
    let _ = std::fs::remove_dir_all(folder.join("update"));
    let _ = std::fs::remove_file(folder.join("words.txt"));
    let _ = std::fs::remove_file(folder.join("names.txt"));
    let _ = std::fs::remove_dir_all(folder.join("pending")); // recordings never answered
    let _ = std::fs::remove_dir_all(folder.join("buffer")); // clipping's last few minutes
    let _ = std::fs::remove_file(folder.join("settings.txt"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let program = folder.join("lumen.exe");
    if program.exists() {
        std::fs::remove_file(program).map_err(failed)?;
    }
    let _ = std::fs::remove_dir(folder); // only if nothing else is in it
    Ok(())
}

struct State {
    painter: Painter,
    scale: f32,
    installed: bool,
    finished: bool,
    offer: &'static str, // Install, Update or Reinstall
    at_sign_in: bool,
    page: Option<usize>, // the tutorial page being shown
    turned: std::time::Instant, // when it last changed, for the fade
    message: String,
    pictures: Vec<Shot>,
    hover: Option<usize>,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

/// 0 = main button, 1 = uninstall link, 2 = close.
fn areas(scale: f32, tutorial: bool) -> [D2D_RECT_F; 5] {
    let up = if tutorial { 0.0 } else { LIFT };
    [
        rect(120.0 * scale, (BUTTON - up) * scale, 360.0 * scale, 42.0 * scale),
        rect(230.0 * scale, (LINK - up) * scale, 140.0 * scale, 26.0 * scale),
        rect((WIDTH - 46.0) * scale, 0.0, 46.0 * scale, 40.0 * scale),
        rect(230.0 * scale, (307.0 - LIFT) * scale, 140.0 * scale, 22.0 * scale), // Made by
        rect(120.0 * scale, (419.0 - LIFT) * scale, 360.0 * scale, 30.0 * scale), // start at sign-in
    ]
}

impl State {
    fn paint(&self, window: HWND, dc: HDC) -> Result<()> {
        let mut client = RECT::default();
        unsafe { GetClientRect(window, &mut client)? };
        let dib = Dib::new(client.right, client.bottom)?;
        let (s, painter) = (self.scale, &self.painter);
        let line = |y: f32, h: f32| rect(0.0, y * s, client.right as f32, h * s);
        let [main, link, close, _, _] = areas(s, self.page.is_some());
        painter.begin(&dib, &dib.bounds())?;
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x000000, 0.66)?;
        if self.hover == Some(2) {
            painter.fill(close, 0.0, 0xC42B1C, 1.0)?;
        }
        painter.text("\u{E8BB}", close, &painter.icons(10.0 * s)?, true, 0xFFFFFF, 1.0)?;
        if let Some(page) = self.page {
            let (_, title, lines) = PAGES[page];
            painter.text(title, line(40.0, 36.0), &painter.font(24.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
            let frame = rect(30.0 * s, 88.0 * s, 540.0 * s, 364.0 * s);
            painter.fill(frame, 12.0 * s, 0xFFFFFF, 0.07)?;
            if let Some(picture) = self.pictures.get(page) {
                let inside = rect(38.0 * s, 96.0 * s, 524.0 * s, 348.0 * s);
                painter.picture(&picture.pixels, picture.width, picture.height, inside, false)?;
            }
            let font = painter.font(13.0 * s, false)?;
            for (i, text) in lines.iter().enumerate() {
                painter.text(text, line(462.0 + i as f32 * 24.0, 24.0), &font, true, 0xFFFFFF, 0.92)?;
            }
            for dot in 0..PAGES.len() {
                let x = (WIDTH / 2.0 - 8.0 * PAGES.len() as f32 + dot as f32 * 16.0 + 4.0) * s;
                painter.fill(rect(x, 542.0 * s, 8.0 * s, 8.0 * s), 4.0 * s, 0xFFFFFF, if dot == page { 1.0 } else { 0.3 })?;
            }
            // Fade the new page in out of the dark.
            let t = (self.turned.elapsed().as_secs_f32() / 0.28).min(1.0);
            painter.fill(rect(0.0, 36.0 * s, client.right as f32, 496.0 * s), 0.0, 0x000000, (1.0 - t) * (1.0 - t))?;
            painter.fill(main, 6.0 * s, 0xFFFFFF, if self.hover == Some(0) { 0.86 } else { 1.0 })?;
            let label = if page + 1 == PAGES.len() { "Start using Lumen" } else { "Next" };
            painter.text(label, main, &painter.font(14.0 * s, true)?, true, 0x000000, 1.0)?;
            if page + 1 < PAGES.len() {
                painter.text("Skip tutorial", link, &font, true, 0xFFFFFF, if self.hover == Some(1) { 1.0 } else { 0.55 })?;
            }
            painter.end()?;
            return unsafe { BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY) };
        }
        painter.text("Lumen", line(248.0 - LIFT, 36.0), &painter.font(26.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
        painter.text("Screenshots, text and screen recording", line(284.0 - LIFT, 22.0), &painter.font(13.0 * s, false)?, true, 0xFFFFFF, 0.6)?;

        painter.fill(rect(120.0 * s, (350.0 - LIFT) * s, 360.0 * s, 138.0 * s), 8.0 * s, 0xFFFFFF, 0.07)?;
        let icons = painter.icons(15.0 * s)?;
        let font = painter.font(13.0 * s, false)?;
        let points = [
            ("\u{E7A8}", "PrtScn takes a screenshot"),
            ("\u{E8C8}", "Ctrl + PrtScn copies the text"),
            ("\u{E7E8}", "Start Lumen when I sign in"),
            ("\u{E713}", "Turns off the Snipping Tool PrtScn key"),
        ];
        for (i, (glyph, text)) in points.iter().enumerate() {
            let y = (359.0 - LIFT + i as f32 * 30.0) * s;
            painter.text(glyph, rect(134.0 * s, y, 26.0 * s, 30.0 * s), &icons, true, 0xFFFFFF, 0.9)?;
            painter.text(text, rect(172.0 * s, y, 300.0 * s, 30.0 * s), &font, false, 0xFFFFFF, 0.92)?;
        }
        // The one choice to make: a switch on its row.
        let on = self.at_sign_in;
        let glow = if self.hover == Some(4) { 0.08 } else { 0.0 };
        painter.fill(rect(424.0 * s, (424.0 - LIFT) * s, 40.0 * s, 20.0 * s), 10.0 * s, 0xFFFFFF, if on { 1.0 } else { 0.18 + glow })?;
        let knob = if on { 447.0 } else { 427.0 };
        painter.fill(rect(knob * s, (427.0 - LIFT) * s, 14.0 * s, 14.0 * s), 7.0 * s, if on { 0x000000 } else { 0xFFFFFF }, 1.0)?;

        painter.text("Made by Arxhsz", line(310.0 - LIFT, 16.0), &painter.font(11.0 * s, false)?, true, 0xFFFFFF, if self.hover == Some(3) { 1.0 } else { 0.5 })?;
        painter.fill(main, 6.0 * s, 0xFFFFFF, if self.hover == Some(0) { 0.86 } else { 1.0 })?;
        let label = if self.finished { "Done" } else { self.offer };
        painter.text(label, main, &painter.font(14.0 * s, true)?, true, 0x000000, 1.0)?;
        if !self.message.is_empty() {
            painter.text(&self.message, line(LINK - LIFT, 26.0), &font, true, 0xFFFFFF, 0.9)?;
        } else if self.installed {
            painter.text("Uninstall", link, &font, true, 0xFFFFFF, if self.hover == Some(1) { 1.0 } else { 0.55 })?;
        }
        painter.logo((client.right as f32 - 96.0 * s) / 2.0, (144.0 - LIFT) * s, 96.0 * s)?;
        painter.end()?;
        unsafe {
            BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY)
        }
    }

    fn hit(&self, lparam: LPARAM) -> Option<usize> {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        areas(self.scale, self.page.is_some()).iter().position(|a| x >= a.left && x < a.right && y >= a.top && y < a.bottom)
    }

    fn click(&mut self, button: usize) -> bool {
        if button == 3 {
            // Only the first page shows it.
            if self.page.is_none() {
                crate::hud::play("https://github.com/Arxhsz");
            }
            return false;
        }
        if let Some(page) = self.page {
            match button {
                0 if page + 1 < PAGES.len() => {
                    self.page = Some(page + 1);
                    self.turned = std::time::Instant::now();
                }
                // "Start using Lumen" and "Skip tutorial" both lead into the
                // app; the close cross only closes.
                0 => {
                    open_app();
                    return true;
                }
                1 if page + 1 < PAGES.len() => {
                    open_app();
                    return true;
                }
                2 => return true,
                _ => {}
            }
            return false;
        }
        match button {
            4 if !self.finished => self.at_sign_in = !self.at_sign_in,
            2 => return true,
            0 if self.finished => return true,
            0 => match install(self.at_sign_in) {
                Ok(()) => {
                    (self.installed, self.finished) = (true, true);
                    self.page = Some(0); // show how it works
                    self.turned = std::time::Instant::now();
                }
                Err(error) => self.message = format!("Failed: {}", error.message()),
            },
            1 if self.installed && self.message.is_empty() => match uninstall() {
                Ok(()) => {
                    (self.installed, self.finished) = (false, true);
                    self.message = "Uninstalled.".into();
                }
                Err(error) => self.message = format!("Failed: {}", error.message()),
            },
            _ => {}
        }
        false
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
                let title = (at.y as f32) < 40.0 * state.scale && (at.x as f32) < areas(state.scale, false)[2].left;
                return Some(LRESULT(if title { HTCAPTION } else { HTCLIENT } as isize));
            }
            WM_TIMER => {
                // Repaint only while a page is fading in.
                if state.page.is_some() && state.turned.elapsed().as_millis() < 400 {
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
            WM_MOUSEMOVE => {
                let now = state.hit(lparam);
                if now != state.hover {
                    state.hover = now;
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
            WM_LBUTTONUP => {
                if let Some(button) = state.hit(lparam) {
                    close = state.click(button);
                    let _ = InvalidateRect(Some(window), None, false);
                }
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => close = true,
            _ => return None,
        }
        Some(LRESULT(0))
    });
    if close {
        let _ = DestroyWindow(window);
    }
    handled.unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam))
}

pub fn show(tutorial: bool) -> Result<()> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon = PCWSTR(1 as *const u16);
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenSetupWindow"),
            hIcon: LoadIconW(Some(instance), icon)?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);
        let s = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((WIDTH * s) as i32, (HEIGHT * s) as i32);
        STATE.with(|cell| -> Result<()> {
            let installed = install_folder()?.join("lumen.exe").exists();
            *cell.borrow_mut() = Some(State {
                painter: Painter::new(true)?,
                scale: s,
                installed,
                offer: offer(installed),
                // A new install starts with Windows; later it keeps what was chosen.
                at_sign_in: !installed || startup_link().is_ok_and(|l| l.exists()),
                finished: false,
                page: tutorial.then_some(0),
                turned: std::time::Instant::now(),
                pictures: PAGES.iter().filter_map(|p| Shot::decode(p.0).ok()).collect(),
                message: String::new(),
                hover: None,
            });
            Ok(())
        })?;
        let window = CreateWindowExW(
            Default::default(), class.lpszClassName, w!("Lumen Setup"), WS_CAPTION | WS_MINIMIZEBOX,
            (GetSystemMetrics(SM_CXSCREEN) - width) / 2, (GetSystemMetrics(SM_CYSCREEN) - height) / 2,
            width, height, None, None, Some(instance), None,
        )?;
        for (attribute, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1), (DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW.0)] {
            let _ = DwmSetWindowAttribute(window, attribute, (&value as *const i32).cast(), 4);
        }
        DwmExtendFrameIntoClientArea(window, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;
        // Makes the frame follow WM_NCCALCSIZE, then sizes the client area exactly.
        SetWindowPos(window, None, 0, 0, width, height, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER)?;
        let mut client = RECT::default();
        GetClientRect(window, &mut client)?;
        SetWindowPos(window, None, 0, 0, 2 * width - client.right, 2 * height - client.bottom, SWP_NOMOVE | SWP_NOZORDER)?;
        let _ = ShowWindow(window, SW_SHOW);
        SetTimer(Some(window), 1, 16, None);
        let _ = SetForegroundWindow(window);

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        // Let go of the drawing surfaces now: left to the program's exit, they
        // are torn down after Direct2D has gone and Windows records a crash.
        STATE.with(|cell| *cell.borrow_mut() = None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_screenshots_follow_to_the_new_folder() {
        let root = std::env::temp_dir().join(format!("lumen-move-{}", std::process::id()));
        let (data, pictures) = (root.join("data"), root.join("Pictures"));
        let (before, after) = (pictures.join("Screenshots"), pictures.join("Lumen"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&before).unwrap();
        let ours = "Screenshot 2026-12-27 15.53.19.png";
        let theirs = "Screenshot 2026-12-27 155319.png";
        std::fs::write(before.join(ours), "a").unwrap();
        std::fs::write(before.join(theirs), "b").unwrap();
        std::fs::write(data.join("settings.txt"), format!("fps=60\npictures={}\n", before.display())).unwrap();
        std::fs::write(data.join("names.txt"), format!("{}\tmine\n", before.join(ours).display())).unwrap();
        move_pictures(&data, &pictures.display().to_string());
        assert!(after.join(ours).exists() && !before.join(ours).exists() && before.join(theirs).exists());
        let read = |name: &str| std::fs::read_to_string(data.join(name)).unwrap();
        assert!(read("settings.txt").contains(&format!("pictures={}", after.display())) && read("settings.txt").contains("fps=60"));
        assert!(read("names.txt").starts_with(&after.join(ours).display().to_string()));
        // A folder the user chose is left alone.
        std::fs::write(data.join("settings.txt"), "pictures=D:\\Mine\n").unwrap();
        std::fs::write(before.join(ours), "a").unwrap();
        move_pictures(&data, &pictures.display().to_string());
        assert!(before.join(ours).exists() && read("settings.txt") == "pictures=D:\\Mine\n");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_lumens_own_screenshots_move() {
        assert!(our_screenshot("Screenshot 2026-12-27 15.53.19.png"));
        assert!(our_screenshot("Screenshot 2026-12-27 15.53.19 (2).png"));
        for theirs in ["Screenshot 2026-12-27 155319.png", "Screenshot (1).png", "Screenshot 2026-12-27 15.53.19 edited.png", "holiday.png", "Screenshot é.png"] {
            assert!(!our_screenshot(theirs), "{theirs}");
        }
        assert!(older("1.7.1", "1.7.2") && older("", "1.7.2") && !older("1.7.2", "1.7.2") && !older("1.10.0", "1.7.2"));
    }
}

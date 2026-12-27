//! The installer: the same program, run under a name containing "setup".
use crate::draw::{rect, Dib, Painter};
use crate::image::known_folder;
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
const WIDTH: f32 = 440.0;
const HEIGHT: f32 = 500.0;

/// (icon, title, lines)
const PAGES: [(&str, &str, [&str; 4]); 4] = [
    ("\u{E7A8}", "Screenshot", ["Tap PrtScn, or Ctrl + Alt + S", "Drag a box around what you want", "It saves and copies by itself", "Esc or right click cancels"]),
    ("\u{E8C8}", "Copy text", ["Press Ctrl + PrtScn, or Ctrl + Alt + C", "Drag a box around the words", "The text is copied, ready to paste", "No window opens"]),
    ("\u{E714}", "Record video", ["Hold PrtScn or Ctrl + Alt + S", "A 3-2-1 countdown, then a red dot shows it", "Press the key again, or click the dot, to stop", "Everything is in Lumen, by the clock"]),
    ("\u{E8A7}", "The window buttons", ["Click the screenshot notification to open", "Copy text: all of it, or what you highlight", "Copy image: the picture again", "Open folder: where it is saved"]),
];

pub fn install_folder() -> Result<PathBuf> {
    Ok(PathBuf::from(known_folder(&FOLDERID_Profile)?).join("SnipText"))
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
    let others = format!("PID ne {}", std::process::id());
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "sniptext.exe", "/FI", &others])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

fn failed(error: std::io::Error) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, error.to_string())
}

/// A shortcut to the installed program.
pub fn make_shortcut(link: &std::path::Path, arguments: &str) -> Result<()> {
    let folder = install_folder()?;
    let program = folder.join("sniptext.exe");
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

fn install() -> Result<()> {
    let folder = install_folder()?;
    let program = folder.join("sniptext.exe");
    let upgrade = program.exists();
    stop_running_copies();
    std::fs::create_dir_all(&folder).map_err(failed)?;
    remember_snipping(&folder, upgrade)?;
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
        make_shortcut(&link, arguments)?;
    }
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

fn uninstall() -> Result<()> {
    stop_running_copies();
    remove_old_shortcuts()?;
    for (link, _) in shortcuts()? {
        let _ = std::fs::remove_file(link);
    }
    let folder = install_folder()?;
    restore_snipping(&folder);
    // Shared links stop working too; if GitHub cannot be reached they expire on their own page.
    if crate::share::remove(true).is_ok() {
        let _ = std::fs::remove_file(folder.join("shares.txt"));
    }
    let _ = std::fs::remove_file(folder.join("listener.log"));
    let _ = std::fs::remove_file(folder.join("words.txt"));
    let _ = std::fs::remove_file(folder.join("names.txt"));
    let _ = std::fs::remove_dir_all(folder.join("pending")); // recordings never answered
    let _ = std::fs::remove_file(folder.join("settings.txt"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    let program = folder.join("sniptext.exe");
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
    page: Option<usize>, // the tutorial page being shown
    turned: std::time::Instant, // when it last changed, for the fade
    message: String,
    hover: Option<usize>,
}

thread_local!(static STATE: RefCell<Option<State>> = const { RefCell::new(None) });

/// 0 = main button, 1 = uninstall link, 2 = close.
fn areas(scale: f32) -> [D2D_RECT_F; 4] {
    [
        rect(40.0 * scale, 400.0 * scale, 360.0 * scale, 42.0 * scale),
        rect(150.0 * scale, 454.0 * scale, 140.0 * scale, 26.0 * scale),
        rect((WIDTH - 46.0) * scale, 0.0, 46.0 * scale, 40.0 * scale),
        rect(150.0 * scale, 230.0 * scale, 140.0 * scale, 22.0 * scale), // Made by
    ]
}

impl State {
    fn paint(&self, window: HWND, dc: HDC) -> Result<()> {
        let mut client = RECT::default();
        unsafe { GetClientRect(window, &mut client)? };
        let dib = Dib::new(client.right, client.bottom)?;
        let (s, painter) = (self.scale, &self.painter);
        let line = |y: f32, h: f32| rect(0.0, y * s, client.right as f32, h * s);
        let [main, link, close, _] = areas(s);
        painter.begin(&dib, &dib.bounds())?;
        painter.fill(rect(0.0, 0.0, client.right as f32, client.bottom as f32), 0.0, 0x000000, 0.66)?;
        if self.hover == Some(2) {
            painter.fill(close, 0.0, 0xC42B1C, 1.0)?;
        }
        painter.text("\u{E8BB}", close, &painter.icons(10.0 * s)?, true, 0xFFFFFF, 1.0)?;
        if let Some(page) = self.page {
            let (icon, title, lines) = PAGES[page];
            painter.fill(rect(172.0 * s, 62.0 * s, 96.0 * s, 96.0 * s), 24.0 * s, 0xFFFFFF, 0.08)?;
            painter.text(icon, rect(172.0 * s, 62.0 * s, 96.0 * s, 96.0 * s), &painter.icons(42.0 * s)?, true, 0xFFFFFF, 1.0)?;
            painter.text(title, line(176.0, 36.0), &painter.font(24.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
            painter.fill(rect(40.0 * s, 232.0 * s, 360.0 * s, 132.0 * s), 8.0 * s, 0xFFFFFF, 0.07)?;
            let font = painter.font(13.0 * s, false)?;
            for (i, text) in lines.iter().enumerate() {
                painter.text(text, line(238.0 + i as f32 * 30.0, 30.0), &font, true, 0xFFFFFF, 0.92)?;
            }
            for dot in 0..PAGES.len() {
                let x = (220.0 - 8.0 * PAGES.len() as f32 + dot as f32 * 16.0 + 4.0) * s;
                painter.fill(rect(x, 378.0 * s, 8.0 * s, 8.0 * s), 4.0 * s, 0xFFFFFF, if dot == page { 1.0 } else { 0.3 })?;
            }
            // Fade the new page in out of the dark.
            let t = (self.turned.elapsed().as_secs_f32() / 0.28).min(1.0);
            painter.fill(rect(0.0, 44.0 * s, client.right as f32, 326.0 * s), 0.0, 0x000000, (1.0 - t) * (1.0 - t))?;
            painter.fill(main, 6.0 * s, 0xFFFFFF, if self.hover == Some(0) { 0.86 } else { 1.0 })?;
            let label = if page + 1 == PAGES.len() { "Start using Lumen" } else { "Next" };
            painter.text(label, main, &painter.font(14.0 * s, true)?, true, 0x000000, 1.0)?;
            if page + 1 < PAGES.len() {
                painter.text("Skip tutorial", link, &font, true, 0xFFFFFF, if self.hover == Some(1) { 1.0 } else { 0.55 })?;
            }
            painter.end()?;
            return unsafe { BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY) };
        }
        painter.text("Lumen", line(168.0, 36.0), &painter.font(26.0 * s, true)?, true, 0xFFFFFF, 1.0)?;
        painter.text("Screenshots, text and screen recording", line(204.0, 22.0), &painter.font(13.0 * s, false)?, true, 0xFFFFFF, 0.6)?;

        painter.fill(rect(40.0 * s, 244.0 * s, 360.0 * s, 138.0 * s), 8.0 * s, 0xFFFFFF, 0.07)?;
        let icons = painter.icons(15.0 * s)?;
        let font = painter.font(13.0 * s, false)?;
        let points = [
            ("\u{E7A8}", "PrtScn takes a screenshot"),
            ("\u{E8C8}", "Ctrl + PrtScn copies the text"),
            ("\u{E7E8}", "Starts when you sign in"),
            ("\u{E713}", "Turns off the Snipping Tool PrtScn key"),
        ];
        for (i, (glyph, text)) in points.iter().enumerate() {
            let y = (253.0 + i as f32 * 30.0) * s;
            painter.text(glyph, rect(54.0 * s, y, 26.0 * s, 30.0 * s), &icons, true, 0xFFFFFF, 0.9)?;
            painter.text(text, rect(92.0 * s, y, 300.0 * s, 30.0 * s), &font, false, 0xFFFFFF, 0.92)?;
        }

        painter.text("Made by Arxhsz", line(232.0, 16.0), &painter.font(11.0 * s, false)?, true, 0xFFFFFF, if self.hover == Some(3) { 1.0 } else { 0.5 })?;
        painter.fill(main, 6.0 * s, 0xFFFFFF, if self.hover == Some(0) { 0.86 } else { 1.0 })?;
        let label = if self.finished { "Done" } else if self.installed { "Reinstall" } else { "Install" };
        painter.text(label, main, &painter.font(14.0 * s, true)?, true, 0x000000, 1.0)?;
        if !self.message.is_empty() {
            painter.text(&self.message, line(454.0, 26.0), &font, true, 0xFFFFFF, 0.9)?;
        } else if self.installed {
            painter.text("Uninstall", link, &font, true, 0xFFFFFF, if self.hover == Some(1) { 1.0 } else { 0.55 })?;
        }
        painter.logo((client.right as f32 - 96.0 * s) / 2.0, 58.0 * s, 96.0 * s)?;
        painter.end()?;
        unsafe {
            BitBlt(dc, 0, 0, client.right, client.bottom, Some(dib.dc), 0, 0, SRCCOPY)
        }
    }

    fn hit(&self, lparam: LPARAM) -> Option<usize> {
        let x = (lparam.0 & 0xFFFF) as i16 as f32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        areas(self.scale).iter().position(|a| x >= a.left && x < a.right && y >= a.top && y < a.bottom)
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
                0 | 2 => return true,
                1 if page + 1 < PAGES.len() => return true,
                _ => {}
            }
            return false;
        }
        match button {
            2 => return true,
            0 if self.finished => return true,
            0 => match install() {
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
                let title = (at.y as f32) < 40.0 * state.scale && (at.x as f32) < areas(state.scale)[2].left;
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
            lpszClassName: w!("SnipTextSetup"),
            hIcon: LoadIconW(Some(instance), icon)?,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        RegisterClassW(&class);
        let s = GetDpiForSystem() as f32 / 96.0;
        let (width, height) = ((WIDTH * s) as i32, (HEIGHT * s) as i32);
        STATE.with(|cell| -> Result<()> {
            *cell.borrow_mut() = Some(State {
                painter: Painter::new(true)?,
                scale: s,
                installed: install_folder()?.join("sniptext.exe").exists(),
                finished: false,
                page: tutorial.then_some(0),
                turned: std::time::Instant::now(),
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
        Ok(())
    }
}

//! The icon by the clock. Click it for clips and settings; right click for more.
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLICKED: u32 = WM_APP + 2;

pub struct Tray(NOTIFYICONDATAW);

fn close_windows() {
    for class in [w!("LumenApp"), w!("LumenClip"), w!("LumenWindow")] {
        let mut last = None;
        while let Ok(open) = unsafe { FindWindowExW(None, last, class, PCWSTR::null()) } {
            let _ = unsafe { PostMessageW(Some(open), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            last = Some(open);
        }
    }
}

fn menu(window: HWND) {
    let clipping = crate::config::load().is_ok_and(|s| s.clip);
    let items = vec![
        (1, '\u{E8A7}', "Open Lumen"),
        (2, '\u{E7A8}', "Take screenshot"),
        (3, '\u{E714}', "Record screen"),
        (5, '\u{E71A}', "Stop recording"),
        (6, '\u{E8C6}', if clipping { "Stop clipping" } else { "Start clipping" }),
        (7, '\u{E713}', "Settings"),
        (4, '\u{E7E8}', "Quit Lumen"),
    ];
    match crate::menu::popup(items) {
        1 => crate::start(Some("--app")),
        2 => crate::start(None),
        3 => crate::start(Some("--record")),
        5 => {
            crate::record::stop_running();
        }
        6 if clipping => crate::clip::turn_off(),
        6 => {
            if let Ok(mut settings) = crate::config::load() {
                settings.clip = true;
                let _ = settings.save();
                crate::start(Some("--clip"));
            }
        }
        7 => crate::app::open_at(3),
        4 => unsafe {
            crate::journal::stopped("Quit Lumen was chosen in the tray menu");
            // Everything of Lumen's goes: windows first, so a clip waiting
            // in its window is kept, then recording and clipping.
            close_windows();
            crate::record::stop_running();
            crate::clip::stop();
            crate::stats::stop();
            crate::chime::stop();
            let _ = DestroyWindow(window);
            std::process::exit(0);
        },
        _ => {}
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == CLICKED {
        match lparam.0 as u32 {
            WM_LBUTTONUP => crate::start(Some("--app")),
            WM_RBUTTONUP => menu(window),
            _ => {}
        }
        return LRESULT(0);
    }
    if message == WM_ENDSESSION && wparam.0 != 0 {
        crate::journal::stopped("Windows was signing out, restarting or shutting down");
    }
    DefWindowProcW(window, message, wparam, lparam)
}

impl Tray {
    pub fn new() -> Result<Tray> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: w!("LumenTray"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0), class.lpszClassName, w!("Lumen tray"), WS_POPUP, 0, 0, 0, 0,
                None, None, Some(instance), None,
            )?;
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: window,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: CLICKED,
                // Loaded at the tray's own size, so Windows does not have to shrink it.
                hIcon: HICON(LoadImageW(
                    Some(instance), PCWSTR(1 as *const u16), IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR,
                )?.0),
                ..Default::default()
            };
            for (slot, unit) in data.szTip.iter_mut().zip("Lumen".encode_utf16()) {
                *slot = unit;
            }
            // Can fail right at sign-in, before the taskbar exists.
            for _ in 0..20 {
                if Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            Ok(Tray(data))
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.0);
        }
    }
}

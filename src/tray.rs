//! The icon by the clock. Click it for clips and settings; right click for more.
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLICKED: u32 = WM_APP + 2;

pub struct Tray(NOTIFYICONDATAW);

fn menu(window: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (id, label) in [(1, w!("Open Lumen")), (2, w!("Take screenshot")), (3, w!("Record screen")), (5, w!("Stop recording")), (4, w!("Quit Lumen"))] {
            let _ = AppendMenuW(menu, MF_STRING, id, label);
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let _ = SetForegroundWindow(window); // so the menu closes when clicking away
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, at.x, at.y, None, window, None).0;
        let _ = DestroyMenu(menu);
        match chosen {
            1 => crate::start(Some("--app")),
            2 => crate::start(None),
            3 => crate::start(Some("--record")),
            5 => {
                crate::record::stop_running();
            }
            4 => {
                crate::clip::stop();
                let _ = DestroyWindow(window);
                std::process::exit(0);
            }
            _ => {}
        }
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
    DefWindowProcW(window, message, wparam, lparam)
}

impl Tray {
    pub fn new() -> Result<Tray> {
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: w!("SnipTextTray"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let window = CreateWindowExW(
                WINDOW_EX_STYLE(0), class.lpszClassName, w!("SnipText tray"), WS_POPUP, 0, 0, 0, 0,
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

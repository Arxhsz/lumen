//! Whether Windows wants to be left alone, so Lumen holds its popups.
use windows::UI::Notifications::{ToastNotificationManager, ToastNotificationMode};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONULL};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUERY_USER_NOTIFICATION_STATE, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect, GWL_STYLE, WS_CAPTION};

/// Do Not Disturb is on. Windows 10 cannot say, and counts as off.
fn do_not_disturb() -> bool {
    ToastNotificationManager::GetDefault()
        .and_then(|manager| manager.NotificationMode())
        .is_ok_and(|mode| mode != ToastNotificationMode::Unrestricted)
}

fn state_is(wanted: QUERY_USER_NOTIFICATION_STATE) -> bool {
    unsafe { SHQueryUserNotificationState() }.is_ok_and(|state| state == wanted)
}

/// A game or a video in front, filling its screen with no title bar.
pub fn filling() -> bool {
    unsafe {
        let front = GetForegroundWindow();
        let mut class = [0u16; 32];
        let length = GetClassNameW(front, &mut class) as usize;
        let desktop = ["Progman", "WorkerW"].contains(&String::from_utf16_lossy(&class[..length]).as_str());
        // A title bar means an ordinary window, however large.
        let titled = GetWindowLongW(front, GWL_STYLE) as u32 & WS_CAPTION.0 == WS_CAPTION.0;
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let screen = MonitorFromWindow(front, MONITOR_DEFAULTTONULL);
        let mut at = RECT::default();
        !front.is_invalid() && !desktop && !titled && GetWindowRect(front, &mut at).is_ok()
            && GetMonitorInfoW(screen, &mut info).as_bool()
            && at.left <= info.rcMonitor.left && at.top <= info.rcMonitor.top
            && at.right >= info.rcMonitor.right && at.bottom >= info.rcMonitor.bottom
    }
}

/// A presentation or a full screen game is up.
pub fn gaming() -> bool {
    state_is(QUNS_PRESENTATION_MODE) || state_is(QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// No notification should appear: a presentation, or Do Not Disturb outside a
/// game. Windows turns that on by itself while you play, which is when a clip
/// being saved is worth hearing about. Sounds have their own switches.
pub fn popups() -> bool {
    let game = || state_is(QUNS_RUNNING_D3D_FULL_SCREEN) || filling();
    crate::config::load().is_ok_and(|s| s.quiet) && (state_is(QUNS_PRESENTATION_MODE) || (do_not_disturb() && !game()))
}

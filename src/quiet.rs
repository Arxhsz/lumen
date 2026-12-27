//! Whether Windows wants to be left alone, so Lumen holds its popups.
use windows::UI::Notifications::{ToastNotificationManager, ToastNotificationMode};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};

/// Do Not Disturb is on. Windows 10 cannot say, and counts as off.
fn do_not_disturb() -> bool {
    ToastNotificationManager::GetDefault()
        .and_then(|manager| manager.NotificationMode())
        .is_ok_and(|mode| mode != ToastNotificationMode::Unrestricted)
}

/// A presentation or a full screen game is up.
pub fn gaming() -> bool {
    let Ok(state) = (unsafe { SHQueryUserNotificationState() }) else { return false };
    state == QUNS_PRESENTATION_MODE || state == QUNS_RUNNING_D3D_FULL_SCREEN
}

/// No notification should appear: Do Not Disturb, a presentation or a full
/// screen game. Sounds have their own switches.
pub fn popups() -> bool {
    crate::config::load().is_ok_and(|s| s.quiet) && (do_not_disturb() || gaming())
}

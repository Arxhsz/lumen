//! Whether Windows wants to be left alone, so Lumen holds its popups and sounds.
use windows::UI::Notifications::{ToastNotificationManager, ToastNotificationMode};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};

/// Do Not Disturb is on. Windows 10 cannot say, and counts as off.
fn do_not_disturb() -> bool {
    ToastNotificationManager::GetDefault()
        .and_then(|manager| manager.NotificationMode())
        .is_ok_and(|mode| mode != ToastNotificationMode::Unrestricted)
}

fn state_is(games: bool) -> bool {
    let Ok(state) = (unsafe { SHQueryUserNotificationState() }) else { return false };
    state == QUNS_PRESENTATION_MODE || games && state == QUNS_RUNNING_D3D_FULL_SCREEN
}

fn wanted() -> bool {
    crate::config::load().is_ok_and(|s| s.quiet)
}

/// No notification should appear: Do Not Disturb, a presentation or a full
/// screen game.
pub fn popups() -> bool {
    wanted() && (do_not_disturb() || state_is(true))
}

/// No sound either. A game keeps its clip sound, the only sign it saved.
pub fn sounds() -> bool {
    wanted() && (do_not_disturb() || state_is(false))
}

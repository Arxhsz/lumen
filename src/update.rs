//! Looks for a newer release on GitHub, and downloads and installs it.
//! Everything comes over HTTPS from this repository's releases, and the
//! installer must match the fingerprint published beside it before it runs.
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows::core::{w, Error, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{OpenMutexW, CREATE_NO_WINDOW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/Arxhsz/lumen/releases";
const INSTALLER: &str = "LumenSetup.exe";

fn failed(why: impl std::fmt::Display) -> Error {
    Error::new(E_FAIL, why.to_string())
}

/// Windows' own downloader, held to one protocol even across redirects.
pub fn curl(protocol: &str, rest: &[&str]) -> Result<String> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let done = Command::new(format!("{system}\\System32\\curl.exe"))
        .args(["-q", "--silent", "--show-error", "--fail", "--proto", protocol, "--proto-redir", protocol, "--connect-timeout", "20", "--max-time", "600"])
        .args(rest)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(failed)?;
    if !done.status.success() {
        return Err(failed(String::from_utf8_lossy(&done.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// "1.4.0" or "v1.4.0" as numbers, and nothing else.
fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.strip_prefix('v').unwrap_or(version).split('.');
    let mut out = [0; 3];
    for part in &mut out {
        *part = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The newest release, if it is newer than this one. GitHub answers
/// `releases/latest` by pointing at the release's tag.
fn newest(releases: &str, protocol: &str) -> Result<Option<String>> {
    let to = curl(protocol, &["--head", "--output", "NUL", "--write-out", "%{redirect_url}", &format!("{releases}/latest")])?;
    let tag = to.trim().rsplit('/').next().unwrap_or_default();
    let found = numbers(tag).ok_or_else(|| failed("There is no release to compare with."))?;
    Ok((Some(found) > numbers(CURRENT)).then(|| tag.trim_start_matches('v').to_string()))
}

fn note_file() -> Result<PathBuf> {
    Ok(crate::config::data_folder()?.join("update.txt"))
}

/// The newer version found last time, if any.
pub fn waiting() -> Option<String> {
    let text = std::fs::read_to_string(note_file().ok()?).ok()?;
    let version = text.lines().next()?.trim().to_string();
    (numbers(&version)? > numbers(CURRENT)?).then_some(version)
}

/// Asks GitHub, and remembers the answer.
pub fn look() -> Result<Option<String>> {
    let found = newest(RELEASES, "=https")?;
    let file = note_file()?;
    match &found {
        Some(version) if waiting().as_ref() != Some(version) => {
            let _ = file.parent().map(std::fs::create_dir_all);
            std::fs::write(file, version).map_err(failed)?;
        }
        Some(_) => {}
        None => drop(std::fs::remove_file(file)),
    }
    Ok(found)
}

/// Downloads the installer for `version` into `folder` and checks it.
fn fetch(releases: &str, protocol: &str, version: &str, folder: &Path) -> Result<PathBuf> {
    numbers(version).ok_or_else(|| failed("That is not a version number."))?;
    std::fs::create_dir_all(folder).map_err(failed)?;
    let from = format!("{releases}/download/v{version}/{INSTALLER}");
    let published = curl(protocol, &["--location", "--max-filesize", "1000", &format!("{from}.sha256")])?;
    let published = published.split_whitespace().next().unwrap_or_default().to_lowercase();
    let file = folder.join(INSTALLER);
    let to = file.to_string_lossy();
    curl(protocol, &["--location", "--max-filesize", "200000000", "--output", &to, &from])?;
    let bytes = std::fs::read(&file).map_err(failed)?;
    let mut hash = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &bytes, &mut hash).ok()? };
    let actual: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if actual != published {
        let _ = std::fs::remove_file(&file);
        return Err(failed("The download does not match its fingerprint, so it was not opened."));
    }
    Ok(file)
}

fn exists(name: PCWSTR) -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name).map(|m| CloseHandle(m)).is_ok() }
}

/// Nobody has touched the PC for five minutes and nothing of Lumen's is busy.
fn idle() -> bool {
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    let away = unsafe { GetLastInputInfo(&mut last).as_bool() && GetTickCount().wrapping_sub(last.dwTime) >= 300_000 };
    away && !busy() && !crate::quiet::gaming()
}

/// Recording, sharing, or a clip or video being edited.
pub fn busy() -> bool {
    crate::record::running() || crate::trim::is_open() || exists(w!("LumenVideoEdit")) || exists(w!("LumenSharing"))
}

/// Held from the start of a download until the installer has taken over.
const INSTALLING: PCWSTR = w!("LumenInstalling");

/// True while one is on its way, so it is not asked for twice.
pub fn installing() -> bool {
    exists(INSTALLING)
}

/// Downloads and starts the installer, which closes this Lumen, puts the new
/// one in place and starts it again (with its window, if `reopen`).
fn install(version: &str, reopen: bool) -> Result<()> {
    let Some(_only) = crate::Single::new(INSTALLING) else { return Ok(()) };
    let home = crate::setup::install_folder()?;
    if !std::env::current_exe().map_err(failed)?.starts_with(&home) {
        return Err(failed("This copy of Lumen is not the installed one."));
    }
    let installer = fetch(RELEASES, "=https", version, &home.join("update"))?;
    Command::new(installer).arg("--update").args(reopen.then_some("app")).spawn().map_err(failed)?;
    // The installer ends this process. Until then, no second download.
    std::thread::sleep(Duration::from_secs(60));
    Ok(())
}

/// The person pressed Update.
pub fn now() {
    if installing() {
        return;
    }
    let done = look().and_then(|found| match found {
        Some(version) => {
            let note = crate::hud::notice(&format!("Downloading Lumen {version}"), "It restarts by itself");
            let done = install(&version, true);
            drop(note);
            done
        }
        None => Ok(()),
    });
    if let Err(error) = done {
        crate::log(&format!("update: {}", error.message()));
        unsafe {
            MessageBoxW(None, &HSTRING::from(format!("Lumen could not update.\n\n{}", error.message())), w!("Lumen"), MB_ICONERROR);
        }
    }
}

/// The check the listener makes now and then. With automatic updates on it
/// waits until the PC is left alone and installs; otherwise it says once that
/// there is a new version.
pub fn check() {
    let Some(_only) = crate::Single::new(w!("LumenUpdater")) else { return };
    // The shared kill words, when an hour has gone by.
    crate::kills::fetch();
    let version = match look() {
        Ok(Some(version)) => version,
        // Asked twice a minute, so being offline is not worth writing down each time.
        _ => return,
    };
    let automatic = || crate::config::load().is_ok_and(|s| s.auto_update);
    tell(&version, automatic());
    if automatic() {
        while !idle() {
            std::thread::sleep(Duration::from_secs(60));
            if !automatic() {
                return;
            }
        }
        if let Err(error) = install(&version, false) {
            crate::log(&format!("update: {}", error.message()));
        }
    }
}

/// A notice for each new version, the first time it is seen.
fn tell(version: &str, installs_itself: bool) {
    let Ok(file) = note_file() else { return };
    if std::fs::read_to_string(&file).is_ok_and(|t| t.lines().nth(1) != Some("told")) {
        let _ = std::fs::write(&file, format!("{version}\ntold"));
        let detail = if installs_itself { "It installs when you are away" } else { "Click to see it" };
        if let Ok(notice) = crate::hud::notice(&format!("Update {version} is ready"), detail) {
            notice.linger(Duration::from_secs(8));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(numbers("v1.10.2"), Some([1, 10, 2]));
        assert!(numbers("v1.10.0") > numbers("1.9.9"));
        assert_eq!(numbers("1.4"), None);
        assert_eq!(numbers("1.4.0\\..\\x"), None);
    }
}

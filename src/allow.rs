//! Permission for the true frame rate (see `trace`): membership of Windows'
//! "Performance Log Users" group. Windows asks for an administrator's say once,
//! and the change counts from the next sign-in. Only done when asked for, and
//! undone by uninstalling if Lumen was what added it.
use std::os::windows::process::CommandExt;
use std::sync::mpsc::Receiver;
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameSamCompatible};
use windows::Win32::Security::*;
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Left in Lumen's folder when the membership is Lumen's doing.
const MARK: &str = "fps-allowed.txt";

#[derive(Clone, Copy, PartialEq)]
pub enum Access {
    On,
    AfterSignIn, // added, and Windows applies it at the next sign-in
    Off,
}

/// The group's identifier, which is the same everywhere (its name is not).
fn group() -> Option<[u8; 68]> {
    let mut sid = [0u8; 68];
    let mut size = sid.len() as u32;
    unsafe { CreateWellKnownSid(WinBuiltinPerfLoggingUsersSid, None, Some(PSID(sid.as_mut_ptr().cast())), &mut size).ok()? };
    Some(sid)
}

/// What Windows calls the group here.
fn group_name() -> Option<String> {
    let mut sid = group()?;
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut named, mut domained) = (256, 256);
    let mut kind = SID_NAME_USE::default();
    unsafe {
        LookupAccountSidW(None, PSID(sid.as_mut_ptr().cast()), Some(PWSTR(name.as_mut_ptr())), &mut named, Some(PWSTR(domain.as_mut_ptr())), &mut domained, &mut kind).ok()?;
    }
    Some(String::from_utf16_lossy(&name[..named as usize]))
}

/// The signed-in account, as DOMAIN\name.
fn account() -> Option<String> {
    let mut name = [0u16; 512];
    let mut length = name.len() as u32;
    unsafe {
        if !GetUserNameExW(NameSamCompatible, Some(PWSTR(name.as_mut_ptr())), &mut length) {
            return None;
        }
    }
    Some(String::from_utf16_lossy(&name[..length as usize]))
}

fn net() -> String {
    let mut folder = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(Some(&mut folder)) } as usize;
    format!("{}\\net.exe", String::from_utf16_lossy(&folder[..length]))
}

/// Whether the group's list, as `net localgroup` prints it, names the account.
fn listed(list: &str, account: &str) -> bool {
    let account = account.to_lowercase();
    let short = account.rsplit('\\').next().unwrap_or_default();
    list.lines().map(|line| line.trim().to_lowercase()).any(|line| line == account || line == short)
}

fn member() -> bool {
    let (Some(group), Some(account)) = (group_name(), account()) else { return false };
    let list = std::process::Command::new(net()).args(["localgroup", &group]).creation_flags(CREATE_NO_WINDOW).output();
    list.is_ok_and(|out| listed(&String::from_utf8_lossy(&out.stdout), &account))
}

pub fn state() -> Access {
    let has = group().is_some_and(|mut sid| {
        let mut yes = Default::default();
        unsafe { CheckTokenMembership(None, PSID(sid.as_mut_ptr().cast()), &mut yes).is_ok() && yes.as_bool() }
    });
    if has {
        Access::On
    } else if member() {
        Access::AfterSignIn
    } else {
        Access::Off
    }
}

/// Runs `net localgroup` as administrator, which makes Windows ask first.
/// True if it was allowed and worked.
fn change(add: bool) -> bool {
    let (Some(group), Some(account)) = (group_name(), account()) else { return false };
    let program = HSTRING::from(net());
    let arguments = HSTRING::from(format!("localgroup \"{group}\" \"{account}\" {}", if add { "/add" } else { "/delete" }));
    let mut how = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        if ShellExecuteExW(&mut how).is_err() || how.hProcess.is_invalid() {
            return false; // said no
        }
        WaitForSingleObject(how.hProcess, INFINITE);
        let mut code = 1;
        let ran = GetExitCodeProcess(how.hProcess, &mut code).is_ok();
        let _ = CloseHandle(how.hProcess);
        ran && code == 0
    }
}

/// Asks Windows to allow it, off the window's thread. Sends how things stand after.
pub fn ask() -> Receiver<Access> {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if !member() && change(true) {
            if let Ok(folder) = crate::config::data_folder() {
                let _ = std::fs::write(folder.join(MARK), "");
            }
        }
        let _ = send.send(state());
    });
    receive
}

/// For uninstalling: takes back what `ask` did, and nothing else.
pub fn undo(folder: &std::path::Path) {
    let mark = folder.join(MARK);
    if mark.exists() {
        change(false);
        let _ = std::fs::remove_file(mark);
    }
}

#[cfg(test)]
mod tests {
    use super::listed;

    #[test]
    fn group_lists() {
        let list = "Alias name     Performance Log Users\nMembers\n\n----\nsam\nWORK\\jo\nThe command completed successfully.\n";
        assert!(listed(list, "PC\\Sam") && listed(list, "WORK\\jo"));
        assert!(!listed(list, "PC\\sa") && !listed(list, "PC\\alex"));
    }
}

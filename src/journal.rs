//! listener.log, with times: when the background part starts and why it stops,
//! so "PrtScn does nothing" has an answer.
//!
//! While it runs, `alive.txt` holds the last time it was seen. A stop that says
//! why removes the file, so finding it at the next start means something ended
//! Lumen without warning.

use std::io::Write;
use std::path::Path;
use windows::Win32::System::SystemInformation::GetLocalTime;

const LOG: &str = "listener.log";
const ALIVE: &str = "alive.txt";

fn now() -> String {
    let t = unsafe { GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn write_to(folder: &Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(folder.join(LOG)) {
        let _ = writeln!(file, "{}  {line}", now());
    }
}

/// Adds a line to the log.
pub fn note(line: &str) {
    if let Ok(folder) = crate::config::data_folder() {
        write_to(&folder, line);
    }
}

fn started_in(folder: &Path) {
    if let Ok(seen) = std::fs::read_to_string(folder.join(ALIVE)) {
        write_to(folder, &format!("the last run ended without warning (ended by another program, crashed or lost power); last seen {seen}"));
    }
    write_to(folder, &format!("Lumen {} started", env!("CARGO_PKG_VERSION")));
    beat_in(folder);
}

fn beat_in(folder: &Path) {
    let _ = std::fs::write(folder.join(ALIVE), now());
}

fn stopped_in(folder: &Path, why: &str) {
    write_to(folder, &format!("stopped: {why}"));
    let _ = std::fs::remove_file(folder.join(ALIVE));
}

/// Whether the background part was running when last heard of.
pub fn running() -> bool {
    crate::config::data_folder().is_ok_and(|f| f.join(ALIVE).exists())
}

pub fn started() {
    if let Ok(folder) = crate::config::data_folder() {
        started_in(&folder);
    }
}

/// Still running. Called every half minute.
pub fn beat() {
    if let Ok(folder) = crate::config::data_folder() {
        beat_in(&folder);
    }
}

pub fn stopped(why: &str) {
    if let Ok(folder) = crate::config::data_folder() {
        stopped_in(&folder, why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_silent_end_is_reported() {
        let folder = std::env::temp_dir().join(format!("lumen-journal-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let log = || std::fs::read_to_string(folder.join(LOG)).unwrap();
        started_in(&folder);
        stopped_in(&folder, "quit from the tray menu");
        started_in(&folder);
        assert!(!log().contains("without warning"));
        started_in(&folder); // the one before never said it stopped
        assert_eq!(log().matches("without warning").count(), 1);
        assert!(log().contains("stopped: quit from the tray menu"));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

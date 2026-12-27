//! Saving to folders on external drives, disk images and NAS shares. A video is
//! written on this PC first, so it is quick and complete, then moved across. If
//! the folder is away it stays here and is tried again until it gets there.
use crate::config::data_folder;
use std::path::{Component, Path, PathBuf};
use windows::core::{w, HSTRING};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

/// Where finished files wait to be moved. Beside each is a `.to` file saying
/// where it belongs.
pub fn waiting() -> Option<PathBuf> {
    data_folder().ok().map(|f| f.join("saving"))
}

fn drive(path: &Path) -> Option<String> {
    match path.components().next()? {
        Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_lowercase()),
        _ => None,
    }
}

/// True for anywhere but the drive Lumen's own data is on.
pub fn elsewhere(folder: &str) -> bool {
    data_folder().is_ok_and(|here| drive(Path::new(folder)) != drive(&here))
}

/// The path to write to for a file that should end up at `target`.
pub fn begin(target: &str) -> String {
    let local = waiting().filter(|_| elsewhere(target) && roomy()).and_then(|folder| {
        std::fs::create_dir_all(&folder).ok()?;
        Some(folder.join(Path::new(target).file_name()?).to_string_lossy().into_owned())
    });
    local.unwrap_or_else(|| {
        let _ = Path::new(target).parent().map(std::fs::create_dir_all);
        target.to_string()
    })
}

/// At least this much free beside Lumen's own data.
const SPARE: u64 = 10 * 1024 * 1024 * 1024;

fn roomy() -> bool {
    let Ok(here) = data_folder() else { return false };
    let mut free = 0u64;
    let asked = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(here.as_path()), Some(&mut free), None, None) };
    asked.is_err() || free >= SPARE
}

/// True if a file of this name is already waiting to be moved.
pub fn queued(target: &str) -> bool {
    waiting().zip(Path::new(target).file_name()).is_some_and(|(folder, name)| folder.join(name).exists())
}

/// One process moves files at a time.
fn turn() -> crate::Single {
    loop {
        if let Some(only) = crate::Single::new(w!("LumenMoving")) {
            return only;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// Moves a finished file to where it belongs. Returns where it is now: the
/// local path if the folder could not be reached.
pub fn finish(written: &str, target: &str) -> String {
    if written == target {
        return target.to_string();
    }
    let _turn = turn();
    // Noted first, so it is tried again even if the PC is switched off mid-copy.
    let _ = std::fs::write(format!("{written}.to"), target);
    deliver(written, target).unwrap_or_else(|why| {
        crate::log(&format!("kept on this PC for now: {why}"));
        written.to_string()
    })
}

fn deliver(written: &str, target: &str) -> std::io::Result<String> {
    let wanted = Path::new(target);
    let folder = wanted.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    // Never over a file that is already there.
    let length = std::fs::metadata(written)?.len();
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let ending = wanted.extension().unwrap_or_default().to_string_lossy();
    let mut free = wanted.to_path_buf();
    for n in 2..100 {
        if std::fs::metadata(&free).map_or(true, |there| there.len() == length) {
            break;
        }
        free = folder.join(format!("{stem} ({n}).{ending}"));
    }
    // Under another name until it is all there.
    let part = format!("{}.{}.part.mp4", free.display(), std::process::id());
    let moved = std::fs::copy(written, &part).and_then(|_| std::fs::rename(&part, &free));
    if moved.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    moved?;
    let _ = std::fs::remove_file(written);
    let _ = std::fs::remove_file(format!("{written}.to"));
    Ok(free.to_string_lossy().into_owned())
}

/// Tries again for everything still waiting. Cheap when nothing is.
pub fn retry() {
    let Some(entries) = waiting().and_then(|f| std::fs::read_dir(f).ok()) else { return };
    let Some(_only) = crate::Single::new(w!("LumenMoving")) else { return };
    for note in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "to")) {
        let written = note.with_extension("").to_string_lossy().into_owned();
        match std::fs::read_to_string(&note) {
            Ok(target) if Path::new(&written).exists() => drop(deliver(&written, target.trim())),
            _ => drop(std::fs::remove_file(&note)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_file_until_it_arrives() {
        let base = std::env::temp_dir().join(format!("lumen-store-test-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let written = base.join("a.mp4").to_string_lossy().into_owned();
        std::fs::write(&written, "video").unwrap();
        // A folder that cannot be made: its parent is a file.
        let blocked = base.join("a.mp4").join("sub").join("a.mp4").to_string_lossy().into_owned();
        assert!(deliver(&written, &blocked).is_err());
        assert!(Path::new(&written).exists());
        let target = base.join("there").join("a.mp4").to_string_lossy().into_owned();
        assert_eq!(deliver(&written, &target).unwrap(), target);
        assert!(!Path::new(&written).exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "video");
        // A different file of the same name is left alone.
        std::fs::write(&written, "another one").unwrap();
        assert!(deliver(&written, &target).unwrap().ends_with("a (2).mp4"));
        let _ = std::fs::remove_dir_all(base);
    }
}

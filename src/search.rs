//! Finds screenshots by the words in them. Windows' own text reader does the
//! work, on this PC, once per picture; what it read is kept in one small file.
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};

/// True for a picture kept only in the cloud: reading it would download it.
pub fn online_only(path: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    // Offline, or fetched when its data is asked for.
    std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & (0x1000 | 0x0040_0000) != 0)
}

/// Path to (file size when read, the words in lower case).
pub type Index = HashMap<String, (u64, String)>;

fn file() -> Option<std::path::PathBuf> {
    crate::setup::install_folder().ok().map(|f| f.join("search-index.txt"))
}

pub fn load() -> Index {
    let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (path, bytes, words) = (parts.next()?, parts.next()?, parts.next()?);
            Some((path.to_string(), (bytes.parse().ok()?, words.to_string())))
        })
        .collect()
}

pub fn save(index: &Index) {
    let Some(file) = file() else { return };
    let text: String = index.iter().map(|(path, (bytes, words))| format!("{path}\t{bytes}\t{words}\n")).collect();
    let _ = file.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(file, text);
}

pub fn forget() {
    if let Some(file) = file() {
        let _ = std::fs::remove_file(file);
    }
}

/// Reads the pictures one by one, out of the way. The channel closes when done.
pub fn read(todo: Vec<(String, u64)>) -> Receiver<(String, u64, String)> {
    let (send, receive) = channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            // Behind whatever else the PC is doing, a game above all.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
        for (path, bytes) in todo {
            let words = crate::image::Shot::load(&path).and_then(|shot| shot.read_text()).unwrap_or_default();
            let words = words.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
            if send.send((path, bytes, words)).is_err() {
                break;
            }
        }
    });
    receive
}

/// True when every word asked for is somewhere in `text`.
pub fn matches(query: &str, text: &str) -> bool {
    query.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

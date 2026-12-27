//! Finds screenshots by the words in them. Windows' own text reader does the
//! work, on this PC, once per picture; what it read is kept in one small file.
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use crate::objects::{Model, OTHERS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThread, ReleaseMutex, SetPriorityClass, SetThreadPriority, WaitForSingleObject,
    PROCESS_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_LOWEST,
};

/// True for a picture kept only in the cloud: reading it would download it.
pub fn online_only(path: &str) -> bool {
    use std::os::windows::fs::MetadataExt;
    // Offline, or fetched when its data is asked for.
    std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & (0x1000 | 0x0040_0000) != 0)
}

/// Path to (file size when read, the words in lower case).
pub type Index = HashMap<String, (u64, String)>;

fn file() -> Option<std::path::PathBuf> {
    crate::config::data_folder().ok().map(|f| f.join("search-index.txt"))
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

/// Held while an index file is rewritten, since the app and the background
/// reader both add to it.
struct Turn(HANDLE);

impl Turn {
    fn take() -> Option<Turn> {
        unsafe {
            let lock = CreateMutexW(None, false, w!("LumenIndexFile")).ok()?;
            WaitForSingleObject(lock, 5000);
            Some(Turn(lock))
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Written aside and swapped in, so a reader never sees half a file.
fn replace(file: &std::path::Path, text: String) {
    let _ = file.parent().map(std::fs::create_dir_all);
    let half = file.with_extension("new");
    if std::fs::write(&half, text).is_ok() {
        let _ = std::fs::rename(&half, file);
    }
}

pub fn save(index: &Index) {
    let Some(file) = file() else { return };
    let _turn = Turn::take();
    // Added to what is already there; pictures that are gone are dropped.
    let mut all = load();
    all.extend(index.iter().map(|(path, entry)| (path.clone(), entry.clone())));
    let text: String = all
        .iter()
        .filter(|(path, _)| std::path::Path::new(path).exists())
        .map(|(path, (bytes, words))| format!("{path}\t{bytes}\t{words}\n"))
        .collect();
    replace(&file, text);
}

pub fn forget() {
    if let Some(file) = file() {
        let _ = std::fs::remove_file(file);
    }
}

/// Path to (file size when looked at, the model's description of the picture).
pub type Sights = HashMap<String, (u64, Vec<f32>)>;

fn sights_file() -> Option<std::path::PathBuf> {
    crate::config::data_folder().ok().map(|f| f.join("object-index.txt"))
}

pub fn load_sights() -> Sights {
    let text = sights_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let (path, bytes, hex) = (parts.next()?, parts.next()?, parts.next()?);
            let values = (0..hex.len() / 4)
                .map(|i| Some(u16::from_str_radix(hex.get(i * 4..i * 4 + 4)?, 16).ok()? as i16 as f32 / 32767.0))
                .collect::<Option<Vec<_>>>()?;
            Some((path.to_string(), (bytes.parse().ok()?, values)))
        })
        .collect()
}

pub fn save_sights(sights: &Sights) {
    let Some(file) = sights_file() else { return };
    let _turn = Turn::take();
    let mut all = load_sights();
    all.extend(sights.iter().map(|(path, entry)| (path.clone(), entry.clone())));
    let mut text = String::new();
    for (path, (bytes, values)) in all.iter().filter(|(path, _)| std::path::Path::new(path).exists()) {
        text += &format!("{path}\t{bytes}\t");
        for v in values {
            text += &format!("{:04x}", (v * 32767.0).round() as i16 as u16);
        }
        text.push('\n');
    }
    replace(&file, text);
}

pub fn forget_sights() {
    if let Some(file) = sights_file() {
        let _ = std::fs::remove_file(file);
    }
}

pub enum Job {
    /// Read the words in a picture, look at what is in it, or both.
    Picture { path: String, bytes: u64, read: bool, look: bool },
    Ask(String),
}

pub enum Found {
    Picture { path: String, bytes: u64, words: Option<String>, sight: Option<Vec<f32>> },
    /// What was asked for, described by the model, with the everyday things to weigh it against.
    Asked { query: String, asked: Vec<Vec<f32>>, others: Vec<Vec<f32>> },
    /// The model would not run on this PC.
    NoModel,
}

/// A thread that does the slow work, out of the way. It ends by itself after a
/// minute with nothing to do, which gives the model's memory back.
pub fn worker() -> (Sender<Job>, Receiver<Found>) {
    let (send_job, jobs) = channel::<Job>();
    let (send, found) = channel();
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            // Behind whatever else the PC is doing, a game above all.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
        let mut model: Option<(Model, Vec<Vec<f32>>)> = None;
        let mut broken = false;
        let mut pictures = VecDeque::new();
        let mut question = None;
        loop {
            if pictures.is_empty() && question.is_none() {
                match jobs.recv_timeout(Duration::from_secs(60)) {
                    Ok(Job::Ask(q)) => question = Some(q),
                    Ok(job) => pictures.push_back(job),
                    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
                }
            }
            loop {
                match jobs.try_recv() {
                    Ok(Job::Ask(q)) => question = Some(q), // only the latest matters
                    Ok(job) => pictures.push_back(job),
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                }
            }
            let wants_model = question.is_some() || matches!(pictures.front(), Some(Job::Picture { look: true, .. }));
            if wants_model && model.is_none() && !broken {
                let loaded = Model::load().and_then(|m| {
                    let others = OTHERS.iter().map(|w| m.words(w)).collect::<windows::core::Result<Vec<_>>>()?;
                    Ok((m, others))
                });
                match loaded {
                    Ok(ready) => model = Some(ready),
                    Err(error) => {
                        crate::log(&format!("object search: {}", error.message()));
                        broken = true;
                        let _ = send.send(Found::NoModel);
                    }
                }
            }
            let done = if let Some(query) = question.take() {
                let Some((model, others)) = &model else {
                    let _ = send.send(Found::NoModel);
                    continue;
                };
                let asked: Vec<_> = [format!("a photo of a {query}"), query.clone()].iter().filter_map(|w| model.words(w).ok()).collect();
                Found::Asked { query, asked, others: others.clone() }
            } else if let Some(Job::Picture { path, bytes, read, look }) = pictures.pop_front() {
                let (words, sight) = study(&path, read, model.as_ref().filter(|_| look).map(|m| &m.0));
                Found::Picture { path, bytes, words, sight }
            } else {
                continue;
            };
            if send.send(done).is_err() {
                break;
            }
        }
    });
    (send_job, found)
}

/// Reads the words in a picture and, given the model, looks at what is in it.
fn study(path: &str, read: bool, model: Option<&Model>) -> (Option<String>, Option<Vec<f32>>) {
    let shot = crate::image::Shot::load(path).ok();
    let words = read.then(|| {
        let text = shot.as_ref().and_then(|s| s.read_text().ok()).unwrap_or_default();
        text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    });
    let sight = model.and_then(|m| {
        let s = shot.as_ref()?;
        m.picture(&s.pixels, s.width as usize, s.height as usize).ok()
    });
    (words, sight)
}

/// Screenshots in the folder and one level below that could be read, with sizes.
fn pictures(folder: &std::path::Path, deeper: bool, into: &mut Vec<(String, u64)>) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            if deeper {
                pictures(&path, false, into);
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) {
            if let Ok(info) = entry.metadata() {
                into.push((path.to_string_lossy().into_owned(), info.len()));
            }
        }
    }
}

/// `--index`: reads screenshots that are new since last time, quietly in the
/// background, saves what it learned and ends. Only one of these runs at once.
pub fn background() -> windows::core::Result<()> {
    unsafe {
        let _only = CreateMutexW(None, false, w!("LumenIndexer"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Ok(()); // the one running looks again before it ends
        }
        // Low on the processor, the disk and memory: a game comes first.
        let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
    }
    let mut model = None;
    let mut tried = std::collections::HashSet::new();
    loop {
        let settings = crate::config::load()?;
        let (read, look) = (settings.search, settings.objects);
        if !read && !look {
            return Ok(());
        }
        let mut found = Vec::new();
        pictures(std::path::Path::new(&settings.pictures), true, &mut found);
        let (mut index, mut sights) = (load(), load_sights());
        let todo: Vec<(String, u64, bool, bool)> = found
            .into_iter()
            .map(|(path, bytes)| {
                let unread = read && index.get(&path).is_none_or(|e| e.0 != bytes);
                let unseen = look && sights.get(&path).is_none_or(|e| e.0 != bytes);
                (path, bytes, unread, unseen)
            })
            .filter(|t| (t.2 || t.3) && !tried.contains(&t.0) && !online_only(&t.0))
            .take(20) // saved in batches, and the settings looked at again between
            .collect();
        if todo.is_empty() {
            return Ok(());
        }
        if look && model.is_none() {
            model = Model::load().ok();
        }
        for (path, bytes, unread, unseen) in todo {
            let (words, sight) = study(&path, unread, model.as_ref().filter(|_| unseen));
            if let Some(words) = words {
                index.insert(path.clone(), (bytes, words));
            }
            if let Some(sight) = sight {
                sights.insert(path.clone(), (bytes, sight));
            }
            tried.insert(path);
        }
        if read {
            save(&index);
        }
        if look {
            save_sights(&sights);
        }
    }
}

/// True when every word asked for is somewhere in `text`.
pub fn matches(query: &str, text: &str) -> bool {
    query.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

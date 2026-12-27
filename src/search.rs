//! Finds screenshots by the words in them. Windows' own text reader does the
//! work, on this PC, once per picture; what it read is kept in one small file.
use std::collections::HashMap;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use crate::objects::{Model, OTHERS};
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

/// Path to (file size when looked at, the model's description of the picture).
pub type Sights = HashMap<String, (u64, Vec<f32>)>;

fn sights_file() -> Option<std::path::PathBuf> {
    crate::setup::install_folder().ok().map(|f| f.join("object-index.txt"))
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
    let mut text = String::new();
    for (path, (bytes, values)) in sights {
        text += &format!("{path}\t{bytes}\t");
        for v in values {
            text += &format!("{:04x}", (v * 32767.0).round() as i16 as u16);
        }
        text.push('\n');
    }
    let _ = file.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(file, text);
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
                let shot = crate::image::Shot::load(&path).ok();
                let words = read.then(|| {
                    let text = shot.as_ref().and_then(|s| s.read_text().ok()).unwrap_or_default();
                    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
                });
                let sight = shot.as_ref().filter(|_| look).and_then(|s| {
                    model.as_ref()?.0.picture(&s.pixels, s.width as usize, s.height as usize).ok()
                });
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

/// True when every word asked for is somewhere in `text`.
pub fn matches(query: &str, text: &str) -> bool {
    query.to_lowercase().split_whitespace().all(|word| text.contains(word))
}

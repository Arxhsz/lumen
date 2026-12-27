//! Sharing a clip as a link that stops working after a while.
//!
//! The file is encrypted here (AES-256-GCM, a new random key every time) and
//! stored in the `lumen-share` repository of the GitHub account that `gh` is
//! signed in to. The key is only in the part of the link after `#`, which
//! browsers never send to any server. Each share is a branch of its own with no
//! history, so removing the branch takes the clip down. GitHub may keep the
//! unreachable (still encrypted) data for a while.
//!
//! GitHub is only ever reached through `gh`, so this program never handles the
//! sign-in token.
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{h, w, Result, HSTRING};
use windows::Media::MediaProperties::{MediaEncodingProfile, VideoEncodingQuality};
use windows::Media::Transcoding::MediaTranscoder;
use windows::Storage::{CreationCollisionOption, StorageFile, StorageFolder};
use windows_future::AsyncStatus;
use windows::Win32::Foundation::{E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Threading::{CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONQUESTION, MB_TOPMOST, MB_YESNO};

const REPOSITORY: &str = "lumen-share";
const DESCRIPTION: &str = "Opens encrypted, temporary clips shared from Lumen";
const LASTS: u64 = 240; // every link works for four minutes
const SIGN_IN: &str = "Sharing uses your GitHub account. Install GitHub CLI from cli.github.com, run gh auth login, then share again.";
/// The page that opens the links, built into the program.
const PAGE: [(&str, &[u8]); 6] = [
    ("index.html", include_bytes!("../share-page/index.html")),
    ("view.js", include_bytes!("../share-page/view.js")),
    ("style.css", include_bytes!("../share-page/style.css")),
    ("logo.png", include_bytes!("../share-page/logo.png")),
    ("README.md", include_bytes!("../share-page/README.md")),
    (".nojekyll", include_bytes!("../share-page/.nojekyll")),
];
const CHUNK: usize = 16 * 1024 * 1024;
/// Nothing bigger than this goes up.
const LARGEST: u64 = 400 * 1024 * 1024;
/// Videos heavier than this are copied at `LIGHT` first: far less to upload.
const HEAVY: f64 = 11_000_000.0; // bits a second
const LIGHT: f64 = 8_000_000.0;
const AT_ONCE: usize = 3; // pieces on their way together

/// "Stop" pressed on the card of this share.
static STOP: AtomicBool = AtomicBool::new(false);
/// "Stop all links", pressed in another program. Held by the one sharing.
static STOP_ALL: OnceLock<isize> = OnceLock::new();

fn stop_all_name() -> windows::core::PCWSTR {
    w!("LumenShareStop")
}

/// Makes this program listen for "Stop all links".
pub fn listen_for_stop() {
    if let Ok(event) = unsafe { CreateEventW(None, true, false, stop_all_name()) } {
        let _ = STOP_ALL.set(event.0 as isize);
    }
}

/// Stops the share this program is making.
pub fn cancel() {
    STOP.store(true, Ordering::Relaxed);
}

pub fn cancelled() -> bool {
    STOP.load(Ordering::Relaxed)
        || STOP_ALL.get().is_some_and(|&e| unsafe { WaitForSingleObject(HANDLE(e as _), 0) } == WAIT_OBJECT_0)
}

/// Stops any share still on its way up, in whichever program is doing it.
/// True if there was one.
pub fn cancel_all() -> bool {
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, stop_all_name()) else { return false };
        let _ = SetEvent(event);
        let _ = windows::Win32::Foundation::CloseHandle(event);
        true
    }
}

/// A smaller copy on its way up: not encrypted, so it never outlives the share.
struct Temporary(String);

impl Drop for Temporary {
    fn drop(&mut self) {
        // Windows can hold it a moment after the transcoder is done with it.
        for _ in 0..20 {
            if std::fs::remove_file(&self.0).is_ok() || !std::path::Path::new(&self.0).exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Removes copies left by a share that was cut off, say by the PC shutting down.
pub fn sweep() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        // An hour old, so one being uploaded now is left alone.
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a.as_secs() > 3600));
        if old && name.starts_with("lumen-share") && name.ends_with(".mp4") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn failed(message: impl AsRef<str>) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, message.as_ref())
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// GitHub's own command line program.
fn gh() -> Command {
    // A program started before gh was installed does not have it on its path yet.
    let installed = std::env::var("ProgramFiles").map(|p| format!("{p}\\GitHub CLI\\gh.exe"));
    Command::new(installed.ok().filter(|p| std::path::Path::new(p).exists()).unwrap_or_else(|| "gh".into()))
}

/// Who sharing is signed in as.
pub enum Account {
    Missing, // GitHub's program is not on this PC
    Out,
    In(String),
}

/// Asks GitHub's program; this takes a moment, so not from a window's thread.
pub fn account() -> Account {
    match gh().args(["api", "user", "--jq", ".login"]).creation_flags(0x0800_0000).output() {
        Err(_) => Account::Missing,
        Ok(answer) => match String::from_utf8_lossy(&answer.stdout).trim() {
            name if answer.status.success() && !name.is_empty() => Account::In(name.to_string()),
            _ => Account::Out,
        },
    }
}

/// Makes sure there is a GitHub sign-in, opening GitHub's own if not. Lumen
/// never sees the password. False if the person closed it.
pub fn sign_in() -> Result<bool> {
    let quiet = |args: &[&str]| gh().args(args).creation_flags(0x0800_0000).output();
    let status = quiet(&["auth", "status", "--hostname", "github.com"])
        .map_err(|_| failed("Sharing needs the GitHub CLI. Get it from cli.github.com, then try again."))?;
    if status.status.success() {
        return Ok(true);
    }
    // Its own window, to show the code to type on GitHub.
    let done = gh()
        .args(["auth", "login", "--hostname", "github.com", "--git-protocol", "https", "--web"])
        .creation_flags(0x0000_0010)
        .status()
        .map_err(|e| failed(e.to_string()))?;
    Ok(done.success())
}

/// What a share is doing just now.
pub enum Step {
    SettingUp,
    Preparing,
    /// Bytes of the file that have gone up, out of how many.
    Sending(u64, u64),
    Finishing,
}

/// Runs `gh api` and returns what `pick` selects from the answer.
fn api(method: &str, path: &str, body: Option<&str>, pick: &str) -> Result<String> {
    api_watched(method, path, body, pick, &mut |_| {})
}

/// `api`, saying how much of the body has been handed over. `gh` passes it on
/// as it reads it rather than holding it all, so this follows the upload.
fn api_watched(method: &str, path: &str, body: Option<&str>, pick: &str, sent: &mut dyn FnMut(usize)) -> Result<String> {
    let mut command = gh();
    command.args(["api", "-X", method, path]).creation_flags(0x0800_0000); // no console window
    if !pick.is_empty() {
        command.args(["--jq", pick]);
    }
    if body.is_some() {
        command.args(["--input", "-"]).stdin(Stdio::piped());
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failed(SIGN_IN))?;
    let mut broken = None;
    if let (Some(body), Some(mut input)) = (body, child.stdin.take()) {
        let mut done = 0;
        for slice in body.as_bytes().chunks(64 * 1024) {
            // If gh gave up early, why it did is more use than the broken pipe.
            if let Err(error) = input.write_all(slice) {
                broken = Some(error);
                break;
            }
            done += slice.len();
            sent(done);
            // Only uploads give up when asked; taking links down never does.
            if body.len() > 1 << 20 && cancelled() {
                let _ = child.kill();
                break;
            }
        }
    }
    while body.is_some_and(|b| b.len() > 1 << 20) && matches!(child.try_wait(), Ok(None)) {
        if cancelled() {
            let _ = child.kill();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let output = child.wait_with_output().map_err(|e| failed(e.to_string()))?;
    if !output.status.success() {
        return Err(failed(format!("GitHub said: {}", String::from_utf8_lossy(&output.stderr).trim())));
    }
    if let Some(error) = broken {
        return Err(failed(error.to_string()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Base64 in the web-safe alphabet if `url`, else the ordinary one with padding.
fn base64(data: &[u8], url: bool) -> String {
    let letters: &[u8; 64] = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::with_capacity(data.len() / 3 * 4 + 4);
    for group in data.chunks(3) {
        let bits = group.iter().enumerate().fold(0u32, |all, (i, &b)| all | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= group.len() {
                out.push(letters[(bits >> (18 - 6 * i)) as usize & 63] as char);
            } else if !url {
                out.push('=');
            }
        }
    }
    out
}

fn random(bytes: &mut [u8]) -> Result<()> {
    unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok() }
}

/// Encrypts one piece. Its number is the nonce, which is safe because the key
/// is used for this one share only, and its number and the total are sealed in
/// so pieces cannot be swapped or dropped.
fn seal(key: &[u8; 32], index: u32, count: u32, plain: &[u8]) -> Result<Vec<u8>> {
    unsafe {
        let mut handle = BCRYPT_KEY_HANDLE::default();
        BCryptGenerateSymmetricKey(BCRYPT_AES_GCM_ALG_HANDLE, &mut handle, None, key, 0).ok()?;
        let mut nonce = [0u8; 12];
        nonce[8..].copy_from_slice(&index.to_be_bytes());
        let mut extra = [0u8; 8];
        extra[..4].copy_from_slice(&index.to_be_bytes());
        extra[4..].copy_from_slice(&count.to_be_bytes());
        let mut tag = [0u8; 16];
        let info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
            cbSize: size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
            dwInfoVersion: 1,
            pbNonce: nonce.as_mut_ptr(),
            cbNonce: nonce.len() as u32,
            pbAuthData: extra.as_mut_ptr(),
            cbAuthData: extra.len() as u32,
            pbTag: tag.as_mut_ptr(),
            cbTag: tag.len() as u32,
            ..Default::default()
        };
        let mut sealed = vec![0u8; plain.len()];
        let mut written = 0;
        let result = BCryptEncrypt(
            handle, Some(plain), Some((&info as *const BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO).cast()),
            None, Some(&mut sealed), &mut written, BCRYPT_FLAGS(0),
        )
        .ok();
        let _ = BCryptDestroyKey(handle);
        result?;
        sealed.extend_from_slice(&tag);
        Ok(sealed)
    }
}

/// A lighter H.264 copy when the video is heavy, too big to share, or in a
/// format many browsers cannot play. `None` if the file is fine as it is, or if
/// this PC cannot make the copy and the original is small enough to send.
fn web_copy(path: &str, progress: &mut dyn FnMut(Step)) -> Result<Option<Temporary>> {
    let size = std::fs::metadata(path).map_err(|e| failed(format!("The video could not be opened: {e}")))?.len();
    let made = lighter(path, size, progress).or_else(|error| {
        if cancelled() {
            return Err(error);
        }
        // Windows' video tools cannot open some places, a NAS among them: try
        // again with a copy on this PC, removed once the smaller one is made.
        crate::log(&format!("working from a copy on this PC: {}", error.message()));
        progress(Step::Preparing);
        let here = Temporary(std::env::temp_dir().join(format!("lumen-share-source-{}.mp4", std::process::id())).to_string_lossy().into_owned());
        std::fs::copy(path, &here.0).map_err(|e| failed(format!("The video could not be copied to this PC: {e}")))?;
        lighter(&here.0, size, progress)
    });
    match made {
        // Some PCs refuse Windows' video tools a file that opens fine otherwise.
        Err(error) if size <= LARGEST && !cancelled() => {
            crate::log(&format!("sharing the original, no smaller copy: {}", error.message()));
            Ok(None)
        }
        made => made,
    }
}

fn lighter(path: &str, size: u64, progress: &mut dyn FnMut(Step)) -> Result<Option<Temporary>> {
    let source = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.get()?;
    let profile = MediaEncodingProfile::CreateFromFileAsync(&source)?.get()?;
    // The file's own properties give the picture's real size; the codec's
    // reports it rounded up to whole blocks, which leaves a black edge.
    let properties = source.Properties()?.GetVideoPropertiesAsync()?.get()?;
    let seconds = (properties.Duration()?.Duration as f64 / 1e7).max(1.0);
    let plays = profile.Video()?.Subtype()?.to_string().eq_ignore_ascii_case("H264") && size <= LARGEST;
    if plays && size as f64 * 8.0 / seconds <= HEAVY {
        return Ok(None);
    }
    // Aim well under the limit, sound included.
    let bitrate = ((LARGEST as f64 * 0.85 * 8.0 / seconds) - 200_000.0).clamp(0.0, LIGHT) as u32;
    if bitrate < 600_000 {
        return Err(failed("This video is too long to share. Trim it or record a shorter one."));
    }
    progress(Step::Preparing);
    copy_at(&source, properties.Width()?, properties.Height()?, bitrate).map(Some)
}

fn copy_at(source: &StorageFile, width: u32, height: u32, bitrate: u32) -> Result<Temporary> {
    let (width, height) = crate::config::fit((width, height), 1080);
    let wanted = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)?;
    wanted.Video()?.SetWidth(width)?;
    wanted.Video()?.SetHeight(height)?;
    wanted.Video()?.SetBitrate(bitrate)?;
    let temp = std::env::temp_dir();
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(temp.to_string_lossy().trim_end_matches('\\')))?.get()?;
    let file = folder
        .CreateFileAsync(h!("lumen-share.mp4"), CreationCollisionOption::GenerateUniqueName)?
        .get()?;
    let copy = Temporary(file.Path()?.to_string()); // removed however this ends
    let transcoder = MediaTranscoder::new()?;
    transcoder.SetHardwareAccelerationEnabled(true)?; // the graphics chip, where it can
    let job = transcoder.PrepareFileTranscodeAsync(source, &file, &wanted)?.get()?;
    if !job.CanTranscode()? {
        return Err(failed("Windows could not make a smaller copy of this video."));
    }
    let work = job.TranscodeAsync()?;
    while work.Status()? == AsyncStatus::Started {
        if cancelled() {
            work.Cancel()?;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    if work.Status()? != AsyncStatus::Completed {
        return Err(failed("Windows could not make a smaller copy of this video."));
    }
    Ok(copy)
}

fn record_file() -> Result<std::path::PathBuf> {
    Ok(crate::config::data_folder()?.join("shares.txt"))
}

/// The shares this PC made: (branch, when it ends).
fn shares() -> Vec<(String, u64)> {
    let text = record_file().ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ').and_then(|(b, e)| Some((b.to_string(), e.parse().ok()?)))).collect()
}

fn remember(list: &[(String, u64)]) -> Result<()> {
    let text: String = list.iter().map(|(b, e)| format!("{b} {e}\n")).collect();
    let path = record_file()?;
    let _ = path.parent().map(std::fs::create_dir_all);
    std::fs::write(path, text).map_err(|e| failed(e.to_string()))
}

/// Which files were made into links and when. Only names and times are kept:
/// never the link or its key.
fn history_file() -> Result<std::path::PathBuf> {
    Ok(crate::config::data_folder()?.join("links.txt"))
}

/// Newest first: (seconds since 1970, file).
pub fn history() -> Vec<(u64, String)> {
    let text = history_file().ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let mut all: Vec<_> = text.lines().filter_map(|l| l.split_once('\t').and_then(|(t, f)| Some((t.parse().ok()?, f.to_string())))).collect();
    all.reverse();
    all
}

pub fn note(path: &str) {
    let mut all = history();
    all.truncate(8); // the Links page holds nine
    all.reverse();
    all.push((now(), path.to_string()));
    let text: String = all.iter().map(|(time, file)| format!("{time}\t{file}\n")).collect();
    if let Ok(file) = history_file() {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, text);
    }
}

pub fn clear_history() {
    if let Ok(file) = history_file() {
        let _ = std::fs::remove_file(file);
    }
}

/// How long a link lasts, in seconds.
pub const fn lasts() -> u64 {
    LASTS
}

/// Makes sure the account has the page that links open on. The first time, asks
/// before creating anything. Returns false if the person said no.
fn set_up(login: &str, who: &str, progress: &mut dyn FnMut(Step)) -> Result<bool> {
    let repo = format!("repos/{login}/{REPOSITORY}");
    if api("GET", &format!("{repo}/pages"), None, ".status").is_ok() {
        // An old page still opens links, so failing here is no reason to stop.
        let _ = bring_up_to_date(&repo, who);
        return Ok(true);
    }
    match api("GET", &repo, None, ".description") {
        // Never publish a repository that is there for something else.
        Ok(description) if description != DESCRIPTION => {
            return Err(failed("You already have a repository called lumen-share that Lumen did not make. Rename it to share."));
        }
        Ok(_) => {}
        Err(_) => {
            let question = HSTRING::from(format!(
                "To share, Lumen will create a public repository called lumen-share on your GitHub account ({login}).\n\n\
                 Clips are encrypted before they leave this PC. Others can see when you share and how big it is, not what it is.\n\nCreate it?"
            ));
            if unsafe { MessageBoxW(None, &question, w!("Lumen"), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST) } != IDYES {
                return Ok(false);
            }
            let body = format!("{{\"name\":\"{REPOSITORY}\",\"description\":\"{DESCRIPTION}\"}}");
            api("POST", "user/repos", Some(&body), ".name")?;
        }
    }
    progress(Step::SettingUp);
    for (name, contents) in PAGE {
        let path = format!("{repo}/contents/{name}");
        if api("GET", &path, None, ".sha").is_err() {
            let body = format!(
                "{{\"message\":\"Share page\",\"content\":\"{}\",\"author\":{who},\"committer\":{who}}}",
                base64(contents, false)
            );
            api("PUT", &path, Some(&body), ".content.sha")?;
        }
    }
    let branch = api("GET", &repo, None, ".default_branch")?;
    let source = format!("{{\"source\":{{\"branch\":\"{branch}\",\"path\":\"/\"}}}}");
    api("POST", &format!("{repo}/pages"), Some(&source), ".html_url")?;
    // The first build takes a little while; wait so the first link works.
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_secs(3));
        if api("GET", &format!("{repo}/pages"), None, ".status").is_ok_and(|s| s == "built") {
            break;
        }
    }
    Ok(true)
}

/// Replaces page files that have changed since they were uploaded.
fn bring_up_to_date(repo: &str, who: &str) -> Result<()> {
    if api("GET", repo, None, ".description")? != DESCRIPTION {
        return Ok(());
    }
    for (name, contents) in PAGE {
        if ![".html", ".js", ".css"].iter().any(|end| name.ends_with(end)) {
            continue;
        }
        let path = format!("{repo}/contents/{name}");
        let ours: Vec<u8> = contents.iter().copied().filter(|&b| b != b'\r').collect();
        let ours = base64(&ours, false);
        let theirs: String = api("GET", &path, None, ".content")?.split_whitespace().collect();
        if theirs != ours {
            let sha = api("GET", &path, None, ".sha")?;
            let body = format!("{{\"message\":\"Share page\",\"content\":\"{ours}\",\"sha\":\"{sha}\",\"author\":{who},\"committer\":{who}}}");
            api("PUT", &path, Some(&body), ".content.sha")?;
        }
    }
    Ok(())
}

struct Upload {
    key: [u8; 32],
    name: String,
    count: u32,
    expires: u64,
    entries: Vec<String>,
}

/// One encrypted piece, sent as a git blob. Returns its entry in the tree.
fn send(repo: &str, key: &[u8; 32], index: u32, count: u32, plain: &[u8], sent: &mut dyn FnMut(f64)) -> Result<String> {
    let body = format!("{{\"encoding\":\"base64\",\"content\":\"{}\"}}", base64(&seal(key, index, count, plain)?, false));
    let path = format!("{repo}/git/blobs");
    let mut tries = 0;
    let blob = loop {
        if cancelled() {
            return Err(failed("Stopped"));
        }
        match api_watched("POST", &path, Some(&body), ".sha", &mut |n| sent(n as f64 / body.len() as f64)) {
            Ok(blob) => break blob,
            // A dropped connection should not waste everything sent so far.
            Err(_) if tries < 2 => std::thread::sleep(std::time::Duration::from_secs(1 + 4 * tries)),
            Err(error) => return Err(error),
        }
        tries += 1;
    };
    Ok(format!("{{\"path\":\"{index}\",\"mode\":\"100644\",\"type\":\"blob\",\"sha\":\"{blob}\"}}"))
}

/// Sends the file up in encrypted pieces, a few at once.
fn upload(repo: &str, path: &str, video: bool, progress: &mut dyn FnMut(Step)) -> Result<Upload> {
    let io = |e: std::io::Error| failed(e.to_string());
    let size = std::fs::metadata(path).map_err(io)?.len();
    if size == 0 || size > LARGEST {
        return Err(failed("This file is too big to share."));
    }
    let mut key = [0u8; 32];
    let mut name = [0u8; 16];
    random(&mut key)?;
    random(&mut name)?;
    let name: String = name.iter().map(|b| format!("{b:02x}")).collect();

    // Piece 0 says what it is and when it ends; the rest is the file.
    let parts = size.div_ceil(CHUNK as u64) as u32;
    let count = parts + 1;
    let next = AtomicUsize::new(0);
    let gave_up = AtomicBool::new(false);
    // Bytes of the file gone up, counted per piece.
    let gone: Vec<AtomicU64> = (0..parts).map(|_| AtomicU64::new(0)).collect();

    let work = || -> Result<Vec<(u32, String)>> {
        let mut file = std::fs::File::open(path).map_err(io)?;
        let mut piece = Vec::new();
        let mut made = Vec::new();
        while !gave_up.load(Ordering::Relaxed) {
            let at = next.fetch_add(1, Ordering::Relaxed) as u32;
            if at >= parts {
                break;
            }
            piece.clear();
            file.seek(SeekFrom::Start(at as u64 * CHUNK as u64)).map_err(io)?;
            (&mut file).take(CHUNK as u64).read_to_end(&mut piece).map_err(io)?;
            let length = piece.len() as u64;
            // The last of a piece counts only once GitHub has said it arrived.
            let entry = send(repo, &key, at + 1, count, &piece, &mut |part| {
                gone[at as usize].store((length as f64 * 0.95 * part) as u64, Ordering::Relaxed)
            });
            match entry {
                Ok(entry) => made.push((at, entry)),
                Err(error) => {
                    gave_up.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
            gone[at as usize].store(length, Ordering::Relaxed);
        }
        Ok(made)
    };

    let mut pieces = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..AT_ONCE.min(parts as usize)).map(|_| scope.spawn(&work)).collect();
        while !workers.iter().all(|w| w.is_finished()) {
            progress(Step::Sending(gone.iter().map(|g| g.load(Ordering::Relaxed)).sum(), size));
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        let mut pieces = Vec::new();
        for worker in workers {
            pieces.extend(worker.join().map_err(|_| failed("It stopped unexpectedly"))??);
        }
        Ok::<_, windows::core::Error>(pieces)
    })?;
    if cancelled() || pieces.len() != parts as usize {
        return Err(failed("Stopped"));
    }
    pieces.sort_by_key(|p| p.0);
    let mut entries: Vec<String> = pieces.into_iter().map(|p| p.1).collect();
    progress(Step::Sending(size, size));
    progress(Step::Finishing);
    // Written last, so the time starts when the link is ready.
    let expires = now() + LASTS;
    let mut about = vec![video as u8];
    about.extend_from_slice(&expires.to_be_bytes());
    entries.insert(0, send(repo, &key, 0, count, &about, &mut |_| {})?);
    Ok(Upload { key, name, count, expires, entries })
}

/// Encrypts and uploads a screenshot or video. Returns the link, or `None` if
/// the person chose not to set sharing up.
pub fn share(path: &str, progress: &mut dyn FnMut(Step)) -> Result<Option<String>> {
    let user = api("GET", "user", None, ".login + \" \" + (.id|tostring)").map_err(|_| failed(SIGN_IN))?;
    let (login, id) = user.split_once(' ').ok_or_else(|| failed("Could not tell who gh is signed in as."))?;
    let repo = format!("repos/{login}/{REPOSITORY}");
    // Signed with the private GitHub address, never a personal one.
    let who = format!("{{\"name\":\"{login}\",\"email\":\"{id}+{login}@users.noreply.github.com\"}}");
    if !set_up(login, &who, progress)? {
        return Ok(None);
    }

    let video = path.to_lowercase().ends_with(".mp4");
    let smaller = if video { web_copy(path, progress)? } else { None };
    let uploaded = upload(&repo, smaller.as_ref().map_or(path, |c| &c.0), video, progress);
    drop(smaller);
    let Upload { key, name, count, expires, entries } = uploaded?;
    let tree = api("POST", &format!("{repo}/git/trees"), Some(&format!("{{\"tree\":[{}]}}", entries.join(","))), ".sha")?;
    let commit = format!("{{\"message\":\"clip\",\"tree\":\"{tree}\",\"parents\":[],\"author\":{who},\"committer\":{who}}}");
    let commit = api("POST", &format!("{repo}/git/commits"), Some(&commit), ".sha")?;
    // Note it first, so it gets cleaned up even if something goes wrong after.
    let branch = format!("s-{expires}-{name}");
    let mut list = shares();
    list.push((branch.clone(), expires));
    remember(&list)?;
    let reference = format!("{{\"ref\":\"refs/heads/{branch}\",\"sha\":\"{commit}\"}}");
    if cancelled() {
        return Ok(None);
    }
    api("POST", &format!("{repo}/git/refs"), Some(&reference), ".ref")?;
    // Stopped while that was on its way: take it straight down again.
    if cancelled() {
        api("DELETE", &format!("{repo}/git/refs/heads/{branch}"), None, "")?;
        return Ok(None);
    }

    let host = login.to_lowercase();
    Ok(Some(format!("https://{host}.github.io/{REPOSITORY}/#{expires}.{name}.{count}.{}", base64(&key, true))))
}

pub fn any_expired() -> bool {
    shares().iter().any(|(_, ends)| *ends <= now())
}

/// Removes shared clips: the expired ones, or all of them. Returns how many.
/// The branches on GitHub are the truth; each one's end time is in its name.
pub fn remove(all: bool) -> Result<usize> {
    let list = shares();
    let due = |ends: u64| all || ends <= now();
    if list.is_empty() || !list.iter().any(|(_, ends)| due(*ends)) {
        return Ok(0);
    }
    let login = api("GET", "user", None, ".login")?;
    let repo = format!("repos/{login}/{REPOSITORY}");
    let branches = api("GET", &format!("{repo}/git/matching-refs/heads/s-"), None, ".[].ref")?;
    let mut gone = Vec::new();
    let mut problem = None;
    for branch in branches.lines().filter_map(|r| r.strip_prefix("refs/heads/")) {
        let ends = branch.split('-').nth(1).and_then(|e| e.parse().ok());
        if !ends.is_some_and(due) {
            continue;
        }
        match api("DELETE", &format!("{repo}/git/refs/heads/{branch}"), None, "") {
            Ok(_) => gone.push(branch.to_string()),
            Err(error) => problem = Some(error), // tried again later
        }
    }
    // Read the list again: a share may have been made while this was running.
    let kept: Vec<_> = shares()
        .into_iter()
        .filter(|(b, ends)| !gone.contains(b) && (problem.is_some() || !due(*ends)))
        .collect();
    remember(&kept)?;
    problem.map_or(Ok(gone.len()), Err)
}

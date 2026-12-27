//! Sharing a clip as a link that stops working after a while.
//!
//! The file is encrypted here (AES-256-GCM, a new random key every time) and
//! stored in the `lumen-share` repository of the GitHub account that `gh` is
//! signed in to. The key is only in the part of the link after `#`, which
//! browsers never send to any server. Each share is a branch of its own with no
//! history, so removing the branch removes the clip.
//!
//! GitHub is only ever reached through `gh`, so this program never handles the
//! sign-in token.
use crate::setup::install_folder;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::core::{h, Result, HSTRING};
use windows::Media::MediaProperties::{MediaEncodingProfile, VideoEncodingQuality};
use windows::Media::Transcoding::MediaTranscoder;
use windows::Storage::{CreationCollisionOption, StorageFile, StorageFolder};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Security::Cryptography::*;

const REPOSITORY: &str = "lumen-share";
const CHUNK: usize = 16 * 1024 * 1024;
const LARGEST: u64 = 90 * 1024 * 1024;

fn failed(message: impl AsRef<str>) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, message.as_ref())
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Runs `gh api` and returns what `pick` selects from the answer.
fn api(method: &str, path: &str, body: Option<&str>, pick: &str) -> Result<String> {
    let mut command = Command::new("gh");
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
        .map_err(|_| failed("Sharing needs the GitHub CLI (gh), signed in to your account."))?;
    if let (Some(body), Some(mut input)) = (body, child.stdin.take()) {
        input.write_all(body.as_bytes()).map_err(|e| failed(e.to_string()))?;
    }
    let output = child.wait_with_output().map_err(|e| failed(e.to_string()))?;
    if !output.status.success() {
        return Err(failed(format!("GitHub said: {}", String::from_utf8_lossy(&output.stderr).trim())));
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

/// A smaller H.264 copy when the video is too big to share, or in a format
/// many browsers cannot play. `None` if the file is fine as it is.
fn web_copy(path: &str) -> Result<Option<String>> {
    let source = StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.get()?;
    let profile = MediaEncodingProfile::CreateFromFileAsync(&source)?.get()?;
    let size = std::fs::metadata(path).map_err(|e| failed(e.to_string()))?.len();
    let video = profile.Video()?;
    if size <= LARGEST && video.Subtype()?.to_string().eq_ignore_ascii_case("H264") {
        return Ok(None);
    }
    // The file's own properties give the picture's real size; the codec's
    // reports it rounded up to whole blocks, which leaves a black edge.
    let properties = source.Properties()?.GetVideoPropertiesAsync()?.get()?;
    let seconds = (properties.Duration()?.Duration as f64 / 1e7).max(1.0);
    // Aim well under the limit, sound included.
    let bitrate = ((LARGEST as f64 * 0.85 * 8.0 / seconds) - 200_000.0).clamp(0.0, 8_000_000.0) as u32;
    if bitrate < 600_000 {
        return Err(failed("This video is too long to share. Trim it or record a shorter one."));
    }
    let wanted = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD1080p)?;
    wanted.Video()?.SetWidth(properties.Width()?)?;
    wanted.Video()?.SetHeight(properties.Height()?)?;
    wanted.Video()?.SetBitrate(bitrate)?;
    let temp = std::env::temp_dir();
    let folder = StorageFolder::GetFolderFromPathAsync(&HSTRING::from(temp.to_string_lossy().trim_end_matches('\\')))?.get()?;
    let copy = folder
        .CreateFileAsync(h!("lumen-share.mp4"), CreationCollisionOption::GenerateUniqueName)?
        .get()?;
    let job = MediaTranscoder::new()?.PrepareFileTranscodeAsync(&source, &copy, &wanted)?.get()?;
    if !job.CanTranscode()? {
        return Err(failed("Windows could not make a smaller copy of this video."));
    }
    job.TranscodeAsync()?.get()?;
    Ok(Some(copy.Path()?.to_string()))
}

fn record_file() -> Result<std::path::PathBuf> {
    Ok(install_folder()?.join("shares.txt"))
}

/// The shares this PC made: (branch, when it ends).
fn shares() -> Vec<(String, u64)> {
    let text = record_file().ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ').and_then(|(b, e)| Some((b.to_string(), e.parse().ok()?)))).collect()
}

fn remember(list: &[(String, u64)]) -> Result<()> {
    let text: String = list.iter().map(|(b, e)| format!("{b} {e}\n")).collect();
    let path = record_file()?;
    let _ = std::fs::create_dir_all(install_folder()?);
    std::fs::write(path, text).map_err(|e| failed(e.to_string()))
}

/// Encrypts and uploads a screenshot or video. Returns the link.
pub fn share(path: &str, hours: u32) -> Result<String> {
    let video = path.to_lowercase().ends_with(".mp4");
    let smaller = if video { web_copy(path)? } else { None };
    let data = std::fs::read(smaller.as_deref().unwrap_or(path)).map_err(|e| failed(e.to_string()));
    if let Some(copy) = &smaller {
        let _ = std::fs::remove_file(copy);
    }
    let data = data?;
    if data.len() as u64 > LARGEST {
        return Err(failed("This file is too big to share."));
    }

    let user = api("GET", "user", None, ".login + \" \" + (.id|tostring)")?;
    let (login, id) = user.split_once(' ').ok_or_else(|| failed("Could not tell who gh is signed in as."))?;
    let repo = format!("repos/{login}/{REPOSITORY}");
    api("GET", &repo, None, ".id").map_err(|_| failed("The lumen-share repository is not set up on your GitHub."))?;

    let expires = now() + hours as u64 * 3600;
    let mut key = [0u8; 32];
    let mut name = [0u8; 16];
    random(&mut key)?;
    random(&mut name)?;
    let name: String = name.iter().map(|b| format!("{b:02x}")).collect();

    // Piece 0 says what it is and when it ends; the rest is the file.
    let mut about = vec![video as u8];
    about.extend_from_slice(&expires.to_be_bytes());
    let pieces: Vec<&[u8]> = std::iter::once(about.as_slice()).chain(data.chunks(CHUNK)).collect();
    let count = pieces.len() as u32;
    let mut entries = Vec::new();
    for (index, piece) in pieces.into_iter().enumerate() {
        let sealed = seal(&key, index as u32, count, piece)?;
        let body = format!("{{\"encoding\":\"base64\",\"content\":\"{}\"}}", base64(&sealed, false));
        let blob = api("POST", &format!("{repo}/git/blobs"), Some(&body), ".sha")?;
        entries.push(format!("{{\"path\":\"{index}\",\"mode\":\"100644\",\"type\":\"blob\",\"sha\":\"{blob}\"}}"));
    }
    let tree = api("POST", &format!("{repo}/git/trees"), Some(&format!("{{\"tree\":[{}]}}", entries.join(","))), ".sha")?;
    // Signed with the private GitHub address, never a personal one.
    let who = format!("{{\"name\":\"{login}\",\"email\":\"{id}+{login}@users.noreply.github.com\"}}");
    let commit = format!("{{\"message\":\"clip\",\"tree\":\"{tree}\",\"parents\":[],\"author\":{who},\"committer\":{who}}}");
    let commit = api("POST", &format!("{repo}/git/commits"), Some(&commit), ".sha")?;
    // Note it first, so it gets cleaned up even if something goes wrong after.
    let branch = format!("s-{expires}-{name}");
    let mut list = shares();
    list.push((branch.clone(), expires));
    remember(&list)?;
    let reference = format!("{{\"ref\":\"refs/heads/{branch}\",\"sha\":\"{commit}\"}}");
    api("POST", &format!("{repo}/git/refs"), Some(&reference), ".ref")?;

    let host = login.to_lowercase();
    Ok(format!("https://{host}.github.io/{REPOSITORY}/#{expires}.{name}.{count}.{}", base64(&key, true)))
}

pub fn any_expired() -> bool {
    shares().iter().any(|(_, ends)| *ends <= now())
}

/// Removes shared clips: the expired ones, or all of them. Returns how many.
pub fn remove(all: bool) -> Result<usize> {
    let list = shares();
    let due = |ends: u64| all || ends <= now();
    if !list.iter().any(|(_, ends)| due(*ends)) {
        return Ok(0);
    }
    let login = api("GET", "user", None, ".login")?;
    let mut kept = Vec::new();
    let mut removed = 0;
    let mut problem = None;
    for (branch, ends) in list {
        if !due(ends) {
            kept.push((branch, ends));
            continue;
        }
        match api("DELETE", &format!("repos/{login}/{REPOSITORY}/git/refs/heads/{branch}"), None, "") {
            Ok(_) => removed += 1,
            // Already gone is fine; anything else is tried again later.
            Err(error) if error.message().contains("Reference does not exist") => {}
            Err(error) => {
                kept.push((branch, ends));
                problem = Some(error);
            }
        }
    }
    remember(&kept)?;
    problem.map_or(Ok(removed), Err)
}

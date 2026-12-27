//! The user's choices, kept in settings.txt in the install folder.
use crate::image::known_folder;
use windows::core::Result;
use windows::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos};

pub struct Settings {
    pub videos: String,
    pub pictures: String,
    pub countdown: bool,
    pub open_window: bool,
    pub fps: u32,
    /// Video quality in megabits per second; 0 picks by size.
    pub mbps: u32,
    /// HEVC (smaller files) instead of H.264 (fastest, plays anywhere).
    pub hevc: bool,
    /// What recordings hear: 1 is the PC, 2 the microphone, 3 both.
    pub sound: u32,
    pub share_hours: u32,
}

fn file() -> Result<String> {
    // Lets tests use their own settings without touching the real ones.
    if let Ok(path) = std::env::var("LUMEN_SETTINGS") {
        return Ok(path);
    }
    Ok(format!("{}\\SnipText\\settings.txt", known_folder(&FOLDERID_Profile)?))
}

pub fn load() -> Result<Settings> {
    let mut settings = Settings {
        videos: format!("{}\\SnipText", known_folder(&FOLDERID_Videos)?),
        pictures: format!("{}\\Screenshots", known_folder(&FOLDERID_Pictures)?),
        countdown: true,
        open_window: false,
        fps: 30,
        mbps: 0,
        hevc: false,
        sound: 3,
        share_hours: 24,
    };
    for line in std::fs::read_to_string(file()?).unwrap_or_default().lines() {
        match line.split_once('=') {
            Some(("videos", value)) if !value.is_empty() => settings.videos = value.into(),
            Some(("pictures", value)) if !value.is_empty() => settings.pictures = value.into(),
            Some(("countdown", value)) => settings.countdown = value != "off",
            Some(("open_window", value)) => settings.open_window = value == "on",
            Some(("fps", value)) => settings.fps = value.parse().unwrap_or(30).clamp(15, 60),
            Some(("mbps", value)) => settings.mbps = value.parse().unwrap_or(0).min(100),
            Some(("codec", value)) => settings.hevc = value == "hevc",
            Some(("sound", value)) => settings.sound = value.parse().unwrap_or(3).min(3),
            Some(("share_hours", value)) => settings.share_hours = value.parse().unwrap_or(24).clamp(1, 168),
            _ => {}
        }
    }
    Ok(settings)
}

impl Settings {
    pub fn save(&self) -> Result<()> {
        let on = |flag: bool| if flag { "on" } else { "off" };
        let text = format!(
            "videos={}\npictures={}\ncountdown={}\nopen_window={}\nfps={}\nmbps={}\ncodec={}\nsound={}\nshare_hours={}\n",
            self.videos, self.pictures, on(self.countdown), on(self.open_window), self.fps, self.mbps, if self.hevc { "hevc" } else { "h264" }, self.sound, self.share_hours
        );
        let path = file()?;
        let written = std::path::Path::new(&path)
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        written.map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string()))
    }
}

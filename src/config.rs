//! The user's choices, kept in settings.txt in the install folder.
use crate::image::known_folder;
use windows::core::Result;
use windows::Win32::UI::Shell::{FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Videos};

pub const ASK: u8 = 0;
pub const NEW: u8 = 1;
pub const REPLACE: u8 = 2;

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
    /// Keep the last little while in memory, to be saved with a key.
    pub clip: bool,
    pub clip_seconds: u32,
    /// The clip keys, any of which saves: (Windows key code, Ctrl 1 Alt 2 Shift 4).
    pub clip_keys: Vec<(u32, u32)>,
    /// Save `clip_seconds` at once, without asking for the length.
    pub clip_auto: bool,
    /// Save a clip when a kill shows on screen in a game.
    pub auto_kill: bool,
    /// Opens Lumen on Clips from anywhere. Written like a clip key.
    pub open_key: Option<(u32, u32)>,
    /// Read the words in screenshots so they can be searched for.
    pub search: bool,
    /// Also find screenshots by what is in them.
    pub objects: bool,
    pub sounds: bool,
    /// Small sounds for copying, deleting, switches and the like.
    pub ui_sounds: bool,
    /// Hold popups and sounds for Do Not Disturb, presentations and full screen.
    pub quiet: bool,
    /// Install new versions without asking.
    pub auto_update: bool,
    /// The most lines tall (or wide, on a turned screen) that videos, clips and
    /// screenshots are saved at. 0 keeps the screen's own size.
    pub video_size: u32,
    pub clip_size: u32,
    pub shot_size: u32,
    /// The performance panel: on, what it shows (bits, see `stats::ITEMS`), with
    /// graphs, its size 0..3, how solid in percent, and only over games.
    pub stats: bool,
    pub stats_items: u32,
    pub stats_graphs: bool,
    pub stats_size: u32,
    pub stats_opacity: u32,
    pub stats_in_games: bool,
    /// Where each part of the panel goes and what colour it is.
    pub stats_look: crate::look::Look,
    /// Saving an edited video or clip: ask (0), as a new one, or over the old.
    pub edit_save: u8,
    /// The preset tiles: a saved design, "*" for the template that comes in
    /// that place, or empty.
    pub presets: [String; 6],
    /// The microphone to record, by Windows' id for it. Empty: the default one.
    pub mic: String,
    /// How loud the microphone goes into recordings and clips, in percent.
    pub mic_volume: u32,
    /// Saying "Lumen, clip that" saves a clip.
    pub voice: bool,
    /// The screen clipping stays on, by Windows' name for it. Empty: it follows
    /// the window being used.
    pub clip_screen: String,
}

pub const SIZES: [u32; 4] = [0, 1440, 1080, 720];

/// `width` x `height` brought down to `limit` on its shorter side, keeping its
/// shape. Never enlarged, and even both ways as video needs.
pub fn fit((width, height): (u32, u32), limit: u32) -> (u32, u32) {
    let short = width.min(height);
    if limit == 0 || short <= limit {
        return (width, height);
    }
    let side = |v: u32| ((u64::from(v) * u64::from(limit) + u64::from(short) / 2) / u64::from(short)) as u32 & !1;
    (side(width), side(height))
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn sizes() {
        assert_eq!(fit((1920, 1080), 0), (1920, 1080));
        assert_eq!(fit((1920, 1080), 1440), (1920, 1080));
        assert_eq!(fit((2560, 1440), 1080), (1920, 1080));
        assert_eq!(fit((1920, 1080), 720), (1280, 720));
        assert_eq!(fit((1080, 1920), 720), (720, 1280));
    }
}

fn file() -> Result<String> {
    // Lets tests use their own settings without touching the real ones.
    if let Ok(path) = std::env::var("LUMEN_SETTINGS") {
        return Ok(path);
    }
    Ok(format!("{}\\Lumen\\settings.txt", known_folder(&FOLDERID_Profile)?))
}

pub fn load() -> Result<Settings> {
    let mut settings = Settings {
        videos: format!("{}\\Lumen", known_folder(&FOLDERID_Videos)?),
        pictures: format!("{}\\Lumen", known_folder(&FOLDERID_Pictures)?),
        countdown: true,
        open_window: false,
        fps: 30,
        mbps: 0,
        hevc: false,
        sound: 3,
        clip: false,
        clip_seconds: 30,
        clip_keys: vec![(0x77, 0)], // F8
        clip_auto: false,
        auto_kill: false,
        open_key: None,
        search: true,
        objects: false,
        sounds: true,
        ui_sounds: true,
        quiet: true,
        auto_update: false,
        video_size: 0,
        clip_size: 0,
        shot_size: 0,
        stats: false,
        stats_items: 31,
        stats_graphs: true,
        stats_size: 1,
        stats_opacity: 80,
        stats_in_games: true,
        stats_look: crate::look::Look::standard(true, 100),
        edit_save: ASK,
        presets: ["*", "*", "*", "", "", ""].map(String::from),
        mic: String::new(),
        mic_volume: 100,
        voice: false,
        clip_screen: String::new(),
    };
    let mut look = None;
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
            Some(("clip", value)) => settings.clip = value == "on",
            Some(("clip_seconds", value)) => settings.clip_seconds = value.parse().unwrap_or(30).clamp(5, 180),
            // Before there could be several keys.
            Some(("clip_vk", value)) => settings.clip_keys[0].0 = value.parse().unwrap_or(0x77),
            Some(("clip_mods", value)) => settings.clip_keys[0].1 = value.parse().unwrap_or(0) & 7,
            Some(("clip_keys", value)) => {
                let keys: Vec<(u32, u32)> = value
                    .split(',')
                    .filter_map(|k| k.split_once(':'))
                    .filter_map(|(vk, mods)| Some((vk.parse().ok()?, mods.parse::<u32>().ok()? & 7)))
                    .take(3)
                    .collect();
                if !keys.is_empty() {
                    settings.clip_keys = keys;
                }
            }
            Some(("clip_auto", value)) => settings.clip_auto = value == "on",
            Some(("auto_kill", value)) => settings.auto_kill = value == "on",
            Some(("open_key", value)) => {
                settings.open_key = value.split_once(':').and_then(|(vk, mods)| Some((vk.parse().ok()?, mods.parse::<u32>().ok()? & 7)));
            }
            Some(("search", value)) => settings.search = value != "off",
            Some(("objects", value)) => settings.objects = value == "on",
            Some(("sounds", value)) => settings.sounds = value != "off",
            Some(("ui_sounds", value)) => settings.ui_sounds = value != "off",
            Some(("quiet", value)) => settings.quiet = value != "off",
            Some(("auto_update", value)) => settings.auto_update = value == "on",
            Some(("video_size", value)) => settings.video_size = value.parse().unwrap_or(0),
            Some(("clip_size", value)) => settings.clip_size = value.parse().unwrap_or(0),
            Some(("shot_size", value)) => settings.shot_size = value.parse().unwrap_or(0),
            Some(("stats", value)) => settings.stats = value == "on",
            Some(("stats_items", value)) => settings.stats_items = value.parse().unwrap_or(31) & 31,
            Some(("stats_graphs", value)) => settings.stats_graphs = value != "off",
            Some(("stats_size", value)) => settings.stats_size = value.parse().unwrap_or(1).min(2),
            Some(("stats_opacity", value)) => settings.stats_opacity = value.parse().unwrap_or(80).min(100),
            Some(("stats_in_games", value)) => settings.stats_in_games = value != "off",
            Some(("template1", value)) => settings.presets[0] = value.to_string(),
            Some(("template2", value)) => settings.presets[1] = value.to_string(),
            Some(("template3", value)) => settings.presets[2] = value.to_string(),
            Some(("preset1", value)) => settings.presets[3] = value.to_string(),
            Some(("preset2", value)) => settings.presets[4] = value.to_string(),
            Some(("preset3", value)) => settings.presets[5] = value.to_string(),
            Some(("edit_save", value)) => settings.edit_save = match value { "new" => NEW, "replace" => REPLACE, _ => ASK },
            Some(("stats_look", value)) => look = crate::look::Look::read(value),
            Some(("mic", value)) => settings.mic = value.to_string(),
            Some(("mic_volume", value)) => settings.mic_volume = value.parse().unwrap_or(100).min(200),
            Some(("voice", value)) => settings.voice = value == "on",
            Some(("clip_screen", value)) => settings.clip_screen = value.to_string(),
            _ => {}
        }
    }
    // Settings from before the panel could be changed look as they did.
    settings.stats_look = look.unwrap_or_else(|| crate::look::Look::standard(settings.stats_graphs, [82, 100, 125][settings.stats_size.min(2) as usize]));
    Ok(settings)
}

/// Every setting back to how it started.
pub fn reset() {
    if let Ok(path) = file() {
        let _ = std::fs::remove_file(path);
    }
}

impl Settings {
    pub fn save(&self) -> Result<()> {
        let on = |flag: bool| if flag { "on" } else { "off" };
        let text = format!(
            "videos={}\npictures={}\ncountdown={}\nopen_window={}\nfps={}\nmbps={}\ncodec={}\nsound={}\nclip={}\nclip_seconds={}\nclip_keys={}\nclip_auto={}\nauto_kill={}\n",
            self.videos, self.pictures, on(self.countdown), on(self.open_window), self.fps, self.mbps, if self.hevc { "hevc" } else { "h264" }, self.sound,
            on(self.clip), self.clip_seconds,
            self.clip_keys.iter().map(|(vk, mods)| format!("{vk}:{mods}")).collect::<Vec<_>>().join(","),
            on(self.clip_auto), on(self.auto_kill)
        );
        let open = self.open_key.map_or_else(String::new, |(vk, mods)| format!("{vk}:{mods}"));
        let text = format!("{text}open_key={open}\nsearch={}\nsounds={}\nobjects={}\nui_sounds={}\nquiet={}\nauto_update={}\n", on(self.search), on(self.sounds), on(self.objects), on(self.ui_sounds), on(self.quiet), on(self.auto_update));
        let text = format!("{text}video_size={}\nclip_size={}\nshot_size={}\n", self.video_size, self.clip_size, self.shot_size);
        let text = format!(
            "{text}stats={}\nstats_items={}\nstats_graphs={}\nstats_size={}\nstats_opacity={}\nstats_in_games={}\nmic={}\nclip_screen={}\nstats_look={}\nedit_save={}\ntemplate1={}\ntemplate2={}\ntemplate3={}\npreset1={}\npreset2={}\npreset3={}\nmic_volume={}\nvoice={}\n",
            on(self.stats), self.stats_items, on(self.stats_graphs), self.stats_size, self.stats_opacity, on(self.stats_in_games), self.mic, self.clip_screen, self.stats_look.write(), ["ask", "new", "replace"][self.edit_save.min(2) as usize], self.presets[0], self.presets[1], self.presets[2], self.presets[3], self.presets[4], self.presets[5], self.mic_volume, on(self.voice)
        );
        let path = file()?;
        let written = std::path::Path::new(&path)
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            // Written beside it and swapped in, so a reader never sees half a
            // file and takes the rest for defaults.
            .and_then(|()| {
                let beside = format!("{path}.new");
                std::fs::write(&beside, &text)?;
                std::fs::rename(&beside, &path).or_else(|_| std::fs::write(&path, &text))
            });
        written.map_err(|e| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string()))
    }
}

impl Settings {
    /// Where clips go: beside the videos folder, so the two lists stay apart.
    pub fn clips(&self) -> String {
        format!("{} Clips", self.videos.trim_end_matches('\\'))
    }
}

/// Where Lumen keeps what it has learned about your files. Tests that point
/// `LUMEN_SETTINGS` elsewhere keep theirs beside it, and leave the real ones alone.
pub fn data_folder() -> Result<std::path::PathBuf> {
    match std::env::var_os("LUMEN_SETTINGS").and_then(|f| std::path::Path::new(&f).parent().map(Into::into)) {
        Some(folder) => Ok(folder),
        None => crate::setup::install_folder(),
    }
}

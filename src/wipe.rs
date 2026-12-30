//! Factory reset and "wipe all media". Files go to the Recycle Bin, one by one:
//! only what Lumen lists is touched, never a whole folder of yours.
use crate::{app, clip, config};
use windows::Win32::Foundation::HWND;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Wipe {
    /// Settings back to how they started, and the clips gone.
    Reset,
    /// Every screenshot, video and clip gone. Settings stay.
    Media,
}

/// What a wipe would take, worked out before anything is touched so that
/// folders you chose are still known.
pub struct Plan {
    pub wipe: Wipe,
    pub shots: Vec<String>,
    pub videos: Vec<String>,
    pub clips: Vec<String>,
}

pub fn plan(settings: &config::Settings, wipe: Wipe) -> Plan {
    let media = wipe == Wipe::Media;
    let mut clips = app::files_in(&settings.clips(), "mp4");
    // Clips still waiting for their length to be picked count too.
    if let Ok(pending) = clip::pending() {
        clips.extend(app::files_in(&pending, "mp4"));
    }
    // And ones still waiting for their drive.
    if let Some(saving) = crate::store::waiting() {
        clips.extend(app::files_in(&saving.to_string_lossy(), "mp4"));
    }
    Plan {
        wipe,
        shots: if media { app::files_in(&settings.pictures, "png") } else { Vec::new() },
        videos: if media { app::files_in(&settings.videos, "mp4") } else { Vec::new() },
        clips,
    }
}

/// Carries out `plan`. False if the files were not all removed, and then the
/// settings and lists are left as they were.
pub fn run(window: HWND, plan: &Plan) -> bool {
    // Tests point Lumen at their own files; the real clipper is not theirs.
    let testing = std::env::var_os("LUMEN_SETTINGS").is_some();
    if !testing {
        clip::stop();
    }
    let files: Vec<String> = plan.shots.iter().chain(&plan.videos).chain(&plan.clips).cloned().collect();
    let removed = files.is_empty() || app::recycle(window, &files);
    if removed {
        // A clipper that has started again empties this for itself.
        if !clip::is_running() || testing {
            clip::empty_buffer();
        }
        let lists: &[&str] = match plan.wipe {
            Wipe::Media => &["search-index.txt", "object-index.txt", "names.txt", "links.txt"],
            Wipe::Reset => &["search-index.txt", "object-index.txt", "links.txt", "words.txt", "welcomed", "update.txt", "logo-place.txt", "stats-place.txt", "learned.txt", "database.txt", "database.json", "database.checked"],
        };
        if let Ok(folder) = config::data_folder() {
            for name in lists {
                let _ = std::fs::remove_file(folder.join(name));
            }
        }
        if plan.wipe == Wipe::Reset {
            app::forget_names(&plan.clips);
            config::reset();
        }
    }
    if !testing && config::load().is_ok_and(|s| s.clip) && !clip::is_running() {
        crate::start(Some("--clip"));
    }
    removed
}

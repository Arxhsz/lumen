//! The change list, built into the program, and whether it has been shown.

use crate::config;

const LOG: &str = include_str!("../CHANGELOG.md");

/// Height of a version's name and of one change, in logical pixels.
pub const VERSION_HEIGHT: f32 = 38.0;
pub const CHANGE_HEIGHT: f32 = 22.0;

pub struct Line {
    pub text: &'static str,
    /// A version's name, rather than one of its changes.
    pub version: bool,
}

/// Newest first.
pub fn lines() -> impl Iterator<Item = Line> {
    LOG.lines().filter_map(|line| {
        let version = line.strip_prefix("## ").map(|text| Line { text, version: true });
        version.or_else(|| line.strip_prefix("- ").map(|text| Line { text, version: false }))
    })
}

pub fn height() -> f32 {
    lines().map(|line| if line.version { VERSION_HEIGHT } else { CHANGE_HEIGHT }).sum()
}

/// True the first time this version's window opens after an update. A first
/// install has nothing to compare with, so it only notes the version.
pub fn unseen(first_start: bool) -> bool {
    let Ok(folder) = config::data_folder() else { return false };
    let file = folder.join("seen.txt");
    if std::fs::read_to_string(&file).is_ok_and(|seen| seen.trim() == crate::update::CURRENT) {
        return false;
    }
    std::fs::write(file, crate::update::CURRENT).is_ok() && !first_start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_version_leads_and_lines_fit() {
        assert_eq!(lines().next().map(|l| l.text), Some(crate::update::CURRENT));
        assert!(lines().all(|line| line.text.chars().count() <= 90));
    }
}

//! What counts as a kill: the words games put on screen, which programs are
//! games, the shared list from GitHub, and what is learned from your own clips.
//! Screen text is read and thrown away; none of it is stored or sent anywhere.
use crate::config::data_folder;
use crate::image::Shot;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::Registry::*;

/// The list this version was built with; the downloaded one adds to it.
const BUILT_IN: &str = include_str!("../database/kills.txt");
const SHARED: &str = "https://raw.githubusercontent.com/Arxhsz/lumen/main/database/kills.txt";
/// Written for a new install, for your own additions.
pub const YOURS: &str = "# Your own kill words, one per line, on top of Lumen's list.\r\n\
# \"^\" means a line has to begin with the phrase.\r\n\
# game=mygame.exe watches another game. not=phrase ignores lines that say it.\r\n";

/// Never games, whatever Windows or a list says: what they show is not play.
const NOT_GAMES: [&str; 14] = [
    "lumen.exe", "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "brave.exe", "discord.exe", "vlc.exe",
    "explorer.exe", "claude.exe", "code.exe", "obs64.exe", "spotify.exe", "robloxstudiobeta.exe",
];

/// Past-tense words a kill message is made of. Learning keeps only these and
/// "you", "enemy" or "player" before them, so no names are ever kept.
const DEEDS: [&str; 11] = [
    "eliminated", "killed", "knocked", "downed", "fragged", "slain", "defeated", "obliterated", "executed", "neutralized", "takedown",
];
/// A learned phrase counts once it has been there for this many saved clips.
const SURE: u32 = 3;

#[derive(Default)]
pub struct List {
    words: Vec<String>,
    not: Vec<String>,
    games: HashSet<String>,
}

impl List {
    fn add(&mut self, text: &str) {
        for line in text.lines().map(|l| l.trim().to_lowercase()) {
            if let Some(game) = line.strip_prefix("game=") {
                self.games.insert(game.trim().to_string());
            } else if let Some(phrase) = line.strip_prefix("not=") {
                self.not.push(phrase.trim().to_string());
            } else if !line.is_empty() && !line.starts_with('#') {
                self.words.push(line);
            }
        }
    }

    pub fn is_game(&self, program: &str) -> bool {
        self.games.contains(program) && !NOT_GAMES.contains(&program)
    }

    /// The phrase the line announces a kill with, if it does.
    fn says(&self, line: &str) -> Option<&str> {
        self.words.iter().map(String::as_str).find(|w| match w.strip_prefix('^') {
            // Whether or not a name follows: games often set it apart.
            Some(first) => line.strip_prefix(first).is_some_and(|rest| !rest.starts_with(char::is_alphanumeric)),
            None => line.contains(w),
        })
    }

    /// Being the one who got got: a listed line, or anything done "by" someone.
    fn is_own_death(&self, line: &str) -> bool {
        line.split(|c: char| !c.is_alphanumeric()).any(|w| w == "by") || self.not.iter().any(|n| line.contains(n.as_str()))
    }

    /// The kill phrases announced in what was read off the screen.
    /// `lettering` is the second look at the white text only, where coloured
    /// names are missing: "Sam eliminated Alex" shows there as "eliminated", so
    /// its matches are dropped if the full read has the word after a name.
    pub fn kills(&self, whole: &str, lettering: &str) -> Vec<String> {
        let lines = |text: &str| text.lines().map(|l| l.trim().to_lowercase()).collect::<Vec<_>>();
        let (whole, lettering) = (lines(whole), lines(lettering));
        let mut found = Vec::new();
        for (read, second) in [(&whole, false), (&lettering, true)] {
            for (i, line) in read.iter().enumerate() {
                // "Eliminated" and "by someone" can be read as two lines.
                let by = read.get(i + 1).filter(|next| next.split_whitespace().next() == Some("by"));
                let all = by.map_or_else(|| line.clone(), |by| format!("{line} {by}"));
                let Some(phrase) = self.says(line).filter(|_| !self.is_own_death(&all)) else { continue };
                let word = phrase.trim_start_matches('^');
                let someone_elses = second && phrase.starts_with('^') && whole.iter().any(|l| l.find(word).is_some_and(|at| l[..at].chars().filter(|c| c.is_alphabetic()).count() >= 2));
                if !someone_elses {
                    found.push(phrase.to_string());
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// Phrases that look like kill messages but are not in the list yet, from
    /// the screens read just before you saved a clip. Text that was on screen
    /// most of that time is scenery, not an announcement.
    pub fn candidates(&self, screens: &[&str]) -> HashSet<String> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for screen in screens {
            let mut here = HashSet::new();
            for line in screen.lines().map(|l| l.trim().to_lowercase()) {
                if self.says(&line).is_some() || self.is_own_death(&line) {
                    continue;
                }
                let words: Vec<&str> = line.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| !w.is_empty()).collect();
                let Some(at) = words.iter().position(|w| DEEDS.contains(w)) else { continue };
                if at == 0 {
                    here.insert(format!("^{}", words[0]));
                } else if ["you", "enemy", "player"].contains(&words[at - 1]) {
                    here.insert(format!("{} {}", words[at - 1], words[at]));
                }
            }
            for phrase in here {
                *seen.entry(phrase).or_default() += 1;
            }
        }
        seen.into_iter().filter(|(_, times)| screens.len() >= 4 && *times * 2 <= screens.len()).map(|(phrase, _)| phrase).collect()
    }
}

/// The words on a game's screen. Kill messages sit in the middle, over the
/// busiest part of the picture, so that is read a second time with everything
/// but the white lettering taken away. Returns both reads.
pub fn read(shot: &Shot) -> (String, String) {
    let whole = shot.read_rows().unwrap_or_default();
    let lettering = white_only(part(shot, 0.15, 0.2, 0.85, 0.95));
    let again = lettering.read_text_within(lettering.width.max(lettering.height) + 40).unwrap_or_default();
    (whole, again)
}

/// White pixels as black ink on a white page.
fn white_only(mut shot: Shot) -> Shot {
    for pixel in shot.pixels.chunks_exact_mut(4) {
        let ink = pixel[..3].iter().all(|&c| c >= 215);
        pixel[..3].fill(if ink { 0 } else { 255 });
    }
    shot
}

/// A piece of the picture, its edges given as fractions.
fn part(shot: &Shot, left: f32, top: f32, right: f32, bottom: f32) -> Shot {
    let (x, y) = ((shot.width as f32 * left) as usize, (shot.height as f32 * top) as usize);
    let (width, height) = ((shot.width as f32 * right) as usize - x, (shot.height as f32 * bottom) as usize - y);
    let row = shot.width as usize * 4;
    let pixels = shot.pixels.chunks_exact(row).skip(y).take(height).flat_map(|r| &r[x * 4..(x + width) * 4]).copied().collect();
    Shot { width: width as u32, height: height as u32, pixels }
}

fn file(name: &str) -> Option<PathBuf> {
    data_folder().ok().map(|f| f.join(name))
}

fn text(name: &str) -> String {
    file(name).and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default()
}

/// Built in, downloaded, yours, and the games Windows has seen you play.
pub fn list() -> List {
    let mut list = List::default();
    list.add(BUILT_IN);
    list.add(&text("database.txt"));
    list.add(&text("words.txt"));
    list.games.extend(windows_games());
    list
}

/// Changes when either file that can change while clipping does.
pub fn stamp() -> [Option<SystemTime>; 2] {
    ["words.txt", "database.txt"].map(|n| std::fs::metadata(file(n)?).ok()?.modified().ok())
}

/// The programs Windows' Game Bar knows as games.
fn windows_games() -> Vec<String> {
    let mut games = Vec::new();
    unsafe {
        let mut root = HKEY::default();
        let path = windows::core::w!("System\\GameConfigStore\\Children");
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, None, KEY_READ, &mut root).is_err() {
            return games;
        }
        for index in 0..500 {
            let mut name = [0u16; 260];
            let mut length = name.len() as u32;
            if RegEnumKeyExW(root, index, Some(PWSTR(name.as_mut_ptr())), &mut length, None, None, None, None).is_err() {
                break;
            }
            let mut value = [0u16; 600];
            let mut size = (value.len() * 2) as u32;
            let read = RegGetValueW(
                root, PCWSTR(name.as_ptr()), windows::core::w!("MatchedExeFullPath"), RRF_RT_REG_SZ, None,
                Some(value.as_mut_ptr().cast()), Some(&mut size),
            );
            if read.is_ok() {
                let full = String::from_utf16_lossy(&value[..(size as usize / 2).saturating_sub(1)]);
                games.push(full.rsplit('\\').next().unwrap_or_default().to_lowercase());
            }
        }
        let _ = RegCloseKey(root);
    }
    games
}

/// Keeps only ordinary short phrases and program names from a downloaded list:
/// it comes from the internet.
fn clean(downloaded: &str) -> String {
    let plain = |s: &str| (6..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b" +-'!".contains(&b));
    let mut out = String::new();
    for line in downloaded.lines().take(600).map(|l| l.trim().to_lowercase()) {
        let fine = if let Some(game) = line.strip_prefix("game=") {
            game.len() <= 64 && game.ends_with(".exe") && !game.contains(['\\', '/']) && !NOT_GAMES.contains(&game)
        } else if let Some(phrase) = line.strip_prefix("not=") {
            plain(phrase)
        } else {
            plain(line.strip_prefix('^').unwrap_or(&line))
        };
        if fine {
            out += &line;
            out.push('\n');
        }
    }
    out
}

/// Downloads the shared list, at most once an hour. Keeps the old copy if it
/// cannot.
pub fn fetch() {
    let (Some(checked), Some(kept)) = (file("database.checked"), file("database.txt")) else { return };
    let recent = std::fs::metadata(&checked).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a < Duration::from_secs(3600)));
    if recent {
        return;
    }
    let _ = kept.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(checked, "");
    let Ok(downloaded) = crate::update::curl("=https", &["--max-filesize", "65536", SHARED]) else { return };
    let new = clean(&downloaded);
    if !new.is_empty() && new != text("database.txt") {
        let half = kept.with_extension("new");
        if std::fs::write(&half, new).is_ok() {
            let _ = std::fs::rename(half, kept);
        }
    }
}

/// Counts the candidates of one saved clip. Returns those now sure enough,
/// which are added to your words.
pub fn learn(game: &str, candidates: HashSet<String>) -> Vec<String> {
    let mut counts: HashMap<(String, String), u32> = text("learned.txt")
        .lines()
        .filter_map(|l| {
            let mut parts = l.split('\t');
            Some(((parts.next()?.to_string(), parts.next()?.to_string()), parts.next()?.parse().ok()?))
        })
        .collect();
    let mut sure = Vec::new();
    for phrase in candidates {
        let count = counts.entry((game.to_string(), phrase.clone())).or_default();
        *count += 1;
        if *count == SURE {
            sure.push(phrase);
        }
    }
    if let Some(path) = file("learned.txt") {
        let lines: String = counts.iter().map(|((g, p), n)| format!("{g}\t{p}\t{n}\n")).collect();
        let _ = std::fs::write(path, lines);
    }
    if let (false, Ok(words)) = (sure.is_empty(), crate::clip::words_file()) {
        let mut all = std::fs::read_to_string(&words).unwrap_or_default();
        for phrase in &sure {
            all += &format!("\r\n# learned in {game}\r\n{phrase}\r\n");
        }
        let _ = std::fs::write(words, all);
    }
    sure
}

/// A new GitHub issue offering the learned words for everyone. It only opens
/// in the browser; nothing is sent unless you press the button there.
pub fn suggestion() -> Option<String> {
    let mut lines: Vec<String> = text("learned.txt")
        .lines()
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let (game, phrase, times) = (parts.next()?, parts.next()?, parts.next()?.parse::<u32>().ok()?);
            (times >= SURE).then(|| format!("{phrase} ({game})"))
        })
        .collect();
    lines.sort();
    lines.truncate(30);
    let encode = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect::<String>();
    (!lines.is_empty()).then(|| {
        format!("https://github.com/Arxhsz/lumen/issues/new?title={}&body={}", encode("New kill words"), encode(&lines.join("\n")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built_in() -> List {
        let mut list = List::default();
        list.add(BUILT_IN);
        list
    }

    #[test]
    fn kills() {
        let list = built_in();
        for yes in ["ELIMINATED\nsomeone", "ELIMINATED someone", "You knocked out Sam", "+100 Elimination", "DOUBLE KILL", "ENEMY DOWN", "Killing Spree!"] {
            assert!(!list.kills(yes, "").is_empty(), "{yes}");
        }
        for no in ["ELIMINATED BY someone", "ELIMINATED\nby someone", "You were eliminated", "Eliminations 17", "Kill The Player Who Killed You", "players eliminated", "ELIMINATED\nBY",
            "Sam was eliminated", "KILLED BY Sam", "Sam eliminated you", "You eliminated yourself", "Sam has slain an enemy", "Your teammate killed Sam", "Spectating: double kill", "FINAL KILLCAM",
            "Sam got a double kill", "Sam is on a killing spree", "Sam: enemy down", "Melee kills 12", "Get 10 headshot kills"] {
            assert!(list.kills(no, "").is_empty(), "{no}");
        }
    }

    #[test]
    fn second_read() {
        let mut list = built_in();
        assert_eq!(list.kills("hud", "ELIMINATED"), ["^eliminated"]);
        assert!(list.kills("Sam eliminated Alex", "eliminated").is_empty());
        assert!(list.kills("ELIMINATED BY Sam", "ELIMINATED\nBY").is_empty());
        list.add("^defeated");
        assert!(list.kills("Defeated by Sam", "").is_empty());
    }

    #[test]
    fn the_shared_list_is_all_usable() {
        let lines = BUILT_IN.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).count();
        assert_eq!(clean(BUILT_IN).lines().count(), lines);
        // Copies already installed read this many lines and bytes of it.
        assert!(BUILT_IN.lines().count() <= 600 && BUILT_IN.len() < 65_536);
        assert_eq!(clean("a\ngame=..\\x.exe\ngame=chrome.exe\n<script>alert</script>"), "");
    }

    #[test]
    fn learning_keeps_no_names() {
        let mut list = List::default();
        list.add("^eliminated");
        let screens = ["hud", "DEFEATED Sam", "You obliterated Alex", "hud", "hud", "hud"];
        let mut found: Vec<_> = list.candidates(&screens).into_iter().collect();
        found.sort();
        assert_eq!(found, ["^defeated", "you obliterated"]);
        // Always on screen: scenery, not an announcement.
        assert!(list.candidates(&["defeated"; 6]).is_empty());
    }
}

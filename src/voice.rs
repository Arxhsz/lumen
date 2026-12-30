//! "Lumen, clip that" and a few more: Windows' own speech recogniser, told to
//! listen for those sentences. It runs on this PC, nothing is kept or sent.
use std::time::{Duration, Instant};
use windows::core::{Interface, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, OpenEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, SYNCHRONIZATION_SYNCHRONIZE};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Clip,
    Record,
    Stop,
    Screenshot,
    CopyText,
    Share,
    ShareVideo,
    ShareShot,
}

/// What a sentence asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Said {
    /// The name on its own: the command comes next.
    Wake,
    Do(Command),
}

/// What is said for each command, after "lumen".
const CALLS: [(Command, &[&str]); 8] = [
    (Command::Clip, &["clip that", "clip this", "clip it", "clip", "save clip", "save that", "save that clip", "make a clip", "take a clip"]),
    (Command::Record, &[
        "record", "start recording", "start a recording", "begin recording", "record this", "record the screen", "record my screen",
    ]),
    (Command::Stop, &[
        "stop recording", "stop", "stop the recording", "stop my recording", "end recording", "end the recording", "finish recording",
        "stop record", "stop it",
    ]),
    (Command::Screenshot, &[
        "screenshot", "screen shot", "take a screenshot", "take screenshot", "screenshot this", "screen capture", "capture the screen",
        "take a picture", "snapshot",
    ]),
    (Command::CopyText, &["copy text", "copy the text", "copy this text", "copy that text", "grab the text", "grab text"]),
    (Command::Share, &[
        "share clip", "share the clip", "share that clip", "share my clip", "share last clip", "share the last clip", "share that",
        "send clip", "send the clip",
    ]),
    (Command::ShareVideo, &[
        "share video", "share the video", "share my video", "share last video", "share the last video", "share recent video",
        "share that video", "share recording", "share the recording", "send the video",
    ]),
    (Command::ShareShot, &[
        "share screenshot", "share the screenshot", "share my screenshot", "share that screenshot", "share last screenshot",
        "share the last screenshot", "share recent screenshot", "share screen shot", "share the picture", "send the screenshot",
    ]),
];
/// Said before "lumen" by some, and meaning nothing.
const GREETINGS: [&str; 2] = ["hey", "okay"];

/// The recogniser picks the nearest sentence it knows, so it is given the near
/// misses too.
const OTHERS: [&str; 9] = [
    "human", "hey human", "hey human clip that", "lemon", "human clip that", "human clip this", "movie clip that", "can you clip that", "did you clip this",
];

/// How sure it has to be, of the whole sentence and of the name in it (0 to 1).
const SURE: f32 = 0.68;
const SURE_OF_NAME: f32 = 0.40;
/// One short word is easier to mistake, so more is asked of it.
const SURE_OF_WAKE: f32 = 0.70;

/// How long after "Lumen" a command may follow, and how long one that was
/// said in the same breath shows as heard.
const WAITS: Duration = Duration::from_secs(6);
const SHOWS: Duration = Duration::from_secs(2);

/// Up while Lumen is showing that it heard its name, for the logo to see.
const LISTENING: PCWSTR = windows::core::w!("LumenListening");

/// True while the listener is listening for, or has just taken, a command.
pub fn listening() -> bool {
    unsafe {
        let Ok(event) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, LISTENING) else { return false };
        let up = WaitForSingleObject(event, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(event);
        up
    }
}

/// What a heard sentence asks for, if it was surely one. `awake` is true just
/// after the name was said on its own. With a recording running, less is
/// asked of "stop": a mistake there costs little, being ignored a lot.
fn meant(heard: &Heard, awake: bool, recording: bool) -> Option<Said> {
    let words = GREETINGS.iter().find_map(|g| heard.words.strip_prefix(g)?.strip_prefix(' ')).unwrap_or(&heard.words);
    if words == "lumen" {
        return (heard.sure >= SURE_OF_WAKE).then_some(Said::Wake);
    }
    let (named, rest) = match words.strip_prefix("lumen ") {
        Some(rest) => (Some(heard.name), rest),
        None => (None, words),
    };
    let (command, _) = CALLS.iter().find(|c| c.1.contains(&rest))?;
    let (sure, of_name) = if recording && *command == Command::Stop { (0.50, 0.10) } else { (SURE, SURE_OF_NAME) };
    let named = named.map_or(awake, |name| name >= of_name);
    (named && heard.sure >= sure).then_some(Said::Do(*command))
}

/// Every sentence the recogniser is given.
fn sentences() -> Vec<String> {
    let bare = CALLS.iter().flat_map(|c| c.1).map(|s| s.to_string());
    let named: Vec<String> = bare.clone().map(|s| format!("lumen {s}")).chain(["lumen".to_string()]).collect();
    let greeted = GREETINGS.iter().flat_map(|g| named.iter().map(move |s| format!("{g} {s}")));
    let others = OTHERS.iter().map(|s| s.to_string());
    greeted.chain(named.iter().cloned()).chain(bare).chain(others).collect()
}

/// The "listening" marker, taken down with the listening.
struct Shown(HANDLE);

impl Drop for Shown {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Listens until dropped.
pub struct Voice {
    stop: HANDLE,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The microphone it was started for.
    pub mic: String,
}

impl Voice {
    /// `said` is called, on the listening thread, with everything heard.
    pub fn start(mic: &str, said: fn(Said)) -> Option<Voice> {
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let (wanted, held) = (mic.to_string(), stop.0 as isize);
        let thread = std::thread::spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let stop = HANDLE(held as *mut _);
            let mut told = false;
            // Again after a change of microphone, or a while after a failure.
            loop {
                let wait = match listen(&wanted, stop, said) {
                    Ok(()) => 500,
                    Err(error) => {
                        if !std::mem::replace(&mut told, true) {
                            crate::log(&format!("voice clip: {}", error.message()));
                        }
                        15_000
                    }
                };
                if WaitForSingleObject(stop, wait) == WAIT_OBJECT_0 {
                    break;
                }
            }
            CoUninitialize();
        });
        Some(Voice { stop, thread: Some(thread), mic: mic.to_string() })
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            let _ = CloseHandle(self.stop);
        }
    }
}

fn text(given: Result<PWSTR>) -> String {
    let Ok(raw) = given else { return String::new() };
    unsafe {
        let text = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as _));
        text
    }
}

/// Every token of one of Speech's categories that has `needs`.
unsafe fn tokens(category: PCWSTR, needs: PCWSTR) -> Result<Vec<ISpObjectToken>> {
    let list: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
    list.SetId(category, false)?;
    let found = list.EnumTokens(needs, PCWSTR::null())?;
    let mut all = Vec::new();
    loop {
        let mut next = None;
        if found.Next(1, &mut next, None).is_err() {
            break;
        }
        let Some(token) = next else { break };
        all.push(token);
    }
    Ok(all)
}

/// Speech's own entry for the microphone Lumen records, if it has one.
unsafe fn chosen(wanted: &str) -> Option<ISpObjectToken> {
    let (id, name) = crate::sound::endpoint(wanted)?;
    let all = tokens(SPCAT_AUDIOIN, PCWSTR::null()).ok()?;
    let by_id = all.iter().find(|t| text(t.GetId()).to_lowercase().contains(&id.to_lowercase()));
    // Speech keeps only the first 31 letters of a device's name.
    let short: String = name.chars().take(31).collect();
    by_id.or_else(|| all.iter().find(|t| !short.is_empty() && text(t.GetStringValue(PCWSTR::null())).starts_with(&short))).cloned()
}

/// False where Windows has no English speech recognition to use.
pub fn available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| unsafe { tokens(SPCAT_RECOGNIZERS, windows::core::w!("Language=409")).is_ok_and(|t| !t.is_empty()) })
}

/// An English recogniser that knows the sentences, with its sound not yet set.
unsafe fn recogniser() -> Result<ISpRecognizer> {
    let recogniser: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)?;
    let english = tokens(SPCAT_RECOGNIZERS, windows::core::w!("Language=409"))?;
    let english = english.first().ok_or_else(|| windows::core::Error::new(E_FAIL, "Windows has no English speech recognition."))?;
    recogniser.SetRecognizer(english)?;
    Ok(recogniser)
}

unsafe fn grammar(recogniser: &ISpRecognizer, events: u64) -> Result<(ISpRecoContext, ISpRecoGrammar)> {
    let context = recogniser.CreateRecoContext()?;
    context.SetNotifyWin32Event()?;
    context.SetInterest(events, events)?;
    let grammar = context.CreateGrammar(1)?;
    grammar.ResetGrammar(0x409)?;
    // All in one rule: told apart by their words, not by their rule.
    let mut start = SPSTATEHANDLE::default();
    grammar.GetRule(PCWSTR::null(), 1, (SPRAF_TopLevel.0 | SPRAF_Active.0) as u32, true, &mut start)?;
    for sentence in sentences() {
        grammar.AddWordTransition(start, SPSTATEHANDLE::default(), &HSTRING::from(sentence), windows::core::w!(" "), SPWT_LEXICAL, 1.0, std::ptr::null())?;
    }
    grammar.Commit(0)?;
    grammar.SetRuleIdState(1, SPRS_ACTIVE)?;
    Ok((context, grammar))
}

/// An event number as the mask `SetInterest` takes, with the bits it insists on.
fn flag(event: SPEVENTENUM) -> u64 {
    1 << event.0 | 1 << SPEI_RESERVED1.0 | 1 << SPEI_RESERVED2.0
}

/// What was heard: the words, how sure of them, and how sure of the first one.
struct Heard {
    words: String,
    sure: f32,
    name: f32,
}

/// The next thing waiting, and whether it was the end of the sound.
unsafe fn next(context: &ISpRecoContext) -> Option<(Option<Heard>, bool)> {
    let mut event = SPEVENT::default();
    let mut got = 0;
    if context.GetEvents(1, &mut event, &mut got).is_err() || got == 0 {
        return None;
    }
    let kind = event._bitfield & 0xFFFF;
    if kind != SPEI_RECOGNITION.0 {
        return Some((None, kind == SPEI_END_SR_STREAM.0));
    }
    // The event hands over a reference, which dropping this gives back.
    let result = ISpRecoResult::from_raw(event.lParam.0 as *mut _);
    let Ok(phrase) = result.GetPhrase() else { return Some((None, false)) };
    let found = &(*phrase).Base;
    let elements = match found.pElements.is_null() {
        true => &[][..],
        false => std::slice::from_raw_parts(found.pElements, found.Rule.ulCountOfElements as usize),
    };
    let words: Vec<String> = elements.iter().map(|e| e.pszLexicalForm.to_string().unwrap_or_default().to_lowercase()).collect();
    let name = words.iter().position(|w| w == "lumen").map_or(0.0, |at| elements[at].SREngineConfidence);
    let heard = Heard { words: words.join(" "), sure: found.Rule.SREngineConfidence, name };
    CoTaskMemFree(Some(phrase as _));
    Some((Some(heard), false))
}

/// Listens to the microphone until told to stop, or it changes.
unsafe fn listen(wanted: &str, stop: HANDLE, said: fn(Said)) -> Result<()> {
    let recogniser = recogniser()?;
    let device = crate::sound::endpoint(wanted).map(|d| d.0);
    match chosen(wanted) {
        Some(token) => recogniser.SetInput(&token, true)?,
        None => {
            let default: windows::core::IUnknown = CoCreateInstance(&SpMMAudioIn, None, CLSCTX_ALL)?;
            recogniser.SetInput(&default, true)?;
        }
    }
    let (context, _grammar) = grammar(&recogniser, flag(SPEI_RECOGNITION) | flag(SPEI_END_SR_STREAM))?;
    recogniser.SetRecoState(SPRST_ACTIVE_ALWAYS)?;
    let waits = [stop, context.GetNotifyEventHandle()];
    let shown = Shown(CreateEventW(None, true, false, LISTENING)?);
    let mut last: Option<(Command, Instant)> = None; // so one sentence is one action
    let mut awake: Option<Instant> = None; // "Lumen" was said; a command may follow
    let mut until: Option<Instant> = None; // how long the logo shows it
    loop {
        let wait = if until.is_some() { 100 } else { 5000 };
        if WaitForMultipleObjects(&waits, false, wait) == WAIT_OBJECT_0 {
            break;
        }
        while let Some((heard, ended)) = next(&context) {
            let meaning = heard.as_ref().and_then(|h| meant(h, awake.is_some_and(|at| at.elapsed() < WAITS), crate::record::running()));
            // Only calls by name are noted, to show why one was passed over.
            if let Some(h) = heard.as_ref().filter(|h| meaning.is_none() && h.words.split(' ').any(|w| w == "lumen")) {
                crate::log(&format!("voice: passed over \"{}\", sure {:.2}, name {:.2}", h.words, h.sure, h.name));
            }
            match meaning {
                Some(Said::Wake) => {
                    awake = Some(Instant::now());
                    until = Some(Instant::now() + WAITS);
                    let _ = SetEvent(shown.0);
                    said(Said::Wake);
                }
                Some(Said::Do(command)) => {
                    awake = None;
                    until = Some(Instant::now() + SHOWS);
                    let _ = SetEvent(shown.0);
                    if last.is_none_or(|(was, at)| was != command || at.elapsed() >= Duration::from_secs(4)) {
                        last = Some((command, Instant::now()));
                        said(Said::Do(command));
                    }
                }
                None => {}
            }
            if ended {
                return Ok(());
            }
        }
        if until.is_some_and(|at| Instant::now() >= at) {
            until = None;
            let _ = ResetEvent(shown.0);
        }
        // Another microphone was plugged in or made the default.
        if wait == 5000 && crate::sound::endpoint(wanted).map(|d| d.0) != device {
            break;
        }
    }
    let _ = recogniser.SetRecoState(SPRST_INACTIVE_WITH_PURGE);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sentence heard in a sound file.
    unsafe fn hear(file: &std::path::Path) -> Result<Vec<Heard>> {
        let recogniser = recogniser()?;
        let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)?;
        stream.BindToFile(&HSTRING::from(file.as_os_str()), SPFM_OPEN_READONLY, None, None, 0)?;
        recogniser.SetInput(&stream, true)?;
        let (context, _grammar) = grammar(&recogniser, flag(SPEI_RECOGNITION) | flag(SPEI_END_SR_STREAM))?;
        recogniser.SetRecoState(SPRST_ACTIVE_ALWAYS)?;
        let mut all = Vec::new();
        loop {
            if WaitForSingleObject(context.GetNotifyEventHandle(), 20_000) != WAIT_OBJECT_0 {
                return Err(windows::core::Error::new(E_FAIL, "the file never ended"));
            }
            while let Some((heard, ended)) = next(&context) {
                all.extend(heard);
                if ended {
                    return Ok(all);
                }
            }
        }
    }

    /// Run by hand on a folder of spoken files, named for what they should do:
    /// `Clip-1.wav`, `Record-2.wav`, and `no-3.wav` for nothing at all.
    /// `LUMEN_VOICE_TEST=folder cargo test spoken_files -- --ignored`
    #[test]
    #[ignore]
    fn spoken_files() {
        let folder = std::env::var("LUMEN_VOICE_TEST").expect("LUMEN_VOICE_TEST");
        let mut wrong = 0;
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            for file in std::fs::read_dir(folder).unwrap().flatten().map(|f| f.path()) {
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                let heard = hear(&file).unwrap();
                let mut awake = false;
                let mut did = Vec::new();
                for said in heard.iter().filter_map(|h| {
                    let said = meant(h, awake, false);
                    awake |= said == Some(Said::Wake);
                    said
                }) {
                    did.push(match said {
                        Said::Wake => "Wake".to_string(),
                        Said::Do(command) => format!("{command:?}"),
                    });
                }
                let wanted = name.split('-').next().unwrap();
                let right = if wanted == "no" { did.is_empty() } else { did.join("+") == wanted || did.join("+") == format!("Wake+{wanted}") };
                wrong += usize::from(!right);
                println!("{} {name} {} [{}]", if right { "ok   " } else { "WRONG" }, did.join(" "), heard.iter().map(|h| format!("{}:{:.2}/{:.2}", h.words.replace(' ', "_"), h.sure, h.name)).collect::<Vec<_>>().join(" "));
            }
        }
        println!("{wrong} wrong");
    }

    /// Opens the real microphone for a moment. `cargo test -- --ignored`
    #[test]
    #[ignore]
    fn microphone_opens() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            println!("speech has an entry for the chosen microphone: {}", chosen("").is_some());
            let stop = CreateEventW(None, true, false, None).unwrap();
            let held = stop.0 as isize;
            let end = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(20));
                let _ = SetEvent(HANDLE(held as *mut _));
            });
            // Sound must really be arriving, not just the device opening.
            let recogniser = recogniser().unwrap();
            recogniser.SetInput(&chosen("").unwrap(), true).unwrap();
            let (_context, _grammar) = grammar(&recogniser, flag(SPEI_RECOGNITION)).unwrap();
            recogniser.SetRecoState(SPRST_ACTIVE_ALWAYS).unwrap();
            std::thread::sleep(std::time::Duration::from_secs(3));
            let mut status = SPRECOGNIZERSTATUS::default();
            recogniser.GetStatus(&mut status).unwrap();
            println!("audio bytes taken in after 3 s: {}", status.AudioStatus.CurDevicePos);
            drop((_context, _grammar, recogniser));
            listen("", stop, |_| {}).unwrap();
            end.join().unwrap();
        }
    }

    /// Stops a recording that is really running, from a spoken file.
    /// `LUMEN_VOICE_STOP=stop.wav cargo test stops_a_recording -- --ignored`
    #[test]
    #[ignore]
    fn stops_a_recording() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            assert!(crate::record::running(), "start a recording first");
            let heard = hear(std::path::Path::new(&std::env::var("LUMEN_VOICE_STOP").unwrap())).unwrap();
            let said = heard.iter().find_map(|h| meant(h, false, true));
            assert_eq!(said, Some(Said::Do(Command::Stop)));
            crate::obey(Said::Do(Command::Stop));
            std::thread::sleep(std::time::Duration::from_secs(4));
            assert!(!crate::record::running(), "still recording");
        }
    }
}

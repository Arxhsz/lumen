//! What the PC plays and what the microphone hears, mixed into one track.
//! It is read from the recording loop, on the same clock as the pictures, with
//! silence filled in wherever a device sends nothing.
use std::collections::VecDeque;
use windows::core::Result;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const RATE: u32 = 48_000; // frames a second, stereo, 16 bit

struct Source {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    waiting: VecDeque<i16>,
    /// How far into the future the device stamps its sound. Some speakers report
    /// when a sound will be heard instead of when it was made.
    ahead: i64,
    lost: bool, // the device stopped answering
    mic: bool,
}

impl Source {
    fn open(device: &IMMDevice, loopback: bool) -> Result<Source> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: 1, // PCM
                nChannels: 2,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            if loopback {
                flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &format, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Source { client, capture, waiting: VecDeque::new(), ahead: 0, lost: false, mic: !loopback })
        }
    }

    /// Takes everything the device has ready and puts it where it belongs on the
    /// recording's clock: `waiting` starts at frame `given`, and `base` is when
    /// frame 0 was. A device that was unplugged simply stops adding.
    fn read(&mut self, base: i64, given: u64) {
        let mut packets = Vec::new();
        unsafe {
            loop {
                match self.capture.GetNextPacketSize() {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(_) => {
                        self.lost = true;
                        break;
                    }
                }
                let (mut data, mut frames, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0u64);
                if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut at)).is_err() {
                    break;
                }
                let count = frames as usize * 2;
                let pcm = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    vec![0; count]
                } else {
                    std::slice::from_raw_parts(data as *const i16, count).to_vec()
                };
                packets.push((at as i64, pcm));
                let _ = self.capture.ReleaseBuffer(frames);
            }
        }
        // Nothing can have been captured after now. The newest packet is the
        // freshest, so it shows how far ahead the stamps are.
        if let Some((at, pcm)) = packets.last() {
            let ends = at + (pcm.len() / 2) as i64 * 10_000_000 / RATE as i64;
            self.ahead = self.ahead.max(ends - clock()).min(6_000_000);
        }
        for (at, pcm) in packets {
            let end = given as i64 + (self.waiting.len() / 2) as i64;
            let mut start = (at - self.ahead - base) * RATE as i64 / 10_000_000;
            // Packets that follow on from each other are joined up exactly.
            if (start - end).abs() < RATE as i64 / 50 {
                start = end;
            }
            // Nothing was captured in between: that is silence.
            if start > end {
                self.waiting.extend(std::iter::repeat_n(0, (start - end) as usize * 2));
            }
            let skip = ((end - start).max(0) as usize * 2).min(pcm.len());
            self.waiting.extend(&pcm[skip..]);
        }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

pub struct Sound {
    sources: Vec<Source>,
    given: u64, // frames handed out so far
    base: i64,  // the performance counter at frame 0, in 100 ns
    defaults: String, // which devices were the default when opened
    pub mic_missing: bool,
}

/// The performance counter in 100 ns units, the clock the devices stamp with.
fn clock() -> i64 {
    let (mut now, mut per_second) = (0, 1);
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut per_second);
    }
    (now as i128 * 10_000_000 / per_second as i128) as i64
}

fn defaults() -> String {
    unsafe {
        let Ok(devices) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return String::new();
        };
        [(eRender, eConsole), (eRender, eCommunications), (eCapture, eCommunications)]
            .iter()
            .map(|&(way, role)| devices.GetDefaultAudioEndpoint(way, role).map(|d| id(&d)).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("|")
    }
}

fn id(device: &IMMDevice) -> String {
    unsafe {
        let Ok(raw) = device.GetId() else { return String::new() };
        let text = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as _));
        text
    }
}

impl Sound {
    /// `None` if neither is wanted or nothing could be opened.
    pub fn open(pc: bool, mic: bool) -> Option<Sound> {
        let mut sources = Vec::new();
        let mut mic_missing = mic;
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            if pc {
                // Voice chat may play on its own device, so listen to that one too.
                let mut heard = Vec::new();
                for role in [eConsole, eCommunications] {
                    let Ok(device) = devices.GetDefaultAudioEndpoint(eRender, role) else { continue };
                    let name = id(&device);
                    if !heard.contains(&name) {
                        heard.push(name);
                        sources.extend(Source::open(&device, true).ok());
                    }
                }
            }
            if mic {
                let device = devices.GetDefaultAudioEndpoint(eCapture, eCommunications);
                if let Ok(source) = device.and_then(|d| Source::open(&d, false)) {
                    sources.push(source);
                    mic_missing = false;
                }
            }
        }
        (!sources.is_empty() || mic_missing).then_some(Sound { sources, given: 0, base: clock(), defaults: defaults(), mic_missing })
    }

    /// Call as the first picture is taken, so both start from the same moment.
    pub fn begin(&mut self) {
        self.base = clock();
    }

    /// True once Windows has switched to another speaker or microphone, or one
    /// of those being heard has stopped answering.
    pub fn changed(&self) -> bool {
        defaults() != self.defaults || self.sources.iter().any(|s| s.lost)
    }

    /// Carries on the timeline of the one being replaced.
    pub fn take_over(&mut self, old: &Sound) {
        self.base = old.base;
        self.given = old.given;
    }

    pub fn devices(&self) -> usize {
        self.sources.len()
    }

    pub fn working(&self) -> bool {
        !self.sources.is_empty()
    }

    /// The mix from where the last call ended up to `until` (100 ns units):
    /// the samples, their start and their length.
    pub fn mix(&mut self, until: i64) -> Option<(Vec<i16>, i64, i64)> {
        let (pc, mic, time, length) = self.apart(until)?;
        Some((add(&pc, &mic), time, length))
    }

    /// As `mix`, but what the PC plays and what the microphone hears stay apart.
    pub fn apart(&mut self, until: i64) -> Option<(Vec<i16>, Vec<i16>, i64, i64)> {
        for source in &mut self.sources {
            source.read(self.base, self.given);
        }
        let due = (until.max(0) as u64) * RATE as u64 / 10_000_000;
        let frames = due.saturating_sub(self.given);
        if frames < RATE as u64 / 100 {
            return None;
        }
        let mut mixed = [vec![0i16; frames as usize * 2], vec![0i16; frames as usize * 2]];
        for source in &mut self.sources {
            let part = &mut mixed[usize::from(source.mic)];
            for (total, sample) in part.iter_mut().zip(source.waiting.drain(..source.waiting.len().min(frames as usize * 2))) {
                *total = total.saturating_add(sample);
            }
        }
        let time = (self.given * 10_000_000 / RATE as u64) as i64;
        self.given = due;
        let end = (due * 10_000_000 / RATE as u64) as i64;
        let [pc, mic] = mixed;
        Some((pc, mic, time, end - time))
    }
}

/// Two sounds at once. Either may be empty.
pub fn add(one: &[i16], other: &[i16]) -> Vec<i16> {
    if other.is_empty() {
        return one.to_vec();
    }
    one.iter().zip(other).map(|(a, b)| a.saturating_add(*b)).collect()
}

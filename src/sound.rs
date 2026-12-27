//! What the PC plays and what the microphone hears, mixed into one track.
//! It is read from the recording loop, on the same clock as the pictures, with
//! silence filled in wherever a device sends nothing.
use std::collections::VecDeque;
use windows::core::Result;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

pub const RATE: u32 = 48_000; // frames a second, stereo, 16 bit

struct Source {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    waiting: VecDeque<i16>,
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
            Ok(Source { client, capture, waiting: VecDeque::new() })
        }
    }

    /// Takes everything the device has ready. A device that was unplugged
    /// simply stops adding.
    fn read(&mut self) {
        unsafe {
            while self.capture.GetNextPacketSize().is_ok_and(|frames| frames > 0) {
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                if self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None).is_err() {
                    return;
                }
                let count = frames as usize * 2;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.waiting.extend(std::iter::repeat_n(0, count));
                } else {
                    self.waiting.extend(std::slice::from_raw_parts(data as *const i16, count));
                }
                let _ = self.capture.ReleaseBuffer(frames);
            }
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
    pub mic_missing: bool,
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
        (!sources.is_empty() || mic_missing).then_some(Sound { sources, given: 0, mic_missing })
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
        for source in &mut self.sources {
            source.read();
        }
        let due = (until.max(0) as u64) * RATE as u64 / 10_000_000;
        let frames = due.saturating_sub(self.given);
        if frames < RATE as u64 / 100 {
            return None;
        }
        let mut mixed = vec![0i32; frames as usize * 2];
        for source in &mut self.sources {
            for (total, sample) in mixed.iter_mut().zip(source.waiting.drain(..source.waiting.len().min(frames as usize * 2))) {
                *total += sample as i32;
            }
            // A device clock running fast must not make its sound lag further and further.
            let most = RATE as usize; // half a second of stereo
            if source.waiting.len() > most {
                let extra = (source.waiting.len() - most) & !1;
                source.waiting.drain(..extra);
            }
        }
        let time = (self.given * 10_000_000 / RATE as u64) as i64;
        self.given = due;
        let end = (due * 10_000_000 / RATE as u64) as i64;
        let pcm = mixed.into_iter().map(|v| v.clamp(i16::MIN as i32, i16::MAX as i32) as i16).collect();
        Some((pcm, time, end - time))
    }
}

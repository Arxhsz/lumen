//! What the PC plays and what the microphone hears, mixed into one track.
//! It is read from the recording loop, on the same clock as the pictures, with
//! silence filled in wherever a device sends nothing.
use crate::chime::{self, Mark};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{implement, Interface, Ref, Result, HRESULT, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::System::Com::STGM_READ;
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, BLOB, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, OpenProcess, SetThreadPriority, WaitForSingleObject, PROCESS_SYNCHRONIZE, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

pub const RATE: u32 = 48_000; // frames a second, stereo, 16 bit

struct Source {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pump: Option<Pump>,
    waiting: VecDeque<i16>,
    /// How far into the future the device stamps its sound. Some speakers report
    /// when a sound will be heard instead of when it was made.
    ahead: i64,
    lost: bool, // the device stopped answering
    mic: bool,
}

type Packets = Vec<(i64, Vec<i16>)>; // when, and the samples

/// Moves everything ready into `packets`. False if the device stopped answering.
fn drain(capture: &IAudioCaptureClient, packets: &mut Packets) -> bool {
    unsafe {
        loop {
            match capture.GetNextPacketSize() {
                Ok(0) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
            let (mut data, mut frames, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0u64);
            if capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut at)).is_err() {
                return true;
            }
            let count = frames as usize * 2;
            let pcm = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                vec![0; count]
            } else {
                std::slice::from_raw_parts(data as *const i16, count).to_vec()
            };
            packets.push((at as i64, pcm));
            let _ = capture.ReleaseBuffer(frames);
        }
    }
}

/// Empties a device as each packet arrives, on a thread of its own. "Process
/// loopback" holds only a few hundredths of a second, whatever is asked for,
/// so waiting for the recording loop to come round would lose sound.
struct Pump {
    packets: Arc<Mutex<Packets>>,
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Capture clients may be used from any thread of the multithreaded apartment.
struct Capture(IAudioCaptureClient);
unsafe impl Send for Capture {}

impl Pump {
    fn start(capture: IAudioCaptureClient, ready: HANDLE) -> Pump {
        let (packets, stop, lost) = (Arc::new(Mutex::new(Packets::new())), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (to, stopping, failed) = (packets.clone(), stop.clone(), lost.clone());
        let (capture, ready) = (Capture(capture), ready.0 as isize);
        let thread = std::thread::spawn(move || {
            let capture = capture;
            let ready = HANDLE(ready as *mut _);
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                let mut new = Packets::new();
                while !stopping.load(Ordering::Relaxed) {
                    WaitForSingleObject(ready, 100);
                    if !drain(&capture.0, &mut new) {
                        failed.store(true, Ordering::Relaxed);
                        break;
                    }
                    if let Ok(mut held) = to.lock() {
                        held.append(&mut new);
                    }
                }
                let _ = CloseHandle(ready);
                CoUninitialize();
            }
        });
        Pump { packets, stop, lost, thread: Some(thread) }
    }
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Source {
    fn open(device: &IMMDevice, loopback: bool) -> Result<Source> {
        unsafe { Source::start(device.Activate(CLSCTX_ALL, None)?, loopback, false) }
    }

    /// Everything the PC plays, on any device, apart from what one process
    /// (and any it started) plays. Needs a recent Windows.
    fn all_but(process: u32) -> Result<Source> {
        unsafe { Source::start(without(process)?, true, true) }
    }

    fn start(client: IAudioClient, loopback: bool, pumped: bool) -> Result<Source> {
        unsafe {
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
            if pumped {
                flags |= AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            }
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 5_000_000, 0, &format, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            let ready = if pumped {
                let ready = CreateEventW(None, false, false, None)?;
                client.SetEventHandle(ready)?;
                Some(ready)
            } else {
                None
            };
            client.Start()?;
            let pump = ready.map(|ready| Pump::start(capture.clone(), ready));
            Ok(Source { client, capture, pump, waiting: VecDeque::new(), ahead: 0, lost: false, mic: !loopback })
        }
    }

    /// Takes everything the device has ready and puts it where it belongs on the
    /// recording's clock: `waiting` starts at frame `given`, and `base` is when
    /// frame 0 was. A device that was unplugged simply stops adding.
    fn read(&mut self, base: i64, given: u64) {
        let packets = match &self.pump {
            Some(pump) => {
                self.lost |= pump.lost.load(Ordering::Relaxed);
                pump.packets.lock().map(|mut held| std::mem::take(&mut *held)).unwrap_or_default()
            }
            None => {
                let mut packets = Vec::new();
                self.lost |= !drain(&self.capture, &mut packets);
                packets
            }
        };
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
        self.pump = None; // nothing signals its event any more
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(std::sync::mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// A "process loopback" client that hears every process but this one's tree.
unsafe fn without(process: u32) -> Result<IAudioClient> {
    // On the heap, and left there if Windows never answers: it may still be reading.
    let params = Box::into_raw(Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    }));
    // Never cleared: clearing would free the parameters as if COM had made them.
    let mut value = ManuallyDrop::new(PROPVARIANT::default());
    let inner = &mut *value.Anonymous.Anonymous;
    inner.vt = VT_BLOB;
    inner.Anonymous.blob = BLOB { cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: params.cast() };
    let (send, done) = std::sync::mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(send).into();
    let operation = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*value), &handler)?;
    done.recv_timeout(std::time::Duration::from_secs(2)).map_err(|_| windows::core::Error::from(E_FAIL))?;
    drop(Box::from_raw(params));
    let (mut result, mut client) = (HRESULT(0), None);
    operation.GetActivateResult(&mut result, &mut client)?;
    result.ok()?;
    client.ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast()
}

/// The chime helper a capture is leaving out, watched in case it goes.
struct Left(HANDLE);

impl Left {
    /// The PC's sound without our own chimes, if this Windows can do that.
    fn out() -> Result<(Source, Left)> {
        let process = chime::helper().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let watch = Left(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process)? });
        Ok((Source::all_but(process)?, watch))
    }

    fn gone(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) != WAIT_TIMEOUT }
    }
}

impl Drop for Left {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Sound {
    left_out: Option<Left>,
    _marks: Vec<Mark>, // tells the other processes what is being heard
    sources: Vec<Source>,
    given: u64, // frames handed out so far
    base: i64,  // the performance counter at frame 0, in 100 ns
    defaults: String, // which devices were the default when opened
    pub mic_missing: bool,
    wanted: String, // the microphone chosen
    /// How loud the microphone goes in, in percent. May change while recording.
    pub gain: u32,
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

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// The chosen microphone if it is plugged in, otherwise the one Windows uses.
fn microphone(devices: &IMMDeviceEnumerator, wanted: &str) -> Result<IMMDevice> {
    unsafe {
        if !wanted.is_empty() {
            if let Ok(device) = devices.GetDevice(&HSTRING::from(wanted)) {
                if device.GetState() == Ok(DEVICE_STATE_ACTIVE) {
                    return Ok(device);
                }
            }
        }
        devices.GetDefaultAudioEndpoint(eCapture, eCommunications)
    }
}

/// The microphone that would be recorded: Windows' id and full name.
pub fn endpoint(wanted: &str) -> Option<(String, String)> {
    unsafe {
        let device = microphone(&enumerator().ok()?, wanted).ok()?;
        let name = device.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName));
        Some((id(&device), name.map(|v| v.to_string()).unwrap_or_default()))
    }
}

/// The microphones plugged in: Windows' id and a name to show.
pub fn microphones() -> Vec<(String, String)> {
    let mut found = Vec::new();
    unsafe {
        let Ok(list) = enumerator().and_then(|e| e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)) else { return found };
        for n in 0..list.GetCount().unwrap_or(0) {
            let Ok(device) = list.Item(n) else { continue };
            let name = device.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName));
            let name = name.map(|v| v.to_string()).unwrap_or_default();
            found.push((id(&device), short_name(&name)));
        }
    }
    found
}

/// "Microphone (3- HyperX SoloCast)" is the SoloCast to anyone reading it.
fn short_name(name: &str) -> String {
    let inside = name.split_once('(').and_then(|(_, rest)| rest.strip_suffix(')')).unwrap_or(name);
    let inside = match inside.split_once("- ") {
        Some((number, rest)) if number.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => inside,
    };
    inside.to_string()
}

/// Watches the microphone that would be recorded, without recording it.
pub struct Ear {
    volume: IAudioEndpointVolume,
    meter: IAudioMeterInformation,
}

impl Ear {
    pub fn on(wanted: &str) -> Option<Ear> {
        unsafe {
            let device = microphone(&enumerator().ok()?, wanted).ok()?;
            Some(Ear { volume: device.Activate(CLSCTX_ALL, None).ok()?, meter: device.Activate(CLSCTX_ALL, None).ok()? })
        }
    }

    /// Muted in Windows, or by the microphone's own mute.
    pub fn muted(&self) -> bool {
        unsafe { self.volume.GetMute().is_ok_and(|m| m.as_bool()) || self.volume.GetMasterVolumeLevelScalar().is_ok_and(|v| v < 0.01) }
    }

    /// How loud it is now, 0 to 1. Only moves while something is listening.
    pub fn level(&self) -> f32 {
        unsafe { self.meter.GetPeakValue().unwrap_or(0.0) }
    }
}

/// Keeps a microphone open, without keeping anything, so its level can be shown.
pub struct Listening(Source);

impl Listening {
    pub fn to(wanted: &str) -> Option<Listening> {
        let device = microphone(&enumerator().ok()?, wanted).ok()?;
        Source::open(&device, false).ok().map(Listening)
    }

    pub fn discard(&mut self) {
        let mut heard = Packets::new();
        drain(&self.0.capture, &mut heard);
    }
}

fn defaults(wanted: &str) -> String {
    unsafe {
        let Ok(devices) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return String::new();
        };
        [(eRender, eConsole), (eRender, eCommunications), (eCapture, eCommunications)]
            .iter()
            .map(|&(way, role)| devices.GetDefaultAudioEndpoint(way, role).map(|d| id(&d)).unwrap_or_default())
            .chain([microphone(&devices, wanted).map(|d| id(&d)).unwrap_or_default()])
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
    pub fn open(pc: bool, mic: bool, wanted: &str) -> Option<Sound> {
        let mut sources = Vec::new();
        let mut mic_missing = mic;
        let (mut left_out, mut marks) = (None, Vec::new());
        if pc {
            match Left::out() {
                Ok((source, helper)) => {
                    sources.push(source);
                    left_out = Some(helper);
                }
                Err(error) => crate::log(&format!("hearing all of the PC, so no chimes meanwhile: {}", error.message())),
            }
            marks.extend(Mark::new(chime::HEARING));
        }
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            if pc && left_out.is_none() {
                // Where the chimes cannot be left out, they keep quiet instead.
                marks.extend(Mark::new(chime::HEARING_ALL));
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
                if let Ok(source) = microphone(&devices, wanted).and_then(|d| Source::open(&d, false)) {
                    sources.push(source);
                    mic_missing = false;
                }
            }
        }
        (!sources.is_empty() || mic_missing).then_some(Sound { left_out, _marks: marks, sources, given: 0, base: clock(), defaults: defaults(wanted), wanted: wanted.to_string(), mic_missing, gain: 100 })
    }

    /// Call as the first picture is taken, so both start from the same moment.
    pub fn begin(&mut self) {
        self.base = clock();
    }

    /// True once Windows has switched to another speaker or microphone, one of
    /// those being heard has stopped answering, or the chime helper has gone.
    pub fn changed(&self) -> bool {
        defaults(&self.wanted) != self.defaults || self.sources.iter().any(|s| s.lost) || self.left_out.as_ref().is_some_and(Left::gone)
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
        let [pc, mut mic] = mixed;
        amplify(&mut mic, self.gain);
        Some((pc, mic, time, end - time))
    }
}

/// Makes a sound louder or quieter, stopping at the loudest there is.
fn amplify(sound: &mut [i16], percent: u32) {
    if percent != 100 {
        for sample in sound {
            *sample = (i32::from(*sample) * percent as i32 / 100).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
        }
    }
}

/// Two sounds at once. Either may be empty.
pub fn add(one: &[i16], other: &[i16]) -> Vec<i16> {
    if other.is_empty() {
        return one.to_vec();
    }
    one.iter().zip(other).map(|(a, b)| a.saturating_add(*b)).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn volume_scales_and_stops_at_the_loudest() {
        let mut sound = [1000, -1000, 30000, -30000];
        super::amplify(&mut sound, 200);
        assert_eq!(sound, [2000, -2000, i16::MAX, i16::MIN]);
        super::amplify(&mut sound, 0);
        assert_eq!(sound, [0; 4]);
    }
}

//! Records an area of the screen to an MP4, using the video encoder built into Windows.
use crate::draw::{rect, Dib, Painter};
use crate::sound::Sound;
use crate::{config, gpu, hud};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_MENU, VK_SNAPSHOT};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK,
    RID_INPUT, RIM_TYPEKEYBOARD,
};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, OpenEventW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, EVENT_MODIFY_STATE, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;

const STOP_EVENT: PCWSTR = w!("LumenStopRecording");

static KEYS_READY: AtomicBool = AtomicBool::new(false);
static STOP_CLICKED: AtomicBool = AtomicBool::new(false);

/// Asks a running recording to finish. False if nothing is recording.
pub fn running() -> bool {
    unsafe { OpenEventW(EVENT_MODIFY_STATE, false, STOP_EVENT).map(|event| CloseHandle(event)).is_ok() }
}

pub fn stop_running() -> bool {
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, STOP_EVENT) else { return false };
        let _ = SetEvent(event);
        let _ = CloseHandle(event);
        true
    }
}

/// <video folder>\<year-month>\Rec_<date>_<time>.mp4
pub fn new_path(videos: &str, kind: &str) -> Result<String> {
    let t = unsafe { GetLocalTime() };
    let folder = format!("{videos}\\{:04}-{:02}", t.wYear, t.wMonth);
    // Not asked of another drive or a NAS: one that is off would hold up the save.
    let away = crate::store::elsewhere(&folder);
    if !away && std::fs::create_dir_all(&folder).is_err() {
        return Err(windows::core::Error::from(E_FAIL));
    }
    // Names that read as what they are.
    let label = match kind {
        "Rec" => "Recording",
        "Kill" => "Kill clip",
        other => other,
    };
    let name = format!(
        "{folder}\\{label} {:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    // Two in the same second must not write over each other.
    let taken = |path: &String| if away { crate::store::queued(path) } else { std::path::Path::new(path).exists() };
    Ok((1..)
        .map(|n| if n == 1 { format!("{name}.mp4") } else { format!("{name} ({n}).mp4") })
        .find(|path| !taken(path))
        .unwrap_or_default())
}

pub struct Video {
    writer: IMFSinkWriter,
    stream: u32,
    audio: Option<u32>,
    width: usize,
    height: usize,
}

/// BGRA to NV12 (studio range, BT.709), the form video encoders work in.
/// Doing it here keeps black black and white white. The picture is cut into
/// strips so several cores can work at once.
fn to_nv12(bgra: &[u8], width: usize, out: &mut [u8]) {
    let (luma, chroma) = out.split_at_mut(bgra.len() / 4);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
    let rows = (bgra.len() / (width * 4)).div_ceil(cores * 2) * 2; // even, for the colour pairs
    std::thread::scope(|scope| {
        for ((source, luma), chroma) in bgra
            .chunks(rows * width * 4)
            .zip(luma.chunks_mut(rows * width))
            .zip(chroma.chunks_mut(rows * width / 2))
        {
            scope.spawn(move || strip_to_nv12(source, width, luma, chroma));
        }
    });
}

fn strip_to_nv12(bgra: &[u8], width: usize, luma: &mut [u8], chroma: &mut [u8]) {
    for (p, y) in bgra.chunks_exact(4).zip(luma.iter_mut()) {
        let (b, g, r) = (p[0] as u32, p[1] as u32, p[2] as u32);
        *y = ((47 * r + 157 * g + 16 * b + 128) >> 8) as u8 + 16;
    }
    // One colour sample for every two by two pixels.
    for (pair, target) in bgra.chunks_exact(width * 8).zip(chroma.chunks_exact_mut(width)) {
        let (top, bottom) = pair.split_at(width * 4);
        for ((a, c), uv) in top.chunks_exact(8).zip(bottom.chunks_exact(8)).zip(target.chunks_exact_mut(2)) {
            let sum = |i: usize| (a[i] as i32 + a[i + 4] as i32 + c[i] as i32 + c[i + 4] as i32 + 2) >> 2;
            let (b, g, r) = (sum(0), sum(1), sum(2));
            uv[0] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
            uv[1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
        }
    }
}

/// One way of getting the screen into the file.
/// The size of each kind of sound track, in bytes a second. Windows lists a
/// file's tracks in no useful order, so this is also how they are told apart.
pub const MIXED: u32 = 20_000;
pub const PC_ONLY: u32 = 24_000;
pub const MIC_ONLY: u32 = 16_000;

/// Adds an AAC sound track fed with 48 kHz stereo samples.
pub fn add_sound(writer: &IMFSinkWriter, bytes: u32) -> Result<u32> {
    unsafe {
        let track = |format: &windows::core::GUID, bytes: u32| -> Result<IMFMediaType> {
            let media = MFCreateMediaType()?;
            media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            media.SetGUID(&MF_MT_SUBTYPE, format)?;
            media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, crate::sound::RATE)?;
            media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            media.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
            Ok(media)
        };
        let audio = writer.AddStream(&track(&MFAudioFormat_AAC, bytes)?)?;
        let samples = track(&MFAudioFormat_PCM, crate::sound::RATE * 4)?;
        samples.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
        writer.SetInputMediaType(audio, &samples, None)?;
        Ok(audio)
    }
}

pub fn sound_sample(pcm: &[i16], time: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let length = std::mem::size_of_val(pcm);
        let buffer = MFCreateMemoryBuffer(length as u32)?;
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr().cast(), data, length);
        buffer.Unlock()?;
        buffer.SetCurrentLength(length as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(time)?;
        sample.SetSampleDuration(duration)?;
        Ok(sample)
    }
}

pub trait Recorder {
    /// Adds what is on screen now. False if this moment had to be skipped.
    fn add(&mut self, time: i64, duration: i64) -> Result<bool>;
    fn hear(&mut self, pcm: Vec<i16>, time: i64, duration: i64) -> Result<()>;
    fn finish(self: Box<Self>) -> Result<()>;
    fn about(&self) -> String;
}

/// The fallback: grab with the processor, convert and encode on another thread.
struct Cpu {
    frame: Dib,
    at: (i32, i32),
    frames: SyncSender<Packet>,
    spare: Receiver<Vec<u8>>,
    encoder: std::thread::JoinHandle<Result<()>>,
}

impl Cpu {
    fn new(path: &str, screen: RECT, width: u32, height: u32, fps: u32, mbps: u32, hevc: bool, sound: bool) -> Result<Cpu> {
        let (frames, frames_in) = sync_channel::<Packet>(3);
        let (spare_out, spare) = channel();
        let path = path.to_string();
        let encoder = std::thread::spawn(move || encode(path, width, height, fps, mbps, hevc, sound, frames_in, spare_out));
        Ok(Cpu { frame: Dib::new(width as i32, height as i32)?, at: (screen.left, screen.top), frames, spare, encoder })
    }
}

impl Recorder for Cpu {
    fn add(&mut self, time: i64, duration: i64) -> Result<bool> {
        grab(&self.frame, self.at.0, self.at.1)?;
        let mut pixels: Vec<u8> = self.spare.try_recv().unwrap_or_default();
        pixels.clear();
        pixels.extend_from_slice(self.frame.pixels());
        // Only fails if the encoder stopped; finish() reports why.
        self.frames.send(Packet::Picture(Frame { pixels, time, duration })).map(|()| true).map_err(|_| E_FAIL.into())
    }

    fn hear(&mut self, pcm: Vec<i16>, time: i64, duration: i64) -> Result<()> {
        self.frames.send(Packet::Sound(pcm, time, duration)).map_err(|_| E_FAIL.into())
    }

    fn finish(self: Box<Self>) -> Result<()> {
        drop(self.frames); // tells the encoder to finish the file
        self.encoder.join().unwrap_or_else(|_| Err(E_FAIL.into()))
    }

    fn about(&self) -> String {
        "processor".into()
    }
}

/// What goes to the encoding thread.
enum Packet {
    Picture(Frame),
    Sound(Vec<i16>, i64, i64),
}

struct Frame {
    pixels: Vec<u8>,
    time: i64,
    duration: i64,
}

/// Converts and encodes on its own thread, so grabbing never waits for it.
/// Used pixel buffers go back through `spare`.
fn encode(
    path: String, width: u32, height: u32, fps: u32, mbps: u32, hevc: bool, sound: bool,
    frames: Receiver<Packet>, spare: Sender<Vec<u8>>,
) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let video = Video::create(&path, width, height, fps, mbps, hevc, sound, None)?.0;
        for packet in frames {
            match packet {
                Packet::Picture(frame) => {
                    video.add(&frame.pixels, frame.time, frame.duration)?;
                    let _ = spare.send(frame.pixels);
                }
                Packet::Sound(pcm, time, duration) => video.hear(&pcm, time, duration)?,
            }
        }
        video.finish()
    }
}

impl Video {
    /// Falls back to H.264 if this computer cannot make HEVC.
    pub fn create(
        path: &str, width: u32, height: u32, fps: u32, mbps: u32, hevc: bool, sound: bool,
        card: Option<&IMFDXGIDeviceManager>,
    ) -> Result<(Video, IMFMediaType)> {
        if hevc {
            if let Ok(made) = Self::open(path, width, height, fps, mbps, &MFVideoFormat_HEVC, sound, card) {
                return Ok(made);
            }
        }
        Self::open(path, width, height, fps, mbps, &MFVideoFormat_H264, sound, card)
    }

    /// With a graphics device the input is the screen's own BGRA textures;
    /// without one it is NV12 in memory. Also returns the input type.
    fn open(
        path: &str, width: u32, height: u32, fps: u32, mbps: u32, codec: &windows::core::GUID,
        sound: bool, card: Option<&IMFDXGIDeviceManager>,
    ) -> Result<(Video, IMFMediaType)> {
        unsafe {
            let mut options = None;
            MFCreateAttributes(&mut options, 3)?;
            let options = options.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            options.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            if let Some(manager) = card {
                options.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, manager)?;
            }
            let name = HSTRING::from(path);
            let writer = MFCreateSinkWriterFromURL(PCWSTR(name.as_ptr()), None, &options)?;

            let pair = |a: u32, b: u32| ((a as u64) << 32) | b as u64;
            let kind = |format: &windows::core::GUID| -> Result<IMFMediaType> {
                let media = MFCreateMediaType()?;
                media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                media.SetGUID(&MF_MT_SUBTYPE, format)?;
                media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                media.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
                media.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
                // Say what the colours mean, so players show them unchanged.
                media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
                media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
                media.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
                media.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
                media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
                Ok(media)
            };
            let output = kind(codec)?;
            let automatic = (width * height / 8 * fps).clamp(2_000_000, 24_000_000);
            output.SetUINT32(&MF_MT_AVG_BITRATE, if mbps == 0 { automatic } else { mbps * 1_000_000 })?;
            output.SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, fps)?;
            let stream = writer.AddStream(&output)?;
            let input = if card.is_some() {
                // ARGB32 is the same BGRA layout as the capture; RGB32 textures would not accept the copy.
                let input = kind(&MFVideoFormat_ARGB32)?;
                input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_0_255.0 as u32)?;
                input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4)?;
                input
            } else {
                let input = kind(&MFVideoFormat_NV12)?;
                input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
                input
            };
            writer.SetInputMediaType(stream, &input, None)?;
            let audio = if sound { Some(add_sound(&writer, MIXED)?) } else { None };
            writer.BeginWriting()?;
            Ok((Video { writer, stream, audio, width: width as usize, height: height as usize }, input))
        }
    }

    pub fn write(&self, sample: &IMFSample) -> Result<()> {
        unsafe { self.writer.WriteSample(self.stream, sample) }
    }

    pub fn hear(&self, pcm: &[i16], time: i64, duration: i64) -> Result<()> {
        let Some(audio) = self.audio else { return Ok(()) };
        unsafe { self.writer.WriteSample(audio, &sound_sample(pcm, time, duration)?) }
    }

    pub fn finish(&self) -> Result<()> {
        unsafe { self.writer.Finalize() }
    }

    /// Times are in units of 100 nanoseconds.
    fn add(&self, pixels: &[u8], time: i64, duration: i64) -> Result<()> {
        unsafe {
            let length = self.width * self.height * 3 / 2;
            let buffer = MFCreateMemoryBuffer(length as u32)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            to_nv12(pixels, self.width, std::slice::from_raw_parts_mut(data, length));
            buffer.Unlock()?;
            buffer.SetCurrentLength(length as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(duration)?;
            self.writer.WriteSample(self.stream, &sample)
        }
    }
}

fn grab(frame: &Dib, x: i32, y: i32) -> Result<()> {
    unsafe {
        let desktop = GetDC(None);
        let copied = BitBlt(frame.dc, 0, 0, frame.width, frame.height, Some(desktop), x, y, SRCCOPY);
        ReleaseDC(None, desktop);
        copied?;
        // The mouse pointer is not part of the screen picture, so add it.
        let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut cursor).is_ok() && cursor.flags == CURSOR_SHOWING {
            let mut info = ICONINFO::default();
            if GetIconInfo(cursor.hCursor.into(), &mut info).is_ok() {
                let _ = DrawIconEx(
                    frame.dc,
                    cursor.ptScreenPos.x - x - info.xHotspot as i32,
                    cursor.ptScreenPos.y - y - info.yHotspot as i32,
                    cursor.hCursor.into(), 0, 0, 0, None, DI_NORMAL,
                );
                let _ = DeleteObject(info.hbmMask.into());
                let _ = DeleteObject(info.hbmColor.into());
            }
        }
    }
    Ok(())
}

/// The screen the mouse is on.
fn screen_under_pointer() -> RECT {
    unsafe {
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY), &mut info);
        info.rcMonitor
    }
}

/// Games can switch ordinary shortcuts off while they are in front, so the
/// recorder also reads the keyboard itself (only while recording, and only to
/// spot the stop keys). Windows still hides keys typed into admin programs.
fn watch_keys(window: HWND) {
    let keyboard = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: window };
    unsafe {
        let _ = RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

/// PrtScn or Ctrl+Alt+S going down.
fn is_stop_key(lparam: LPARAM) -> bool {
    unsafe {
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let read = GetRawInputData(HRAWINPUT(lparam.0 as *mut _), RID_INPUT, Some((&mut input as *mut RAWINPUT).cast()), &mut size, header);
        if read == u32::MAX || input.header.dwType != RIM_TYPEKEYBOARD.0 {
            return false;
        }
        let key = input.data.keyboard;
        let down = key.Flags as u32 & RI_KEY_BREAK == 0;
        let held = |k: VIRTUAL_KEY| GetAsyncKeyState(k.0 as i32) < 0;
        down && (key.VKey == VK_SNAPSHOT.0 || (key.VKey == b'S' as u16 && held(VK_CONTROL) && held(VK_MENU)))
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_INPUT {
        // Armed only once the key that started the recording has been let go.
        if KEYS_READY.load(Ordering::Relaxed) && is_stop_key(lparam) {
            STOP_CLICKED.store(true, Ordering::Relaxed);
        }
        return DefWindowProcW(window, message, wparam, lparam);
    }
    if message == WM_LBUTTONUP {
        STOP_CLICKED.store(true, Ordering::Relaxed);
        return LRESULT(0);
    }
    DefWindowProcW(window, message, wparam, lparam)
}

/// The "recording" pill: the logo, the time and a stop button. Click it to stop.
/// Windows leaves it out of the video.
fn badge(class: PCWSTR, x: i32, y: i32, width: i32, height: i32) -> Result<HWND> {
    unsafe {
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED, class, w!("Lumen recording"), WS_POPUP,
            x, y, width, height, None, None, Some(GetModuleHandleW(None)?.into()), None,
        )?;
        SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE)?;
        SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA)?;
        let round = DWMWCP_ROUND.0;
        let _ = DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, (&round as *const i32).cast(), 4);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

fn draw_badge(window: HWND, painter: &Painter, dib: &Dib, seconds: f32, scale: f32) -> Result<()> {
    crate::hud::raise(window);
    painter.begin(dib, &dib.bounds())?;
    let all = rect(0.0, 0.0, dib.width as f32, dib.height as f32);
    painter.fill(all, 0.0, 0x121212, 1.0)?;
    let r = |x: f32, y: f32, w: f32, h: f32| rect(x * scale, y * scale, w * scale, h * scale);
    // The logo breathes while it records.
    let beat = 0.5 + 0.5 * (seconds * 3.4).cos();
    painter.fill(r(7.0, 6.0, 24.0, 24.0), 12.0 * scale, 0xFFFFFF, 0.06 + 0.2 * beat)?;
    painter.logo(12.0 * scale, 11.0 * scale, 14.0 * scale)?;
    let time = format!("{}:{:02}", seconds as u64 / 60, seconds as u64 % 60);
    painter.text(&time, r(39.0, 0.0, 52.0, 36.0), &painter.font(13.0 * scale, true)?, false, 0xFFFFFF, 1.0)?;
    painter.fill(r(92.0, 6.0, 24.0, 24.0), 12.0 * scale, 0xFFFFFF, 1.0)?;
    painter.fill(r(100.0, 14.0, 8.0, 8.0), 2.0 * scale, 0x000000, 1.0)?;
    painter.end()?;
    unsafe {
        let dc = GetDC(Some(window));
        let copied = BitBlt(dc, 0, 0, dib.width, dib.height, Some(dib.dc), 0, 0, SRCCOPY);
        ReleaseDC(Some(window), dc);
        // Fades in as the recording starts.
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), (seconds / 0.25 * 235.0).min(235.0) as u8, LWA_ALPHA);
        copied
    }
}

/// Records the whole screen until the badge is clicked or a screenshot key is
/// pressed. `None` if a recording is already running.
pub fn run() -> Result<Option<(RECT, String, bool)>> {
    let settings = config::load()?;
    let screen = screen_under_pointer();
    // The encoder needs even sizes and has an upper limit.
    let width = ((screen.right - screen.left).min(4096) & !1) as u32;
    let height = ((screen.bottom - screen.top).min(2304) & !1) as u32;
    unsafe {
        let stop = CreateEventW(None, true, false, STOP_EVENT)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(stop);
            return Ok(None);
        }
        if settings.countdown && !hud::countdown(screen, stop)? {
            let _ = CloseHandle(stop);
            return Ok(None);
        }
        let target = new_path(&settings.videos, "Rec")?;
        let path = crate::store::begin(&target);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenStop"),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hCursor: LoadCursorW(None, IDC_HAND)?,
            ..Default::default()
        };
        RegisterClassW(&class);

        let scale = GetDpiForSystem() as f32 / 96.0;
        let (badge_w, badge_h) = ((124.0 * scale) as i32, (36.0 * scale) as i32);
        let gap = (14.0 * scale) as i32;
        let mut sound = Sound::open(settings.sound & 1 != 0, settings.sound & 2 != 0, &settings.mic);
        if let Some(sound) = sound.as_mut() {
            sound.gain = settings.mic_volume;
        }
        let heard = sound.as_ref().is_some_and(Sound::working);
        let mic_missing = sound.as_ref().is_some_and(|s| s.mic_missing)
            || settings.sound & 2 != 0 && crate::sound::Ear::on(&settings.mic).is_some_and(|e| e.muted());
        // The graphics card does the work; the processor only if that is not possible.
        let monitor = MonitorFromRect(&screen, MONITOR_DEFAULTTOPRIMARY);
        // The graphics card can shrink as it goes; the processor records as it is.
        let small = config::fit((width, height), settings.video_size);
        let mut recorder: Box<dyn Recorder> = match gpu::Gpu::new(monitor, &path, small.0, small.1, settings.fps, settings.mbps, settings.hevc, heard) {
            Ok(card) => Box::new(card),
            Err(_) => Box::new(Cpu::new(&path, screen, width, height, settings.fps, settings.mbps, settings.hevc, heard)?),
        };
        let dot = badge(class.lpszClassName, screen.right - badge_w - gap, screen.top + gap, badge_w, badge_h)?;
        watch_keys(dot);
        let painter = Painter::new(false)?;
        let face = Dib::new(badge_w, badge_h)?;

        // Before the sound is picked up, so the chime is not in the video.
        if crate::chime::play(crate::chime::Chime::Start) {
            std::thread::sleep(std::time::Duration::from_millis(320));
        }
        let started = Instant::now();
        if let Some(sound) = sound.as_mut() {
            sound.begin();
        }
        let mut written = 0i64;
        let fps = settings.fps;
        let tick = 10_000_000 / fps as i64;
        // A precise timer: the ordinary one is too coarse for 60 frames a second.
        let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)?;
        let mut frames = 0u32;
        let mut badge_due = std::time::Duration::ZERO;
        let mut due = std::time::Duration::ZERO;
        let mut checked = Instant::now();
        let result = loop {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            let elapsed = started.elapsed();
            if !KEYS_READY.load(Ordering::Relaxed) && elapsed.as_millis() > 400 && GetAsyncKeyState(VK_SNAPSHOT.0 as i32) >= 0 {
                KEYS_READY.store(true, Ordering::Relaxed);
            }
            // The dot breathes at 15 frames a second; more would slow the grabbing.
            if elapsed >= badge_due {
                badge_due = elapsed + std::time::Duration::from_millis(66);
                let _ = draw_badge(dot, &painter, &face, elapsed.as_secs_f32(), scale);
            }
            let now = (elapsed.as_nanos() / 100) as i64;
            match recorder.add(now, (now - written).max(tick)) {
                Ok(true) => {
                    written = now;
                    frames += 1;
                }
                Ok(false) => {}
                Err(error) => break Err(error),
            }
            if checked.elapsed().as_secs() >= 2 {
                checked = Instant::now();
                // Headphones were swapped, or the chime helper was restarted.
                if sound.as_ref().is_some_and(Sound::changed) {
                    if let (Some(old), Some(mut new)) = (sound.as_ref(), Sound::open(settings.sound & 1 != 0, settings.sound & 2 != 0, &settings.mic)) {
                        new.take_over(old);
                        new.gain = settings.mic_volume;
                        sound = Some(new);
                    }
                }
            }
            // Sound follows a little behind, so the devices have had time to deliver it.
            if let Some(sound) = sound.as_mut().filter(|s| s.working()) {
                if let Some((pcm, time, length)) = sound.mix((elapsed.as_nanos() / 100) as i64 - 1_500_000) {
                    if let Err(error) = recorder.hear(pcm, time, length) {
                        break Err(error);
                    }
                }
            }
            due += std::time::Duration::from_secs_f64(1.0 / fps as f64);
            let now = started.elapsed();
            due = due.max(now); // never rush to catch up
            let wait = -(((due - now).as_nanos() / 100) as i64).max(1);
            let _ = SetWaitableTimer(timer, &wait, 0, None, None, false);
            if WaitForMultipleObjects(&[stop, timer], false, 200) == WAIT_OBJECT_0 || STOP_CLICKED.load(Ordering::Relaxed) || elapsed.as_secs() >= 3600 {
                break Ok(());
            }
        };
        let _ = DestroyWindow(dot);
        let _ = CloseHandle(timer);
        if let Ok(exe) = std::env::current_exe() {
            let line = format!(
                "{width}x{height}: asked {fps} fps, got {:.1} ({}), sound devices: {}, mic missing: {mic_missing}\n",
                frames as f32 / started.elapsed().as_secs_f32(),
                recorder.about(),
                sound.as_ref().map_or(0, Sound::devices),
            );
            let _ = std::fs::write(exe.with_file_name("record.log"), line);
        }
        if let Some(sound) = sound.as_mut().filter(|s| s.working()) {
            std::thread::sleep(std::time::Duration::from_millis(60));
            if let Some((pcm, time, length)) = sound.mix((started.elapsed().as_nanos() / 100) as i64 - 600_000) {
                let _ = recorder.hear(pcm, time, length);
            }
        }
        let finished = recorder.finish();
        let _ = MFShutdown();
        let _ = CloseHandle(stop);
        result.and(finished).map(|()| Some((screen, crate::store::finish(&path, &target), mic_missing)))
    }
}

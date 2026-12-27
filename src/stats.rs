//! The performance panel: frames per second and graphs, drawn over a game.
//! Nothing is put inside the game, so anti-cheat has nothing to object to.
//! Frames are what the game hands to Windows (see `trace`); where that cannot
//! be heard, what Windows shows of its window, which tops out at the monitor's
//! refresh rate. The panel is never in recordings.
use crate::config::{self, Settings};
use crate::draw::{rect, Dib, Painter};
use crate::trace::Presents;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use windows::core::{factory, w, Interface, Result, PCWSTR};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::SIZE as Extent;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

const RUNNING: PCWSTR = w!("LumenStats");
const SESSION: &str = "LumenFrames";
const STOP: PCWSTR = w!("LumenStatsStop");

/// What can be shown, as bits of `Settings::stats_items`.
pub const ITEMS: [(u32, &str); 5] = [(1, "FPS"), (2, "Frame"), (4, "CPU"), (8, "GPU"), (16, "RAM")];
pub const SCALES: [f32; 3] = [0.82, 1.0, 1.25];
pub const SOLIDS: [u32; 4] = [40, 60, 80, 100];

const WIDE: f32 = 208.0;
const HEADER: f32 = 24.0; // only while it can be moved
const EDGE: f32 = 12.0;
const HISTORY: usize = 48; // half seconds kept in each graph

pub fn is_running() -> bool {
    unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, RUNNING).map(|m| CloseHandle(m)).is_ok() }
}

/// Asks a running panel to close.
pub fn stop() {
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, STOP) else { return };
        let _ = SetEvent(event);
        let _ = CloseHandle(event);
        for _ in 0..30 {
            if !is_running() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// Where it sits and whether it is pinned, apart from the settings so that the
// panel never writes over changes being made in the app.
fn place_file() -> Option<std::path::PathBuf> {
    config::data_folder().ok().map(|f| f.join("stats-place.txt"))
}

struct Place {
    at: Option<(i32, i32)>,
    pinned: bool,
}

fn place() -> Place {
    let text = place_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    let mut parts = text.split_whitespace();
    let at = (|| Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?)))();
    Place { at, pinned: parts.next() == Some("pinned") }
}

fn keep(at: (i32, i32), pinned: bool) {
    if let Some(file) = place_file() {
        let _ = file.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(file, format!("{} {} {}", at.0, at.1, if pinned { "pinned" } else { "free" }));
    }
}

pub fn pinned() -> bool {
    place().pinned
}

pub fn pin() {
    let old = place();
    keep(old.at.unwrap_or((i32::MIN, i32::MIN)), true);
}

/// Lets it be dragged again. A pinned panel takes no clicks, so this is the way back.
pub fn unpin() {
    let old = place();
    keep(old.at.unwrap_or((i32::MIN, i32::MIN)), false);
}

/// When the panel's window was told something: a drag, or the pin.
#[derive(Clone, Copy)]
struct Held {
    from: POINT,
    at: POINT,
}

thread_local! {
    static HELD: Cell<Option<Held>> = const { Cell::new(None) };
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let (x, y) = ((lparam.0 & 0xFFFF) as i16 as f32, (lparam.0 >> 16) as i16 as f32);
            let scale = SCALE.get();
            let mut frame = RECT::default();
            let _ = GetWindowRect(window, &mut frame);
            // The pin, at the right of the header.
            if y < HEADER * scale && x > (frame.right - frame.left) as f32 - 34.0 * scale {
                keep((frame.left, frame.top), true);
                return LRESULT(0);
            }
            let mut from = POINT::default();
            if GetCursorPos(&mut from).is_ok() {
                HELD.set(Some(Held { from, at: POINT { x: frame.left, y: frame.top } }));
                SetCapture(window);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mut now = POINT::default();
            if let Some(held) = HELD.get().filter(|_| GetCursorPos(&mut now).is_ok()) {
                let (x, y) = (held.at.x + now.x - held.from.x, held.at.y + now.y - held.from.y);
                let _ = SetWindowPos(window, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if HELD.take().is_some() {
                let _ = ReleaseCapture();
                let mut frame = RECT::default();
                if GetWindowRect(window, &mut frame).is_ok() {
                    keep((frame.left, frame.top), false);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(window, message, wparam, lparam),
    }
}

/// Counts the frames of one window. Only their times are looked at: the
/// pictures are a few pixels across and thrown straight back.
struct Frames {
    window: HWND,
    times: Arc<Mutex<VecDeque<i64>>>, // in 100 ns
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Frames {
    fn watch(device: &IDirect3DDevice, window: HWND) -> Result<Frames> {
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(window)?;
            let tiny = windows::Graphics::SizeInt32 { Width: 16, Height: 16 };
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, tiny)?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsBorderRequired(false); // no yellow outline
            let _ = session.SetIsCursorCaptureEnabled(false);
            // Otherwise newer Windows hands over no more than 60 a second.
            let _ = session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 });
            let times = Arc::new(Mutex::new(VecDeque::new()));
            let seen = times.clone();
            pool.FrameArrived(&TypedEventHandler::new(move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                if let Some(pool) = pool.as_ref() {
                    while let Ok(frame) = pool.TryGetNextFrame() {
                        if let (Ok(time), Ok(mut seen)) = (frame.SystemRelativeTime(), seen.lock()) {
                            seen.push_back(time.Duration);
                            while seen.front().is_some_and(|&old| time.Duration - old > 50_000_000) {
                                seen.pop_front();
                            }
                        }
                        let _ = frame.Close();
                    }
                }
                Ok(())
            }))?;
            session.StartCapture()?;
            Ok(Frames { window, times, pool, session })
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// FPS over the last second, the slowest of those frames in ms, and the "1% low"
/// over the last five seconds. `None` when nothing has been drawn lately.
fn rates(times: &[i64], now: i64) -> Option<(f32, f32, f32)> {
    let recent: Vec<i64> = times.iter().copied().filter(|&t| now - t <= 10_000_000).collect();
    if recent.len() < 2 {
        return None;
    }
    // Counted over the whole second: two frames close together are not a rate.
    let fps = recent.len() as f32;
    let slowest = recent.windows(2).map(|w| w[1] - w[0]).max()? as f32 / 1e4;
    let mut gaps: Vec<i64> = times.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_unstable();
    let worst = gaps[(gaps.len() * 99 / 100).min(gaps.len() - 1)];
    Some((fps, slowest, 1e7 / worst.max(1) as f32))
}

/// The graphics card's load, as Task Manager works it out.
struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buffer: Vec<u64>, // kept, so reading does not allocate each time
}

impl Gpu {
    fn open() -> Option<Gpu> {
        unsafe {
            let (mut query, mut counter) = (PDH_HQUERY::default(), PDH_HCOUNTER::default());
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) != 0 {
                PdhCloseQuery(query);
                return None;
            }
            PdhCollectQueryData(query);
            Some(Gpu { query, counter, buffer: Vec::new() })
        }
    }

    /// Percent busy of the busiest kind of engine, all programs together.
    fn read(&mut self) -> Option<f32> {
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            self.buffer.resize((size as usize).div_ceil(8), 0);
            let items = self.buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            if size == 0 || PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let mut kinds: Vec<(Vec<u16>, f64)> = Vec::new();
            let marker: Vec<u16> = "engtype_".encode_utf16().collect();
            for item in std::slice::from_raw_parts(items, count as usize) {
                let name = item.szName.as_wide();
                let Some(at) = name.windows(marker.len()).position(|w| w == marker.as_slice()) else { continue };
                let (kind, busy) = (&name[at..], item.FmtValue.Anonymous.doubleValue);
                match kinds.iter_mut().find(|k| k.0 == kind) {
                    Some(k) => k.1 += busy,
                    None => kinds.push((kind.to_vec(), busy)),
                }
            }
            Some(kinds.iter().map(|k| k.1).fold(0.0, f64::max).min(100.0) as f32)
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

/// Covering the whole screen is taken for a game, listed or not, unless it is
/// the desktop, a browser, a video player or Lumen.
fn full_screen_game(program: &str) -> bool {
    const NOT: [&str; 12] = [
        "", "explorer.exe", "lumen.exe", "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "brave.exe",
        "vlc.exe", "applicationframehost.exe", "searchhost.exe", "lockapp.exe",
    ];
    !NOT.contains(&program)
}

/// Idle and total processor time so far, all cores.
fn processor() -> (u64, u64) {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user));
    }
    let long = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    (long(idle), long(kernel) + long(user)) // kernel time includes idle
}

fn memory() -> Option<(f32, f32)> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut status).ok()? };
    let gb = |bytes: u64| bytes as f32 / (1u64 << 30) as f32;
    Some((status.dwMemoryLoad as f32, gb(status.ullTotalPhys - status.ullAvailPhys)))
}

/// One line of the panel: what it says now and how it has been.
struct Row {
    bit: u32,
    name: &'static str,
    value: String,
    note: String,
    past: VecDeque<f32>,
}

impl Row {
    fn say(&mut self, value: Option<f32>, text: String, note: String) {
        (self.value, self.note) = (if value.is_some() { text } else { "--".into() }, note);
        self.past.push_back(value.unwrap_or(0.0));
        while self.past.len() > HISTORY {
            self.past.pop_front();
        }
    }
}

fn rows() -> Vec<Row> {
    ITEMS.iter().map(|&(bit, name)| Row { bit, name, value: "--".into(), note: String::new(), past: VecDeque::new() }).collect()
}

fn height(rows: usize, graphs: bool, free: bool) -> f32 {
    let each = if graphs { 46.0 } else { 24.0 };
    EDGE * 2.0 - 4.0 + rows as f32 * each + if free { HEADER } else { 0.0 }
}

struct Panel {
    window: HWND,
    painter: Painter,
    dib: Dib,
    rows: Vec<Row>,
}

impl Panel {
    unsafe fn draw(&mut self, settings: &Settings, free: bool) -> Result<()> {
        let scale = SCALE.get();
        let shown: Vec<&Row> = self.rows.iter().filter(|r| settings.stats_items & r.bit != 0).collect();
        let (wide, high) = (WIDE, height(shown.len(), settings.stats_graphs, free));
        let (width, rise) = ((wide * scale) as i32, (high * scale) as i32);
        if (width, rise) != (self.dib.width, self.dib.height) {
            self.dib = Dib::new(width, rise)?;
        }
        let r = |x: f32, y: f32, w: f32, h: f32| rect(x * scale, y * scale, w * scale, h * scale);
        let painter = &self.painter;
        painter.begin(&self.dib, &self.dib.bounds())?;
        painter.target.Clear(None);
        let solid = settings.stats_opacity as f32 / 100.0;
        painter.fill(r(0.0, 0.0, wide, high), 14.0 * scale, 0x0B0B0D, solid)?;
        painter.fill(r(0.0, 0.0, wide, high), 14.0 * scale, 0xFFFFFF, 0.05)?;
        let small = painter.font(10.5 * scale, false)?;
        let name = painter.font(11.5 * scale, false)?;
        let big = painter.font(17.0 * scale, true)?;
        let mut y = EDGE - 2.0;
        if free {
            painter.text("Drag to move", r(EDGE, 3.0, 140.0, 20.0), &small, false, 0xFFFFFF, 0.6)?;
            painter.fill(r(wide - 32.0, 4.0, 26.0, 20.0), 10.0 * scale, 0xFFFFFF, 1.0)?;
            painter.text("\u{E718}", r(wide - 32.0, 4.0, 26.0, 20.0), &painter.icons(10.0 * scale)?, true, 0x000000, 1.0)?;
            y += HEADER;
        }
        for row in shown {
            painter.text(row.name, r(EDGE, y + 2.0, 50.0, 20.0), &name, false, 0xFFFFFF, 0.6)?;
            painter.text(&row.note, r(EDGE + 42.0, y + 2.0, 80.0, 20.0), &small, false, 0xFFFFFF, 0.45)?;
            let across = painter.width(&row.value, &big) / scale;
            painter.text(&row.value, r(wide - EDGE - across, y, across + 2.0, 22.0), &big, false, 0xFFFFFF, 1.0)?;
            if settings.stats_graphs {
                // Percentages fill to 100; the others to their own highest.
                let top = if row.bit >= 4 { 100.0 } else { row.past.iter().copied().fold(1.0, f32::max) * 1.1 };
                let each = (wide - EDGE * 2.0) / HISTORY as f32;
                let start = HISTORY - row.past.len();
                painter.fill(r(EDGE, y + 41.0, wide - EDGE * 2.0, 1.0), 0.0, 0xFFFFFF, 0.14)?;
                for (i, &value) in row.past.iter().enumerate() {
                    let tall = (value / top).clamp(0.0, 1.0) * 18.0;
                    let newest = i + 1 == row.past.len();
                    painter.fill(r(EDGE + (start + i) as f32 * each, y + 41.0 - tall, each - 1.0, tall), 0.0, 0xFFFFFF, if newest { 0.95 } else { 0.45 })?;
                }
            }
            y += if settings.stats_graphs { 46.0 } else { 24.0 };
        }
        painter.end()?;
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let size = Extent { cx: width, cy: rise };
        UpdateLayeredWindow(self.window, None, None, Some(&size), Some(self.dib.dc), Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)
    }
}

fn graphics() -> Result<IDirect3DDevice> {
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None, D3D11_SDK_VERSION, Some(&mut device), None, None,
        )?;
        let device = device.ok_or(E_FAIL)?;
        CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast()
    }
}

/// Now, on the clock the frames are timed by (100 ns).
fn clock() -> i64 {
    let (mut ticks, mut second) = (0i64, 1i64);
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut ticks);
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut second);
    }
    (ticks as i128 * 10_000_000 / second.max(1) as i128) as i64
}

fn stamp() -> [Option<SystemTime>; 2] {
    let settings = std::env::var("LUMEN_SETTINGS")
        .map(std::path::PathBuf::from)
        .or_else(|_| crate::setup::install_folder().map(|f| f.join("settings.txt")));
    [settings.ok(), place_file()].map(|f| std::fs::metadata(f?).ok()?.modified().ok())
}

/// Shows the panel until it is switched off.
pub fn run() -> Result<()> {
    unsafe {
        let running = CreateMutexW(None, false, RUNNING)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(running);
            return Ok(());
        }
        let stop = CreateEventW(None, true, false, STOP)?;
        let _ = ResetEvent(stop);
        // It must not take from the game what it is there to measure.
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);

        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("LumenStatsPanel"),
            hCursor: LoadCursorW(None, IDC_SIZEALL)?,
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.lpszClassName, w!("Lumen performance"), WS_POPUP,
            0, 0, 10, 10, None, None, Some(instance), None,
        )?;
        // Tests photograph it; everyone else's recordings leave it out.
        if std::env::var_os("LUMEN_STATS_SEEN").is_none() {
            let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
        }
        SetTimer(Some(window), 1, 500, None);

        let mut device: Option<IDirect3DDevice> = None;
        let mut panel = Panel { window, painter: Painter::new(true)?, dib: Dib::new(10, 10)?, rows: rows() };
        let mut gpu = Gpu::open();
        let mut frames: Option<Frames> = None;
        let (mut presents, mut refused): (Option<Presents>, bool) = (None, false);
        let (mut followed, mut since) = (HWND::default(), Instant::now());
        let mut before = processor();
        let (mut settings, mut stamped) = (config::load()?, stamp());
        let mut games = crate::kills::list();
        let (mut shown, mut free, mut ticks) = (false, false, 0u32);
        let mut listed = Instant::now();
        let mut first = true;
        let mut message = MSG::default();
        loop {
            if !first {
                if !GetMessageW(&mut message, None, 0, 0).as_bool() {
                    break;
                }
                if message.message != WM_TIMER {
                    DispatchMessageW(&message);
                    continue;
                }
            }
            ticks = ticks.wrapping_add(1);
            if WaitForSingleObject(stop, 0) == WAIT_OBJECT_0 {
                break;
            }
            let now = stamp();
            let changed = first || now != stamped;
            if changed {
                (settings, stamped) = (config::load()?, now);
            }
            if !settings.stats {
                break;
            }
            if listed.elapsed() > Duration::from_secs(60) {
                (games, listed) = (crate::kills::list(), Instant::now());
            }

            let held = HELD.get().is_some();
            let spot = place();
            let was_free = free;
            free = !spot.pinned;
            SCALE.set(SCALES[settings.stats_size.min(2) as usize] * GetDpiForSystem() as f32 / 96.0);
            let front = GetForegroundWindow();
            let (program, full) = crate::clip::front_program();
            let gaming = games.is_game(&program) || full && full_screen_game(&program) || std::env::var_os("LUMEN_ANY_GAME").is_some();
            let visible = free || gaming || !settings.stats_in_games;

            // Whatever is in front while the panel shows: a game, or with "Only in
            // games" off, or while it is being placed, any window.
            let target = (visible && front != window && !front.is_invalid()).then_some(front);
            if let Some(front) = target {
                if presents.is_none() && !refused {
                    presents = Presents::open(SESSION);
                    refused = presents.is_none();
                }
                if front != followed {
                    (followed, since) = (front, Instant::now());
                }
                if let Some(presents) = &presents {
                    let mut program = 0;
                    GetWindowThreadProcessId(front, Some(&mut program));
                    presents.follow(program);
                }
            }
            // What the game itself hands over, if any of it has been heard lately.
            let told = presents.as_ref().filter(|_| target.is_some()).map(Presents::times).unwrap_or_default();
            let told = told.last().is_some_and(|&last| clock() - last < 25_000_000).then_some(told);
            // Otherwise the screen is counted, once there has been time to hear.
            let waited = presents.is_none() || since.elapsed() > Duration::from_secs(3);
            let wanted = target.filter(|_| told.is_none() && waited);
            if frames.as_ref().map(|f| f.window) != wanted {
                if wanted.is_some() && device.is_none() {
                    device = graphics().inspect_err(|e| crate::log(&format!("performance panel graphics: {}", e.message()))).ok();
                }
                frames = wanted.zip(device.as_ref()).and_then(|(window, device)| Frames::watch(device, window).ok());
            }

            if visible {
                // What is heard arrives up to a second late, so it is measured
                // up to its own last frame.
                let rate = match &told {
                    Some(times) => rates(times, times.last().copied().unwrap_or_default()),
                    None => {
                        let times: Vec<i64> = frames.as_ref().and_then(|f| f.times.lock().ok().map(|t| t.iter().copied().collect())).unwrap_or_default();
                        rates(&times, clock())
                    }
                };
                let screen = told.is_none();
                let rows = &mut panel.rows;
                rows[0].say(rate.map(|r| r.0), rate.map_or_else(String::new, |r| format!("{:.0}", r.0)), rate.map_or_else(String::new, |r| if screen { "on screen".into() } else { format!("1% low {:.0}", r.2) }));
                rows[1].say(rate.map(|r| r.1), rate.map_or_else(String::new, |r| format!("{:.1} ms", r.1)), "slowest".into());
                if ticks % 2 == 1 {
                    let now = processor();
                    let (idle, total) = (now.0.saturating_sub(before.0), now.1.saturating_sub(before.1));
                    before = now;
                    let cpu = (total > 0).then(|| 100.0 * (1.0 - idle as f32 / total as f32));
                    let card = (settings.stats_items & 8 != 0).then(|| gpu.as_mut().and_then(Gpu::read)).flatten();
                    let ram = memory();
                    // Read once a second and drawn twice, to keep the graphs in step.
                    for _ in 0..if first { 1 } else { 2 } {
                        rows[2].say(cpu, format!("{:.0}%", cpu.unwrap_or(0.0)), String::new());
                        rows[3].say(card, format!("{:.0}%", card.unwrap_or(0.0)), String::new());
                        rows[4].say(ram.map(|r| r.0), format!("{:.0}%", ram.map_or(0.0, |r| r.0)), ram.map_or_else(String::new, |r| format!("{:.1} GB", r.1)));
                    }
                }
                // Not while it is being dragged: that would fight the mouse.
                if !held {
                    if changed || was_free != free || !shown {
                        let click = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
                        let style = if free { click } else { click | WS_EX_TRANSPARENT };
                        SetWindowLongPtrW(window, GWL_EXSTYLE, style.0 as isize);
                    }
                    let _ = panel.draw(&settings, free);
                    // Where it was left, or the top left corner: pop-ups and the
                    // clipping logo use the right.
                    let at = spot.at.filter(|&(x, y)| !MonitorFromPoint(POINT { x: x + 40, y: y + 20 }, MONITOR_DEFAULTTONULL).is_invalid());
                    let at = at.unwrap_or_else(|| {
                        let mut work = RECT::default();
                        let _ = crate::hud::corner(&mut work);
                        (work.left + 16, work.top + 16)
                    });
                    let _ = SetWindowPos(window, Some(HWND_TOPMOST), at.0, at.1, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                    if !shown {
                        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                        shown = true;
                    }
                }
            } else if shown {
                let _ = ShowWindow(window, SW_HIDE);
                shown = false;
            }
            first = false;
        }
        drop(frames);
        drop(presents);
        let _ = DestroyWindow(window);
        let _ = CloseHandle(stop);
        let _ = CloseHandle(running);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{full_screen_game, rates};

    #[test]
    fn what_counts_as_a_game() {
        assert!(full_screen_game("some-new-game.exe"));
        assert!(!full_screen_game("chrome.exe") && !full_screen_game("explorer.exe") && !full_screen_game(""));
    }

    #[test]
    fn frame_rates() {
        // Sixty a second for two seconds, with one long hitch near the end.
        let mut times: Vec<i64> = (0..120).map(|i| i * 166_667).collect();
        let now = *times.last().unwrap();
        let (fps, slowest, low) = rates(&times, now).unwrap();
        assert!((fps - 60.0).abs() < 0.5 && (slowest - 16.7).abs() < 0.1 && (low - 60.0).abs() < 0.5);
        times.push(now + 1_000_000);
        let (_, slowest, low) = rates(&times, now + 1_000_000).unwrap();
        assert!((slowest - 100.0).abs() < 0.1 && low < 61.0);
        assert!(rates(&times, now + 30_000_000).is_none());
        // Two frames 6 ms apart and nothing else is two a second, not 160.
        assert_eq!(rates(&[0, 60_000], 100_000).unwrap().0, 2.0);
        assert!(rates(&[], 0).is_none());
    }
}

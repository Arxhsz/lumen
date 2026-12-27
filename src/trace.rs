//! A game's true frame rate. Windows itself reports every frame a program
//! puts on screen, whichever way it draws (event tracing of the graphics
//! kernel, as frame tools such as PresentMon use),
//! so nothing goes inside the game, and the number is not held to the
//! monitor's refresh rate. Needs an administrator or a member of "Performance
//! Log Users"; without that the panel counts what reaches the screen.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Performance::QueryPerformanceFrequency;

// The graphics kernel: Direct3D, Vulkan and OpenGL all hand frames over here.
const KERNEL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
const PRESENT: u16 = 184;
const BASE: u64 = 0x1; // the keyword it is filed under

struct Heard {
    program: AtomicU32,          // whose frames are wanted
    times: Mutex<VecDeque<i64>>, // in 100 ns
    second: i64,                 // counter ticks in a second
}

/// The properties Windows wants, with room after them for the session's name.
#[repr(C)]
struct Properties {
    base: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

impl Properties {
    fn new() -> Properties {
        let mut all = Properties { base: EVENT_TRACE_PROPERTIES::default(), name: [0; 64] };
        all.base.Wnode.BufferSize = size_of::<Properties>() as u32;
        all.base.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        all.base.Wnode.ClientContext = 1; // timed by the performance counter
        all.base.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        all.base.LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
        all.base.FlushTimer = 1; // seconds: the longest a frame waits to be heard of
        all
    }
}

pub struct Presents {
    session: CONTROLTRACE_HANDLE,
    name: Vec<u16>,
    trace: PROCESSTRACE_HANDLE,
    reading: Option<std::thread::JoinHandle<()>>,
    heard: Arc<Heard>,
}

unsafe extern "system" fn event(record: *mut EVENT_RECORD) {
    let record = &*record;
    let heard = &*(record.UserContext as *const Heard);
    let header = &record.EventHeader;
    if header.ProcessId != heard.program.load(Ordering::Relaxed) {
        return;
    }
    if !(header.ProviderId == KERNEL && header.EventDescriptor.Id == PRESENT) {
        return;
    }
    let time = (header.TimeStamp as i128 * 10_000_000 / heard.second as i128) as i64;
    if let Ok(mut times) = heard.times.lock() {
        times.push_back(time);
        while times.front().is_some_and(|&old| time - old > 50_000_000) {
            times.pop_front();
        }
    }
}

/// Asks for the frame event and no other.
unsafe fn listen(session: CONTROLTRACE_HANDLE) -> bool {
    let mut wanted = EVENT_FILTER_EVENT_ID { FilterIn: true.into(), Reserved: 0, Count: 1, Events: [PRESENT] };
    let mut filter = EVENT_FILTER_DESCRIPTOR {
        Ptr: &mut wanted as *mut _ as u64,
        Size: size_of::<EVENT_FILTER_EVENT_ID>() as u32,
        Type: EVENT_FILTER_TYPE_EVENT_ID,
    };
    let how = ENABLE_TRACE_PARAMETERS {
        Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
        EnableFilterDesc: &mut filter,
        FilterDescCount: 1,
        ..Default::default()
    };
    EnableTraceEx2(session, &KERNEL, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, TRACE_LEVEL_INFORMATION as u8, BASE, 0, 0, Some(&how)) == ERROR_SUCCESS
}

impl Presents {
    /// `None` if Windows will not allow it.
    pub fn open(name: &str) -> Option<Presents> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut second = 0;
        unsafe {
            QueryPerformanceFrequency(&mut second).ok()?;
            // One left behind by a panel that was ended outright.
            let mut properties = Properties::new();
            let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), PCWSTR(name.as_ptr()), &mut properties.base, EVENT_TRACE_CONTROL_STOP);
            let mut properties = Properties::new();
            let mut session = CONTROLTRACE_HANDLE::default();
            if StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut properties.base) != ERROR_SUCCESS {
                return None;
            }
            let heard = Arc::new(Heard { program: AtomicU32::new(0), times: Mutex::new(VecDeque::new()), second });
            let mut presents = Presents { session, name, trace: PROCESSTRACE_HANDLE::default(), reading: None, heard };
            if !listen(session) {
                return None;
            }
            let mut log = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(presents.name.as_mut_ptr()), ..Default::default() };
            log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
            log.Anonymous2.EventRecordCallback = Some(event);
            log.Context = Arc::as_ptr(&presents.heard) as *mut _;
            let trace = OpenTraceW(&mut log);
            if trace.Value == u64::MAX {
                return None; // dropping it stops the session
            }
            presents.trace = trace;
            let value = trace.Value;
            presents.reading = Some(std::thread::spawn(move || {
                let _ = ProcessTrace(&[PROCESSTRACE_HANDLE { Value: value }], None, None);
            }));
            Some(presents)
        }
    }

    /// Listens for this program's frames from now on.
    pub fn follow(&self, program: u32) {
        if self.heard.program.swap(program, Ordering::Relaxed) != program {
            if let Ok(mut times) = self.heard.times.lock() {
                times.clear();
            }
        }
    }

    /// When the last five seconds' frames were handed over, in 100 ns.
    pub fn times(&self) -> Vec<i64> {
        self.heard.times.lock().map(|t| t.iter().copied().collect()).unwrap_or_default()
    }
}

impl Drop for Presents {
    fn drop(&mut self) {
        unsafe {
            let mut properties = Properties::new();
            let _ = ControlTraceW(self.session, PCWSTR(self.name.as_ptr()), &mut properties.base, EVENT_TRACE_CONTROL_STOP);
            if self.reading.is_some() {
                let _ = CloseTrace(self.trace);
            }
        }
        // The callback borrows `heard`, so its thread goes first.
        if let Some(reading) = self.reading.take() {
            let _ = reading.join();
        }
    }
}

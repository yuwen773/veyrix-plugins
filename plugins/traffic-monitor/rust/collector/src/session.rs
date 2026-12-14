use super::{Probe, record};
use anyhow::{Context, Result, bail};
use std::{io, ptr::null, sync::mpsc, thread};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
    EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, ProcessTrace, StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::core::GUID;

pub const PROVIDER: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
pub const EVENTS: [u16; 10] = [10, 11, 14, 26, 27, 30, 42, 43, 58, 59];

#[repr(C)]
struct Properties {
    trace: EVENT_TRACE_PROPERTIES,
    name_buffer: [u16; 96],
}

impl Properties {
    fn new() -> Self {
        // This Win32 structure uses only integer, union and raw-pointer fields.
        let mut value: Self = unsafe { std::mem::zeroed() };
        value.trace.Wnode.BufferSize = size_of::<Self>() as u32;
        value.trace.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        value.trace.Wnode.ClientContext = 1;
        value.trace.LoggerNameOffset = std::mem::offset_of!(Self, name_buffer) as u32;
        value.trace.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        value.trace.BufferSize = 64;
        value.trace.MinimumBuffers = 4;
        value.trace.MaximumBuffers = 64;
        value.trace.FlushTimer = 1;
        value
    }
}

fn status(operation: &str, code: u32) -> Result<()> {
    if code != 0 {
        bail!("{operation} returned Win32 error {code}");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loss {
    pub events: u32,
    pub buffers: u32,
}

fn stop(handle: CONTROLTRACE_HANDLE) -> Result<Loss> {
    let mut properties = Properties::new();
    // The handle is ours and the output buffer includes room for the session name.
    status("ControlTraceW(STOP)", unsafe {
        ControlTraceW(
            handle,
            null(),
            &raw mut properties.trace,
            EVENT_TRACE_CONTROL_STOP,
        )
    })?;
    Ok(Loss {
        events: properties.trace.EventsLost,
        buffers: properties.trace.RealTimeBuffersLost,
    })
}

pub fn capture(
    name: &mut [u16],
    probe: &mut Probe,
    wait: impl FnOnce(mpsc::Receiver<()>) + Send,
) -> Result<Loss> {
    let mut properties = Properties::new();
    let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
    // StartTrace uses a terminated session name and a sized, aligned buffer.
    status("StartTraceW", unsafe {
        StartTraceW(&mut handle, name.as_ptr(), &raw mut properties.trace)
    })?;

    // Zeroed pointers and numeric fields are the documented defaults for OpenTrace.
    let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
    logfile.LoggerName = name.as_mut_ptr();
    logfile.Anonymous1.ProcessTraceMode =
        PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
    logfile.Anonymous2.EventRecordCallback = Some(record);
    logfile.Context = (&raw mut *probe).cast();
    let consumer = unsafe { OpenTraceW(&mut logfile) };
    if consumer.Value == u64::MAX {
        let error = io::Error::last_os_error();
        stop(handle).context("cleaning up after OpenTraceW failed")?;
        return Err(error).context("OpenTraceW");
    }
    let enable = status("EnableTraceEx2", unsafe {
        EnableTraceEx2(
            handle,
            &PROVIDER,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER,
            0,
            0,
            0,
            1000,
            null(),
        )
    });
    if let Err(error) = enable {
        unsafe { CloseTrace(consumer) };
        stop(handle).context("cleaning up after EnableTraceEx2 failed")?;
        return Err(error);
    }

    let (done, finished) = mpsc::channel::<()>();
    let (processed, stopped) = thread::scope(|scope| {
        let stopper = scope.spawn(move || {
            wait(finished);
            let result = stop(handle);
            if result.is_err() {
                // Closing a real-time consumer unblocks a pending ProcessTrace.
                unsafe { CloseTrace(consumer) };
            }
            result
        });
        // The consumer and context stay valid until ProcessTrace has stopped.
        let processed = unsafe { ProcessTrace(&consumer, 1, null(), null()) };
        drop(done);
        (processed, stopper.join().expect("ETW stop thread"))
    });
    let result = stopped?;
    status("CloseTrace", unsafe { CloseTrace(consumer) })?;
    status("ProcessTrace", processed)?;
    Ok(result)
}

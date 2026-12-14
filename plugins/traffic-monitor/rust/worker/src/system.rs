use crate::{CaptureSource, Result, SessionProbe};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use veyrix_traffic_core::capture::{self, Batch};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, ControlTraceW, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_PROPERTIES,
};

pub(crate) struct SystemSessionProbe;

impl SessionProbe for SystemSessionProbe {
    fn is_running(&self, session_name: &str) -> bool {
        let name: Vec<u16> = session_name.encode_utf16().chain([0]).collect();
        let mut storage = vec![0u64; 512];
        unsafe {
            let properties = storage.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
            (*properties).Wnode.BufferSize = std::mem::size_of_val(storage.as_slice()) as u32;
            (*properties).LoggerNameOffset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;
            ControlTraceW(
                CONTROLTRACE_HANDLE { Value: 0 },
                name.as_ptr(),
                properties,
                EVENT_TRACE_CONTROL_QUERY,
            ) == 0
        }
    }
}

#[derive(Default)]
pub(crate) struct EtwCaptureSource {
    batch: Arc<Mutex<Batch>>,
    active: AtomicBool,
    listener: Option<thread::JoinHandle<()>>,
}

impl EtwCaptureSource {
    fn reset_batch(&self) -> Batch {
        let addresses = capture::addresses();
        let mut batch = self
            .batch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::replace(
            &mut *batch,
            Batch {
                addresses,
                ..Default::default()
            },
        )
    }
}

impl CaptureSource for EtwCaptureSource {
    fn start(&mut self, session_name: &str) -> Result<()> {
        if self.is_active() {
            return Ok(());
        }
        self.reset_batch();
        let batch = self.batch.clone();
        let session = session_name.to_owned();
        self.active.store(true, Ordering::Release);
        self.listener = Some(thread::spawn(move || {
            capture::listen_with_session(&batch, &session);
        }));
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self
                .listener
                .as_ref()
                .is_some_and(|listener| !listener.is_finished())
    }

    fn take_batch(&mut self) -> Batch {
        self.reset_batch()
    }

    fn discard_batch(&mut self) {
        drop(self.reset_batch());
    }
}

impl Drop for EtwCaptureSource {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        if let Some(listener) = self.listener.take()
            && listener.is_finished()
        {
            let _ = listener.join();
        }
    }
}

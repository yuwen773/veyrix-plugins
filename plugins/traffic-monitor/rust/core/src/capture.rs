use crate::Bytes;
use std::{
    collections::HashMap,
    mem::zeroed,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Mutex,
};
use windows_sys::{
    Win32::{
        Foundation::{FILETIME, HANDLE},
        NetworkManagement::IpHelper::*,
        Networking::WinSock::AF_INET,
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_STATISTICS, TokenStatistics},
        System::{Diagnostics::Etw::*, Threading::*},
    },
    core::GUID,
};

/// ETW session created and owned by the collector service.
pub const DEFAULT_SESSION_NAME: &str = "VeyrixTrafficCollectorLive";
/// Interface description prefix used to identify the sing-tun adapter.
pub const TUN_INTERFACE_PREFIX: &str = "sing-tun Tunnel";

/// Events accumulated between two consumer snapshots.
#[derive(Default, Debug)]
pub struct Batch {
    pub addresses: Vec<u32>,
    pub pids: HashMap<u32, (i64, i64, Bytes)>,
    pub incomplete: bool,
}

// Only the current user's authentication session is eligible for named attribution.
fn login(process: HANDLE) -> Option<(i32, u32)> {
    unsafe {
        let mut raw = std::ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut raw) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(raw);
        let mut stats: TOKEN_STATISTICS = zeroed();
        let mut len = 0;
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenStatistics,
            (&raw mut stats).cast(),
            size_of_val(&stats) as u32,
            &mut len,
        ) == 0
        {
            return None;
        }
        let id = stats.AuthenticationId;
        Some((id.HighPart, id.LowPart))
    }
}

/// Process identity retained across samples to attribute delayed ETW records.
pub struct Identity {
    process: OwnedHandle,
    pub name: String,
}

impl Identity {
    /// Keep the previous sample's handle so buffered events still have an owner after exit.
    pub fn covers(&self, first: i64, last: i64) -> bool {
        let ticks = |f: FILETIME| ((f.dwHighDateTime as i64) << 32) | f.dwLowDateTime as i64;
        unsafe {
            let (mut created, mut exit, mut kernel, mut user) =
                (zeroed(), zeroed(), zeroed(), zeroed());
            GetProcessTimes(
                self.process.as_raw_handle(),
                &mut created,
                &mut exit,
                &mut kernel,
                &mut user,
            ) != 0
                && ticks(created) <= first
                && (ticks(exit) == 0 || last <= ticks(exit))
        }
    }
}

/// Resolve a live process in the current login session to its executable basename.
pub fn resolve(pid: u32) -> Option<Identity> {
    // Hold the same process handle through identity, creation time and basename checks.
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if raw.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(raw);
        if login(raw)? != login(GetCurrentProcess())? {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        if QueryFullProcessImageNameW(raw, 0, buf.as_mut_ptr(), &mut n) == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..n as usize]);
        Some(Identity {
            process,
            name: path.rsplit('\\').next()?.to_owned(),
        })
    }
}

/// Return IPv4 addresses assigned to active sing-tun interfaces.
pub fn addresses() -> Vec<u32> {
    let mut out = Vec::new();
    // The table and its variable-length trailing array are owned by IP Helper.
    unsafe {
        let mut table = std::ptr::null_mut();
        if GetUnicastIpAddressTable(AF_INET, &mut table) != 0 {
            return out;
        }
        for row in std::slice::from_raw_parts(
            (&raw const (*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        ) {
            let mut iface: MIB_IF_ROW2 = zeroed();
            iface.InterfaceIndex = row.InterfaceIndex;
            if let (0, 1) = (GetIfEntry2(&mut iface), iface.OperStatus) {
                let name = String::from_utf16_lossy(&iface.Description);
                if name.starts_with(TUN_INTERFACE_PREFIX) {
                    out.push(row.Address.Ipv4.sin_addr.S_un.S_addr);
                }
            }
        }
        FreeMibTable(table.cast());
    }
    out
}

impl Batch {
    fn add(&mut self, id: u16, stamp: i64, [pid, size, dst, src]: [u32; 4]) {
        if !matches!(id, 10 | 11)
            || pid == 0
            || (self.addresses.contains(&src) == self.addresses.contains(&dst))
        {
            return;
        }
        if self.pids.len() >= 2048 && !self.pids.contains_key(&pid) {
            self.incomplete = true;
            return;
        }
        let (first, last, b) = self
            .pids
            .entry(pid)
            .or_insert((stamp, stamp, Bytes::default()));
        *last = (*last).max(stamp);
        *first = (*first).min(stamp);
        if id == 10 {
            b.up += size as i64
        } else {
            b.down += size as i64
        }
    }
}

const PROVIDER: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
unsafe extern "system" fn record(ptr: *mut EVENT_RECORD) {
    // ProcessTrace supplies the borrowed event and the context passed to OpenTraceW.
    let e = unsafe { &*ptr };
    let g = e.EventHeader.ProviderId;
    let d = e.EventHeader.EventDescriptor;
    if (g.data1, g.data2, g.data3, g.data4)
        != (
            PROVIDER.data1,
            PROVIDER.data2,
            PROVIDER.data3,
            PROVIDER.data4,
        )
        || !matches!(d.Id, 10 | 11)
        || d.Version != 0
        || e.UserDataLength < 16
        || e.UserData.is_null()
    {
        return;
    }
    let batch = unsafe { &*e.UserContext.cast::<Mutex<Batch>>() };
    if let Ok(mut b) = batch.lock() {
        b.add(d.Id, e.EventHeader.TimeStamp, unsafe {
            e.UserData.cast::<[u32; 4]>().read_unaligned()
        });
    }
}

/// Subscribe to the default collector session without starting a new ETW session.
pub fn listen(batch: &Mutex<Batch>) {
    listen_with_session(batch, DEFAULT_SESSION_NAME);
}

/// Subscribe to an existing collector session without starting a new ETW session.
pub fn listen_with_session(batch: &Mutex<Batch>, session_name: &str) {
    let mut name: Vec<u16> = session_name.encode_utf16().chain([0]).collect();
    // Only subscribe. SCM owns the provider and ends ProcessTrace when the service stops.
    unsafe {
        let mut log: EVENT_TRACE_LOGFILEW = zeroed();
        log.LoggerName = name.as_mut_ptr();
        log.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(record);
        log.Context = std::ptr::from_ref(batch).cast_mut().cast();
        let handle = OpenTraceW(&mut log);
        if handle.Value != u64::MAX {
            ProcessTrace(&handle, 1, std::ptr::null(), std::ptr::null());
            CloseTrace(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tun_tcp_data_is_counted() {
        let mut batch = Batch {
            addresses: vec![7],
            ..Default::default()
        };
        for (id, src, dst) in [
            (10, 7, 8),
            (11, 8, 7),
            (14, 7, 8),
            (10, 8, 9),
            (10, 7, 7),
            (42, 7, 8),
        ] {
            batch.add(id, 10, [1, 42, dst, src]);
        }
        assert_eq!(batch.pids[&1].2, Bytes { up: 42, down: 42 });
    }

    #[test]
    fn owner_covers_delayed_events_but_not_events_after_exit() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "capture::tests::wait_for_parent", "--ignored"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let identity = resolve(child.id()).unwrap();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as i64
            / 100
            + 116444736000000000;
        assert!(child.wait().unwrap().success());
        assert!(identity.covers(timestamp, timestamp));
        assert!(!identity.covers(timestamp, i64::MAX));
    }

    #[test]
    #[ignore = "child entry point"]
    fn wait_for_parent() {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
    }

    #[test]
    fn rejects_reused_pid() {
        let pid = std::process::id();
        let identity = resolve(pid).unwrap();
        assert!(!identity.covers(0, 0));
        assert!(identity.covers(i64::MAX, i64::MAX));
    }
}

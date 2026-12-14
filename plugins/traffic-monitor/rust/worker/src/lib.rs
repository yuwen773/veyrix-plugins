#![cfg(windows)]

//! Detached TUN traffic worker that uses the shared capture and history crate.

mod ipc;
pub mod migration;
mod system;

use serde::Serialize;
use std::{
    collections::HashMap,
    fmt,
    fs::{File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use veyrix_traffic_core::{
    Bytes, DATA_DIRECTORY_NAME, DATABASE_FILE_NAME, WRITER_LOCK_FILE_NAME,
    capture::{self, Batch},
    history::HistorySink,
};

pub use ipc::serve_ipc;

pub const STATUS_FILE_NAME: &str = "worker-status.json";
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
pub const MISSING_SESSION_INTERVAL: Duration = Duration::from_secs(5);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const METADATA_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum WorkerError {
    AlreadyRunning,
    InvalidArgument(String),
    Io(String),
    Storage(String),
    Status(String),
    Control(String),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("another traffic worker owns this data root"),
            Self::InvalidArgument(message) => write!(f, "invalid worker argument: {message}"),
            Self::Io(message) => write!(f, "worker I/O failed: {message}"),
            Self::Storage(message) => write!(f, "worker storage failed: {message}"),
            Self::Status(message) => write!(f, "worker status failed: {message}"),
            Self::Control(message) => write!(f, "worker control failed: {message}"),
        }
    }
}

impl std::error::Error for WorkerError {}

pub type Result<T> = std::result::Result<T, WorkerError>;

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    data_root: PathBuf,
    session_name: String,
}

impl WorkerConfig {
    /// `data_root` is the application-local root that contains the `traffic` directory.
    pub fn new(data_root: impl Into<PathBuf>, session_name: impl Into<String>) -> Self {
        Self {
            data_root: data_root.into(),
            session_name: session_name.into(),
        }
    }

    pub fn with_default_session(data_root: impl Into<PathBuf>) -> Self {
        Self::new(data_root, capture::DEFAULT_SESSION_NAME)
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn session_name(&self) -> &str {
        &self.session_name
    }

    pub fn data_directory(&self) -> PathBuf {
        self.data_root.join(DATA_DIRECTORY_NAME)
    }

    pub fn database_path(&self) -> PathBuf {
        self.data_directory().join(DATABASE_FILE_NAME)
    }

    pub fn status_path(&self) -> PathBuf {
        self.data_directory().join(STATUS_FILE_NAME)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerState {
    WaitingForSession,
    Running,
    Paused,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkerSnapshot {
    pub state: WorkerState,
    pub session_name: String,
    pub session_running: bool,
    pub partial: bool,
    pub message: String,
    pub pid: u32,
    pub started_at: i64,
    pub updated_at: i64,
    pub samples: u64,
    pub history_writes: u64,
    pub baseline_generation: u64,
    pub recent: Vec<RecentUsage>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RecentUsage {
    pub name: String,
    pub up: f64,
    pub down: f64,
}

pub trait SessionProbe: Send {
    fn is_running(&self, session_name: &str) -> bool;
}

pub trait CaptureSource: Send {
    fn start(&mut self, session_name: &str) -> Result<()>;
    fn is_active(&self) -> bool;
    fn take_batch(&mut self) -> Batch;
    fn discard_batch(&mut self);
}

pub struct TrafficWorker {
    config: WorkerConfig,
    history: HistorySink,
    _writer_lock: File,
    probe: Box<dyn SessionProbe>,
    source: Box<dyn CaptureSource>,
    owners: HashMap<u32, capture::Identity>,
    state: WorkerState,
    session_running: bool,
    partial: bool,
    message: String,
    baseline_ready: bool,
    baseline_generation: u64,
    last_sample: Option<Instant>,
    started_at: i64,
    updated_at: i64,
    samples: u64,
    history_writes: u64,
    recent: Vec<RecentUsage>,
}

impl TrafficWorker {
    pub fn open(config: WorkerConfig) -> Result<Self> {
        Self::open_with(
            config,
            system::SystemSessionProbe,
            system::EtwCaptureSource::default(),
        )
    }

    pub fn open_with(
        config: WorkerConfig,
        probe: impl SessionProbe + 'static,
        source: impl CaptureSource + 'static,
    ) -> Result<Self> {
        if config.session_name.trim().is_empty() || config.session_name.contains('\0') {
            return Err(WorkerError::InvalidArgument(
                "ETW session name must be non-empty and contain no NUL".into(),
            ));
        }
        if config.data_root.as_os_str().is_empty() {
            return Err(WorkerError::InvalidArgument(
                "traffic data root must not be empty".into(),
            ));
        }

        let data_dir = config.data_directory();
        std::fs::create_dir_all(&data_dir).map_err(|error| WorkerError::Io(error.to_string()))?;
        let lock_path = data_dir.join(WRITER_LOCK_FILE_NAME);
        let writer_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(lock_path)
            .map_err(|error| WorkerError::Io(error.to_string()))?;
        writer_lock.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => WorkerError::AlreadyRunning,
            TryLockError::Error(error) => WorkerError::Io(error.to_string()),
        })?;

        let history = HistorySink::open(config.database_path())
            .map_err(|error| WorkerError::Storage(error.to_string()))?;
        let now = unix_seconds();
        Ok(Self {
            config,
            history,
            _writer_lock: writer_lock,
            probe: Box::new(probe),
            source: Box::new(source),
            owners: HashMap::new(),
            state: WorkerState::WaitingForSession,
            session_running: false,
            partial: false,
            message: "等待 ETW 会话".into(),
            baseline_ready: false,
            baseline_generation: 0,
            last_sample: None,
            started_at: now,
            updated_at: now,
            samples: 0,
            history_writes: 0,
            recent: Vec::new(),
        })
    }

    pub fn config(&self) -> &WorkerConfig {
        &self.config
    }

    pub fn history(&self) -> &HistorySink {
        &self.history
    }

    pub fn snapshot(&self) -> WorkerSnapshot {
        WorkerSnapshot {
            state: self.state,
            session_name: self.config.session_name.clone(),
            session_running: self.session_running,
            partial: self.partial,
            message: self.message.clone(),
            pid: std::process::id(),
            started_at: self.started_at,
            updated_at: self.updated_at,
            samples: self.samples,
            history_writes: self.history_writes,
            baseline_generation: self.baseline_generation,
            recent: self.recent.clone(),
        }
    }

    /// Stop history writes until [`Self::resume`]. Captured data is discarded.
    pub fn pause(&mut self) -> WorkerSnapshot {
        self.state = WorkerState::Paused;
        self.partial = false;
        self.message = "流量采集已暂停".into();
        self.reset_baseline();
        self.recent.clear();
        self.updated_at = unix_seconds();
        self.snapshot()
    }

    /// Resume in a fresh baseline. Uncovered minutes remain absent.
    pub fn resume(&mut self) -> WorkerSnapshot {
        self.state = WorkerState::WaitingForSession;
        self.partial = false;
        self.message = "等待恢复后的新基线".into();
        self.reset_baseline();
        self.recent.clear();
        self.updated_at = unix_seconds();
        self.snapshot()
    }

    /// Advance one sampling opportunity using an explicit monotonic timestamp.
    pub fn poll_at(&mut self, now: Instant) -> Result<WorkerSnapshot> {
        self.updated_at = unix_seconds();
        if self.state == WorkerState::Paused {
            return Ok(self.snapshot());
        }

        self.session_running = self.probe.is_running(&self.config.session_name);
        if !self.session_running {
            self.state = WorkerState::WaitingForSession;
            self.partial = false;
            self.message = "未发现 ETW 会话".into();
            self.reset_baseline();
            return Ok(self.snapshot());
        }

        if !self.source.is_active() {
            self.source.start(&self.config.session_name)?;
            self.source.discard_batch();
            self.baseline_ready = false;
            self.state = WorkerState::Running;
            self.message = "等待新基线".into();
        }

        if !self.baseline_ready {
            self.source.discard_batch();
            self.owners.clear();
            self.last_sample = Some(now);
            self.baseline_ready = true;
            self.baseline_generation += 1;
            self.state = WorkerState::Running;
            self.partial = false;
            self.message = "已建立新基线".into();
            return Ok(self.snapshot());
        }

        let elapsed = self.last_sample.map_or(0.0, |last| {
            now.saturating_duration_since(last).as_secs_f64()
        });
        self.last_sample = Some(now);
        let batch = self.source.take_batch();
        let (apps, incomplete) = self.attribute(batch);
        self.recent = apps
            .iter()
            .map(|(name, bytes)| RecentUsage {
                name: name.clone(),
                up: bytes.up as f64 / elapsed.max(f64::EPSILON),
                down: bytes.down as f64 / elapsed.max(f64::EPSILON),
            })
            .collect();
        self.recent
            .sort_by(|left, right| left.name.cmp(&right.name));
        self.partial = incomplete || elapsed > METADATA_LIMIT.as_secs_f64();
        self.samples += 1;
        self.message = if self.partial {
            "本段流量数据不完整".into()
        } else {
            String::new()
        };

        // An empty application map runs retention maintenance without inserting a zero row.
        match self.history.write(minute(), &apps) {
            Ok(_) if !apps.is_empty() => self.history_writes += 1,
            Ok(_) => {}
            Err(error) => {
                self.state = WorkerState::Failed;
                self.partial = true;
                self.message = "历史写入失败，本段数据缺失".into();
                self.updated_at = unix_seconds();
                return Err(WorkerError::Storage(error.to_string()));
            }
        }

        self.state = WorkerState::Running;
        self.updated_at = unix_seconds();
        Ok(self.snapshot())
    }

    pub fn write_status(&self) -> Result<()> {
        let path = self.config.status_path();
        let temporary = path.with_extension("tmp");
        let body = serde_json::to_vec_pretty(&self.snapshot())
            .map_err(|error| WorkerError::Status(error.to_string()))?;
        std::fs::write(&temporary, body).map_err(|error| WorkerError::Io(error.to_string()))?;
        std::fs::rename(&temporary, &path).map_err(|error| WorkerError::Io(error.to_string()))
    }

    pub fn run(mut self, commands: Receiver<WorkerCommand>) -> Result<()> {
        self.write_status()?;
        loop {
            self.poll_at(Instant::now())?;
            self.write_status()?;
            let mut deadline = Instant::now()
                + if self.state == WorkerState::Running {
                    SAMPLE_INTERVAL
                } else {
                    MISSING_SESSION_INTERVAL
                };

            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match commands.recv_timeout(remaining) {
                    Ok(WorkerCommand::Pause(reply)) => {
                        let snapshot = self.pause();
                        self.write_status()?;
                        let _ = reply.send(snapshot);
                        deadline = Instant::now() + MISSING_SESSION_INTERVAL;
                    }
                    Ok(WorkerCommand::Resume(reply)) => {
                        let snapshot = self.resume();
                        self.write_status()?;
                        let _ = reply.send(snapshot);
                        break;
                    }
                    Ok(WorkerCommand::Query(reply)) => {
                        let _ = reply.send(self.snapshot());
                    }
                    Ok(WorkerCommand::Report { start, end, reply }) => {
                        let result = self
                            .history
                            .report(start, end)
                            .map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    }
                    Ok(WorkerCommand::Configure {
                        threshold,
                        clear,
                        reply,
                    }) => {
                        let result = if clear {
                            self.history.clear().map_err(|error| error.to_string())
                        } else {
                            self.history
                                .set_threshold(threshold)
                                .map(|_| ())
                                .map_err(|error| error.to_string())
                        };
                        let _ = reply.send(result);
                    }
                    Ok(WorkerCommand::Stop(reply)) => {
                        let _ = reply.send(());
                        return Ok(());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                }
            }
        }
    }

    fn reset_baseline(&mut self) {
        self.baseline_ready = false;
        self.last_sample = None;
        self.owners.clear();
        self.source.discard_batch();
    }

    fn attribute(&mut self, batch: Batch) -> (HashMap<String, Bytes>, bool) {
        let mut apps = HashMap::<String, Bytes>::new();
        let mut previous = std::mem::take(&mut self.owners);
        let mut incomplete = batch.incomplete;
        for (pid, (first, last, bytes)) in batch.pids {
            let identity = previous
                .remove(&pid)
                .filter(|id| id.covers(first, last))
                .or_else(|| capture::resolve(pid).filter(|id| id.covers(first, last)));
            if let Some(identity) = identity {
                let entry = apps.entry(identity.name.clone()).or_default();
                self.owners.insert(pid, identity);
                entry.up += bytes.up;
                entry.down += bytes.down;
            } else {
                incomplete = true;
            }
        }
        (apps, incomplete)
    }
}

#[derive(Debug)]
pub enum WorkerCommand {
    Pause(Sender<WorkerSnapshot>),
    Resume(Sender<WorkerSnapshot>),
    Query(Sender<WorkerSnapshot>),
    Report {
        start: i64,
        end: i64,
        reply: Sender<std::result::Result<serde_json::Value, String>>,
    },
    Configure {
        threshold: i64,
        clear: bool,
        reply: Sender<std::result::Result<(), String>>,
    },
    Stop(Sender<()>),
}

pub struct TrafficWorkerController {
    commands: Sender<WorkerCommand>,
}

impl TrafficWorkerController {
    pub fn pause(&self) -> Result<WorkerSnapshot> {
        self.snapshot_command(WorkerCommand::Pause)
    }

    pub fn resume(&self) -> Result<WorkerSnapshot> {
        self.snapshot_command(WorkerCommand::Resume)
    }

    pub fn query(&self) -> Result<WorkerSnapshot> {
        self.snapshot_command(WorkerCommand::Query)
    }

    pub fn report(&self, start: i64, end: i64) -> Result<serde_json::Value> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(WorkerCommand::Report { start, end, reply })
            .map_err(|error| WorkerError::Control(error.to_string()))?;
        response
            .recv_timeout(CONTROL_TIMEOUT)
            .map_err(|error| WorkerError::Control(error.to_string()))?
            .map_err(WorkerError::Storage)
    }

    pub fn configure(&self, threshold: i64, clear: bool) -> Result<()> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(WorkerCommand::Configure {
                threshold,
                clear,
                reply,
            })
            .map_err(|error| WorkerError::Control(error.to_string()))?;
        response
            .recv_timeout(CONTROL_TIMEOUT)
            .map_err(|error| WorkerError::Control(error.to_string()))?
            .map_err(WorkerError::Storage)
    }

    pub fn stop(&self) -> Result<()> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(WorkerCommand::Stop(reply))
            .map_err(|error| WorkerError::Control(error.to_string()))?;
        response
            .recv_timeout(CONTROL_TIMEOUT)
            .map_err(|error| WorkerError::Control(error.to_string()))
    }

    fn snapshot_command(
        &self,
        command: fn(Sender<WorkerSnapshot>) -> WorkerCommand,
    ) -> Result<WorkerSnapshot> {
        let (reply, response) = mpsc::channel();
        self.commands
            .send(command(reply))
            .map_err(|error| WorkerError::Control(error.to_string()))?;
        response
            .recv_timeout(CONTROL_TIMEOUT)
            .map_err(|error| WorkerError::Control(error.to_string()))
    }
}

pub fn spawn(
    config: WorkerConfig,
) -> Result<(TrafficWorkerController, thread::JoinHandle<Result<()>>)> {
    let worker = TrafficWorker::open(config)?;
    let (commands, receiver) = mpsc::channel();
    let join = thread::spawn(move || worker.run(receiver));
    Ok((TrafficWorkerController { commands }, join))
}

fn minute() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        / 60
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::{SystemTime, UNIX_EPOCH},
    };

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(name: &str) -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "veyrix-traffic-worker-{name}-{}-{sequence}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct FakeProbe {
        running: Arc<AtomicBool>,
    }

    impl FakeProbe {
        fn new(running: bool) -> Self {
            Self {
                running: Arc::new(AtomicBool::new(running)),
            }
        }
    }

    impl SessionProbe for FakeProbe {
        fn is_running(&self, _: &str) -> bool {
            self.running.load(Ordering::Relaxed)
        }
    }

    #[derive(Clone, Default)]
    struct FakeSource {
        active: Arc<AtomicBool>,
        queued: Arc<Mutex<Vec<Batch>>>,
    }

    impl FakeSource {
        fn queue(&self, batch: Batch) {
            self.queued.lock().unwrap().push(batch);
        }
    }

    impl CaptureSource for FakeSource {
        fn start(&mut self, _: &str) -> Result<()> {
            self.active.store(true, Ordering::Relaxed);
            Ok(())
        }

        fn is_active(&self) -> bool {
            self.active.load(Ordering::Relaxed)
        }

        fn take_batch(&mut self) -> Batch {
            self.queued.lock().unwrap().pop().unwrap_or_default()
        }

        fn discard_batch(&mut self) {
            self.queued.lock().unwrap().clear();
        }
    }

    fn config(root: &TestDirectory) -> WorkerConfig {
        WorkerConfig::new(&root.0, "test-session")
    }

    fn filetime_now() -> i64 {
        (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as i64)
            / 100
            + 116444736000000000
    }

    fn batch_for_current_process(up: i64, down: i64) -> Batch {
        let stamp = filetime_now();
        Batch {
            pids: HashMap::from([(std::process::id(), (stamp, stamp, Bytes { up, down }))]),
            ..Default::default()
        }
    }

    fn usage(worker: &TrafficWorker) -> (i64, i64) {
        worker
            .history()
            .connection()
            .query_row(
                "SELECT COUNT(*),COALESCE(SUM(up+down),0) FROM usage",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    }

    #[test]
    fn missing_session_does_not_create_zero_traffic() {
        let root = TestDirectory::new("missing-session");
        let mut worker =
            TrafficWorker::open_with(config(&root), FakeProbe::new(false), FakeSource::default())
                .unwrap();

        let snapshot = worker.poll_at(Instant::now()).unwrap();

        assert_eq!(snapshot.state, WorkerState::WaitingForSession);
        assert!(!snapshot.session_running);
        assert_eq!(usage(&worker), (0, 0));
        worker.write_status().unwrap();
        worker.write_status().unwrap();
        let status: Value =
            serde_json::from_slice(&std::fs::read(worker.config().status_path()).unwrap()).unwrap();
        assert_eq!(status["state"], "waiting_for_session");
    }

    #[test]
    fn live_session_without_events_does_not_write_zero_rows() {
        let root = TestDirectory::new("empty-session");
        let mut worker =
            TrafficWorker::open_with(config(&root), FakeProbe::new(true), FakeSource::default())
                .unwrap();
        let start = Instant::now();

        let initial = worker.poll_at(start).unwrap();
        assert_eq!(initial.baseline_generation, 1);
        assert_eq!(initial.samples, 0);
        assert_eq!(usage(&worker), (0, 0));
        let snapshot = worker.poll_at(start + SAMPLE_INTERVAL).unwrap();

        assert_eq!(snapshot.state, WorkerState::Running);
        assert_eq!(snapshot.samples, 1);
        assert_eq!(snapshot.history_writes, 0);
        assert_eq!(usage(&worker), (0, 0));
    }

    #[test]
    fn pause_stops_writes_and_resume_discards_stale_data() {
        let root = TestDirectory::new("pause-resume");
        let probe = FakeProbe::new(true);
        let source = FakeSource::default();
        let mut worker =
            TrafficWorker::open_with(config(&root), probe.clone(), source.clone()).unwrap();
        let start = Instant::now();

        let initial = worker.poll_at(start).unwrap();
        assert_eq!(initial.baseline_generation, 1);
        source.queue(batch_for_current_process(10, 20));
        worker.poll_at(start + SAMPLE_INTERVAL).unwrap();
        let after_first = usage(&worker);
        assert_eq!(after_first.0, 1);

        worker.pause();
        source.queue(batch_for_current_process(100, 200));
        worker.poll_at(start + SAMPLE_INTERVAL * 2).unwrap();
        assert_eq!(usage(&worker), after_first);

        source.queue(batch_for_current_process(100, 200));
        worker.resume();
        let resumed = worker.poll_at(start + SAMPLE_INTERVAL * 3).unwrap();
        assert_eq!(resumed.baseline_generation, 2);
        assert_eq!(usage(&worker), after_first);

        source.queue(batch_for_current_process(5, 6));
        worker.poll_at(start + SAMPLE_INTERVAL * 4).unwrap();
        assert_eq!(usage(&worker), (1, after_first.1 + 11));
    }

    #[test]
    fn one_worker_owns_the_data_root_at_a_time() {
        let root = TestDirectory::new("single-writer");
        let first =
            TrafficWorker::open_with(config(&root), FakeProbe::new(false), FakeSource::default())
                .unwrap();
        let second =
            TrafficWorker::open_with(config(&root), FakeProbe::new(false), FakeSource::default());
        assert!(matches!(second, Err(WorkerError::AlreadyRunning)));

        drop(first);
        TrafficWorker::open_with(config(&root), FakeProbe::new(false), FakeSource::default())
            .unwrap();
    }
}

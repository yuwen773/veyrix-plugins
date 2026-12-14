use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use std::{
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::{
    Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
    System::Diagnostics::Etw::EVENT_RECORD,
};

pub mod session;

pub const DEFAULT_SERVICE_NAME: &str = "VeyrixTrafficCollector";
pub const DEFAULT_SESSION_NAME: &str = "VeyrixTrafficCollectorLive";
pub const LIVE_FILE_NAME: &str = "live.json";
pub const LOSS_FILE_NAME: &str = "loss.txt";
pub const PROTECTED_EXECUTABLE_NAME: &str = "veyrix-traffic-collector.exe";

const MAX_SERVICE_NAME: usize = 128;
const MAX_SESSION_NAME: usize = 95;
const MAX_EXECUTABLE_BYTES: u64 = 128 * 1024 * 1024;
const MACHINE_ACL: &str = "D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;GRGX;;;BU)";

#[derive(Debug, Default)]
pub struct Totals {
    pub up: AtomicU64,
    pub down: AtomicU64,
}

pub type Probe = Arc<Totals>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectorConfig {
    service_name: String,
    session_name: String,
    state_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectorAction {
    Service,
    Install,
    Pause,
    Resume,
    Remove,
    Status,
}

impl CollectorAction {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "service" => Ok(Self::Service),
            "install" => Ok(Self::Install),
            "pause" => Ok(Self::Pause),
            "resume" => Ok(Self::Resume),
            "remove" => Ok(Self::Remove),
            "status" => Ok(Self::Status),
            _ => bail!("invalid collector action {value:?}"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Install => "install",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Remove => "remove",
            Self::Status => "status",
        }
    }
}

impl CollectorConfig {
    pub fn new(
        service_name: impl Into<String>,
        session_name: impl Into<String>,
        state_dir: impl Into<PathBuf>,
    ) -> Result<Self> {
        let service_name = service_name.into();
        let session_name = session_name.into();
        validate_service_name(&service_name)?;
        validate_session_name(&session_name)?;
        let state_dir = std::path::absolute(state_dir.into())
            .context("collector state directory must be absolute")?;
        Ok(Self {
            service_name,
            session_name,
            state_dir,
        })
    }

    pub fn default_for_host() -> Result<Self> {
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Self::new(
            DEFAULT_SERVICE_NAME,
            DEFAULT_SESSION_NAME,
            program_data
                .join("Veyrix")
                .join("Plugins")
                .join("official.traffic-monitor")
                .join("collector"),
        )
    }

    pub fn service_name(&self) -> &str {
        &self.service_name
    }

    pub fn session_name(&self) -> &str {
        &self.session_name
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    pub fn live_path(&self) -> PathBuf {
        self.state_dir.join(LIVE_FILE_NAME)
    }

    pub fn loss_path(&self) -> PathBuf {
        self.state_dir.join(LOSS_FILE_NAME)
    }

    pub fn protected_executable_path(&self) -> PathBuf {
        self.state_dir.join(PROTECTED_EXECUTABLE_NAME)
    }

    pub fn session_name_wide(&self) -> Vec<u16> {
        self.session_name.encode_utf16().chain(Some(0)).collect()
    }

    pub fn service_arguments(&self) -> Vec<OsString> {
        vec![
            OsString::from(CollectorAction::Service.as_str()),
            OsString::from("--service-name"),
            OsString::from(&self.service_name),
            OsString::from("--session-name"),
            OsString::from(&self.session_name),
            OsString::from("--state-dir"),
            self.state_dir.as_os_str().to_owned(),
        ]
    }

    pub fn management_arguments(&self, action: CollectorAction) -> Vec<OsString> {
        let mut arguments = vec![OsString::from(action.as_str())];
        arguments.extend(self.service_configuration_arguments());
        arguments
    }

    fn service_configuration_arguments(&self) -> Vec<OsString> {
        vec![
            OsString::from("--service-name"),
            OsString::from(&self.service_name),
            OsString::from("--session-name"),
            OsString::from(&self.session_name),
            OsString::from("--state-dir"),
            self.state_dir.as_os_str().to_owned(),
        ]
    }

    pub fn write_snapshot(&self, totals: &Totals, process_id: u32) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        let bytes = serde_json::to_vec(&json!({
            "time": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            "up": totals.up.load(Ordering::Relaxed),
            "down": totals.down.load(Ordering::Relaxed),
            "pid": process_id,
        }))?;
        atomic_replace(&self.live_path(), &bytes)
    }

    pub fn write_loss(&self, loss: session::Loss) -> Result<()> {
        fs::create_dir_all(&self.state_dir)?;
        atomic_replace(
            &self.loss_path(),
            format!("{} {}", loss.events, loss.buffers).as_bytes(),
        )
    }

    pub fn remove_runtime_files(&self) {
        let _ = fs::remove_file(self.live_path());
        let _ = fs::remove_file(self.loss_path());
        if let Ok(entries) = fs::read_dir(&self.state_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy().starts_with(".live-") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    pub fn ensure_machine_protected_location(&self) -> Result<()> {
        let program_data = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        let program_data = fs::canonicalize(program_data)
            .context("collector ProgramData directory is unavailable")?;
        fs::create_dir_all(&self.state_dir)?;
        let state_dir = fs::canonicalize(&self.state_dir)
            .context("collector state directory is unavailable")?;
        ensure!(
            state_dir.starts_with(&program_data),
            "collector service files must be installed below ProgramData"
        );
        Ok(())
    }

    pub fn prepare_protected_executable(&self, source: &Path) -> Result<PathBuf> {
        self.ensure_machine_protected_location()?;
        prepare_executable_in_directory_with_security(source, &self.state_dir, true)
    }
}

pub struct ParsedArguments {
    pub action: CollectorAction,
    pub config: CollectorConfig,
}

pub fn parse_arguments(arguments: impl IntoIterator<Item = OsString>) -> Result<ParsedArguments> {
    let mut arguments = arguments.into_iter();
    let action = arguments
        .next()
        .as_deref()
        .and_then(OsStr::to_str)
        .ok_or_else(|| anyhow::anyhow!("collector action is required"))
        .and_then(CollectorAction::parse)?;
    let mut config = CollectorConfig::default_for_host()?;
    while let Some(option) = arguments.next() {
        let option = option
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("collector option is not Unicode"))?;
        let value = arguments
            .next()
            .ok_or_else(|| anyhow::anyhow!("collector option {option:?} requires a value"))?;
        match option {
            "--service-name" => {
                config.service_name = value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("service name is not Unicode"))?;
                validate_service_name(&config.service_name)?;
            }
            "--session-name" => {
                config.session_name = value
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("session name is not Unicode"))?;
                validate_session_name(&config.session_name)?;
            }
            "--state-dir" => {
                config.state_dir = std::path::absolute(PathBuf::from(value))
                    .context("collector state directory must be absolute")?;
            }
            _ => bail!("unknown collector option {option:?}"),
        }
    }
    Ok(ParsedArguments { action, config })
}

fn prepare_executable_in_directory_with_security(
    source: &Path,
    directory: &Path,
    protect: bool,
) -> Result<PathBuf> {
    ensure!(
        source.is_absolute(),
        "collector source executable path must be absolute"
    );
    let source_metadata = fs::symlink_metadata(source)?;
    ensure!(
        source_metadata.is_file() && !is_reparse_point(&source_metadata),
        "collector source executable must be a regular file"
    );
    ensure!(
        source_metadata.len() <= MAX_EXECUTABLE_BYTES,
        "collector executable exceeds the size limit"
    );

    fs::create_dir_all(directory)?;
    if protect {
        protect_with_machine_acl(directory)?;
    }
    let target = directory.join(PROTECTED_EXECUTABLE_NAME);
    let source_hash = sha256_file(source)?;
    if target.exists() {
        let target_hash = sha256_file(&target)?;
        protect_with_machine_acl(&target)?;
        if source_hash == target_hash {
            return Ok(target);
        }
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = directory.join(format!(".collector-{}-{nonce}.tmp", std::process::id()));
    let result = (|| {
        let mut input = fs::File::open(source)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        let copied = std::io::copy(
            &mut (&mut input).take(MAX_EXECUTABLE_BYTES + 1),
            &mut output,
        )?;
        ensure!(
            copied <= MAX_EXECUTABLE_BYTES,
            "collector executable exceeds the size limit"
        );
        output.sync_all()?;
        drop(output);
        if protect {
            protect_with_machine_acl(&temporary)?;
        }
        move_file(&temporary, &target)?;
        let target_hash = sha256_file(&target)?;
        ensure!(
            target_hash == source_hash,
            "protected collector executable hash does not match its source"
        );
        Ok(target.clone())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file()
            && !is_reparse_point(&metadata)
            && metadata.len() <= MAX_EXECUTABLE_BYTES,
        "collector executable is not a safe regular file"
    );
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    fs::File::open(path)?
        .take(MAX_EXECUTABLE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_EXECUTABLE_BYTES,
        "collector executable exceeds the size limit"
    );
    sha256(&bytes)
}

fn sha256(bytes: &[u8]) -> Result<[u8; 32]> {
    use std::ptr::null;
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider, BCryptHash,
        BCryptOpenAlgorithmProvider,
    };

    let length =
        u32::try_from(bytes.len()).map_err(|_| anyhow::anyhow!("hash input is too large"))?;
    let mut algorithm = std::ptr::null_mut();
    let status =
        unsafe { BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_SHA256_ALGORITHM, null(), 0) };
    ensure!(status == 0, "unable to open the SHA-256 provider");
    let mut digest = [0u8; 32];
    let status = unsafe {
        BCryptHash(
            algorithm,
            null(),
            0,
            bytes.as_ptr(),
            length,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    unsafe {
        BCryptCloseAlgorithmProvider(algorithm, 0);
    }
    ensure!(status == 0, "unable to calculate the executable SHA-256");
    Ok(digest)
}

fn protect_with_machine_acl(path: &Path) -> Result<()> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::{
                ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
            },
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        },
    };

    let sddl = OsStr::new(MACHINE_ACL)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error())
            .context("collector ACL descriptor could not be created");
    }
    let path = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        SetFileSecurityW(
            path.as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    };
    unsafe {
        LocalFree(descriptor);
    }
    if result == 0 {
        return Err(std::io::Error::last_os_error()).context("collector ACL could not be applied");
    }
    Ok(())
}

fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Counts one real-time ETW buffer supplied by `ProcessTrace`.
///
/// # Safety
///
/// `pointer` must be a valid `EVENT_RECORD` for the callback duration.
/// `UserContext` must point to a live `Probe`, and any non-null `UserData`
/// must contain at least eight readable bytes.
pub unsafe extern "system" fn record(pointer: *mut EVENT_RECORD) {
    // The consumer owns the context and payload for the duration of this callback.
    let event = unsafe { &*pointer };
    let descriptor = event.EventHeader.EventDescriptor;
    if descriptor.Version != 0
        || event.UserData.is_null()
        || event.UserDataLength < 8
        || !session::EVENTS.contains(&descriptor.Id)
    {
        return;
    }
    let totals = unsafe { &*event.UserContext.cast::<Probe>() };
    let field = match descriptor.Id {
        10 | 26 | 42 | 58 => &totals.up,
        11 | 27 | 43 | 59 => &totals.down,
        _ => return,
    };
    let count = unsafe { event.UserData.cast::<u32>().add(1).read_unaligned() };
    field.fetch_add(count.into(), Ordering::Relaxed);
}

fn validate_service_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= MAX_SERVICE_NAME
            && value
                .bytes()
                .all(|byte| { byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_') }),
        "collector service name is invalid"
    );
    Ok(())
}

fn validate_session_name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= MAX_SESSION_NAME
            && !value.chars().any(char::is_control)
            && !value.contains('\\')
            && !value.contains('/'),
        "collector ETW session name is invalid"
    );
    Ok(())
}

fn atomic_replace(destination: &Path, bytes: &[u8]) -> Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("collector output path has no parent"))?;
    fs::create_dir_all(parent)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".live-{}-{nonce}.tmp", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        move_file(&temporary, destination)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn move_file(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;

    let source = source
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error()).context("replace collector output");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> PathBuf {
        std::env::temp_dir().join(format!(
            "veyrix-traffic-collector-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn defaults_do_not_reuse_the_legacy_lab_service_or_session() {
        let config = CollectorConfig::default_for_host().unwrap();
        assert_eq!(config.service_name(), DEFAULT_SERVICE_NAME);
        assert_eq!(config.session_name(), DEFAULT_SESSION_NAME);
        assert_ne!(config.service_name(), "VeyrixLabTraffic");
        assert_ne!(config.session_name(), "VeyrixLabTrafficLive");
        assert_eq!(
            config.protected_executable_path(),
            config.state_dir().join(PROTECTED_EXECUTABLE_NAME)
        );
        assert_eq!(
            MACHINE_ACL,
            "D:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;GRGX;;;BU)"
        );
    }

    #[test]
    fn cli_accepts_plugin_owned_identity_and_absolute_state_directory() {
        let root = root();
        let parsed = parse_arguments([
            OsString::from("install"),
            OsString::from("--service-name"),
            OsString::from("VeyrixTrafficCollectorTest"),
            OsString::from("--session-name"),
            OsString::from("VeyrixTrafficCollectorTestLive"),
            OsString::from("--state-dir"),
            root.clone().into_os_string(),
        ])
        .unwrap();

        assert_eq!(parsed.action, CollectorAction::Install);
        assert_eq!(parsed.config.service_name(), "VeyrixTrafficCollectorTest");
        assert_eq!(
            parsed.config.session_name(),
            "VeyrixTrafficCollectorTestLive"
        );
        assert_eq!(parsed.config.state_dir(), root);
    }

    #[test]
    fn cli_rejects_unknown_options_and_unsafe_names() {
        assert!(
            parse_arguments([
                OsString::from("install"),
                OsString::from("--unknown"),
                OsString::from("value")
            ])
            .is_err()
        );
        assert!(
            parse_arguments([
                OsString::from("service"),
                OsString::from("--service-name"),
                OsString::from("bad/name")
            ])
            .is_err()
        );
        assert!(
            parse_arguments([
                OsString::from("service"),
                OsString::from("--session-name"),
                OsString::from("bad\\name")
            ])
            .is_err()
        );
    }

    #[test]
    fn counts_only_data_directions() {
        let mut totals = Probe::default();
        let mut data = [1u32, 123];
        let mut event: EVENT_RECORD = unsafe { std::mem::zeroed() };
        event.UserContext = (&raw mut totals).cast();
        event.UserData = data.as_mut_ptr().cast();
        event.UserDataLength = 8;
        for id in session::EVENTS {
            event.EventHeader.EventDescriptor.Id = id;
            unsafe { record(&raw mut event) }
        }
        assert_eq!(totals.up.load(Ordering::Relaxed), 492);
        assert_eq!(totals.down.load(Ordering::Relaxed), 492);
    }

    #[test]
    fn snapshot_replacement_is_atomic_and_leaves_no_temporary_file() {
        let root = root();
        let config =
            CollectorConfig::new(DEFAULT_SERVICE_NAME, DEFAULT_SESSION_NAME, root.clone()).unwrap();
        let totals = Totals::default();
        totals.up.store(17, Ordering::Relaxed);
        totals.down.store(29, Ordering::Relaxed);
        config.write_snapshot(&totals, 42).unwrap();
        config.write_snapshot(&totals, 42).unwrap();
        let snapshot: serde_json::Value =
            serde_json::from_slice(&fs::read(config.live_path()).unwrap()).unwrap();
        assert_eq!(snapshot["up"], 17);
        assert_eq!(snapshot["down"], 29);
        assert_eq!(snapshot["pid"], 42);
        let leftovers = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".live-"))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn sha256_known_vector_matches_the_standard() {
        let digest = sha256(b"abc").unwrap();
        let encoded = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(
            encoded,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn machine_acl_is_protected_and_grants_only_the_required_access() {
        let directory = root().join("acl");
        fs::create_dir_all(&directory).unwrap();
        let check = (|| {
            protect_with_machine_acl(&directory)?;
            let sddl = path_sddl(&directory)?;
            assert!(sddl.contains("(A;OICI;FA;;;BA)"), "{sddl}");
            assert!(sddl.contains("(A;OICI;FA;;;SY)"), "{sddl}");
            assert!(sddl.contains("(A;OICI;0x1200a9;;;BU)"), "{sddl}");
            Ok::<_, anyhow::Error>(())
        })();
        restore_test_acl(&directory);
        let _ = fs::remove_dir_all(directory.parent().unwrap());
        check.unwrap();
    }

    #[test]
    fn protected_copy_matches_the_source_hash_and_is_idempotent() {
        let directory = root().join("protected");
        let source = std::env::current_exe().unwrap();
        let target =
            prepare_executable_in_directory_with_security(&source, &directory, false).unwrap();
        assert_eq!(target, directory.join(PROTECTED_EXECUTABLE_NAME));
        assert_eq!(sha256_file(&source).unwrap(), sha256_file(&target).unwrap());
        assert_eq!(
            prepare_executable_in_directory_with_security(&source, &directory, false).unwrap(),
            target
        );

        let _ = fs::remove_file(&target);
        let _ = fs::remove_dir_all(&directory);
        let _ = fs::remove_dir_all(directory.parent().unwrap());
    }

    fn path_sddl(path: &Path) -> Result<String> {
        use std::ptr::{null_mut, slice_from_raw_parts};
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::{
                    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
                    SDDL_REVISION_1, SE_FILE_OBJECT,
                },
                DACL_SECURITY_INFORMATION,
            },
        };

        let path = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut descriptor = null_mut();
        let status = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        ensure!(status == 0, "collector ACL could not be read");
        let mut text = null_mut();
        let mut length = 0;
        let converted = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut length,
            )
        };
        let result = if converted == 0 {
            Err(std::io::Error::last_os_error()).context("collector ACL could not be encoded")
        } else {
            Ok(
                String::from_utf16_lossy(unsafe { &*slice_from_raw_parts(text, length as usize) })
                    .trim_end_matches('\0')
                    .to_owned(),
            )
        };
        unsafe {
            if !text.is_null() {
                LocalFree(text.cast());
            }
            LocalFree(descriptor);
        }
        result
    }

    fn restore_test_acl(path: &Path) {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::LocalFree,
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                },
                DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
            },
        };

        let sddl = OsStr::new("D:P(A;OICI;FA;;;WD)")
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut descriptor = null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return;
        }
        let path = path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        unsafe {
            SetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            );
            LocalFree(descriptor);
        }
    }
}

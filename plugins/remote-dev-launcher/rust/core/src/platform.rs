use crate::{
    identity::{FileIdentity, IdentityError, SignatureIdentity, VerifiedApp},
    model::{AppId, KnownAppSpec},
};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryHive {
    LocalMachine,
    CurrentUser,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryView {
    Native,
    Wow6432,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryValue {
    Missing,
    Value(String),
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningState {
    NotRunning,
    Running,
    UnknownPath,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Discovery {
    Installed(Installation),
    NotInstalled,
    IdentityUnverified {
        install_root: Option<PathBuf>,
        reason: IdentityError,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub app_id: AppId,
    pub install_root: PathBuf,
    pub executable: PathBuf,
    pub source: DiscoverySource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoverySource {
    UuNative,
    UuWow6432,
    T3Uninstall,
    DefaultCandidate,
}

#[derive(Clone, Debug, Error)]
pub enum LaunchError {
    #[error("process creation failed: {0}")]
    ProcessCreate(String),
    #[error("identity changed before launch: {0}")]
    Identity(#[from] IdentityError),
}

pub trait Platform: Send + Sync + 'static {
    fn read_registry(
        &self,
        hive: RegistryHive,
        view: RegistryView,
        key: &str,
        value: &str,
    ) -> RegistryValue;

    fn enum_registry_subkeys(
        &self,
        hive: RegistryHive,
        view: RegistryView,
        key: &str,
    ) -> Vec<String>;

    fn expand_environment(&self, value: &str) -> String;

    fn file_identity(&self, path: &Path) -> Result<FileIdentity, IdentityError>;

    fn signature(&self, path: &Path) -> Result<SignatureIdentity, IdentityError>;

    fn is_reparse_point(&self, path: &Path) -> bool;

    fn process_state(&self, spec: &KnownAppSpec, install_root: &Path) -> RunningState;

    fn launch(&self, app: &VerifiedApp) -> Result<u32, LaunchError>;
}

pub trait AppRuntime: Send + Sync + 'static {
    fn discover(&self, app: AppId) -> Discovery;
    fn running(&self, app: AppId, install_root: &Path) -> RunningState;
    fn verify(&self, app: AppId, installation: &Installation)
    -> Result<VerifiedApp, IdentityError>;
    fn revalidate(&self, app: &VerifiedApp) -> Result<(), IdentityError>;
    fn launch(&self, app: &VerifiedApp) -> Result<u32, LaunchError>;
    fn take_diagnostics(&self) -> Vec<String> {
        Vec::new()
    }
}

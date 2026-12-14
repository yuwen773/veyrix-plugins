use crate::{
    identity::{
        ExpectedSigner, FileIdentity, FileIdentityProvider, IdentityError, SignatureIdentity,
        SignatureVerifier, VerifiedApp, is_within_root, revalidate, trim_path_text, verify_app,
    },
    model::{AppId, KnownAppSpec, known_app},
    platform::{
        AppRuntime, Discovery, DiscoverySource, Installation, LaunchError, Platform, RegistryHive,
        RegistryValue, RegistryView, RunningState,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

struct PlatformIdentity<'a> {
    platform: &'a dyn Platform,
}

impl FileIdentityProvider for PlatformIdentity<'_> {
    fn identity(&self, path: &Path) -> Result<FileIdentity, IdentityError> {
        self.platform.file_identity(path)
    }

    fn is_reparse_point(&self, path: &Path) -> bool {
        self.platform.is_reparse_point(path)
    }
}

impl SignatureVerifier for PlatformIdentity<'_> {
    fn verify(&self, path: &Path) -> Result<SignatureIdentity, IdentityError> {
        self.platform.signature(path)
    }
}

pub const UU_REMOTE_KEY: &str = r"SOFTWARE\Netease\GameViewerSetup";
pub const UU_REMOTE_INSTALL_VALUE: &str = "instDir";
pub const T3_UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone, Debug)]
pub struct ExpectedAppIdentity {
    pub signer: ExpectedSigner,
}

pub struct PlatformRuntime {
    platform: Arc<dyn Platform>,
    uu_identity: ExpectedAppIdentity,
    t3_identity: ExpectedAppIdentity,
    diagnostics: Mutex<Vec<String>>,
}

impl PlatformRuntime {
    pub fn new(
        platform: Arc<dyn Platform>,
        uu_identity: ExpectedAppIdentity,
        t3_identity: ExpectedAppIdentity,
    ) -> Self {
        Self {
            platform,
            uu_identity,
            t3_identity,
            diagnostics: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, message: impl Into<String>) {
        let message = message.into();
        let mut diagnostics = self.diagnostics.lock().expect("diagnostics lock");
        if !diagnostics.iter().any(|value| value == &message) {
            diagnostics.push(message);
        }
    }

    fn identity(&self, app: AppId) -> &ExpectedAppIdentity {
        match app {
            AppId::UuRemote => &self.uu_identity,
            AppId::T3Code => &self.t3_identity,
        }
    }

    fn discover_uu(&self) -> Discovery {
        let spec = known_app(AppId::UuRemote);
        if let Some(discovery) = self.discover_uu_view(spec, RegistryView::Native) {
            return discovery;
        }
        if let Some(discovery) = self.discover_uu_view(spec, RegistryView::Wow6432) {
            return discovery;
        }
        self.discover_candidates(
            spec,
            &uu_default_candidates(&*self.platform),
            DiscoverySource::DefaultCandidate,
        )
    }

    fn discover_uu_view(&self, spec: &KnownAppSpec, view: RegistryView) -> Option<Discovery> {
        let value = self.platform.read_registry(
            RegistryHive::LocalMachine,
            view,
            UU_REMOTE_KEY,
            UU_REMOTE_INSTALL_VALUE,
        );
        let text = match value {
            RegistryValue::Value(text) => text,
            RegistryValue::Missing => return None,
            RegistryValue::Error(error) => {
                self.note(format!("uu_registry_error:{error}"));
                return None;
            }
        };
        let expanded = self.platform.expand_environment(&text);
        let root = PathBuf::from(trim_path_text(&expanded));
        if root.as_os_str().is_empty() || !root.exists() {
            self.note("uu_install_root_missing");
            return None;
        }
        let source = match view {
            RegistryView::Native => DiscoverySource::UuNative,
            RegistryView::Wow6432 => DiscoverySource::UuWow6432,
        };
        Some(self.discover_from_root(spec, root, source))
    }

    fn discover_t3(&self) -> Discovery {
        let spec = known_app(AppId::T3Code);
        let mut entries = Vec::new();
        for key in self.platform.enum_registry_subkeys(
            RegistryHive::CurrentUser,
            RegistryView::Native,
            T3_UNINSTALL_KEY,
        ) {
            let path = format!(r"{T3_UNINSTALL_KEY}\{key}");
            let name = self.platform.read_registry(
                RegistryHive::CurrentUser,
                RegistryView::Native,
                &path,
                "DisplayName",
            );
            let name = match name {
                RegistryValue::Value(name) => name,
                RegistryValue::Missing => continue,
                RegistryValue::Error(error) => {
                    self.note(format!("t3_registry_error:display_name:{error}"));
                    continue;
                }
            };
            if !name.to_ascii_lowercase().contains("t3 code") {
                continue;
            }
            let version = match self.platform.read_registry(
                RegistryHive::CurrentUser,
                RegistryView::Native,
                &path,
                "DisplayVersion",
            ) {
                RegistryValue::Value(value) => version_key(&value),
                _ => Vec::new(),
            };
            let location = self.platform.read_registry(
                RegistryHive::CurrentUser,
                RegistryView::Native,
                &path,
                "InstallLocation",
            );
            let install_root = match location {
                RegistryValue::Value(value) => {
                    let value = self.platform.expand_environment(&value);
                    let value = PathBuf::from(trim_path_text(&value));
                    if value.as_os_str().is_empty() {
                        self.note("t3_install_root_missing");
                        None
                    } else {
                        Some(value)
                    }
                }
                RegistryValue::Error(error) => {
                    self.note(format!("t3_registry_error:install_location:{error}"));
                    None
                }
                _ => None,
            };
            let icon = self.platform.read_registry(
                RegistryHive::CurrentUser,
                RegistryView::Native,
                &path,
                "DisplayIcon",
            );
            let executable = match icon {
                RegistryValue::Value(value) => {
                    let value = self.platform.expand_environment(&value);
                    let parsed = parse_display_icon(&value);
                    if parsed.is_none() {
                        self.note("t3_display_icon_invalid");
                    }
                    parsed
                }
                RegistryValue::Error(error) => {
                    self.note(format!("t3_registry_error:display_icon:{error}"));
                    None
                }
                _ => None,
            };
            entries.push((version, install_root, executable));
        }

        entries.sort_by(|left, right| right.0.cmp(&left.0));
        let mut first_unverified = None;
        let default_root = t3_default_root(&*self.platform);
        for (_, install_root, executable) in &entries {
            let executable = executable.clone().filter(|path| path.exists());
            let Some(executable) = executable else {
                let fallback = self.discover_candidates(
                    spec,
                    &t3_default_candidates(&*self.platform),
                    DiscoverySource::DefaultCandidate,
                );
                let fallback = match fallback {
                    Discovery::NotInstalled => {
                        install_root
                            .clone()
                            .map_or(Discovery::NotInstalled, |root| {
                                Discovery::IdentityUnverified {
                                    install_root: Some(root),
                                    reason: IdentityError::FileNotFound,
                                }
                            })
                    }
                    other => other,
                };
                if let Discovery::Installed(_) = &fallback {
                    return fallback;
                }
                if first_unverified.is_none() {
                    first_unverified = Some(fallback);
                }
                continue;
            };
            let Some(root) =
                t3_install_root(install_root.clone(), &executable, default_root.clone())
            else {
                if first_unverified.is_none() {
                    first_unverified = Some(Discovery::IdentityUnverified {
                        install_root: None,
                        reason: IdentityError::PathOutsideInstallRoot,
                    });
                }
                continue;
            };
            let discovery =
                self.discover_from_executable(spec, root, executable, DiscoverySource::T3Uninstall);
            match discovery {
                Discovery::Installed(_) => return discovery,
                other => {
                    if first_unverified.is_none() {
                        first_unverified = Some(other);
                    }
                }
            }
        }
        if let Some(discovery) = first_unverified {
            return discovery;
        }
        self.discover_candidates(
            spec,
            &t3_default_candidates(&*self.platform),
            DiscoverySource::DefaultCandidate,
        )
    }

    fn discover_candidates(
        &self,
        spec: &KnownAppSpec,
        candidates: &[PathBuf],
        source: DiscoverySource,
    ) -> Discovery {
        let mut first_unverified = None;
        for candidate in candidates {
            if !candidate.exists() {
                continue;
            }
            let Some(root) = candidate.parent() else {
                continue;
            };
            let discovery =
                self.discover_from_executable(spec, root.to_path_buf(), candidate.clone(), source);
            match discovery {
                Discovery::Installed(_) => return discovery,
                other => {
                    if first_unverified.is_none() {
                        first_unverified = Some(other);
                    }
                }
            }
        }
        first_unverified.unwrap_or(Discovery::NotInstalled)
    }

    fn discover_from_executable(
        &self,
        spec: &KnownAppSpec,
        root: PathBuf,
        executable: PathBuf,
        source: DiscoverySource,
    ) -> Discovery {
        if !executable.exists() {
            return Discovery::IdentityUnverified {
                install_root: Some(root),
                reason: IdentityError::FileNotFound,
            };
        }
        let installation = Installation {
            app_id: spec.id,
            install_root: root.clone(),
            executable: executable.clone(),
            source,
        };
        match self.verify(spec.id, &installation) {
            Ok(_) => Discovery::Installed(installation),
            Err(reason) => Discovery::IdentityUnverified {
                install_root: Some(root),
                reason,
            },
        }
    }

    fn discover_from_root(
        &self,
        spec: &KnownAppSpec,
        root: PathBuf,
        source: DiscoverySource,
    ) -> Discovery {
        let executable = root.join(spec.exe_name);
        if !executable.exists() {
            return Discovery::IdentityUnverified {
                install_root: Some(root),
                reason: IdentityError::FileNotFound,
            };
        }
        let installation = Installation {
            app_id: spec.id,
            install_root: root.clone(),
            executable: executable.clone(),
            source,
        };
        match self.verify(spec.id, &installation) {
            Ok(_) => Discovery::Installed(installation),
            Err(reason) => Discovery::IdentityUnverified {
                install_root: Some(root),
                reason,
            },
        }
    }
}

impl AppRuntime for PlatformRuntime {
    fn discover(&self, app: AppId) -> Discovery {
        match app {
            AppId::UuRemote => self.discover_uu(),
            AppId::T3Code => self.discover_t3(),
        }
    }

    fn running(&self, app: AppId, install_root: &Path) -> RunningState {
        self.platform.process_state(known_app(app), install_root)
    }

    fn verify(
        &self,
        app: AppId,
        installation: &Installation,
    ) -> Result<VerifiedApp, IdentityError> {
        verify_app(
            known_app(app),
            &installation.install_root,
            &installation.executable,
            &self.identity(app).signer,
            &PlatformIdentity {
                platform: &*self.platform,
            },
            &PlatformIdentity {
                platform: &*self.platform,
            },
        )
    }

    fn revalidate(&self, app: &VerifiedApp) -> Result<(), IdentityError> {
        revalidate(
            app,
            &self.identity(app.app_id).signer,
            &PlatformIdentity {
                platform: &*self.platform,
            },
            &PlatformIdentity {
                platform: &*self.platform,
            },
        )
    }

    fn launch(&self, app: &VerifiedApp) -> Result<u32, LaunchError> {
        self.revalidate(app).map_err(LaunchError::Identity)?;
        self.platform.launch(app)
    }

    fn take_diagnostics(&self) -> Vec<String> {
        std::mem::take(&mut *self.diagnostics.lock().expect("diagnostics lock"))
    }
}

pub fn parse_display_icon(value: &str) -> Option<PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if let Some(rest) = value.strip_prefix('"') {
        let end = rest.find('"')?;
        let path = rest[..end].trim();
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    if let Some((path, suffix)) = value.rsplit_once(',')
        && !suffix.is_empty()
        && suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        let path = path.trim();
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    Some(PathBuf::from(value))
}

pub fn version_key(value: &str) -> Vec<u64> {
    value
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or_default())
        .collect()
}

fn uu_default_candidates(platform: &dyn Platform) -> Vec<PathBuf> {
    [
        r"%ProgramFiles%\Netease\GameViewer\GameViewer.exe",
        r"%ProgramFiles(x86)%\Netease\GameViewer\GameViewer.exe",
        r"%ProgramFiles%\GameViewer\GameViewer.exe",
        r"%ProgramFiles(x86)%\GameViewer\GameViewer.exe",
    ]
    .into_iter()
    .map(|value| PathBuf::from(trim_path_text(&platform.expand_environment(value))))
    .collect()
}

fn t3_default_candidates(platform: &dyn Platform) -> Vec<PathBuf> {
    [r"%LOCALAPPDATA%\Programs\t3code\T3 Code (Beta).exe"]
        .into_iter()
        .map(|value| PathBuf::from(trim_path_text(&platform.expand_environment(value))))
        .collect()
}

fn t3_default_root(platform: &dyn Platform) -> Option<PathBuf> {
    t3_default_candidates(platform)
        .into_iter()
        .next()
        .and_then(|path| path.parent().map(Path::to_path_buf))
}

fn t3_install_root(
    install_root: Option<PathBuf>,
    executable: &Path,
    default_root: Option<PathBuf>,
) -> Option<PathBuf> {
    match install_root {
        Some(root) if !root.as_os_str().is_empty() => Some(root),
        _ => default_root.filter(|root| is_within_root(executable, root)),
    }
}

pub fn installation_is_safe(installation: &Installation) -> bool {
    is_within_root(&installation.executable, &installation.install_root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct FakePlatform {
        root: PathBuf,
        display_icon: PathBuf,
        install_location: PathBuf,
    }

    impl Platform for FakePlatform {
        fn read_registry(
            &self,
            _hive: RegistryHive,
            _view: RegistryView,
            key: &str,
            value: &str,
        ) -> RegistryValue {
            if key != format!(r"{T3_UNINSTALL_KEY}\T3") {
                return RegistryValue::Missing;
            }
            match value {
                "DisplayName" => RegistryValue::Value("T3 Code".into()),
                "DisplayVersion" => RegistryValue::Value("1.0.0".into()),
                "InstallLocation" => {
                    RegistryValue::Value(self.install_location.to_string_lossy().into_owned())
                }
                "DisplayIcon" => {
                    RegistryValue::Value(self.display_icon.to_string_lossy().into_owned())
                }
                _ => RegistryValue::Missing,
            }
        }

        fn enum_registry_subkeys(
            &self,
            _hive: RegistryHive,
            _view: RegistryView,
            key: &str,
        ) -> Vec<String> {
            if key == T3_UNINSTALL_KEY {
                vec!["T3".into()]
            } else {
                Vec::new()
            }
        }

        fn expand_environment(&self, value: &str) -> String {
            value.replace("%LOCALAPPDATA%", &self.root.to_string_lossy())
        }

        fn file_identity(&self, path: &Path) -> Result<FileIdentity, IdentityError> {
            Ok(FileIdentity {
                canonical_path: path.to_path_buf(),
                volume_serial: 1,
                file_id: 2,
                size: 3,
                last_write_time: 4,
            })
        }

        fn signature(&self, _path: &Path) -> Result<SignatureIdentity, IdentityError> {
            Ok(SignatureIdentity {
                subject: "CN=T3 Tools Inc".into(),
                thumbprint: "83CE931E1E8C4C6FCFE1DDBC20D6FC5BE010FB96".into(),
            })
        }

        fn is_reparse_point(&self, _path: &Path) -> bool {
            false
        }

        fn process_state(&self, _spec: &KnownAppSpec, _install_root: &Path) -> RunningState {
            RunningState::NotRunning
        }

        fn launch(&self, _app: &VerifiedApp) -> Result<u32, LaunchError> {
            Ok(1)
        }
    }

    #[test]
    fn display_icon_parses_quoted_and_unquoted_forms() {
        assert_eq!(
            parse_display_icon(r#""C:\Apps\T3 Code (Beta).exe",0"#),
            Some(PathBuf::from(r"C:\Apps\T3 Code (Beta).exe"))
        );
        assert_eq!(
            parse_display_icon(r"C:\Apps\T3 Code (Beta).exe,0"),
            Some(PathBuf::from(r"C:\Apps\T3 Code (Beta).exe"))
        );
        assert_eq!(
            parse_display_icon(r"C:\Apps\T3, Code (Beta).exe"),
            Some(PathBuf::from(r"C:\Apps\T3, Code (Beta).exe"))
        );
    }

    #[test]
    fn version_key_orders_numeric_components() {
        assert!(version_key("0.1.16") > version_key("0.1.9"));
        assert_eq!(version_key("1.2.3"), vec![1, 2, 3]);
    }

    #[test]
    fn t3_install_root_never_falls_back_to_the_executable_parent() {
        let default = PathBuf::from(r"C:\Users\test\AppData\Local\Programs\t3code");
        let inside = default.join("T3 Code (Beta).exe");
        let outside = PathBuf::from(r"C:\Temp\T3 Code (Beta).exe");
        assert_eq!(
            t3_install_root(None, &inside, Some(default.clone())),
            Some(default.clone())
        );
        assert_eq!(t3_install_root(None, &outside, Some(default.clone())), None);
        assert_eq!(t3_install_root(None, &outside, None), None);
        assert_eq!(
            t3_install_root(Some(PathBuf::from(r"D:\Apps\T3")), &outside, Some(default)),
            Some(PathBuf::from(r"D:\Apps\T3"))
        );
    }

    #[test]
    fn t3_missing_display_icon_falls_back_to_the_default_candidate() {
        let root =
            std::env::temp_dir().join(format!("veyrix-remote-dev-adapters-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let default = root.join("Programs/t3code/T3 Code (Beta).exe");
        fs::create_dir_all(default.parent().unwrap()).unwrap();
        fs::write(&default, b"stub").unwrap();
        let platform = FakePlatform {
            root: root.clone(),
            display_icon: root.join("Elsewhere/T3 Code (Beta).exe"),
            install_location: root.join("Elsewhere"),
        };
        let runtime = PlatformRuntime::new(
            Arc::new(platform),
            ExpectedAppIdentity {
                signer: ExpectedSigner {
                    subject: "CN=NetEase".into(),
                    thumbprints: Vec::new(),
                    require_thumbprint: false,
                },
            },
            ExpectedAppIdentity {
                signer: ExpectedSigner {
                    subject: "CN=T3 Tools Inc".into(),
                    thumbprints: vec!["83CE931E1E8C4C6FCFE1DDBC20D6FC5BE010FB96".into()],
                    require_thumbprint: true,
                },
            },
        );

        match runtime.discover(AppId::T3Code) {
            Discovery::Installed(installation) => assert_eq!(installation.executable, default),
            other => panic!("expected installed default candidate, got {other:?}"),
        }
        fs::remove_dir_all(root).unwrap();
    }
}

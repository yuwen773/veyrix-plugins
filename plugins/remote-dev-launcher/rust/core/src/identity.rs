use crate::model::{AppId, KnownAppSpec};
use std::{
    fmt,
    path::{Component, Path, PathBuf},
};
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub canonical_path: PathBuf,
    pub volume_serial: u32,
    pub file_id: u64,
    pub size: u64,
    pub last_write_time: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureIdentity {
    pub subject: String,
    pub thumbprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpectedSigner {
    pub subject: String,
    pub thumbprints: Vec<String>,
    pub require_thumbprint: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedApp {
    pub app_id: AppId,
    pub executable: PathBuf,
    pub install_root: PathBuf,
    pub file: FileIdentity,
    pub signature: SignatureIdentity,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum IdentityError {
    #[error("path is outside the installation root")]
    PathOutsideInstallRoot,
    #[error("path contains a reparse point")]
    PathReparsePoint,
    #[error("file name does not match the adapter manifest")]
    FileNameMismatch,
    #[error("file does not exist")]
    FileNotFound,
    #[error("file identity changed after verification")]
    FileIdentityChanged,
    #[error("Authenticode signature is missing or untrusted")]
    SignatureUntrusted,
    #[error("signer does not match the adapter manifest")]
    SignerMismatch,
    #[error("identity verification is unavailable on this platform")]
    Unsupported,
    #[error("identity verification failed: {0}")]
    Io(String),
}

pub trait SignatureVerifier {
    fn verify(&self, path: &Path) -> Result<SignatureIdentity, IdentityError>;
}

pub trait FileIdentityProvider {
    fn identity(&self, path: &Path) -> Result<FileIdentity, IdentityError>;
    fn is_reparse_point(&self, path: &Path) -> bool;
}

pub fn verify_app(
    spec: &KnownAppSpec,
    install_root: &Path,
    executable: &Path,
    expected: &ExpectedSigner,
    files: &dyn FileIdentityProvider,
    signatures: &dyn SignatureVerifier,
) -> Result<VerifiedApp, IdentityError> {
    if !path_exists(executable) {
        return Err(IdentityError::FileNotFound);
    }
    if executable.file_name().and_then(|value| value.to_str()) != Some(spec.exe_name) {
        return Err(IdentityError::FileNameMismatch);
    }
    if !is_within_root(executable, install_root) {
        return Err(IdentityError::PathOutsideInstallRoot);
    }
    if files.is_reparse_point(install_root)
        || files.is_reparse_point(executable)
        || has_reparse_ancestor(executable, files)
    {
        return Err(IdentityError::PathReparsePoint);
    }
    let file = files.identity(executable)?;
    if !is_within_root(&file.canonical_path, install_root) {
        return Err(IdentityError::PathOutsideInstallRoot);
    }
    if files.is_reparse_point(&file.canonical_path)
        || has_reparse_ancestor(&file.canonical_path, files)
    {
        return Err(IdentityError::PathReparsePoint);
    }
    let signature = signatures.verify(executable)?;
    verify_signer(&signature, expected)?;
    Ok(VerifiedApp {
        app_id: spec.id,
        executable: file.canonical_path.clone(),
        install_root: install_root.to_path_buf(),
        file,
        signature,
    })
}

pub fn revalidate(
    app: &VerifiedApp,
    expected: &ExpectedSigner,
    files: &dyn FileIdentityProvider,
    signatures: &dyn SignatureVerifier,
) -> Result<(), IdentityError> {
    let file = files.identity(&app.executable)?;
    if file != app.file {
        return Err(IdentityError::FileIdentityChanged);
    }
    if !is_within_root(&file.canonical_path, &app.install_root) {
        return Err(IdentityError::PathOutsideInstallRoot);
    }
    if files.is_reparse_point(&app.install_root)
        || files.is_reparse_point(&app.executable)
        || has_reparse_ancestor(&app.executable, files)
    {
        return Err(IdentityError::PathReparsePoint);
    }
    let signature = signatures.verify(&app.executable)?;
    if signature != app.signature {
        return Err(IdentityError::SignerMismatch);
    }
    verify_signer(&signature, expected)
}

pub fn verify_signer(
    signature: &SignatureIdentity,
    expected: &ExpectedSigner,
) -> Result<(), IdentityError> {
    if !subject_matches(&signature.subject, &expected.subject) {
        return Err(IdentityError::SignerMismatch);
    }
    if expected.require_thumbprint
        && !expected
            .thumbprints
            .iter()
            .any(|value| value.eq_ignore_ascii_case(&signature.thumbprint))
    {
        return Err(IdentityError::SignerMismatch);
    }
    if !expected.require_thumbprint
        && !expected.thumbprints.is_empty()
        && !expected
            .thumbprints
            .iter()
            .any(|value| value.eq_ignore_ascii_case(&signature.thumbprint))
    {
        return Err(IdentityError::SignerMismatch);
    }
    Ok(())
}

fn subject_matches(actual: &str, expected: &str) -> bool {
    let expected = parse_subject(expected);
    if expected.is_empty() {
        return false;
    }
    let actual_components = parse_subject(actual);
    if actual_components.is_empty() {
        let actual = normalize_subject(actual);
        return expected
            .iter()
            .any(|(key, value)| key == "cn" && value == &actual);
    }
    expected.iter().all(|(key, value)| {
        actual_components
            .iter()
            .any(|(candidate_key, candidate_value)| {
                candidate_key == key && candidate_value == value
            })
    })
}

fn parse_subject(value: &str) -> Vec<(String, String)> {
    split_subject_components(value)
        .into_iter()
        .filter_map(|component| {
            let (key, value) = component.split_once('=')?;
            let key = normalize_subject(key);
            let value = normalize_subject(value);
            (!key.is_empty() && !value.is_empty()).then_some((key, value))
        })
        .collect()
}

fn split_subject_components(value: &str) -> Vec<String> {
    let mut components = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in value.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                current.push(character);
            }
            ',' if !quoted => {
                if !current.trim().is_empty() {
                    components.push(current.trim().to_owned());
                }
                current.clear();
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() {
        components.push(current.trim().to_owned());
    }
    let mut merged = Vec::new();
    for component in components {
        if component.contains('=') {
            merged.push(component);
        } else if let Some(previous) = merged.last_mut() {
            previous.push(',');
            previous.push_str(&component);
        }
    }
    merged
}

fn normalize_subject(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '"' && *character != '\'')
        .flat_map(char::to_lowercase)
        .collect()
}

pub fn is_within_root(path: &Path, root: &Path) -> bool {
    let path = normalize_for_compare(path);
    let root = normalize_for_compare(root);
    let path_components = path.components().collect::<Vec<_>>();
    let root_components = root.components().collect::<Vec<_>>();
    if path_components.len() <= root_components.len() {
        return false;
    }
    root_components
        .iter()
        .zip(path_components.iter())
        .all(|(left, right)| component_eq(*left, *right))
}

pub fn has_reparse_ancestor(path: &Path, files: &dyn FileIdentityProvider) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if component_may_be_reparse(component) && files.is_reparse_point(&current) {
            return true;
        }
    }
    false
}

fn component_may_be_reparse(component: Component<'_>) -> bool {
    matches!(component, Component::Normal(_))
}

fn component_eq(left: Component<'_>, right: Component<'_>) -> bool {
    left.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
}

pub fn normalize_for_compare(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            other => output.push(other.as_os_str()),
        }
    }
    output
}

pub fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

pub fn expand_environment(value: &str) -> String {
    #[cfg(windows)]
    {
        windows_expand_environment(value)
    }
    #[cfg(not(windows))]
    {
        let mut output = value.to_owned();
        for (key, value) in std::env::vars() {
            output = output.replace(&format!("%{key}%"), &value);
        }
        output
    }
}

pub fn trim_path_text(value: &str) -> String {
    let value = value.trim();
    let value = value.trim_matches('"').trim();
    value.trim_end_matches(['/', '\\']).to_owned()
}

pub fn path_exists(path: &Path) -> bool {
    path.exists()
}

#[cfg(windows)]
fn windows_expand_environment(value: &str) -> String {
    use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
    let input = value.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let required = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), std::ptr::null_mut(), 0) };
    if required == 0 {
        return value.to_owned();
    }
    let mut output = vec![0u16; required as usize];
    let written =
        unsafe { ExpandEnvironmentStringsW(input.as_ptr(), output.as_mut_ptr(), required) };
    if written == 0 {
        return value.to_owned();
    }
    String::from_utf16_lossy(&output[..written.saturating_sub(1) as usize])
}

#[derive(Clone, Debug, Default)]
pub struct UnsupportedSignatureVerifier;

impl SignatureVerifier for UnsupportedSignatureVerifier {
    fn verify(&self, _path: &Path) -> Result<SignatureIdentity, IdentityError> {
        Err(IdentityError::Unsupported)
    }
}

#[derive(Clone, Debug, Default)]
pub struct StdFileIdentityProvider;

impl FileIdentityProvider for StdFileIdentityProvider {
    fn identity(&self, path: &Path) -> Result<FileIdentity, IdentityError> {
        let canonical_path = std::fs::canonicalize(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                IdentityError::FileNotFound
            } else {
                IdentityError::Io(error.to_string())
            }
        })?;
        let canonical_path = strip_verbatim(canonical_path);
        #[cfg(windows)]
        {
            windows_file_identity(&canonical_path)
        }
        #[cfg(not(windows))]
        {
            let metadata = std::fs::metadata(&canonical_path)
                .map_err(|error| IdentityError::Io(error.to_string()))?;
            let modified = metadata
                .modified()
                .ok()
                .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|value| value.as_secs())
                .unwrap_or_default();
            Ok(FileIdentity {
                canonical_path,
                volume_serial: 0,
                file_id: 0,
                size: metadata.len(),
                last_write_time: modified,
            })
        }
    }

    fn is_reparse_point(&self, path: &Path) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW,
            };
            let path = path
                .as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>();
            let attributes = unsafe { GetFileAttributesW(path.as_ptr()) };
            attributes != u32::MAX && attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        }
        #[cfg(not(windows))]
        {
            std::fs::symlink_metadata(path)
                .map(|metadata| metadata.file_type().is_symlink())
                .unwrap_or(false)
        }
    }
}

#[cfg(windows)]
fn windows_file_identity(path: &Path) -> Result<FileIdentity, IdentityError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_NORMAL,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            GetFileInformationByHandle, OPEN_EXISTING,
        },
    };

    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(IdentityError::Io(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let result = unsafe { GetFileInformationByHandle(handle, &mut info) };
    unsafe {
        CloseHandle(handle);
    }
    if result == 0 {
        return Err(IdentityError::Io(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    Ok(FileIdentity {
        canonical_path: path.to_path_buf(),
        volume_serial: info.dwVolumeSerialNumber,
        file_id: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        size: (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        last_write_time: (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32)
            | u64::from(info.ftLastWriteTime.dwLowDateTime),
    })
}

#[cfg(windows)]
#[derive(Clone, Debug, Default)]
pub struct WindowsSignatureVerifier;

#[cfg(windows)]
impl SignatureVerifier for WindowsSignatureVerifier {
    fn verify(&self, path: &Path) -> Result<SignatureIdentity, IdentityError> {
        windows_authenticode(path)
    }
}

#[cfg(windows)]
fn windows_authenticode(path: &Path) -> Result<SignatureIdentity, IdentityError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        Security::{
            Cryptography::{
                CERT_NAME_SIMPLE_DISPLAY_TYPE, CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
                CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_OBJECT_FILE, CERT_SHA1_HASH_PROP_ID,
                CertCloseStore, CertFreeCertificateContext, CertGetCertificateContextProperty,
                CertGetNameStringW, CryptMsgClose, CryptQueryObject,
            },
            WinTrust::{
                WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
                WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY,
                WTD_UI_NONE, WinVerifyTrust,
            },
        },
    };

    let wide = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut trust_data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    trust_data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
    trust_data.dwUIChoice = WTD_UI_NONE;
    trust_data.fdwRevocationChecks = WTD_REVOKE_NONE;
    trust_data.dwUnionChoice = WTD_CHOICE_FILE;
    trust_data.dwStateAction = WTD_STATEACTION_VERIFY;
    trust_data.Anonymous.pFile = std::ptr::addr_of_mut!(file_info);
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            std::ptr::addr_of_mut!(trust_data).cast(),
        )
    };
    trust_data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            std::ptr::addr_of_mut!(trust_data).cast(),
        );
    }
    if status != 0 {
        return Err(IdentityError::SignatureUntrusted);
    }

    let mut encoding = 0u32;
    let mut content = 0u32;
    let mut format = 0u32;
    let mut store = std::ptr::null_mut();
    let mut message = std::ptr::null_mut();
    let ok = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide.as_ptr().cast(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            &mut encoding,
            &mut content,
            &mut format,
            &mut store,
            &mut message,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(IdentityError::SignatureUntrusted);
    }

    let result = (|| {
        let certificate = unsafe { find_signer_certificate(store, message) }
            .ok_or(IdentityError::SignatureUntrusted)?;
        let subject_length = unsafe {
            CertGetNameStringW(
                certificate,
                CERT_NAME_SIMPLE_DISPLAY_TYPE,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if subject_length <= 1 {
            unsafe {
                CertFreeCertificateContext(certificate);
            }
            return Err(IdentityError::SignatureUntrusted);
        }
        let mut subject = vec![0u16; subject_length as usize];
        let written = unsafe {
            CertGetNameStringW(
                certificate,
                CERT_NAME_SIMPLE_DISPLAY_TYPE,
                0,
                std::ptr::null_mut(),
                subject.as_mut_ptr(),
                subject_length,
            )
        };
        let mut hash_length = 0u32;
        let mut thumbprint = String::new();
        if unsafe {
            CertGetCertificateContextProperty(
                certificate,
                CERT_SHA1_HASH_PROP_ID,
                std::ptr::null_mut(),
                &mut hash_length,
            )
        } != 0
            && hash_length > 0
        {
            let mut hash = vec![0u8; hash_length as usize];
            if unsafe {
                CertGetCertificateContextProperty(
                    certificate,
                    CERT_SHA1_HASH_PROP_ID,
                    hash.as_mut_ptr().cast(),
                    &mut hash_length,
                )
            } != 0
            {
                thumbprint = encode_hex(&hash[..hash_length as usize]);
            }
        }
        unsafe {
            CertFreeCertificateContext(certificate);
        }
        if written == 0 {
            return Err(IdentityError::SignatureUntrusted);
        }
        Ok(SignatureIdentity {
            subject: String::from_utf16_lossy(&subject[..written.saturating_sub(1) as usize]),
            thumbprint,
        })
    })();

    unsafe {
        if !message.is_null() {
            CryptMsgClose(message);
        }
        if !store.is_null() {
            CertCloseStore(store, 0);
        }
    }
    let _ = CloseHandle;
    result
}

#[cfg(windows)]
unsafe fn find_signer_certificate(
    store: windows_sys::Win32::Security::Cryptography::HCERTSTORE,
    message: *mut core::ffi::c_void,
) -> Option<*const windows_sys::Win32::Security::Cryptography::CERT_CONTEXT> {
    use windows_sys::Win32::Security::Cryptography::{
        CERT_FIND_SUBJECT_CERT, CERT_INFO, CMSG_CERT_PARAM, CMSG_SIGNER_CERT_INFO_PARAM,
        CertCompareCertificateName, CertCompareIntegerBlob, CertCreateCertificateContext,
        CertFindCertificateInStore, CertFreeCertificateContext, CryptMsgGetParam,
        PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
    };

    let mut size = 0u32;
    if unsafe {
        CryptMsgGetParam(
            message,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            std::ptr::null_mut(),
            &mut size,
        )
    } == 0
        || size == 0
    {
        return None;
    }
    let units = (size as usize).div_ceil(std::mem::size_of::<usize>());
    let mut signer_info = vec![0usize; units];
    let mut signer_size = size;
    if unsafe {
        CryptMsgGetParam(
            message,
            CMSG_SIGNER_CERT_INFO_PARAM,
            0,
            signer_info.as_mut_ptr().cast(),
            &mut signer_size,
        )
    } == 0
    {
        return None;
    }

    let certificate = unsafe {
        CertFindCertificateInStore(
            store,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            0,
            CERT_FIND_SUBJECT_CERT,
            signer_info.as_ptr().cast(),
            std::ptr::null_mut(),
        )
    };
    if !certificate.is_null() {
        return Some(certificate);
    }

    let signer_info = unsafe { &*signer_info.as_ptr().cast::<CERT_INFO>() };
    for index in 0..16 {
        let mut certificate_size = 0u32;
        if unsafe {
            CryptMsgGetParam(
                message,
                CMSG_CERT_PARAM,
                index,
                std::ptr::null_mut(),
                &mut certificate_size,
            )
        } == 0
            || certificate_size == 0
        {
            break;
        }
        let mut certificate_bytes = vec![0u8; certificate_size as usize];
        if unsafe {
            CryptMsgGetParam(
                message,
                CMSG_CERT_PARAM,
                index,
                certificate_bytes.as_mut_ptr().cast(),
                &mut certificate_size,
            )
        } == 0
        {
            break;
        }
        let candidate = unsafe {
            CertCreateCertificateContext(
                X509_ASN_ENCODING,
                certificate_bytes.as_ptr(),
                certificate_size,
            )
        };
        if candidate.is_null() {
            continue;
        }
        let info = unsafe { (*candidate).pCertInfo };
        if info.is_null() {
            unsafe {
                CertFreeCertificateContext(candidate);
            }
            continue;
        }
        let issuer_matches = unsafe {
            CertCompareCertificateName(
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                &(*info).Issuer,
                &signer_info.Issuer,
            )
        } != 0;
        let serial_matches =
            unsafe { CertCompareIntegerBlob(&(*info).SerialNumber, &signer_info.SerialNumber) }
                != 0;
        if issuer_matches && serial_matches {
            return Some(candidate);
        }
        unsafe {
            CertFreeCertificateContext(candidate);
        }
    }
    None
}

#[cfg(windows)]
fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

impl fmt::Display for SignatureIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} [{}]", self.subject, self.thumbprint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AppId, known_app};
    use std::{fs, path::Path, path::PathBuf};

    struct FixedFiles {
        identity: FileIdentity,
    }

    impl FileIdentityProvider for FixedFiles {
        fn identity(&self, _path: &Path) -> Result<FileIdentity, IdentityError> {
            Ok(self.identity.clone())
        }

        fn is_reparse_point(&self, _path: &Path) -> bool {
            false
        }
    }

    struct FixedSignatures;

    impl SignatureVerifier for FixedSignatures {
        fn verify(&self, _path: &Path) -> Result<SignatureIdentity, IdentityError> {
            Ok(SignatureIdentity {
                subject: "CN=T3 Tools Inc, O=T3 Tools Inc".into(),
                thumbprint: "ABC".into(),
            })
        }
    }

    #[test]
    fn install_root_check_is_case_insensitive_and_rejects_siblings() {
        let root = Path::new(r"D:\Program Files\GameViewer");
        assert!(is_within_root(
            Path::new(r"d:\program files\gameviewer\GameViewer.exe"),
            root
        ));
        assert!(!is_within_root(
            Path::new(r"D:\Program Files\GameViewerEvil\GameViewer.exe"),
            root
        ));
        assert!(!is_within_root(root, root));
    }

    #[test]
    fn display_icon_trimming_handles_quotes_and_trailing_slashes() {
        assert_eq!(trim_path_text("\"D:\\Apps\\UU\\\""), r"D:\Apps\UU");
        assert_eq!(trim_path_text("  D:\\Apps\\UU\\\\ "), r"D:\Apps\UU");
    }

    #[test]
    fn signer_subject_matching_ignores_case_and_spacing() {
        let expected = ExpectedSigner {
            subject: "CN=NetEase (Hangzhou) Network Co., Ltd".into(),
            thumbprints: vec![],
            require_thumbprint: false,
        };
        let signature = SignatureIdentity {
            subject: "CN=\"NetEase (Hangzhou) Network Co., Ltd\", O=NetEase".into(),
            thumbprint: String::new(),
        };
        assert!(verify_signer(&signature, &expected).is_ok());
    }

    #[test]
    fn signer_subject_matching_rejects_lookalikes() {
        let expected = ExpectedSigner {
            subject: "CN=T3 Tools Inc".into(),
            thumbprints: vec![],
            require_thumbprint: false,
        };
        let signature = SignatureIdentity {
            subject: "CN=Evil T3 Tools Inc, O=Evil".into(),
            thumbprint: String::new(),
        };
        assert!(verify_signer(&signature, &expected).is_err());
    }

    #[test]
    fn signer_subject_matching_accepts_a_simple_display_name() {
        let expected = ExpectedSigner {
            subject: "CN=T3 Tools Inc".into(),
            thumbprints: vec![],
            require_thumbprint: false,
        };
        let signature = SignatureIdentity {
            subject: "T3 Tools Inc".into(),
            thumbprint: String::new(),
        };
        assert!(verify_signer(&signature, &expected).is_ok());
    }

    #[test]
    fn canonical_path_must_stay_within_the_install_root() {
        let directory =
            std::env::temp_dir().join(format!("veyrix-remote-dev-identity-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("T3 Code (Beta).exe");
        fs::write(&executable, b"test").unwrap();
        let files = FixedFiles {
            identity: FileIdentity {
                canonical_path: PathBuf::from(r"C:\Windows\System32\T3 Code (Beta).exe"),
                volume_serial: 1,
                file_id: 2,
                size: 4,
                last_write_time: 5,
            },
        };
        let expected = ExpectedSigner {
            subject: "CN=T3 Tools Inc".into(),
            thumbprints: vec![],
            require_thumbprint: false,
        };
        let result = verify_app(
            known_app(AppId::T3Code),
            &directory,
            &executable,
            &expected,
            &files,
            &FixedSignatures,
        );
        assert!(matches!(result, Err(IdentityError::PathOutsideInstallRoot)));
        fs::remove_dir_all(directory).unwrap();
    }
}

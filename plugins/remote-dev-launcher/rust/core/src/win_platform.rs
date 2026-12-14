#![cfg(windows)]

use crate::{
    identity::{
        FileIdentity, FileIdentityProvider, IdentityError, SignatureIdentity, SignatureVerifier,
        StdFileIdentityProvider, VerifiedApp, WindowsSignatureVerifier, is_within_root,
    },
    model::KnownAppSpec,
    platform::{LaunchError, Platform, RegistryHive, RegistryValue, RegistryView, RunningState},
};
use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        },
        Registry::{
            HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY,
            KEY_WOW64_64KEY, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY,
            RRF_SUBKEY_WOW6464KEY, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
        },
        Threading::{
            CREATE_NO_WINDOW, CreateProcessW, OpenProcess, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, STARTUPINFOW,
        },
    },
};

#[derive(Clone, Debug, Default)]
pub struct WindowsPlatform;

impl Platform for WindowsPlatform {
    fn read_registry(
        &self,
        hive: RegistryHive,
        view: RegistryView,
        key: &str,
        value: &str,
    ) -> RegistryValue {
        let hive = hive_handle(hive);
        let key = wide(key);
        let value = wide(value);
        let mut size = 0u32;
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | rrf_view_flag(view);
        let status = unsafe {
            RegGetValueW(
                hive,
                key.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return RegistryValue::Missing;
        }
        if status != 0 {
            return RegistryValue::Error(format!("registry query failed with {status}"));
        }
        let mut buffer = vec![0u16; (size as usize / 2).max(1)];
        let status = unsafe {
            RegGetValueW(
                hive,
                key.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return RegistryValue::Error(format!("registry read failed with {status}"));
        }
        let length = buffer
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(buffer.len());
        RegistryValue::Value(String::from_utf16_lossy(&buffer[..length]))
    }

    fn enum_registry_subkeys(
        &self,
        hive: RegistryHive,
        view: RegistryView,
        key: &str,
    ) -> Vec<String> {
        let mut output = Vec::new();
        let hive = hive_handle(hive);
        let key = wide(key);
        let mut handle: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                hive,
                key.as_ptr(),
                0,
                KEY_READ | view_flag(view),
                &mut handle,
            )
        };
        if status != 0 {
            return output;
        }
        let mut index = 0u32;
        loop {
            let mut name = vec![0u16; 256];
            let mut length = name.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    handle,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status != 0 {
                break;
            }
            output.push(String::from_utf16_lossy(&name[..length as usize]));
            index += 1;
        }
        unsafe {
            RegCloseKey(handle);
        }
        output
    }

    fn expand_environment(&self, value: &str) -> String {
        crate::identity::expand_environment(value)
    }

    fn file_identity(&self, path: &Path) -> Result<FileIdentity, IdentityError> {
        StdFileIdentityProvider.identity(path)
    }

    fn signature(&self, path: &Path) -> Result<SignatureIdentity, IdentityError> {
        WindowsSignatureVerifier.verify(path)
    }

    fn is_reparse_point(&self, path: &Path) -> bool {
        StdFileIdentityProvider.is_reparse_point(path)
    }

    fn process_state(&self, spec: &KnownAppSpec, install_root: &Path) -> RunningState {
        let current_sid = current_user_sid();
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return RunningState::UnknownPath;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut unknown = false;
        let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while has_entry {
            let name = String::from_utf16_lossy(
                &entry.szExeFile[..entry
                    .szExeFile
                    .iter()
                    .position(|value| *value == 0)
                    .unwrap_or(entry.szExeFile.len())],
            );
            if name.eq_ignore_ascii_case(spec.exe_name) {
                match process_image_path(entry.th32ProcessID) {
                    Some(path) if is_within_root(&path, install_root) => {
                        let same_user = match (
                            current_sid.as_deref(),
                            process_user_sid(entry.th32ProcessID),
                        ) {
                            (Some(current), Some(candidate)) => current == candidate,
                            _ => {
                                unknown = true;
                                false
                            }
                        };
                        if same_user {
                            unsafe {
                                CloseHandle(snapshot);
                            }
                            return RunningState::Running;
                        }
                    }
                    Some(_) => {}
                    None => unknown = true,
                }
            }
            has_entry = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        unsafe {
            CloseHandle(snapshot);
        }
        if unknown {
            RunningState::UnknownPath
        } else {
            RunningState::NotRunning
        }
    }

    fn launch(&self, app: &VerifiedApp) -> Result<u32, LaunchError> {
        let application = wide(app.executable.as_os_str());
        let working_directory = wide(app.install_root.as_os_str());
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let created = unsafe {
            CreateProcessW(
                application.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_NO_WINDOW,
                std::ptr::null(),
                working_directory.as_ptr(),
                &startup,
                &mut process,
            )
        };
        if created == 0 {
            return Err(LaunchError::ProcessCreate(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let pid = process.dwProcessId;
        unsafe {
            CloseHandle(process.hThread);
            CloseHandle(process.hProcess);
        }
        Ok(pid)
    }
}

fn hive_handle(hive: RegistryHive) -> HKEY {
    match hive {
        RegistryHive::LocalMachine => HKEY_LOCAL_MACHINE,
        RegistryHive::CurrentUser => HKEY_CURRENT_USER,
    }
}

fn view_flag(view: RegistryView) -> u32 {
    match view {
        RegistryView::Native => KEY_WOW64_64KEY,
        RegistryView::Wow6432 => KEY_WOW64_32KEY,
    }
}

fn rrf_view_flag(view: RegistryView) -> u32 {
    match view {
        RegistryView::Native => RRF_SUBKEY_WOW6464KEY,
        RegistryView::Wow6432 => RRF_SUBKEY_WOW6432KEY,
    }
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}

fn process_image_path(pid: u32) -> Option<PathBuf> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = vec![0u16; 32768];
    let mut size = buffer.len() as u32;
    let result = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
    unsafe {
        CloseHandle(handle);
    }
    if result == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(
        &buffer[..size as usize],
    )))
}

pub fn current_user_sid() -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::TOKEN_QUERY,
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let sid = token_user_sid(token);
    unsafe {
        CloseHandle(token);
    }
    sid
}

fn process_user_sid(pid: u32) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::TOKEN_QUERY,
        System::Threading::{OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
    };

    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut token: HANDLE = std::ptr::null_mut();
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    unsafe {
        CloseHandle(process);
    }
    if opened == 0 {
        return None;
    }
    let sid = token_user_sid(token);
    unsafe {
        CloseHandle(token);
    }
    sid
}

fn token_user_sid(token: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_USER, TokenUser,
        },
    };

    let mut length = 0u32;
    unsafe {
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut length);
    }
    if length == 0 {
        return None;
    }
    let mut buffer = vec![0u8; length as usize];
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    };
    if result == 0 {
        return None;
    }
    let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
    let mut string_sid = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut string_sid) } == 0 {
        return None;
    }
    let mut length = 0usize;
    while unsafe { *string_sid.add(length) } != 0 {
        length += 1;
    }
    let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(string_sid, length) });
    unsafe {
        LocalFree(string_sid.cast());
    }
    Some(sid)
}

#[cfg(test)]
mod tests {
    #[test]
    fn current_user_sid_is_available() {
        let sid = super::current_user_sid().expect("current user SID");
        assert!(sid.starts_with("S-1-5-"));
    }

    #[test]
    fn process_user_sid_matches_the_current_user() {
        let current = super::current_user_sid().expect("current user SID");
        let process =
            super::process_user_sid(std::process::id()).expect("current process user SID");
        assert_eq!(current, process);
    }
}

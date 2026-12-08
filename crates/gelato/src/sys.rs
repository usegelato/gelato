//! The Win32 calls gelato needs that have no safe wrapper: the only module allowed `unsafe`.
#![allow(unsafe_code)]

use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateMutexW, INFINITE, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW, ReleaseMutex, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{IShellLinkW, IsUserAnAdmin, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::{HSTRING, Interface, PWSTR, w};

/// Tells running programs (Explorer, terminals) that environment variables changed.
pub fn broadcast_environment_change() {
    // SAFETY: the lParam is a static NUL-terminated string; no result is read.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w!("Environment").as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            5000,
            None,
        );
    }
}

/// A named mutex held until dropped: shared with other processes (gelato's manifest scripts take
/// the same one), and re-entrant on the thread that holds it, like every Windows mutex.
/// Not `Send`: only the thread that took a mutex can release it.
pub struct NamedLock(HANDLE);

impl NamedLock {
    /// Waits for the mutex `name` (such as `Local\gelato-environment`), creating it if needed.
    /// One abandoned by a process that died holding it is taken over.
    pub fn acquire(name: &str) -> Result<Self> {
        // SAFETY: the name is a valid NUL-terminated wide string for the call's duration; the
        // handle is closed by `Drop`.
        let handle = unsafe { CreateMutexW(None, false, &HSTRING::from(name)) }
            .with_context(|| format!("can't create the lock {name}"))?;
        // SAFETY: `handle` is a valid mutex handle owned by this guard.
        let wait = unsafe { WaitForSingleObject(handle, INFINITE) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            // SAFETY: closing the handle this function opened.
            unsafe {
                let _ = CloseHandle(handle);
            }
            anyhow::bail!("can't take the lock {name}");
        }
        Ok(Self(handle))
    }
}

impl Drop for NamedLock {
    fn drop(&mut self) {
        // SAFETY: this thread owns the mutex (taken in `acquire`); the handle is valid until
        // closed here.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Whether gelato runs with administrator rights (elevated), as scripts' `is_admin` sees it.
/// `GELATO_TEST_ELEVATED` (`0` or `1`) overrides it, so tests behave the same on CI runners,
/// which are elevated.
#[must_use]
pub fn is_elevated() -> bool {
    if let Ok(value) = std::env::var("GELATO_TEST_ELEVATED") {
        return value == "1";
    }
    // SAFETY: no arguments; it only reads the process token.
    unsafe { IsUserAnAdmin().as_bool() }
}

/// Writes a `.lnk` shortcut through the Shell, so Windows (and taskbar pinning) treat it
/// like any other.
pub fn create_shortcut(
    link: &Path,
    target: &Path,
    args: Option<&str>,
    icon: Option<&Path>,
) -> Result<()> {
    // SAFETY: plain COM calls on an object this function owns; strings are owned HSTRINGs
    // that outlive the calls.
    unsafe {
        // Already initialized on this thread is fine; anything else surfaces below.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        shell_link.SetPath(&HSTRING::from(target.as_os_str()))?;
        if let Some(dir) = target.parent() {
            shell_link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        if let Some(args) = args {
            shell_link.SetArguments(&HSTRING::from(args))?;
        }
        if let Some(icon) = icon {
            shell_link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        }
        shell_link
            .cast::<IPersistFile>()?
            .Save(&HSTRING::from(link.as_os_str()), true)?;
    }
    Ok(())
}

/// Whether two paths name the same file, as two hard links of one file do.
pub fn same_file(a: &Path, b: &Path) -> Result<bool> {
    Ok(file_id(a)? == file_id(b)?)
}

/// The volume and file index that identify a file, whatever name it is opened by.
fn file_id(path: &Path) -> Result<(u32, u64)> {
    let file =
        std::fs::File::open(path).with_context(|| format!("can't open {}", path.display()))?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open while `file` lives; `info` is a valid out-parameter.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &raw mut info) }
        .with_context(|| format!("can't identify {}", path.display()))?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber, index))
}

/// Running processes whose executable lies under `dir`.
pub fn processes_under(dir: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let prefix = format!("{}\\", dir.display()).to_lowercase();
    let mut found = Vec::new();
    // SAFETY: the snapshot handle is closed below; PROCESSENTRY32W is sized as the API needs.
    unsafe {
        let snapshot =
            CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).context("can't list processes")?;
        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).expect("small struct"),
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &raw mut entry).is_ok();
        while more {
            if let Some(path) = image_path(entry.th32ProcessID)
                && path.to_string_lossy().to_lowercase().starts_with(&prefix)
            {
                found.push((entry.th32ProcessID, path));
            }
            more = Process32NextW(snapshot, &raw mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    Ok(found)
}

fn image_path(pid: u32) -> Option<PathBuf> {
    // SAFETY: the handle is closed before returning; the buffer length is passed in and out.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = u32::try_from(buf.len()).expect("small buffer");
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &raw mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

#[cfg(test)]
mod tests {
    /// Harmless: running programs just re-read the user environment (every real install does
    /// this). End-to-end tests skip it, so it is exercised here.
    #[test]
    fn broadcasting_an_environment_change_returns() {
        super::broadcast_environment_change();
    }

    /// The answer depends on how the tests run (CI runners are elevated); it must just answer,
    /// and agree with what PowerShell's `is_admin` says.
    #[test]
    fn tells_whether_it_is_elevated() {
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
            ])
            .output()
            .unwrap();
        let is_admin = String::from_utf8_lossy(&output.stdout).trim() == "True";
        assert_eq!(super::is_elevated(), is_admin);
    }

    #[test]
    fn hard_links_are_the_same_file_and_copies_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "x").unwrap();
        std::fs::hard_link(&file, dir.path().join("link.txt")).unwrap();
        std::fs::copy(&file, dir.path().join("copy.txt")).unwrap();
        assert!(super::same_file(&file, &dir.path().join("link.txt")).unwrap());
        assert!(!super::same_file(&file, &dir.path().join("copy.txt")).unwrap());
        assert!(super::same_file(&file, &dir.path().join("missing.txt")).is_err());
    }

    #[test]
    fn finds_its_own_process() {
        let exe = std::env::current_exe().unwrap();
        let found = super::processes_under(exe.parent().unwrap()).unwrap();
        assert!(
            found
                .iter()
                .any(|(pid, path)| *pid == std::process::id() && *path == exe)
        );
    }
}

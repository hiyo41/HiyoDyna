use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "HiyoDyna";
const ERROR_SUCCESS: u32 = 0;

pub(crate) fn normalize_path(value: &str) -> String {
    let trimmed = value.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(trimmed);
    unquoted.replace('/', "\\").to_ascii_lowercase()
}

pub(crate) fn matches_target(value: &str, target: &Path) -> bool {
    normalize_path(value) == normalize_path(&target.to_string_lossy())
}

pub(crate) fn autostart_target() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    Some(choose_target(installed_exe(), &current))
}

pub(crate) fn is_enabled() -> bool {
    let Some(target) = autostart_target() else {
        return false;
    };
    match read_value() {
        Ok(Some(value)) => matches_target(&value, &target),
        Ok(None) => false,
        Err(error) => {
            crate::debug_log::warning!("autostart", "could not read autostart state: {error}");
            false
        }
    }
}

pub(crate) fn set_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        let target = autostart_target().ok_or("Could not resolve the HiyoDyna executable")?;
        write_value(&format_value(&target))
    } else {
        delete_value()
    }
}

pub(crate) fn toggle() -> Result<bool, String> {
    // A failed read must not be treated as "disabled": overwriting the
    // value would silently clobber an existing autostart entry.
    let enabled = match read_value() {
        Ok(Some(value)) => {
            let target = autostart_target().ok_or("Could not resolve the HiyoDyna executable")?;
            !matches_target(&value, &target)
        }
        Ok(None) => true,
        Err(error) => return Err(error),
    };
    set_enabled(enabled)?;
    Ok(enabled)
}

fn choose_target(installed: Option<PathBuf>, current: &Path) -> PathBuf {
    // Registration must launch the binary the user is actually running. The
    // installed copy is only a fallback for cargo target builds, which are not
    // a sensible autostart target.
    if crate::update::is_dev_build_path(current) {
        installed.unwrap_or_else(|| current.to_path_buf())
    } else {
        current.to_path_buf()
    }
}

fn installed_exe() -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("Programs")
        .join("HiyoDyna")
        .join("HiyoDyna.exe");
    path.is_file().then_some(path)
}

fn format_value(target: &Path) -> String {
    format!("\"{}\"", target.display())
}

/// Word count for the `ERROR_MORE_DATA` retry buffer, capped so a
/// corrupt or hostile registry value cannot force a multi-gigabyte
/// allocation on every autostart check.
fn retry_buffer_words(size_bytes: u32) -> Option<usize> {
    let needed = size_bytes as usize / 2 + 1;
    (needed <= 64 * 1024 + 1).then_some(needed)
}

fn read_value() -> Result<Option<String>, String> {
    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    let mut buffer: Box<[u16]> = vec![0; 1024].into_boxed_slice();
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: The pointers are valid for the duration of the call and the buffer is writable.
    let mut status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status == ERROR_MORE_DATA {
        // The existing value is longer than the default buffer (a long
        // install path); retry with the size the registry reported instead of
        // reporting autostart as off. The reported size is capped: it is
        // attacker/corruption-controlled input to an allocation.
        let Some(needed) = retry_buffer_words(size) else {
            return Err(format!(
                "autostart value is unexpectedly large ({size} bytes)"
            ));
        };
        buffer = vec![0; needed].into_boxed_slice();
        size = (buffer.len() * 2) as u32;
        // SAFETY: The pointers are valid for the duration of the call and the buffer is writable.
        status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                subkey.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
    }
    match status {
        ERROR_SUCCESS => {
            let characters = (size as usize / 2).min(buffer.len());
            let end = buffer[..characters]
                .iter()
                .position(|&value| value == 0)
                .unwrap_or(characters);
            Ok(Some(String::from_utf16_lossy(&buffer[..end])))
        }
        ERROR_FILE_NOT_FOUND => Ok(None),
        other => Err(format!("RegGetValueW failed (Windows error {other})")),
    }
}

fn write_value(value: &str) -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    let data = wide(value);
    let bytes = (data.len() * 2) as u32;
    // SAFETY: The pointers are valid for the duration of the call.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            data.as_ptr().cast(),
            bytes,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("RegSetKeyValueW failed (Windows error {status})"))
    }
}

fn delete_value() -> Result<(), String> {
    let subkey = wide(RUN_KEY);
    let name = wide(VALUE_NAME);
    // SAFETY: The pointers are valid for the duration of the call.
    let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, subkey.as_ptr(), name.as_ptr()) };
    if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "RegDeleteKeyValueW failed (Windows error {status})"
        ))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::{choose_target, format_value, matches_target, normalize_path, retry_buffer_words};
    use std::path::{Path, PathBuf};

    #[test]
    fn normalizes_windows_paths() {
        assert_eq!(
            normalize_path("\"C:/Program Files/HiyoDyna/HiyoDyna.exe\""),
            "c:\\program files\\hiyodyna\\hiyodyna.exe"
        );
    }

    #[test]
    fn matches_only_the_target_path() {
        let target = Path::new("C:\\Apps\\HiyoDyna.exe");
        assert!(matches_target("\"c:/apps/hiyodyna.exe\"", target));
        assert!(!matches_target("C:\\Other\\HiyoDyna.exe", target));
    }

    #[test]
    fn prefers_the_running_executable_except_for_cargo_builds() {
        let installed =
            PathBuf::from("C:\\Users\\me\\AppData\\Local\\Programs\\HiyoDyna\\HiyoDyna.exe");
        let development = Path::new("C:\\Repo\\target\\release\\hiyodyna.exe");
        assert_eq!(
            choose_target(Some(installed.clone()), development),
            installed
        );
        assert_eq!(choose_target(None, development), development);
        let portable = Path::new("D:\\Portable\\HiyoDyna.exe");
        assert_eq!(choose_target(Some(installed), portable), portable);
    }

    #[test]
    fn target_triple_builds_use_the_installed_autostart_copy() {
        let installed = PathBuf::from(r"C:\Apps\HiyoDyna.exe");
        for current in [
            r"C:\Repo\target\x86_64-pc-windows-msvc\release\hiyodyna.exe",
            r"C:\Repo\target\x86_64-pc-windows-gnu\debug\hiyodyna.exe",
        ] {
            assert_eq!(
                choose_target(Some(installed.clone()), Path::new(current)),
                installed
            );
        }
        let portable = Path::new(r"C:\Portable\target\custom-folder\release\HiyoDyna.exe");
        assert_eq!(choose_target(Some(installed), portable), portable);
    }

    #[test]
    fn retry_buffer_words_caps_oversized_registry_value() {
        assert_eq!(retry_buffer_words(2048), Some(1025));
        assert_eq!(retry_buffer_words(2 * 65536), Some(65537));
        assert_eq!(retry_buffer_words(2 * 65537), None);
        assert_eq!(retry_buffer_words(u32::MAX), None);
    }

    #[test]
    fn quotes_the_run_value() {
        assert_eq!(
            format_value(Path::new("C:\\Apps\\Hiyo Dyna.exe")),
            "\"C:\\Apps\\Hiyo Dyna.exe\""
        );
    }
}

//! Errors worth remembering: a small in-memory ring of what went wrong
//! this run, with repeats counted instead of kept twice. The About
//! page shows the latest few, so a bug report can paste them; the
//! messages are HiyoDyna's own plain words, never user data. Each new
//! trouble is also written to the debug log at ERROR level (with the
//! source location), so the record survives a crash; repeats only
//! bump the count, which keeps a persistently failing poll from
//! flooding either place.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// How many of the latest troubles are kept: enough to see a pattern,
/// too few to matter in memory.
const MAX_TROUBLES: usize = 32;

struct Trouble {
    at: Instant,
    epoch_millis: u128,
    what: String,
    times: u32,
    file: String,
    line: u32,
}

static TROUBLES: Mutex<VecDeque<Trouble>> = Mutex::new(VecDeque::new());

fn lock() -> std::sync::MutexGuard<'static, VecDeque<Trouble>> {
    TROUBLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Notes that something went wrong this run, recording the caller's
/// location so the debug log line points at the failing site.
#[track_caller]
pub(crate) fn trouble(what: &str) {
    note(what, std::panic::Location::caller());
}

fn note(what: &str, at: &std::panic::Location<'_>) {
    let is_new = add(&mut lock(), what, at);
    if is_new {
        // The message already names the failing site; log_fmt (not the
        // error! macro) keeps report.rs's own location out of the line.
        crate::debug_log::log_fmt(
            crate::debug_log::Level::Error,
            "report",
            format_args!("{what} at={}:{}", at.file(), at.line()),
        );
    }
}

/// `what` noted in `troubles` (`trouble`'s list, or a test's own).
/// Returns whether the entry is new (repeats anywhere in the ring are
/// counted and moved to the back instead of duplicated).
fn add(troubles: &mut VecDeque<Trouble>, what: &str, at: &std::panic::Location<'_>) -> bool {
    let now = Instant::now();
    let epoch_millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    if let Some(index) = troubles.iter().position(|trouble| trouble.what == what) {
        if let Some(mut existing) = troubles.remove(index) {
            existing.at = now;
            existing.epoch_millis = epoch_millis;
            existing.times += 1;
            troubles.push_back(existing);
        }
        return false;
    }
    if troubles.len() >= MAX_TROUBLES {
        troubles.pop_front();
    }
    troubles.push_back(Trouble {
        at: now,
        epoch_millis,
        what: what.to_owned(),
        times: 1,
        file: at.file().to_owned(),
        line: at.line(),
    });
    true
}

fn ago_text(at: Instant) -> String {
    let ago = lasted(at.elapsed().as_secs());
    if ago.starts_with("under") {
        "just now".to_owned()
    } else {
        format!("{ago} ago")
    }
}

/// The noted troubles, oldest first: "just now: X (3 times)".
/// Test-only: production reports use `detailed`/`full_diagnostics`.
#[cfg(test)]
fn told(troubles: &VecDeque<Trouble>) -> Vec<String> {
    troubles
        .iter()
        .map(|trouble| {
            let ago = ago_text(trouble.at);
            if trouble.times > 1 {
                format!("{ago}: {} ({} times)", trouble.what, trouble.times)
            } else {
                format!("{ago}: {}", trouble.what)
            }
        })
        .collect()
}

/// Runs the closure if the thread it lives on unwinds from a panic, so a
/// worker that stops on an error is noted instead of vanishing silently.
pub(crate) struct OnPanic<F: FnMut()>(pub F);

impl<F: FnMut()> Drop for OnPanic<F> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            (self.0)();
        }
    }
}

/// Every retained trouble with its absolute (UTC) time, relative age,
/// occurrence count, and source location, scrubbed of the user's
/// folder and name, whatever Windows handed over.
fn detailed() -> Vec<String> {
    let list = lock();
    let lines: Vec<String> = list
        .iter()
        .map(|trouble| {
            let iso = crate::debug_log::format_epoch(
                (trouble.epoch_millis / 1000) as u64,
                (trouble.epoch_millis % 1000) as u32,
            );
            let ago = ago_text(trouble.at);
            let count = if trouble.times > 1 {
                format!(" ({} times)", trouble.times)
            } else {
                String::new()
            };
            format!(
                "{iso} {ago}: {}{count} at {}:{}",
                trouble.what, trouble.file, trouble.line
            )
        })
        .collect();
    drop(list);
    scrub_lines(&lines)
}

/// The machine and session facts a bug report needs before the error
/// list: app/OS/CPU/display/GPU identity, executable path, and the
/// debug log's own configuration and counters. Scrubbed of the user's
/// folder and name (the executable path loses the user's folder).
pub(crate) fn system_info() -> Vec<String> {
    let exe = std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "<unknown>".to_owned());
    let cpus = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(0);
    let stats = crate::debug_log::stats();
    let mut lines = vec![
        format!(
            "app=HiyoDyna version={} pid={} uptime_s={}",
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            crate::debug_log::uptime_secs(),
        ),
        format!(
            "os={} arch={} cpus={cpus} exe={exe}",
            std::env::consts::OS,
            std::env::consts::ARCH,
        ),
    ];
    #[cfg(windows)]
    lines.push(format!(
        "windows={} display={} gpu={}",
        windows_product(),
        display_summary(),
        crate::gpu_surface::primary_adapter_description().unwrap_or_else(|| "unknown".to_owned()),
    ));
    lines.push(format!(
        "log {} {} lines={} bytes={} dropped={} rotations={} write_failures={}",
        crate::debug_log::config_summary(),
        crate::debug_log::log_files_info(),
        stats.lines,
        stats.bytes,
        stats.dropped,
        stats.rotations,
        stats.write_failures,
    ));
    scrub_lines(&lines)
}

/// The full copy-pasteable report for the About page: `system_info`
/// plus every retained trouble with counts and locations.
pub(crate) fn full_diagnostics() -> Vec<String> {
    let mut lines = vec!["Diagnostics:".to_owned()];
    lines.extend(system_info());
    let errors = detailed();
    if !errors.is_empty() {
        let total: u32 = lock().iter().map(|trouble| trouble.times).sum();
        lines.push(format!(
            "Errors this run ({} unique, {total} occurrences):",
            errors.len()
        ));
        lines.extend(errors);
    }
    lines
}

fn scrub_lines(lines: &[String]) -> Vec<String> {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    // The 8.3 short form (ADMINI~1) occurs in paths Windows returns
    // shortened; scrub it as a profile needle too.
    let short = crate::debug_log::short_profile_path(&profile);
    lines
        .iter()
        .map(|line| {
            let line = scrub(line, &profile, &user);
            if short.is_empty() {
                line
            } else {
                scrub(&line, &short, "")
            }
        })
        .collect()
}

#[cfg(windows)]
fn windows_product() -> String {
    let name = registry_string("ProductName");
    let display = registry_string("DisplayVersion");
    let build = registry_string("CurrentBuildNumber");
    let mut parts: Vec<String> = Vec::new();
    for part in [name, display, build] {
        if !part.trim().is_empty() {
            parts.push(part);
        }
    }
    if parts.is_empty() {
        "unknown".to_owned()
    } else {
        parts.join(" ")
    }
}

#[cfg(windows)]
fn registry_string(value_name: &str) -> String {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }
    let subkey = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let name = wide(value_name);
    let mut buffer: Box<[u16]> = vec![0; 512].into_boxed_slice();
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: subkey/name outlive the call, the buffer is writable, and
    // `size` is HiyoDyna-owned storage the call fills with the byte count.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return String::new();
    }
    let characters = (size as usize / 2).min(buffer.len());
    let end = buffer[..characters]
        .iter()
        .position(|&value| value == 0)
        .unwrap_or(characters);
    String::from_utf16_lossy(&buffer[..end])
}

#[cfg(windows)]
fn display_summary() -> String {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CMONITORS, SM_CXSCREEN, SM_CYSCREEN,
    };
    // SAFETY: metric queries only read session display state.
    let (width, height, monitors, dpi) = unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN),
            GetSystemMetrics(SM_CYSCREEN),
            GetSystemMetrics(SM_CMONITORS),
            GetDpiForSystem(),
        )
    };
    format!("monitors={monitors} primary={width}x{height} system_dpi={dpi}")
}

/// `text` without the user's folder (as `%USERPROFILE%`) and name (as
/// `%USERNAME%`), whatever their letters' case. A name shorter than
/// three letters is left: it would be found inside other words.
pub(crate) fn scrub(text: &str, profile: &str, user: &str) -> String {
    fn without(text: &str, needle: &str, replacement: &str) -> String {
        if needle.is_empty() {
            return text.to_owned();
        }
        let lower = text.to_lowercase();
        let needle_lower = needle.to_lowercase();
        // Lower-casing may change a letter's length; then byte positions
        // in `lower` do not line up with `text`, so leave the text alone.
        if lower.len() != text.len() || !lower.contains(&needle_lower) {
            return text.to_owned();
        }
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        while let Some(at) = lower[from..].find(&needle_lower) {
            out.push_str(&text[from..from + at]);
            out.push_str(replacement);
            from += at + needle_lower.len();
        }
        out.push_str(&text[from..]);
        out
    }
    let text = without(text, profile.trim_end_matches(['\\', '/']), "%USERPROFILE%");
    if user.chars().count() < 3 {
        return text;
    }
    without(&text, user, "%USERNAME%")
}

/// "3 h 12 min", "12 min", "under a minute".
fn lasted(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60) {
        (0, 0) => "under a minute".into(),
        (0, minutes) => format!("{minutes} min"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_on_panic_guard_notes_a_worker_that_stops_on_an_error() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let busy = Arc::new(AtomicBool::new(true));
        let mark = busy.clone();
        let worker = std::thread::spawn(move || {
            let _gone = OnPanic(|| mark.store(false, Ordering::Release));
            panic!("a worker's own error");
        });
        assert!(worker.join().is_err());
        assert!(!busy.load(Ordering::Acquire));
        // One that ends as it should is left to clear its own, as it always did.
        let mark = busy.clone();
        busy.store(true, Ordering::Release);
        std::thread::spawn(move || {
            let _gone = OnPanic(|| mark.store(false, Ordering::Release));
        })
        .join()
        .unwrap();
        assert!(busy.load(Ordering::Acquire));
    }

    #[test]
    fn troubles_are_the_latest_few_and_the_same_again_is_counted() {
        let here = std::panic::Location::caller();
        let mut list = std::collections::VecDeque::new();
        for _ in 0..3 {
            add(&mut list, "Test: the same", here);
        }
        for number in 0..MAX_TROUBLES {
            add(&mut list, &format!("Test: number {number}"), here);
        }
        let noted = told(&list);
        assert_eq!(noted.len(), MAX_TROUBLES);
        assert_eq!(noted[0], "just now: Test: number 0");
        add(&mut list, "Test: again", here);
        add(&mut list, "Test: again", here);
        assert_eq!(noted[0], "just now: Test: number 0");
        assert_eq!(
            told(&list).last().unwrap(),
            "just now: Test: again (2 times)"
        );
        // A non-consecutive repeat is counted and moved to the back,
        // not duplicated or evicting another entry.
        let before = list.len();
        add(&mut list, "Test: number 5", here);
        assert_eq!(list.len(), before);
        assert_eq!(
            told(&list).last().unwrap(),
            "just now: Test: number 5 (2 times)"
        );
    }

    #[test]
    fn system_info_and_full_report_carry_the_essentials_without_the_user() {
        let info = system_info();
        assert!(info.len() >= 3, "system info lines: {info:?}");
        assert!(
            info[0].contains("app=HiyoDyna version="),
            "version line: {}",
            info[0]
        );
        assert!(info[1].contains("os="), "os line: {}", info[1]);
        let report = full_diagnostics();
        assert_eq!(report[0], "Diagnostics:");
        assert!(
            report.iter().any(|line| line.contains("log ")),
            "report must describe the debug log: {report:?}"
        );
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        if profile.len() >= 3 {
            assert!(
                report.iter().all(|line| !line.contains(&profile)),
                "profile path leaked into the report: {report:?}"
            );
        }
    }

    #[test]
    fn the_users_folder_and_name_never_leave() {
        let profile = r"C:\Users\Budi Santoso";
        let scrubbed = scrub(
            r"c:\users\budi santoso\AppData\Local\HiyoDyna\auto-update.log, by BUDI SANTOSO",
            profile,
            "Budi Santoso",
        );
        assert_eq!(
            scrubbed,
            r"%USERPROFILE%\AppData\Local\HiyoDyna\auto-update.log, by %USERNAME%"
        );
        // A two-letter name is left alone (it is inside other words), the folder still goes.
        assert_eq!(
            scrub(r"C:\Users\al\x and also normal", r"C:\Users\al\", "al"),
            r"%USERPROFILE%\x and also normal"
        );
        assert_eq!(scrub("nothing here", "", ""), "nothing here");
    }
}

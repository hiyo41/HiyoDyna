//! Errors worth remembering: a small in-memory ring of what went wrong
//! this run, with consecutive repeats counted instead of kept twice. The
//! About page shows the latest few, so a bug report can paste them; the
//! messages are HiyoDyna's own plain words, never user data.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

/// How many of the latest troubles are kept: enough to see a pattern,
/// too few to matter in memory.
const MAX_TROUBLES: usize = 8;

struct Trouble {
    at: Instant,
    what: String,
    times: u32,
}

static TROUBLES: Mutex<VecDeque<Trouble>> = Mutex::new(VecDeque::new());

fn lock() -> std::sync::MutexGuard<'static, VecDeque<Trouble>> {
    TROUBLES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Notes that something went wrong this run.
pub(crate) fn trouble(what: &str) {
    add(&mut lock(), what);
}

/// `what` noted in `troubles` (`trouble`'s list, or a test's own).
fn add(troubles: &mut VecDeque<Trouble>, what: &str) {
    let now = Instant::now();
    if let Some(last) = troubles.back_mut().filter(|last| last.what == what) {
        last.at = now;
        last.times += 1;
        return;
    }
    if troubles.len() >= MAX_TROUBLES {
        troubles.pop_front();
    }
    troubles.push_back(Trouble {
        at: now,
        what: what.to_owned(),
        times: 1,
    });
}

/// The troubles noted, oldest first: "just now: X (3 times)".
pub(crate) fn troubles() -> Vec<String> {
    told(&lock())
}

/// `troubles` as `troubles` tells them.
fn told(troubles: &VecDeque<Trouble>) -> Vec<String> {
    troubles
        .iter()
        .map(|trouble| {
            let ago = lasted(trouble.at.elapsed().as_secs());
            let ago = if ago.starts_with("under") {
                "just now".to_owned()
            } else {
                format!("{ago} ago")
            };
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

/// The troubles as the About page shows them: scrubbed of the user's
/// folder and name, whatever Windows handed over.
pub(crate) fn diagnostics() -> Vec<String> {
    let profile = std::env::var("USERPROFILE").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    troubles()
        .iter()
        .map(|line| scrub(line, &profile, &user))
        .collect()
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
        let mut list = std::collections::VecDeque::new();
        for _ in 0..3 {
            add(&mut list, "Test: the same");
        }
        for number in 0..MAX_TROUBLES {
            add(&mut list, &format!("Test: number {number}"));
        }
        let noted = told(&list);
        assert_eq!(noted.len(), MAX_TROUBLES);
        assert_eq!(noted[0], "just now: Test: number 0");
        add(&mut list, "Test: again");
        add(&mut list, "Test: again");
        assert_eq!(noted[0], "just now: Test: number 0");
        assert_eq!(
            told(&list).last().unwrap(),
            "just now: Test: again (2 times)"
        );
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

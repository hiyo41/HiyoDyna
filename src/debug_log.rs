//! Bounded on-disk debug log (`%LOCALAPPDATA%\HiyoDyna\debug.log`).
//!
//! Every line is self-describing, so a copied log explains itself without
//! this binary: `[<UTC ISO8601> +<seconds since start>s #<sequence>
//! <LEVEL> <thread>] [<category>] <message>`. Messages are single-line
//! `key=value` text, scrubbed of the user's profile folder and user name,
//! and truncated past [`MAX_LINE_BYTES`]. Privacy rule for callers: never
//! log media titles, lyric text, search queries, or other user content —
//! lengths and counts only.
//!
//! Levels run `ERROR < WARN < INFO < DEBUG < TRACE`. The default is
//! `INFO` in release and `DEBUG` in debug builds. `HIYODYNA_LOG_LEVEL`
//! takes a level (`debug`, `off`, ...) or per-category filters
//! (`render=trace,media=warn`; a filter matches its category and
//! dot-suffixed subcategories). `--log-level=…`, `--debug`, and `--trace`
//! on the command line do the same, and `HIYODYNA_LOG_FILE` /
//! `--log-file=…` move the log. Legacy `HIYODYNA_TRACE_FRAMES` /
//! `HIYODYNA_TRACE_UI` raise the `render` category to `TRACE`.
//!
//! Writes are buffered (16 KiB) behind one mutex; `WARN` and above flush
//! immediately so the lines that matter survive a crash, and a panic hook
//! ([`install_panic_hook`]) records panics with a backtrace. The file is
//! hard-capped: when a write would pass the limit, generations rotate
//! (`debug.log` → `.1` → `.2` → `.3`, oldest dropped), so retained data
//! stays near `(generations + 1) × cap`.

use std::borrow::Cow;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const MAX_BYTES: u64 = 16 * 1024 * 1024;
pub(crate) const ROTATED_GENERATIONS: usize = 3;
const BUFFER_BYTES: usize = 16 * 1024;
const MAX_LINE_BYTES: usize = 8192;

/// One log line's severity. Ordering follows the declaration order:
/// a line is emitted when its level is at or below the configured level
/// for its category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum Level {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Off => "OFF",
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Level::Off),
            "error" => Some(Level::Error),
            "warn" | "warning" => Some(Level::Warn),
            "info" => Some(Level::Info),
            "debug" => Some(Level::Debug),
            "trace" => Some(Level::Trace),
            _ => None,
        }
    }
}

/// Effective filtering: the last filter whose prefix matches `category`
/// (`render` matches `render` and `render.paint`, not `renderx`) wins;
/// otherwise `default` applies. Pure, so tests need no environment.
fn allows(default: Level, filters: &[(String, Level)], level: Level, category: &str) -> bool {
    if level == Level::Off {
        return false;
    }
    let effective = filters
        .iter()
        .rev()
        .find(|(prefix, _)| {
            category == prefix
                || category
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .map_or(default, |(_, level)| *level);
    level <= effective
}

/// Applies one filter spec (`warn,render=trace`) to `default`/`filters`.
/// Invalid entries are ignored so a typo degrades to broader logging,
/// never to a startup failure.
fn apply_spec(spec: &str, default: &mut Level, filters: &mut Vec<(String, Level)>) {
    for entry in spec.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((category, level)) = entry.split_once('=') {
            let category = category.trim();
            if !category.is_empty()
                && let Some(level) = Level::parse(level)
            {
                filters.push((category.to_ascii_lowercase(), level));
            }
        } else if let Some(level) = Level::parse(entry) {
            *default = level;
        }
    }
}

fn filters_text(filters: &[(String, Level)]) -> String {
    if filters.is_empty() {
        return "-".to_owned();
    }
    filters
        .iter()
        .map(|(category, level)| format!("{category}={}", level.tag()))
        .collect::<Vec<_>>()
        .join(",")
}

struct Config {
    default: Level,
    filters: Vec<(String, Level)>,
    mirror_stderr: bool,
    path: PathBuf,
    max_bytes: u64,
}

impl Config {
    fn from_env_and_args() -> Self {
        let mut default = if cfg!(debug_assertions) {
            Level::Debug
        } else {
            Level::Info
        };
        let mut filters: Vec<(String, Level)> = Vec::new();
        let env_level = std::env::var("HIYODYNA_LOG_LEVEL").unwrap_or_default();
        if !env_level.trim().is_empty() {
            apply_spec(&env_level, &mut default, &mut filters);
        }
        if std::env::var_os("HIYODYNA_DEBUG").is_some_and(|value| value != "0")
            && default < Level::Debug
        {
            default = Level::Debug;
        }
        // Legacy per-feature traces predate levels; keep them working.
        if std::env::var_os("HIYODYNA_TRACE_FRAMES").is_some()
            || std::env::var_os("HIYODYNA_TRACE_UI").is_some()
        {
            filters.push(("render".to_owned(), Level::Trace));
        }
        let mut mirror_stderr = cfg!(debug_assertions) && !cfg!(test);
        if std::env::var_os("HIYODYNA_LOG_STDERR").is_some_and(|value| value != "0") {
            mirror_stderr = true;
        }
        let mut path = std::env::var_os("HIYODYNA_LOG_FILE")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_log_path);
        let mut max_bytes = std::env::var("HIYODYNA_LOG_MAX_MB")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|mb| (1..=256).contains(mb))
            .map_or(MAX_BYTES, |mb| mb * 1024 * 1024);

        for argument in std::env::args_os().skip(1) {
            let argument = argument.to_string_lossy();
            match argument.as_ref() {
                "--debug" => default = default.max(Level::Debug),
                "--trace" => default = Level::Trace,
                "--log-stderr" => mirror_stderr = true,
                _ => {
                    if let Some(spec) = argument.strip_prefix("--log-level=") {
                        apply_spec(spec, &mut default, &mut filters);
                    } else if let Some(file) = argument.strip_prefix("--log-file=")
                        && !file.trim().is_empty()
                    {
                        path = PathBuf::from(file);
                    } else if let Some(mb) = argument.strip_prefix("--log-max-mb=")
                        && let Ok(mb) = mb.trim().parse::<u64>()
                        && (1..=256).contains(&mb)
                    {
                        max_bytes = mb * 1024 * 1024;
                    }
                }
            }
        }
        Self {
            default,
            filters,
            mirror_stderr,
            path,
            max_bytes,
        }
    }
}

fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(Config::from_env_and_args)
}

/// Whether a line at `level`/`category` would be written. Hot paths
/// check this (or use the lazy macros) so disabled tracing costs one
/// atomic-free comparison instead of a format allocation and a write.
pub(crate) fn enabled(level: Level, category: &str) -> bool {
    let config = config();
    allows(config.default, &config.filters, level, category)
}

fn start_instant() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

pub(crate) fn uptime_secs() -> u64 {
    start_instant().elapsed().as_secs()
}

thread_local! {
    static THREAD_LABEL: RefCell<String> = const { RefCell::new(String::new()) };
    /// Reused prefix buffer: the timestamp, level, thread and category text of
    /// one log line is built here, so recording a line allocates no prefix.
    static PREFIX: RefCell<String> = const { RefCell::new(String::new()) };
}

/// The current thread's cached label, borrowed for the duration of `f`:
/// `f` must not itself log, since that would re-enter this thread-local.
fn with_thread_label<R>(f: impl FnOnce(&str) -> R) -> R {
    THREAD_LABEL.with(|label| {
        let mut label = label.borrow_mut();
        if label.is_empty() {
            let thread = std::thread::current();
            *label = thread
                .name()
                .filter(|name| !name.is_empty())
                .map_or_else(|| format!("{:?}", thread.id()), str::to_owned);
        }
        f(&label)
    })
}

static SEQUENCE: AtomicU64 = AtomicU64::new(0);
static LINES_EMITTED: AtomicU64 = AtomicU64::new(0);
static BYTES_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static LINES_DROPPED: AtomicU64 = AtomicU64::new(0);
static ROTATIONS: AtomicU64 = AtomicU64::new(0);
static WRITE_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Lifetime counters for the diagnostics report and the session footer.
pub(crate) struct Stats {
    pub(crate) lines: u64,
    pub(crate) bytes: u64,
    pub(crate) dropped: u64,
    pub(crate) rotations: u64,
    pub(crate) write_failures: u64,
}

pub(crate) fn stats() -> Stats {
    Stats {
        lines: LINES_EMITTED.load(Ordering::Relaxed),
        bytes: BYTES_ACCEPTED.load(Ordering::Relaxed),
        dropped: LINES_DROPPED.load(Ordering::Relaxed),
        rotations: ROTATIONS.load(Ordering::Relaxed),
        write_failures: WRITE_FAILURES.load(Ordering::Relaxed),
    }
}

/// A failed log open waits this long before retrying, so a transient
/// failure (locked file, folder not yet creatable) heals without costing
/// one open syscall per line while it lasts.
const OPEN_RETRY_DELAY: Duration = Duration::from_secs(1);

struct Writer {
    file: Option<File>,
    buffer: Vec<u8>,
    size: u64,
    max: u64,
    generations: usize,
    path: PathBuf,
    /// When the last open attempt failed; `None` when the file is open or
    /// no attempt has failed since.
    retry_at: Option<Instant>,
}

impl Writer {
    #[cfg(test)]
    fn open_with_generations(path: PathBuf, max: u64, generations: usize) -> Self {
        Self::deferred(path, max, generations)
    }

    fn deferred(path: PathBuf, max: u64, generations: usize) -> Self {
        let mut writer = Self {
            file: None,
            buffer: Vec::with_capacity(BUFFER_BYTES),
            size: 0,
            max,
            generations: generations.max(1),
            path,
            retry_at: None,
        };
        writer.ensure_open();
        writer
    }

    fn ensure_open(&mut self) -> bool {
        if self.file.is_some() {
            return true;
        }
        if self
            .retry_at
            .is_some_and(|retry_at| Instant::now() < retry_at)
        {
            return false;
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(file) => {
                self.size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
                self.file = Some(file);
                self.retry_at = None;
                true
            }
            Err(_) => {
                WRITE_FAILURES.fetch_add(1, Ordering::Relaxed);
                self.retry_at = Some(Instant::now() + OPEN_RETRY_DELAY);
                false
            }
        }
    }

    fn generation_path(&self, generation: usize) -> PathBuf {
        let mut path = self.path.clone().into_os_string();
        let _ = write!(path, ".{generation}");
        PathBuf::from(path)
    }

    fn rotate(&mut self) {
        self.flush_buffer();
        self.file.take();
        self.retry_at = None;
        for generation in (1..self.generations).rev() {
            let _ = std::fs::remove_file(self.generation_path(generation + 1));
            let _ = std::fs::rename(
                self.generation_path(generation),
                self.generation_path(generation + 1),
            );
        }
        if self.generations > 0 {
            let rotated = self.generation_path(1);
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(&self.path, &rotated);
        }
        ROTATIONS.fetch_add(1, Ordering::Relaxed);
        self.ensure_open();
    }

    fn flush_buffer(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        match self.file.as_mut() {
            Some(file) => {
                if file.write_all(&self.buffer).is_err() {
                    WRITE_FAILURES.fetch_add(1, Ordering::Relaxed);
                    LINES_DROPPED.fetch_add(1, Ordering::Relaxed);
                }
            }
            None => {
                LINES_DROPPED.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.buffer.clear();
    }

    fn write_line(&mut self, line: &[u8], flush: bool) {
        self.write_parts(&[line], flush);
    }

    /// Appends the concatenation of `parts` as one line (truncated to the
    /// file cap). The caller composes the line from borrowed pieces, so a
    /// logged message needs no final owned line string.
    fn write_parts(&mut self, parts: &[&[u8]], flush: bool) {
        let total: usize = parts.iter().map(|part| part.len()).sum();
        if !self.ensure_open() {
            LINES_DROPPED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if self.size > 0 && self.size + total as u64 > self.max {
            self.rotate();
            if self.file.is_none() {
                LINES_DROPPED.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        let mut remaining = self.max as usize;
        for part in parts {
            if remaining == 0 {
                break;
            }
            let take = part.len().min(remaining);
            self.buffer.extend_from_slice(&part[..take]);
            self.size += take as u64;
            remaining -= take;
        }
        if flush || self.buffer.len() >= BUFFER_BYTES {
            self.flush_buffer();
        }
    }
}

static WRITER: OnceLock<Mutex<Writer>> = OnceLock::new();

fn writer_cell() -> &'static Mutex<Writer> {
    WRITER.get_or_init(|| {
        let config = config();
        Mutex::new(Writer::deferred(
            config.path.clone(),
            config.max_bytes,
            ROTATED_GENERATIONS,
        ))
    })
}

fn writer() -> MutexGuard<'static, Writer> {
    writer_cell()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Forces buffered lines to disk. Call before any process exit that
/// bypasses destructors (and before showing a crash dialog).
pub(crate) fn flush() {
    writer().flush_buffer();
}

fn default_log_path() -> PathBuf {
    // Test binaries exercise log macros (and install the panic hook) from
    // hundreds of tests; writing to the real user log would flood it with
    // expected-panic backtraces and make test runs look like app sessions.
    #[cfg(test)]
    {
        std::env::temp_dir()
            .join("hiyodyna-tests")
            .join("debug.log")
    }
    #[cfg(not(test))]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("HiyoDyna"));
        base.join("HiyoDyna").join("debug.log")
    }
}

pub(crate) fn log_path() -> PathBuf {
    config().path.clone()
}

fn now_epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

/// UTC ISO8601 for an epoch second/millisecond pair, computed without a
/// date crate (Howard Hinnant's civil-from-days algorithm).
pub(crate) fn format_epoch(secs: u64, millis: u32) -> String {
    let mut text = String::with_capacity(24);
    write_epoch(&mut text, secs, millis);
    text
}

/// [`format_epoch`] into an existing buffer, so the per-line timestamp can
/// reuse the prefix scratch instead of allocating its own string.
fn write_epoch(out: &mut String, secs: u64, millis: u32) {
    let days = (secs / 86_400) as i64;
    let day_secs = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        day_secs / 3_600,
        (day_secs / 60) % 60,
        day_secs % 60,
    );
}

fn now_iso() -> String {
    let millis = now_epoch_millis();
    format_epoch((millis / 1000) as u64, (millis % 1000) as u32)
}

/// One physical line, built so tests can pin the exact shape.
fn format_line(
    level: Level,
    category: &str,
    sequence: u64,
    iso: &str,
    uptime_secs: f64,
    thread: &str,
    message: &str,
) -> String {
    format!(
        "[{iso} +{uptime_secs:.3}s #{sequence} {:<5} {thread}] [{category}] {message}\n",
        level.tag(),
    )
}

/// Single-line message: control characters become spaces and overlong
/// input is cut at a char boundary with the omitted byte count noted.
/// Borrows the common case (clean, short text) so a log line does not
/// allocate just to confirm that nothing needs changing.
fn sanitize(input: &str) -> Cow<'_, str> {
    let budget = MAX_LINE_BYTES.saturating_sub(48);
    let clean = input.len() <= budget
        && !input
            .chars()
            .any(|ch| ch == '\n' || ch == '\r' || (ch.is_control() && ch != '\t'));
    if clean {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len().min(MAX_LINE_BYTES));
    for ch in input.chars() {
        if out.len() >= budget {
            break;
        }
        if ch == '\n' || ch == '\r' || (ch.is_control() && ch != '\t') {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    if input.len() > out.len() {
        let _ = write!(out, " [truncated {} bytes]", input.len() - out.len());
    }
    Cow::Owned(out)
}

/// Whether `needle` occurs in `text` ignoring ASCII case. The common
/// case (log lines and profile paths are ASCII) needs no lowercased
/// copy of either string; non-ASCII input falls back to Unicode casing.
fn contains_case_insensitive(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if text.is_ascii() && needle.is_ascii() {
        let needle = needle.as_bytes();
        return text
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle));
    }
    text.to_lowercase().contains(&needle.to_lowercase())
}

fn replace_case_insensitive(text: &str, needle: &str, replacement: &str) -> String {
    if !contains_case_insensitive(text, needle) {
        return text.to_owned();
    }
    if text.is_ascii() && needle.is_ascii() {
        let needle = needle.as_bytes();
        let haystack = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut from = 0;
        while from + needle.len() <= haystack.len() {
            match haystack[from..]
                .windows(needle.len())
                .position(|window| window.eq_ignore_ascii_case(needle))
            {
                Some(at) => {
                    out.push_str(&text[from..from + at]);
                    out.push_str(replacement);
                    from += at + needle.len();
                }
                None => break,
            }
        }
        out.push_str(&text[from..]);
        return out;
    }
    let lower = text.to_lowercase();
    let needle_lower = needle.to_lowercase();
    if lower.len() != text.len() {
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

/// `text` with `profiles`/`user` (any case) replaced by placeholders;
/// a user name under three letters is left (it occurs inside words).
/// Borrows `text` unchanged when no needle matches, so the hot path
/// pays no allocation for the overwhelmingly common miss.
fn scrub_inner<'a>(text: &'a str, profiles: &[&str], user: &str) -> Cow<'a, str> {
    let user_counts = user.chars().count() >= 3;
    let hit = profiles
        .iter()
        .any(|profile| contains_case_insensitive(text, profile.trim_end_matches(['\\', '/'])))
        || (user_counts && contains_case_insensitive(text, user));
    if !hit {
        return Cow::Borrowed(text);
    }
    let mut scrubbed = text.to_owned();
    for profile in profiles {
        scrubbed = replace_case_insensitive(
            &scrubbed,
            profile.trim_end_matches(['\\', '/']),
            "%USERPROFILE%",
        );
    }
    if user_counts {
        scrubbed = replace_case_insensitive(&scrubbed, user, "%USERNAME%");
    }
    Cow::Owned(scrubbed)
}

/// `text` with `profile`/`user` (any case) replaced by placeholders;
/// a user name under three letters is left (it occurs inside words).
#[cfg(test)]
fn scrub_with(text: &str, profile: &str, user: &str) -> String {
    scrub_with_needles(text, &[profile], user)
}

#[cfg(test)]
fn scrub_with_needles(text: &str, profiles: &[&str], user: &str) -> String {
    scrub_inner(text, profiles, user).into_owned()
}

/// The 8.3 short form of `path` (`C:\Users\ADMINI~1`): Windows hands
/// out short paths in places the long profile needle cannot match.
#[cfg(windows)]
pub(crate) fn short_profile_path(path: &str) -> String {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 260];
    // SAFETY: `wide` is NUL-terminated and outlives the call; `buffer`
    // is writable storage of the capacity passed in.
    let mut length = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), 260) };
    if length as usize >= buffer.len() {
        buffer.resize(length as usize, 0);
        // SAFETY: same contract, now with the capacity the API asked for.
        length =
            unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    }
    if length == 0 || length as usize > buffer.len() {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..length as usize])
}

#[cfg(not(windows))]
pub(crate) fn short_profile_path(_path: &str) -> String {
    String::new()
}

fn scrub_needles() -> &'static (Vec<String>, String) {
    static NEEDLES: OnceLock<(Vec<String>, String)> = OnceLock::new();
    NEEDLES.get_or_init(|| {
        let user = std::env::var("USERNAME").unwrap_or_default();
        let profile = std::env::var("USERPROFILE").unwrap_or_default();
        let long = profile.trim_end_matches(['\\', '/']).to_lowercase();
        let mut profiles = Vec::new();
        if !long.is_empty() {
            profiles.push(long.clone());
        }
        let short = short_profile_path(&profile)
            .trim_end_matches(['\\', '/'])
            .to_lowercase();
        if !short.is_empty() && short != long {
            profiles.push(short);
        }
        (
            profiles,
            if user.chars().count() >= 3 {
                user.to_lowercase()
            } else {
                String::new()
            },
        )
    })
}

fn scrub(text: &str) -> Cow<'_, str> {
    let (profiles, user) = scrub_needles();
    if profiles.is_empty() && user.is_empty() {
        return Cow::Borrowed(text);
    }
    let profile_refs: Vec<&str> = profiles.iter().map(String::as_str).collect();
    scrub_inner(text, &profile_refs, user)
}

/// Suffix for a WARN or ERROR line: the caller's source location, so a line
/// copied out of the log points at the code that emitted it. Static data,
/// formatted only for the rare high levels (INFO and below carry none).
fn location_suffix(
    level: Level,
    location: Option<&'static std::panic::Location<'static>>,
) -> Option<String> {
    if level > Level::Warn {
        return None;
    }
    let location = location?;
    Some(format!(" at={}:{}", location.file(), location.line()))
}

fn emit(
    level: Level,
    category: &str,
    location: Option<&'static std::panic::Location<'static>>,
    message: &str,
) {
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    LINES_EMITTED.fetch_add(1, Ordering::Relaxed);
    let millis = now_epoch_millis();
    let uptime = start_instant().elapsed().as_secs_f64();
    // Both steps borrow their input when nothing needs replacing, so an
    // ordinary line formats only the message the macro already built.
    let message = sanitize(message);
    let message = scrub(&message);
    let location = location_suffix(level, location);
    let location = location.as_deref().unwrap_or("");
    PREFIX.with(|prefix| {
        let mut prefix = prefix.borrow_mut();
        prefix.clear();
        prefix.push('[');
        write_epoch(&mut prefix, (millis / 1000) as u64, (millis % 1000) as u32);
        with_thread_label(|label| {
            let _ = write!(
                prefix,
                " +{uptime:.3}s #{sequence} {:<5} {label}] [{category}] ",
                level.tag()
            );
        });
        {
            let mut writer = writer();
            writer.write_parts(
                &[
                    prefix.as_bytes(),
                    message.as_bytes(),
                    location.as_bytes(),
                    b"\n",
                ],
                level <= Level::Warn,
            );
        }
        BYTES_ACCEPTED.fetch_add(
            (prefix.len() + message.len() + location.len() + 1) as u64,
            Ordering::Relaxed,
        );
        if config().mirror_stderr {
            eprintln!("{prefix}{message}{location}");
        }
    });
}

/// Writes one formatted line if `level`/`category` is enabled. The
/// macros pass `format_args!` so disabled levels never format.
pub(crate) fn log_fmt(level: Level, category: &str, args: std::fmt::Arguments<'_>) {
    if enabled(level, category) {
        emit(level, category, None, &format!("{args}"));
    }
}

/// [`log_fmt`] with the emitting code's location, appended to WARN and
/// ERROR lines (see [`location_suffix`]).
pub(crate) fn log_fmt_at(
    level: Level,
    category: &str,
    location: &'static std::panic::Location<'static>,
    args: std::fmt::Arguments<'_>,
) {
    if enabled(level, category) {
        emit(level, category, Some(location), &format!("{args}"));
    }
}

/// Appends one INFO line under `category` (render/input/command/...).
/// Kept for existing call sites; prefer the level macros on hot paths.
/// Never panics and never blocks the caller on anything beyond the
/// writer mutex and, at `WARN`+, one flush.
pub(crate) fn log(category: &str, message: &str) {
    log_fmt(Level::Info, category, format_args!("{message}"));
}

macro_rules! error {
    ($category:expr, $($arg:tt)*) => {{
        $crate::debug_log::log_fmt_at(
            $crate::debug_log::Level::Error,
            $category,
            ::std::panic::Location::caller(),
            format_args!($($arg)*),
        )
    }};
}

#[allow(unused_macros)]
macro_rules! warning {
    ($category:expr, $($arg:tt)*) => {{
        $crate::debug_log::log_fmt_at(
            $crate::debug_log::Level::Warn,
            $category,
            ::std::panic::Location::caller(),
            format_args!($($arg)*),
        )
    }};
}

macro_rules! info {
    ($category:expr, $($arg:tt)*) => {{
        $crate::debug_log::log_fmt($crate::debug_log::Level::Info, $category, format_args!($($arg)*))
    }};
}

macro_rules! debug {
    ($category:expr, $($arg:tt)*) => {{
        $crate::debug_log::log_fmt($crate::debug_log::Level::Debug, $category, format_args!($($arg)*))
    }};
}

macro_rules! trace {
    ($category:expr, $($arg:tt)*) => {{
        $crate::debug_log::log_fmt($crate::debug_log::Level::Trace, $category, format_args!($($arg)*))
    }};
}

// The warn-level macro is `warning!`: the bare name collides with the
// builtin `warn` attribute in this import list (E0659 since Rust 1.100).
pub(crate) use {debug, error, info, trace, warning};

/// `key=value` summary of the live configuration, for the session
/// header and the diagnostics report.
pub(crate) fn config_summary() -> String {
    let config = config();
    format!(
        "level={} filters={} path={} max={}MiB generations={} mirror_stderr={}",
        config.default.tag(),
        filters_text(&config.filters),
        config.path.display(),
        config.max_bytes / (1024 * 1024),
        ROTATED_GENERATIONS,
        config.mirror_stderr,
    )
}

/// Sizes of the current log and its retained generations, for the
/// diagnostics report (cold path: four metadata reads).
pub(crate) fn log_files_info() -> String {
    let config = config();
    let size_of = |path: &PathBuf| std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let mut rotated = 0u64;
    for generation in 1..=ROTATED_GENERATIONS {
        let mut path = config.path.clone().into_os_string();
        let _ = write!(path, ".{generation}");
        rotated += size_of(&PathBuf::from(path));
    }
    format!(
        "current_bytes={} rotated_bytes={}",
        size_of(&config.path),
        rotated
    )
}

/// Timing guard: logs `label elapsed_ms=…` at `DEBUG` on drop, doing
/// nothing (beyond one clock read) when the category is disabled.
pub(crate) struct Span {
    category: &'static str,
    label: &'static str,
    started: Instant,
    active: bool,
}

pub(crate) fn span(category: &'static str, label: &'static str) -> Span {
    Span {
        active: enabled(Level::Debug, category),
        category,
        label,
        started: Instant::now(),
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if self.active {
            log_fmt(
                Level::Debug,
                self.category,
                format_args!(
                    "{} elapsed_ms={:.3}",
                    self.label,
                    self.started.elapsed().as_secs_f64() * 1000.0
                ),
            );
        }
    }
}

/// Startup environment facts worth having in every bug-report log: the UI
/// language the process resolved at launch and, on Windows, the primary
/// display's size, refresh rate and DPI plus the OS reduced-motion choice.
/// Display queries only read session state; they need no window.
fn environment_summary() -> String {
    let mut summary = format!("system_lang={}", crate::i18n::resolved_language().as_str());
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        // SAFETY: the queries only read session display state and return plain values.
        let (width, height, dpi) = unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
                GetDpiForSystem(),
            )
        };
        summary.push_str(&format!(
            " display={width}x{height}@{}Hz dpi={dpi} reduced_motion={}",
            crate::display::refresh_hz(std::ptr::null_mut()),
            crate::animation::reduced_motion()
        ));
    }
    summary
}

/// Writes the one-per-process session header (unless `app` INFO is
/// filtered out) and returns. Call first in `main`; lazy calls from
/// any earlier log still initialize the configuration from the
/// environment and command line exactly once.
pub(crate) fn init() {
    let _ = config();
    let _ = start_instant();
    static HEADER: Once = Once::new();
    HEADER.call_once(|| {
        if enabled(Level::Info, "app") {
            let exe = std::env::current_exe()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| "<unknown>".to_owned());
            let cpus = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(0);
            emit(
                Level::Info,
                "app",
                None,
                &format!(
                    "session start pid={} version={} os={} arch={} cpus={cpus} exe={exe} {} {}",
                    std::process::id(),
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                    environment_summary(),
                    config_summary(),
                ),
            );
        }
    });
}

/// Records a panic (payload, source location, backtrace) to the log
/// before the previous hook runs. Uses `try_lock` only — a panic that
/// struck while the writer lock was held falls back to a direct
/// append, so recording can never deadlock the dying thread.
pub(crate) fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            record_panic(info);
            previous(info);
        }));
    });
}

fn record_panic(info: &std::panic::PanicHookInfo<'_>) {
    if config().default == Level::Off {
        return;
    }
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic payload".to_owned());
    let location = info.location().map_or_else(
        || "<unknown>".to_owned(),
        |at| format!("{}:{}:{}", at.file(), at.line(), at.column()),
    );
    let thread = std::thread::current();
    let thread_name = thread
        .name()
        .filter(|name| !name.is_empty())
        .map_or_else(|| format!("{:?}", thread.id()), str::to_owned);
    #[allow(unused_mut)] // mutated only by the production backtrace block below
    let mut messages = vec![
        sanitize(&format!(
            "panic thread={thread_name} location={location} payload={payload}"
        ))
        .into_owned(),
    ];
    // Capturing a backtrace walks the stack; in tests every expected
    // panic would pay it and flood the log, so only production panics
    // record one.
    #[cfg(not(test))]
    {
        let backtrace = std::backtrace::Backtrace::force_capture();
        for line in backtrace.to_string().lines() {
            messages.push(sanitize(&format!("backtrace: {line}")).into_owned());
        }
    }
    let mut lines: Vec<String> = Vec::with_capacity(messages.len());
    for message in &messages {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
        LINES_EMITTED.fetch_add(1, Ordering::Relaxed);
        lines.push(format_line(
            Level::Error,
            "panic",
            sequence,
            &now_iso(),
            start_instant().elapsed().as_secs_f64(),
            &thread_name,
            &scrub(message),
        ));
    }
    match writer_cell().try_lock() {
        Ok(mut writer) => {
            for line in &lines {
                writer.write_line(line.as_bytes(), false);
                BYTES_ACCEPTED.fetch_add(line.len() as u64, Ordering::Relaxed);
            }
            writer.flush_buffer();
        }
        Err(_) => {
            // The panicking thread (or a thread it blocked) held the
            // writer; append directly rather than deadlock or lose it.
            let config = config();
            if let Some(parent) = config.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&config.path)
            {
                for line in &lines {
                    let _ = file.write_all(line.as_bytes());
                    BYTES_ACCEPTED.fetch_add(line.len() as u64, Ordering::Relaxed);
                }
            } else {
                LINES_DROPPED.fetch_add(lines.len() as u64, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Level, Writer, allows, apply_spec, environment_summary, format_epoch, format_line,
        location_suffix, sanitize, scrub_with,
    };
    use std::borrow::Cow;

    #[test]
    fn log_path_is_under_temp_in_tests() {
        // Test builds must never write to the real user log (see
        // `default_log_path`); production uses %LOCALAPPDATA%\HiyoDyna.
        // Assert on the default directly: HIYODYNA_LOG_FILE may override
        // the configured path for a whole test run.
        let path = super::default_log_path();
        assert_eq!(
            path.file_name().map(|name| name.to_string_lossy()),
            Some("debug.log".into())
        );
        assert!(
            path.parent()
                .map(|p| p.ends_with("hiyodyna-tests"))
                .unwrap_or(false),
            "parent must be the hiyodyna-tests folder: {}",
            path.display()
        );
    }

    fn temp_writer(max: u64, generations: usize) -> (std::path::PathBuf, Writer) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hiyodyna-debug-log-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        let path = dir.join("debug.log");
        (
            dir,
            Writer::open_with_generations(path.clone(), max, generations),
        )
    }

    #[test]
    fn rotation_keeps_each_generation_within_cap_and_keeps_three() {
        let (dir, mut writer) = temp_writer(64, 3);
        let path = writer.path.clone();
        for _ in 0..30 {
            writer.write_line(b"0123456789abcdef\n", true);
        }
        writer.flush_buffer();
        drop(writer);
        let size = |suffix: &str| {
            let mut candidate = path.clone().into_os_string();
            candidate.push(suffix);
            std::fs::metadata(std::path::PathBuf::from(candidate))
                .map(|meta| meta.len())
                .unwrap_or(0)
        };
        let current = std::fs::metadata(&path).expect("current log").len();
        assert!(
            current <= 64,
            "current file {current} bytes exceeds the cap"
        );
        for generation in [".1", ".2", ".3"] {
            let len = size(generation);
            assert!(
                len > 0 && len <= 64,
                "generation {generation} is {len} bytes"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn buffered_lines_stay_in_memory_until_flush_or_capacity() {
        let (dir, mut writer) = temp_writer(1 << 20, 3);
        let path = writer.path.clone();
        writer.write_line(b"buffered one\n", false);
        writer.write_line(b"buffered two\n", false);
        assert_eq!(
            std::fs::metadata(&path).expect("log file").len(),
            0,
            "unflushed lines must not reach the file yet"
        );
        writer.flush_buffer();
        assert_eq!(std::fs::metadata(&path).expect("log file").len(), 26);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn buffered_lines_flush_once_the_buffer_fills() {
        let (dir, mut writer) = temp_writer(1 << 20, 3);
        let path = writer.path.clone();
        let line = [b'x'; 200];
        for _ in 0..200 {
            writer.write_line(&line, false);
        }
        // 40_000 bytes written without an explicit flush: the full
        // buffers must have reached the file on their own.
        let flushed = std::fs::metadata(&path).expect("log file").len();
        assert!(
            flushed > 0,
            "full buffers must flush without an explicit flush"
        );
        writer.flush_buffer();
        assert_eq!(
            std::fs::metadata(&path).expect("log file").len(),
            40_000,
            "every accepted byte must land in the file after a flush"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn level_parsing_and_filter_specs() {
        assert_eq!(Level::parse("WARN"), Some(Level::Warn));
        assert_eq!(Level::parse("warning"), Some(Level::Warn));
        assert_eq!(Level::parse("off"), Some(Level::Off));
        assert_eq!(Level::parse("chatty"), None);

        let mut default = Level::Info;
        let mut filters = Vec::new();
        apply_spec(
            "warn, render=trace, media=debug, bogus=nope, =debug, ",
            &mut default,
            &mut filters,
        );
        assert_eq!(default, Level::Warn);
        assert_eq!(filters.len(), 2);
        assert!(allows(default, &filters, Level::Info, "render"));
        assert!(allows(default, &filters, Level::Trace, "render.paint"));
        assert!(allows(default, &filters, Level::Debug, "media"));
        assert!(!allows(default, &filters, Level::Trace, "media.worker"));
        assert!(allows(default, &filters, Level::Warn, "window"));
        assert!(!allows(default, &filters, Level::Info, "window"));
        // A later filter for the same prefix wins.
        apply_spec("render=error", &mut default, &mut filters);
        assert!(!allows(default, &filters, Level::Warn, "render"));
        // Prefix matching respects the dot boundary.
        assert!(!allows(default, &filters, Level::Info, "renderx"));
    }

    #[test]
    fn epoch_formatting_matches_known_instants() {
        assert_eq!(format_epoch(0, 0), "1970-01-01T00:00:00.000Z");
        assert_eq!(format_epoch(1_700_000_000, 123), "2023-11-14T22:13:20.123Z");
        // 2024-02-29T12:00:00Z: a leap day exercises the civil algorithm.
        assert_eq!(format_epoch(1_709_208_000, 0), "2024-02-29T12:00:00.000Z");
    }

    #[test]
    fn lines_carry_time_level_sequence_and_thread() {
        let line = format_line(
            Level::Warn,
            "render.paint",
            7,
            "2026-12-14T03:04:05.006Z",
            1.25,
            "main",
            "frame ms=3.5",
        );
        assert_eq!(
            line,
            "[2026-12-14T03:04:05.006Z +1.250s #7 WARN  main] [render.paint] frame ms=3.5\n"
        );
    }

    #[test]
    fn sanitize_flattens_controls_and_truncates_long_lines() {
        assert_eq!(sanitize("a\r\nb\u{1}c\td"), "a  b c\td");
        let long = "x".repeat(20_000);
        let cleaned = sanitize(&long);
        assert!(
            cleaned.len() < 8_192 + 48,
            "cleaned line grew: {}",
            cleaned.len()
        );
        assert!(cleaned.contains("[truncated "), "missing truncation marker");
        assert!(cleaned.is_char_boundary(cleaned.len()));
    }

    #[test]
    fn scrub_removes_profile_and_name_case_insensitively() {
        let scrubbed = scrub_with(
            r"C:\Users\Budi Santoso\HiyoDyna\debug.log by budi santoso",
            r"C:\Users\Budi Santoso",
            "Budi Santoso",
        );
        assert_eq!(scrubbed, r"%USERPROFILE%\HiyoDyna\debug.log by %USERNAME%");
        assert_eq!(
            scrub_with(r"C:\Users\al\x", r"C:\Users\al\", "al"),
            r"%USERPROFILE%\x"
        );
        assert_eq!(scrub_with("nothing here", "", ""), "nothing here");
        // Non-ASCII names take the Unicode-casing fallback path.
        assert_eq!(
            scrub_with(
                "exe=C:\\Users\\Nguyễn Văn\\debug.log",
                "C:\\Users\\Nguyễn Văn",
                "Nguyễn Văn",
            ),
            r"exe=%USERPROFILE%\debug.log"
        );
        // The 8.3 short profile form is a needle of its own.
        assert_eq!(
            super::scrub_with_needles(
                r"exe=C:\Users\ADMINI~1\AppData\Local\Temp\probe.exe",
                &[r"C:\Users\Administrator", r"C:\Users\ADMINI~1"],
                "Administrator",
            ),
            r"exe=%USERPROFILE%\AppData\Local\Temp\probe.exe"
        );
    }

    #[test]
    fn panic_hook_installs_once() {
        super::install_panic_hook();
        super::install_panic_hook();
    }

    #[test]
    fn clean_short_messages_borrow_while_dirty_or_long_ones_allocate() {
        assert!(matches!(sanitize("frame ms=3.5"), Cow::Borrowed(_)));
        assert!(matches!(sanitize("two\nlines"), Cow::Owned(_)));
        assert!(matches!(sanitize(&"x".repeat(20_000)), Cow::Owned(_)));
    }

    #[test]
    fn warn_and_error_lines_carry_the_caller_location() {
        let location = std::panic::Location::caller();
        for level in [Level::Warn, Level::Error] {
            let suffix =
                location_suffix(level, Some(location)).expect("high levels keep the location");
            assert!(suffix.starts_with(" at="), "{suffix}");
            assert!(suffix.contains("debug_log.rs:"), "{suffix}");
        }
        for level in [Level::Info, Level::Debug, Level::Trace] {
            assert_eq!(location_suffix(level, Some(location)), None, "{level:?}");
        }
        assert_eq!(location_suffix(Level::Error, None), None);
    }

    #[test]
    fn write_parts_matches_write_line_for_clean_and_truncated_lines() {
        for (max, line) in [
            (1 << 20, &b"ordinary line\n"[..]),
            (16, &b"a line longer than the cap\n"[..]),
        ] {
            let (dir_a, mut whole) = temp_writer(max, 3);
            let (dir_b, mut parts) = temp_writer(max, 3);
            whole.write_line(line, true);
            parts.write_parts(&[&line[..5], &line[5..]], true);
            whole.flush_buffer();
            parts.flush_buffer();
            assert_eq!(
                std::fs::read(&whole.path).unwrap(),
                std::fs::read(&parts.path).unwrap(),
                "max {max}"
            );
            let _ = std::fs::remove_dir_all(dir_a);
            let _ = std::fs::remove_dir_all(dir_b);
        }
    }

    #[test]
    fn a_failed_open_is_retried_instead_of_dropping_every_later_line() {
        let dir =
            std::env::temp_dir().join(format!("hiyodyna-debug-log-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("debug.log");
        // A directory at the log path makes the open fail.
        std::fs::create_dir_all(&path).unwrap();
        let mut writer = Writer::open_with_generations(path.clone(), 1 << 20, 3);
        writer.write_line(b"dropped\n", true);
        assert!(writer.file.is_none());
        std::fs::remove_dir(&path).unwrap();
        // As if the retry delay elapsed.
        writer.retry_at = None;
        writer.write_line(b"kept\n", true);
        writer.flush_buffer();
        assert_eq!(std::fs::read(&path).unwrap(), b"kept\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn environment_summary_names_the_resolved_language_and_display_facts() {
        let summary = environment_summary();
        assert!(summary.starts_with("system_lang="), "{summary}");
        assert!(
            summary.contains("system_lang=en") || summary.contains("system_lang=vi"),
            "{summary}"
        );
        #[cfg(windows)]
        for field in ["display=", "dpi=", "reduced_motion="] {
            assert!(summary.contains(field), "missing {field}: {summary}");
        }
    }
}

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, HANDLE, HWND, SYSTEMTIME, WAIT_ABANDONED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, ReleaseMutex, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::settings::{Settings, UpdateChannel};

#[derive(Clone, Debug)]
struct Release {
    tag: String,
    published: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CheckStatus {
    Idle,
    Checking,
    UpToDate { tag: String, url: String },
    Available { tag: String, url: String },
    LatestPublished { tag: String, url: String },
    NoReleases,
    Error(String),
}

/// Download cap for the staged executable; the same bound caps hashing it.
const STAGED_EXE_MAX_BYTES: usize = 64 * 1024 * 1024;

const BUILD_TAG: Option<&str> = option_env!("HIYODYNA_BUILD_TAG");
const BUILD_PUBLISHED_AT: Option<&str> = option_env!("HIYODYNA_BUILD_PUBLISHED_AT");

#[derive(Default)]
struct BuildIdentity {
    tag: Option<String>,
    published: Option<i64>,
}

impl BuildIdentity {
    fn from_metadata(text: &str) -> Self {
        let Ok(metadata) = parse_json(text) else {
            return Self::default();
        };
        let published = metadata
            .get("releasePublishedAt")
            .and_then(serde_json::Value::as_str)
            .and_then(parse_rfc3339)
            .or_else(|| {
                metadata
                    .get("installedAt")
                    .and_then(serde_json::Value::as_str)
                    .and_then(parse_rfc3339)
            });
        Self {
            tag: metadata
                .get("releaseTag")
                .and_then(serde_json::Value::as_str)
                .filter(|tag| !tag.trim().is_empty())
                .map(str::to_owned),
            published,
        }
    }

    fn current() -> Self {
        let embedded = Self {
            tag: BUILD_TAG
                .filter(|tag| !tag.trim().is_empty())
                .map(str::to_owned),
            published: BUILD_PUBLISHED_AT.and_then(parse_rfc3339),
        };
        let metadata = std::env::current_exe()
            .ok()
            .and_then(|exe| {
                let path = exe.parent()?.join("install.json");
                let file = fs::File::open(path).ok()?;
                use std::io::Read;
                let mut text = String::new();
                file.take(64 * 1024).read_to_string(&mut text).ok()?;
                Some(Self::from_metadata(&text))
            })
            .unwrap_or_default();
        Self {
            tag: embedded.tag.or(metadata.tag),
            published: embedded.published.or(metadata.published),
        }
    }
}

fn classify(release: Option<Release>, identity: &BuildIdentity) -> CheckStatus {
    let Some(release) = release else {
        return CheckStatus::NoReleases;
    };
    let url = format!(
        "https://github.com/{}/releases/tag/{}",
        repo_slug(),
        encode_tag(&release.tag)
    );
    if identity.tag.as_deref() == Some(release.tag.as_str()) {
        return CheckStatus::UpToDate {
            tag: release.tag,
            url,
        };
    }
    let comparable = identity.published.is_some() && parse_rfc3339(&release.published).is_some()
        || identity
            .tag
            .as_deref()
            .is_some_and(|tag| tag_is_newer(&release.tag, tag).is_some());
    if !comparable {
        CheckStatus::LatestPublished {
            tag: release.tag,
            url,
        }
    } else if should_apply(
        &release,
        None,
        None,
        identity.published,
        identity.tag.as_deref(),
    ) {
        CheckStatus::Available {
            tag: release.tag,
            url,
        }
    } else {
        CheckStatus::UpToDate {
            tag: release.tag,
            url,
        }
    }
}

fn encode_tag(tag: &str) -> String {
    tag.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

static MANUAL_WORKER_BUSY: AtomicBool = AtomicBool::new(false);
const MANUAL_CHECK_TIMEOUT: Duration = Duration::from_secs(35);
/// Bounds one metadata request (latest JSON, atom feed, checksum). Stable
/// may fetch latest then atom sequentially, so two of these stay inside
/// MANUAL_CHECK_TIMEOUT and the busy worker is released before the UI
/// times out. The 64 MB binary keeps the long total timeout in net::get.
const METADATA_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct CheckSession {
    channel: UpdateChannel,
    status: CheckStatus,
    receiver: Option<Receiver<CheckStatus>>,
    started: Option<Instant>,
}

impl CheckSession {
    pub(crate) fn new(channel: UpdateChannel) -> Self {
        Self {
            channel,
            status: CheckStatus::Idle,
            receiver: None,
            started: None,
        }
    }

    pub(crate) fn status(&self) -> &CheckStatus {
        &self.status
    }

    fn attach(&mut self, receiver: Receiver<CheckStatus>) -> bool {
        if self.receiver.is_some() {
            return false;
        }
        self.receiver = Some(receiver);
        self.started = Some(Instant::now());
        self.status = CheckStatus::Checking;
        true
    }

    pub(crate) fn set_channel(&mut self, channel: UpdateChannel) {
        if self.channel != channel {
            self.channel = channel;
            self.receiver = None;
            self.started = None;
            self.status = CheckStatus::Idle;
        }
    }

    pub(crate) fn start(&mut self) -> bool {
        if self.receiver.is_some() {
            return false;
        }
        if MANUAL_WORKER_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.status = CheckStatus::Error(
                crate::i18n::tr("An earlier update check is still finishing").into(),
            );
            return false;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        self.attach(receiver);
        let channel = self.channel;
        let worker = std::thread::Builder::new()
            .name("manual-update-check".into())
            .spawn(move || {
                struct BusyGuard;
                impl Drop for BusyGuard {
                    fn drop(&mut self) {
                        MANUAL_WORKER_BUSY.store(false, Ordering::Release);
                    }
                }
                let _guard = BusyGuard;
                let _span = crate::debug_log::span("update", "manual check");
                let identity = BuildIdentity::current();
                let running_official = identity.tag.as_deref().is_some_and(is_official_tag);
                let result = select_release(channel, running_official)
                    .map(|release| classify(release, &identity))
                    .unwrap_or_else(CheckStatus::Error);
                if let CheckStatus::Error(error) = &result {
                    crate::report::trouble(&format!("manual update check: {error}"));
                }
                let _ = sender.send(result);
            });
        if let Err(error) = worker {
            MANUAL_WORKER_BUSY.store(false, Ordering::Release);
            self.receiver = None;
            self.started = None;
            self.status = CheckStatus::Error(error.to_string());
        }
        true
    }

    pub(crate) fn poll(&mut self) -> bool {
        let Some(receiver) = &self.receiver else {
            return false;
        };
        let next = match receiver.try_recv() {
            Ok(status) => Some(status),
            Err(TryRecvError::Disconnected) => {
                Some(CheckStatus::Error("Update worker stopped".into()))
            }
            Err(TryRecvError::Empty)
                if self
                    .started
                    .is_some_and(|start| start.elapsed() >= MANUAL_CHECK_TIMEOUT) =>
            {
                Some(CheckStatus::Error("Update check timed out".into()))
            }
            Err(TryRecvError::Empty) => None,
        };
        let Some(status) = next else {
            return false;
        };
        self.receiver = None;
        self.started = None;
        self.status = status;
        true
    }
}

#[derive(Clone, Debug)]
struct StageManifest {
    tag: String,
    published: String,
    channel: UpdateChannel,
    sha256: String,
}

#[derive(Debug, Default, PartialEq)]
struct UpdateState {
    applied_tag: Option<String>,
    applied_published: Option<String>,
    failed_tag: Option<String>,
    confirmed_tag: Option<String>,
}

struct ApplyPaths {
    staged: PathBuf,
    manifest: PathBuf,
    signature: PathBuf,
    installed: PathBuf,
    state: PathBuf,
}

#[derive(Debug, PartialEq)]
enum ApplyOutcome {
    Applied,
    Discarded,
}

fn stage_paths(installed: &Path) -> ApplyPaths {
    let install_dir = installed.parent().unwrap_or_else(|| Path::new("."));
    ApplyPaths {
        staged: install_dir.join("HiyoDyna.update.exe"),
        manifest: install_dir.join("HiyoDyna.update.txt"),
        signature: install_dir.join("HiyoDyna.update.sig"),
        installed: installed.to_path_buf(),
        state: state_path(installed).unwrap_or_else(|| install_dir.join("update-state.ini")),
    }
}

fn state_path(installed: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt as _;

    let base = std::env::var_os("LOCALAPPDATA")?;
    let install_dir = installed
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let identity = fs::canonicalize(install_dir).unwrap_or_else(|_| install_dir.to_path_buf());
    let mut bytes = Vec::new();
    for unit in identity.as_os_str().encode_wide() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let hash = crate::sha256::to_hex(&crate::sha256::hash_bytes(&bytes).ok()?);
    Some(
        PathBuf::from(base)
            .join("HiyoDyna")
            .join(format!("update-state-{hash}.ini")),
    )
}

/// Reads a text file capped at `cap` bytes; oversized or non-UTF-8
/// content is treated as invalid instead of allocating without bound.
fn read_capped_text(path: &Path, cap: usize) -> Option<String> {
    use std::io::Read as _;
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > cap {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn read_manifest(path: &Path) -> Option<StageManifest> {
    parse_manifest(&read_capped_text(path, 64 * 1024)?)
}

fn parse_manifest(text: &str) -> Option<StageManifest> {
    let mut tag = None;
    let mut published = None;
    let mut channel = None;
    let mut sha256 = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.chars().any(|character| character.is_control()) {
            return None;
        }
        match key.trim() {
            "tag" => {
                if tag.is_some() {
                    return None;
                }
                tag = Some(value.to_string());
            }
            "published" => {
                if published.is_some() {
                    return None;
                }
                published = Some(value.to_string());
            }
            "channel" => {
                if channel.is_some() {
                    return None;
                }
                channel = UpdateChannel::parse(value);
            }
            "sha256" => {
                if sha256.is_some() {
                    return None;
                }
                sha256 = Some(value.to_string());
            }
            _ => {}
        }
    }
    let tag = tag?;
    if !is_valid_tag(&tag) {
        return None;
    }
    let published = published?;
    parse_rfc3339(&published)?;
    let channel = channel?;
    let sha256 = sha256?;
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(StageManifest {
        tag,
        published,
        channel,
        sha256,
    })
}

/// Writes via a per-process temp file + rename, so a crash mid-write
/// can never tear the manifest/state the next start depends on.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let temp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        fs::write(&temp, text).map_err(|error| format!("could not write {temp:?}: {error}"))?;
        fs::rename(&temp, path).map_err(|error| format!("could not replace {path:?}: {error}"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_manifest(path: &Path, manifest: &StageManifest) -> Result<(), String> {
    let text = format!(
        "tag={}\npublished={}\nchannel={}\nsha256={}\n",
        manifest.tag,
        manifest.published,
        manifest.channel.as_str(),
        manifest.sha256
    );
    write_atomic(path, &text)
}

fn parse_state(text: &str) -> UpdateState {
    let mut state = UpdateState::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "applied_tag" => state.applied_tag = Some(value.to_string()),
            "applied_published" => state.applied_published = Some(value.to_string()),
            "failed_tag" => state.failed_tag = Some(value.to_string()),
            "confirmed_tag" => state.confirmed_tag = Some(value.to_string()),
            _ => {}
        }
    }
    state
}

fn serialize_state(state: &UpdateState) -> String {
    let mut text = String::new();
    if let Some(tag) = &state.applied_tag {
        text.push_str(&format!("applied_tag={tag}\n"));
    }
    if let Some(published) = &state.applied_published {
        text.push_str(&format!("applied_published={published}\n"));
    }
    if let Some(tag) = &state.failed_tag {
        text.push_str(&format!("failed_tag={tag}\n"));
    }
    if let Some(tag) = &state.confirmed_tag {
        text.push_str(&format!("confirmed_tag={tag}\n"));
    }
    text
}

fn read_state_from(path: &Path) -> UpdateState {
    read_capped_text(path, 64 * 1024)
        .map(|text| parse_state(&text))
        .unwrap_or_default()
}

fn read_state(installed: &Path) -> UpdateState {
    read_state_from(&stage_paths(installed).state)
}

fn write_state(path: &Path, state: &UpdateState) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(error) = write_atomic(path, &serialize_state(state)) {
        log(&format!("could not write {path:?}: {error}"));
    }
}

fn repo_slug() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .strip_prefix("https://github.com/")
        .unwrap_or(env!("CARGO_PKG_REPOSITORY"))
        .trim_end_matches('/')
}

fn feed_url() -> String {
    format!("https://github.com/{}/releases.atom", repo_slug())
}

fn latest_release_url() -> String {
    format!(
        "https://api.github.com/repos/{}/releases/latest",
        repo_slug()
    )
}

fn parse_atom(text: &str) -> Result<Vec<Release>, String> {
    let document = roxmltree::Document::parse(text)
        .map_err(|error| format!("release feed is not well-formed XML: {error}"))?;
    let root = document.root_element();
    let namespace = root.tag_name().namespace();
    if !matches!(namespace, None | Some("http://www.w3.org/2005/Atom")) {
        return Err("release feed has an unexpected root namespace".to_string());
    }
    let is_atom_element = |node: roxmltree::Node<'_, '_>, name| {
        node.is_element()
            && node.tag_name().namespace() == namespace
            && node.tag_name().name() == name
    };
    let release_prefix = format!("https://github.com/{}/releases/tag/", repo_slug());
    Ok(root
        .children()
        .filter(|_| is_atom_element(root, "feed"))
        .chain(std::iter::once(root).filter(|_| is_atom_element(root, "entry")))
        .filter(|entry| is_atom_element(*entry, "entry"))
        .filter_map(|entry| {
            let tag = entry
                .children()
                .filter(|link| {
                    is_atom_element(*link, "link")
                        && link.attribute("rel").unwrap_or("alternate") == "alternate"
                        && link
                            .attribute("type")
                            .is_none_or(|kind| kind.eq_ignore_ascii_case("text/html"))
                })
                .filter_map(|link| link.attribute("href"))
                .filter_map(|href| href.strip_prefix(&release_prefix))
                // Only the entry's release page may supply a validated tag;
                // release notes can contain links to other releases.
                .find(|tag| is_valid_tag(tag))?;
            let published = entry
                .children()
                .find(|node| is_atom_element(*node, "updated"))?
                .text()?
                .trim();
            Some(Release {
                tag: tag.to_string(),
                published: published.to_string(),
            })
        })
        .collect())
}

fn parse_latest_json(text: &str) -> Result<Release, String> {
    let release = parse_json(text).map_err(|error| format!("invalid release JSON: {error}"))?;
    let tag = release
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .ok_or("release JSON has no tag_name")?;
    if !is_official_tag(tag) {
        return Err(format!(
            "release tag {tag:?} does not match the official release convention"
        ));
    }
    let published = release
        .get("published_at")
        .and_then(serde_json::Value::as_str)
        .ok_or("release JSON has no published_at")?;
    Ok(Release {
        tag: tag.to_owned(),
        published: published.to_owned(),
    })
}

#[cfg(test)]
fn select_from_atom(entries: &[Release], channel: UpdateChannel) -> Option<Release> {
    candidate_releases(
        channel,
        None,
        entries,
        pre_fallback_allowed(LatestProbe::NotFound, entries, false),
    )
    .into_iter()
    .next()
}

#[cfg(test)]
fn stable_candidate(latest: Option<Release>, atom: &[Release]) -> Option<Release> {
    let probe = if latest.is_some() {
        LatestProbe::Found
    } else {
        LatestProbe::NotFound
    };
    let allow = pre_fallback_allowed(probe, atom, false);
    candidate_releases(UpdateChannel::Stable, latest, atom, allow)
        .into_iter()
        .next()
}

fn pre_release_number(tag: &str) -> u64 {
    tag.strip_prefix("pre-")
        .and_then(|number| number.parse().ok())
        .unwrap_or(0)
}

/// Newest `pre-N` first: the atom feed is ordered by last-edit time, so an
/// edited old release can sit above a newer one.
fn pre_releases_newest_first(atom: &[Release]) -> Vec<&Release> {
    let mut releases: Vec<&Release> = atom
        .iter()
        .filter(|entry| is_pre_release(&entry.tag))
        .collect();
    releases.sort_by_key(|release| std::cmp::Reverse(pre_release_number(&release.tag)));
    releases
}

/// Outcome of probing `/releases/latest`. Only a certain `NotFound` may
/// unlock the Stable pre-release fallback; `Unavailable` (rate limit,
/// network, malformed body) falls back to the feed's officials only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LatestProbe {
    Found,
    NotFound,
    Unavailable,
}

/// Method A (RELEASING.md): until the first official release exists, Stable
/// may use the newest pre-release — but only when the probe proved there is
/// no official release, the feed has none either, and the running build is
/// not itself an official tag.
fn pre_fallback_allowed(probe: LatestProbe, atom: &[Release], running_official: bool) -> bool {
    probe == LatestProbe::NotFound
        && !running_official
        && !atom.iter().any(|entry| is_official_tag(&entry.tag))
}

/// Ordered releases to consider for a channel: the preferred kind first, and
/// every later entry as a fallback instead of committing to one release before
/// its `should_apply` guard runs.
fn candidate_releases(
    channel: UpdateChannel,
    latest: Option<Release>,
    atom: &[Release],
    allow_pre_fallback: bool,
) -> Vec<Release> {
    fn push_unique(candidates: &mut Vec<Release>, release: &Release) {
        if !candidates
            .iter()
            .any(|existing| existing.tag == release.tag)
        {
            candidates.push(release.clone());
        }
    }
    let mut candidates = Vec::new();
    match channel {
        UpdateChannel::Build => {
            for entry in pre_releases_newest_first(atom) {
                push_unique(&mut candidates, entry);
            }
        }
        UpdateChannel::Stable => {
            for release in latest
                .iter()
                .filter(|release| is_official_tag(&release.tag))
            {
                push_unique(&mut candidates, release);
            }
            for entry in atom.iter().filter(|entry| is_official_tag(&entry.tag)) {
                push_unique(&mut candidates, entry);
            }
            // With any official candidate present the channel stops there;
            // pre-releases are the documented no-official-release fallback.
            if allow_pre_fallback && candidates.is_empty() {
                for entry in pre_releases_newest_first(atom) {
                    push_unique(&mut candidates, entry);
                }
            }
        }
    }
    candidates
}

/// The first candidate that is not blocked by an earlier failure and that the
/// downgrade guard accepts. The feed is ordered by last-edit time, so a
/// rejected first entry must not hide a newer release further down.
fn choose_release<'a>(
    candidates: &'a [Release],
    failed_tag: Option<&str>,
    applied_tag: Option<&str>,
    applied_time: Option<i64>,
    installed_time: Option<i64>,
    embedded_tag: Option<&str>,
) -> Option<&'a Release> {
    for release in candidates {
        if failed_tag == Some(release.tag.as_str()) {
            log(&format!(
                "skipping {} after an earlier apply failure",
                release.tag
            ));
            continue;
        }
        if should_apply(
            release,
            applied_tag,
            applied_time,
            installed_time,
            embedded_tag,
        ) {
            return Some(release);
        }
    }
    None
}

fn parse_rfc3339(text: &str) -> Option<i64> {
    let (date, rest) = text.trim().split_once(['T', 't'])?;
    let (time, offset) = split_offset(rest)?;
    let (whole, fraction) = match time.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (time, None),
    };
    if let Some(fraction) = fraction
        && (fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }

    let mut date_parts = date.split('-');
    let year_text = date_parts.next()?;
    // RFC 3339 years are exactly four digits; anything longer would let
    // the day arithmetic below overflow on hostile feed values.
    if year_text.len() != 4 {
        return None;
    }
    let year = number(year_text)?;
    let month = number(date_parts.next()?)?;
    let day = number(date_parts.next()?)?;
    if date_parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    if day < 1 || day > days_in_month(year, month) {
        return None;
    }

    let mut time_parts = whole.split(':');
    let hour = number(time_parts.next()?)?;
    let minute = number(time_parts.next()?)?;
    let second = number(time_parts.next()?)?;
    if time_parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    days.checked_mul(86_400)?
        .checked_add(hour * 3_600 + minute * 60 + second - offset)
}

fn should_apply(
    release: &Release,
    applied_tag: Option<&str>,
    applied_time: Option<i64>,
    installed_time: Option<i64>,
    embedded_tag: Option<&str>,
) -> bool {
    if applied_tag == Some(release.tag.as_str()) || embedded_tag == Some(release.tag.as_str()) {
        return false;
    }
    // Comparable tags (pre-N and vX.Y.Z-N) are ordered numerically. The atom
    // feed is sorted by last-edit time, so timestamp comparison alone would
    // downgrade every Build user whenever an old release note is edited.
    let mut comparable = false;
    for reference in [applied_tag, embedded_tag].into_iter().flatten() {
        if let Some(newer) = tag_is_newer(&release.tag, reference) {
            comparable = true;
            if !newer {
                return false;
            }
        }
    }
    if comparable {
        return true;
    }
    let Some(published) = parse_rfc3339(&release.published) else {
        return false;
    };
    match applied_time.or(installed_time) {
        Some(installed) => published > installed,
        None => true,
    }
}

/// Numeric order for comparable tags: `pre-N` and `vX.Y.Z-N`. Returns `None`
/// when either tag is not comparable or the two kinds differ; such pairs fall
/// back to the timestamp comparison.
fn tag_is_newer(candidate: &str, applied: &str) -> Option<bool> {
    let order = |tag: &str| -> Option<(u8, u64, u64, u64, u64)> {
        if let Some(number) = tag.strip_prefix("pre-") {
            return number.parse::<u64>().ok().map(|n| (0, n, 0, 0, 0));
        }
        let rest = tag.strip_prefix('v')?;
        let (version, build) = rest.rsplit_once('-')?;
        let build = build.parse::<u64>().ok()?;
        let mut parts = version.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some((1, major, minor, patch, build))
    };
    let candidate = order(candidate)?;
    let applied = order(applied)?;
    if candidate.0 != applied.0 {
        return None;
    }
    Some(candidate > applied)
}

fn select_release(
    channel: UpdateChannel,
    running_official: bool,
) -> Result<Option<Release>, String> {
    Ok(select_candidates(channel, running_official)?
        .into_iter()
        .next())
}

fn select_candidates(
    channel: UpdateChannel,
    running_official: bool,
) -> Result<Vec<Release>, String> {
    match channel {
        UpdateChannel::Build => Ok(candidate_releases(channel, None, &fetch_atom()?, false)),
        UpdateChannel::Stable => {
            let (latest, probe) = match crate::net::get_with_timeout(
                &latest_release_url(),
                1024 * 1024,
                METADATA_TIMEOUT,
            ) {
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => match parse_latest_json(&text) {
                        Ok(release) => (Some(release), LatestProbe::Found),
                        Err(error) => {
                            log(&format!("could not use the latest release: {error}"));
                            (None, LatestProbe::Unavailable)
                        }
                    },
                    Err(error) => {
                        log(&format!("release JSON is not UTF-8: {error}"));
                        (None, LatestProbe::Unavailable)
                    }
                },
                Err(error) if error.status == Some(404) => (None, LatestProbe::NotFound),
                Err(error) => {
                    // Rate limits and transient failures still leave the
                    // atom feed usable; officials from it are safe to use,
                    // but this probe proves nothing about pre-releases.
                    log(&format!(
                        "latest release unavailable ({error}); falling back to the release feed"
                    ));
                    (None, LatestProbe::Unavailable)
                }
            };
            let (atom, atom_ok) = atom_or_empty(fetch_atom());
            let allow = atom_ok && pre_fallback_allowed(probe, &atom, running_official);
            Ok(candidate_releases(channel, latest, &atom, allow))
        }
    }
}

/// A failed atom fetch must not discard a successfully probed
/// `/latest` release on Stable; it only disables the pre-release
/// fallback (whose proof comes from the feed). Build propagates errors.
fn atom_or_empty(atom: Result<Vec<Release>, String>) -> (Vec<Release>, bool) {
    match atom {
        Ok(releases) => (releases, true),
        Err(error) => {
            log(&format!(
                "release feed unavailable ({error}); falling back to the latest release only"
            ));
            (Vec::new(), false)
        }
    }
}

fn fetch_atom() -> Result<Vec<Release>, String> {
    let bytes = crate::net::get_with_timeout(&feed_url(), 1024 * 1024, METADATA_TIMEOUT)
        .map_err(|error| error.to_string())?;
    let text =
        String::from_utf8(bytes).map_err(|error| format!("release feed is not UTF-8: {error}"))?;
    parse_atom(&text)
}

fn parse_json(text: &str) -> Result<serde_json::Value, serde_json::Error> {
    // Windows PowerShell writes install.json with a UTF-8 BOM.
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
}

fn is_pre_release(tag: &str) -> bool {
    tag.strip_prefix("pre-").is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn is_official_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix('v') else {
        return false;
    };
    let Some((version, build)) = rest.rsplit_once('-') else {
        return false;
    };
    if build.is_empty() || !build.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let mut parts = version.split('.');
    for _ in 0..3 {
        let Some(part) = parts.next() else {
            return false;
        };
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
    }
    parts.next().is_none()
}

fn is_valid_tag(tag: &str) -> bool {
    is_pre_release(tag) || is_official_tag(tag)
}

fn split_offset(text: &str) -> Option<(&str, i64)> {
    if let Some(time) = text.strip_suffix(['Z', 'z']) {
        return Some((time, 0));
    }
    let index = text.find(['+', '-'])?;
    let (time, zone) = text.split_at(index);
    let sign = if zone.starts_with('-') { -1 } else { 1 };
    let (hours, minutes) = zone[1..].split_once(':')?;
    let hours = number(hours)?;
    let minutes = number(minutes)?;
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some((time, sign * (hours * 3_600 + minutes * 60)))
}

fn number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (month + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn old_path(installed: &Path) -> PathBuf {
    let mut path = installed.as_os_str().to_os_string();
    path.push(".old");
    PathBuf::from(path)
}

fn apply_staged_update(
    paths: &ApplyPaths,
    current_channel: UpdateChannel,
    launch: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<ApplyOutcome, String> {
    apply_staged_update_with_rename(
        paths,
        current_channel,
        launch,
        |from, to| fs::rename(from, to),
        &production_public_blob(),
    )
}

fn apply_staged_update_with_rename(
    paths: &ApplyPaths,
    current_channel: UpdateChannel,
    launch: &mut dyn FnMut(&Path) -> Result<(), String>,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    public_blob: &[u8],
) -> Result<ApplyOutcome, String> {
    let manifest = read_manifest(&paths.manifest).ok_or("staged update has no valid manifest")?;
    let digest = crate::sha256::hash_file(&paths.staged, STAGED_EXE_MAX_BYTES as u64)?;
    let actual = crate::sha256::to_hex(&digest);
    if !actual.eq_ignore_ascii_case(manifest.sha256.trim()) {
        // Remember the failed tag before the manifest is discarded; otherwise
        // record_failed after this error finds nothing and a corrupt stage is
        // re-downloaded and re-discarded every 30 minutes forever.
        let mut state = read_state_from(&paths.state);
        state.failed_tag = Some(manifest.tag.clone());
        write_state(&paths.state, &state);
        discard_stage(paths);
        return Err("staged update failed its SHA-256 check".to_string());
    }
    if !verify_staged_signature(paths, &digest, public_blob) {
        let mut state = read_state_from(&paths.state);
        state.failed_tag = Some(manifest.tag.clone());
        write_state(&paths.state, &state);
        discard_stage(paths);
        return Err("staged update failed signature verification".to_string());
    }

    if !stage_should_apply(paths, current_channel, &manifest) {
        discard_stage(paths);
        return Ok(ApplyOutcome::Discarded);
    }

    let old = old_path(&paths.installed);
    if paths.installed.exists() {
        let _ = fs::remove_file(&old);
    } else if old.exists() {
        rename(&old, &paths.installed)
            .map_err(|error| format!("could not restore the previous exe: {error}"))?;
    }
    let had_installed = paths.installed.exists();
    if had_installed {
        rename(&paths.installed, &old)
            .map_err(|error| format!("could not back up the installed exe: {error}"))?;
    }
    if let Err(error) = rename(&paths.staged, &paths.installed) {
        let mut errors = vec![format!(
            "could not install the staged exe from {} to {}: {error}",
            paths.staged.display(),
            paths.installed.display()
        )];
        if had_installed && let Err(restore) = rename(&old, &paths.installed) {
            errors.push(format!(
                "could not restore the previous exe from {} to {}: {restore}",
                old.display(),
                paths.installed.display()
            ));
        }
        return Err(errors.join("; "));
    }

    if let Err(error) = launch(&paths.installed) {
        let mut errors = vec![format!("could not launch the updated exe: {error}")];
        if let Err(rollback) = rename(&paths.installed, &paths.staged) {
            errors.push(format!(
                "could not return the failed exe to the staged path {:?}: {rollback}",
                paths.staged
            ));
        }
        if had_installed && let Err(restore) = rename(&old, &paths.installed) {
            errors.push(format!(
                "could not restore the previous exe from {:?}: {restore}",
                old
            ));
        }
        let mut state = read_state_from(&paths.state);
        state.failed_tag = Some(manifest.tag.clone());
        write_state(&paths.state, &state);
        return Err(errors.join("; "));
    }

    write_state(
        &paths.state,
        &UpdateState {
            applied_tag: Some(manifest.tag.clone()),
            applied_published: Some(manifest.published.clone()),
            failed_tag: None,
            confirmed_tag: None,
        },
    );
    let _ = fs::remove_file(&paths.manifest);
    let _ = fs::remove_file(&paths.signature);
    Ok(ApplyOutcome::Applied)
}

fn discard_stage(paths: &ApplyPaths) {
    let _ = fs::remove_file(&paths.staged);
    let _ = fs::remove_file(&paths.manifest);
    let _ = fs::remove_file(&paths.signature);
}

fn production_public_blob() -> Vec<u8> {
    decode_hex(SIGNING_PUBLIC_KEY_BLOB_HEX).unwrap_or_default()
}

fn verify_staged_signature(paths: &ApplyPaths, digest: &[u8; 32], public_blob: &[u8]) -> bool {
    read_capped_text(&paths.signature, 4096)
        .and_then(|text| decode_hex(&text))
        .is_some_and(|signature| verify_detached_signature(digest, &signature, public_blob).is_ok())
}

fn record_failed(paths: &ApplyPaths) {
    let Some(manifest) = read_manifest(&paths.manifest) else {
        return;
    };
    let mut state = read_state_from(&paths.state);
    state.failed_tag = Some(manifest.tag);
    write_state(&paths.state, &state);
}

fn stage_should_apply(
    paths: &ApplyPaths,
    channel: UpdateChannel,
    manifest: &StageManifest,
) -> bool {
    if manifest.channel != channel {
        return false;
    }
    let state = read_state_from(&paths.state);
    if state.failed_tag.as_deref() == Some(manifest.tag.as_str()) {
        return false;
    }
    let applied_time = state.applied_published.as_deref().and_then(parse_rfc3339);
    let release = Release {
        tag: manifest.tag.clone(),
        published: manifest.published.clone(),
    };
    should_apply(
        &release,
        state.applied_tag.as_deref(),
        applied_time,
        installed_time_near(&paths.installed),
        BUILD_TAG,
    )
}

fn installed_time_near(exe: &Path) -> Option<i64> {
    let directory = exe.parent()?;
    let install_json = read_capped_text(&directory.join("install.json"), 64 * 1024);
    installed_time_from(install_json.as_deref()).or_else(|| {
        fs::metadata(exe)
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(epoch_seconds)
    })
}

fn installed_time_from(install_json: Option<&str>) -> Option<i64> {
    let metadata = parse_json(install_json?).ok()?;
    parse_rfc3339(metadata.get("installedAt")?.as_str()?)
}

fn epoch_seconds(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs() as i64)
}

/// CNG `ECCPUBLICBLOB` (BCRYPT_ECCKEY_BLOB header + P-256 x||y) for the
/// release signing key. The matching private key lives only in the
/// release workflow's `HIYODYNA_SIGNING_KEY` secret; rotating it means
/// publishing an app with the new blob before signing with the new key.
/// A key held in CI raises the bar against token compromise (the
/// attacker needs a second exfiltration step) without stopping an
/// attacker who already owns CI — that residual risk is accepted.
const SIGNING_PUBLIC_KEY_BLOB_HEX: &str = "45435331200000007b97d48b8b764acf1988958aebc99db34b2b8da07fc99f33faf7dcbbf04b8670fde287a8e8d25dc03b632e18ea615bf54ea8bbadc2ba5cdd77c92086e260bf19";

#[cfg(test)]
const FIXTURE_PUBLIC_BLOB_HEX: &str = "4543533120000000b7ad921e7d6f285767985af4c9470181f06d3222f94148dc2bb8fb6f17083da571cf26339f85566986b47313dac127762a96d6c06c98651c26cc863a7dcd868c";

#[cfg(test)]
const FIXTURE_SIG_NEW_HEX: &str = "3448f85edfb2b3bc517fcee75ff8d9934146a65182cac5beca0a1097b5bf705f2d40c443c7bfab9b72b57761784169cecdfdca6cccc270f2b474fc07f3dc662f";

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let digit = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    let mut decoded = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().as_chunks::<2>().0 {
        decoded.push((digit(pair[0])? << 4) | digit(pair[1])?);
    }
    Some(decoded)
}

/// Verifies a detached ECDSA P-256 signature (raw R||S, 64 bytes) over a
/// SHA-256 digest with CNG. No new dependency: the cryptography feature
/// of `windows-sys` is already enabled for BCrypt SHA-256.
fn verify_detached_signature(
    digest: &[u8; 32],
    signature: &[u8],
    public_blob: &[u8],
) -> Result<(), String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_ALG_HANDLE, BCRYPT_ECCPUBLIC_BLOB, BCRYPT_ECDSA_P256_ALGORITHM, BCRYPT_KEY_HANDLE,
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptImportKeyPair,
        BCryptOpenAlgorithmProvider, BCryptVerifySignature,
    };
    if signature.len() != 64 || public_blob.len() != 72 {
        return Err("signature or public key has an unexpected length".into());
    }
    // SAFETY: every handle is created here, checked, and closed/destroyed
    // on all paths; the blob and signature buffers outlive the calls.
    unsafe {
        let mut algorithm: BCRYPT_ALG_HANDLE = std::ptr::null_mut();
        let status = BCryptOpenAlgorithmProvider(
            &mut algorithm,
            BCRYPT_ECDSA_P256_ALGORITHM,
            std::ptr::null(),
            0,
        );
        if status < 0 {
            return Err(format!(
                "BCryptOpenAlgorithmProvider failed (NTSTATUS {:08x})",
                status as u32
            ));
        }
        let mut key: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
        let status = BCryptImportKeyPair(
            algorithm,
            std::ptr::null_mut(),
            BCRYPT_ECCPUBLIC_BLOB,
            &mut key,
            public_blob.as_ptr(),
            public_blob.len() as u32,
            0,
        );
        if status < 0 {
            BCryptCloseAlgorithmProvider(algorithm, 0);
            return Err(format!(
                "BCryptImportKeyPair failed (NTSTATUS {:08x})",
                status as u32
            ));
        }
        let status = BCryptVerifySignature(
            key,
            std::ptr::null(),
            digest.as_ptr(),
            digest.len() as u32,
            signature.as_ptr(),
            signature.len() as u32,
            0,
        );
        BCryptDestroyKey(key);
        BCryptCloseAlgorithmProvider(algorithm, 0);
        if status < 0 {
            return Err(format!(
                "signature verification failed (NTSTATUS {:08x})",
                status as u32
            ));
        }
    }
    Ok(())
}

fn stage_bytes(
    installed: &Path,
    bytes: &[u8],
    manifest: &StageManifest,
    signature_hex: &str,
    public_blob: &[u8],
) -> Result<ApplyPaths, String> {
    let install_dir = installed
        .parent()
        .ok_or("the installed exe has no parent directory")?;
    if !install_dir.is_dir() {
        return Err(format!(
            "install directory {install_dir:?} does not exist or is not writable"
        ));
    }
    let paths = stage_paths(installed);
    let digest = crate::sha256::hash_bytes(bytes)?;
    let actual = crate::sha256::to_hex(&digest);
    if !actual.eq_ignore_ascii_case(manifest.sha256.trim()) {
        discard_stage(&paths);
        return Err(format!("SHA-256 mismatch for {}", manifest.tag));
    }
    let signature = decode_hex(signature_hex.trim());
    if signature
        .as_deref()
        .is_none_or(|signature| verify_detached_signature(&digest, signature, public_blob).is_err())
    {
        discard_stage(&paths);
        return Err("the update signature is invalid".to_string());
    }

    let part = install_dir.join("HiyoDyna.update.part");
    let result = (|| {
        let _ = fs::remove_file(&paths.staged);
        let _ = fs::remove_file(&paths.manifest);
        let _ = fs::remove_file(&paths.signature);
        fs::write(&part, bytes).map_err(|error| format!("could not write {part:?}: {error}"))?;
        fs::rename(&part, &paths.staged).map_err(|error| {
            format!(
                "could not stage the update from {part:?} to {:?}: {error}",
                paths.staged
            )
        })?;
        fs::write(&paths.signature, signature_hex.trim())
            .map_err(|error| format!("could not write {:?}: {error}", paths.signature))?;
        write_manifest(&paths.manifest, manifest)
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(&part);
        discard_stage(&paths);
        return Err(error);
    }
    Ok(paths)
}

fn prepare_stage(installed: &Path) -> Result<ApplyPaths, String> {
    let install_dir = installed
        .parent()
        .ok_or("the installed exe has no parent directory")?;
    let paths = stage_paths(installed);
    if !install_dir.is_dir() {
        return Err(format!("install directory {install_dir:?} does not exist"));
    }
    let probe = install_dir.join("HiyoDyna.update.probe");
    if fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&probe)
        .is_err()
    {
        return Err(format!("install directory {install_dir:?} is not writable"));
    }
    let _ = fs::remove_file(&probe);
    Ok(paths)
}

fn stage_is_current(
    paths: &ApplyPaths,
    release: &Release,
    channel: UpdateChannel,
    public_blob: &[u8],
) -> bool {
    let Some(manifest) = read_manifest(&paths.manifest) else {
        return false;
    };
    if manifest.tag != release.tag || manifest.channel != channel || !paths.staged.is_file() {
        return false;
    }
    match crate::sha256::hash_file(&paths.staged, STAGED_EXE_MAX_BYTES as u64) {
        Ok(digest) => {
            crate::sha256::to_hex(&digest).eq_ignore_ascii_case(manifest.sha256.trim())
                && verify_staged_signature(paths, &digest, public_blob)
        }
        Err(_) => false,
    }
}

fn download_and_stage(
    release: &Release,
    channel: UpdateChannel,
    installed: &Path,
) -> Result<ApplyPaths, String> {
    let _guard = try_acquire_update_mutex().ok_or("another update operation is in progress")?;
    let paths = prepare_stage(installed)?;
    if stage_is_current(&paths, release, channel, &production_public_blob()) {
        return Ok(paths);
    }
    discard_stage(&paths);
    // One retry: a download cut off mid-transfer (asleep machine, network
    // change) fails its SHA-256 check, and starting again usually lands
    // the whole file. Deterministic local errors are not retried.
    let mut attempt = 0_u32;
    loop {
        match download_and_stage_once(release, channel, installed) {
            Ok(staged) => return Ok(staged),
            Err(error) => {
                if !should_retry_download(attempt, &error) {
                    return Err(error);
                }
                attempt += 1;
                discard_stage(&paths);
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// Whether a failed staging attempt earns one more try.
fn should_retry_download(attempt: u32, error: &str) -> bool {
    attempt == 0 && !error.starts_with("install directory")
}

fn download_and_stage_once(
    release: &Release,
    channel: UpdateChannel,
    installed: &Path,
) -> Result<ApplyPaths, String> {
    // encode_tag keeps the asset URL canonical even if a future tag gains
    // reserved characters; classify() already uses it for the release page.
    let base = format!(
        "https://github.com/{}/releases/download/{}",
        repo_slug(),
        encode_tag(&release.tag)
    );
    let hash = crate::net::get_with_timeout(
        &format!("{base}/HiyoDyna.exe.sha256"),
        1024,
        METADATA_TIMEOUT,
    )
    .map_err(|error| format!("could not download the update hash: {error}"))?;
    let hash = String::from_utf8(hash)
        .map_err(|error| format!("the update hash is not UTF-8: {error}"))?;
    let sha256 = hash
        .split_whitespace()
        .next()
        .ok_or("the update hash is empty")?
        .to_string();
    if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("the update hash is invalid: {sha256}"));
    }
    let signature =
        crate::net::get_with_timeout(&format!("{base}/HiyoDyna.exe.sig"), 1024, METADATA_TIMEOUT)
            .map_err(|error| format!("could not download the update signature: {error}"))?;
    let signature = String::from_utf8(signature)
        .map_err(|error| format!("the update signature is not UTF-8: {error}"))?;
    if decode_hex(&signature).is_none_or(|decoded| decoded.len() != 64) {
        return Err("the update signature is invalid".to_string());
    }

    let bytes = crate::net::get(&format!("{base}/HiyoDyna.exe"), STAGED_EXE_MAX_BYTES)
        .map_err(|error| format!("could not download the update: {error}"))?;
    let manifest = StageManifest {
        tag: release.tag.clone(),
        published: release.published.clone(),
        channel,
        sha256,
    };
    stage_bytes(
        installed,
        &bytes,
        &manifest,
        &signature,
        &production_public_blob(),
    )
}

// WM_APP+5/+6 are taken by the island's cancel-seek and quick-action
// messages; the update messages must stay disjoint from window.rs so the
// run-loop arms do not shadow each other.
pub(crate) const WM_APP_UPDATE_READY: u32 = WM_APP + 8;
pub(crate) const WM_APP_UPDATE_STATUS: u32 = WM_APP + 9;
pub(crate) const UPDATE_INTERVAL_MILLISECONDS: u32 = 30 * 60 * 1000;
const UPDATE_MUTEX_NAME: &str = "Local\\HiyoDynaUpdate";

static UPDATE_READY: AtomicBool = AtomicBool::new(false);
static APP_EXITING: AtomicBool = AtomicBool::new(false);
static PENDING_STATUS: AtomicI32 = AtomicI32::new(-1);

#[derive(Default)]
struct PendingCheck(Option<(UpdateChannel, bool)>);

impl PendingCheck {
    fn queue(&mut self, channel: UpdateChannel, manual: bool) {
        self.0 = Some((channel, manual));
    }

    fn take(&mut self) -> Option<(UpdateChannel, bool)> {
        self.0.take()
    }
}

struct CheckState {
    in_flight: bool,
    pending: PendingCheck,
}

static CHECK_STATE: Mutex<CheckState> = Mutex::new(CheckState {
    in_flight: false,
    pending: PendingCheck(None),
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateResult {
    UpToDate = 0,
    NoRelease = 1,
    Failed = 2,
}

enum CheckOutcome {
    Ready,
    Status(UpdateResult),
}

#[derive(Debug, PartialEq)]
enum PendingAction {
    None,
    Discard,
    Apply,
}

pub(crate) fn request_check(hwnd: HWND, channel: UpdateChannel, manual: bool) {
    {
        let mut state = CHECK_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.in_flight {
            state.pending.queue(channel, manual);
            return;
        }
        state.in_flight = true;
    }
    let hwnd_value = hwnd as isize;
    let spawned = std::thread::Builder::new()
        .name("hiyodyna-update-check".into())
        .spawn(move || {
            // A panic anywhere in the loop must not wedge CHECK_STATE
            // with in_flight stuck true until restart.
            struct InFlightGuard;
            impl Drop for InFlightGuard {
                fn drop(&mut self) {
                    CHECK_STATE
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .in_flight = false;
                }
            }
            let _guard = InFlightGuard;
            let mut channel = channel;
            let mut manual = manual;
            loop {
                let outcome = perform_check(channel);
                match outcome {
                    CheckOutcome::Ready => {
                        signal_ready();
                        // SAFETY: hwnd_value is the island window captured at request_check start; the message carries
                        // scalars only and is posted asynchronously.
                        unsafe {
                            if PostMessageW(hwnd_value as HWND, WM_APP_UPDATE_READY, 0, 0) == 0 {
                                log(&format!(
                                    "could not post the update-ready message: {}",
                                    std::io::Error::last_os_error()
                                ));
                            }
                        }
                    }
                    // SAFETY: same captured live hwnd as the ready post above; the status payload is a scalar code.
                    CheckOutcome::Status(result) if manual => unsafe {
                        if PostMessageW(
                            hwnd_value as HWND,
                            WM_APP_UPDATE_STATUS,
                            1,
                            result as isize,
                        ) == 0
                        {
                            log(&format!(
                                "could not post the update-status message: {}",
                                std::io::Error::last_os_error()
                            ));
                        }
                    },
                    CheckOutcome::Status(_) => {}
                }
                let next = {
                    let mut state = CHECK_STATE
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match state.pending.take() {
                        Some(next) => Some(next),
                        None => {
                            state.in_flight = false;
                            None
                        }
                    }
                };
                match next {
                    Some((next_channel, next_manual)) => {
                        channel = next_channel;
                        manual = next_manual;
                    }
                    None => break,
                }
            }
        });
    if let Err(error) = spawned {
        log(&format!("could not start the update check thread: {error}"));
        let mut state = CHECK_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.in_flight = false;
    }
}

/// Non-consuming peek so the window loop can defer the restart while the
/// user is mid-interaction and retry on the next clock tick.
pub(crate) fn update_ready() -> bool {
    UPDATE_READY.load(Ordering::SeqCst)
}

pub(crate) fn take_ready() -> bool {
    UPDATE_READY.swap(false, Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn set_update_ready_for_test(value: bool) {
    UPDATE_READY.store(value, Ordering::SeqCst);
}

pub(crate) fn store_status(result: isize) {
    PENDING_STATUS.store(result as i32, Ordering::SeqCst);
}

pub(crate) fn take_status() -> Option<isize> {
    match PENDING_STATUS.swap(-1, Ordering::SeqCst) {
        -1 => None,
        result => Some(result as isize),
    }
}

pub(crate) fn restart_for_update() -> bool {
    if APP_EXITING.load(Ordering::SeqCst) {
        return false;
    }
    let channel = Settings::load().update;
    if pending_action(channel) != PendingAction::Apply {
        return false;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            log(&format!("could not locate the running exe: {error}"));
            return false;
        }
    };
    if is_dev_build_path(&exe) {
        log("skipping the update restart from a cargo target path");
        return false;
    }
    match Command::new(&exe)
        .arg("--apply-update")
        .arg(std::process::id().to_string())
        .spawn()
    {
        Ok(_) => {
            log("exiting to apply the staged update");
            true
        }
        Err(error) => {
            log(&format!("could not start the update helper: {error}"));
            false
        }
    }
}

pub(crate) fn mark_app_exiting() {
    APP_EXITING.store(true, Ordering::SeqCst);
}

pub(crate) fn discard_staged_for(channel: UpdateChannel) {
    if pending_action(channel) == PendingAction::Discard {
        // The apply helper owns the staged pair while it holds the named
        // mutex; skip rather than race its rename/launch.
        let Some(_guard) = try_acquire_update_mutex() else {
            log("skipping the staged discard; another update operation is in progress");
            return;
        };
        if let Ok(exe) = std::env::current_exe() {
            discard_stage(&stage_paths(&exe));
        }
    }
}

pub(crate) fn is_apply_helper_invocation() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument.to_string_lossy() == "--apply-update")
}

pub(crate) fn run_apply_helper() {
    let Some(pid) = std::env::args_os()
        .nth(2)
        .and_then(|argument| argument.to_string_lossy().parse::<u32>().ok())
    else {
        log("the update helper was started without a process id");
        return;
    };
    let Some(_guard) = acquire_update_mutex() else {
        return;
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            log(&format!(
                "the update helper could not locate its exe: {error}"
            ));
            return;
        }
    };
    if is_dev_build_path(&exe) {
        log("the update helper refused to run from a cargo target path");
        return;
    }
    // SAFETY: pid comes from the CLI argument; rights are minimal (synchronize + query-limited) and
    // the handle is closed on all three paths below.
    let handle = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if handle.is_null() {
        // SAFETY: read immediately after the failing OpenProcess, before any other API call can
        // overwrite it.
        let error = unsafe { GetLastError() };
        if error != ERROR_INVALID_PARAMETER {
            log(&format!(
                "could not open the previous process {pid} (Windows error {error})"
            ));
            return;
        }
        log(&format!("the previous process {pid} already exited"));
    } else {
        // The pid arrives on the command line, so any local caller could pass
        // an unrelated process. Only wait for a process that really is this
        // executable; the installed file may legitimately be renamed, so
        // identity is the full path, not the conventional file name.
        let is_hiyo =
            process_image_path(handle).is_some_and(|path| same_executable_path(&path, &exe));
        if !is_hiyo {
            log(&format!(
                "process {pid} is not HiyoDyna; refusing to apply the update"
            ));
            // SAFETY: handle is the open process handle from above, closed exactly once on this path.
            unsafe { CloseHandle(handle) };
            return;
        }
        // SAFETY: the handle stays pinned open across the wait so pid reuse cannot redirect it; closed
        // immediately after.
        let wait = unsafe { WaitForSingleObject(handle, 30_000) };
        // SAFETY: the same pinned process handle, closed exactly once after the wait.
        unsafe { CloseHandle(handle) };
        if wait != WAIT_OBJECT_0 {
            log("timed out waiting for HiyoDyna to exit");
            return;
        }
    }

    let channel = Settings::load().update;
    let paths = stage_paths(&exe);
    if !paths.manifest.is_file() {
        log(&format!(
            "no staged update is pending at {:?}",
            paths.manifest
        ));
        launch_installed(&paths);
        return;
    }
    let mut launch = |path: &Path| -> Result<(), String> {
        Command::new(path)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("{error}"))
    };
    match apply_staged_update(&paths, channel, &mut launch) {
        Ok(ApplyOutcome::Applied) => log("applied the staged update"),
        Ok(ApplyOutcome::Discarded) => {
            log("discarded the staged update");
            launch_installed(&paths);
        }
        Err(error) => {
            log(&format!("could not apply the staged update: {error}"));
            record_failed(&paths);
            launch_installed(&paths);
        }
    }
}

pub(crate) fn apply_pending_update() -> bool {
    let Some(exe) = std::env::current_exe().ok() else {
        return false;
    };
    if is_dev_build_path(&exe) {
        log("skipping the pending update from a cargo target path");
        return false;
    }
    let channel = Settings::load().update;
    match pending_action(channel) {
        PendingAction::None => false,
        PendingAction::Discard => {
            discard_staged_for(channel);
            false
        }
        PendingAction::Apply => {
            match Command::new(&exe)
                .arg("--apply-update")
                .arg(std::process::id().to_string())
                .spawn()
            {
                Ok(_) => true,
                Err(error) => {
                    log(&format!(
                        "could not start the update helper at startup: {error}"
                    ));
                    false
                }
            }
        }
    }
}

fn should_delete_old(applied: Option<&str>, confirmed: Option<&str>) -> bool {
    matches!((applied, confirmed), (Some(applied), Some(confirmed)) if applied == confirmed)
}

/// Records that the version applied by the last update has started and
/// presented successfully, so its `.old` rollback binary may be deleted
/// at the next startup. Until then `.old` survives: a build that crashes
/// during init must remain recoverable across restarts.
pub(crate) fn confirm_running_version() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let paths = stage_paths(&exe);
    let mut state = read_state_from(&paths.state);
    if state.confirmed_tag.is_none()
        && let Some(applied) = state.applied_tag.clone()
    {
        state.confirmed_tag = Some(applied);
        write_state(&paths.state, &state);
    }
}

pub(crate) fn cleanup_old_binary() {
    let Some(exe) = std::env::current_exe().ok() else {
        return;
    };
    cleanup_old_binary_at(&exe);
}

fn cleanup_old_binary_at(exe: &Path) {
    let state = read_state(exe);
    if should_delete_old(state.applied_tag.as_deref(), state.confirmed_tag.as_deref()) {
        let _ = fs::remove_file(old_path(exe));
    }
    let Some(install_dir) = exe.parent() else {
        return;
    };
    let paths = stage_paths(exe);
    let _ = fs::remove_file(install_dir.join("HiyoDyna.update.part"));
    if !paths.staged.exists() {
        let _ = fs::remove_file(&paths.manifest);
        let _ = fs::remove_file(&paths.signature);
    }
}

pub(crate) fn applied_tag() -> Option<String> {
    std::env::current_exe()
        .ok()
        .map(|exe| read_state(&exe))
        .unwrap_or_default()
        .applied_tag
        .or_else(|| {
            BUILD_TAG
                .filter(|tag| !tag.trim().is_empty())
                .map(std::string::ToString::to_string)
        })
}

pub(crate) fn log_path() -> String {
    std::env::var_os("LOCALAPPDATA")
        .map(|base| {
            PathBuf::from(base)
                .join("HiyoDyna")
                .join("auto-update.log")
                .display()
                .to_string()
        })
        .unwrap_or_else(|| "auto-update.log".to_string())
}

pub(crate) fn log(message: &str) {
    // Mirror into the unified debug log; auto-update.log below stays
    // the dedicated record either way.
    crate::debug_log::info!("update", "{message}");
    let path = log_path();
    let path = Path::new(&path);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() > 1024 * 1024) {
        let old = path.with_extension("log.old");
        let _ = fs::remove_file(&old);
        let _ = fs::rename(path, old);
    }
    let line = format!("[{}] {message}\n", timestamp());
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

fn perform_check(channel: UpdateChannel) -> CheckOutcome {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            log(&format!("could not locate the running exe: {error}"));
            return CheckOutcome::Status(UpdateResult::Failed);
        }
    };
    if is_dev_build_path(&exe) {
        log("skipping the update check from a cargo target path");
        return CheckOutcome::Status(UpdateResult::UpToDate);
    }

    let state = read_state(&exe);
    let running_official = state.applied_tag.as_deref().is_some_and(is_official_tag)
        || BUILD_TAG.is_some_and(is_official_tag);
    let candidates = match select_candidates(channel, running_official) {
        Ok(candidates) => candidates,
        Err(error) => {
            log(&format!("the {} check failed: {error}", channel.label()));
            return CheckOutcome::Status(UpdateResult::Failed);
        }
    };
    let Some(first) = candidates.first() else {
        log(&format!("no {} release is available", channel.label()));
        return CheckOutcome::Status(UpdateResult::NoRelease);
    };

    let applied_time = state.applied_published.as_deref().and_then(parse_rfc3339);
    let release = match choose_release(
        &candidates,
        state.failed_tag.as_deref(),
        state.applied_tag.as_deref(),
        applied_time,
        installed_time_near(&exe),
        BUILD_TAG,
    ) {
        Some(release) => release.clone(),
        None => {
            log(&format!(
                "{} is up to date ({})",
                channel.label(),
                first.tag
            ));
            return CheckOutcome::Status(UpdateResult::UpToDate);
        }
    };

    // A channel switch or an exiting app invalidates the work before any
    // bytes move; these were previously checked only after the download.
    if APP_EXITING.load(Ordering::SeqCst) {
        log("skipping the update check because HiyoDyna is exiting");
        return CheckOutcome::Status(UpdateResult::UpToDate);
    }
    if Settings::load().update != channel {
        log("skipping the update check because the channel changed");
        return CheckOutcome::Status(UpdateResult::UpToDate);
    }

    log(&format!(
        "downloading {} from the {} channel",
        release.tag,
        channel.label()
    ));
    let paths = match download_and_stage(&release, channel, &exe) {
        Ok(paths) => paths,
        Err(error) => {
            log(&format!("could not download {}: {error}", release.tag));
            return CheckOutcome::Status(UpdateResult::Failed);
        }
    };
    // The checks before the download shrink this window; these cover the
    // seconds the download itself was in flight.
    if Settings::load().update != channel {
        discard_stage(&paths);
        log("discarded the staged update because the channel changed");
        return CheckOutcome::Status(UpdateResult::UpToDate);
    }
    if APP_EXITING.load(Ordering::SeqCst) {
        discard_stage(&paths);
        log("discarded the staged update because HiyoDyna is exiting");
        return CheckOutcome::Status(UpdateResult::UpToDate);
    }

    log(&format!(
        "{} is staged; waiting for the app to restart",
        release.tag
    ));
    CheckOutcome::Ready
}

fn pending_action(channel: UpdateChannel) -> PendingAction {
    let Ok(exe) = std::env::current_exe() else {
        return PendingAction::None;
    };
    let paths = stage_paths(&exe);
    let stage = read_manifest(&paths.manifest);
    let action = pending_action_from(
        paths.staged.is_file(),
        stage.as_ref(),
        channel,
        paths.signature.is_file(),
    );
    if action == PendingAction::Apply
        && let Some(manifest) = stage.as_ref()
        && !stage_should_apply(&paths, channel, manifest)
    {
        return PendingAction::Discard;
    }
    action
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "staged-exe and signature presence are independent file facts the manifest Option cannot express"
)]
fn pending_action_from(
    staged_exists: bool,
    stage: Option<&StageManifest>,
    channel: UpdateChannel,
    signature_exists: bool,
) -> PendingAction {
    if !staged_exists {
        return PendingAction::None;
    }
    match stage {
        Some(stage) if stage.channel == channel && signature_exists => PendingAction::Apply,
        _ => PendingAction::Discard,
    }
}

fn normalize_exe_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    let mut units: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|unit| {
            let unit = if unit == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                unit
            };
            if unit < 128 {
                (unit as u8).to_ascii_lowercase() as u16
            } else {
                unit
            }
        })
        .collect();
    // Strip extended-length prefixes: \\?\ and \\?\UNC\ (→ \\).
    let extended: Vec<u16> = b"\\\\?\\".iter().map(|byte| u16::from(*byte)).collect();
    if units.starts_with(&extended) {
        units.drain(..extended.len());
        let unc: Vec<u16> = b"unc\\".iter().map(|byte| u16::from(*byte)).collect();
        if units.starts_with(&unc) {
            units.drain(..unc.len());
            units.insert(0, u16::from(b'\\'));
            units.insert(0, u16::from(b'\\'));
        }
    }
    while units.last() == Some(&u16::from(b'\\')) {
        units.pop();
    }
    units
}

fn process_image_path(handle: HANDLE) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // Extended Windows executable paths can occupy 32,767 UTF-16 units.
    let mut image = vec![0_u16; 32_768];
    let mut length = image.len() as u32;
    // SAFETY: the output buffer has length writable UTF-16 units. The OS
    // validates the process handle and reports query failure without a path.
    if unsafe { QueryFullProcessImageNameW(handle, 0, image.as_mut_ptr(), &mut length) } == 0 {
        return None;
    }
    Some(PathBuf::from(std::ffi::OsString::from_wide(
        &image[..length as usize],
    )))
}

fn same_executable_path(a: &Path, b: &Path) -> bool {
    if normalize_exe_path(a) == normalize_exe_path(b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => normalize_exe_path(&a) == normalize_exe_path(&b),
        _ => false,
    }
}

pub(crate) fn is_dev_build_path(path: &Path) -> bool {
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        if component
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case("target")
            && let Some(next) = components.peek()
        {
            let next = next.as_os_str().to_string_lossy();
            if next.eq_ignore_ascii_case("debug") || next.eq_ignore_ascii_case("release") {
                return true;
            }
            if next
                .split_once("-pc-windows-")
                .is_some_and(|(architecture, abi)| {
                    !architecture.is_empty() && matches!(abi, "msvc" | "gnu" | "gnullvm")
                })
            {
                components.next();
                if components.peek().is_some_and(|profile| {
                    let profile = profile.as_os_str().to_string_lossy();
                    profile.eq_ignore_ascii_case("debug") || profile.eq_ignore_ascii_case("release")
                }) {
                    return true;
                }
            }
        }
    }
    false
}

fn launch_installed(paths: &ApplyPaths) {
    let old = old_path(&paths.installed);
    let target = if paths.installed.is_file() {
        &paths.installed
    } else if old.is_file() {
        &old
    } else {
        log("no installed or previous HiyoDyna executable was found to relaunch");
        return;
    };
    if let Err(error) = Command::new(target).spawn() {
        log(&format!(
            "could not relaunch HiyoDyna from {target:?}: {error}"
        ));
    }
}

fn signal_ready() {
    UPDATE_READY.store(true, Ordering::SeqCst);
}

fn timestamp() -> String {
    let mut time = SYSTEMTIME::default();
    // SAFETY: time is initialized stack SYSTEMTIME storage written by the call.
    unsafe { GetLocalTime(&mut time) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
    )
}

/// A named-mutex guard that must be released on the thread that acquired
/// it: `ReleaseMutex` silently fails from any other thread, after which
/// `CloseHandle` would abandon a still-owned mutex. Every acquirer here
/// creates, holds, and drops the guard on its own worker thread.
struct UpdateMutex {
    handle: HANDLE,
    owned: bool,
}

impl Drop for UpdateMutex {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: handle is this helper's acquired named mutex, released on the acquiring thread (see
            // UpdateMutex).
            unsafe { ReleaseMutex(self.handle) };
        }
        // SAFETY: handle was created by CreateMutexW and not yet closed.
        unsafe { CloseHandle(self.handle) };
    }
}

fn acquire_update_mutex() -> Option<UpdateMutex> {
    open_update_mutex(60_000, true)
}

fn try_acquire_update_mutex() -> Option<UpdateMutex> {
    open_update_mutex(0, false)
}

fn open_update_mutex(wait_ms: u32, describe_timeout: bool) -> Option<UpdateMutex> {
    let name = wide(UPDATE_MUTEX_NAME);
    // SAFETY: name is a NUL-terminated wide() buffer living for the call; default security applies.
    let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
    if handle.is_null() {
        log(&format!(
            "could not create the update mutex (Windows error {})",
            // SAFETY: read immediately after the failing CreateMutexW.
            unsafe { GetLastError() }
        ));
        return None;
    }
    // A newly created mutex is not owned because bInitialOwner is false.
    // WAIT_ABANDONED also transfers ownership to this thread.
    // SAFETY: handle was just created above; on timeout or failure it is closed below without
    // leaking.
    let wait = unsafe { WaitForSingleObject(handle, wait_ms) };
    if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
        if describe_timeout {
            if wait == WAIT_TIMEOUT {
                log("timed out waiting for another update helper");
            } else {
                log(&format!(
                    "waiting for the update mutex failed (Windows error {})",
                    // SAFETY: read immediately after the failing wait.
                    unsafe { GetLastError() }
                ));
            }
        }
        // SAFETY: the just-created handle, closed when the wait did not acquire it.
        unsafe { CloseHandle(handle) };
        return None;
    }
    Some(UpdateMutex {
        handle,
        owned: true,
    })
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use crate::settings::UpdateChannel;

    fn release(tag: &str, published: &str) -> super::Release {
        super::Release {
            tag: tag.into(),
            published: published.into(),
        }
    }

    #[test]
    fn comparable_tags_order_numerically_regardless_of_feed_timestamps() {
        // Editing an old release's notes moves it to the atom feed top with a
        // fresh <updated> time; a newer installed pre-release must stay put.
        let newer_published = "2026-11-24T12:00:00Z";
        assert!(!super::should_apply(
            &release("pre-3", newer_published),
            Some("pre-10"),
            Some(super::parse_rfc3339("2026-11-20T00:00:00Z").unwrap()),
            None,
            None,
        ));
        assert!(super::should_apply(
            &release("pre-11", newer_published),
            Some("pre-10"),
            Some(super::parse_rfc3339("2026-11-20T00:00:00Z").unwrap()),
            None,
            None,
        ));
        // Version tags order by (major, minor, patch, build).
        assert_eq!(super::tag_is_newer("v1.2.0-1", "v1.1.9-5"), Some(true));
        assert_eq!(super::tag_is_newer("v1.2.0-1", "v1.2.0-1"), Some(false));
        assert_eq!(super::tag_is_newer("v1.2.0-1", "v1.2.1-0"), Some(false));
        // Mixed kinds are not comparable and fall through to timestamps.
        assert_eq!(super::tag_is_newer("pre-9", "v1.0.0-1"), None);
        // The embedded build tag blocks a downgrade even without state.
        assert!(!super::should_apply(
            &release("pre-4", newer_published),
            None,
            None,
            None,
            Some("pre-8"),
        ));
    }

    #[test]
    fn build_identity_reads_release_metadata_and_accepts_install_time() {
        let release = super::BuildIdentity::from_metadata(
            r#"{"releaseTag":"v0.0.1-3","releasePublishedAt":"2026-11-19T09:00:00Z","installedAt":"2026-11-20T09:00:00Z"}"#,
        );
        assert_eq!(release.tag.as_deref(), Some("v0.0.1-3"));
        assert_eq!(
            release.published,
            super::parse_rfc3339("2026-11-19T09:00:00Z")
        );

        let installed = super::BuildIdentity::from_metadata(
            r#"{"installDir":"C:\\HiyoDyna","installedAt":"2026-11-19T15:26:51+07:00"}"#,
        );
        assert_eq!(installed.tag, None);
        assert_eq!(
            installed.published,
            super::parse_rfc3339("2026-11-19T15:26:51+07:00")
        );
    }

    #[test]
    fn manual_update_session_uses_install_time_when_the_tag_is_unknown() {
        let release = super::Release {
            tag: "v0.0.1-3".into(),
            published: "2026-11-19T09:00:00Z".into(),
        };
        let identity =
            super::BuildIdentity::from_metadata(r#"{"installedAt":"2026-11-18T09:00:00Z"}"#);
        assert!(matches!(
            super::classify(Some(release), &identity),
            super::CheckStatus::Available { .. }
        ));
    }

    #[test]
    fn release_workflow_sets_the_build_identity_variables() {
        let workflow = include_str!("../.github/workflows/release.yml");
        assert!(
            workflow.contains("HIYODYNA_BUILD_TAG:"),
            "release.yml must set HIYODYNA_BUILD_TAG"
        );
        assert!(
            workflow.contains("HIYODYNA_BUILD_PUBLISHED_AT:"),
            "release.yml must set HIYODYNA_BUILD_PUBLISHED_AT"
        );
    }

    #[test]
    fn manual_update_session_reports_a_missing_build_identity() {
        let release = super::Release {
            tag: "v0.0.1-3".into(),
            published: "2026-11-19T09:00:00Z".into(),
        };
        assert!(matches!(
            super::classify(Some(release), &super::BuildIdentity::default()),
            super::CheckStatus::LatestPublished { .. }
        ));
    }

    #[test]
    fn manual_update_session_turns_a_disconnected_worker_into_an_error() {
        let mut session = super::CheckSession::new(UpdateChannel::Build);
        let (sender, receiver) = std::sync::mpsc::channel();
        assert!(session.attach(receiver));
        drop(sender);
        assert!(session.poll());
        assert!(matches!(session.status(), super::CheckStatus::Error(_)));
    }

    const ATOM: &str = r#"<feed>
<entry><updated>2026-11-19T08:07:44Z</updated>
<link rel="alternate" href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-2"/></entry>
<entry><updated>2026-11-18T08:07:44Z</updated>
<link rel="alternate" href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-1"/></entry>
</feed>"#;

    fn unique_temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hiyodyna-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_stage(
        dir: &std::path::Path,
        installed: &[u8],
        staged: &[u8],
        channel: UpdateChannel,
        tag: &str,
    ) -> super::ApplyPaths {
        let paths = super::ApplyPaths {
            staged: dir.join("HiyoDyna.update.exe"),
            manifest: dir.join("HiyoDyna.update.txt"),
            signature: dir.join("HiyoDyna.update.sig"),
            installed: dir.join("installed.exe"),
            state: dir.join("update-state.ini"),
        };
        std::fs::write(&paths.installed, installed).unwrap();
        std::fs::write(&paths.staged, staged).unwrap();
        std::fs::write(&paths.signature, super::FIXTURE_SIG_NEW_HEX).unwrap();
        let manifest = super::StageManifest {
            tag: tag.into(),
            published: "2099-01-01T00:00:00Z".into(),
            channel,
            sha256: crate::sha256::to_hex(&crate::sha256::hash_bytes(staged).unwrap()),
        };
        super::write_manifest(&paths.manifest, &manifest).unwrap();
        paths
    }

    fn fixture_blob() -> Vec<u8> {
        super::decode_hex(super::FIXTURE_PUBLIC_BLOB_HEX).unwrap()
    }

    fn apply_fixture(
        paths: &super::ApplyPaths,
        channel: UpdateChannel,
        launch: &mut dyn FnMut(&std::path::Path) -> Result<(), String>,
    ) -> Result<super::ApplyOutcome, String> {
        super::apply_staged_update_with_rename(
            paths,
            channel,
            launch,
            |from, to| std::fs::rename(from, to),
            &fixture_blob(),
        )
    }

    #[test]
    fn apply_stages_successfully() {
        let dir = unique_temp_dir("apply-ok");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        let mut calls = Vec::new();
        let outcome = apply_fixture(&paths, UpdateChannel::Build, &mut |path| {
            calls.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(outcome, super::ApplyOutcome::Applied);
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"new");
        assert_eq!(
            std::fs::read(format!("{}.old", paths.installed.display())).unwrap(),
            b"old"
        );
        assert!(!paths.staged.exists());
        assert!(!paths.manifest.exists());
        assert!(
            std::fs::read_to_string(&paths.state)
                .unwrap()
                .contains("applied_tag=pre-2")
        );
        assert_eq!(calls, vec![paths.installed.clone()]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn discards_a_staged_update_from_another_channel() {
        let dir = unique_temp_dir("apply-channel");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Stable, "pre-2");
        let mut calls = 0;
        let outcome = apply_fixture(&paths, UpdateChannel::Build, &mut |_| {
            calls += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(outcome, super::ApplyOutcome::Discarded);
        assert_eq!(calls, 0);
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"old");
        assert!(!paths.staged.exists());
        assert!(!paths.manifest.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn combined_rollback_failures_report_every_error_and_retain_recovery_artifacts() {
        let dir = unique_temp_dir("apply-rollback-errors");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-9");
        let old = super::old_path(&paths.installed);
        let mut installed_lock = None;
        let result = apply_fixture(&paths, UpdateChannel::Build, &mut |path| {
            use std::os::windows::fs::OpenOptionsExt;
            // Keep the failed exe open without delete sharing so both rollback
            // renames fail and the original must remain available for recovery.
            installed_lock = Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(path)
                    .unwrap(),
            );
            Err("simulated launch failure".into())
        });

        let error = result.unwrap_err();
        assert!(error.contains("simulated launch failure"), "{error}");
        assert!(error.contains("staged"), "{error}");
        assert!(error.contains("restore"), "{error}");
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"new");
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert!(paths.manifest.is_file());
        assert_eq!(
            super::read_state_from(&paths.state).failed_tag.as_deref(),
            Some("pre-9")
        );
        drop(installed_lock);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn install_and_restore_failures_report_both_paths_and_keep_recovery_files() {
        let dir = unique_temp_dir("apply-install-restore-errors");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-10");
        let old = super::old_path(&paths.installed);
        let mut calls = 0;
        let result = super::apply_staged_update_with_rename(
            &paths,
            UpdateChannel::Build,
            &mut |_| panic!("an update that failed installation must not launch"),
            |from, to| {
                calls += 1;
                match calls {
                    1 => {
                        assert_eq!(from, paths.installed);
                        assert_eq!(to, old);
                        std::fs::rename(from, to)
                    }
                    2 => {
                        assert_eq!(from, paths.staged);
                        assert_eq!(to, paths.installed);
                        Err(std::io::Error::other("simulated install failure"))
                    }
                    3 => {
                        assert_eq!(from, old);
                        assert_eq!(to, paths.installed);
                        Err(std::io::Error::other("simulated restore failure"))
                    }
                    _ => panic!("unexpected rename {calls}: {from:?} -> {to:?}"),
                }
            },
            &fixture_blob(),
        );

        let error = result.unwrap_err();
        for expected in [
            "could not install the staged exe".to_string(),
            "simulated install failure".to_string(),
            paths.staged.display().to_string(),
            "could not restore the previous exe".to_string(),
            "simulated restore failure".to_string(),
            old.display().to_string(),
            paths.installed.display().to_string(),
        ] {
            assert!(error.contains(&expected), "missing {expected:?}: {error}");
        }
        assert_eq!(calls, 3);
        assert!(!paths.installed.exists());
        assert_eq!(std::fs::read(&paths.staged).unwrap(), b"new");
        assert_eq!(std::fs::read(&old).unwrap(), b"old");
        assert!(paths.manifest.is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restores_the_previous_exe_when_launch_fails() {
        let dir = unique_temp_dir("apply-rollback");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        let mut calls = Vec::new();
        let result = apply_fixture(&paths, UpdateChannel::Build, &mut |path| {
            calls.push(path.to_path_buf());
            if calls.len() == 1 {
                Err("boom".into())
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"old");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0], paths.installed);
        let state = super::read_state_from(&paths.state);
        assert_eq!(state.failed_tag.as_deref(), Some("pre-2"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_apply_is_not_retried_for_the_same_tag() {
        let dir = unique_temp_dir("apply-no-loop");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        let _ = apply_fixture(&paths, UpdateChannel::Build, &mut |_| Err("boom".into()));
        assert!(paths.staged.exists());

        let mut calls = 0;
        let outcome = apply_fixture(&paths, UpdateChannel::Build, &mut |_| {
            calls += 1;
            Ok(())
        })
        .unwrap();

        assert_eq!(outcome, super::ApplyOutcome::Discarded);
        assert_eq!(calls, 0);
        assert!(!paths.staged.exists());
        assert!(!paths.manifest.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rejects_a_staged_update_with_a_bad_hash() {
        let dir = unique_temp_dir("apply-bad-hash");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        std::fs::write(&paths.staged, b"tampered").unwrap();
        let mut calls = 0;
        let result = apply_fixture(&paths, UpdateChannel::Build, &mut |_| {
            calls += 1;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(calls, 0);
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"old");
        assert!(!paths.staged.exists());
        assert!(!paths.manifest.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn prepare_stage_keeps_a_current_stage_and_rejects_stale_ones() {
        let dir = unique_temp_dir("prepare-stale");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        let prepared = super::prepare_stage(&paths.installed).unwrap();
        assert!(paths.staged.exists());
        assert!(paths.manifest.exists());

        let release = super::Release {
            tag: "pre-2".into(),
            published: "2099-01-01T00:00:00Z".into(),
        };
        assert!(super::stage_is_current(
            &prepared,
            &release,
            UpdateChannel::Build,
            &fixture_blob()
        ));
        let newer = super::Release {
            tag: "pre-3".into(),
            ..release.clone()
        };
        assert!(!super::stage_is_current(
            &prepared,
            &newer,
            UpdateChannel::Build,
            &fixture_blob()
        ));
        assert!(!super::stage_is_current(
            &prepared,
            &release,
            UpdateChannel::Stable,
            &fixture_blob()
        ));
        std::fs::write(&paths.staged, b"tampered").unwrap();
        assert!(!super::stage_is_current(
            &prepared,
            &release,
            UpdateChannel::Build,
            &fixture_blob()
        ));
        assert!(super::prepare_stage(&dir.join("missing").join("Clock.exe")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stage_paths_replaces_the_running_exe_name() {
        let dir = unique_temp_dir("stage-name");
        let installed = dir.join("Clock.exe");
        let paths = super::stage_paths(&installed);
        assert_eq!(paths.installed, installed);
        assert_eq!(paths.staged, dir.join("HiyoDyna.update.exe"));
        assert_eq!(paths.manifest, dir.join("HiyoDyna.update.txt"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn portable_installations_keep_applied_and_failed_state_separate() {
        struct RestoreLocalAppData(Option<std::ffi::OsString>);
        impl Drop for RestoreLocalAppData {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(value) => unsafe { std::env::set_var("LOCALAPPDATA", value) },
                    None => unsafe { std::env::remove_var("LOCALAPPDATA") },
                }
            }
        }

        let dir = unique_temp_dir("portable-state");
        let previous = std::env::var_os("LOCALAPPDATA");
        let _restore = RestoreLocalAppData(previous);
        let local_app_data = dir.join("shared-local-app-data");
        unsafe { std::env::set_var("LOCALAPPDATA", &local_app_data) };
        let install_a = dir.join("portable-a");
        let install_b = dir.join("portable-b");
        std::fs::create_dir_all(&install_a).unwrap();
        std::fs::create_dir_all(&install_b).unwrap();
        let exe_a = install_a.join("HiyoDyna.exe");
        let exe_b = install_b.join("HiyoDyna.exe");
        std::fs::write(&exe_a, b"a").unwrap();
        std::fs::write(&exe_b, b"b").unwrap();

        let paths_a = super::stage_paths(&exe_a);
        let paths_b = super::stage_paths(&exe_b);
        assert_ne!(paths_a.state, paths_b.state);
        assert_eq!(
            paths_a.state,
            super::stage_paths(&install_a.join(".").join("HiyoDyna.exe")).state
        );
        super::write_state(
            &paths_a.state,
            &super::UpdateState {
                applied_tag: Some("pre-8".into()),
                applied_published: Some("2026-11-20T00:00:00Z".into()),
                failed_tag: Some("pre-9".into()),
                confirmed_tag: None,
            },
        );
        assert_eq!(
            super::read_state_from(&paths_b.state),
            super::UpdateState::default()
        );
        super::write_state(
            &paths_b.state,
            &super::UpdateState {
                applied_tag: Some("pre-10".into()),
                applied_published: Some("2026-11-21T00:00:00Z".into()),
                failed_tag: Some("pre-11".into()),
                confirmed_tag: None,
            },
        );
        let state_a = super::read_state_from(&paths_a.state);
        let state_b = super::read_state_from(&paths_b.state);
        assert_eq!(state_a.applied_tag.as_deref(), Some("pre-8"));
        assert_eq!(state_a.failed_tag.as_deref(), Some("pre-9"));
        assert_eq!(state_b.applied_tag.as_deref(), Some("pre-10"));
        assert_eq!(state_b.failed_tag.as_deref(), Some("pre-11"));
        drop(_restore);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restores_a_missing_installed_exe_from_old_before_applying() {
        let dir = unique_temp_dir("apply-missing-installed");
        let paths = test_stage(&dir, b"previous", b"new", UpdateChannel::Build, "pre-2");
        let old = super::old_path(&paths.installed);
        std::fs::remove_file(&paths.installed).unwrap();
        std::fs::write(&old, b"previous").unwrap();

        let outcome = apply_fixture(&paths, UpdateChannel::Build, &mut |_| Ok(())).unwrap();

        assert_eq!(outcome, super::ApplyOutcome::Applied);
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"new");
        assert_eq!(std::fs::read(&old).unwrap(), b"previous");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn download_retry_policy_retries_transient_failures_once() {
        assert!(super::should_retry_download(
            0,
            "SHA-256 mismatch for v1.2.3"
        ));
        assert!(super::should_retry_download(
            0,
            "could not download the update: timed out"
        ));
        assert!(!super::should_retry_download(
            0,
            "install directory \"C:\\\\missing\" does not exist"
        ));
        assert!(!super::should_retry_download(
            1,
            "SHA-256 mismatch for v1.2.3"
        ));
    }

    #[test]
    fn stage_bytes_writes_a_verified_update() {
        let dir = unique_temp_dir("stage-ok");
        let manifest = super::StageManifest {
            tag: "pre-2".into(),
            published: "2026-11-19T08:07:44Z".into(),
            channel: UpdateChannel::Build,
            sha256: crate::sha256::to_hex(&crate::sha256::hash_bytes(b"new").unwrap()),
        };
        let paths = super::stage_bytes(
            &dir.join("installed.exe"),
            b"new",
            &manifest,
            super::FIXTURE_SIG_NEW_HEX,
            &fixture_blob(),
        )
        .unwrap();
        assert_eq!(std::fs::read(&paths.staged).unwrap(), b"new");
        assert!(paths.manifest.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stage_bytes_rejects_a_hash_mismatch_and_missing_directory() {
        let dir = unique_temp_dir("stage-bad");
        let bad = super::StageManifest {
            tag: "pre-2".into(),
            published: "2026-11-19T08:07:44Z".into(),
            channel: UpdateChannel::Build,
            sha256: "00".repeat(32),
        };
        assert!(
            super::stage_bytes(
                &dir.join("installed.exe"),
                b"new",
                &bad,
                super::FIXTURE_SIG_NEW_HEX,
                &fixture_blob()
            )
            .is_err()
        );
        assert!(!dir.join("HiyoDyna.update.exe").exists());
        assert!(!dir.join("HiyoDyna.update.part").exists());

        let good = super::StageManifest {
            sha256: crate::sha256::to_hex(&crate::sha256::hash_bytes(b"new").unwrap()),
            ..bad
        };
        assert!(
            super::stage_bytes(
                &dir.join("missing").join("installed.exe"),
                b"new",
                &good,
                super::FIXTURE_SIG_NEW_HEX,
                &fixture_blob()
            )
            .is_err()
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn detached_signature_verifies_fixture_and_rejects_tampering() {
        let blob = super::decode_hex(super::FIXTURE_PUBLIC_BLOB_HEX).unwrap();
        let signature = super::decode_hex(super::FIXTURE_SIG_NEW_HEX).unwrap();
        let digest = crate::sha256::hash_bytes(b"new").unwrap();
        assert!(
            super::verify_detached_signature(&digest, &signature, &blob).is_ok(),
            "{:?}",
            super::verify_detached_signature(&digest, &signature, &blob)
        );
        let tampered = crate::sha256::hash_bytes(b"old").unwrap();
        assert!(super::verify_detached_signature(&tampered, &signature, &blob).is_err());
        assert!(super::verify_detached_signature(&digest, &[], &blob).is_err());
    }

    #[test]
    fn unsigned_staged_exe_is_rejected() {
        let dir = unique_temp_dir("apply-unsigned");
        let paths = test_stage(&dir, b"old", b"new", UpdateChannel::Build, "pre-2");
        let mut calls = 0;
        let outcome = super::apply_staged_update(&paths, UpdateChannel::Build, &mut |_| {
            calls += 1;
            Ok(())
        });
        assert!(outcome.is_err(), "an unsigned staged exe must be rejected");
        assert_eq!(calls, 0);
        assert_eq!(std::fs::read(&paths.installed).unwrap(), b"old");
        let state = std::fs::read_to_string(&paths.state).unwrap();
        assert!(state.contains("failed_tag=pre-2"), "{state}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_binary_survives_until_confirmed() {
        assert!(!super::should_delete_old(Some("pre-2"), None));
        assert!(!super::should_delete_old(Some("pre-2"), Some("pre-1")));
        assert!(super::should_delete_old(Some("pre-2"), Some("pre-2")));
        assert!(!super::should_delete_old(None, Some("pre-2")));
    }

    #[test]
    fn atom_error_falls_back_without_pre_release_fallback() {
        let (releases, allow) = super::atom_or_empty(Err("feed down".to_string()));
        assert!(releases.is_empty());
        assert!(!allow);
        let (releases, allow) =
            super::atom_or_empty(Ok(vec![release("pre-1", "2026-01-01T00:00:00Z")]));
        assert_eq!(releases.len(), 1);
        assert!(allow);
    }

    #[test]
    fn state_and_manifest_round_trip() {
        let state = super::UpdateState {
            applied_tag: Some("pre-2".into()),
            applied_published: Some("2026-11-19T08:07:44Z".into()),
            failed_tag: Some("pre-3".into()),
            confirmed_tag: None,
        };
        assert_eq!(super::parse_state(&super::serialize_state(&state)), state);

        let manifest = super::StageManifest {
            tag: "pre-2".into(),
            published: "2026-11-19T08:07:44Z".into(),
            channel: UpdateChannel::Build,
            sha256: "a".repeat(64),
        };
        let path =
            std::env::temp_dir().join(format!("hiyodyna-manifest-{}.txt", std::process::id()));
        super::write_manifest(&path, &manifest).unwrap();
        let parsed = super::read_manifest(&path).unwrap();
        assert_eq!(parsed.tag, "pre-2");
        assert_eq!(parsed.channel, UpdateChannel::Build);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reads_installed_at_from_install_json() {
        let text = r#"{"installDir":"C:\\x","installedAt":"2026-11-19T15:26:51.0835595+07:00"}"#;
        assert_eq!(
            super::installed_time_from(Some(text)),
            super::parse_rfc3339("2026-11-19T08:26:51Z")
        );
        assert_eq!(super::installed_time_from(None), None);
    }

    #[test]
    fn parses_atom_entries() {
        let entries = super::parse_atom(ATOM).unwrap();
        assert_eq!(entries[0].tag, "pre-2");
        assert_eq!(entries[0].published, "2026-11-19T08:07:44Z");
        assert_eq!(entries[1].tag, "pre-1");
    }

    #[test]
    fn parses_latest_release_json() {
        let release = super::parse_latest_json(
            r#"{"tag_name":"v0.0.1-3","published_at":"2026-11-19T09:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(release.tag, "v0.0.1-3");
        assert_eq!(release.published, "2026-11-19T09:00:00Z");
    }

    #[test]
    fn release_json_reads_top_level_fields_and_decodes_escapes() {
        let release = super::parse_latest_json(
            r#"{"body":{"tag_name":"v9.9.9-9","published_at":"2099-01-01T00:00:00Z"},"tag_name":"v0.0.1\u002d3","published_at":"2026-11-19T09:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(release.tag, "v0.0.1-3");
        assert_eq!(release.published, "2026-11-19T09:00:00Z");
    }

    #[test]
    fn release_json_rejects_nested_fields_and_malformed_documents() {
        for text in [
            r#"{"body":{"tag_name":"v0.0.1-3","published_at":"2026-11-19T09:00:00Z"}}"#,
            r#"{"tag_name":"v0.0.1-3","published_at":"2026-11-19T09:00:00Z""#,
            r#"[{"tag_name":"v0.0.1-3","published_at":"2026-11-19T09:00:00Z"}]"#,
        ] {
            assert!(super::parse_latest_json(text).is_err(), "input {text:?}");
        }
    }

    #[test]
    fn install_metadata_uses_top_level_fields_and_accepts_a_utf8_bom() {
        let text = concat!(
            "\u{feff}",
            r#"{"notes":{"releaseTag":"pre-99","installedAt":"2099-01-01T00:00:00Z"},"releaseTag":"pre\u002d2","installedAt":"2026-11-19T09:00:00Z"}"#,
        );
        let identity = super::BuildIdentity::from_metadata(text);
        assert_eq!(identity.tag.as_deref(), Some("pre-2"));
        assert_eq!(identity.published, Some(1_795_078_800));
        assert_eq!(super::installed_time_from(Some(text)), Some(1_795_078_800));

        let nested = r#"{"notes":{"releaseTag":"pre-99","installedAt":"2099-01-01T00:00:00Z"}}"#;
        let identity = super::BuildIdentity::from_metadata(nested);
        assert_eq!(identity.tag, None);
        assert_eq!(identity.published, None);
        assert_eq!(super::installed_time_from(Some(nested)), None);
    }

    #[test]
    fn atom_uses_the_entry_alternate_html_link_and_timestamp() {
        let entries = super::parse_atom(
            r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry>
                <content type="xhtml"><div xmlns="http://www.w3.org/1999/xhtml">
                    <a href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-99">Old notes</a>
                    <updated>2099-01-01T00:00:00Z</updated>
                </div></content>
                <link rel="enclosure" type="text/html" href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-98"/>
                <link rel="alternate" type="application/atom+xml" href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-97"/>
                <link type="text/html" href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre&#45;3" rel="alternate"/>
                <updated>2026-11-19T09:00:00Z</updated>
            </entry></feed>"#,
        ).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].tag, "pre-3");
        assert_eq!(entries[0].published, "2026-11-19T09:00:00Z");
    }

    #[test]
    fn atom_ignores_release_note_links_and_foreign_release_urls() {
        let entries = super::parse_atom(
            r#"<feed xmlns="http://www.w3.org/2005/Atom">
                <entry><updated>2026-11-19T09:00:00Z</updated>
                    <content type="html">&lt;a href="https://github.com/hiyo41/HiyoDyna/releases/tag/pre-99"&gt;Notes&lt;/a&gt;</content>
                </entry>
                <entry><updated>2026-11-19T09:00:00Z</updated>
                    <link rel="alternate" type="text/html" href="https://example.com/hiyo41/HiyoDyna/releases/tag/pre-98"/>
                </entry>
                <entry><updated>2026-11-19T09:00:00Z</updated>
                    <link rel="alternate" type="text/html" href="https://github.com/someone/Other/releases/tag/pre-97"/>
                </entry>
            </feed>"#,
        ).unwrap();
        assert!(entries.is_empty(), "unexpected releases: {entries:?}");
    }

    #[test]
    fn build_selection_ignores_feed_order_when_an_older_prerelease_was_edited() {
        let entries = vec![
            release("pre-7", "2099-01-01T00:00:00Z"),
            release("pre-9", "2026-11-20T00:00:00Z"),
        ];
        assert_eq!(
            super::select_from_atom(&entries, UpdateChannel::Build)
                .unwrap()
                .tag,
            "pre-9"
        );
    }

    #[test]
    fn stable_fallback_prefers_an_official_release_from_the_feed() {
        let entries = vec![
            release("pre-9", "2099-01-01T00:00:00Z"),
            release("v0.0.1-8", "2026-11-20T00:00:00Z"),
        ];
        assert_eq!(
            super::stable_candidate(None, &entries).unwrap().tag,
            "v0.0.1-8"
        );
    }

    #[test]
    fn build_takes_pre_release_and_stable_takes_official() {
        let entries = super::parse_atom(ATOM).unwrap();
        assert_eq!(
            super::select_from_atom(&entries, UpdateChannel::Build)
                .unwrap()
                .tag,
            "pre-2"
        );
        let official = super::parse_atom(
            r#"<entry><updated>2026-11-19T10:00:00Z</updated>
        <link href="https://github.com/hiyo41/HiyoDyna/releases/tag/v0.0.1-3"/></entry>"#,
        )
        .unwrap();
        assert_eq!(
            super::select_from_atom(&official, UpdateChannel::Stable)
                .unwrap()
                .tag,
            "v0.0.1-3"
        );
        assert_eq!(
            super::select_from_atom(&entries, UpdateChannel::Stable)
                .unwrap()
                .tag,
            "pre-2"
        );
    }

    #[test]
    fn parse_rfc3339_rejects_out_of_range_fields() {
        for invalid in [
            "999999999999-01-01T00:00:00Z",
            "10000-01-01T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:61Z",
            "2026-01-01T00:00:00",
        ] {
            assert_eq!(super::parse_rfc3339(invalid), None, "{invalid}");
        }
        assert!(super::parse_rfc3339("2000-02-29T00:00:00Z").is_some());
    }

    #[test]
    fn manifest_validation_rejects_bad_tag_sha_duplicates_and_dates() {
        let sha = "a".repeat(64);
        let manifest = |tag: &str, published: &str, sha256: &str| {
            format!("tag={tag}\npublished={published}\nchannel=build\nsha256={sha256}\n")
        };
        assert!(super::parse_manifest(&manifest("pre-1", "2026-01-01T00:00:00Z", &sha)).is_some());
        assert!(
            super::parse_manifest(&manifest("not a tag!", "2026-01-01T00:00:00Z", &sha)).is_none()
        );
        assert!(super::parse_manifest(&manifest("pre-1", "2026-01-01T00:00:00Z", "xyz")).is_none());
        assert!(super::parse_manifest(&manifest("pre-1", "not-a-date", &sha)).is_none());
        let duplicated = format!(
            "tag=pre-1\ntag=pre-2\npublished=2026-01-01T00:00:00Z\nchannel=build\nsha256={sha}\n"
        );
        assert!(super::parse_manifest(&duplicated).is_none());
    }

    #[test]
    fn classify_garbage_published_newer_tag_is_available() {
        let release = super::Release {
            tag: "pre-2".into(),
            published: "not-a-date".into(),
        };
        let identity = super::BuildIdentity {
            tag: Some("pre-1".into()),
            published: super::parse_rfc3339("2026-11-18T09:00:00Z"),
        };
        assert!(matches!(
            super::classify(Some(release), &identity),
            super::CheckStatus::Available { .. }
        ));
    }

    #[test]
    fn parses_rfc3339_offsets_and_epochs() {
        assert_eq!(super::parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            super::parse_rfc3339("2000-01-01T00:00:00Z"),
            Some(946684800)
        );
        assert_eq!(
            super::parse_rfc3339("2026-11-19T15:07:44+07:00"),
            super::parse_rfc3339("2026-11-19T08:07:44Z")
        );
        assert_eq!(
            super::parse_rfc3339("2026-11-19T15:26:51.0835595+07:00"),
            super::parse_rfc3339("2026-11-19T08:26:51Z")
        );
    }

    #[test]
    fn refuses_same_or_older_releases() {
        let release = super::Release {
            tag: "pre-3".into(),
            published: "2026-11-19T10:00:00Z".into(),
        };
        let installed_before = super::parse_rfc3339("2026-11-19T09:00:00Z");
        let installed_after = super::parse_rfc3339("2026-11-19T11:00:00Z");
        assert!(!super::should_apply(
            &release,
            Some("pre-3"),
            None,
            None,
            None
        ));
        assert!(!super::should_apply(
            &release,
            None,
            None,
            installed_after,
            None
        ));
        assert!(super::should_apply(
            &release,
            None,
            None,
            installed_before,
            None
        ));
        assert!(!super::should_apply(
            &release,
            None,
            None,
            None,
            Some("pre-3")
        ));
    }

    #[test]
    fn validates_release_tag_conventions() {
        assert!(super::is_valid_tag("pre-2"));
        assert!(super::is_valid_tag("v0.0.1-3"));
        assert!(!super::is_valid_tag("vfoo"));
        assert!(!super::is_valid_tag("v0.0.1"));
        assert!(!super::is_valid_tag("pre-x"));
        assert!(
            super::parse_latest_json(
                r#"{"tag_name":"vfoo","published_at":"2026-11-19T09:00:00Z"}"#
            )
            .is_err()
        );
        let entries = super::parse_atom(
            r#"<feed><entry><updated>2026-11-19T10:00:00Z</updated>
        <link href="https://github.com/hiyo41/HiyoDyna/releases/tag/vfoo"/></entry>
        <entry><updated>2026-11-18T10:00:00Z</updated>
        <link href="https://github.com/hiyo41/HiyoDyna/releases/tag/v0.0.1-2"/></entry></feed>"#,
        )
        .unwrap();
        assert_eq!(
            super::select_from_atom(&entries, UpdateChannel::Stable)
                .unwrap()
                .tag,
            "v0.0.1-2"
        );
    }

    #[test]
    fn stable_uses_official_then_falls_back() {
        let atom = super::parse_atom(ATOM).unwrap();
        let official = super::Release {
            tag: "v0.0.1-3".into(),
            published: "2026-11-19T10:00:00Z".into(),
        };
        assert_eq!(
            super::stable_candidate(Some(official), &atom).unwrap().tag,
            "v0.0.1-3"
        );
        assert_eq!(super::stable_candidate(None, &atom).unwrap().tag, "pre-2");
    }

    #[test]
    fn stable_pre_fallback_only_when_no_official_release_exists() {
        let atom = super::parse_atom(ATOM).unwrap();
        assert!(super::pre_fallback_allowed(
            super::LatestProbe::NotFound,
            &atom,
            false
        ));
        assert!(!super::pre_fallback_allowed(
            super::LatestProbe::NotFound,
            &atom,
            true
        ));
        assert!(!super::pre_fallback_allowed(
            super::LatestProbe::Unavailable,
            &atom,
            false
        ));
        assert!(!super::pre_fallback_allowed(
            super::LatestProbe::Found,
            &atom,
            false
        ));
        let with_official = vec![super::Release {
            tag: "v0.0.1-1".into(),
            published: "2026-11-19T10:00:00Z".into(),
        }];
        assert!(!super::pre_fallback_allowed(
            super::LatestProbe::NotFound,
            &with_official,
            false
        ));
    }

    #[test]
    fn candidate_releases_stable_stops_at_officials() {
        let atom = super::parse_atom(ATOM).unwrap();
        let official = super::Release {
            tag: "v0.0.1-3".into(),
            published: "2026-11-19T10:00:00Z".into(),
        };
        let tags = |candidates: Vec<super::Release>| -> Vec<String> {
            candidates.into_iter().map(|release| release.tag).collect()
        };
        assert_eq!(
            tags(super::candidate_releases(
                UpdateChannel::Stable,
                Some(official.clone()),
                &atom,
                false
            )),
            ["v0.0.1-3"],
            "an existing official release must stop the Stable channel from \
             falling through to pre-releases"
        );
        assert_eq!(
            tags(super::candidate_releases(
                UpdateChannel::Stable,
                Some(official),
                &atom,
                true
            )),
            ["v0.0.1-3"],
            "the pre-release fallback stays off while an official candidate exists"
        );
        assert_eq!(
            tags(super::candidate_releases(
                UpdateChannel::Stable,
                None,
                &atom,
                true
            )),
            ["pre-2", "pre-1"],
            "with no official release anywhere, the documented fallback applies"
        );
        assert!(
            super::candidate_releases(UpdateChannel::Stable, None, &atom, false).is_empty(),
            "without the fallback allowance Stable offers no pre-release"
        );
        assert_eq!(
            tags(super::candidate_releases(
                UpdateChannel::Build,
                None,
                &atom,
                false
            )),
            ["pre-2", "pre-1"]
        );
    }

    #[test]
    fn choose_release_tries_candidates_after_a_rejected_first_entry() {
        let candidates = vec![
            super::Release {
                tag: "pre-4".into(),
                published: "2026-12-01T10:00:00Z".into(),
            },
            super::Release {
                tag: "pre-5".into(),
                published: "2026-12-02T10:00:00Z".into(),
            },
        ];
        // The first feed entry is the installed release; the newer one is next.
        let chosen = super::choose_release(&candidates, None, Some("pre-4"), None, None, None);
        assert_eq!(
            chosen.map(|release| release.tag.as_str()),
            Some("pre-5"),
            "a rejected first entry must not hide a newer release"
        );
    }

    #[test]
    fn choose_release_skips_a_failed_tag_but_keeps_the_rest() {
        let candidates = vec![
            super::Release {
                tag: "pre-4".into(),
                published: "2026-12-01T10:00:00Z".into(),
            },
            super::Release {
                tag: "pre-5".into(),
                published: "2026-12-02T10:00:00Z".into(),
            },
        ];
        let chosen = super::choose_release(&candidates, Some("pre-4"), None, None, None, None);
        assert_eq!(
            chosen.map(|release| release.tag.as_str()),
            Some("pre-5"),
            "a failed tag must not block later releases"
        );
    }

    #[test]
    #[ignore = "Child-process fixture for the owned long executable path test"]
    fn process_image_path_fixture() {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[test]
    fn process_image_query_accepts_paths_longer_than_1024_utf16_units() {
        use std::os::windows::ffi::OsStrExt;
        struct Fixture {
            directory: std::path::PathBuf,
            child: Option<std::process::Child>,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                if let Some(child) = self.child.as_mut() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }
        let mut fixture = Fixture {
            directory: std::env::temp_dir().join("opencode").join(format!(
                "hiyodyna-image-path-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            child: None,
        };
        let mut directory = fixture.directory.clone();
        while directory.as_os_str().encode_wide().count() <= 1100 {
            directory.push("process-image-path-fixture-abcdefghijklmnopqrstuvwxyz");
        }
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("owned-path-fixture.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let executable = std::fs::canonicalize(executable).unwrap();
        fixture.child = Some(
            std::process::Command::new(&executable)
                .args([
                    "--ignored",
                    "--exact",
                    "update::tests::process_image_path_fixture",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        // SAFETY: the process is this fixture's live child. The query handle is closed below.
        let handle = unsafe {
            super::OpenProcess(
                super::PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                fixture.child.as_ref().unwrap().id(),
            )
        };
        assert!(!handle.is_null(), "the fixture child must be queryable");
        let image = super::process_image_path(handle);
        unsafe { super::CloseHandle(handle) };
        let image =
            image.expect("full process-image identity must support extended executable paths");
        assert!(image.as_os_str().encode_wide().count() > 1024);
        assert!(super::same_executable_path(&image, &executable));
        assert!(!super::same_executable_path(
            &image,
            std::path::Path::new(r"C:\Unrelated\HiyoDyna.exe")
        ));
    }

    #[test]
    fn rejects_cargo_target_executables() {
        assert!(super::is_dev_build_path(std::path::Path::new(
            r"C:\work\HiyoDyna\target\release\hiyodyna.exe"
        )));
        assert!(super::is_dev_build_path(std::path::Path::new(
            r"C:\work\HiyoDyna\target\debug\deps\test.exe"
        )));
        assert!(!super::is_dev_build_path(std::path::Path::new(
            r"C:\Users\me\AppData\Local\Programs\HiyoDyna\HiyoDyna.exe"
        )));
    }

    #[test]
    fn update_helper_identity_accepts_renamed_installs() {
        assert!(super::same_executable_path(
            std::path::Path::new(r"C:\Users\me\AppData\Local\Programs\HiyoDyna\HiyoDyna.exe"),
            std::path::Path::new(r"c:\users\me\appdata\local\programs\hiyodyna\HIYODYNA.EXE")
        ));
        assert!(super::same_executable_path(
            std::path::Path::new(r"\\?\C:\Apps\HiyoDyna\Renamed.exe"),
            std::path::Path::new(r"C:/Apps/HiyoDyna/Renamed.exe")
        ));
        assert!(!super::same_executable_path(
            std::path::Path::new(r"C:\Apps\HiyoDyna\HiyoDyna.exe"),
            std::path::Path::new(r"C:\Apps\Other\HiyoDyna.exe")
        ));
    }

    #[test]
    fn update_helper_identity_accepts_extended_unc_paths() {
        assert!(super::same_executable_path(
            std::path::Path::new(r"\\?\UNC\server\share\HiyoDyna\Clock.exe"),
            std::path::Path::new(r"\\server\share\HiyoDyna\Clock.exe")
        ));
    }

    #[test]
    fn pending_action_handles_missing_mismatch_and_valid_stage() {
        let build = super::StageManifest {
            tag: "pre-2".into(),
            published: "2026-11-19T08:07:44Z".into(),
            channel: UpdateChannel::Build,
            sha256: "abc".into(),
        };
        let stable = super::StageManifest {
            channel: UpdateChannel::Stable,
            ..build.clone()
        };
        assert_eq!(
            super::pending_action_from(false, None, UpdateChannel::Build, true),
            super::PendingAction::None
        );
        assert_eq!(
            super::pending_action_from(true, None, UpdateChannel::Build, true),
            super::PendingAction::Discard
        );
        assert_eq!(
            super::pending_action_from(true, Some(&stable), UpdateChannel::Build, true),
            super::PendingAction::Discard
        );
        assert_eq!(
            super::pending_action_from(true, Some(&build), UpdateChannel::Build, true),
            super::PendingAction::Apply
        );
    }

    #[test]
    fn pending_check_keeps_the_latest_request() {
        let mut pending = super::PendingCheck::default();
        assert_eq!(pending.take(), None);
        pending.queue(UpdateChannel::Build, false);
        pending.queue(UpdateChannel::Stable, true);
        assert_eq!(pending.take(), Some((UpdateChannel::Stable, true)));
        assert_eq!(pending.take(), None);
    }

    #[test]
    fn ready_flag_is_taken_once() {
        super::signal_ready();
        assert!(super::take_ready());
        assert!(!super::take_ready());
    }

    #[test]
    fn update_mutex_excludes_a_second_thread_and_releases_on_drop() {
        use std::sync::mpsc::RecvTimeoutError;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            CreateMutexW, ReleaseMutex, WaitForSingleObject,
        };

        let (first_acquired_sender, first_acquired) = std::sync::mpsc::channel();
        let (release_first_sender, release_first) = std::sync::mpsc::channel();
        let first = std::thread::spawn(move || {
            let guard = super::acquire_update_mutex().expect("first thread must acquire the mutex");
            first_acquired_sender.send(()).unwrap();
            release_first.recv().unwrap();
            drop(guard);
        });
        first_acquired.recv_timeout(Duration::from_secs(2)).unwrap();

        let name = super::wide(super::UPDATE_MUTEX_NAME);
        let observer = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        assert!(!observer.is_null());

        let (second_started_sender, second_started) = std::sync::mpsc::channel();
        let (second_acquired_sender, second_acquired) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            second_started_sender.send(()).unwrap();
            let guard =
                super::acquire_update_mutex().expect("second thread must eventually acquire");
            second_acquired_sender.send(()).unwrap();
            drop(guard);
        });
        second_started.recv_timeout(Duration::from_secs(2)).unwrap();
        let early = second_acquired.recv_timeout(Duration::from_millis(100));
        release_first_sender.send(()).unwrap();
        if matches!(early, Err(RecvTimeoutError::Timeout)) {
            second_acquired
                .recv_timeout(Duration::from_secs(2))
                .expect("second thread did not acquire after the first guard dropped");
        }
        first.join().unwrap();
        second.join().unwrap();

        let wait = unsafe { WaitForSingleObject(observer, 0) };
        if wait == WAIT_OBJECT_0 {
            assert_ne!(unsafe { ReleaseMutex(observer) }, 0);
        }
        assert_ne!(unsafe { super::CloseHandle(observer) }, 0);

        assert!(
            matches!(early, Err(RecvTimeoutError::Timeout)),
            "second thread acquired the update mutex while the first guard was alive"
        );
        assert_ne!(
            wait, WAIT_ABANDONED,
            "dropping an update guard must release ownership, not abandon the mutex"
        );
        assert_eq!(wait, WAIT_OBJECT_0);
    }
}

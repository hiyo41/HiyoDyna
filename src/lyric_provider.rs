use std::io::Read;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use crate::lyrics::{LyricLine, LyricWord, Lyrics, parse_lrc, parse_lyricsfile, parse_ttml};
use reqwest::blocking::Client;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

fn normalize(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .nfc()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn matches_recording(title: &str, artist: &str, other_title: &str, other_artist: &str) -> bool {
    normalize(title) == normalize(other_title) && normalize(artist) == normalize(other_artist)
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map_or_else(|| std::env::temp_dir().join("HiyoDyna"), PathBuf::from);
    Some(base.join("lyrics"))
}

pub(crate) fn clear_cache() {
    if let Some(dir) = cache_dir()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten().filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x == "json" || x == "tmp")
        }) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn cache_path(key: &str) -> Option<PathBuf> {
    // Stable FNV-1a key, independent of process hash randomization.
    let hash = key.bytes().fold(0xcbf29ce484222325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    });
    // Parsed timing semantics changed; leave old cache files untouched and refetch.
    Some(cache_dir()?.join(format!("v2-{hash:016x}.json")))
}

const MAX_RESPONSE_BYTES: usize = 2_000_000;
const MAX_REDIRECTS: usize = 10;
// The search request asks for 8 items; cap how many matched candidates a
// hostile or bloated response can make the resolver download sequentially.
const AMLL_MAX_MATCH_FETCHES: usize = 8;

static PROVIDER_POISON_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Locks `mutex`, recovering the contents if a previous holder panicked
/// (decided policy 2026-12-11, shared with media/accessibility): recover
/// and log once per process instead of failing the provider for life.
fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            if !PROVIDER_POISON_LOGGED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                crate::report::trouble("provider lock poisoned; recovered its contents");
            }
            poisoned.into_inner()
        }
    }
}

static COOLDOWN: OnceLock<Mutex<[Option<SystemTime>; 3]>> = OnceLock::new();
static REQUEST_LOCKS: OnceLock<[Mutex<()>; 3]> = OnceLock::new();

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Provider {
    Amll = 0,
    Lrclib = 1,
    Netease = 2,
}

impl Provider {
    fn name(self) -> &'static str {
        match self {
            Self::Amll => "AMLL TTML DB",
            Self::Lrclib => "LRCLIB",
            Self::Netease => "NetEase",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SearchResult {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds; zero when the provider's search response omits duration.
    pub duration: f64,
    pub source: String,
    /// Verified timing when included in search; otherwise "Unknown" until fetched.
    pub timing: String,
    provider: Provider,
    id: u64,
    lyrics: Option<Lyrics>,
}

/// One process-wide client so searches reuse pooled keep-alive connections
/// instead of paying DNS/TCP/TLS setup on every click.
static SHARED_CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();

fn shared_client() -> Result<&'static Client, String> {
    SHARED_CLIENT
        .get_or_init(client)
        .as_ref()
        .map_err(Clone::clone)
}

fn client() -> Result<Client, String> {
    Client::builder()
        .timeout(Duration::from_secs(8))
        .connect_timeout(Duration::from_secs(4))
        .user_agent(concat!(
            "HiyoDyna v",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/hiyo41/HiyoDyna)"
        ))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if attempt
                .previous()
                .last()
                .is_some_and(|previous| !crate::net::redirect_is_safe(previous, attempt.url()))
            {
                return attempt.error("refusing to redirect from HTTPS to HTTP");
            }
            attempt.follow()
        }))
        .build()
        .map_err(|e| e.to_string())
}

fn check_current(current: &impl Fn() -> bool) -> Result<(), String> {
    if current() {
        Ok(())
    } else {
        Err("Lyric request cancelled".into())
    }
}

fn read_json(mut reader: impl Read, current: &impl Fn() -> bool) -> Result<Value, String> {
    let mut body = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        check_current(current)?;
        let len = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if len == 0 {
            break;
        }
        if body.len() + len > MAX_RESPONSE_BYTES {
            return Err("Provider response exceeds 2 MB".into());
        }
        body.extend_from_slice(&buffer[..len]);
    }
    check_current(current)?;
    serde_json::from_slice(&body).map_err(|error| format!("Invalid provider JSON: {error}"))
}

fn retry_after_deadline(value: Option<&str>, now: SystemTime) -> Option<SystemTime> {
    // A provider must not disable automatic lyrics for more than five minutes.
    const MAX_COOLDOWN_SECONDS: u64 = 300;
    let delay = value
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(60)
        .clamp(1, MAX_COOLDOWN_SECONDS - 1);
    now.checked_add(Duration::from_secs(delay + 1))
}

fn request(
    client: &Client,
    url: &str,
    provider: Provider,
    current: &impl Fn() -> bool,
) -> Result<Value, String> {
    request_optional(client, url, provider, current)?
        .ok_or_else(|| format!("Provider returned HTTP {}", reqwest::StatusCode::NOT_FOUND))
}

fn request_optional(
    client: &Client,
    url: &str,
    provider: Provider,
    current: &impl Fn() -> bool,
) -> Result<Option<Value>, String> {
    check_current(current)?;
    let index = provider as usize;
    let request_locks = REQUEST_LOCKS.get_or_init(|| std::array::from_fn(|_| Mutex::new(())));
    let _request_guard = lock_recover(&request_locks[index]);
    check_current(current)?;
    let cooldown = COOLDOWN.get_or_init(|| Mutex::new([None; 3]));
    if lock_recover(cooldown)[index].is_some_and(|until| until > SystemTime::now()) {
        return Err("Provider temporarily rate limited".into());
    }
    let response = client.get(url).send().map_err(|e| e.to_string())?;
    check_current(current)?;
    if response.status().as_u16() == 429 || response.status().as_u16() == 503 {
        lock_recover(cooldown)[index] = retry_after_deadline(
            response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok()),
            SystemTime::now(),
        );
        return Err(format!("Provider returned HTTP {}", response.status()));
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("Provider returned HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_RESPONSE_BYTES as u64)
    {
        return Err("Provider response exceeds 2 MB".into());
    }
    read_json(response, current).map(Some)
}

fn url(base: &str, pairs: &[(&str, String)]) -> String {
    // Every base here is a compile-time https constant; if one ever stops
    // parsing, fall back to the bare base instead of panicking.
    let Ok(mut url) = reqwest::Url::parse(base) else {
        return base.to_string();
    };
    url.query_pairs_mut()
        .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
    url.into()
}

fn joined_names(value: &Value) -> String {
    value
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(|v| v.as_str().or_else(|| v["name"].as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn first_name(value: &Value) -> String {
    value
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or_default()
        .into()
}

fn timing(lyrics: &Lyrics) -> &'static str {
    match quality(lyrics).0 {
        3 => "Words",
        2 => "Lines",
        _ if !lyrics.lines.is_empty() => "Text",
        _ => "Unknown",
    }
}

fn search_results(provider: Provider, data: &Value) -> Result<Vec<SearchResult>, String> {
    let items = match provider {
        Provider::Amll if data["status"].as_u64() == Some(200) => data["data"]["items"].as_array(),
        Provider::Lrclib => data.as_array(),
        Provider::Netease if data["code"].as_u64() == Some(200) => {
            if data["result"]["songCount"].as_u64() == Some(0) {
                return Ok(Vec::new());
            }
            data["result"]["songs"].as_array()
        }
        _ => None,
    }
    .ok_or_else(|| "Invalid search response or provider unavailable".to_string())?;
    Ok(items
        .iter()
        .take(100)
        .filter_map(|item| {
            let id = item["id"].as_u64()?;
            let (title, artist, album, duration, lyrics) = match provider {
                Provider::Amll => (
                    first_name(&item["musicNames"]),
                    joined_names(&item["artistNames"]),
                    first_name(&item["albumNames"]),
                    0.0,
                    None,
                ),
                Provider::Lrclib => (
                    item["trackName"].as_str()?.into(),
                    item["artistName"].as_str().unwrap_or_default().into(),
                    item["albumName"].as_str().unwrap_or_default().into(),
                    item["duration"].as_f64().unwrap_or_default(),
                    lrclib_lyrics(item),
                ),
                Provider::Netease => (
                    item["name"].as_str()?.into(),
                    joined_names(&item["artists"]),
                    item["album"]["name"].as_str().unwrap_or_default().into(),
                    item["duration"].as_f64().unwrap_or_default() / 1000.0,
                    None,
                ),
            };
            if title.trim().is_empty() {
                return None;
            }
            let timing = lyrics.as_ref().map(timing).unwrap_or("Unknown").into();
            Some(SearchResult {
                title,
                artist,
                album,
                duration: if duration.is_finite() && duration > 0.0 {
                    duration
                } else {
                    0.0
                },
                source: provider.name().into(),
                timing,
                provider,
                id,
                lyrics,
            })
        })
        .collect())
}

fn rank_results(mut results: Vec<SearchResult>, title: &str, artist: &str) -> Vec<SearchResult> {
    results.retain(|result| {
        result
            .lyrics
            .as_ref()
            .is_none_or(|lyrics| quality(lyrics).0 > 0)
    });
    // Normalize the query once and each candidate once; the comparator
    // previously renormalized everything on every comparison.
    let query_title = normalize(title);
    let query_artist = normalize(artist);
    let artist_present = !artist.trim().is_empty();
    let mut keyed: Vec<((u8, u8), SearchResult)> = results
        .into_iter()
        .map(|result| {
            let exact_title = normalize(&result.title) == query_title;
            let exact_artist = artist_present && normalize(&result.artist) == query_artist;
            let timing = match result.timing.as_str() {
                "Words" => 3,
                "Lines" => 2,
                "Text" => 1,
                _ => 0,
            };
            (
                (u8::from(exact_title) * 2 + u8::from(exact_artist), timing),
                result,
            )
        })
        .collect();
    keyed.sort_by(|(rank_a, a), (rank_b, b)| {
        rank_b
            .cmp(rank_a)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.artist.cmp(&b.artist))
            .then_with(|| a.album.cmp(&b.album))
            .then_with(|| a.id.cmp(&b.id))
    });
    results = keyed.into_iter().map(|(_, result)| result).collect();
    let mut seen = std::collections::HashSet::new();
    results.retain(|result| seen.insert((result.provider, result.id)));
    results.truncate(24);
    results
}

fn search_url(provider: Provider, title: &str, artist: &str) -> String {
    match provider {
        Provider::Amll => url(
            "https://api.amll.dev/v1/lyrics/search",
            &[
                ("musicName", title.into()),
                ("artistName", artist.into()),
                ("pageSize", "8".into()),
            ],
        ),
        Provider::Lrclib => {
            let pairs = if title.is_empty() {
                vec![("q", artist.into())]
            } else {
                [("track_name", title), ("artist_name", artist)]
                    .into_iter()
                    .filter(|(_, value)| !value.is_empty())
                    .map(|(key, value)| (key, value.into()))
                    .collect()
            };
            url("https://lrclib.net/api/search", &pairs)
        }
        // Public endpoints on NetEase's own host, without cookies, keys, or a proxy.
        Provider::Netease => url(
            "https://music.163.com/api/search/get",
            &[
                ("s", format!("{title} {artist}").trim().into()),
                ("type", "1".into()),
                ("offset", "0".into()),
                ("limit", "8".into()),
            ],
        ),
    }
}

#[derive(Debug)]
pub(crate) struct SearchResponse {
    pub results: Vec<SearchResult>,
    pub warnings: Vec<String>,
}

fn finish_search(
    results: Vec<SearchResult>,
    errors: Vec<String>,
    successes: usize,
) -> Result<SearchResponse, String> {
    if successes == 0 {
        Err(format!("All lyric providers failed: {}", errors.join("; ")))
    } else {
        Ok(SearchResponse {
            results,
            warnings: errors,
        })
    }
}

/// Explicit searches bypass the automatic match/miss cache and retain alternative versions.
/// A successful empty provider response is distinct from all providers being unavailable.
pub(crate) fn search(
    title: &str,
    artist: &str,
    current: impl Fn() -> bool + Sync,
) -> Result<SearchResponse, String> {
    check_current(&current)?;
    let (title, artist) = (title.trim(), artist.trim());
    if title.is_empty() && artist.is_empty() {
        return Err("Enter a song title or artist".into());
    }
    if title.len() > 500 || artist.len() > 500 {
        return Err("Search title or artist is too long".into());
    }
    let client = shared_client()?;
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut successes = 0;
    let outcomes = std::thread::scope(|scope| {
        let client = &client;
        let current = &current;
        let handles = [Provider::Amll, Provider::Lrclib, Provider::Netease].map(|provider| {
            (
                provider,
                scope.spawn(move || {
                    request(
                        client,
                        &search_url(provider, title, artist),
                        provider,
                        current,
                    )
                    .and_then(|data| search_results(provider, &data))
                }),
            )
        });
        handles.map(|(provider, handle)| {
            (
                provider,
                handle
                    .join()
                    .unwrap_or_else(|_| Err("Provider search interrupted".into())),
            )
        })
    });
    for (provider, outcome) in outcomes {
        match outcome {
            Ok(items) => {
                successes += 1;
                // Keep space for each provider, including less common recordings.
                results.extend(rank_results(items, title, artist).into_iter().take(8));
            }
            Err(error) => errors.push(format!("{}: {error}", provider.name())),
        }
    }
    check_current(&current)?;
    finish_search(rank_results(results, title, artist), errors, successes)
}

fn provider_lyrics(provider: Provider, data: &Value) -> Option<Lyrics> {
    let mut lyrics = match provider {
        Provider::Amll if data["status"].as_u64() == Some(200) => {
            data["data"]["lyrics"].as_str().and_then(parse_ttml)
        }
        Provider::Lrclib => lrclib_lyrics(data),
        Provider::Netease
            if data["code"].as_u64() == Some(200)
                && data["uncollected"].as_bool() != Some(true) =>
        {
            if data["nolyric"].as_bool() == Some(true) {
                Some(Lyrics {
                    instrumental: true,
                    ..Default::default()
                })
            } else {
                let text = data["lrc"]["lyric"].as_str()?;
                parse_lrc(text).or_else(|| {
                    // Untimed lyrics may also be returned; preserve text without inventing timestamps.
                    if text.trim_start().starts_with('[') {
                        None
                    } else {
                        lrclib_lyrics(&serde_json::json!({"plainLyrics": text}))
                    }
                })
            }
        }
        _ => None,
    }?;
    lyrics.source = provider.name().into();
    lyrics.credits = match provider {
        Provider::Amll => joined_names(&data["data"]["authorUsernames"]),
        Provider::Netease => data["lyricUser"]["nickname"]
            .as_str()
            .unwrap_or_default()
            .into(),
        Provider::Lrclib => String::new(),
    };
    Some(lyrics)
}

fn fetch_with(
    client: &Client,
    result: &SearchResult,
    current: &impl Fn() -> bool,
) -> Result<Lyrics, String> {
    fetch_using(result, current, |url, provider| {
        request_optional(client, url, provider, current)
    })
}

fn fetch_using(
    result: &SearchResult,
    current: &impl Fn() -> bool,
    mut request: impl FnMut(&str, Provider) -> Result<Option<Value>, String>,
) -> Result<Lyrics, String> {
    check_current(current)?;
    if let Some(mut lyrics) = result.lyrics.clone() {
        lyrics.source = result.source.clone();
        check_current(current)?;
        return require_sync(lyrics);
    }
    let url = match result.provider {
        Provider::Amll => format!("https://api.amll.dev/v1/lyrics/get?id={}", result.id),
        Provider::Lrclib => format!("https://lrclib.net/api/get/{}", result.id),
        Provider::Netease => format!(
            "https://music.163.com/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1",
            result.id
        ),
    };
    let data = request(&url, result.provider)?
        .ok_or_else(|| format!("Provider returned HTTP {}", reqwest::StatusCode::NOT_FOUND))?;
    let lyrics = provider_lyrics(result.provider, &data).ok_or_else(|| {
        format!(
            "{} returned no usable lyrics for this recording",
            result.source
        )
    })?;
    check_current(current)?;
    require_sync(lyrics)
}

fn require_sync(lyrics: Lyrics) -> Result<Lyrics, String> {
    if quality(&lyrics).0 > 0 {
        Ok(lyrics)
    } else {
        Err("No synchronized lyrics for this recording. Try another match.".into())
    }
}

/// The user explicitly chooses a recording, so do not apply the playing track's metadata filter.
/// Manual choices never overwrite the automatic match cache.
pub(crate) fn fetch(result: &SearchResult, current: impl Fn() -> bool) -> Result<Lyrics, String> {
    check_current(&current)?;
    fetch_with(shared_client()?, result, &current)
}

#[cfg(test)]
fn automatic_match(result: &SearchResult, title: &str, artist: &str, duration: f64) -> bool {
    automatic_match_normalized(result, &normalize(title), &normalize(artist), duration)
}

fn automatic_match_normalized(
    result: &SearchResult,
    title: &str,
    artist: &str,
    duration: f64,
) -> bool {
    !title.is_empty()
        && !artist.is_empty()
        && normalize(&result.title) == title
        && normalize(&result.artist) == artist
        && (duration <= 0.0 || (result.duration > 0.0 && (result.duration - duration).abs() <= 2.0))
}

fn lrclib_lyrics(data: &Value) -> Option<Lyrics> {
    if data["instrumental"].as_bool() == Some(true) {
        Some(Lyrics {
            instrumental: true,
            ..Default::default()
        })
    } else {
        let mut best = data["lyricsfile"].as_str().and_then(parse_lyricsfile);
        if let Some(lyrics) = data["syncedLyrics"].as_str().and_then(parse_lrc) {
            choose_lyrics(&mut best, lyrics);
        }
        if best.is_none() {
            best = data["plainLyrics"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map(|text| Lyrics {
                    lines: text
                        .lines()
                        .take(3000)
                        .map(|line| LyricLine {
                            start: 0.0,
                            end: 0.0,
                            word_sync: false,
                            words: vec![LyricWord {
                                text: line.into(),
                                start: 0.0,
                                end: 0.0,
                            }],
                        })
                        .collect(),
                    ..Default::default()
                });
        }
        best
    }
}

fn quality(lyrics: &Lyrics) -> (u8, f64, usize) {
    if !lyrics.is_synchronized() {
        return (u8::from(lyrics.instrumental), 0.0, 0);
    }
    let words = lyrics
        .lines
        .iter()
        .filter(|line| line.has_word_sync())
        .count();
    let timed = lyrics
        .lines
        .iter()
        .filter(|line| line.start.is_finite() && line.end.is_finite() && line.end > line.start)
        .count();
    if words > 0 {
        (3, words as f64 / lyrics.lines.len() as f64, timed)
    } else if timed > 0 {
        (2, 0.0, timed)
    } else {
        (0, 0.0, 0)
    }
}

fn choose_lyrics(best: &mut Option<Lyrics>, candidate: Lyrics) {
    if quality(&candidate).0 > 0
        && best
            .as_ref()
            .is_none_or(|best| quality(&candidate) > quality(best))
    {
        *best = Some(candidate);
    }
}

fn needs_fallback(best: Option<&Lyrics>) -> bool {
    !best.is_some_and(|lyrics| {
        !lyrics.lines.is_empty() && lyrics.lines.iter().all(LyricLine::has_word_sync)
    })
}

pub(crate) fn resolve(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
    current: impl Fn() -> bool,
) -> Option<Lyrics> {
    if !current() {
        return None;
    }
    // Old caches can contain plain text or a lower-quality automatic choice.
    // Fields are length-prefixed so metadata containing newlines cannot make
    // ("A\nB", "C") collide with ("A", "B\nC") on the same hash.
    let key = format!(
        "sync-v2\n{}\n{}\n{}\n{}",
        length_prefix(title),
        length_prefix(artist),
        length_prefix(album),
        duration.round()
    );
    resolve_with(
        title,
        artist,
        album,
        duration,
        &current,
        cache_path(&key),
        |url, provider| {
            let client = shared_client()?;
            request_optional(client, url, provider, &current)
        },
    )
}

/// Reads at most `max_bytes + 1` bytes and errors on the sentinel, so a
/// cache file replaced or grown after the metadata pre-check cannot force
/// an unbounded allocation.
fn read_cache_capped(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_RESPONSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(std::io::Error::other(
            "lyrics cache entry exceeds its bound",
        ));
    }
    Ok(bytes)
}

/// One tracked provider request: failures and non-LRCLIB misses mark the
/// lookup incomplete so an authoritative miss is never cached for them.
fn tracked_get(
    request: &mut impl FnMut(&str, Provider) -> Result<Option<Value>, String>,
    complete: &std::cell::Cell<bool>,
    url: &str,
    provider: Provider,
) -> Option<Value> {
    match request(url, provider) {
        Ok(data) => {
            // Only LRCLIB's direct recording lookup defines HTTP 404 as a miss.
            if data.is_none() && provider != Provider::Lrclib {
                complete.set(false);
            }
            data
        }
        Err(_) => {
            complete.set(false);
            None
        }
    }
}

fn resolve_with(
    title: &str,
    artist: &str,
    album: &str,
    duration: f64,
    current: &impl Fn() -> bool,
    path: Option<PathBuf>,
    mut request: impl FnMut(&str, Provider) -> Result<Option<Value>, String>,
) -> Option<Lyrics> {
    if !current() {
        return None;
    }
    if let Some(path) = &path
        && let Ok(meta) = path.metadata()
        && meta.len() <= MAX_RESPONSE_BYTES as u64
        && meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < Duration::from_secs(7 * 86400))
        && let Ok(bytes) = read_cache_capped(path)
        && let Ok(lyrics) = serde_json::from_slice::<Option<Lyrics>>(&bytes)
        && lyrics.as_ref().is_none_or(|lyrics| quality(lyrics).0 > 0)
    {
        // Authoritative misses expire sooner than successful metadata matches.
        if lyrics.is_some()
            || meta
                .modified()
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < Duration::from_secs(300))
        {
            return lyrics;
        }
    }
    let complete = std::cell::Cell::new(true);
    let mut best = None;
    let search = url(
        "https://api.amll.dev/v1/lyrics/search",
        &[
            ("musicName", title.into()),
            ("artistName", artist.into()),
            ("pageSize", "8".into()),
        ],
    );
    if let Some(data) = tracked_get(&mut request, &complete, &search, Provider::Amll)
        && data["status"].as_u64() == Some(200)
        && let Some(items) = data["data"]["items"].as_array()
    {
        if items.iter().any(|item| {
            item["id"].as_u64().is_none()
                || ["musicNames", "artistNames"].into_iter().any(|field| {
                    !item[field]
                        .as_array()
                        .is_some_and(|names| names.iter().all(Value::is_string))
                })
        }) {
            complete.set(false);
        }
        let normalized_title = normalize(title);
        let normalized_artist = normalize(artist);
        let matches: Vec<_> = items
            .iter()
            .filter(|item| {
                item["musicNames"].as_array().is_some_and(|names| {
                    names
                        .iter()
                        .any(|n| normalize(n.as_str().unwrap_or_default()) == normalized_title)
                }) && item["artistNames"].as_array().is_some_and(|names| {
                    names
                        .iter()
                        .any(|n| normalize(n.as_str().unwrap_or_default()) == normalized_artist)
                })
            })
            .collect();
        if matches.len() > AMLL_MAX_MATCH_FETCHES {
            complete.set(false);
        }
        // Try matches in provider order: when one cannot be downloaded or
        // its timing runs past the track, fall through to the next match
        // instead of skipping AMLL entirely.
        for item in matches.iter().take(AMLL_MAX_MATCH_FETCHES) {
            let mut fetched = false;
            if let Some(id) = item["id"].as_u64()
                && let Some(data) = tracked_get(
                    &mut request,
                    &complete,
                    &format!("https://api.amll.dev/v1/lyrics/get?id={id}"),
                    Provider::Amll,
                )
                && data["status"].as_u64() == Some(200)
                && let Some(mut lyrics) = data["data"]["lyrics"].as_str().and_then(parse_ttml)
            {
                fetched = true;
                lyrics.source = "AMLL TTML DB".into();
                lyrics.credits = data["data"]["authorUsernames"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                if duration <= 0.0 || lyrics.lines.iter().all(|line| line.end <= duration + 3.0) {
                    choose_lyrics(&mut best, lyrics);
                }
            }
            if !fetched {
                complete.set(false);
            }
            if best.is_some() || !current() {
                break;
            }
        }
    } else {
        complete.set(false);
    }
    let mut lrclib_usable = false;
    if needs_fallback(best.as_ref()) {
        let mut pairs = vec![("track_name", title.into()), ("artist_name", artist.into())];
        if !album.is_empty() {
            pairs.push(("album_name", album.into()));
        }
        if (1.0..=3600.0).contains(&duration) {
            pairs.push(("duration", duration.round().to_string()));
        }
        if let Some(data) = tracked_get(
            &mut request,
            &complete,
            &url("https://lrclib.net/api/get", &pairs),
            Provider::Lrclib,
        ) {
            if !data["trackName"].is_string()
                || !data["artistName"].is_string()
                || !data["duration"]
                    .as_f64()
                    .is_some_and(|value| value.is_finite() && value >= 0.0)
            {
                complete.set(false);
            } else if matches_recording(
                title,
                artist,
                data["trackName"].as_str().unwrap_or_default(),
                data["artistName"].as_str().unwrap_or_default(),
            ) && (duration <= 0.0
                || data["duration"]
                    .as_f64()
                    .is_some_and(|d| (d - duration).abs() <= 2.0))
            {
                if let Some(mut result) = lrclib_lyrics(&data) {
                    if quality(&result).0 == 0
                        && ["syncedLyrics", "lyricsfile"].into_iter().any(|field| {
                            data[field]
                                .as_str()
                                .is_some_and(|text| !text.trim().is_empty())
                        })
                    {
                        complete.set(false);
                    }
                    result.source = "LRCLIB".into();
                    lrclib_usable |= quality(&result).0 > 0;
                    choose_lyrics(&mut best, result);
                } else if !(data.get("syncedLyrics").is_some_and(Value::is_null)
                    && data.get("plainLyrics").is_some_and(Value::is_null)
                    && data.get("lyricsfile").is_none_or(Value::is_null))
                {
                    complete.set(false);
                }
            }
        }
    }
    // The direct LRCLIB lookup returns a single recording; when it is
    // unusable, search LRCLIB for the next candidates (best timing and
    // closest duration first) before falling through to NetEase.
    if needs_fallback(best.as_ref())
        && !lrclib_usable
        && let Some(data) = tracked_get(
            &mut request,
            &complete,
            &search_url(Provider::Lrclib, title, artist),
            Provider::Lrclib,
        )
    {
        match search_results(Provider::Lrclib, &data) {
            Ok(mut results) => {
                if data
                    .as_array()
                    .is_some_and(|items| results.len() < items.len().min(100))
                {
                    complete.set(false);
                }
                let query_title = normalize(title);
                let query_artist = normalize(artist);
                results.retain(|result| {
                    automatic_match_normalized(result, &query_title, &query_artist, duration)
                });
                results.sort_by(|a, b| {
                    let timing = |result: &SearchResult| match result.timing.as_str() {
                        "Words" => 3,
                        "Lines" => 2,
                        "Text" => 1,
                        _ => 0,
                    };
                    let delta = |result: &SearchResult| {
                        if duration > 0.0 && result.duration > 0.0 {
                            (result.duration - duration).abs()
                        } else {
                            f64::INFINITY
                        }
                    };
                    timing(b)
                        .cmp(&timing(a))
                        .then_with(|| delta(a).total_cmp(&delta(b)))
                        .then_with(|| a.id.cmp(&b.id))
                });
                for result in results.into_iter().take(3) {
                    match fetch_using(&result, current, &mut request) {
                        Ok(lyrics) => choose_lyrics(&mut best, lyrics),
                        Err(_) => complete.set(false),
                    }
                    if !current() || !needs_fallback(best.as_ref()) {
                        break;
                    }
                }
            }
            Err(_) => complete.set(false),
        }
    }
    if needs_fallback(best.as_ref()) {
        if let Some(data) = tracked_get(
            &mut request,
            &complete,
            &search_url(Provider::Netease, title, artist),
            Provider::Netease,
        ) && let Ok(mut results) = search_results(Provider::Netease, &data)
        {
            if data["result"]["songs"]
                .as_array()
                .is_some_and(|items| results.len() < items.len().min(100))
            {
                complete.set(false);
            }
            let query_title = normalize(title);
            let query_artist = normalize(artist);
            results.retain(|result| {
                automatic_match_normalized(result, &query_title, &query_artist, duration)
            });
            let query_album = normalize(album);
            // Fetch the clearest candidates first: album match, then
            // verified timing (Words > Lines > Text > Unknown), then the
            // closest duration. Unknown-duration candidates sort last
            // within their timing class instead of winning by id order.
            let mut keyed: Vec<(bool, std::cmp::Reverse<u8>, f64, u64, SearchResult)> = results
                .into_iter()
                .map(|result| {
                    let timing = match result.timing.as_str() {
                        "Words" => 3,
                        "Lines" => 2,
                        "Text" => 1,
                        _ => 0,
                    };
                    let delta = if duration > 0.0 && result.duration > 0.0 {
                        (result.duration - duration).abs()
                    } else {
                        f64::INFINITY
                    };
                    (
                        normalize(&result.album) != query_album,
                        std::cmp::Reverse(timing),
                        delta,
                        result.id,
                        result,
                    )
                })
                .collect();
            keyed.sort_by(|a, b| {
                a.0.cmp(&b.0)
                    .then_with(|| a.1.cmp(&b.1))
                    .then_with(|| a.2.total_cmp(&b.2))
                    .then_with(|| a.3.cmp(&b.3))
            });
            results = keyed
                .into_iter()
                .map(|(_, _, _, _, result)| result)
                .collect();
            for result in results.into_iter().take(3) {
                match fetch_using(&result, current, &mut request) {
                    Ok(lyrics) => choose_lyrics(&mut best, lyrics),
                    Err(_) => complete.set(false),
                }
                if !current() || !needs_fallback(best.as_ref()) {
                    break;
                }
            }
        } else {
            complete.set(false);
        }
    }
    if !current() {
        return None;
    }
    // An incomplete lookup cannot establish absence. Preserve usable results,
    // but leave transient failures and invalid responses immediately retryable.
    if best.is_none() && !complete.get() {
        return None;
    }
    if let Some(path) = path {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
            if let Ok(entries) = std::fs::read_dir(dir) {
                let mut entries: Vec<_> = entries
                    .flatten()
                    .filter(|e| {
                        e.path()
                            .extension()
                            .is_some_and(|x| x == "json" || x == "tmp")
                    })
                    .collect();
                entries.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
                let excess = entries.len().saturating_sub(127);
                for entry in entries.into_iter().take(excess) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        if let Ok(bytes) = serde_json::to_vec(&best)
            && bytes.len() <= MAX_RESPONSE_BYTES
        {
            // Write through a temp file so a crash mid-write cannot leave a
            // truncated entry that still counts against the 128-entry bound.
            let temp = path.with_extension("json.tmp");
            if std::fs::write(&temp, bytes).is_ok() && std::fs::rename(&temp, path).is_err() {
                let _ = std::fs::remove_file(&temp);
            }
        }
    }
    best
}

/// Disambiguates a cache-key field: a length prefix keeps values containing
/// separators from aliasing into the same key.
fn length_prefix(field: &str) -> String {
    format!("{}:{field}", field.chars().count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn read_request(stream: &mut TcpStream) {
        let mut request = [0_u8; 2048];
        let _ = stream.read(&mut request).unwrap();
    }

    fn json_response(stream: &mut TcpStream) {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
    }

    struct ResolutionCache(PathBuf);

    impl ResolutionCache {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join("opencode").join(format!(
                "hiyodyna-lyrics-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.join("entry.json"))
        }

        fn resolve(
            &self,
            current: &impl Fn() -> bool,
            request: impl FnMut(&str, Provider) -> Result<Option<Value>, String>,
        ) -> Option<Lyrics> {
            resolve_with(
                "Title",
                "Artist",
                "Album",
                120.0,
                current,
                Some(self.0.clone()),
                request,
            )
        }
    }

    impl Drop for ResolutionCache {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(self.0.with_extension("json.tmp"));
            let _ = std::fs::remove_dir(self.0.parent().unwrap());
        }
    }

    #[test]
    fn provider_client_refuses_downgrade_redirect() {
        let https = reqwest::Url::parse("https://lrclib.net/api/get/1").unwrap();
        let http = reqwest::Url::parse("http://127.0.0.1/asset").unwrap();
        assert!(!crate::net::redirect_is_safe(&https, &http));
        assert!(crate::net::redirect_is_safe(&https, &https));
        // The provider client still follows an ordinary same-scheme redirect.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let response = client()
            .unwrap()
            .get(format!("http://{address}/start"))
            .send()
            .unwrap();
        assert!(response.status().is_success());
        assert_eq!(response.text().unwrap(), "{}");
        server.join().unwrap();
    }

    fn no_match(provider: Provider) -> Value {
        match provider {
            Provider::Amll => serde_json::json!({"status": 200, "data": {"items": []}}),
            Provider::Lrclib => {
                serde_json::json!({"trackName": "Title", "artistName": "Artist", "duration": 120.0,
                "instrumental": false, "syncedLyrics": null, "plainLyrics": null})
            }
            Provider::Netease => serde_json::json!({"code": 200, "result": {"songCount": 0}}),
        }
    }

    #[test]
    fn automatic_resolution_does_not_cache_transient_failures() {
        for error in [
            "offline",
            "operation timed out",
            "Provider returned HTTP 503 Service Unavailable",
            "Invalid provider JSON",
        ] {
            let cache = ResolutionCache::new();
            assert!(cache.resolve(&|| true, |_, _| Err(error.into())).is_none());
            assert!(
                !cache.0.exists(),
                "transient failure must stay retryable: {error}"
            );
        }
    }

    #[test]
    fn automatic_resolution_does_not_cache_partial_outages_or_malformed_responses() {
        for malformed in [false, true] {
            for failed_provider in [Provider::Amll, Provider::Lrclib, Provider::Netease] {
                let cache = ResolutionCache::new();
                assert!(
                    cache
                        .resolve(&|| true, |_, provider| {
                            if provider == failed_provider {
                                if malformed {
                                    Ok(Some(serde_json::json!({})))
                                } else {
                                    Err("offline".into())
                                }
                            } else {
                                Ok(Some(no_match(provider)))
                            }
                        })
                        .is_none()
                );
                assert!(
                    !cache.0.exists(),
                    "an incomplete lookup cannot establish a cached miss"
                );
            }
        }
    }

    #[test]
    fn automatic_resolution_does_not_cache_silently_dropped_invalid_recordings() {
        for (malformed_provider, data) in [
            (
                Provider::Amll,
                serde_json::json!({"status": 200, "data": {"items": [{}]}}),
            ),
            (
                Provider::Lrclib,
                serde_json::json!({"trackName": "Title", "artistName": "Artist", "duration": 120.0,
                "syncedLyrics": "[invalid]Broken timing", "plainLyrics": "First line"}),
            ),
            (
                Provider::Netease,
                serde_json::json!({"code": 200, "result": {"songCount": 1, "songs": [{}]}}),
            ),
        ] {
            let cache = ResolutionCache::new();
            assert!(
                cache
                    .resolve(&|| true, |_, provider| Ok(Some(
                        if provider == malformed_provider {
                            data.clone()
                        } else {
                            no_match(provider)
                        }
                    )))
                    .is_none()
            );
            assert!(
                !cache.0.exists(),
                "malformed recordings from provider {malformed_provider:?} cannot establish absence"
            );
        }
    }

    #[test]
    fn automatic_resolution_does_not_cache_failed_matched_lyric_downloads() {
        for failed_provider in [Provider::Amll, Provider::Netease] {
            let cache = ResolutionCache::new();
            assert!(cache.resolve(&|| true, |url, provider| {
                if provider != failed_provider {
                    return Ok(Some(no_match(provider)));
                }
                if url.contains("/lyrics/get") || url.contains("/song/lyric") {
                    return Err("operation timed out".into());
                }
                Ok(Some(if provider == Provider::Amll {
                    serde_json::json!({"status": 200, "data": {"items": [{"id": 42, "musicNames": ["Title"], "artistNames": ["Artist"]}]}})
                } else {
                    serde_json::json!({"code": 200, "result": {"songCount": 1, "songs": [{"id": 42, "name": "Title", "artists": [{"name": "Artist"}], "album": {"name": "Album"}, "duration": 120000}]}})
                }))
            }).is_none());
            assert!(
                !cache.0.exists(),
                "a matched recording with a failed download must remain retryable"
            );
        }
    }

    #[test]
    fn automatic_resolution_caches_authoritative_misses() {
        let cache = ResolutionCache::new();
        assert!(
            cache
                .resolve(&|| true, |url, provider| {
                    // The LRCLIB search fallback is a real second endpoint;
                    // answer it with an authoritative empty result list.
                    if provider == Provider::Lrclib && url.contains("/api/search") {
                        return Ok(Some(serde_json::json!([])));
                    }
                    Ok(Some(no_match(provider)))
                })
                .is_none()
        );
        assert_eq!(std::fs::read(&cache.0).unwrap(), b"null");
        assert!(
            cache
                .resolve(&|| true, |_, _| panic!(
                    "fresh authoritative miss should use the cache"
                ))
                .is_none()
        );
    }

    #[test]
    fn automatic_resolution_only_caches_not_found_from_direct_lrclib_lookup() {
        for (missing_provider, cacheable) in [
            (Provider::Amll, false),
            (Provider::Lrclib, true),
            (Provider::Netease, false),
        ] {
            let cache = ResolutionCache::new();
            assert!(
                cache
                    .resolve(&|| true, |_, provider| {
                        Ok((provider != missing_provider).then(|| no_match(provider)))
                    })
                    .is_none()
            );
            assert_eq!(
                cache.0.exists(),
                cacheable,
                "HTTP 404 from provider {missing_provider:?} has different absence semantics"
            );
        }
    }

    #[test]
    fn automatic_resolution_cancellation_never_writes_a_miss() {
        let cache = ResolutionCache::new();
        let current = std::cell::Cell::new(true);
        assert!(
            cache
                .resolve(&|| current.get(), |_, provider| {
                    current.set(false);
                    Ok(Some(no_match(provider)))
                })
                .is_none()
        );
        assert!(
            !cache.0.exists(),
            "cancelled lookups cannot write negative cache entries"
        );
    }

    #[test]
    fn automatic_resolution_caches_usable_lyrics_despite_fallback_outage() {
        let cache = ResolutionCache::new();
        let lyrics = cache.resolve(&|| true, |_, provider| match provider {
            Provider::Amll => Ok(Some(no_match(provider))),
            Provider::Lrclib => Ok(Some(serde_json::json!({"trackName": "Title", "artistName": "Artist", "duration": 120.0,
                "syncedLyrics": "[00:01]First line\n[00:04]Next line"}))),
            _ => Err("offline".into()),
        }).unwrap();
        assert_eq!(lyrics.lines[0].text(), "First line");
        let cached = cache
            .resolve(&|| true, |_, _| {
                panic!("usable lyrics should use the cache")
            })
            .unwrap();
        assert_eq!(cached.lines[1].text(), "Next line");
    }

    #[test]
    fn automatic_resolution_tries_next_amll_match_when_the_first_download_fails() {
        let cache = ResolutionCache::new();
        let lyrics = cache
            .resolve(&|| true, |url, provider| match provider {
                Provider::Amll if url.contains("/lyrics/search") => {
                    Ok(Some(serde_json::json!({"status": 200, "data": {"items": [
                        {"id": 1, "musicNames": ["Title"], "artistNames": ["Artist"]},
                        {"id": 2, "musicNames": ["Title"], "artistNames": ["Artist"]}
                    ]}})))
                }
                Provider::Amll if url.contains("id=1") => Err("operation timed out".into()),
                Provider::Amll => Ok(Some(serde_json::json!({"status": 200, "data": {
                    "lyrics": "<tt><body><p begin=\"1s\" end=\"5s\"><span begin=\"1s\" end=\"2s\">Second </span><span begin=\"2s\" end=\"5s\">match</span></p></body></tt>",
                    "authorUsernames": []
                }}))),
                _ => Ok(Some(no_match(provider))),
            })
            .expect("the second AMLL match should be used");
        assert_eq!(lyrics.source, "AMLL TTML DB");
        assert_eq!(lyrics.lines[0].text(), "Second match");
        assert!(
            cache.0.exists(),
            "usable lyrics are cached despite the failed first download"
        );
    }

    #[test]
    fn automatic_resolution_tries_next_amll_match_when_the_first_runs_past_the_track() {
        let cache = ResolutionCache::new();
        let lyrics = cache
            .resolve(&|| true, |url, provider| match provider {
                Provider::Amll if url.contains("/lyrics/search") => {
                    Ok(Some(serde_json::json!({"status": 200, "data": {"items": [
                        {"id": 1, "musicNames": ["Title"], "artistNames": ["Artist"]},
                        {"id": 2, "musicNames": ["Title"], "artistNames": ["Artist"]}
                    ]}})))
                }
                Provider::Amll if url.contains("id=1") => Ok(Some(serde_json::json!({"status": 200, "data": {
                    "lyrics": "<tt><body><p begin=\"1s\" end=\"500s\"><span begin=\"1s\" end=\"500s\">Wrong recording</span></p></body></tt>",
                    "authorUsernames": []
                }}))),
                Provider::Amll => Ok(Some(serde_json::json!({"status": 200, "data": {
                    "lyrics": "<tt><body><p begin=\"1s\" end=\"5s\"><span begin=\"1s\" end=\"5s\">Right recording</span></p></body></tt>",
                    "authorUsernames": []
                }}))),
                _ => Ok(Some(no_match(provider))),
            })
            .expect("the in-duration AMLL match should be used");
        assert_eq!(lyrics.lines[0].text(), "Right recording");
    }

    #[test]
    fn automatic_resolution_searches_lrclib_when_the_direct_recording_is_unusable() {
        let cache = ResolutionCache::new();
        let lyrics = cache
            .resolve(&|| true, |url, provider| match provider {
                Provider::Amll => Ok(Some(no_match(provider))),
                Provider::Lrclib if url.contains("/api/search") => Ok(Some(serde_json::json!([
                    {"id": 11, "trackName": "Title", "artistName": "Artist", "albumName": "Album",
                     "duration": 120.0, "syncedLyrics": null, "plainLyrics": "Plain only"},
                    {"id": 12, "trackName": "Title", "artistName": "Artist", "albumName": "Album",
                     "duration": 120.0, "syncedLyrics": "[00:01]From search\n[00:04]Second line"}
                ]))),
                // The direct lookup answers with the wrong duration, so it
                // cannot be used and the search fallback must take over.
                Provider::Lrclib => Ok(Some(serde_json::json!({"trackName": "Title", "artistName": "Artist", "duration": 999.0,
                    "syncedLyrics": "[00:01]Wrong duration"}))),
                _ => Ok(Some(no_match(provider))),
            })
            .expect("LRCLIB search should supply the lyrics");
        assert_eq!(lyrics.source, "LRCLIB");
        assert_eq!(lyrics.lines[0].text(), "From search");
    }

    #[test]
    fn retry_after_cooldown_remains_bounded_for_large_valid_headers() {
        let now = SystemTime::UNIX_EPOCH;
        for value in ["86400", "18446744073709551615"] {
            let deadline = retry_after_deadline(Some(value), now)
                .expect("a valid Retry-After must retain a finite cooldown");
            assert!(
                deadline > now && deadline <= now + Duration::from_secs(300),
                "Retry-After {value:?} must not disable a provider beyond five minutes"
            );
        }
    }

    #[test]
    fn retry_after_uses_safe_defaults_for_invalid_headers() {
        let now = SystemTime::UNIX_EPOCH;
        for value in [
            None,
            Some(""),
            Some("NaN"),
            Some("inf"),
            Some("-1"),
            Some("1.5"),
            Some("18446744073709551616"),
        ] {
            assert_eq!(
                retry_after_deadline(value, now),
                Some(now + Duration::from_secs(61)),
                "invalid Retry-After {value:?} should use the default cooldown"
            );
        }
        assert_eq!(
            retry_after_deadline(Some("0"), now),
            Some(now + Duration::from_secs(2))
        );
        assert_eq!(
            retry_after_deadline(Some("10"), now),
            Some(now + Duration::from_secs(11))
        );
    }

    #[test]
    fn length_prefixed_cache_keys_disambiguate_metadata_newlines() {
        assert_eq!(length_prefix("A\nB"), "3:A\nB");
        // ("A\nB", "C") and ("A", "B\nC") must not hash to the same key.
        let left = format!("{}\n{}", length_prefix("A\nB"), length_prefix("C"));
        let right = format!("{}\n{}", length_prefix("A"), length_prefix("B\nC"));
        assert_ne!(left, right);
    }

    #[test]
    fn synchronized_selection_rejects_plain_text_in_automatic_and_manual_paths() {
        let data = serde_json::json!({"plainLyrics": "No timestamps\nAnother line"});
        let plain = lrclib_lyrics(&data).unwrap();
        let mut best = None;
        choose_lyrics(&mut best, plain.clone());
        assert!(
            best.is_none(),
            "automatic selection requires synchronization"
        );
        let result = SearchResult {
            title: "Song".into(),
            artist: "Singer".into(),
            album: String::new(),
            duration: 120.0,
            source: "LRCLIB".into(),
            timing: "Text".into(),
            provider: Provider::Lrclib,
            id: 1,
            lyrics: Some(plain),
        };
        assert!(
            fetch(&result, || true)
                .unwrap_err()
                .contains("synchronized")
        );
        assert!(rank_results(vec![result], "Song", "Singer").is_empty());
    }

    #[test]
    fn synchronized_selection_prefers_words_then_lines_over_instrumental_status() {
        let line = parse_lrc("[00:01]A real timed line").unwrap();
        let words = parse_ttml(r#"<tt><body><p begin="1s" end="5s"><span begin="1s" end="2s">Real </span><span begin="2s" end="5s">words</span></p></body></tt>"#).unwrap();
        let instrumental = Lyrics {
            instrumental: true,
            ..Default::default()
        };
        let mut best = Some(instrumental.clone());
        choose_lyrics(&mut best, line.clone());
        assert_eq!(best.as_ref().unwrap().lines.len(), 1);
        choose_lyrics(&mut best, words);
        assert!(best.as_ref().unwrap().has_words());
        choose_lyrics(&mut best, line);
        choose_lyrics(&mut best, instrumental);
        assert!(best.as_ref().unwrap().has_words());
    }

    #[test]
    fn manual_search_keeps_versions_and_exposes_duration_without_auto_accepting_them() {
        let data = serde_json::json!({"code": 200, "result": {"songs": [
            {"id": 1432459359_u64, "name": "Blinding Lights", "duration": 200040,
             "artists": [{"name": "The Weeknd"}], "album": {"name": "After Hours"}},
            {"id": 2028721586_u64, "name": "Blinding Lights (Live)", "duration": 253365,
             "artists": [{"name": "The Weeknd"}], "album": {"name": "Live At SoFi Stadium"}},
            {"id": 3, "name": "Blinding Lights", "duration": 230000,
             "artists": [{"name": "The Weeknd"}], "album": {"name": "Alternate"}},
            {"id": 4, "name": "Blinding Lights", "duration": 200000,
             "artists": [{"name": "Other Singer"}], "album": {"name": "Cover"}}
        ]}});
        let results = search_results(Provider::Netease, &data).unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(results[0].duration, 200.04);
        assert_eq!(results[0].album, "After Hours");
        assert_eq!(results[0].source, "NetEase");
        assert_eq!(results[0].timing, "Unknown");
        assert!(automatic_match(
            &results[0],
            "Blinding Lights",
            "The Weeknd",
            200.0
        ));
        for result in &results[1..] {
            assert!(!automatic_match(
                result,
                "Blinding Lights",
                "The Weeknd",
                200.0
            ));
        }
    }

    #[test]
    fn netease_lyric_fixture_uses_lines_and_rejects_missing_lyric_placeholder() {
        let lyrics = provider_lyrics(Provider::Netease, &serde_json::json!({
            "code": 200, "lrc": {"version": 11, "lyric": "[00:13.937]Yeah\n[00:27.311]I've been tryna call\n[00:30.028]"},
            "lyricUser": {"nickname": "Contributor"}
        })).unwrap();
        assert_eq!(lyrics.source, "NetEase");
        assert_eq!(lyrics.credits, "Contributor");
        assert_eq!(lyrics.lines[0].start, 13.937);
        assert_eq!(lyrics.lines[1].text(), "I've been tryna call");
        assert!(!lyrics.has_words());
        assert!(
            provider_lyrics(
                Provider::Netease,
                &serde_json::json!({
                    "code": 200, "uncollected": true, "lrc": {"lyric": "[00:00.00]暂无歌词"}
                })
            )
            .is_none()
        );
    }

    #[test]
    fn manual_selection_fetches_selected_recording_and_cancels_before_network() {
        let results = search_results(
            Provider::Lrclib,
            &serde_json::json!([
                {"id": 7, "trackName": "Different Song (Live)", "artistName": "Another Artist",
                 "albumName": "Live", "duration": 240.0, "syncedLyrics": "[00:01]Selected\n[00:04]"}
            ]),
        )
        .unwrap();
        let lyrics = fetch(&results[0], || true).unwrap();
        assert_eq!(lyrics.lines[0].text(), "Selected");
        assert_eq!(results[0].timing, "Lines");
        assert!(fetch(&results[0], || false).unwrap_err().contains("cancel"));
        assert!(
            search("Title", "Artist", || false)
                .unwrap_err()
                .contains("cancel")
        );
    }

    #[test]
    fn bounded_json_rejects_large_and_cancelled_responses() {
        assert!(read_json(&b"{\"ok\":true}"[..], &|| true).is_ok());
        assert!(read_json(&vec![b' '; 2_000_001][..], &|| true).is_err());
        assert!(
            read_json(&b"{}"[..], &|| false)
                .unwrap_err()
                .contains("cancel")
        );
        let calls = std::cell::Cell::new(0);
        assert!(
            read_json(&vec![b' '; 20_000][..], &|| {
                calls.set(calls.get() + 1);
                calls.get() < 2
            })
            .unwrap_err()
            .contains("cancel")
        );
    }

    #[test]
    fn same_provider_requests_stay_serialized_through_response_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let peak = Arc::new(AtomicUsize::new(1));
        let server_peak = peak.clone();
        let (first_connected_tx, first_connected_rx) = std::sync::mpsc::channel();
        let (first_returned_tx, first_returned_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                read_request(&mut stream);
                if index == 0 {
                    first_connected_tx.send(()).unwrap();
                } else {
                    // A second connection is allowed only after the first
                    // request has returned, which also means its body was read.
                    // Measuring that event directly avoids scheduler-dependent
                    // races between the final body write and counter updates.
                    if first_returned_rx.try_recv().is_err() {
                        server_peak.store(2, Ordering::Release);
                    }
                }
                handlers.push(std::thread::spawn(move || {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
                        )
                        .unwrap();
                    stream.flush().unwrap();
                    std::thread::sleep(Duration::from_millis(150));
                    stream.write_all(b"{}").unwrap();
                }));
            }
            for handler in handlers {
                handler.join().unwrap();
            }
        });

        let client = client().unwrap();
        let url = format!("http://{address}/serialized");
        let first_client = client.clone();
        let first_url = url.clone();
        let first = std::thread::spawn(move || {
            let result = request(&first_client, &first_url, Provider::Amll, &|| true);
            first_returned_tx.send(()).unwrap();
            result
        });
        first_connected_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let second = std::thread::spawn(move || request(&client, &url, Provider::Amll, &|| true));
        let first_result = first.join().unwrap();
        let second_result = second.join().unwrap();
        server.join().unwrap();
        assert!(
            first_result.is_ok(),
            "first request failed: {first_result:?}"
        );
        assert!(
            second_result.is_ok(),
            "second request failed: {second_result:?}"
        );
        assert_eq!(
            peak.load(Ordering::Acquire),
            1,
            "a second request overlapped the first response body"
        );
    }

    #[test]
    fn queued_provider_request_checks_cancellation_before_sending() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let server_requests = requests.clone();
        let (first_connected_tx, first_connected_rx) = std::sync::mpsc::channel();
        let (release_first_tx, release_first_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            read_request(&mut first);
            server_requests.fetch_add(1, Ordering::AcqRel);
            first_connected_tx.send(()).unwrap();
            release_first_rx.recv().unwrap();
            json_response(&mut first);
            listener.set_nonblocking(true).unwrap();
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        server_requests.fetch_add(1, Ordering::AcqRel);
                        read_request(&mut stream);
                        json_response(&mut stream);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop_rx.try_recv().is_ok() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("local test server failed: {error}"),
                }
            }
        });

        let client = client().unwrap();
        let url = format!("http://{address}/cancelled");
        let first_client = client.clone();
        let first_url = url.clone();
        let first = std::thread::spawn(move || {
            request(&first_client, &first_url, Provider::Lrclib, &|| true)
        });
        first_connected_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let current = Arc::new(AtomicBool::new(true));
        let entered = Arc::new(AtomicBool::new(false));
        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let second_current = current.clone();
        let second_entered = entered.clone();
        let second = std::thread::spawn(move || {
            let current_check = || {
                let is_current = second_current.load(Ordering::Acquire);
                if is_current && !second_entered.swap(true, Ordering::AcqRel) {
                    queued_tx.send(()).unwrap();
                }
                is_current
            };
            request(&client, &url, Provider::Lrclib, &current_check)
        });
        queued_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        current.store(false, Ordering::Release);
        release_first_tx.send(()).unwrap();
        let first_result = first.join().unwrap();
        let second_result = second.join().unwrap();
        stop_tx.send(()).unwrap();
        server.join().unwrap();
        assert!(
            first_result.is_ok(),
            "first request failed: {first_result:?}"
        );
        assert!(
            second_result.unwrap_err().contains("cancel"),
            "the queued request was not cancelled"
        );
        assert_eq!(
            requests.load(Ordering::Acquire),
            1,
            "the cancelled queued request reached the server"
        );
    }

    #[test]
    fn manual_search_deduplicates_caps_and_ranks_exact_recordings() {
        let items: Vec<_> = (1..=40)
            .map(|id| {
                serde_json::json!({
                    "id": id, "trackName": if id == 40 { "Requested" } else { "Other" },
                    "artistName": "Singer", "duration": 100.0, "syncedLyrics": "[00:01]Text"
                })
            })
            .collect();
        let mut results = search_results(Provider::Lrclib, &Value::Array(items)).unwrap();
        results.push(results[0].clone());
        let results = rank_results(results, "Requested", "Singer");
        assert_eq!(results.len(), 24);
        assert_eq!(results[0].title, "Requested");
        assert_eq!(results[0].timing, "Lines");
        let ids: std::collections::HashSet<_> =
            results.iter().map(|r| (r.provider, r.id)).collect();
        assert_eq!(ids.len(), results.len());
    }

    #[test]
    fn search_distinguishes_empty_success_from_provider_failure() {
        assert!(
            search_results(
                Provider::Netease,
                &serde_json::json!({"code": 200, "result": {"songCount": 0}})
            )
            .unwrap()
            .is_empty()
        );
        assert!(search_results(Provider::Netease, &serde_json::json!({"code": 301})).is_err());
        assert!(search_results(Provider::Amll, &serde_json::json!({"status": 503})).is_err());
        assert!(
            search_results(
                Provider::Lrclib,
                &serde_json::json!({"error": "unavailable"})
            )
            .is_err()
        );
        assert!(
            finish_search(vec![], vec!["NetEase: unavailable".into()], 1)
                .unwrap()
                .results
                .is_empty()
        );
        assert!(
            finish_search(vec![], vec!["NetEase: unavailable".into()], 0)
                .unwrap_err()
                .contains("NetEase")
        );
    }

    #[test]
    fn partial_outages_are_preserved_with_empty_or_usable_results() {
        for results in [vec![], search_results(Provider::Lrclib, &serde_json::json!([{"id":1,"trackName":"Title","artistName":"Artist","duration":120.0,"plainLyrics":"Words"}])).unwrap()] {
            let count = results.len();
            let response = finish_search(results, vec!["NetEase: unavailable".into()], 1).unwrap();
            assert_eq!(response.results.len(), count);
            assert_eq!(response.warnings, vec!["NetEase: unavailable"]);
        }
    }

    #[test]
    fn amll_manual_search_preserves_locator_and_reports_unknown_timing() {
        let results = search_results(
            Provider::Amll,
            &serde_json::json!({
                "status": 200, "data": {"items": [{"id": 8269588720193923_u64,
                    "musicNames": ["Blinding Lights"], "artistNames": ["The Weeknd"],
                    "albumNames": ["Blinding Lights"], "authorUsernames": ["cybaka520"]}]}
            }),
        )
        .unwrap();
        assert_eq!(results[0].id, 8269588720193923);
        assert_eq!(results[0].title, "Blinding Lights");
        assert_eq!(results[0].artist, "The Weeknd");
        assert_eq!(results[0].duration, 0.0);
        assert_eq!(results[0].timing, "Unknown");
    }

    #[test]
    fn netease_text_fallback_and_instrumental_do_not_invent_word_timing() {
        let text = provider_lyrics(
            Provider::Netease,
            &serde_json::json!({
                "code": 200, "lrc": {"lyric": "First line\nSecond line"}
            }),
        )
        .unwrap();
        assert_eq!(timing(&text), "Text");
        assert!(!text.has_words());
        let instrumental = provider_lyrics(
            Provider::Netease,
            &serde_json::json!({
                "code": 200, "nolyric": true
            }),
        )
        .unwrap();
        assert!(instrumental.instrumental);
        let mut best = Some(text);
        choose_lyrics(&mut best, instrumental);
        assert!(best.unwrap().instrumental);
    }

    #[test]
    #[ignore = "Requires NetEase's public search and lyric endpoints; does not write cache"]
    fn netease_read_only_smoke() {
        let client = client().unwrap();
        let search_url = search_url(Provider::Netease, "Blinding Lights", "The Weeknd");
        let data = request(&client, &search_url, Provider::Netease, &|| true).unwrap();
        let results = search_results(Provider::Netease, &data).unwrap();
        let result = results
            .iter()
            .find(|r| {
                r.album == "After Hours"
                    && automatic_match(r, "Blinding Lights", "The Weeknd", 200.0)
            })
            .unwrap();
        let lyrics = fetch_with(&client, result, &|| true).unwrap();
        assert!(lyrics.lines.len() > 10);
        assert_eq!(lyrics.source, "NetEase");
        assert_eq!(timing(&lyrics), "Lines");
        println!(
            "{search_url}\nhttps://music.163.com/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1\n{}: {} by {}, {:.3} seconds, {} lines, timing {}",
            result.id,
            result.source,
            result.title,
            result.artist,
            result.duration,
            lyrics.lines.len(),
            timing(&lyrics)
        );
    }

    #[test]
    #[ignore = "Requires all public search endpoints; does not write cache"]
    fn manual_search_read_only_smoke() {
        let results = search("Blinding Lights", "The Weeknd", || true)
            .unwrap()
            .results;
        assert!(!results.is_empty());
        assert!(results.len() <= 24);
        for source in ["AMLL TTML DB", "LRCLIB", "NetEase"] {
            let found = results.iter().find(|r| r.source == source).expect(source);
            let lyrics = fetch(found, || true).unwrap();
            assert!(!lyrics.lines.is_empty());
            println!(
                "{}: {} search results; {} lyric lines; {}",
                source,
                results.iter().filter(|r| r.source == source).count(),
                lyrics.lines.len(),
                timing(&lyrics)
            );
        }
    }

    #[test]
    fn provider_checks_partial_word_timing_before_stopping_fallback() {
        let lyrics = parse_ttml("<tt><p begin='1' end='3'><span begin='1' end='2'>Hello </span><span begin='2' end='3'>world</span></p><p begin='5' end='6'>Next line</p></tt>").unwrap();
        assert!(needs_fallback(Some(&lyrics)));
    }

    #[test]
    fn provider_prefers_more_complete_word_timing() {
        let partial = parse_ttml("<tt><p begin='1' end='3'><span begin='1' end='2'>Hello </span><span begin='2' end='3'>world</span></p><p begin='5' end='6'>Next line</p></tt>").unwrap();
        let complete = parse_lyricsfile("lines:\n- text: Hello world\n  start_ms: 1000\n  end_ms: 3000\n  words: [{text: 'Hello ', start_ms: 1000}, {text: world, start_ms: 2000}]\n- text: Next line\n  start_ms: 5000\n  end_ms: 6000\n  words: [{text: 'Next ', start_ms: 5000}, {text: line, start_ms: 5500}]").unwrap();
        let mut best = Some(complete);
        choose_lyrics(&mut best, partial);
        let best = best.unwrap();
        assert!(best.lines.iter().all(LyricLine::has_word_sync));
        assert!(!needs_fallback(Some(&best)));
    }

    #[test]
    fn lrclib_uses_line_sync_when_lyricsfile_is_only_partially_valid() {
        let lyrics = lrclib_lyrics(&serde_json::json!({
            "lyricsfile": "lines:\n- text: First\n  start_ms: 1000\n  end_ms: 3000\n- text: Lost line\n  start_ms: 5000\n  end_ms: 0",
            "syncedLyrics": "[00:01.00]First\n[00:05.00]Lost line\n[00:07.00]",
            "plainLyrics": "First\nLost line"
        })).unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[1].text(), "Lost line");
        assert!(!lyrics.has_words());
    }

    #[test]
    fn lrclib_keeps_complete_lrc_when_partial_lyricsfile_has_real_word_timing() {
        let lyrics = lrclib_lyrics(&serde_json::json!({
            "lyricsfile": "lines:\n- text: Hello world\n  start_ms: 1000\n  end_ms: 4000\n  words: [{text: 'Hello ', start_ms: 1000, end_ms: 2000}, {text: world, start_ms: 2000, end_ms: 4000}]\n- text: Lost line\n  start_ms: 5000\n  end_ms: 0",
            "syncedLyrics": "[00:01.00]Hello world\n[00:05.00]Lost line\n[00:07.00]",
            "plainLyrics": "Hello world\nLost line"
        })).unwrap();
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text(), "Hello world");
        assert_eq!(lyrics.lines[1].text(), "Lost line");
        assert!(!lyrics.has_words());
    }

    #[test]
    fn provider_prefers_timed_lines_over_plain_text() {
        let mut best = lrclib_lyrics(&serde_json::json!({"plainLyrics": "First\nNext"}));
        choose_lyrics(
            &mut best,
            parse_lrc("[00:01.00]First\n[00:05.00]Next").unwrap(),
        );
        assert_eq!(best.unwrap().active(2.0), Some(0));
        assert!(lrclib_lyrics(&serde_json::json!({"plainLyrics": " \n "})).is_none());
    }

    #[test]
    fn recording_match_preserves_version_markers() {
        assert!(super::matches_recording(
            "Hello!", "A Singer", "hello", "A SINGER"
        ));
        assert!(!super::matches_recording(
            "Hello (Live)",
            "A Singer",
            "Hello",
            "A Singer"
        ));
        assert!(!super::matches_recording(
            "Hello",
            "A Singer",
            "Hello",
            "Other Singer"
        ));
    }

    #[test]
    fn recording_matching_normalizes_canonical_unicode_equivalence() {
        assert!(matches_recording(
            "Café",
            "Beyoncé",
            "Cafe\u{301}",
            "Beyonce\u{301}"
        ));
    }

    #[test]
    fn lrclib_uses_artist_query_only_when_title_is_empty() {
        assert_eq!(
            search_url(Provider::Lrclib, "", "A & B"),
            "https://lrclib.net/api/search?q=A+%26+B"
        );
        assert_eq!(
            search_url(Provider::Lrclib, "Song", "Artist"),
            "https://lrclib.net/api/search?track_name=Song&artist_name=Artist"
        );
    }

    #[test]
    #[ignore = "Requires LRCLIB's public artist search; does not write cache"]
    fn lrclib_artist_only_read_only_smoke() {
        let client = client().unwrap();
        let url = search_url(Provider::Lrclib, "", "The Weeknd");
        let data = request(&client, &url, Provider::Lrclib, &|| true).unwrap();
        let results = search_results(Provider::Lrclib, &data).unwrap();
        assert!(!results.is_empty());
        println!("{url}\n{} LRCLIB results", results.len());
    }
}

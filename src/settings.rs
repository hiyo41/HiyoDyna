use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use crate::animation::SpringTuning;
use crate::clock::ClockFormat;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockAnchor {
    Left,
    #[default]
    Center,
    Right,
}

struct SaveState {
    pending: Option<Settings>,
    worker_running: bool,
}

// Lock order: SAVE_LOCK, then SAVE_STATE. SAVE_LOCK serializes every disk
// write (debounced worker and exit flush) with its pending snapshot so an
// older in-flight save can never rename over a newer flushed one.
static SAVE_LOCK: Mutex<()> = Mutex::new(());
static SAVE_STATE: Mutex<SaveState> = Mutex::new(SaveState {
    pending: None,
    worker_running: false,
});

fn save_lock() -> std::sync::MutexGuard<'static, ()> {
    SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn save_state_lock() -> std::sync::MutexGuard<'static, SaveState> {
    SAVE_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn report_save_result(result: std::io::Result<()>) {
    if let Err(error) = result {
        crate::report::trouble(&format!("HiyoDyna could not save settings: {error}"));
    }
}

fn flush_pending() {
    let result = {
        let _guard = save_lock();
        save_state_lock()
            .pending
            .take()
            .map(|settings| settings.save())
    };
    if let Some(result) = result {
        report_save_result(result);
    }
}

fn run_save_worker() {
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let result = {
            let _save_guard = save_lock();
            let pending = {
                let mut state = save_state_lock();
                if let Some(settings) = state.pending.take() {
                    Some(settings)
                } else {
                    state.worker_running = false;
                    None
                }
            };
            match pending {
                Some(settings) => Some(settings.save()),
                None => return,
            }
        };
        if let Some(result) = result {
            report_save_result(result);
        }
    }
}

impl DockAnchor {
    fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MotionPreset {
    Slow,
    Normal,
    Fast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BouncePreset {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccentPreset {
    Ice,
    Amber,
    Mint,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateChannel {
    Build,
    Stable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LyricsMode {
    #[default]
    Auto,
    Lines,
    Words,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FrameRate {
    /// Pace frames with a refresh-derived timer (the legacy default).
    #[default]
    Display,
    /// A 1 ms timer; presentation still waits for vblank, so this is the
    /// most responsive mode when a frame runs long.
    Unlimited,
    /// At most this many frames per second.
    Fixed(u32),
}

impl FrameRate {
    /// Caps accepted from settings and the frame timer: below the supported
    /// panels' slowest useful rate and above any refresh it can pace.
    pub(crate) const MIN_FPS: u32 = 1;
    pub(crate) const MAX_FPS: u32 = 500;

    /// Quick choices offered by the Settings dropdown, newest panels first.
    pub(crate) const PRESETS: [u32; 9] = [360, 240, 165, 144, 120, 90, 75, 60, 30];

    pub(crate) fn as_str(self) -> String {
        match self {
            Self::Display => "display".to_owned(),
            Self::Unlimited => "unlimited".to_owned(),
            Self::Fixed(fps) => fps.to_string(),
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "display" => Some(Self::Display),
            "unlimited" => Some(Self::Unlimited),
            number => number
                .parse::<u32>()
                .ok()
                .filter(|fps| (Self::MIN_FPS..=Self::MAX_FPS).contains(fps))
                .map(Self::Fixed),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Settings {
    pub motion: MotionPreset,
    pub bounce: BouncePreset,
    pub shadow: bool,
    pub top_gap: f32,
    pub dock: DockAnchor,
    pub clock: ClockFormat,
    pub accent: AccentPreset,
    pub show_seconds: bool,
    pub frame_rate: FrameRate,
    pub update: UpdateChannel,
    pub lyrics: LyricsMode,
    pub lyric_offset_ms: i32,
    pub compact_lyrics: bool,
    pub language: crate::i18n::Language,
    pub shortcut: crate::hotkey::Shortcut,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            motion: MotionPreset::Slow,
            bounce: BouncePreset::High,
            shadow: false,
            top_gap: 0.0,
            dock: DockAnchor::Center,
            clock: ClockFormat::TwentyFourHour,
            accent: AccentPreset::Ice,
            show_seconds: true,
            frame_rate: FrameRate::Display,
            update: UpdateChannel::Stable,
            lyrics: LyricsMode::Auto,
            lyric_offset_ms: 0,
            compact_lyrics: true,
            language: crate::i18n::Language::English,
            shortcut: crate::hotkey::Shortcut::default(),
        }
    }
}

impl Settings {
    pub fn tuning(&self) -> SpringTuning {
        let (expand_response_seconds, collapse_response_seconds) = match self.motion {
            MotionPreset::Slow => (0.38, 0.42),
            MotionPreset::Normal => (0.30, 0.32),
            MotionPreset::Fast => (0.22, 0.24),
        };
        let (expand_damping, collapse_damping) = match self.bounce {
            BouncePreset::Low => (0.78, 0.85),
            BouncePreset::Medium => (0.62, 0.76),
            BouncePreset::High => (0.50, 0.64),
        };
        SpringTuning {
            expand_response_seconds,
            expand_damping,
            collapse_response_seconds,
            collapse_damping,
        }
    }

    pub fn shadow_opacity(&self) -> f32 {
        if self.shadow { 0.22 } else { 0.0 }
    }

    pub fn accent_bgra(&self) -> [u8; 3] {
        self.accent.bgra()
    }

    #[cfg(test)]
    pub fn parse(text: &str) -> Self {
        Self::parse_with_default(text, UpdateChannel::Build)
    }

    pub fn parse_with_default(text: &str, update: UpdateChannel) -> Self {
        let mut settings = Self {
            update,
            ..Self::default()
        };

        for line in text.trim_start_matches('\u{feff}').lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "motion" => {
                    if let Some(motion) = MotionPreset::parse(value) {
                        settings.motion = motion;
                    }
                }
                "bounce" => {
                    if let Some(bounce) = BouncePreset::parse(value) {
                        settings.bounce = bounce;
                    }
                }
                "shadow" => match value {
                    "soft" => settings.shadow = true,
                    "off" => settings.shadow = false,
                    _ => {}
                },
                "top_gap" => {
                    if let Some(gap) = parse_top_gap(value) {
                        settings.top_gap = gap;
                    }
                }
                "clock" => match value {
                    "24" => settings.clock = ClockFormat::TwentyFourHour,
                    "12" => settings.clock = ClockFormat::TwelveHour,
                    _ => {}
                },
                "dock" => match value {
                    "left" => settings.dock = DockAnchor::Left,
                    "center" => settings.dock = DockAnchor::Center,
                    "right" => settings.dock = DockAnchor::Right,
                    _ => {}
                },
                "accent" => {
                    if let Some(accent) = AccentPreset::parse(value) {
                        settings.accent = accent;
                    }
                }
                "seconds" => match value {
                    "on" => settings.show_seconds = true,
                    "off" => settings.show_seconds = false,
                    _ => {}
                },
                "unlimited_fps" => match value {
                    // Legacy boolean key: on was the 1 ms timer, off the
                    // refresh-derived one.
                    "on" => settings.frame_rate = FrameRate::Unlimited,
                    "off" => settings.frame_rate = FrameRate::Display,
                    _ => {}
                },
                "frame_rate" => {
                    if let Some(rate) = FrameRate::parse(value) {
                        settings.frame_rate = rate;
                    }
                }
                "update" => {
                    if let Some(update) = UpdateChannel::parse(value) {
                        settings.update = update;
                    }
                }
                "lyrics" => match value {
                    "lines" => settings.lyrics = LyricsMode::Lines,
                    "words" => settings.lyrics = LyricsMode::Words,
                    "auto" => settings.lyrics = LyricsMode::Auto,
                    _ => {}
                },
                "lyric_offset_ms" => {
                    if let Ok(offset) = value.parse::<i32>() {
                        settings.lyric_offset_ms = offset.clamp(-10_000, 10_000);
                    }
                }
                "compact_lyrics" => match value {
                    "on" => settings.compact_lyrics = true,
                    "off" => settings.compact_lyrics = false,
                    _ => {}
                },
                "language" => {
                    if let Some(language) = crate::i18n::Language::parse(value) {
                        settings.language = language;
                    }
                }
                "shortcut" => {
                    if let Some(shortcut) = crate::hotkey::Shortcut::parse(value) {
                        settings.shortcut = shortcut;
                    }
                }
                _ => {}
            }
        }

        settings
    }

    pub fn serialize(&self) -> String {
        format!(
            "motion={}\nbounce={}\nshadow={}\ntop_gap={}\ndock={}\nclock={}\naccent={}\nseconds={}\nframe_rate={}\nupdate={}\nlyrics={}\nlyric_offset_ms={}\ncompact_lyrics={}\nlanguage={}\nshortcut={}\n",
            self.motion.as_str(),
            self.bounce.as_str(),
            if self.shadow { "soft" } else { "off" },
            self.top_gap as i32,
            self.dock.as_str(),
            match self.clock {
                ClockFormat::TwentyFourHour => "24",
                ClockFormat::TwelveHour => "12",
            },
            self.accent.as_str(),
            if self.show_seconds { "on" } else { "off" },
            self.frame_rate.as_str(),
            self.update.as_str(),
            match self.lyrics {
                LyricsMode::Auto => "auto",
                LyricsMode::Lines => "lines",
                LyricsMode::Words => "words",
            },
            self.lyric_offset_ms,
            if self.compact_lyrics { "on" } else { "off" },
            self.language.as_str(),
            self.shortcut.serialize()
        )
    }

    pub fn load() -> Self {
        let default_update = default_update_channel();
        match config_path() {
            Some(path) => Self::load_from(&path, default_update),
            None => Self {
                update: default_update,
                ..Self::default()
            },
        }
    }

    fn load_from(path: &std::path::Path, default_update: UpdateChannel) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse_with_default(&text, default_update),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self {
                update: default_update,
                ..Self::default()
            },
            Err(error) => {
                // An unreadable or undecodable file is preserved: the next save
                // would otherwise replace the user's settings with defaults.
                crate::report::trouble(&format!(
                    "HiyoDyna could not read {}: {error}",
                    path.display()
                ));
                let backup = path.with_extension("ini.bak");
                if fs::rename(path, &backup).is_ok() {
                    crate::debug_log::warning!(
                        "settings",
                        "kept the previous settings in {}",
                        backup.display()
                    );
                }
                Self {
                    update: default_update,
                    ..Self::default()
                }
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = config_path() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "APPDATA is unavailable; cannot locate the settings file",
            ));
        };
        self.save_to(&path)
    }

    /// Schedules a coalesced save ~300 ms later on a worker thread so a
    /// settings click never blocks the UI thread on disk sync. Rapid toggles
    /// collapse into one write of the latest state. Call
    /// [`Settings::flush_pending_save`] before exit/restart so the last
    /// toggle is not lost.
    pub fn save_debounced(self) {
        let spawn = {
            let mut state = save_state_lock();
            state.pending = Some(self);
            if state.worker_running {
                false
            } else {
                state.worker_running = true;
                true
            }
        };
        if !spawn {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("settings-save".into())
            .spawn(run_save_worker);
        if spawned.is_err() {
            save_state_lock().worker_running = false;
            flush_pending();
        }
    }

    /// Writes any debounced save still pending (used on exit/restart).
    pub fn flush_pending_save() {
        flush_pending();
    }

    fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // Write through a uniquely-named temp file and rename, so a
        // concurrent load on the update thread can never read a
        // half-written settings file and concurrent saves cannot remove
        // each other's temp file mid-rename.
        use std::io::Write as _;
        static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let temp = path.with_extension(format!(
            "ini.tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        file.write_all(self.serialize().as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Err(error) = fs::rename(&temp, path) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        Ok(())
    }
}

impl MotionPreset {
    fn as_str(self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Normal => "normal",
            Self::Fast => "fast",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "slow" => Some(Self::Slow),
            "normal" => Some(Self::Normal),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }
}

impl BouncePreset {
    fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

impl UpdateChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Build",
            Self::Stable => "Stable",
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Stable => "stable",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "build" => Some(Self::Build),
            "stable" => Some(Self::Stable),
            _ => None,
        }
    }
}

fn default_update_channel_from(has_install_json: bool) -> UpdateChannel {
    if has_install_json {
        UpdateChannel::Build
    } else {
        UpdateChannel::Stable
    }
}

fn default_update_channel() -> UpdateChannel {
    let installed = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("install.json").exists()))
        .unwrap_or(false);
    default_update_channel_from(installed)
}

impl AccentPreset {
    pub fn bgra(self) -> [u8; 3] {
        match self {
            Self::Ice => crate::theme::ICE,
            Self::Amber => crate::theme::AMBER,
            Self::Mint => crate::theme::MINT,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Ice => "ice",
            Self::Amber => "amber",
            Self::Mint => "mint",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "ice" => Some(Self::Ice),
            "amber" => Some(Self::Amber),
            "mint" => Some(Self::Mint),
            _ => None,
        }
    }
}

fn parse_top_gap(value: &str) -> Option<f32> {
    match value {
        "0" => Some(0.0),
        "8" => Some(8.0),
        "16" => Some(16.0),
        _ => None,
    }
}

pub(crate) fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|base| !base.is_empty())
        .map(|base| PathBuf::from(base).join("HiyoDyna").join("settings.ini"))
}

#[cfg(test)]
mod tests {
    fn temp_dir(label: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hiyodyna-settings-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn settings_round_trip_through_a_file() {
        let path = temp_dir("round-trip").join("settings.ini");
        let settings = super::Settings::parse("compact_lyrics=off\nlanguage=vi\nshow_seconds=on\n");
        settings.save_to(&path).unwrap();
        let loaded = super::Settings::load_from(&path, super::UpdateChannel::Build);
        assert_eq!(loaded.serialize(), settings.serialize());
    }

    #[test]
    fn unreadable_settings_are_kept_as_a_backup() {
        let dir = temp_dir("backup");
        let path = dir.join("settings.ini");
        // UTF-16 LE is what Notepad's "Unicode" encoding writes.
        std::fs::write(&path, [0xFF, 0xFE, b'a', 0]).unwrap();
        let loaded = super::Settings::load_from(&path, super::UpdateChannel::Stable);
        assert_eq!(loaded.serialize(), super::Settings::default().serialize());
        assert!(!path.exists(), "the unreadable file must be moved aside");
        assert!(
            dir.join("settings.ini.bak").exists(),
            "the previous content must be preserved"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_ui_preferences_default_and_survive_serialization() {
        let defaults = super::Settings::default().serialize();
        assert!(defaults.lines().any(|line| line == "compact_lyrics=on"));
        assert!(defaults.lines().any(|line| line == "language=en"));
        assert!(defaults.lines().any(|line| line == "shortcut=3:68"));
        let changed = super::Settings::parse("compact_lyrics=off\nlanguage=vi\nshortcut=6:37\n");
        let saved = changed.serialize();
        for expected in ["compact_lyrics=off", "language=vi", "shortcut=6:37"] {
            assert!(saved.lines().any(|line| line == expected), "{expected}");
        }
        assert_eq!(super::Settings::parse(&saved), changed);
        assert_eq!(
            super::Settings::parse_with_default(
                "language=bad\nshortcut=0:68\ncompact_lyrics=bad",
                super::UpdateChannel::Stable,
            ),
            super::Settings::default()
        );
    }
    #[test]
    fn settings_accept_a_utf8_bom() {
        let settings = super::Settings::parse("\u{feff}unlimited_fps=on\nclock=12\n");
        assert_eq!(settings.frame_rate, super::FrameRate::Unlimited);
        assert_eq!(settings.clock, ClockFormat::TwelveHour);
    }

    #[test]
    fn frame_rate_round_trips_and_reads_the_legacy_boolean() {
        assert_eq!(
            super::Settings::default().frame_rate,
            super::FrameRate::Display
        );
        for rate in [
            super::FrameRate::Display,
            super::FrameRate::Unlimited,
            super::FrameRate::Fixed(30),
            super::FrameRate::Fixed(120),
            super::FrameRate::Fixed(97),
        ] {
            let settings = Settings {
                frame_rate: rate,
                ..Settings::default()
            };
            assert_eq!(Settings::parse(&settings.serialize()).frame_rate, rate);
            assert!(
                settings
                    .serialize()
                    .lines()
                    .any(|line| line == format!("frame_rate={}", rate.as_str()))
            );
        }
        // The old boolean key keeps its meaning: on was the 1 ms timer.
        assert_eq!(
            Settings::parse("unlimited_fps=on\n").frame_rate,
            super::FrameRate::Unlimited
        );
        assert_eq!(
            Settings::parse("unlimited_fps=off\n").frame_rate,
            super::FrameRate::Display
        );
        for invalid in [
            "frame_rate=abc",
            "frame_rate=0",
            "frame_rate=501",
            "frame_rate=-5",
        ] {
            assert_eq!(
                Settings::parse(invalid).frame_rate,
                super::FrameRate::Display,
                "{invalid}"
            );
        }
    }

    #[test]
    fn dock_values_round_trip_and_old_files_default_center() {
        for (value, anchor) in [
            ("left", super::DockAnchor::Left),
            ("center", super::DockAnchor::Center),
            ("right", super::DockAnchor::Right),
        ] {
            let settings = super::Settings::parse(&format!("dock={value}\n"));
            assert_eq!(settings.dock, anchor);
            assert!(settings.serialize().contains(&format!("dock={value}\n")));
        }
        assert!(
            super::Settings::parse("clock=12\n")
                .serialize()
                .contains("dock=center\n")
        );
        assert!(
            super::Settings::parse("dock=invalid\n")
                .serialize()
                .contains("dock=center\n")
        );
    }

    #[test]
    fn lyrics_preferences_clamp_offsets_and_preserve_old_defaults() {
        let s = super::Settings::parse("lyrics=words\nlyric_offset_ms=999999\n");
        assert_eq!(s.lyrics, super::LyricsMode::Words);
        assert_eq!(s.lyric_offset_ms, 10000);
        let old = super::Settings::parse("clock=12\n");
        assert_eq!(old.lyric_offset_ms, 0);
        assert_eq!(old.lyrics, super::LyricsMode::Auto);
        assert_eq!(super::Settings::parse(&s.serialize()), s);
    }
    use super::{AccentPreset, BouncePreset, MotionPreset, Settings, UpdateChannel};
    use crate::clock::ClockFormat;

    static APP_DATA_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct RestoreAppData(Option<std::ffi::OsString>);
    impl Drop for RestoreAppData {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => unsafe { std::env::set_var("APPDATA", value) },
                None => unsafe { std::env::remove_var("APPDATA") },
            }
        }
    }

    fn lock_app_data() -> std::sync::MutexGuard<'static, ()> {
        APP_DATA_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn empty_appdata_yields_no_config_path() {
        let _lock = lock_app_data();
        let _restore = RestoreAppData(std::env::var_os("APPDATA"));
        unsafe { std::env::set_var("APPDATA", "") };
        assert_eq!(super::config_path(), None);
    }

    #[test]
    fn concurrent_saves_do_not_collide_on_temp_name() {
        let dir = temp_dir("concurrent-saves");
        let path = dir.join("settings.ini");
        let settings = std::sync::Arc::new(super::Settings::default());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                let settings = settings.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        settings.save_to(&path).unwrap();
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let loaded = super::Settings::load_from(&path, super::UpdateChannel::Build);
        assert_eq!(loaded.serialize(), super::Settings::default().serialize());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_are_slow_high_flat_flush_and_24_hour() {
        let settings = Settings::default();

        assert_eq!(settings.motion, MotionPreset::Slow);
        assert_eq!(settings.bounce, BouncePreset::High);
        assert!(!settings.shadow);
        assert_eq!(settings.top_gap, 0.0);
        assert_eq!(settings.dock, super::DockAnchor::Center);
        assert_eq!(super::DockAnchor::default(), super::DockAnchor::Center);
        assert_eq!(settings.clock, ClockFormat::TwentyFourHour);
        assert_eq!(settings.update, UpdateChannel::Stable);
        assert_eq!(settings.language, crate::i18n::Language::English);
    }

    #[test]
    fn parses_saved_values() {
        let settings =
            Settings::parse("motion=fast\nbounce=high\nshadow=off\ntop_gap=8\nclock=12\n");

        assert_eq!(settings.motion, MotionPreset::Fast);
        assert_eq!(settings.bounce, BouncePreset::High);
        assert!(!settings.shadow);
        assert_eq!(settings.top_gap, 8.0);
        assert_eq!(settings.clock, ClockFormat::TwelveHour);
    }

    #[test]
    fn ignores_unknown_and_bad_values() {
        let settings = Settings::parse(
            "motion=turbo\nbounce=high\nshadow=maybe\ntop_gap=5\nclock=13\nnonsense\n",
        );

        assert_eq!(settings.motion, MotionPreset::Slow);
        assert_eq!(settings.bounce, BouncePreset::High);
        assert!(!settings.shadow);
        assert_eq!(settings.top_gap, 0.0);
        assert_eq!(settings.clock, ClockFormat::TwentyFourHour);
    }

    #[test]
    fn serializes_and_parses_round_trip() {
        let original = Settings {
            motion: MotionPreset::Fast,
            bounce: BouncePreset::High,
            shadow: false,
            top_gap: 16.0,
            dock: super::DockAnchor::Left,
            clock: ClockFormat::TwelveHour,
            accent: AccentPreset::Mint,
            show_seconds: false,
            update: UpdateChannel::Stable,
            lyrics: super::LyricsMode::Words,
            lyric_offset_ms: -250,
            ..Settings::default()
        };

        let parsed = Settings::parse(&original.serialize());

        assert_eq!(parsed, original);
    }

    #[test]
    fn old_settings_files_default_to_24_hour() {
        let settings = Settings::parse("motion=slow\nbounce=low\nshadow=soft\ntop_gap=0\n");

        assert_eq!(settings.clock, ClockFormat::TwentyFourHour);
    }

    #[test]
    fn motion_presets_map_to_spring_responses() {
        let slow = Settings {
            motion: MotionPreset::Slow,
            ..Settings::default()
        }
        .tuning();
        let normal = Settings {
            motion: MotionPreset::Normal,
            ..Settings::default()
        }
        .tuning();
        let fast = Settings {
            motion: MotionPreset::Fast,
            ..Settings::default()
        }
        .tuning();

        assert_eq!(slow.expand_response_seconds, 0.38);
        assert_eq!(slow.collapse_response_seconds, 0.42);
        assert_eq!(normal.expand_response_seconds, 0.30);
        assert_eq!(normal.collapse_response_seconds, 0.32);
        assert_eq!(fast.expand_response_seconds, 0.22);
        assert_eq!(fast.collapse_response_seconds, 0.24);
    }

    #[test]
    fn bounce_presets_map_to_damping() {
        let low = Settings {
            bounce: BouncePreset::Low,
            ..Settings::default()
        }
        .tuning();
        let medium = Settings {
            bounce: BouncePreset::Medium,
            ..Settings::default()
        }
        .tuning();
        let high = Settings {
            bounce: BouncePreset::High,
            ..Settings::default()
        }
        .tuning();

        assert_eq!(low.expand_damping, 0.78);
        assert_eq!(low.collapse_damping, 0.85);
        assert_eq!(medium.expand_damping, 0.62);
        assert_eq!(medium.collapse_damping, 0.76);
        assert_eq!(high.expand_damping, 0.50);
        assert_eq!(high.collapse_damping, 0.64);
    }

    #[test]
    fn shadow_toggle_controls_the_shadow() {
        assert_eq!(Settings::default().shadow_opacity(), 0.0);
        assert_eq!(
            Settings {
                shadow: true,
                ..Settings::default()
            }
            .shadow_opacity(),
            0.22
        );
    }

    #[test]
    fn defaults_include_ice_accent_and_visible_seconds() {
        let settings = Settings::default();
        assert_eq!(settings.accent, AccentPreset::Ice);
        assert!(settings.show_seconds);
    }

    #[test]
    fn parses_and_serializes_accent_and_seconds() {
        let parsed = Settings::parse("accent=mint\nseconds=off\n");
        assert_eq!(parsed.accent, AccentPreset::Mint);
        assert!(!parsed.show_seconds);
        assert!(parsed.serialize().contains("accent=mint"));
        assert!(parsed.serialize().contains("seconds=off"));
    }

    #[test]
    fn parses_and_serializes_update_channel() {
        let parsed = Settings::parse("update=stable\n");
        assert_eq!(parsed.update, UpdateChannel::Stable);
        assert!(parsed.serialize().contains("update=stable"));
    }

    #[test]
    fn old_settings_files_use_the_supplied_update_default() {
        let parsed = Settings::parse_with_default("motion=fast\n", UpdateChannel::Stable);
        assert_eq!(parsed.update, UpdateChannel::Stable);
        assert_eq!(
            Settings::parse("motion=fast\n").update,
            UpdateChannel::Build
        );
    }

    #[test]
    fn setup_installs_default_to_build_and_portable_copies_to_stable() {
        assert_eq!(
            super::default_update_channel_from(true),
            UpdateChannel::Build
        );
        assert_eq!(
            super::default_update_channel_from(false),
            UpdateChannel::Stable
        );
    }

    #[test]
    fn save_failures_are_reported_and_preserve_previous_settings() {
        use std::os::windows::fs::OpenOptionsExt;

        let _lock = lock_app_data();
        let root = std::env::temp_dir().join(format!("hiyodyna-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _restore = RestoreAppData(std::env::var_os("APPDATA"));

        let temp_app_data = root.join("temp-write");
        std::fs::create_dir_all(&temp_app_data).unwrap();
        // A regular file where the HiyoDyna directory belongs makes the
        // settings directory uncreatable, so the save must fail cleanly.
        std::fs::write(temp_app_data.join("HiyoDyna"), b"clock=12\n").unwrap();
        unsafe { std::env::set_var("APPDATA", &temp_app_data) };
        let temp_result = Settings::default().save();

        let rename_app_data = root.join("rename");
        let rename_settings = rename_app_data.join("HiyoDyna");
        std::fs::create_dir_all(&rename_settings).unwrap();
        let settings_path = rename_settings.join("settings.ini");
        std::fs::write(&settings_path, b"clock=12\n").unwrap();
        // Sharing reads but not deletion reliably blocks replacement on Windows.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&settings_path)
            .unwrap();
        unsafe { std::env::set_var("APPDATA", &rename_app_data) };
        let rename_result = Settings::default().save();

        assert!(
            temp_result.is_err() && rename_result.is_err(),
            "temp write: {temp_result:?}; rename: {rename_result:?}"
        );
        assert_eq!(
            std::fs::read(temp_app_data.join("HiyoDyna")).unwrap(),
            b"clock=12\n"
        );
        assert_eq!(std::fs::read(&settings_path).unwrap(), b"clock=12\n");
        assert!(!rename_settings.join("settings.ini.tmp").exists());
        drop(lock);
        drop(_restore);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn save_without_a_configuration_location_is_an_error() {
        let _lock = lock_app_data();
        let _restore = RestoreAppData(std::env::var_os("APPDATA"));
        unsafe { std::env::remove_var("APPDATA") };

        let error = Settings::default()
            .save()
            .expect_err("a missing configuration location must not report success");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(error.to_string().contains("APPDATA"), "{error}");
    }

    #[test]
    fn old_files_default_new_fields() {
        let parsed = Settings::parse("motion=fast\nbounce=high\nshadow=off\ntop_gap=8\nclock=12\n");
        assert_eq!(parsed.accent, AccentPreset::Ice);
        assert!(parsed.show_seconds);
    }

    #[test]
    fn accent_presets_map_to_bgra() {
        assert_eq!(AccentPreset::Ice.bgra(), crate::theme::ICE);
        assert_eq!(AccentPreset::Amber.bgra(), crate::theme::AMBER);
        assert_eq!(AccentPreset::Mint.bgra(), crate::theme::MINT);
    }
}

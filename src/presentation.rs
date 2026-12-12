use std::time::{Duration, Instant};

/// The two playback facts `Selection::update` decides on.
#[derive(Clone, Copy)]
pub(crate) struct PlaybackGate {
    pub playing: bool,
    pub lyric_ready: bool,
}

#[derive(Default)]
pub(crate) struct Selection {
    music: bool,
    manual: bool,
    inactive_since: Option<Instant>,
    source: String,
}

impl Selection {
    pub fn select(&mut self, music: bool, now: Instant) {
        self.music = music;
        self.manual = !music;
        self.inactive_since = Some(now);
    }

    pub fn music(&self) -> bool {
        self.music
    }

    pub fn update(&mut self, source: &str, now: Instant, gate: PlaybackGate) -> bool {
        let previous = self.music;
        if self.source != source {
            self.source = source.to_owned();
            self.inactive_since = None;
        }
        if !self.manual && gate.lyric_ready && gate.playing {
            // Timed lyrics make the media page the better default while
            // playing. Paused playback falls through to the timer below, so
            // ten seconds without playback returns to the clock (README).
            self.inactive_since = None;
            self.music = true;
        } else if gate.playing {
            self.inactive_since = None;
        } else if now.saturating_duration_since(*self.inactive_since.get_or_insert(now))
            >= Duration::from_secs(10)
        {
            self.music = false;
        }
        previous != self.music
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_waits_for_timed_lyrics_then_automatically_selects_music() {
        let now = Instant::now();
        let mut selection = Selection::default();
        assert!(!selection.music());
        assert!(!selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: false
            }
        ));
        assert!(selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true
            }
        ));
        assert!(selection.music());
    }

    #[test]
    fn manual_clock_survives_tracks_sources_and_resumed_playback() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.select(false, now);
        for (playing, source) in [(true, "Spotify"), (false, ""), (true, "Music")] {
            selection.update(
                source,
                now + Duration::from_secs(30),
                PlaybackGate {
                    playing,
                    lyric_ready: true,
                },
            );
            assert!(!selection.music());
        }
    }

    #[test]
    fn paused_timed_lyrics_return_to_clock_after_ten_seconds_without_playback() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: false,
                lyric_ready: true,
            },
        );
        assert!(!selection.update(
            "Spotify",
            now + Duration::from_secs(9),
            PlaybackGate {
                playing: false,
                lyric_ready: true
            }
        ));
        assert!(
            selection.music(),
            "still within the ten-second grace period"
        );
        assert!(selection.update(
            "Spotify",
            now + Duration::from_secs(10),
            PlaybackGate {
                playing: false,
                lyric_ready: true
            }
        ));
        assert!(
            !selection.music(),
            "ten seconds without playback returns to the clock"
        );
        assert!(!selection.update(
            "Spotify",
            now + Duration::from_secs(3600),
            PlaybackGate {
                playing: false,
                lyric_ready: true
            }
        ));
        assert!(
            !selection.music(),
            "the clock stays selected while playback is paused"
        );
    }

    #[test]
    fn resuming_before_timeout_cancels_it_and_disappearance_starts_a_new_timer() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: false,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now + Duration::from_millis(9900),
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now + Duration::from_secs(12),
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        assert!(selection.music());
        selection.update(
            "",
            now + Duration::from_secs(12),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        selection.update(
            "",
            now + Duration::from_secs(21),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(selection.music());
        selection.update(
            "",
            now + Duration::from_secs(22),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(!selection.music());
    }

    #[test]
    fn explicit_music_after_timeout_receives_a_new_grace_period() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.select(true, now);
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        selection.update(
            "Spotify",
            now + Duration::from_secs(10),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(!selection.music());
        selection.select(true, now + Duration::from_secs(15));
        selection.update(
            "Spotify",
            now + Duration::from_secs(24),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(selection.music());
        selection.update(
            "Spotify",
            now + Duration::from_secs(25),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(!selection.music());
        selection.update(
            "Spotify",
            now + Duration::from_secs(26),
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        assert!(selection.music());
    }

    #[test]
    fn automatic_music_can_resume_after_inactivity_without_setting_the_manual_latch() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: false,
                lyric_ready: true,
            },
        );
        assert!(
            selection.music(),
            "pausing alone keeps the page within the grace period"
        );
        assert!(selection.update(
            "Spotify",
            now + Duration::from_secs(10),
            PlaybackGate {
                playing: false,
                lyric_ready: false
            }
        ));
        assert!(!selection.music());
        assert!(!selection.update(
            "Spotify",
            now + Duration::from_secs(20),
            PlaybackGate {
                playing: false,
                lyric_ready: false
            }
        ));
        assert!(!selection.music());
        assert!(selection.update(
            "Spotify",
            now + Duration::from_secs(21),
            PlaybackGate {
                playing: true,
                lyric_ready: true
            }
        ));
        assert!(selection.music());
    }

    #[test]
    fn a_different_inactive_source_receives_its_own_grace_period() {
        let now = Instant::now();
        let mut selection = Selection::default();
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: true,
                lyric_ready: true,
            },
        );
        selection.update(
            "Spotify",
            now,
            PlaybackGate {
                playing: false,
                lyric_ready: true,
            },
        );
        selection.update(
            "Music",
            now + Duration::from_secs(9),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        selection.update(
            "Music",
            now + Duration::from_secs(18),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(selection.music());
        selection.update(
            "Music",
            now + Duration::from_secs(19),
            PlaybackGate {
                playing: false,
                lyric_ready: false,
            },
        );
        assert!(!selection.music());
    }
}

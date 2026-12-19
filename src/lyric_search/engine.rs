//! UI-independent lyric search engine: one provider search and one fetch at
//! a time, delivering results to whichever window drives it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::lyric_provider::{self, SearchResult};
use crate::lyrics::Lyrics;
use crate::media::WorkerHandle;

use super::{Selection, Track};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    key: String,
    generation: u64,
}

impl Target {
    fn from_track(track: &Track) -> Self {
        Self {
            key: track.key.clone(),
            generation: track.generation,
        }
    }
}

enum Completion<R, L> {
    Search(Result<Vec<R>, String>),
    Fetch(Result<L, String>),
    Warning(String),
}

struct Mailbox<R, L> {
    revision: AtomicU64,
    responses: Mutex<Vec<(u64, Completion<R, L>)>>,
}

struct Job<R, L> {
    revision: u64,
    mailbox: Arc<Mailbox<R, L>>,
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

impl<R, L> Job<R, L> {
    fn current(&self) -> bool {
        self.mailbox.revision.load(Ordering::Acquire) == self.revision
    }

    fn deliver(&self, response: Completion<R, L>) {
        // Poison recovery matches the update-state convention: a panicked
        // holder must not turn a recoverable worker panic into a UI-thread
        // panic on the next delivery.
        let mut responses = self
            .mailbox
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.current() {
            responses.push((self.revision, response));
        }
    }
}

enum Event<L> {
    Results(usize),
    Error(String),
    Selected(Target, L),
    Warning(String),
}

struct Session<R, L> {
    target: Target,
    mailbox: Arc<Mailbox<R, L>>,
    results: Vec<R>,
}

impl<R, L> Session<R, L> {
    fn new(target: Target) -> Self {
        Self {
            target,
            mailbox: Arc::new(Mailbox {
                revision: AtomicU64::new(1),
                responses: Mutex::new(Vec::new()),
            }),
            results: Vec::new(),
        }
    }

    /// A job pinned to the NEXT revision, reserved atomically at peek
    /// time: the returned job is born current, so the worker that the
    /// caller spawns right after can deliver. A failed spawn leaves the
    /// displayed results untouched; only the revision has advanced, which
    /// at worst drops one unpolled completion.
    fn peek_job(&self) -> Job<R, L> {
        Job {
            revision: self.mailbox.revision.fetch_add(1, Ordering::AcqRel) + 1,
            mailbox: self.mailbox.clone(),
        }
    }

    fn peek_select(&self, index: usize) -> Option<(R, Job<R, L>)>
    where
        R: Clone,
    {
        if self.target.key.is_empty() {
            return None;
        }
        let result = self.results.get(index)?.clone();
        Some((result, self.peek_job()))
    }

    fn replace(&mut self, target: Target) {
        self.close();
        self.target = target;
        self.results.clear();
    }

    fn close(&self) {
        self.mailbox.revision.fetch_add(1, Ordering::AcqRel);
        self.mailbox
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn poll(&mut self) -> Vec<Event<L>> {
        let responses = std::mem::take(
            &mut *self
                .mailbox
                .responses
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        let revision = self.mailbox.revision.load(Ordering::Acquire);
        responses
            .into_iter()
            .filter(|(job, _)| *job == revision)
            .map(|(_, response)| match response {
                Completion::Search(Ok(results)) => {
                    self.results = results;
                    Event::Results(self.results.len())
                }
                Completion::Search(Err(error)) | Completion::Fetch(Err(error)) => {
                    Event::Error(error)
                }
                Completion::Fetch(Ok(lyrics)) => Event::Selected(self.target.clone(), lyrics),
                Completion::Warning(warning) => Event::Warning(warning),
            })
            .collect()
    }
}

impl<R, L> Drop for Session<R, L> {
    fn drop(&mut self) {
        self.close();
    }
}

fn peek_search<R, L>(session: &Session<R, L>, worker: &mut WorkerHandle) -> Option<Job<R, L>> {
    // Reap first; when no replacement can start (worker busy), leave the
    // live revision and its results untouched. A successful peek reserves
    // the next revision for the job the caller spawns in the same borrow.
    if !worker.available() {
        return None;
    }
    Some(session.peek_job())
}

/// What a provider search request did.
pub(super) enum SearchOutcome {
    Started,
    Busy,
    Failed(String),
}

/// What a fetch request did.
pub(super) enum SelectOutcome {
    Started,
    Busy,
    /// No track is playing, so there is nothing to apply lyrics to.
    NoTrack,
    /// The selection could not be resolved (no results yet, worker busy).
    Unavailable,
}

/// Events the window reacts to.
pub(super) enum EngineEvent {
    Results(usize),
    Error(String),
    Warning(String),
    Selected(Selection),
}

pub(super) struct SearchEngine {
    session: Session<SearchResult, Arc<Lyrics>>,
    search_worker: WorkerHandle,
    fetch_worker: WorkerHandle,
    fetching: bool,
}

impl SearchEngine {
    pub(super) fn new(track: &Track) -> Self {
        Self {
            session: Session::new(Target::from_track(track)),
            search_worker: WorkerHandle::default(),
            fetch_worker: WorkerHandle::default(),
            fetching: false,
        }
    }

    pub(super) fn set_target(&mut self, track: &Track) {
        let target = Target::from_track(track);
        if self.session.target != target {
            self.session.replace(target);
            self.fetching = false;
        }
    }

    pub(super) fn has_track(&self) -> bool {
        !self.session.target.key.is_empty()
    }

    pub(super) fn results(&self) -> &[SearchResult] {
        &self.session.results
    }

    pub(super) fn search(&mut self, title: &str, artist: &str) -> SearchOutcome {
        let Some(job) = peek_search(&self.session, &mut self.search_worker) else {
            return SearchOutcome::Busy;
        };
        self.fetching = false;
        let title = title.to_owned();
        let artist = artist.to_owned();
        let outcome = self.search_worker.spawn("lyric-search", move || {
            let _span = crate::debug_log::span("lyric-search", "provider search");
            // A worker panic must not leave the window "Searching"
            // forever; an error completion still unlocks the UI.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                lyric_provider::search(&title, &artist, || job.current())
            }));
            match outcome {
                Ok(Ok(response)) => {
                    job.deliver(Completion::Search(Ok(response.results)));
                    if !response.warnings.is_empty() {
                        job.deliver(Completion::Warning(response.warnings.join("; ")));
                    }
                }
                Ok(Err(error)) => job.deliver(Completion::Search(Err(error))),
                Err(payload) => {
                    crate::report::trouble(&format!(
                        "lyric search worker panicked: {}",
                        panic_message(payload)
                    ));
                    job.deliver(Completion::Search(Err(
                        "The lyric search stopped unexpectedly. Please try again.".into(),
                    )));
                }
            }
        });
        match outcome {
            Ok(true) => SearchOutcome::Started,
            Ok(false) => SearchOutcome::Busy,
            Err(error) => SearchOutcome::Failed(error.to_string()),
        }
    }

    pub(super) fn select(&mut self, index: usize) -> SelectOutcome {
        if !self.has_track() {
            return SelectOutcome::NoTrack;
        }
        if self.fetching {
            return SelectOutcome::Busy;
        }
        let Some((result, job)) = self.session.peek_select(index) else {
            return SelectOutcome::Unavailable;
        };
        self.fetching = true;
        let outcome = self.fetch_worker.spawn("lyric-selection", move || {
            let _span = crate::debug_log::span("lyric-search", "provider fetch");
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                lyric_provider::fetch(&result, || job.current())
            }));
            let response = match outcome {
                Ok(response) => response,
                Err(payload) => {
                    crate::report::trouble(&format!(
                        "lyric fetch worker panicked: {}",
                        panic_message(payload)
                    ));
                    Err("The lyric fetch stopped unexpectedly. Please try again.".into())
                }
            }
            .map(Arc::new);
            job.deliver(Completion::Fetch(response));
        });
        match outcome {
            Ok(true) => SelectOutcome::Started,
            Ok(false) => {
                self.fetching = false;
                SelectOutcome::Busy
            }
            Err(error) => {
                self.fetching = false;
                crate::report::trouble(&format!("could not fetch lyrics: {error}"));
                SelectOutcome::Unavailable
            }
        }
    }

    pub(super) fn poll(&mut self) -> Vec<EngineEvent> {
        self.search_worker.reap();
        self.fetch_worker.reap();
        self.session
            .poll()
            .into_iter()
            .map(|event| match event {
                Event::Results(count) => EngineEvent::Results(count),
                Event::Error(error) => {
                    self.fetching = false;
                    EngineEvent::Error(error)
                }
                Event::Warning(warning) => EngineEvent::Warning(warning),
                Event::Selected(target, lyrics) => EngineEvent::Selected(Selection {
                    key: target.key,
                    generation: target.generation,
                    lyrics,
                }),
            })
            .collect()
    }
}

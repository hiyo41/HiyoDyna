use std::time::{Duration, Instant};
#[derive(Clone, Debug)]
pub(crate) struct Timeline {
    pub position: f64,
    pub duration: f64,
    pub playing: bool,
    pub rate: f64,
    pub sampled: Instant,
}

impl Timeline {
    pub fn position_at(&self, now: Instant) -> Option<f64> {
        if !self.duration.is_finite()
            || self.duration <= 0.0
            || !self.position.is_finite()
            || !self.rate.is_finite()
        {
            return None;
        }
        let elapsed = if self.playing {
            now.saturating_duration_since(self.sampled).as_secs_f64() * self.rate
        } else {
            0.0
        };
        Some((self.position + elapsed).clamp(0.0, self.duration))
    }
}

use crate::lyrics::Lyrics;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows_future::{AsyncStatus, IAsyncOperation};

/// Upper bound for one awaited WinRT async call. A misbehaving provider that
/// never completes must not pin the media pipeline forever; a timeout counts
/// as an ordinary failure so the worker keeps polling and the UI keeps running.
const METADATA_TIMEOUT: Duration = Duration::from_secs(10);
const TRANSPORT_TIMEOUT: Duration = Duration::from_secs(5);
const MANAGER_TIMEOUT: Duration = Duration::from_secs(15);
const ASYNC_POLL: Duration = Duration::from_millis(25);
const MANAGER_RETRY: Duration = Duration::from_millis(350);

type PendingWorkers = Arc<(Mutex<Vec<std::thread::JoinHandle<()>>>, Condvar)>;

struct WorkerReaper {
    pending: PendingWorkers,
}

static WORKER_REAPER: std::sync::OnceLock<WorkerReaper> = std::sync::OnceLock::new();
static REAPER_INIT: Mutex<()> = Mutex::new(());

fn worker_reaper() -> std::io::Result<&'static WorkerReaper> {
    // A failed reaper spawn must not be cached forever: that would fail
    // every later worker spawn for the process lifetime. Retry the init
    // on demand (serialized by REAPER_INIT) instead.
    if let Some(reaper) = WORKER_REAPER.get() {
        return Ok(reaper);
    }
    let _guard = REAPER_INIT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(reaper) = WORKER_REAPER.get() {
        return Ok(reaper);
    }
    let pending = PendingWorkers::default();
    let worker_pending = pending.clone();
    std::thread::Builder::new()
        .name("worker-reaper".into())
        .spawn(move || reap_workers(worker_pending))?;
    let _ = WORKER_REAPER.set(WorkerReaper { pending });
    match WORKER_REAPER.get() {
        Some(reaper) => Ok(reaper),
        None => Err(std::io::Error::other("worker reaper initialization raced")),
    }
}

impl WorkerReaper {
    fn retain(&self, worker: std::thread::JoinHandle<()>) {
        let (pending, wake) = &*self.pending;
        lock_recover(pending).push(worker);
        wake.notify_one();
    }
}

fn reap_workers(pending: PendingWorkers) {
    let (pending, wake) = &*pending;
    let mut retained = Vec::new();
    loop {
        {
            let mut queued = lock_recover(pending);
            if queued.is_empty() && retained.is_empty() {
                queued = wake
                    .wait(queued)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            } else if !retained.is_empty() {
                queued = wake
                    .wait_timeout(queued, Duration::from_millis(50))
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
            }
            retained.extend(queued.drain(..));
        }
        // Never wait for arbitrary worker code here: one stuck worker must not
        // prevent other retained handles from being joined as they finish.
        for worker in std::mem::take(&mut retained) {
            if worker.is_finished() {
                join_worker(worker);
            } else {
                retained.push(worker);
            }
        }
    }
}

/// Owns at most one worker. Completed threads are reaped before a replacement
/// starts; dropping an unfinished handle transfers it to the background reaper.
#[derive(Default)]
pub(crate) struct WorkerHandle {
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Test seam: when armed, the next `spawn` fails once with an injected
/// error so callers' failure paths can be exercised deterministically.
#[cfg(test)]
pub(crate) static SPAWN_FAILURE_ARMED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn join_worker(thread: std::thread::JoinHandle<()>) {
    if thread.join().is_err() {
        crate::report::trouble("a worker thread stopped on an error");
    }
}

impl WorkerHandle {
    pub(crate) fn spawn(
        &mut self,
        name: &str,
        work: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<bool> {
        #[cfg(test)]
        if SPAWN_FAILURE_ARMED.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other("injected spawn failure"));
        }
        worker_reaper()?;
        self.reap();
        if self.thread.is_some() {
            return Ok(false);
        }
        self.thread = Some(
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || {
                    let _gone = crate::report::OnPanic(|| {
                        crate::report::trouble("a worker thread stopped on an error");
                    });
                    work();
                })?,
        );
        Ok(true)
    }

    pub(crate) fn reap(&mut self) {
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
        {
            self.join();
        }
    }

    pub(crate) fn available(&mut self) -> bool {
        self.reap();
        self.thread.is_none()
    }

    pub(crate) fn unpark(&self) {
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    pub(crate) fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            join_worker(thread);
        }
    }

    fn retire(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        if thread.is_finished() {
            join_worker(thread);
            return;
        }
        match worker_reaper() {
            Ok(reaper) => reaper.retain(thread),
            Err(_) => {
                // Spawn gates on the reaper, so this is unreachable in
                // practice; Drop must never panic either way: detach.
                debug_assert!(false, "worker reaper starts before every owned worker");
                drop(thread);
            }
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Keeps apartment uninitialization outside the body that owns COM values, so
/// every value created by `run` is dropped before `uninitialize`.
fn run_in_apartment(
    initialize: impl FnOnce() -> bool,
    uninitialize: impl FnOnce(),
    run: impl FnOnce(),
) {
    struct Apartment<F: FnOnce()> {
        uninitialize: Option<F>,
    }
    impl<F: FnOnce()> Drop for Apartment<F> {
        fn drop(&mut self) {
            if let Some(uninitialize) = self.uninitialize.take() {
                uninitialize();
            }
        }
    }

    let _apartment = Apartment {
        uninitialize: initialize().then_some(uninitialize),
    };
    run();
}

fn acquire_manager<T, E>(
    stop: &AtomicBool,
    mut request: impl FnMut() -> Result<T, E>,
    mut backoff: impl FnMut(),
) -> Option<T> {
    while !stop.load(Ordering::Acquire) {
        if let Ok(manager) = request() {
            // Stop may have landed while request() was in flight; do not
            // hand out a manager to a caller that is already tearing down.
            return (!stop.load(Ordering::Acquire)).then_some(manager);
        }
        if stop.load(Ordering::Acquire) {
            break;
        }
        backoff();
    }
    None
}

enum TransportDispatch<T, E> {
    Completed(Result<T, E>),
    UncertainStart(E),
    TimedOut,
    Blocked,
    Stopped,
}

enum TransportWait<E> {
    Timeout,
    Failed(E),
}

struct PendingTransport<S, O> {
    session: S,
    // Starting the async operation can fail before there is an operation to
    // poll. That is still uncertain and needs terminal-free resynchronization.
    operation: Option<O>,
}

/// A timeout or start failure may still reach the player. Keep uncertainty per
/// session so an old or unreadable session cannot block unrelated sessions.
struct TransportGate<S, O> {
    pending: Vec<PendingTransport<S, O>>,
}

impl<S, O> Default for TransportGate<S, O> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
        }
    }
}

impl<S: PartialEq, O> TransportGate<S, O> {
    fn dispatch<T, E>(
        &mut self,
        session: S,
        stop: &AtomicBool,
        start: impl FnOnce() -> Result<O, E>,
        wait: impl FnOnce(&O) -> Result<T, TransportWait<E>>,
    ) -> TransportDispatch<T, E> {
        if stop.load(Ordering::Acquire) {
            return TransportDispatch::Stopped;
        }
        if self
            .pending
            .iter()
            .any(|pending| pending.session == session)
        {
            return TransportDispatch::Blocked;
        }
        let operation = match start() {
            Ok(operation) => operation,
            Err(error) => {
                self.pending.push(PendingTransport {
                    session,
                    operation: None,
                });
                return TransportDispatch::UncertainStart(error);
            }
        };
        match wait(&operation) {
            Ok(result) => TransportDispatch::Completed(Ok(result)),
            Err(TransportWait::Failed(error)) => TransportDispatch::Completed(Err(error)),
            Err(TransportWait::Timeout) => {
                self.pending.push(PendingTransport {
                    session,
                    operation: Some(operation),
                });
                TransportDispatch::TimedOut
            }
        }
    }

    fn remove_terminal_missing(
        &mut self,
        mut terminal: impl FnMut(&O) -> bool,
        mut exists: impl FnMut(&S) -> bool,
    ) -> Vec<S> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.pending.len() {
            let pending = &self.pending[index];
            let terminal = pending.operation.as_ref().is_none_or(&mut terminal);
            if terminal && !exists(&pending.session) {
                removed.push(self.pending.remove(index).session);
            } else {
                index += 1;
            }
        }
        removed
    }

    fn resynchronize(
        &mut self,
        mut terminal: impl FnMut(&O) -> bool,
        mut resynchronize: impl FnMut(&S) -> bool,
    ) -> Option<S> {
        let mut index = 0;
        while index < self.pending.len() {
            let pending = &self.pending[index];
            let terminal = pending.operation.as_ref().is_none_or(&mut terminal);
            if terminal && resynchronize(&pending.session) {
                return Some(self.pending.remove(index).session);
            }
            index += 1;
        }
        None
    }
}

/// Like [`IAsyncOperation::join`] but with a deadline. Polls `stop`
/// between status checks so shutdown cancels promptly instead of chaining
/// full timeouts; a stopped wait returns `ERROR_OPERATION_ABORTED` (1223),
/// distinct from the deadline's `ERROR_TIMEOUT` (1460).
fn wait<T: windows_core::RuntimeType>(
    operation: &IAsyncOperation<T>,
    timeout: Duration,
    stop: &AtomicBool,
) -> windows_core::Result<T> {
    let deadline = std::time::Instant::now().checked_add(timeout);
    loop {
        if stop.load(Ordering::Acquire) {
            let _ = operation.Cancel();
            return Err(windows_core::WIN32_ERROR(1223).into());
        }
        match operation.Status() {
            Ok(AsyncStatus::Completed) => return operation.GetResults(),
            Ok(AsyncStatus::Error | AsyncStatus::Canceled) => {
                // ErrorCode() itself can fail; fall back to that error, and
                // never to S_OK inside an Err value.
                let code = operation.ErrorCode().unwrap_or_else(|error| error.code());
                let code = if code.0 == 0 {
                    // E_FAIL (0x80004005) without depending on the constant's export.
                    windows_core::HRESULT(0x8000_4005u32 as i32)
                } else {
                    code
                };
                crate::report::trouble(&format!(
                    "media async operation failed (HRESULT {:#010x})",
                    code.0 as u32
                ));
                return Err(windows_core::Error::from_hresult(code));
            }
            // Started and any future status value: keep waiting until the deadline.
            Ok(_) => {}
            Err(error) => return Err(error),
        }
        if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
            let _ = operation.Cancel();
            // ERROR_TIMEOUT (1460) reads clearly in the auto-update-style logs.
            return Err(windows_core::WIN32_ERROR(1460).into());
        }
        std::thread::sleep(ASYNC_POLL);
    }
}

type WinTransportGate = TransportGate<Session, IAsyncOperation<bool>>;

fn dispatch_transport(
    gate: &mut WinTransportGate,
    session: &Session,
    stop: &AtomicBool,
    start: impl FnOnce() -> windows::core::Result<IAsyncOperation<bool>>,
) -> TransportDispatch<bool, windows::core::Error> {
    gate.dispatch(session.clone(), stop, start, |operation| {
        wait(operation, TRANSPORT_TIMEOUT, stop).map_err(|error| {
            let timeout: windows::core::Error = windows_core::WIN32_ERROR(1460).into();
            if error.code() == timeout.code() {
                TransportWait::Timeout
            } else {
                TransportWait::Failed(error)
            }
        })
    })
}

fn transport_terminal(operation: &IAsyncOperation<bool>) -> bool {
    // A Status() error means the operation is provably not normally
    // completable; treating it as non-terminal would leak the pending
    // entry (and its COM references) until worker exit.
    match operation.Status() {
        Ok(AsyncStatus::Started) => false,
        Ok(AsyncStatus::Completed | AsyncStatus::Error | AsyncStatus::Canceled) => true,
        Ok(_) => false,
        Err(_) => true,
    }
}

#[derive(Clone, Debug)]
pub(crate) enum MediaCommand {
    Toggle,
    Previous,
    Next,
    Seek(f64),
    Source(String),
    RefreshLyrics,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MediaSnapshot {
    pub generation: u64,
    pub key: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source: String,
    pub sources: Vec<String>,
    pub timeline: Option<Timeline>,
    pub playing: bool,
    pub can_toggle: bool,
    pub can_previous: bool,
    pub can_next: bool,
    pub can_seek: bool,
    pub artwork: Option<Arc<image::RgbaImage>>,
    pub lyrics: Option<Arc<Lyrics>>,
    pub manual_lyrics: bool,
    pub loading: bool,
    pub unavailable: bool,
}

fn apply_lyrics(snapshot: &mut MediaSnapshot, generation: u64, lyrics: Option<Arc<Lyrics>>) {
    if snapshot.generation == generation && !snapshot.manual_lyrics {
        snapshot.lyrics = lyrics.filter(|lyrics| lyrics.is_synchronized() || lyrics.instrumental);
        snapshot.loading = false;
    }
}

#[cfg(test)]
fn load_artwork(
    output: &Mutex<MediaSnapshot>,
    generation: u64,
    stop: &AtomicBool,
    load: impl FnOnce() -> Option<Arc<image::RgbaImage>>,
) {
    if stop.load(Ordering::Acquire) || lock_recover(output).generation != generation {
        return;
    }
    let image = load();
    // A manual lyric choice cancels automatic lyrics, but the cover still belongs to this track.
    let mut s = lock_recover(output);
    if s.generation == generation && !stop.load(Ordering::Acquire) {
        s.artwork = image;
    }
}

fn publish_snapshot(output: &mut MediaSnapshot, mut next: MediaSnapshot, changed: bool) {
    if !changed && output.key == next.key {
        next.generation = output.generation;
        next.artwork = output.artwork.clone();
    }
    if output.key == next.key && output.generation == next.generation {
        if next.artwork.is_none() {
            next.artwork = output.artwork.clone();
        }
        next.lyrics = output.lyrics.clone();
        next.manual_lyrics = output.manual_lyrics;
        next.loading = output.loading;
    }
    *output = next;
}

fn publish_media_snapshot(
    output: &mut MediaSnapshot,
    mut next: MediaSnapshot,
    changed: bool,
    requested_duration: &mut f64,
) -> Option<LyricRequest> {
    if changed {
        next.loading = true;
    }
    publish_snapshot(output, next, changed);
    let duration = output
        .timeline
        .as_ref()
        .map_or(0.0, |timeline| timeline.duration);
    // Retry a completed duration-free miss once bounds become usable. Waiting
    // for completion also handles bounds arriving during the original lookup.
    if !changed
        && (output.loading
            || output.lyrics.is_some()
            || output.manual_lyrics
            || *requested_duration > 0.0
            || duration <= 0.0)
    {
        return None;
    }
    *requested_duration = duration;
    output.loading = true;
    Some((
        output.generation,
        output.title.clone(),
        output.artist.clone(),
        output.album.clone(),
        duration,
        None,
    ))
}

pub(crate) struct MediaWorker {
    commands: Arc<Mutex<CommandQueue>>,
    state: Arc<Mutex<MediaSnapshot>>,
    stop: Arc<AtomicBool>,
    thread: WorkerHandle,
}

pub(crate) struct MediaShutdown {
    // None when the joiner spawn failed and the worker was handed to the
    // background reaper instead (see MediaWorker::shutdown).
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MediaShutdown {
    pub(crate) fn join(mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct QueuedCommand {
    command: MediaCommand,
    target: Option<(String, String, u64)>,
}
impl QueuedCommand {
    fn matches(&self, current: &MediaSnapshot, generation: u64) -> bool {
        self.target.as_ref().is_some_and(|(source, key, expected)| {
            *source == current.source && *key == current.key && *expected == generation
        })
    }
    fn matches_track(&self, current: &MediaSnapshot) -> bool {
        self.target
            .as_ref()
            .is_some_and(|(source, key, _)| *source == current.source && *key == current.key)
    }
}

#[derive(Default)]
struct CommandQueue {
    commands: VecDeque<QueuedCommand>,
    seek: Option<QueuedCommand>,
}
impl CommandQueue {
    fn push(&mut self, command: MediaCommand, snapshot: &MediaSnapshot) {
        let target = (!matches!(
            command,
            MediaCommand::Source(_) | MediaCommand::RefreshLyrics
        ))
        .then(|| {
            (
                snapshot.source.clone(),
                snapshot.key.clone(),
                snapshot.generation,
            )
        });
        let queued = QueuedCommand { command, target };
        if matches!(queued.command, MediaCommand::Seek(_)) {
            self.seek = Some(queued);
        } else if self.commands.len() < 16 {
            self.commands.push_back(queued);
        }
    }
    fn take(&mut self) -> VecDeque<QueuedCommand> {
        // Keep the seek replaceable while the worker reads session metadata.
        std::mem::take(&mut self.commands)
    }
    fn take_seek(&mut self) -> Option<QueuedCommand> {
        if self.commands.iter().any(|queued| {
            matches!(
                queued.command,
                MediaCommand::Source(_)
                    | MediaCommand::Previous
                    | MediaCommand::Next
                    | MediaCommand::RefreshLyrics
            )
        }) {
            return None;
        }
        self.seek.take()
    }
}

type LyricRequest = (u64, String, String, String, f64, Option<Session>);
static POISON_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Locks `mutex`, recovering the contents if a previous holder panicked.
/// Decided policy (2026-12-11): recover + log once, in every media lock.
fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            if !POISON_LOGGED.swap(true, Ordering::SeqCst) {
                crate::report::trouble("media lock poisoned; recovered its contents");
            }
            poisoned.into_inner()
        }
    }
}

enum TakeOutcome {
    Request(LyricRequest),
    TimedOut,
    Stopped,
}

/// How long a failed automatic lyric lookup waits before trying the same
/// track again: 30 s, doubling, capped at ten minutes. A newer track, a
/// manual choice, or shutdown abandons the retry (see run_lyric_worker).
fn lyric_retry_delay(failures: u32) -> Duration {
    Duration::from_secs(30)
        .saturating_mul(1_u32 << failures.min(8))
        .min(Duration::from_secs(600))
}

/// Players often publish the thumbnail a moment after the title, so a
/// missing cover is retried a few times before the track is left bare.
const ARTWORK_MAX_RETRIES: u32 = 2;
const ARTWORK_RETRY_DELAY: Duration = Duration::from_millis(700);

/// A failed lookup waiting to be retried for the track that is still current.
struct PendingRetry {
    generation: u64,
    title: String,
    artist: String,
    album: String,
    duration: f64,
    failures: u32,
    due: Instant,
}

struct LyricMailbox {
    stop: Arc<AtomicBool>,
    request: Mutex<Option<LyricRequest>>,
    wake: Condvar,
}
impl LyricMailbox {
    fn new(stop: Arc<AtomicBool>) -> Self {
        Self {
            stop,
            request: Mutex::new(None),
            wake: Condvar::new(),
        }
    }

    fn replace(&self, request: LyricRequest) {
        if self.stop.load(Ordering::Acquire) {
            return;
        }
        let mut slot = lock_recover(&self.request);
        *slot = Some(request);
        drop(slot);
        self.wake.notify_one();
    }

    #[cfg(test)]
    fn take(&self) -> Option<LyricRequest> {
        match self.take_until(None) {
            TakeOutcome::Request(request) => Some(request),
            TakeOutcome::TimedOut | TakeOutcome::Stopped => None,
        }
    }

    /// Waits for a request until `deadline` (forever when `None`), so the
    /// lyric worker can wake to retry a failed lookup without losing a
    /// newer request or the stop signal.
    fn take_until(&self, deadline: Option<Instant>) -> TakeOutcome {
        let mut slot = lock_recover(&self.request);
        loop {
            if self.stop.load(Ordering::Acquire) {
                return TakeOutcome::Stopped;
            }
            if let Some(request) = slot.take() {
                return TakeOutcome::Request(request);
            }
            match deadline {
                None => {
                    slot = self
                        .wake
                        .wait(slot)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(due) => {
                    let now = Instant::now();
                    if now >= due {
                        return TakeOutcome::TimedOut;
                    }
                    slot = self
                        .wake
                        .wait_timeout(slot, due - now)
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .0;
                }
            }
        }
    }

    fn close(&self) {
        // The stop predicate must change under the associated mutex:
        // storing without the lock can lose the notify entirely between
        // take()'s predicate check and its wait-enqueue, hanging the
        // lyric thread (and the join in LyricWorker::drop) forever.
        {
            let _slot = lock_recover(&self.request);
            self.stop.store(true, Ordering::Release);
        }
        self.wake.notify_all();
    }
}

struct LyricWorker {
    requests: Arc<LyricMailbox>,
    worker: WorkerHandle,
}

impl LyricWorker {
    fn new(
        stop: Arc<AtomicBool>,
        run: impl FnOnce(Arc<LyricMailbox>) + Send + 'static,
    ) -> std::io::Result<Self> {
        let requests = Arc::new(LyricMailbox::new(stop));
        let worker_requests = requests.clone();
        let mut worker = WorkerHandle::default();
        worker.spawn("media-lyrics", move || run(worker_requests))?;
        Ok(Self { requests, worker })
    }
}

impl Drop for LyricWorker {
    fn drop(&mut self) {
        self.requests.close();
        self.worker.unpark();
        self.worker.join();
        // A request left in the mailbox can contain an SMTC session. Drop it
        // while the owning media worker's apartment is still initialized.
        {
            let mut request = lock_recover(&self.requests.request);
            request.take();
        }
    }
}

impl MediaWorker {
    /// Worker with no thread: commands queue and are never consumed;
    /// snapshots stay at the default.
    fn inert() -> Self {
        Self {
            commands: Arc::new(Mutex::new(CommandQueue::default())),
            state: Arc::new(Mutex::new(MediaSnapshot::default())),
            stop: Arc::new(AtomicBool::new(false)),
            thread: WorkerHandle::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_worker() -> Self {
        Self::inert()
    }
    #[cfg(test)]
    pub(crate) fn take_test_seek(&self) -> Option<f64> {
        match lock_recover(&self.commands).seek.take()?.command {
            MediaCommand::Seek(seconds) => Some(seconds),
            _ => None,
        }
    }
    #[cfg(test)]
    pub(crate) fn set_test_snapshot(&self, snapshot: MediaSnapshot) {
        *lock_recover(&self.state) = snapshot;
    }
    fn spawn_worker(
        run: impl FnOnce(Arc<Mutex<CommandQueue>>, Arc<Mutex<MediaSnapshot>>, Arc<AtomicBool>)
        + Send
        + 'static,
    ) -> std::io::Result<Self> {
        let commands = Arc::new(Mutex::new(CommandQueue::default()));
        let state = Arc::new(Mutex::new(MediaSnapshot::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let output = state.clone();
        let stopped = stop.clone();
        let input = commands.clone();
        let mut thread = WorkerHandle::default();
        thread.spawn("media", move || run(input, output, stopped))?;
        Ok(Self {
            commands,
            state,
            stop,
            thread,
        })
    }

    #[cfg(test)]
    fn spawn_with(run: impl FnOnce(Arc<AtomicBool>) + Send + 'static) -> Self {
        Self::spawn_worker(move |_, _, stop| run(stop)).unwrap_or_else(|_| Self::inert())
    }

    /// Starts coordinated teardown without joining on the caller. The returned
    /// completion owns a dedicated thread that joins the media worker.
    pub(crate) fn shutdown(&mut self) -> MediaShutdown {
        self.stop.store(true, Ordering::Release);
        self.thread.unpark();
        let thread = std::mem::take(&mut self.thread);
        // The joiner receives the worker handle over the channel, so a
        // spawn failure cannot drop (detach) it with the closure: the
        // fallback hands it to the background reaper instead.
        let (sender, receiver) = std::sync::mpsc::channel::<WorkerHandle>();
        let joiner = std::thread::Builder::new()
            .name("media-shutdown".into())
            .spawn(move || {
                if let Ok(mut worker) = receiver.recv() {
                    // WorkerHandle::join takes &mut self.thread; join via a
                    // local re-wrap to reuse the reap-on-finish path.
                    let _ = worker.thread.take().map(|handle| handle.join());
                }
            });
        let thread = match joiner {
            Ok(joiner) => {
                let _ = sender.send(thread);
                Some(joiner)
            }
            Err(error) => {
                crate::report::trouble(&format!("media shutdown joiner could not start: {error}"));
                let mut worker = thread;
                if let Some(handle) = worker.thread.take() {
                    match worker_reaper() {
                        Ok(reaper) => reaper.retain(handle),
                        Err(reaper_error) => {
                            crate::report::trouble(&format!(
                                "worker reaper unavailable ({reaper_error}); media worker detached"
                            ));
                            drop(handle);
                        }
                    }
                }
                None
            }
        };
        MediaShutdown { thread }
    }

    pub fn start() -> Self {
        // A transient spawn failure at startup (resource pressure) must
        // not inert the worker for the whole process: retry a few times
        // with a short pause, then degrade as before.
        let mut attempt = 0_u32;
        loop {
            match Self::spawn_worker(worker) {
                Ok(worker) => return worker,
                Err(error) => {
                    crate::report::trouble(&format!("media worker could not start: {error}"));
                    attempt += 1;
                    if attempt >= 3 {
                        return Self::inert();
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        }
    }
    pub fn command(&self, command: MediaCommand, snapshot: &MediaSnapshot) {
        lock_recover(&self.commands).push(command, snapshot);
        self.thread.unpark();
    }
    pub fn snapshot(&self) -> MediaSnapshot {
        // Poison recovery keeps the last published state visible instead of
        // flashing the UI empty after a (recovered) worker panic; the worker
        // itself republishes on its next pass.
        lock_recover(&self.state).clone()
    }
    pub fn use_lyrics(&self, key: &str, generation: u64, lyrics: Arc<Lyrics>) -> bool {
        let mut state = lock_recover(&self.state);
        if state.key != key
            || state.generation != generation
            || (!lyrics.is_synchronized() && !lyrics.instrumental)
        {
            return false;
        }
        state.lyrics = Some(lyrics);
        state.manual_lyrics = true;
        state.loading = false;
        true
    }
}
impl Drop for MediaWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.unpark();
        // The owned handle moves to the background reaper as this value drops;
        // the media thread still joins its lyric worker before leaving COM.
    }
}

fn artwork(session: &Session, stop: &AtomicBool) -> Option<Arc<image::RgbaImage>> {
    use windows::Storage::Streams::{DataReader, InputStreamOptions};
    let properties = {
        let operation = session.TryGetMediaPropertiesAsync().ok()?;
        wait(&operation, METADATA_TIMEOUT, stop).ok()?
    };
    let stream = {
        let operation = properties.Thumbnail().ok()?.OpenReadAsync().ok()?;
        wait(&operation, METADATA_TIMEOUT, stop).ok()?
    };
    let length = stream.Size().ok()?;
    if length == 0 || length > 4_000_000 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
    reader
        .SetInputStreamOptions(InputStreamOptions::None)
        .ok()?;
    let loaded = {
        let operation = reader.LoadAsync(length as u32).ok()?;
        wait(&operation, METADATA_TIMEOUT, stop).ok()?
    };
    let mut bytes = vec![0; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let decoder = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64_000_000);
    let mut decoder = decoder;
    decoder.limits(limits);
    let image = decoder
        .decode()
        .ok()?
        .resize_to_fill(160, 160, image::imageops::FilterType::Triangle)
        .into_rgba8();
    Some(Arc::new(image))
}

/// Length-prefixed track identity (same shape as the lyric cache key):
/// metadata containing newlines cannot alias two distinct tracks.
fn track_key(source: &str, title: &str, artist: &str, album: &str) -> String {
    fn field(value: &str) -> String {
        format!("{}:{value}", value.chars().count())
    }
    format!(
        "{}\n{}\n{}\n{}",
        field(source),
        field(title),
        field(artist),
        field(album)
    )
}

fn read_session(
    session: &Session,
    sources: Vec<String>,
    stop: &AtomicBool,
) -> windows::core::Result<MediaSnapshot> {
    let p = session
        .TryGetMediaPropertiesAsync()
        .and_then(|op| wait(&op, METADATA_TIMEOUT, stop))?;
    let source = session.SourceAppUserModelId()?.to_string_lossy();
    let title = p.Title()?.to_string_lossy();
    let artist = p.Artist()?.to_string_lossy();
    let album = p.AlbumTitle()?.to_string_lossy();
    let mut snapshot = MediaSnapshot {
        key: track_key(&source, &title, &artist, &album),
        title,
        artist,
        album,
        source,
        sources,
        ..Default::default()
    };
    refresh_playback(session, &mut snapshot)?;
    Ok(snapshot)
}

fn preferred_source_id(
    sources: &[String],
    current: Option<&str>,
    selected: Option<&str>,
) -> Option<String> {
    let matching = |source: &String, id: &str| source.eq_ignore_ascii_case(id);
    selected
        .and_then(|id| sources.iter().find(|source| matching(source, id)))
        .or_else(|| {
            sources
                .iter()
                .find(|source| source.to_ascii_lowercase().contains("spotify"))
        })
        .or_else(|| current.and_then(|id| sources.iter().find(|source| matching(source, id))))
        .cloned()
}

#[derive(Default)]
struct TrackCache {
    revision: Option<u64>,
    snapshot: MediaSnapshot,
}
impl TrackCache {
    fn read(
        &mut self,
        revision: &AtomicU64,
        read: impl FnOnce() -> windows::core::Result<MediaSnapshot>,
    ) -> windows::core::Result<Option<MediaSnapshot>> {
        let before = revision.load(Ordering::Acquire);
        if self.revision != Some(before) {
            let snapshot = read()?;
            // A track may change while TryGetMediaPropertiesAsync is pending.
            if revision.load(Ordering::Acquire) != before {
                self.revision = None;
                return Ok(None);
            }
            self.snapshot = snapshot;
            self.revision = Some(before);
        }
        Ok(Some(self.snapshot.clone()))
    }

    fn is_current(&self, revision: &AtomicU64) -> bool {
        self.revision == Some(revision.load(Ordering::Acquire))
    }
}

struct SessionWatch {
    session: Session,
    revision: Arc<AtomicU64>,
    token: Option<i64>,
    cache: TrackCache,
}
impl SessionWatch {
    fn new(session: Session) -> Self {
        let revision = Arc::new(AtomicU64::new(0));
        let changed = revision.clone();
        let worker = std::thread::current();
        let token = session
            .MediaPropertiesChanged(&windows::Foundation::TypedEventHandler::new(move |_, _| {
                changed.fetch_add(1, Ordering::AcqRel);
                worker.unpark();
                Ok(())
            }))
            .ok();
        Self {
            session,
            revision,
            token,
            cache: TrackCache::default(),
        }
    }

    fn read(&mut self, stop: &AtomicBool) -> windows::core::Result<Option<MediaSnapshot>> {
        // If notifications are unavailable, retain full identity validation.
        if self.token.is_none() {
            self.cache.revision = None;
        }
        self.cache.read(&self.revision, || {
            read_session(&self.session, Vec::new(), stop)
        })
    }
}
impl Drop for SessionWatch {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            let _ = self.session.RemoveMediaPropertiesChanged(token);
        }
    }
}

fn refresh_playback(session: &Session, snapshot: &mut MediaSnapshot) -> windows::core::Result<()> {
    let playback = session.GetPlaybackInfo()?;
    let controls = playback.Controls()?;
    snapshot.playing = playback.PlaybackStatus()? == PlaybackStatus::Playing;
    snapshot.can_toggle = controls.IsPlayPauseToggleEnabled()?;
    snapshot.can_previous = controls.IsPreviousEnabled()?;
    snapshot.can_next = controls.IsNextEnabled()?;
    snapshot.can_seek = controls.IsPlaybackPositionEnabled()?;
    let rate = playback
        .PlaybackRate()
        .and_then(|r| r.Value())
        .unwrap_or(1.0);
    snapshot.timeline = read_timeline(session, snapshot.playing, rate);
    Ok(())
}

fn read_timeline(session: &Session, playing: bool, rate: f64) -> Option<Timeline> {
    session.GetTimelineProperties().ok().and_then(|t| {
        let start = t.StartTime().ok()?.ticks() as f64 / 10_000_000.0;
        let duration = t.EndTime().ok()?.ticks() as f64 / 10_000_000.0 - start;
        let ticks = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64()
            + 11_644_473_600.0;
        // A zero UniversalTime means the session never supplied an update
        // time. Treating it as the 1601 epoch would extrapolate the position
        // past the end of the track, so only a real timestamp adds age.
        let age = match t.LastUpdatedTime().ok().map(|time| time.ticks()) {
            Some(updated) if updated > 0 => (ticks - updated as f64 / 10_000_000.0).max(0.0),
            _ => 0.0,
        };
        authoritative_timeline(
            t.Position().ok()?.ticks() as f64 / 10_000_000.0 - start,
            duration,
            playing,
            rate,
            age,
        )
    })
}

fn authoritative_timeline(
    position: f64,
    duration: f64,
    playing: bool,
    rate: f64,
    age: f64,
) -> Option<Timeline> {
    if !position.is_finite()
        || !duration.is_finite()
        || duration <= 0.0
        || !rate.is_finite()
        || !age.is_finite()
    {
        return None;
    }
    // SMTC timestamps may be unset, in the future, or left over from a previous
    // session. Keep sparse updates valid for up to a day without extrapolating
    // an epoch timestamp across centuries.
    const MAX_TIMELINE_AGE: f64 = 86_400.0;
    let elapsed = if playing && (0.0..=MAX_TIMELINE_AGE).contains(&age) {
        age * rate
    } else {
        0.0
    };
    Some(Timeline {
        position: (position + elapsed).clamp(0.0, duration),
        duration,
        playing,
        rate,
        sampled: Instant::now(),
    })
}

fn initialize_apartment() -> bool {
    // SAFETY: first RoInitialize on this freshly spawned thread; RoUninitialize is paired in
    // Apartment::drop after run() drops all COM values.
    unsafe {
        windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        )
    }
    .is_ok()
}

fn uninitialize_apartment() {
    // SAFETY: paired with the successful initialize_apartment on this thread; only reached while
    // the initialized flag is held (see run_in_apartment).
    unsafe { windows::Win32::System::WinRT::RoUninitialize() }
}

/// Artwork gate for the lyric worker: a manual lyric choice cancels
/// automatic lyrics, but the cover still belongs to this track generation.
fn artwork_current(snapshot: &MediaSnapshot, generation: u64, stop: &AtomicBool) -> bool {
    !stop.load(Ordering::Acquire) && snapshot.generation == generation
}

/// Stricter gate for automatic lyric resolution.
fn lyrics_current(snapshot: &MediaSnapshot, generation: u64, stop: &AtomicBool) -> bool {
    artwork_current(snapshot, generation, stop) && !snapshot.manual_lyrics
}

fn run_lyric_worker(
    requests: Arc<LyricMailbox>,
    output: Arc<Mutex<MediaSnapshot>>,
    stop: Arc<AtomicBool>,
) {
    run_in_apartment(initialize_apartment, uninitialize_apartment, move || {
        // A lookup that comes back unusable (offline, a provider busy, a
        // plain-text-only answer) is retried for the same track after a
        // growing delay instead of leaving the song lyric-less until the
        // next track. A newer request, a manual choice, or shutdown
        // abandons the pending retry.
        let mut retry: Option<PendingRetry> = None;
        loop {
            let due = retry.as_ref().map(|pending| pending.due);
            let (generation, title, artist, album, duration, session, failures) =
                match requests.take_until(due) {
                    TakeOutcome::Request((generation, title, artist, album, duration, session)) => {
                        retry = None;
                        (generation, title, artist, album, duration, session, 0)
                    }
                    TakeOutcome::TimedOut => {
                        let Some(pending) = retry.take() else {
                            continue;
                        };
                        (
                            pending.generation,
                            pending.title,
                            pending.artist,
                            pending.album,
                            pending.duration,
                            None,
                            pending.failures,
                        )
                    }
                    TakeOutcome::Stopped => break,
                };
            let is_artwork_current = || artwork_current(&lock_recover(&output), generation, &stop);
            let is_lyrics_current = || lyrics_current(&lock_recover(&output), generation, &stop);
            if session.is_some() {
                if !is_artwork_current() {
                    continue;
                }
                // Artwork can await WinRT and decode images; keep it off the transport worker.
                let mut image = session.as_ref().and_then(|session| artwork(session, &stop));
                let mut tries = 0;
                while image.is_none() && tries < ARTWORK_MAX_RETRIES {
                    tries += 1;
                    std::thread::sleep(ARTWORK_RETRY_DELAY);
                    if !is_artwork_current() {
                        break;
                    }
                    image = session.as_ref().and_then(|session| artwork(session, &stop));
                }
                if !is_artwork_current() {
                    continue;
                }
                {
                    let mut s = lock_recover(&output);
                    if s.generation == generation {
                        s.artwork = image;
                    }
                }
            } else if !is_lyrics_current() {
                // Stale retry (track moved on, lyrics chosen by hand): drop it.
                continue;
            }
            let resolved = crate::lyric_provider::resolve(
                &title,
                &artist,
                &album,
                duration,
                is_lyrics_current,
            );
            let usable = resolved
                .as_ref()
                .is_some_and(|lyrics| lyrics.is_synchronized() || lyrics.instrumental);
            apply_lyrics(
                &mut lock_recover(&output),
                generation,
                resolved.map(Arc::new),
            );
            if usable {
                retry = None;
            } else if is_lyrics_current() {
                retry = Some(PendingRetry {
                    generation,
                    title,
                    artist,
                    album,
                    duration,
                    failures: failures + 1,
                    due: Instant::now() + lyric_retry_delay(failures),
                });
            } else {
                retry = None;
            }
        }
    });
}

fn worker(
    commands: Arc<Mutex<CommandQueue>>,
    output: Arc<Mutex<MediaSnapshot>>,
    stop: Arc<AtomicBool>,
) {
    run_in_apartment(initialize_apartment, uninitialize_apartment, move || {
        worker_body(commands, output, stop);
    });
}

fn worker_body(
    commands: Arc<Mutex<CommandQueue>>,
    output: Arc<Mutex<MediaSnapshot>>,
    stop: Arc<AtomicBool>,
) {
    let manager = acquire_manager(
        &stop,
        || {
            let result = Manager::RequestAsync().and_then(|op| wait(&op, MANAGER_TIMEOUT, &stop));
            if result.is_err() {
                lock_recover(&output).unavailable = true;
            }
            result
        },
        || std::thread::park_timeout(MANAGER_RETRY),
    );
    let Some(manager) = manager else {
        return;
    };
    lock_recover(&output).unavailable = false;
    // A transient spawn failure must not end the media thread (and with
    // it all lyrics) for the process lifetime: retry a few times, then
    // degrade like the manager-acquire failure above.
    let mut lyric_attempts = 0_u32;
    let lyric_worker = loop {
        let lyric_output = output.clone();
        let lyric_stop = stop.clone();
        match LyricWorker::new(stop.clone(), move |requests| {
            run_lyric_worker(requests, lyric_output, lyric_stop);
        }) {
            Ok(worker) => break worker,
            Err(error) => {
                crate::report::trouble(&format!("media lyric worker could not start: {error}"));
                lyric_attempts += 1;
                if lyric_attempts >= 3 || stop.load(Ordering::Acquire) {
                    lock_recover(&output).unavailable = true;
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(350));
            }
        }
    };
    let requests = lyric_worker.requests.clone();
    let mut selected: Option<String> = None;
    let mut previous_key = String::new();
    let mut requested_duration = 0.0;
    let mut generation = 0_u64;
    let mut watched: Option<SessionWatch> = None;
    let mut transport = WinTransportGate::default();
    while !stop.load(Ordering::Acquire) {
        // Every iteration ends in a 350 ms park (or is woken early by an event
        // or a queued command). The `continue` paths below park too, so a
        // repeating condition can never spin this thread without pause.
        let sessions = manager.GetSessions().ok();
        let sources = sessions
            .as_ref()
            .map(|s| {
                s.into_iter()
                    .filter_map(|s| s.SourceAppUserModelId().ok().map(|s| s.to_string_lossy()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // Only re-evaluate the manual choice against a real session list; a
        // transient GetSessions failure must not forget the user's pick.
        if sessions.is_some()
            && selected.as_ref().is_some_and(|selected| {
                !sources
                    .iter()
                    .any(|source| source.eq_ignore_ascii_case(selected))
            })
        {
            selected = None;
        }
        let current_session = manager.GetCurrentSession().ok();
        let current_source = current_session
            .as_ref()
            .and_then(|session| session.SourceAppUserModelId().ok())
            .map(|source| source.to_string_lossy());
        let preferred =
            preferred_source_id(&sources, current_source.as_deref(), selected.as_deref());
        let mut session = preferred.as_ref().and_then(|id| {
            sessions.as_ref()?.into_iter().find(|session| {
                session
                    .SourceAppUserModelId()
                    .ok()
                    .is_some_and(|source| source.to_string_lossy().eq_ignore_ascii_case(id))
            })
        });
        if session.is_none() && selected.is_none() {
            session = current_session;
        }
        if !stop.load(Ordering::Acquire) {
            let mut resolved = transport.remove_terminal_missing(transport_terminal, |pending| {
                // A failed session enumeration is not evidence that the
                // session disappeared; only a successful list proves that.
                sessions
                    .as_ref()
                    .is_none_or(|sessions| sessions.into_iter().any(|session| session == *pending))
            });
            if let Some(resynchronized) = transport.resynchronize(transport_terminal, |pending| {
                read_session(pending, Vec::new(), &stop).is_ok()
            }) {
                resolved.push(resynchronized);
            }
            for resynchronized in resolved {
                if session.as_ref() == Some(&resynchronized) {
                    // Force a fresh read after the uncertain command is
                    // terminal. Invalidation stays with the key comparison
                    // below: resynchronizing the same track (for example
                    // after a transient toggle failure) must not discard
                    // manual lyrics.
                    watched = None;
                }
            }
        }
        let pending = lock_recover(&commands).take();
        for queued in pending {
            match &queued.command {
                MediaCommand::Source(id) => {
                    session = sessions.as_ref().and_then(|sessions| {
                        sessions.into_iter().find(|s| {
                            s.SourceAppUserModelId().is_ok_and(|source| {
                                source.to_string_lossy().eq_ignore_ascii_case(id)
                            })
                        })
                    });
                    selected = Some(id.clone());
                    previous_key.clear();
                }
                MediaCommand::RefreshLyrics => previous_key.clear(),
                command => {
                    if let Some(s) = &session
                        && let Ok(current) = read_session(s, Vec::new(), &stop)
                    {
                        let matched = match command {
                            // Transport commands stay valid across metadata
                            // revisions of the same track; dropping a pause or
                            // skip because the generation moved makes the
                            // controls look dead for a moment.
                            MediaCommand::Toggle | MediaCommand::Previous | MediaCommand::Next => {
                                queued.matches_track(&current)
                            }
                            _ => queued.matches(&current, generation),
                        };
                        if matched {
                            match command {
                                MediaCommand::Toggle if current.can_toggle => {
                                    let _ = dispatch_transport(&mut transport, s, &stop, || {
                                        s.TryTogglePlayPauseAsync()
                                    });
                                }
                                MediaCommand::Previous if current.can_previous => {
                                    if matches!(
                                        dispatch_transport(&mut transport, s, &stop, || {
                                            s.TrySkipPreviousAsync()
                                        }),
                                        TransportDispatch::Completed(Ok(true))
                                    ) {
                                        generation = generation.wrapping_add(1);
                                        previous_key.clear();
                                        watched = None;
                                    }
                                }
                                MediaCommand::Next if current.can_next => {
                                    if matches!(
                                        dispatch_transport(&mut transport, s, &stop, || {
                                            s.TrySkipNextAsync()
                                        }),
                                        TransportDispatch::Completed(Ok(true))
                                    ) {
                                        generation = generation.wrapping_add(1);
                                        previous_key.clear();
                                        watched = None;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        if watched.as_ref().map(|w| &w.session) != session.as_ref() {
            if watched.is_some() {
                generation = generation.wrapping_add(1);
                previous_key.clear();
            }
            watched = session.as_ref().cloned().map(SessionWatch::new);
        }
        // MediaPropertiesChanged also fires for artwork/metadata updates
        // of the same track; the snapshot key comparison below decides
        // whether this is a new track. Bumping the generation on every
        // such notification used to wipe manual lyrics.
        let read = watched.as_mut().map(|watch| watch.read(&stop));
        if matches!(read, Some(Ok(None))) {
            // A race invalidated the cached read; retry after the usual pause.
            std::thread::park_timeout(Duration::from_millis(350));
            continue;
        }
        if let Some(s) = session.as_ref()
            && let Some(Ok(Some(mut snapshot))) = read
            && let Some(watch) = watched.as_mut()
            && refresh_playback(s, &mut snapshot).is_ok()
        {
            snapshot.sources = sources;
            // Duration is playback state, not track identity: live streams can
            // grow indefinitely. Metadata revisions above invalidate the track;
            // changing timeline bounds must still reach publication below.
            if !watch.cache.is_current(&watch.revision) {
                std::thread::park_timeout(Duration::from_millis(350));
                continue;
            }
            // The mailbox remains replaceable until identity validation has completed.
            // Only one seek may be in flight; arrivals during its await replace each other.
            let seek = lock_recover(&commands).take_seek();
            if let Some(queued) = seek
                && queued.matches(&snapshot, generation)
                && snapshot.can_seek
                && let MediaCommand::Seek(seconds) = queued.command
                && seconds.is_finite()
                && let Some(timeline) = &snapshot.timeline
                && let Ok(start) = s.GetTimelineProperties().and_then(|t| t.StartTime())
                && watch.cache.is_current(&watch.revision)
                && (selected.is_some()
                    || preferred_source_id(
                        &snapshot.sources,
                        manager
                            .GetCurrentSession()
                            .ok()
                            .and_then(|current| current.SourceAppUserModelId().ok())
                            .map(|id| id.to_string_lossy())
                            .as_deref(),
                        None,
                    )
                    .as_deref()
                        == Some(snapshot.source.as_str()))
            {
                let position = start
                    .ticks()
                    .saturating_add((seconds.clamp(0.0, timeline.duration) * 10_000_000.0) as i64);
                let outcome = dispatch_transport(&mut transport, s, &stop, || {
                    s.TryChangePlaybackPositionAsync(position)
                });
                // A timeout leaves the seek outcome unresolved; terminal and
                // resynchronized state is required before another transport.
                if matches!(outcome, TransportDispatch::Completed(Ok(_)))
                    && refresh_playback(s, &mut snapshot).is_err()
                {
                    snapshot.timeline = None;
                    snapshot.can_seek = false;
                }
            }
            if !watch.cache.is_current(&watch.revision) {
                std::thread::park_timeout(Duration::from_millis(350));
                continue;
            }
            snapshot.generation = generation;
            let changed = snapshot.key != previous_key;
            if changed {
                generation = generation.wrapping_add(1);
                snapshot.generation = generation;
                previous_key = snapshot.key.clone();
            }
            let mut out = lock_recover(&output);
            if let Some(mut request) =
                publish_media_snapshot(&mut out, snapshot, changed, &mut requested_duration)
            {
                request.5 = changed.then(|| s.clone());
                // Lock-order edge (F59): output -> mailbox request. Nothing
                // takes output while holding the mailbox lock (the lyric
                // worker checks output first, then waits on the mailbox),
                // so the order stays acyclic.
                requests.replace(request);
            }
        } else if session.is_none() {
            // A session that disappeared is the only reason to clear the
            // published snapshot. A transient read or refresh failure keeps
            // the last known state so the UI does not flash empty and lyrics
            // are not re-fetched for a track that is still playing.
            if !previous_key.is_empty() {
                generation = generation.wrapping_add(1);
            }
            previous_key.clear();
            *lock_recover(&output) = MediaSnapshot {
                generation,
                ..Default::default()
            };
        }
        std::thread::park_timeout(Duration::from_millis(350));
    }
    drop(watched);
    drop(lyric_worker);
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_known_duration_retries_a_miss_once_without_changing_track_generation() {
        let mut output = MediaSnapshot::default();
        let mut requested_duration = 0.0;
        let track = MediaSnapshot {
            key: "track".into(),
            title: "Title".into(),
            generation: 7,
            ..Default::default()
        };
        let first =
            publish_media_snapshot(&mut output, track.clone(), true, &mut requested_duration)
                .expect("new tracks must start a lyric lookup");
        assert_eq!(first.4, 0.0);
        let mut known = track.clone();
        known.timeline = authoritative_timeline(2.0, 120.0, true, 1.0, 0.0);
        assert!(
            publish_media_snapshot(&mut output, known.clone(), false, &mut requested_duration)
                .is_none(),
            "an in-flight lookup must finish before its duration retry"
        );
        assert_eq!(output.timeline.as_ref().unwrap().duration, 120.0);
        apply_lyrics(&mut output, 7, None);
        let retry =
            publish_media_snapshot(&mut output, known.clone(), false, &mut requested_duration)
                .expect("a completed duration-free miss must retry with available bounds");
        assert_eq!(retry.0, 7, "duration retries must retain track identity");
        assert_eq!(retry.4, 120.0);
        assert!(output.loading);
        apply_lyrics(&mut output, 7, None);
        for duration in [120.0, 121.0, 150.0, 300.0] {
            known.timeline.as_mut().unwrap().duration = duration;
            assert!(
                publish_media_snapshot(&mut output, known.clone(), false, &mut requested_duration)
                    .is_none(),
                "growing duration must not start additional lookups"
            );
            assert_eq!(output.timeline.as_ref().unwrap().duration, duration);
            assert_eq!(output.generation, 7);
        }
    }

    #[test]
    fn known_duration_preserves_successful_or_manually_selected_lyrics_and_artwork() {
        for manual in [false, true] {
            let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Selected words").unwrap());
            let artwork = Arc::new(image::RgbaImage::new(1, 1));
            let mut output = MediaSnapshot {
                key: "track".into(),
                generation: 7,
                lyrics: Some(lyrics.clone()),
                manual_lyrics: manual,
                artwork: Some(artwork.clone()),
                ..Default::default()
            };
            let next = MediaSnapshot {
                key: "track".into(),
                generation: 7,
                timeline: authoritative_timeline(2.0, 120.0, true, 1.0, 0.0),
                ..Default::default()
            };
            assert!(publish_media_snapshot(&mut output, next, false, &mut 0.0).is_none());
            assert!(Arc::ptr_eq(output.lyrics.as_ref().unwrap(), &lyrics));
            assert!(Arc::ptr_eq(output.artwork.as_ref().unwrap(), &artwork));
            assert_eq!(output.manual_lyrics, manual);
        }
    }

    #[test]
    fn automatic_source_selection_prefers_spotify_over_current_session() {
        assert_eq!(
            preferred_source_id(
                &["Chrome.exe".into(), "Spotify.exe".into()],
                Some("Chrome.exe"),
                None,
            ),
            Some("Spotify.exe".into())
        );
    }

    #[test]
    fn spotify_matching_is_case_insensitive_and_current_is_the_fallback() {
        assert_eq!(
            preferred_source_id(&["spotify.exe".into(), "Chrome.exe".into()], None, None),
            Some("spotify.exe".into())
        );
        assert_eq!(
            preferred_source_id(&["Chrome.exe".into()], Some("Chrome.exe"), None),
            Some("Chrome.exe".into())
        );
        assert_eq!(preferred_source_id(&[], Some("Chrome.exe"), None), None);
    }

    #[test]
    fn manual_source_remains_authoritative_until_it_disappears() {
        let sources = ["Spotify.exe".into(), "Chrome.exe".into()];
        assert_eq!(
            preferred_source_id(&sources, Some("Spotify.exe"), Some("Chrome.exe")),
            Some("Chrome.exe".into())
        );
        assert_eq!(
            preferred_source_id(
                &["Spotify.exe".into()],
                Some("Spotify.exe"),
                Some("Chrome.exe")
            ),
            Some("Spotify.exe".into())
        );
    }

    #[test]
    #[ignore = "Reads live SMTC artwork and writes local diagnostic fixtures; no playback commands"]
    fn live_artwork_diagnostic() -> windows::core::Result<()> {
        use super::*;
        use windows::Storage::Streams::DataReader;
        unsafe {
            windows::Win32::System::WinRT::RoInitialize(
                windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
            )?;
        }
        let manager = Manager::RequestAsync()?.join()?;
        let current = manager.GetCurrentSession().ok();
        let sessions = manager.GetSessions()?;
        let sources = sessions
            .clone()
            .into_iter()
            .filter_map(|session| {
                session
                    .SourceAppUserModelId()
                    .ok()
                    .map(|id| id.to_string_lossy())
            })
            .collect::<Vec<_>>();
        let current_id = current
            .as_ref()
            .and_then(|session| session.SourceAppUserModelId().ok())
            .map(|id| id.to_string_lossy());
        println!(
            "automatic preferred source: {:?}",
            preferred_source_id(&sources, current_id.as_deref(), None)
        );
        let dir = std::env::var_os("HIYODYNA_PREVIEW_DIR").map(std::path::PathBuf::from);
        if let Some(dir) = &dir {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (index, session) in sessions.into_iter().enumerate() {
            let properties = session.TryGetMediaPropertiesAsync()?.join()?;
            println!(
                "session {index}: source={} title={} artist={} current={}",
                session.SourceAppUserModelId()?.to_string_lossy(),
                properties.Title()?.to_string_lossy(),
                properties.Artist()?.to_string_lossy(),
                current.as_ref() == Some(&session)
            );
            let result = (|| -> windows::core::Result<Vec<u8>> {
                let stream = properties.Thumbnail()?.OpenReadAsync()?.join()?;
                let length = stream.Size()?;
                println!(
                    "thumbnail: size={length}, type={}",
                    stream.ContentType()?.to_string_lossy()
                );
                assert!(length <= 4_000_000);
                let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0)?)?;
                let loaded = reader.LoadAsync(length as u32)?.join()?;
                let mut bytes = vec![0; loaded as usize];
                reader.ReadBytes(&mut bytes)?;
                Ok(bytes)
            })();
            match result {
                Ok(bytes) => {
                    println!(
                        "read bytes={} guessed format={:?}",
                        bytes.len(),
                        image::guess_format(&bytes)
                    );
                    println!(
                        "decode={:?}",
                        image::load_from_memory(&bytes)
                            .map(|image| (image.width(), image.height()))
                    );
                    if let Some(dir) = &dir {
                        std::fs::write(dir.join(format!("live-artwork-{index}.bin")), &bytes)
                            .unwrap();
                    }
                }
                Err(error) => println!("thumbnail read failed: {error:?}"),
            }
            let image = artwork(&session, &AtomicBool::new(false));
            println!(
                "production artwork={:?}",
                image.as_ref().map(|image| image.dimensions())
            );
            if let (Some(dir), Some(image)) = (&dir, image) {
                image
                    .save(dir.join(format!("live-cover-{index}.png")))
                    .unwrap();
            }
        }
        unsafe {
            windows::Win32::System::WinRT::RoUninitialize();
        }
        Ok(())
    }

    #[test]
    fn manually_selected_lyrics_survive_refresh_and_late_auto_results() {
        let worker = MediaWorker::test_worker();
        *worker.state.lock().unwrap() = MediaSnapshot {
            key: "track".into(),
            generation: 3,
            loading: true,
            ..Default::default()
        };
        let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Chosen words").unwrap());
        assert!(worker.use_lyrics("track", 3, lyrics.clone()));
        let mut output = worker.state.lock().unwrap();
        assert!(!output.loading);
        apply_lyrics(&mut output, 3, Some(Arc::new(Lyrics::default())));
        assert!(Arc::ptr_eq(output.lyrics.as_ref().unwrap(), &lyrics));
        publish_snapshot(
            &mut output,
            MediaSnapshot {
                key: "track".into(),
                generation: 3,
                ..Default::default()
            },
            false,
        );
        assert!(Arc::ptr_eq(output.lyrics.as_ref().unwrap(), &lyrics));
        publish_snapshot(
            &mut output,
            MediaSnapshot {
                key: "track".into(),
                generation: 4,
                loading: true,
                ..Default::default()
            },
            true,
        );
        assert!(
            output.lyrics.is_none(),
            "explicit refresh/generation changes clear the manual selection"
        );
        apply_lyrics(&mut output, 4, Some(lyrics));
        assert!(
            output.lyrics.is_some(),
            "new generation accepts automatic lyrics"
        );
    }

    #[test]
    fn manual_lyrics_selected_before_artwork_loading_keep_the_cover() {
        let worker = MediaWorker::test_worker();
        *worker.state.lock().unwrap() = MediaSnapshot {
            key: "track".into(),
            generation: 3,
            loading: true,
            ..Default::default()
        };
        let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Chosen words").unwrap());
        assert!(worker.use_lyrics("track", 3, lyrics.clone()));
        let image = Arc::new(image::RgbaImage::new(1, 1));

        load_artwork(&worker.state, 3, &worker.stop, || Some(image.clone()));

        let snapshot = worker.snapshot();
        assert!(
            snapshot
                .artwork
                .as_ref()
                .is_some_and(|art| Arc::ptr_eq(art, &image)),
            "manual lyrics must not cancel pending artwork for the same generation"
        );
        assert!(Arc::ptr_eq(snapshot.lyrics.as_ref().unwrap(), &lyrics));
        assert!(snapshot.manual_lyrics);
        assert!(!snapshot.loading);
    }

    #[test]
    fn manual_lyrics_selected_during_artwork_loading_keep_the_cover() {
        let worker = MediaWorker::test_worker();
        *worker.state.lock().unwrap() = MediaSnapshot {
            key: "track".into(),
            generation: 3,
            loading: true,
            ..Default::default()
        };
        let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Chosen words").unwrap());
        let image = Arc::new(image::RgbaImage::new(1, 1));

        load_artwork(&worker.state, 3, &worker.stop, || {
            assert!(worker.use_lyrics("track", 3, lyrics.clone()));
            Some(image.clone())
        });

        let snapshot = worker.snapshot();
        assert!(
            snapshot
                .artwork
                .as_ref()
                .is_some_and(|art| Arc::ptr_eq(art, &image)),
            "manual lyrics chosen during a slow artwork fetch must retain its result"
        );
        assert!(Arc::ptr_eq(snapshot.lyrics.as_ref().unwrap(), &lyrics));
        assert!(snapshot.manual_lyrics);
        assert!(!snapshot.loading);
    }

    #[test]
    fn lyric_worker_artwork_gate_ignores_manual_lyrics_but_resolve_gate_does_not() {
        let stop = AtomicBool::new(false);
        let manual = MediaSnapshot {
            generation: 3,
            manual_lyrics: true,
            ..Default::default()
        };
        assert!(artwork_current(&manual, 3, &stop));
        assert!(!lyrics_current(&manual, 3, &stop));
        let automatic = MediaSnapshot {
            generation: 3,
            ..Default::default()
        };
        assert!(artwork_current(&automatic, 3, &stop));
        assert!(lyrics_current(&automatic, 3, &stop));
        assert!(!artwork_current(&automatic, 4, &stop));
        assert!(!lyrics_current(&automatic, 4, &stop));
        stop.store(true, Ordering::Release);
        assert!(!artwork_current(&automatic, 3, &stop));
        assert!(!lyrics_current(&automatic, 3, &stop));
    }

    #[test]
    fn cancelled_artwork_loads_neither_start_nor_publish() {
        for generation in [3, 4] {
            for stopped in [false, true] {
                if generation == 3 && !stopped {
                    continue;
                }
                let output = Mutex::new(MediaSnapshot {
                    generation,
                    ..Default::default()
                });
                let stop = AtomicBool::new(stopped);
                load_artwork(&output, 3, &stop, || panic!("obsolete work must not start"));
                assert!(output.lock().unwrap().artwork.is_none());

                output.lock().unwrap().generation = 3;
                stop.store(false, Ordering::Release);
                load_artwork(&output, 3, &stop, || {
                    output.lock().unwrap().generation = generation;
                    stop.store(stopped, Ordering::Release);
                    Some(Arc::new(image::RgbaImage::new(1, 1)))
                });
                assert!(
                    output.lock().unwrap().artwork.is_none(),
                    "a generation change or shutdown during loading must discard artwork"
                );
            }
        }
    }

    #[test]
    fn manual_lyrics_reject_old_track_or_generation() {
        let worker = MediaWorker::test_worker();
        *worker.state.lock().unwrap() = MediaSnapshot {
            key: "current".into(),
            generation: 7,
            ..Default::default()
        };
        let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Valid sync").unwrap());
        assert!(!worker.use_lyrics("old", 7, lyrics.clone()));
        assert!(!worker.use_lyrics("current", 6, lyrics));
        assert!(!worker.use_lyrics("current", 7, Arc::new(Lyrics::default())));
        assert!(worker.snapshot().lyrics.is_none());
    }

    use super::*;
    use std::time::Duration;

    #[test]
    fn artwork_publication_preserves_lyrics_completed_during_loading() {
        let mut initial = MediaSnapshot {
            generation: 3,
            key: "new track".into(),
            loading: true,
            ..Default::default()
        };
        let mut shared = initial.clone();
        apply_lyrics(
            &mut shared,
            3,
            Some(Arc::new(
                crate::lyrics::parse_lrc("[00:01]Timed lyrics").unwrap(),
            )),
        );
        initial.artwork = Some(Arc::new(image::RgbaImage::new(1, 1)));
        publish_snapshot(&mut shared, initial, true);
        assert!(shared.lyrics.is_some());
        assert!(!shared.loading);
        assert!(shared.artwork.is_some());
    }

    #[test]
    fn publication_preserves_artwork_completed_on_background_worker() {
        let initial = MediaSnapshot {
            generation: 3,
            key: "new track".into(),
            ..Default::default()
        };
        let mut shared = initial.clone();
        shared.artwork = Some(Arc::new(image::RgbaImage::new(1, 1)));
        publish_snapshot(&mut shared, initial, true);
        assert!(shared.artwork.is_some());
    }

    #[test]
    fn validated_track_reuses_metadata_until_media_properties_change() {
        let revision = AtomicU64::new(0);
        let reads = std::cell::Cell::new(0);
        let mut cache = TrackCache::default();
        for _ in 0..2 {
            let snapshot = cache
                .read(&revision, || {
                    reads.set(reads.get() + 1);
                    Ok(MediaSnapshot {
                        key: "track A".into(),
                        ..Default::default()
                    })
                })
                .unwrap()
                .unwrap();
            assert_eq!(snapshot.key, "track A");
        }
        assert_eq!(reads.get(), 1);
        revision.fetch_add(1, Ordering::AcqRel);
        let snapshot = cache
            .read(&revision, || {
                reads.set(reads.get() + 1);
                Ok(MediaSnapshot {
                    key: "track B".into(),
                    ..Default::default()
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.key, "track B");
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn metadata_changed_during_await_is_never_validated_for_dispatch() {
        let revision = AtomicU64::new(0);
        let mut cache = TrackCache::default();
        let result = cache
            .read(&revision, || {
                revision.fetch_add(1, Ordering::AcqRel);
                Ok(MediaSnapshot {
                    key: "obsolete track".into(),
                    ..Default::default()
                })
            })
            .unwrap();
        assert!(result.is_none());
        let current = cache
            .read(&revision, || {
                Ok(MediaSnapshot {
                    key: "current track".into(),
                    ..Default::default()
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(current.key, "current track");
    }

    #[test]
    fn media_change_after_validation_rejects_old_seek_before_dispatch() {
        let revision = AtomicU64::new(0);
        let mut cache = TrackCache::default();
        let snapshot = cache
            .read(&revision, || {
                Ok(MediaSnapshot {
                    source: "A".into(),
                    key: "track A".into(),
                    generation: 7,
                    ..Default::default()
                })
            })
            .unwrap()
            .unwrap();
        let mut queue = CommandQueue::default();
        queue.push(MediaCommand::Seek(50.0), &snapshot);
        assert!(cache.is_current(&revision));

        // The event can precede publication of new metadata to the UI.
        revision.fetch_add(1, Ordering::AcqRel);
        assert!(!cache.is_current(&revision));
        let current = cache
            .read(&revision, || {
                Ok(MediaSnapshot {
                    key: "track B".into(),
                    ..snapshot.clone()
                })
            })
            .unwrap()
            .unwrap();
        assert!(!queue.seek.take().unwrap().matches(&current, 7));
    }

    #[test]
    fn seeks_arriving_during_validation_and_completion_keep_only_latest_position() {
        let worker = MediaWorker::test_worker();
        let revision = AtomicU64::new(0);
        let mut cache = TrackCache::default();
        let snapshot = MediaSnapshot {
            source: "A".into(),
            key: "track A".into(),
            generation: 7,
            ..Default::default()
        };
        worker.command(MediaCommand::Seek(10.0), &snapshot);
        cache
            .read(&revision, || {
                for seconds in 11..=40 {
                    worker.command(MediaCommand::Seek(f64::from(seconds)), &snapshot);
                }
                Ok(snapshot.clone())
            })
            .unwrap();
        assert_eq!(worker.take_test_seek(), Some(40.0));

        // An in-flight seek is awaited; later commands still share a single slot.
        for seconds in 41..=90 {
            worker.command(MediaCommand::Seek(f64::from(seconds)), &snapshot);
        }
        cache
            .read(&revision, || {
                panic!("unchanged track must not await metadata")
            })
            .unwrap();
        assert_eq!(worker.take_test_seek(), Some(90.0));
        assert_eq!(worker.take_test_seek(), None);
    }

    #[test]
    fn failed_metadata_refresh_does_not_validate_old_track() {
        let revision = AtomicU64::new(0);
        let mut cache = TrackCache::default();
        cache
            .read(&revision, || Ok(MediaSnapshot::default()))
            .unwrap();
        revision.fetch_add(1, Ordering::AcqRel);
        assert!(
            cache
                .read(&revision, || Err(windows::core::Error::empty()))
                .is_err()
        );
        assert!(!cache.is_current(&revision));
    }

    #[test]
    fn external_backward_seek_passes_through_authoritative_timeline() {
        let previous = authoritative_timeline(160.0, 200.0, true, 1.0, 0.0).unwrap();
        let current = authoritative_timeline(20.0, 200.0, true, 1.0, 0.0).unwrap();
        assert!(current.position < previous.position);
        assert_eq!(current.position_at(current.sampled), Some(20.0));
    }

    #[test]
    fn transport_drain_keeps_seek_available_for_coalescing_during_metadata_read() {
        let snapshot = MediaSnapshot {
            source: "A".into(),
            key: "track A".into(),
            generation: 7,
            ..Default::default()
        };
        let mut queue = CommandQueue::default();
        queue.push(MediaCommand::Toggle, &snapshot);
        for seconds in 0..100 {
            queue.push(MediaCommand::Seek(seconds as f64), &snapshot);
        }
        let commands = queue.take();
        assert_eq!(commands.len(), 1);
        assert!(matches!(commands[0].command, MediaCommand::Toggle));
        // More drag events can arrive while WinRT metadata is being read.
        queue.push(MediaCommand::Seek(120.0), &snapshot);
        assert!(matches!(
            queue.seek.take().unwrap().command,
            MediaCommand::Seek(120.0)
        ));
    }

    #[test]
    fn transport_commands_survive_metadata_revisions_of_the_same_track() {
        let snapshot = MediaSnapshot {
            source: "A".into(),
            key: "track A".into(),
            generation: 7,
            ..Default::default()
        };
        let mut queue = CommandQueue::default();
        queue.push(MediaCommand::Toggle, &snapshot);
        let queued = queue.take().pop_front().unwrap();
        let next_generation = MediaSnapshot {
            generation: 8,
            ..snapshot.clone()
        };
        assert!(queued.matches_track(&next_generation));
        assert!(
            !queued.matches(&next_generation, 8),
            "a metadata revision must not discard a pause press"
        );
        let other_track = MediaSnapshot {
            key: "track B".into(),
            generation: 8,
            ..snapshot
        };
        assert!(!queued.matches_track(&other_track));
    }

    #[test]
    fn target_changes_arriving_during_validation_are_processed_before_seek() {
        let snapshot = MediaSnapshot {
            source: "A".into(),
            key: "track A".into(),
            generation: 7,
            ..Default::default()
        };
        for change in [
            MediaCommand::Source("B".into()),
            MediaCommand::Next,
            MediaCommand::Previous,
            MediaCommand::RefreshLyrics,
        ] {
            let mut queue = CommandQueue::default();
            queue.push(MediaCommand::Seek(10.0), &snapshot);
            assert!(queue.take().is_empty());
            queue.push(change, &snapshot);
            assert!(queue.take_seek().is_none());
            assert_eq!(queue.take().len(), 1);
            assert!(!queue.take_seek().unwrap().matches(&snapshot, 8));
        }
    }

    #[test]
    fn transport_target_rejects_source_track_and_generation_changes() {
        let snapshot = MediaSnapshot {
            source: "A".into(),
            key: "track A".into(),
            generation: 7,
            ..Default::default()
        };
        let mut queue = CommandQueue::default();
        queue.push(MediaCommand::Seek(5.0), &snapshot);
        let command = queue.seek.take().unwrap();
        assert!(command.matches(&snapshot, 7));
        assert!(!command.matches(
            &MediaSnapshot {
                source: "B".into(),
                ..snapshot.clone()
            },
            7
        ));
        assert!(!command.matches(
            &MediaSnapshot {
                key: "track B".into(),
                ..snapshot.clone()
            },
            7
        ));
        assert!(!command.matches(&snapshot, 8));
    }

    #[test]
    fn lyric_mailbox_replaces_obsolete_requests_before_resolution() {
        let stop = Arc::new(AtomicBool::new(false));
        let mailbox = LyricMailbox::new(stop.clone());
        mailbox.replace((1, "B".into(), String::new(), String::new(), 0.0, None));
        mailbox.replace((2, "C".into(), String::new(), String::new(), 0.0, None));
        assert_eq!(mailbox.take().unwrap().1, "C");
        stop.store(true, Ordering::Release);
        assert!(mailbox.take().is_none());
    }

    #[test]
    fn sparse_authoritative_updates_keep_advancing_beyond_ten_seconds() {
        assert_eq!(
            authoritative_timeline(4.0, 200.0, true, 1.0, 35.0)
                .unwrap()
                .position,
            39.0
        );
        assert_eq!(
            authoritative_timeline(4.0, 200.0, false, 1.0, 35.0)
                .unwrap()
                .position,
            4.0
        );
        assert!(authoritative_timeline(4.0, 0.0, true, 1.0, 35.0).is_none());
    }

    #[test]
    fn stale_response_cannot_overwrite_return_to_same_track_or_refresh() {
        let mut snapshot = MediaSnapshot {
            generation: 3,
            key: "same track".into(),
            loading: true,
            ..Default::default()
        };
        let lyrics = Arc::new(crate::lyrics::parse_lrc("[00:01]Timed lyrics").unwrap());
        apply_lyrics(&mut snapshot, 1, Some(lyrics.clone()));
        assert!(snapshot.loading);
        assert!(snapshot.lyrics.is_none());
        apply_lyrics(&mut snapshot, 3, Some(lyrics));
        assert!(!snapshot.loading);
        assert!(snapshot.lyrics.is_some());
    }

    #[test]
    fn timeline_interpolates_clamps_and_freezes_when_paused() {
        let now = Instant::now();
        let mut t = Timeline {
            position: 4.0,
            duration: 10.0,
            playing: true,
            rate: 1.0,
            sampled: now,
        };
        assert_eq!(t.position_at(now + Duration::from_secs(2)), Some(6.0));
        assert_eq!(t.position_at(now + Duration::from_secs(20)), Some(10.0));
        t.playing = false;
        assert_eq!(t.position_at(now + Duration::from_secs(2)), Some(4.0));
        t.duration = 0.0;
        assert_eq!(t.position_at(now), None);
    }
    #[test]
    fn slow_playback_accounts_for_source_age_beyond_track_duration() {
        let timeline = authoritative_timeline(10.0, 200.0, true, 0.5, 300.0).unwrap();
        assert_eq!(timeline.position, 160.0);
    }

    #[test]
    fn invalid_timestamp_ages_keep_the_reported_position() {
        for age in [-1.0, 86_401.0, 13_000_000_000.0] {
            let timeline = authoritative_timeline(10.0, 200.0, true, 1.0, age).unwrap();
            assert_eq!(timeline.position, 10.0, "invalid timestamp age: {age}");
        }
        assert_eq!(
            authoritative_timeline(10.0, 200.0, true, 1.0, 20.0)
                .unwrap()
                .position,
            30.0,
            "valid timestamps must still advance playback"
        );
    }

    #[test]
    fn media_worker_drop_stops_unparks_and_releases_to_reaper() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = exited.clone();
        let worker = MediaWorker::spawn_with(move |stop| {
            started_tx.send(()).unwrap();
            while !stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_exited.store(true, Ordering::Release);
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(worker);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !exited.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "media worker did not stop");
            std::thread::yield_now();
        }
    }

    #[test]
    fn coordinated_shutdown_returns_before_gated_work_and_joins_completion() {
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (returned_tx, returned_rx) = std::sync::mpsc::channel();
        let returned_before_release = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = exited.clone();
        let mut worker = MediaWorker::spawn_with(move |stop| {
            started_tx.send(()).unwrap();
            while !stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            release_rx.recv().unwrap();
            worker_exited.store(true, Ordering::Release);
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let releaser_returned = returned_before_release.clone();
        let releaser = std::thread::spawn(move || {
            let returned = returned_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            releaser_returned.store(returned, Ordering::Release);
            release_tx.send(()).unwrap();
        });
        let shutdown = worker.shutdown();
        let _ = returned_tx.send(());
        shutdown.join();
        releaser.join().unwrap();

        assert!(
            returned_before_release.load(Ordering::Acquire),
            "coordinated shutdown initiation waited for the gated worker"
        );
        assert!(
            exited.load(Ordering::Acquire),
            "coordinated teardown completed before the media worker exited"
        );
    }

    #[test]
    fn apartment_uninitializes_after_com_values_drop() {
        struct ComValue(Arc<Mutex<Vec<&'static str>>>);
        impl Drop for ComValue {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("COM dropped");
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        let uninitialize_events = events.clone();
        let run_events = events.clone();
        run_in_apartment(
            || true,
            move || uninitialize_events.lock().unwrap().push("uninitialized"),
            move || {
                let _com_value = ComValue(run_events);
            },
        );
        assert_eq!(
            events.lock().unwrap().as_slice(),
            ["COM dropped", "uninitialized"]
        );
    }

    #[test]
    fn manager_acquisition_retries_and_backoff_honors_stop() {
        let stop = AtomicBool::new(false);
        let attempts = std::cell::Cell::new(0);
        let backoffs = std::cell::Cell::new(0);
        let manager = acquire_manager(
            &stop,
            || {
                attempts.set(attempts.get() + 1);
                if attempts.get() < 3 { Err(()) } else { Ok(41) }
            },
            || backoffs.set(backoffs.get() + 1),
        );
        assert_eq!(manager, Some(41));
        assert_eq!(attempts.get(), 3);
        assert_eq!(backoffs.get(), 2);

        let attempts = std::cell::Cell::new(0);
        let manager = acquire_manager(
            &stop,
            || {
                attempts.set(attempts.get() + 1);
                Err::<(), _>(())
            },
            || stop.store(true, Ordering::Release),
        );
        assert_eq!(manager, None);
        assert_eq!(
            attempts.get(),
            1,
            "no request may follow stop-aware backoff"
        );
    }

    #[test]
    fn stopped_transport_is_not_dispatched() {
        let mut gate = TransportGate::<String, bool>::default();
        let stop = AtomicBool::new(true);
        let starts = std::cell::Cell::new(0);
        let outcome = gate.dispatch(
            "session".into(),
            &stop,
            || {
                starts.set(starts.get() + 1);
                Ok::<_, ()>(true)
            },
            |_| Ok(true),
        );
        assert!(matches!(outcome, TransportDispatch::Stopped));
        assert_eq!(starts.get(), 0);
    }

    #[test]
    fn uncertain_transport_blocks_until_terminal_and_resynchronized() {
        #[derive(Default)]
        struct FakeOperation {
            terminal: bool,
        }

        let mut gate = TransportGate::<String, FakeOperation>::default();
        let stop = AtomicBool::new(false);
        let starts = std::cell::Cell::new(0);
        let outcome = gate.dispatch(
            "session".into(),
            &stop,
            || {
                starts.set(starts.get() + 1);
                Ok::<_, ()>(FakeOperation::default())
            },
            |_| Err::<bool, _>(TransportWait::Timeout),
        );
        assert!(matches!(outcome, TransportDispatch::TimedOut));

        let blocked = gate.dispatch(
            "session".into(),
            &stop,
            || {
                starts.set(starts.get() + 1);
                Ok::<_, ()>(FakeOperation::default())
            },
            |_| Ok(true),
        );
        assert!(matches!(blocked, TransportDispatch::Blocked));
        assert_eq!(starts.get(), 1);

        let resyncs = std::cell::Cell::new(0);
        assert_eq!(
            gate.resynchronize(
                |operation| operation.terminal,
                |_| {
                    resyncs.set(resyncs.get() + 1);
                    true
                },
            ),
            None
        );
        assert_eq!(resyncs.get(), 0);
        assert_eq!(
            gate.resynchronize(
                |_| true,
                |_| {
                    resyncs.set(resyncs.get() + 1);
                    true
                },
            ),
            Some("session".into())
        );
        assert_eq!(resyncs.get(), 1);

        let completed = gate.dispatch(
            "session".into(),
            &stop,
            || {
                starts.set(starts.get() + 1);
                Ok::<_, ()>(FakeOperation::default())
            },
            |_| Ok(true),
        );
        assert!(matches!(completed, TransportDispatch::Completed(Ok(true))));
        assert_eq!(starts.get(), 2);
    }

    #[test]
    fn transport_timeout_does_not_block_another_session() {
        #[derive(Default)]
        struct FakeOperation;

        let mut gate = TransportGate::<String, FakeOperation>::default();
        let stop = AtomicBool::new(false);
        let first = gate.dispatch(
            "old session".into(),
            &stop,
            || Ok::<_, ()>(FakeOperation),
            |_| Err::<bool, _>(TransportWait::Timeout),
        );
        assert!(matches!(first, TransportDispatch::TimedOut));

        let other = gate.dispatch(
            "other session".into(),
            &stop,
            || Ok::<_, ()>(FakeOperation),
            |_| Ok(true),
        );
        assert!(
            matches!(other, TransportDispatch::Completed(Ok(true))),
            "an unresolved old session must not block unrelated transport"
        );
    }

    #[test]
    fn terminal_missing_session_releases_its_transport_gate() {
        struct FakeOperation;

        let mut gate = TransportGate::<String, FakeOperation>::default();
        let stop = AtomicBool::new(false);
        let first = gate.dispatch(
            "missing session".into(),
            &stop,
            || Ok::<_, ()>(FakeOperation),
            |_| Err::<bool, _>(TransportWait::Timeout),
        );
        assert!(matches!(first, TransportDispatch::TimedOut));
        assert!(
            gate.remove_terminal_missing(|_| false, |_| false)
                .is_empty(),
            "a nonterminal operation remains uncertain even if its session vanishes"
        );
        assert_eq!(
            gate.remove_terminal_missing(|_| true, |_| false),
            vec![String::from("missing session")]
        );
        let retry = gate.dispatch(
            "missing session".into(),
            &stop,
            || Ok::<_, ()>(FakeOperation),
            |_| Ok(true),
        );
        assert!(matches!(retry, TransportDispatch::Completed(Ok(true))));
    }

    #[test]
    fn transport_start_failure_is_uncertain_until_resynchronized() {
        struct FakeOperation;

        let mut gate = TransportGate::<String, FakeOperation>::default();
        let stop = AtomicBool::new(false);
        let outcome = gate.dispatch(
            "session".into(),
            &stop,
            || Err::<FakeOperation, _>("start failed"),
            |_| Ok(true),
        );
        assert!(
            !matches!(outcome, TransportDispatch::Completed(_)),
            "a start error must not be treated as proof of no dispatch"
        );
        let blocked = gate.dispatch(
            "session".into(),
            &stop,
            || Ok::<_, &str>(FakeOperation),
            |_| Ok(true),
        );
        assert!(matches!(blocked, TransportDispatch::Blocked));
        assert_eq!(
            gate.resynchronize(|_| true, |_| true),
            Some("session".into())
        );
    }

    #[test]
    fn lyric_mailbox_close_never_loses_wakeup() {
        for _ in 0..3000 {
            let mailbox = Arc::new(LyricMailbox::new(Arc::new(AtomicBool::new(false))));
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let worker_mailbox = mailbox.clone();
            let worker = std::thread::spawn(move || {
                let taken = worker_mailbox.take();
                done_tx.send(taken.is_none()).unwrap();
            });
            mailbox.close();
            // Generous bound: the wakeup itself is sub-millisecond, this
            // only absorbs thread-spawn scheduling jitter under load.
            let stopped = done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("close() lost its wakeup; take() hung");
            assert!(stopped);
            worker.join().unwrap();
        }
    }

    #[test]
    fn track_key_distinguishes_newline_fields() {
        assert_ne!(
            track_key("A\nB", "C", "", ""),
            track_key("A", "B\nC", "", "")
        );
        assert_ne!(
            track_key("src", "A\nB", "C", ""),
            track_key("src", "A", "B\nC", "")
        );
        assert_eq!(track_key("s", "t", "a", "b"), track_key("s", "t", "a", "b"));
    }

    #[test]
    fn lock_recover_returns_contents_after_poison() {
        let mutex = Arc::new(Mutex::new(7));
        let holder = mutex.clone();
        let _ = std::thread::spawn(move || {
            let _guard = holder.lock().unwrap();
            panic!("poison the media lock");
        })
        .join();
        assert_eq!(*lock_recover(&mutex), 7);
    }

    #[test]
    fn lyric_retry_delay_doubles_and_caps() {
        assert_eq!(lyric_retry_delay(0), Duration::from_secs(30));
        assert_eq!(lyric_retry_delay(1), Duration::from_secs(60));
        assert_eq!(lyric_retry_delay(2), Duration::from_secs(120));
        assert_eq!(lyric_retry_delay(4), Duration::from_secs(480));
        assert_eq!(lyric_retry_delay(5), Duration::from_secs(600));
        assert_eq!(lyric_retry_delay(100), Duration::from_secs(600));
    }

    #[test]
    fn mailbox_take_until_times_out_without_a_request() {
        let mailbox = LyricMailbox::new(Arc::new(AtomicBool::new(false)));
        let started = Instant::now();
        let outcome = mailbox.take_until(Some(Instant::now() + Duration::from_millis(60)));
        assert!(matches!(outcome, TakeOutcome::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn mailbox_take_until_returns_an_arriving_request() {
        let mailbox = Arc::new(LyricMailbox::new(Arc::new(AtomicBool::new(false))));
        let arriving = mailbox.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            arriving.replace((7, "Title".into(), "Artist".into(), String::new(), 0.0, None));
        });
        match mailbox.take_until(Some(Instant::now() + Duration::from_secs(5))) {
            TakeOutcome::Request((generation, title, ..)) => {
                assert_eq!(generation, 7);
                assert_eq!(title, "Title");
            }
            TakeOutcome::TimedOut | TakeOutcome::Stopped => {
                panic!("take_until missed the arriving request")
            }
        }
    }

    #[test]
    fn mailbox_take_until_reports_close() {
        let mailbox = Arc::new(LyricMailbox::new(Arc::new(AtomicBool::new(false))));
        let closer = mailbox.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            closer.close();
        });
        let outcome = mailbox.take_until(Some(Instant::now() + Duration::from_secs(5)));
        assert!(matches!(outcome, TakeOutcome::Stopped));
    }

    #[test]
    fn lyric_mailbox_close_wakes_a_waiting_thread() {
        let mailbox = Arc::new(LyricMailbox::new(Arc::new(AtomicBool::new(false))));
        let worker_mailbox = mailbox.clone();
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut slot = worker_mailbox.request.lock().unwrap();
            waiting_tx.send(()).unwrap();
            while slot.is_none() && !worker_mailbox.stop.load(Ordering::Acquire) {
                slot = worker_mailbox.wake.wait(slot).unwrap();
            }
            done_tx.send(()).unwrap();
        });
        waiting_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        // Taking the mutex after the worker's handshake proves it has entered
        // the condition-variable wait and released the mutex. The guard is
        // dropped before close(): close() takes the same mutex to store the
        // stop predicate, so holding it here would deadlock.
        {
            let _handshake = mailbox.request.lock().unwrap();
        }
        mailbox.close();
        done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn lyric_worker_drop_stops_and_joins() {
        let stop = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let exited = Arc::new(AtomicBool::new(false));
        let worker_exited = exited.clone();
        let worker = LyricWorker::new(stop, move |mailbox| {
            started_tx.send(()).unwrap();
            while !mailbox.stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_exited.store(true, Ordering::Release);
        })
        .unwrap();
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(worker);
        assert!(exited.load(Ordering::Acquire));
    }

    #[test]
    fn worker_drop_is_nonblocking_and_worker_finishes_in_background() {
        let release = Arc::new(AtomicBool::new(false));
        let released_after_drop = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        let worker_release = release.clone();
        let mut worker = WorkerHandle::default();
        worker
            .spawn("gated-worker", move || {
                started_tx.send(()).unwrap();
                while !worker_release.load(Ordering::Acquire) {
                    std::thread::park_timeout(Duration::from_millis(1));
                }
                finished_tx.send(()).unwrap();
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let watchdog_release = release.clone();
        let watchdog_after_drop = released_after_drop.clone();
        let watchdog = std::thread::spawn(move || {
            let after_drop = dropped_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            watchdog_after_drop.store(after_drop, Ordering::Release);
            watchdog_release.store(true, Ordering::Release);
        });
        drop(worker);
        let _ = dropped_tx.send(());
        finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        watchdog.join().unwrap();
        assert!(
            released_after_drop.load(Ordering::Acquire),
            "dropping the handle waited for the gated worker instead of a background reaper"
        );
    }
}

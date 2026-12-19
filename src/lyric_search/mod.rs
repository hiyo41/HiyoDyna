//! Find lyrics: a GPUI window on its own thread, bridged to the Island.
//!
//! The window searches the lyric providers for the playing track and hands a
//! chosen [`Selection`] back to the Island, which is woken with [`MESSAGE`].
//! The UI runs in a separate GPUI application (see [`ui`]) so the Island's
//! native message loop keeps its frame budget.

mod engine;
mod ui;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PostMessageW, WM_APP};

use crate::lyrics::Lyrics;
use crate::media::MediaSnapshot;

pub(crate) const MESSAGE: u32 = WM_APP + 43;

/// Lyrics chosen in the window, consumed by the Island.
pub(crate) struct Selection {
    pub(crate) key: String,
    pub(crate) generation: u64,
    pub(crate) lyrics: Arc<Lyrics>,
}

/// The playing track the window searches for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Track {
    pub(crate) key: String,
    pub(crate) generation: u64,
    pub(crate) title: String,
    pub(crate) artist: String,
}

impl Track {
    fn from_snapshot(snapshot: &MediaSnapshot) -> Self {
        Self {
            key: snapshot.key.clone(),
            generation: snapshot.generation,
            title: snapshot.title.clone(),
            artist: snapshot.artist.clone(),
        }
    }
}

/// Messages delivered to the GPUI thread.
pub(super) enum UiUpdate {
    Sync(Track),
    Focus,
    Accent([u8; 3]),
    Language,
    Quit,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

static OWNER: AtomicIsize = AtomicIsize::new(0);
static TO_UI: Mutex<Option<smol::channel::Sender<UiUpdate>>> = Mutex::new(None);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static SELECTIONS: Mutex<Vec<Selection>> = Mutex::new(Vec::new());

fn send(update: UiUpdate) {
    if let Some(sender) = lock(&TO_UI).as_ref() {
        let _ = sender.try_send(update);
    }
}

/// Opens the Find lyrics window for the given track.
pub(crate) fn show(owner: HWND, snapshot: &MediaSnapshot, accent: [u8; 3]) {
    let track = Track::from_snapshot(snapshot);
    OWNER.store(owner as isize, Ordering::Release);
    let mut worker = lock(&WORKER);
    if let Some(finished) = worker.take_if(|handle| handle.is_finished()) {
        let _ = finished.join();
    }
    if worker.is_some() {
        send(UiUpdate::Focus);
        send(UiUpdate::Sync(track));
        send(UiUpdate::Accent(accent));
        return;
    }
    let (sender, receiver) = smol::channel::unbounded();
    *lock(&TO_UI) = Some(sender);
    match std::thread::Builder::new()
        .name("find-lyrics-ui".into())
        .spawn(move || {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    VISIBLE.store(false, Ordering::Release);
                    *lock(&TO_UI) = None;
                }
            }
            let _reset = Reset;
            ui::run(track, accent, receiver);
        }) {
        Ok(handle) => *worker = Some(handle),
        Err(error) => {
            *lock(&TO_UI) = None;
            crate::report::trouble(&format!("could not start the Find lyrics UI: {error}"));
        }
    }
}

/// The playing track changed; the window follows it.
pub(crate) fn track_changed(snapshot: &MediaSnapshot) {
    send(UiUpdate::Sync(Track::from_snapshot(snapshot)));
}

pub(crate) fn refresh_language() {
    send(UiUpdate::Language);
}

pub(crate) fn refresh_accent(accent: [u8; 3]) {
    send(UiUpdate::Accent(accent));
}

pub(crate) fn is_visible() -> bool {
    VISIBLE.load(Ordering::Acquire)
}

pub(crate) fn is_animating() -> bool {
    // The window has its own GPUI thread and frame budget, so the Island no
    // longer yields frames to it.
    false
}

/// The window runs its own message loop; the Island has nothing to translate.
pub(crate) fn translate_message(_message: &MSG) -> bool {
    false
}

pub(crate) fn take_selections() -> Vec<Selection> {
    std::mem::take(&mut *lock(&SELECTIONS))
}

/// Queues a selection and wakes the Island.
pub(super) fn deliver(selection: Selection) {
    lock(&SELECTIONS).push(selection);
    let owner = OWNER.load(Ordering::Acquire) as HWND;
    if !owner.is_null() {
        // SAFETY: the Island window outlives this thread (shutdown runs before
        // it is destroyed) and the message carries no pointers.
        unsafe { PostMessageW(owner, MESSAGE, 0, 0) };
    }
}

/// Stops the Find lyrics UI thread. Called once when the Island is leaving.
pub(crate) fn shutdown() {
    send(UiUpdate::Quit);
    if let Some(worker) = lock(&WORKER).take() {
        let _ = worker.join();
    }
    *lock(&TO_UI) = None;
    VISIBLE.store(false, Ordering::Release);
}

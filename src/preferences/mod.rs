//! GPUI Settings window hosted on its own thread.
//!
//! The Island stays a native Win32 layered window on the main thread. This
//! module runs a small GPUI application on a worker thread and bridges it to
//! the Island: the UI sends [`TrayCommand`]s back (posted behind [`MESSAGE`]),
//! and the Island pushes [`Snapshot`]s forward.

mod app;
pub(crate) mod theme;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PostMessageW, WM_APP, WM_HOTKEY};

use crate::settings::Settings;
use crate::tray::TrayCommand;

/// Wakeup message the Settings thread posts to the Island after queueing
/// commands.
pub(crate) const MESSAGE: u32 = WM_APP + 42;

/// The Island state the Settings window renders.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Snapshot {
    pub(crate) settings: Settings,
    pub(crate) shortcut_available: bool,
    pub(crate) autostart: bool,
}

/// Messages delivered to the GPUI thread.
pub(crate) enum UiUpdate {
    /// The Island state changed.
    Sync(Snapshot),
    /// Bring an already-open window to the front.
    Focus,
    /// Registering the requested shortcut failed.
    ShortcutError,
    /// The Island swallowed a registered hotkey while capture was active.
    HotkeyChord { modifiers: u32, key: u32 },
    /// The application is exiting.
    Quit,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

static OWNER: AtomicIsize = AtomicIsize::new(0);
static COMMANDS: Mutex<Vec<TrayCommand>> = Mutex::new(Vec::new());
static TO_UI: Mutex<Option<smol::channel::Sender<UiUpdate>>> = Mutex::new(None);
static VISIBLE: AtomicBool = AtomicBool::new(false);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

fn snapshot(settings: &Settings, shortcut_available: bool) -> Snapshot {
    Snapshot {
        settings: *settings,
        shortcut_available,
        autostart: crate::autostart::is_enabled(),
    }
}

fn send(update: UiUpdate) {
    if let Some(sender) = lock(&TO_UI).as_ref() {
        let _ = sender.try_send(update);
    }
}

/// Queues a command for the Island and wakes its message loop.
pub(crate) fn command(command: TrayCommand) {
    lock(&COMMANDS).push(command);
    let owner = OWNER.load(Ordering::Acquire) as HWND;
    if !owner.is_null() {
        // SAFETY: the Island window outlives this thread (shutdown runs before
        // it is destroyed) and the message carries no pointers.
        unsafe { PostMessageW(owner, MESSAGE, 0, 0) };
    }
}

/// Opens the Settings window, starting its UI thread on first use.
pub(crate) fn show(
    owner: HWND,
    settings: &Settings,
    shortcut_available: bool,
) -> Result<(), String> {
    let snapshot = snapshot(settings, shortcut_available);
    OWNER.store(owner as isize, Ordering::Release);
    let mut worker = lock(&WORKER);
    if let Some(finished) = worker.take_if(|handle| handle.is_finished()) {
        let _ = finished.join();
    }
    if worker.is_some() {
        send(UiUpdate::Focus);
        send(UiUpdate::Sync(snapshot));
        return Ok(());
    }
    let (sender, receiver) = smol::channel::unbounded();
    *lock(&TO_UI) = Some(sender);
    let handle = std::thread::Builder::new()
        .name("settings-ui".into())
        .spawn(move || {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) {
                    VISIBLE.store(false, Ordering::Release);
                    CAPTURING.store(false, Ordering::Release);
                    *lock(&TO_UI) = None;
                }
            }
            let _reset = Reset;
            app::run(snapshot, receiver);
        })
        .map_err(|error| format!("Could not start the Settings UI: {error}"))?;
    *worker = Some(handle);
    Ok(())
}

/// Pushes the current Island state into the Settings window.
pub(crate) fn update(settings: &Settings, shortcut_available: bool) {
    send(UiUpdate::Sync(snapshot(settings, shortcut_available)));
}

pub(crate) fn take_commands() -> Vec<TrayCommand> {
    std::mem::take(&mut *lock(&COMMANDS))
}

pub(crate) fn is_visible() -> bool {
    VISIBLE.load(Ordering::Acquire)
}

pub(crate) fn capturing_shortcut() -> bool {
    CAPTURING.load(Ordering::Acquire)
}

pub(crate) fn shortcut_error() {
    send(UiUpdate::ShortcutError);
}

/// Forwards a registered hotkey to the Settings window while it captures a
/// shortcut; the Island owns the registration, so the key never reaches the
/// GPUI window as ordinary input.
pub(crate) fn translate_message(message: &MSG) -> bool {
    if !capturing_shortcut() || message.message != WM_HOTKEY {
        return false;
    }
    let chord = message.lParam as u32;
    send(UiUpdate::HotkeyChord {
        modifiers: chord & 0xffff,
        key: chord >> 16,
    });
    true
}

/// Stops the Settings UI thread. Called once when the Island is leaving.
pub(crate) fn shutdown() {
    send(UiUpdate::Quit);
    if let Some(worker) = lock(&WORKER).take() {
        let _ = worker.join();
    }
    *lock(&TO_UI) = None;
    VISIBLE.store(false, Ordering::Release);
    CAPTURING.store(false, Ordering::Release);
}

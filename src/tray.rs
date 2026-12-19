use crate::clock::ClockFormat;
use crate::settings::{
    AccentPreset, BouncePreset, DockAnchor, LyricsMode, MotionPreset, UpdateChannel,
};
use crate::tray_icon::TrayIcon;
use std::mem::size_of;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_WARNING, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::WM_APP;

pub(crate) const TRAY_CALLBACK_MESSAGE: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TrayCommand {
    Motion(MotionPreset),
    Bounce(BouncePreset),
    Shadow(bool),
    TopGap(f32),
    Dock(DockAnchor),
    TogglePassthrough,
    Clock(ClockFormat),
    Accent(AccentPreset),
    ShowSeconds(bool),
    FrameRate(crate::settings::FrameRate),
    Lyrics(LyricsMode),
    LyricOffset(i32),
    CompactLyrics(bool),
    Language(crate::i18n::Language),
    Shortcut(crate::hotkey::Shortcut),
    ClearLyricsCache,
    Update(UpdateChannel),
    ToggleAutostart,
    Restart,
    OpenSettingsFolder,
    Reset,
    Exit,
}

pub(crate) struct Tray {
    data: NOTIFYICONDATAW,
    _icon: TrayIcon,
}
impl Tray {
    pub fn create(hwnd: HWND, accent: AccentPreset) -> Result<Self, String> {
        let icon = TrayIcon::create(32, accent.bgra())
            .or_else(TrayIcon::system)
            .ok_or("could not create the tray icon")?;
        // SAFETY: zeroed NOTIFYICONDATAW is valid POD; cbSize and every field are set before each
        // Shell_NotifyIconW call.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        data.uCallbackMessage = TRAY_CALLBACK_MESSAGE;
        // SAFETY: handle() only reads the icon owned by `icon`, which lives in the Tray on success.
        data.hIcon = unsafe { icon.handle() };
        let tip: Vec<u16> = "HiyoDyna".encode_utf16().chain(Some(0)).collect();
        data.szTip[..tip.len()].copy_from_slice(&tip);
        // SAFETY: data is fully initialized above (cbSize, hwnd, icon, tip) for the synchronous call.
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
            let error = std::io::Error::last_os_error();
            return Err(format!("Shell_NotifyIconW(NIM_ADD) failed: {error}"));
        }
        Ok(Self { data, _icon: icon })
    }
    pub fn set_accent(&mut self, accent: AccentPreset) {
        let Some(icon) = TrayIcon::create(32, accent.bgra()) else {
            return;
        };
        let accepted = swap_icon(&mut self.data, &mut self._icon, icon, |data| {
            // SAFETY: data is this tray icon's initialized persistent NOTIFYICONDATAW.
            (unsafe { Shell_NotifyIconW(NIM_MODIFY, data) }) != 0
        });
        if !accepted {
            crate::debug_log::warning!(
                "tray",
                "could not update the tray icon: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    pub(crate) fn notify(&mut self, title: &str, text: &str, warning: bool) {
        self.data.uFlags = NIF_INFO;
        self.data.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
        copy_wide(&mut self.data.szInfoTitle, title);
        copy_wide(&mut self.data.szInfo, text);
        // SAFETY: data is this tray icon's initialized persistent NOTIFYICONDATAW.
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) } == 0 {
            crate::debug_log::warning!(
                "tray",
                "could not show the tray notification: {}",
                std::io::Error::last_os_error()
            );
        }
        self.data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    }
}
/// Swaps in `icon` only when the shell accepts it: the old icon stays
/// alive in a local until `modify` succeeds, and both the stored icon
/// and `data.hIcon` roll back on failure — the shell must never be left
/// referencing a destroyed HICON.
fn swap_icon(
    data: &mut NOTIFYICONDATAW,
    current: &mut TrayIcon,
    icon: TrayIcon,
    modify: impl FnOnce(&NOTIFYICONDATAW) -> bool,
) -> bool {
    let old = std::mem::replace(current, icon);
    // SAFETY: handle() only reads; both icons stay owned (current/old) for the whole swap.
    data.hIcon = unsafe { current.handle() };
    if modify(data) {
        true
    } else {
        // SAFETY: as above.
        data.hIcon = unsafe { old.handle() };
        *current = old;
        false
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: same persistent data; the shell identity (hwnd + uID) is unchanged since NIM_ADD.
        if unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) } == 0 {
            crate::debug_log::warning!(
                "tray",
                "could not remove the tray icon: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

fn copy_wide<const N: usize>(target: &mut [u16; N], text: &str) {
    target.fill(0);
    // Reserve the last slot for the NUL terminator: text that exactly fills
    // the buffer would otherwise leave the field unterminated.
    for (slot, value) in target[..N - 1].iter_mut().zip(text.encode_utf16()) {
        *slot = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swap_icon_keeps_old_icon_until_modify_succeeds() {
        // SAFETY: zeroed NOTIFYICONDATAW is valid POD; fields are set by swap_icon's caller path.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        let mut current = TrayIcon::system().expect("system tray icon");
        // SAFETY: handles are only read and compared here, never destroyed.
        let old_handle = unsafe { current.handle() };
        data.hIcon = old_handle;
        let replacement = TrayIcon::create(32, [10, 20, 30]).expect("replacement tray icon");
        // SAFETY: as above.
        let new_handle = unsafe { replacement.handle() };
        assert_ne!(old_handle as usize, new_handle as usize);
        assert!(!super::swap_icon(
            &mut data,
            &mut current,
            replacement,
            |_| false
        ));
        // SAFETY: as above.
        assert_eq!(unsafe { current.handle() } as usize, old_handle as usize);
        assert_eq!(data.hIcon as usize, old_handle as usize);
        let replacement = TrayIcon::create(32, [40, 50, 60]).expect("second tray icon");
        // SAFETY: as above.
        let new_handle = unsafe { replacement.handle() };
        assert!(super::swap_icon(
            &mut data,
            &mut current,
            replacement,
            |_| true
        ));
        // SAFETY: as above.
        assert_eq!(unsafe { current.handle() } as usize, new_handle as usize);
        assert_eq!(data.hIcon as usize, new_handle as usize);
    }
}

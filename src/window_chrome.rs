//! Shared native utility-window frame. Native child buttons retain keyboard/UIA behavior.

#[derive(Clone, Copy)]
pub(crate) struct ChromeOptions {
    pub resizable: bool,
    pub minimize: bool,
    /// Header-strip color the caption buttons sit on; their square face
    /// base is painted in it so no tray shows around the round pills.
    pub background: [u8; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Client,
    Caption,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy)]
pub(crate) struct HitFlags {
    pub resizable: bool,
    pub maximized: bool,
    pub child: bool,
}

fn hit_test(x: f32, y: f32, width: f32, height: f32, flags: HitFlags) -> Hit {
    let HitFlags {
        resizable,
        maximized,
        child,
    } = flags;
    if resizable && !maximized {
        let left = x < 6.0;
        let right = x >= width - 6.0;
        let top = y < 6.0;
        let bottom = y >= height - 6.0;
        match (left, right, top, bottom) {
            (true, _, true, _) => return Hit::TopLeft,
            (_, true, true, _) => return Hit::TopRight,
            (true, _, _, true) => return Hit::BottomLeft,
            (_, true, _, true) => return Hit::BottomRight,
            (true, _, _, _) => return Hit::Left,
            (_, true, _, _) => return Hit::Right,
            (_, _, true, _) => return Hit::Top,
            (_, _, _, true) => return Hit::Bottom,
            _ => {}
        }
    }
    if !child && (6.0..54.0).contains(&y) && x >= 6.0 && x < width - 112.0 {
        Hit::Caption
    } else {
        Hit::Client
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::canvas::{Canvas, Painter, Rect, WHITE};
    use crate::i18n::tr;
    use crate::native_ui::{self, ButtonStyle};
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, SetLastError, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_SELECTED};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    pub(crate) const MINIMIZE: i32 = 0x7f10;
    pub(crate) const MAXIMIZE: i32 = 0x7f11;
    pub(crate) const CLOSE: i32 = 0x7f12;
    pub(crate) const SUBCLASS: usize = 0x4844;
    /// Window property marking a window that already has chrome installed.
    const CHROME_INSTALLED_PROP: &str = "HiyoDynaChromeInstalled";
    const SET_ACCENT: u32 = WM_APP + 46;
    const SET_BACKGROUND: u32 = WM_APP + 47;
    // Undocumented messages UxTheme sends to paint the native caption/frame.
    const WM_NCUAHDRAWCAPTION: u32 = 0x00AE;
    const WM_NCUAHDRAWFRAME: u32 = 0x00AF;

    #[derive(Default)]
    struct Motion {
        restore: Option<RECT>,
        expanded: bool,
        resizing: bool,
    }

    struct Chrome {
        resizable: bool,
        minimize: bool,
        accent: Cell<[u8; 3]>,
        background: Cell<[u8; 3]>,
        painter: RefCell<Painter>,
        motion: RefCell<Motion>,
        return_focus: HWND,
        // The chrome lives on its window's UI thread (subclass proc,
        // RefCells); moving it to another thread would be unsound.
        _not_send: std::marker::PhantomData<*mut ()>,
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn expanded(hwnd: HWND) -> bool {
        // SAFETY: called on the UI thread that owns the window.
        unsafe { !GetPropW(hwnd, wide("HiyoDynaExpanded").as_ptr()).is_null() }
    }

    pub(crate) fn is_button(id: i32) -> bool {
        matches!(id, MINIMIZE | MAXIMIZE | CLOSE)
    }

    /// # Safety
    /// `hwnd` must be a live window without chrome already installed (double-install is rejected); on `Err` the caller must destroy the window.
    pub(crate) unsafe fn install(hwnd: HWND, options: ChromeOptions) -> Result<(), String> {
        let ChromeOptions {
            resizable,
            minimize,
            background,
        } = options;
        // SAFETY: hwnd is the caller's live utility window; the Chrome box's ownership passes to the
        // subclass refdata and is reclaimed in WM_NCDESTROY. Every failure after the subclass lands
        // rolls back completely (buttons destroyed, subclass removed, box reclaimed, original
        // styles restored), so an `Err` leaves the window exactly as it was found.
        unsafe {
            if !GetPropW(hwnd, wide(CHROME_INSTALLED_PROP).as_ptr()).is_null() {
                return Err("utility window chrome is already installed".into());
            }
            let scale = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let settings = crate::settings::Settings::load();
            let chrome = Box::new(Chrome {
                resizable,
                minimize,
                accent: Cell::new(settings.accent_bgra()),
                background: Cell::new(background),
                painter: RefCell::new(Painter::new(scale)?),
                motion: RefCell::new(Motion::default()),
                return_focus: windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus(),
                _not_send: std::marker::PhantomData,
            });
            let ptr = Box::into_raw(chrome);
            if SetWindowSubclass(hwnd, Some(frame_proc), SUBCLASS, ptr as usize) == 0 {
                drop(Box::from_raw(ptr));
                return Err("Could not create utility window chrome".into());
            }
            // The marker doubles as the test seam's handle lookup: its value
            // is the Chrome allocation, removed again in WM_NCDESTROY.
            SetPropW(hwnd, wide(CHROME_INSTALLED_PROP).as_ptr(), ptr as *mut _);
            let original_ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let original_style = GetWindowLongW(hwnd, GWL_STYLE);
            let fail = |created: &[HWND]| {
                for button in created {
                    DestroyWindow(*button);
                }
                RemovePropW(hwnd, wide(CHROME_INSTALLED_PROP).as_ptr());
                RemoveWindowSubclass(hwnd, Some(frame_proc), SUBCLASS);
                drop(Box::from_raw(ptr));
                SetWindowLongW(hwnd, GWL_EXSTYLE, original_ex);
                SetWindowLongW(hwnd, GWL_STYLE, original_style);
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            };
            native_ui::style_window(hwnd);
            SetLastError(0);
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            if ex == 0 && GetLastError() != 0 {
                fail(&[]);
                return Err("Could not read utility window styles".into());
            }
            SetLastError(0);
            if SetWindowLongW(
                hwnd,
                GWL_EXSTYLE,
                ((ex & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW) as i32,
            ) == 0
                && GetLastError() != 0
            {
                fail(&[]);
                return Err("Could not style utility window".into());
            }
            SetLastError(0);
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style == 0 && GetLastError() != 0 {
                fail(&[]);
                return Err("Could not read utility window styles".into());
            }
            let mut style = (style & !(WS_CAPTION | WS_MINIMIZEBOX | WS_MAXIMIZEBOX)) | WS_POPUP;
            // Keep the box style for real minimize support, including the
            // system menu and Win+Down, not only the custom title button.
            style |= if minimize { WS_MINIMIZEBOX } else { 0 };
            style |= if resizable { WS_MAXIMIZEBOX } else { 0 };
            SetLastError(0);
            if SetWindowLongW(hwnd, GWL_STYLE, style as i32) == 0 && GetLastError() != 0 {
                fail(&[]);
                return Err("Could not style utility window".into());
            }
            let mut created: Vec<HWND> = Vec::new();
            for (id, enabled) in [(MINIMIZE, minimize), (MAXIMIZE, resizable), (CLOSE, true)] {
                if !enabled {
                    continue;
                }
                #[cfg(test)]
                let button = if FAIL_BUTTON_FOR.load(std::sync::atomic::Ordering::SeqCst)
                    == hwnd as usize
                    && FAIL_BUTTON_FOR.swap(0, std::sync::atomic::Ordering::SeqCst) == hwnd as usize
                {
                    null_mut()
                } else {
                    CreateWindowExW(
                        0,
                        wide("BUTTON").as_ptr(),
                        null(),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                        0,
                        0,
                        1,
                        1,
                        hwnd,
                        id as usize as *mut _,
                        null_mut(),
                        null(),
                    )
                };
                #[cfg(not(test))]
                let button = CreateWindowExW(
                    0,
                    wide("BUTTON").as_ptr(),
                    null(),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW as u32,
                    0,
                    0,
                    1,
                    1,
                    hwnd,
                    id as usize as *mut _,
                    null_mut(),
                    null(),
                );
                if button.is_null() {
                    fail(&created);
                    return Err("Could not create utility title controls".into());
                }
                created.push(button);
                SetWindowSubclass(button, Some(native_ui::hover_proc), 2, 0);
            }
            refresh(hwnd);
            SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
            Ok(())
        }
    }

    /// Test seam: makes the next title-button creation in `install` fail
    /// for one specific window (tests run in parallel, so a bare flag
    /// would be consumed by an unrelated test's install).
    #[cfg(test)]
    static FAIL_BUTTON_FOR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[cfg(test)]
    pub(crate) fn arm_button_failure_for_test(hwnd: HWND) {
        FAIL_BUTTON_FOR.store(hwnd as usize, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) unsafe fn chrome_ptr_for_test(hwnd: HWND) -> usize {
        // SAFETY: callers pass a chrome-installed live window; install
        // stored the Chrome pointer as the marker property's value.
        unsafe { GetPropW(hwnd, wide(CHROME_INSTALLED_PROP).as_ptr()) as usize }
    }

    #[cfg(test)]
    pub(crate) unsafe fn toggle_for_test(hwnd: HWND, chrome: usize) -> bool {
        // SAFETY: callers pass the installed chrome pointer for a live window.
        unsafe {
            let chrome = &*(chrome as *const Chrome);
            toggle(hwnd, chrome);
            chrome.motion.borrow().expanded
        }
    }

    /// # Safety
    /// `hwnd` must be a window with chrome installed by `install`.
    pub(crate) unsafe fn set_accent(hwnd: HWND, accent: [u8; 3]) {
        // SAFETY: the dialog's subclass receives this synchronously on its UI
        // thread. Avoid GetWindowSubclass, absent from older common controls.
        unsafe {
            SendMessageW(
                hwnd,
                SET_ACCENT,
                u32::from_le_bytes([accent[0], accent[1], accent[2], 0]) as usize,
                0,
            );
        }
    }

    /// # Safety
    /// `hwnd` must have chrome installed; missing buttons are tolerated.
    pub(crate) unsafe fn refresh(hwnd: HWND) {
        // SAFETY: buttons are the named child controls created by install(); null buttons are skipped
        // in the loop.
        unsafe {
            for (id, name) in [
                (MINIMIZE, "Minimize"),
                (
                    MAXIMIZE,
                    if GetPropW(hwnd, wide("HiyoDynaExpanded").as_ptr()).is_null() {
                        "Expand"
                    } else {
                        "Restore"
                    },
                ),
                (CLOSE, "Close"),
            ] {
                let button = GetDlgItem(hwnd, id);
                if !button.is_null() {
                    SetWindowTextW(button, wide(tr(name)).as_ptr());
                    InvalidateRect(button, null(), 0);
                    // Owner-draw buttons paint through the parent's WM_DRAWITEM;
                    // posted paint messages are starved by frame messages, so
                    // the button would otherwise stay at its default light face.
                    UpdateWindow(button);
                }
            }
        }
    }

    unsafe fn arrange(hwnd: HWND, chrome: &Chrome) {
        // SAFETY: hwnd is the live utility window; region ownership transfers only on SetWindowRgn
        // success below.
        unsafe {
            let scale = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let mut rect = RECT::default();
            if GetClientRect(hwnd, &mut rect) == 0 {
                return;
            }
            let mut right = rect.right as f32 / scale - 12.0;
            for (id, present) in [
                (CLOSE, true),
                (MAXIMIZE, chrome.resizable),
                (MINIMIZE, chrome.minimize),
            ] {
                if !present {
                    continue;
                }
                right -= 32.0;
                let button = GetDlgItem(hwnd, id);
                if !button.is_null() {
                    SetWindowPos(
                        button,
                        null_mut(),
                        (right * scale).round() as i32,
                        (14.0 * scale).round() as i32,
                        (32.0 * scale).round() as i32,
                        (30.0 * scale).round() as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            // Utility windows have square corners: clear any window region
            // (an expanded window filling the work area needs none either).
            SetWindowRgn(hwnd, null_mut(), 1);
            // Refresh (synchronous UpdateWindow per title button) is skipped
            // mid-drag: arranging the buttons is enough while the modal
            // sizing loop owns the frame. WM_EXITSIZEMOVE refreshes for real.
            if !chrome.motion.borrow().resizing {
                refresh(hwnd);
            }
        }
    }

    pub(crate) unsafe extern "system" fn frame_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        data: usize,
    ) -> LRESULT {
        // SAFETY: data is the Chrome pointer installed by install(); WM_NCDESTROY reclaims it before
        // default processing.
        unsafe {
            if data == 0 {
                // Forming a reference from a null refdata would be UB even
                // for fall-through arms; without chrome there is no frame.
                return DefSubclassProc(hwnd, message, wparam, lparam);
            }
            if message == WM_NCDESTROY {
                // Own the allocation before the final default processing and
                // free it only after every field has been copied out.
                let chrome = Box::from_raw(data as *mut Chrome);
                let owner = GetWindow(hwnd, GW_OWNER);
                let restore_focus = GetForegroundWindow() == hwnd
                    && !owner.is_null()
                    && IsWindow(owner) != 0
                    && IsWindowVisible(owner) != 0
                    && GetWindowLongW(owner, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE == 0;
                let focus = chrome.return_focus;
                RemovePropW(hwnd, wide("HiyoDynaExpanded").as_ptr());
                RemovePropW(hwnd, wide(CHROME_INSTALLED_PROP).as_ptr());
                RemoveWindowSubclass(hwnd, Some(frame_proc), SUBCLASS);
                drop(chrome);
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                if restore_focus {
                    SetForegroundWindow(owner);
                    if IsWindow(focus) != 0 && (focus == owner || IsChild(owner, focus) != 0) {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(focus);
                    }
                }
                return result;
            }
            let chrome = &*(data as *const Chrome);
            match message {
                SET_ACCENT => {
                    let color = (wparam as u32).to_le_bytes();
                    chrome.accent.set([color[0], color[1], color[2]]);
                    refresh(hwnd);
                    0
                }
                SET_BACKGROUND => {
                    let color = (wparam as u32).to_le_bytes();
                    chrome.background.set([color[0], color[1], color[2]]);
                    refresh(hwnd);
                    0
                }
                WM_NCCALCSIZE => {
                    if IsZoomed(hwnd) != 0 && lparam != 0 {
                        let rect = if wparam != 0 {
                            &mut (*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc[0]
                        } else {
                            &mut *(lparam as *mut RECT)
                        };
                        let mut info = MONITORINFO {
                            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                            ..Default::default()
                        };
                        if GetMonitorInfoW(
                            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                            &mut info,
                        ) != 0
                        {
                            rect.left = rect.left.max(info.rcWork.left);
                            rect.top = rect.top.max(info.rcWork.top);
                            rect.right = rect.right.min(info.rcWork.right);
                            rect.bottom = rect.bottom.min(info.rcWork.bottom);
                        }
                    }
                    0
                }
                WM_NCHITTEST => {
                    let mut point = POINT {
                        x: lparam as u16 as i16 as i32,
                        y: (lparam >> 16) as u16 as i16 as i32,
                    };
                    ScreenToClient(hwnd, &mut point);
                    let mut rect = RECT::default();
                    GetClientRect(hwnd, &mut rect);
                    let scale =
                        windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                    let child = ChildWindowFromPointEx(hwnd, point, CWP_SKIPINVISIBLE);
                    (match hit_test(
                        point.x as f32 / scale,
                        point.y as f32 / scale,
                        rect.right as f32 / scale,
                        rect.bottom as f32 / scale,
                        HitFlags {
                            resizable: chrome.resizable,
                            maximized: expanded(hwnd),
                            child: !child.is_null() && child != hwnd,
                        },
                    ) {
                        Hit::Client => HTCLIENT,
                        Hit::Caption => HTCAPTION,
                        Hit::Left => HTLEFT,
                        Hit::Right => HTRIGHT,
                        Hit::Top => HTTOP,
                        Hit::Bottom => HTBOTTOM,
                        Hit::TopLeft => HTTOPLEFT,
                        Hit::TopRight => HTTOPRIGHT,
                        Hit::BottomLeft => HTBOTTOMLEFT,
                        Hit::BottomRight => HTBOTTOMRIGHT,
                    }) as isize
                }
                WM_NCLBUTTONDBLCLK if wparam == HTCAPTION as usize && !chrome.resizable => 0,
                WM_COMMAND if is_button((wparam & 0xffff) as i32) => {
                    if (wparam & 0xffff) as i32 == MAXIMIZE {
                        toggle(hwnd, chrome);
                        return 0;
                    }
                    let command = match (wparam & 0xffff) as i32 {
                        MINIMIZE => SC_MINIMIZE,
                        _ => SC_CLOSE,
                    };
                    PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0);
                    0
                }
                WM_DRAWITEM
                    if lparam != 0
                        && is_button((*(lparam as *const DRAWITEMSTRUCT)).CtlID as i32) =>
                {
                    let item = &*(lparam as *const DRAWITEMSTRUCT);
                    let size = (
                        item.rcItem.right.saturating_sub(item.rcItem.left).max(0) as u32,
                        item.rcItem.bottom.saturating_sub(item.rcItem.top).max(0) as u32,
                    );
                    let mut pixels = vec![0; (size.0 as usize) * (size.1 as usize) * 4];
                    let hovered = native_ui::pointer_inside(item.hwndItem);
                    {
                        let mut painter = chrome.painter.borrow_mut();
                        let mut c = Canvas::new(&mut pixels, size, &mut painter);
                        native_ui::button(
                            &mut c,
                            "",
                            ButtonStyle {
                                // No focus decoration on chrome buttons:
                                // the shared style's accent pill (and a
                                // stroke ring alike) read as a glitch oval
                                // or rectangle frame around the round
                                // button. Hover/press states still show.
                                focused: false,
                                pressed: item.itemState & ODS_SELECTED != 0,
                                hovered,
                                accent: chrome.accent.get(),
                                // Base matches the host header strip so no
                                // square tray shows; the pill steps one
                                // tone up from a SURFACE strip (BG hosts
                                // keep the stepped SURFACE pill).
                                background: chrome.background.get(),
                                fill: if chrome.background.get() == crate::theme::SURFACE {
                                    crate::theme::SURFACE_RAISED
                                } else {
                                    crate::theme::SURFACE
                                },
                                ..Default::default()
                            },
                        );
                        let center = (c.clip.w * 0.5, c.clip.h * 0.5);
                        let r = Rect::new(center.0 - 4.0, center.1 - 4.0, 8.0, 8.0);
                        match item.CtlID as i32 {
                            MINIMIZE => {
                                c.rect(Rect::new(r.x, center.1 - 0.5, 8.0, 1.0), 0.0, WHITE, 1.0)
                            }
                            MAXIMIZE => {
                                if expanded(hwnd) {
                                    c.rect(
                                        Rect::new(r.x + 2.0, r.y - 2.0, 8.0, 1.0),
                                        0.0,
                                        WHITE,
                                        1.0,
                                    );
                                }
                                for edge in [
                                    Rect::new(r.x, r.y, 8.0, 1.0),
                                    Rect::new(r.x, r.y + 7.0, 8.0, 1.0),
                                    Rect::new(r.x, r.y, 1.0, 8.0),
                                    Rect::new(r.x + 7.0, r.y, 1.0, 8.0),
                                ] {
                                    c.rect(edge, 0.0, WHITE, 1.0);
                                }
                            }
                            _ => {
                                for i in 0..9 {
                                    let p = i as f32;
                                    for x in [r.x + p, r.x + 8.0 - p] {
                                        c.rect(Rect::new(x, r.y + p, 1.2, 1.2), 0.6, WHITE, 1.0);
                                    }
                                }
                            }
                        }
                    }
                    native_ui::blit(item.hDC, &pixels, size);
                    1
                }
                WM_ENTERSIZEMOVE => {
                    chrome.motion.borrow_mut().resizing = true;
                    0
                }
                WM_EXITSIZEMOVE => {
                    chrome.motion.borrow_mut().resizing = false;
                    arrange(hwnd, chrome);
                    0
                }
                WM_SIZE => {
                    arrange(hwnd, chrome);
                    DefSubclassProc(hwnd, message, wparam, lparam)
                }
                // The frame is fully custom: never let the native non-client
                // paint run, or an inactive window shows a white edge on
                // Windows 10 despite WM_NCCALCSIZE returning zero. While
                // minimized the message still goes to the default proc.
                WM_NCACTIVATE => {
                    if IsIconic(hwnd) != 0 {
                        DefSubclassProc(hwnd, message, wparam, lparam)
                    } else {
                        1
                    }
                }
                WM_NCPAINT | WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => 0,
                WM_SYSCOMMAND if (wparam as u32 & 0xfff0) == SC_RESTORE && IsIconic(hwnd) != 0 => {
                    DefSubclassProc(hwnd, message, wparam, lparam)
                }
                WM_SYSCOMMAND
                    if (wparam as u32 & 0xfff0) == SC_MAXIMIZE
                        || (wparam as u32 & 0xfff0) == SC_RESTORE =>
                {
                    toggle(hwnd, chrome);
                    0
                }
                WM_SYSCOMMAND if (wparam as u32 & 0xfff0) == SC_MINIMIZE && !chrome.minimize => 0,
                WM_DPICHANGED => {
                    let scale = (wparam & 0xffff).max(96) as f32 / 96.0;
                    if let Ok(painter) = Painter::new(scale) {
                        *chrome.painter.borrow_mut() = painter;
                    }
                    DefSubclassProc(hwnd, message, wparam, lparam)
                }
                WM_GETMINMAXINFO => {
                    let result = DefSubclassProc(hwnd, message, wparam, lparam);
                    let mut info = MONITORINFO {
                        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                        ..Default::default()
                    };
                    if lparam != 0
                        && GetMonitorInfoW(
                            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                            &mut info,
                        ) != 0
                    {
                        let bounds = &mut *(lparam as *mut MINMAXINFO);
                        bounds.ptMaxPosition = POINT {
                            x: info.rcWork.left - info.rcMonitor.left,
                            y: info.rcWork.top - info.rcMonitor.top,
                        };
                        bounds.ptMaxSize = POINT {
                            x: info.rcWork.right - info.rcWork.left,
                            y: info.rcWork.bottom - info.rcWork.top,
                        };
                        bounds.ptMinTrackSize.x = bounds.ptMinTrackSize.x.min(bounds.ptMaxSize.x);
                        bounds.ptMinTrackSize.y = bounds.ptMinTrackSize.y.min(bounds.ptMaxSize.y);
                    }
                    result
                }
                _ => DefSubclassProc(hwnd, message, wparam, lparam),
            }
        }
    }

    unsafe fn toggle(hwnd: HWND, chrome: &Chrome) {
        // SAFETY: chrome is the installed Chrome for this live window; the motion borrow ends before
        // SetWindowPos below. State flips tentatively and rolls back when
        // the move fails, so the property and `expanded` never claim a
        // geometry the window did not actually take.
        unsafe {
            if !chrome.resizable {
                return;
            }
            let mut current = RECT::default();
            GetWindowRect(hwnd, &mut current);
            let work = crate::island_surface::work_area(current);
            // What a failed SetWindowPos must undo.
            enum Rollback {
                Expand { captured: bool },
                Collapse { restore: RECT },
            }
            let (to, rollback) = {
                let mut motion = chrome.motion.borrow_mut();
                if motion.expanded {
                    motion.expanded = false;
                    RemovePropW(hwnd, wide("HiyoDynaExpanded").as_ptr());
                    let restore = motion.restore.take().unwrap_or(current);
                    (
                        crate::island_surface::fit_rect(restore, work),
                        Rollback::Collapse { restore },
                    )
                } else {
                    motion.expanded = true;
                    // A reversal reuses the original rectangle. Only a new
                    // expansion after a settled restore captures a new one.
                    let captured = motion.restore.is_none();
                    if captured {
                        motion.restore = Some(current);
                    }
                    SetPropW(
                        hwnd,
                        wide("HiyoDynaExpanded").as_ptr(),
                        std::ptr::dangling_mut(),
                    );
                    // Expanded means the full work area, matching a maximized
                    // native window on the destination monitor.
                    (work, Rollback::Expand { captured })
                }
            };
            if SetWindowPos(
                hwnd,
                null_mut(),
                to.left,
                to.top,
                to.right - to.left,
                to.bottom - to.top,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS,
            ) == 0
            {
                let mut motion = chrome.motion.borrow_mut();
                match rollback {
                    Rollback::Expand { captured } => {
                        motion.expanded = false;
                        if captured {
                            motion.restore = None;
                        }
                        RemovePropW(hwnd, wide("HiyoDynaExpanded").as_ptr());
                    }
                    Rollback::Collapse { restore } => {
                        motion.expanded = true;
                        motion.restore = Some(restore);
                        SetPropW(
                            hwnd,
                            wide("HiyoDynaExpanded").as_ptr(),
                            std::ptr::dangling_mut(),
                        );
                    }
                }
                return;
            }
            crate::debug_log::log(
                "window",
                &format!("chrome toggle expanded={}", chrome.motion.borrow().expanded),
            );
            refresh(hwnd);
        }
    }
}

#[cfg(windows)]
pub(crate) use native::{install, is_button, refresh, set_accent};

#[cfg(all(windows, test))]
pub(crate) use native::{
    CLOSE, MAXIMIZE, MINIMIZE, SUBCLASS, arm_button_failure_for_test, chrome_ptr_for_test,
    frame_proc, toggle_for_test,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_restore_unminimizes_without_expanding_the_tool_window() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        struct Window(windows_sys::Win32::Foundation::HWND);
        impl Drop for Window {
            fn drop(&mut self) {
                // SAFETY: the fixture owns this window and all its children.
                unsafe { DestroyWindow(self.0) };
            }
        }
        // SAFETY: the fixture stays offscreen and is shown without activation.
        unsafe {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let window = Window(CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                500,
                400,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            ));
            assert!(!window.0.is_null());
            install(
                window.0,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: true,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            ShowWindow(window.0, SW_SHOWMINNOACTIVE);
            assert_ne!(IsIconic(window.0), 0, "the fixture must be minimized");
            SendMessageW(window.0, WM_SYSCOMMAND, SC_RESTORE as usize, 0);
            assert_eq!(
                IsIconic(window.0),
                0,
                "Restore must unminimize the tool window"
            );
            assert_eq!(
                SendMessageW(window.0, WM_NCACTIVATE, 0, 0),
                1,
                "deactivation must not repaint a native non-client frame"
            );
            let property: Vec<u16> = "HiyoDynaExpanded\0".encode_utf16().collect();
            assert!(
                GetPropW(window.0, property.as_ptr()).is_null(),
                "restoring from minimize must retain the normal size"
            );
        }
    }

    #[test]
    #[ignore = "Creates native tool hosts and checks real child controls; run serially"]
    fn utility_frame_keeps_native_edit_and_requested_minimize() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let owner = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                148,
                40,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            let host = CreateWindowExW(
                WS_EX_APPWINDOW,
                wide("STATIC").as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                500,
                400,
                owner,
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!host.is_null());
            install(
                host,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: true,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            let edit = CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide("Retained input").as_ptr(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                24,
                72,
                200,
                28,
                host,
                31usize as *mut _,
                null_mut(),
                null(),
            );
            let ex = GetWindowLongW(host, GWL_EXSTYLE) as u32;
            assert_eq!(
                ex & WS_EX_APPWINDOW,
                0,
                "an Island tool must not request a taskbar entry"
            );
            assert_ne!(ex & WS_EX_TOOLWINDOW, 0);
            assert_eq!(GetWindow(host, GW_OWNER), owner);
            assert!(!GetDlgItem(host, MINIMIZE).is_null());
            assert_ne!(GetWindowLongW(host, GWL_STYLE) as u32 & WS_MINIMIZEBOX, 0);
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            let mut text = [0u16; 64];
            let len = GetWindowTextW(edit, text.as_mut_ptr(), text.len() as i32);
            assert_eq!(
                String::from_utf16_lossy(&text[..len as usize]),
                "Retained input"
            );
            assert_eq!(GetParent(edit), host);
            let mut rect = windows_sys::Win32::Foundation::RECT::default();
            GetWindowRect(host, &mut rect);
            assert_eq!(
                (
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top
                ),
                (100, 100, 500, 400)
            );
            DestroyWindow(host);
            DestroyWindow(owner);
        }
    }

    #[test]
    #[ignore = "Creates a native utility host and toggles real expand/restore transitions; run serially"]
    fn expand_restore_returns_the_original_rectangle() {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::Foundation::{HWND, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let host = CreateWindowExW(
                0,
                wide("STATIC").as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                120,
                120,
                500,
                400,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!host.is_null());
            struct Cleanup(HWND);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    unsafe { DestroyWindow(self.0) };
                }
            }
            let _cleanup = Cleanup(host);
            install(
                host,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: false,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            let original = RECT {
                left: 120,
                top: 120,
                right: 620,
                bottom: 520,
            };
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            let mut restored = RECT::default();
            GetWindowRect(host, &mut restored);
            assert_eq!(
                (restored.left, restored.top, restored.right, restored.bottom,),
                (original.left, original.top, original.right, original.bottom),
                "a restore must return the rectangle captured at expansion"
            );
            SetWindowPos(
                host,
                null_mut(),
                200,
                140,
                500,
                400,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            SendMessageW(host, WM_COMMAND, MAXIMIZE as usize, 0);
            GetWindowRect(host, &mut restored);
            assert_eq!(
                (restored.left, restored.top, restored.right, restored.bottom,),
                (200, 140, 700, 540),
                "a settled restore must clear the old rectangle for the next expansion"
            );
        }
    }

    #[test]
    fn frame_hit_targets_leave_title_buttons_and_body_interactive() {
        assert_eq!(
            hit_test(
                50.0,
                20.0,
                500.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::Caption
        );
        assert_eq!(
            hit_test(
                480.0,
                25.0,
                500.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::Client
        );
        assert_eq!(
            hit_test(
                150.0,
                200.0,
                500.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::Client
        );
        assert_eq!(
            hit_test(
                2.0,
                2.0,
                500.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::TopLeft
        );
        assert_eq!(
            hit_test(
                498.0,
                398.0,
                500.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::BottomRight
        );
    }

    #[test]
    fn fixed_and_maximized_frames_never_report_resize_edges() {
        for (resizable, maximized) in [(false, false), (true, true)] {
            assert_eq!(
                hit_test(
                    2.0,
                    200.0,
                    500.0,
                    400.0,
                    HitFlags {
                        resizable,
                        maximized,
                        child: false
                    }
                ),
                Hit::Client
            );
            assert_eq!(
                hit_test(
                    200.0,
                    398.0,
                    500.0,
                    400.0,
                    HitFlags {
                        resizable,
                        maximized,
                        child: false
                    }
                ),
                Hit::Client
            );
        }
    }

    #[test]
    fn header_children_are_interactive_inside_the_caption() {
        assert_eq!(
            hit_test(
                220.0,
                25.0,
                360.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: true
                }
            ),
            Hit::Client
        );
        assert_eq!(
            hit_test(
                220.0,
                25.0,
                360.0,
                400.0,
                HitFlags {
                    resizable: true,
                    maximized: false,
                    child: false
                }
            ),
            Hit::Caption
        );
    }

    #[cfg(windows)]
    fn fixture_window() -> windows_sys::Win32::Foundation::HWND {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // SAFETY: the fixture window is created offscreen and destroyed by the caller.
        unsafe {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                500,
                400,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        }
    }

    #[test]
    fn frame_proc_with_null_data_is_safe() {
        use windows_sys::Win32::UI::Controls::DRAWITEMSTRUCT;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // SAFETY: the fixture window is live for the call; the crafted
        // DRAWITEMSTRUCT names a real button id, so the pre-guard code
        // would dereference the null Chrome through the painter.
        unsafe {
            let window = fixture_window();
            assert!(!window.is_null());
            install(
                window,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: true,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            let item = DRAWITEMSTRUCT {
                CtlID: MINIMIZE as u32,
                ..Default::default()
            };
            let _ = frame_proc(
                window,
                WM_DRAWITEM,
                0,
                &item as *const DRAWITEMSTRUCT as isize,
                SUBCLASS,
                0,
            );
            assert_ne!(IsWindow(window), 0, "null refdata must not crash the proc");
            DestroyWindow(window);
        }
    }

    #[test]
    fn toggle_failure_rolls_back_expanded_state() {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // SAFETY: fixture windows are live; the destroyed handle is only
        // passed to failing Win32 calls that tolerate invalid handles.
        unsafe {
            let window = fixture_window();
            assert!(!window.is_null());
            install(
                window,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: true,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            let chrome = chrome_ptr_for_test(window);
            assert_ne!(chrome, 0, "installed chrome must be discoverable");
            assert!(
                toggle_for_test(window, chrome),
                "a successful move expands the chrome"
            );

            let dead = fixture_window();
            assert!(!dead.is_null());
            DestroyWindow(dead);
            assert!(
                toggle_for_test(dead, chrome),
                "a failed move must roll back to the expanded state"
            );
            assert!(
                !toggle_for_test(window, chrome),
                "the live window still toggles back afterwards"
            );
            DestroyWindow(window);
        }
    }

    #[test]
    fn install_failure_leaves_no_subclass() {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        // SAFETY: fixture window is live; the failure seam only forces the
        // button-creation failure branch inside install.
        unsafe {
            let window = fixture_window();
            assert!(!window.is_null());
            let original_style = GetWindowLongW(window, GWL_STYLE);
            arm_button_failure_for_test(window);
            assert!(
                install(
                    window,
                    crate::window_chrome::ChromeOptions {
                        resizable: true,
                        minimize: true,
                        background: crate::theme::BG,
                    }
                )
                .is_err(),
                "forced button failure must fail the install"
            );
            let marker: Vec<u16> = "HiyoDynaChromeInstalled\0".encode_utf16().collect();
            assert!(
                GetPropW(window, marker.as_ptr()).is_null(),
                "a failed install must leave no chrome marker (hence no subclass) behind"
            );
            assert_eq!(
                GetWindowLongW(window, GWL_STYLE),
                original_style,
                "a failed install must restore the original styles"
            );
            assert!(
                GetDlgItem(window, CLOSE).is_null(),
                "a failed install must destroy buttons it created"
            );
            install(
                window,
                crate::window_chrome::ChromeOptions {
                    resizable: true,
                    minimize: true,
                    background: crate::theme::BG,
                },
            )
            .unwrap();
            assert!(
                install(
                    window,
                    crate::window_chrome::ChromeOptions {
                        resizable: true,
                        minimize: true,
                        background: crate::theme::BG,
                    }
                )
                .is_err(),
                "double-install must be rejected while chrome is present"
            );
            DestroyWindow(window);
        }
    }
}

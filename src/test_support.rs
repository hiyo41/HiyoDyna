//! Shared helpers for native-window tests: window capture and synthetic keyboard state.

#![cfg(all(test, windows))]
// Test-only helpers: a failed unwrap is already the test's own failure report.
#![allow(clippy::unwrap_used)]

use std::mem::size_of;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    CreateRectRgn, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetWindowRgn,
    PtInRegion, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetClientRect, GetWindowLongPtrW, GetWindowRect, WS_EX_LAYERED,
};

/// Saves a window's client area as a PNG for visual inspection.
///
/// # Safety
/// `hwnd` must be a live window owned by the calling thread.
pub(crate) unsafe fn save_window(hwnd: HWND, path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    // SAFETY: hwnd is live and owned by this thread (caller contract).
    let (pixels, w, h) = unsafe { capture_window(hwnd) };
    image::save_buffer(path, &pixels, w, h, image::ColorType::Rgba8).unwrap();
}

/// Reads a window's client area as top-down RGBA, with desktop pixels outside a
/// rounded window region cleared.
///
/// # Safety
/// `hwnd` must be a live window owned by the calling thread.
pub(crate) unsafe fn capture_window(hwnd: HWND) -> (Vec<u8>, u32, u32) {
    unsafe {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let w = rect.right as u32;
        let h = rect.bottom as u32;
        // Read ordinary windows from their drawing surface so an unrelated
        // desktop overlay cannot corrupt an immediate-frame comparison.
        // Layered windows require desktop capture instead.
        let layered = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_LAYERED != 0;
        let mut origin = POINT::default();
        windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin);
        let source_window = if layered { null_mut() } else { hwnd };
        let source = GetDC(source_window);
        let dc = CreateCompatibleDC(source);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = null_mut();
        let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        assert!(!bitmap.is_null(), "the capture DIB must be created");
        let previous = SelectObject(dc, bitmap);
        assert_ne!(
            BitBlt(
                dc,
                0,
                0,
                w as i32,
                h as i32,
                source,
                if layered { origin.x } else { 0 },
                if layered { origin.y } else { 0 },
                SRCCOPY
            ),
            0,
            "the window pixels must be copied into the capture DIB"
        );
        GdiFlush();
        let mut pixels =
            std::slice::from_raw_parts(bits.cast::<u8>(), w as usize * h as usize * 4).to_vec();
        for p in pixels.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        // The rounded region exposes desktop pixels in its corners. They
        // are not part of the application and may change between captures.
        let region = CreateRectRgn(0, 0, 0, 0);
        if GetWindowRgn(hwnd, region) > 0 {
            let mut window = RECT::default();
            GetWindowRect(hwnd, &mut window);
            for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = index as i32 % w as i32 + origin.x - window.left;
                let y = index as i32 / w as i32 + origin.y - window.top;
                if PtInRegion(region, x, y) == 0 {
                    *pixel = [0; 4];
                }
            }
        }
        DeleteObject(region);
        SelectObject(dc, previous);
        DeleteObject(bitmap);
        DeleteDC(dc);
        ReleaseDC(source_window, source);
        (pixels, w, h)
    }
}

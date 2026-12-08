use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::null;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
use windows_sys::Win32::Networking::WinInet::{
    ERROR_HTTP_HEADER_NOT_FOUND, HTTP_QUERY_FLAG_NUMBER, HTTP_QUERY_LOCATION,
    HTTP_QUERY_STATUS_CODE, HttpQueryInfoW, INTERNET_FLAG_NO_AUTO_REDIRECT,
    INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_NO_UI, INTERNET_FLAG_RELOAD, INTERNET_FLAG_SECURE,
    INTERNET_OPEN_TYPE_PRECONFIG, INTERNET_OPTION_CONNECT_TIMEOUT, INTERNET_OPTION_RECEIVE_TIMEOUT,
    INTERNET_OPTION_SEND_TIMEOUT, InternetCloseHandle, InternetCombineUrlW, InternetOpenUrlW,
    InternetOpenW, InternetReadFile, InternetSetOptionW,
};

const USER_AGENT: &str = concat!("HiyoDyna/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT_MILLISECONDS: u32 = 10_000;
const RECEIVE_TIMEOUT_MILLISECONDS: u32 = 30_000;
const SEND_TIMEOUT_MILLISECONDS: u32 = 30_000;
/// Whole-request budget. The per-read receive timeout resets on every chunk,
/// so without a total cap a dribbling server could pin the update worker
/// (and its busy flags) indefinitely.
const TOTAL_TIMEOUT_MILLISECONDS: u32 = 600_000;
const READ_BUFFER_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 10;
const MAX_LOCATION_BYTES: usize = 8 * 1024;
const MAX_REDIRECT_URL_CHARS: usize = 8 * 1024;

#[derive(Debug)]
pub(crate) struct HttpError {
    pub status: Option<u32>,
    pub message: String,
}

enum Fetched {
    Body(Vec<u8>),
    Redirect(String),
}

pub(crate) fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>, HttpError> {
    let agent = wide(USER_AGENT);
    let session = unsafe {
        InternetOpenW(
            agent.as_ptr(),
            INTERNET_OPEN_TYPE_PRECONFIG,
            null(),
            null(),
            0,
        )
    };
    if session.is_null() {
        return Err(last_error("InternetOpenW"));
    }

    for (option, value) in [
        (
            INTERNET_OPTION_CONNECT_TIMEOUT,
            CONNECT_TIMEOUT_MILLISECONDS,
        ),
        (
            INTERNET_OPTION_RECEIVE_TIMEOUT,
            RECEIVE_TIMEOUT_MILLISECONDS,
        ),
        (INTERNET_OPTION_SEND_TIMEOUT, SEND_TIMEOUT_MILLISECONDS),
    ] {
        if let Err(error) = set_option(session, option, value) {
            unsafe { InternetCloseHandle(session) };
            return Err(error);
        }
    }

    let result = fetch(session, url, max_bytes);
    unsafe { InternetCloseHandle(session) };
    result
}

fn fetch(session: *const c_void, url: &str, max_bytes: usize) -> Result<Vec<u8>, HttpError> {
    follow_redirects(url.to_owned(), |current, deadline| {
        let current_wide = wide(current);
        // Automatic redirects are disabled so every destination is checked
        // first: WinInet would otherwise follow an HTTPS-to-HTTP downgrade.
        let flags = INTERNET_FLAG_RELOAD
            | INTERNET_FLAG_SECURE
            | INTERNET_FLAG_NO_CACHE_WRITE
            | INTERNET_FLAG_NO_UI
            | INTERNET_FLAG_NO_AUTO_REDIRECT;
        let request =
            unsafe { InternetOpenUrlW(session, current_wide.as_ptr(), null(), 0, flags, 0) };
        if request.is_null() {
            return Err(last_error("InternetOpenUrlW"));
        }

        let result = fetch_request(request, max_bytes, deadline);
        unsafe { InternetCloseHandle(request) };
        result
    })
}

fn follow_redirects(
    url: String,
    mut open: impl FnMut(&str, std::time::Instant) -> Result<Fetched, HttpError>,
) -> Result<Vec<u8>, HttpError> {
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_millis(TOTAL_TIMEOUT_MILLISECONDS as u64);
    let mut current = url;
    for _ in 0..=MAX_REDIRECTS {
        if std::time::Instant::now() >= deadline {
            return Err(timeout_error());
        }
        match open(&current, deadline)? {
            Fetched::Body(body) => return Ok(body),
            Fetched::Redirect(location) => current = redirect_target(&current, &location)?,
        }
    }
    Err(HttpError {
        status: None,
        message: format!("more than {MAX_REDIRECTS} redirects"),
    })
}

/// Resolves the Location header against the current hop and requires HTTPS.
fn redirect_target(current: &str, location: &str) -> Result<String, HttpError> {
    let target = combine_url(current, location)?;
    if !target
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        return Err(HttpError {
            status: None,
            message: "redirect target must use HTTPS".to_owned(),
        });
    }
    Ok(target)
}

fn combine_url(base: &str, relative: &str) -> Result<String, HttpError> {
    let base = wide(base);
    let relative = wide(relative);
    let mut buffer = vec![0_u16; 1024];
    loop {
        let mut length = buffer.len() as u32;
        let ok = unsafe {
            InternetCombineUrlW(
                base.as_ptr(),
                relative.as_ptr(),
                buffer.as_mut_ptr(),
                &mut length,
                0,
            )
        };
        if ok != 0 {
            let units = (length as usize).min(buffer.len());
            let combined = String::from_utf16_lossy(&buffer[..units]);
            return Ok(combined.trim_end_matches('\0').to_owned());
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_INSUFFICIENT_BUFFER && length as usize > buffer.len() {
            if length as usize > MAX_REDIRECT_URL_CHARS {
                return Err(HttpError {
                    status: None,
                    message: format!("redirect URL exceeds {MAX_REDIRECT_URL_CHARS} characters"),
                });
            }
            buffer.resize(length as usize + 1, 0);
            continue;
        }
        return Err(HttpError {
            status: None,
            message: format!("InternetCombineUrlW failed with Win32 error {code}"),
        });
    }
}

fn timeout_error() -> HttpError {
    HttpError {
        status: None,
        message: format!("response exceeded {TOTAL_TIMEOUT_MILLISECONDS} ms"),
    }
}

fn fetch_request(
    request: *const c_void,
    max_bytes: usize,
    deadline: std::time::Instant,
) -> Result<Fetched, HttpError> {
    let status = query_status(request)?;
    if is_redirect(status)
        && let Some(location) = query_location(request)?
    {
        return Ok(Fetched::Redirect(location));
    }
    if !(200..=299).contains(&status) {
        return Err(HttpError {
            status: Some(status),
            message: format!("HTTP {status}"),
        });
    }

    let mut body = Vec::with_capacity(max_bytes.min(READ_BUFFER_BYTES));
    let mut buffer = [0u8; READ_BUFFER_BYTES];
    loop {
        if std::time::Instant::now() >= deadline {
            return Err(timeout_error());
        }
        let mut read = 0u32;
        let ok = unsafe {
            InternetReadFile(
                request,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
            )
        };
        if ok == 0 {
            return Err(last_error("InternetReadFile"));
        }
        if read == 0 {
            return Ok(Fetched::Body(body));
        }
        if body.len() + read as usize > max_bytes {
            return Err(HttpError {
                status: None,
                message: format!("response exceeds {max_bytes} bytes"),
            });
        }
        body.extend_from_slice(&buffer[..read as usize]);
    }
}

/// Only statuses that instruct the client to request the Location target.
/// A `304 Not Modified` may carry a Location but is not a redirect.
fn is_redirect(status: u32) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn query_status(request: *const c_void) -> Result<u32, HttpError> {
    let mut status = 0u32;
    let mut length = size_of::<u32>() as u32;
    let mut index = 0u32;
    let ok = unsafe {
        HttpQueryInfoW(
            request,
            HTTP_QUERY_STATUS_CODE | HTTP_QUERY_FLAG_NUMBER,
            (&mut status as *mut u32).cast(),
            &mut length,
            &mut index,
        )
    };
    if ok == 0 {
        return Err(last_error("HttpQueryInfoW"));
    }
    Ok(status)
}

fn query_location(request: *const c_void) -> Result<Option<String>, HttpError> {
    let mut buffer = vec![0_u16; 256];
    loop {
        let mut length = (buffer.len() * size_of::<u16>()) as u32;
        let mut index = 0u32;
        let ok = unsafe {
            HttpQueryInfoW(
                request,
                HTTP_QUERY_LOCATION,
                buffer.as_mut_ptr().cast(),
                &mut length,
                &mut index,
            )
        };
        if ok != 0 {
            let units = (length as usize / size_of::<u16>()).min(buffer.len());
            return Ok(Some(String::from_utf16_lossy(&buffer[..units])));
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_INSUFFICIENT_BUFFER {
            let required = length as usize;
            if required > MAX_LOCATION_BYTES {
                return Err(HttpError {
                    status: None,
                    message: format!("redirect Location exceeds {MAX_LOCATION_BYTES} bytes"),
                });
            }
            buffer.resize(required / size_of::<u16>() + 1, 0);
            continue;
        }
        if code == ERROR_HTTP_HEADER_NOT_FOUND {
            return Ok(None);
        }
        return Err(HttpError {
            status: None,
            message: format!("HttpQueryInfoW failed with Win32 error {code}"),
        });
    }
}

fn set_option(handle: *const c_void, option: u32, value: u32) -> Result<(), HttpError> {
    let ok = unsafe {
        InternetSetOptionW(
            handle,
            option,
            (&value as *const u32).cast(),
            size_of::<u32>() as u32,
        )
    };
    if ok == 0 {
        return Err(last_error("InternetSetOptionW"));
    }
    Ok(())
}

fn last_error(operation: &str) -> HttpError {
    let code = unsafe { GetLastError() };
    HttpError {
        status: None,
        message: format!("{operation} failed with Win32 error {code}"),
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn redirect_policy_rejects_insecure_destinations_before_requesting_them() {
        let mut requested = Vec::new();
        let error = super::follow_redirects("https://github.com/release".into(), |url, _| {
            requested.push(url.to_owned());
            Ok(super::Fetched::Redirect("http://example.com/file".into()))
        })
        .expect_err("HTTP redirect must be refused");
        assert_eq!(error.message, "redirect target must use HTTPS");
        assert_eq!(
            requested,
            ["https://github.com/release"],
            "the insecure destination must not be requested"
        );
    }

    #[test]
    fn redirect_policy_follows_relative_https_destinations() {
        let mut requested = Vec::new();
        let body = super::follow_redirects("https://github.com/a/release".into(), |url, _| {
            requested.push(url.to_owned());
            match requested.len() {
                1 => Ok(super::Fetched::Redirect("../asset".into())),
                _ => Ok(super::Fetched::Body(b"payload".to_vec())),
            }
        })
        .expect("HTTPS redirect must be followed");
        assert_eq!(body, b"payload");
        assert_eq!(
            requested,
            ["https://github.com/a/release", "https://github.com/asset"]
        );
    }

    #[test]
    fn redirect_policy_is_bounded() {
        let mut requested = 0;
        let error = super::follow_redirects("https://github.com/loop".into(), |_, _| {
            requested += 1;
            Ok(super::Fetched::Redirect("https://github.com/loop".into()))
        })
        .expect_err("a redirect loop must stop");
        assert_eq!(
            error.message,
            format!("more than {} redirects", super::MAX_REDIRECTS)
        );
        assert_eq!(requested, super::MAX_REDIRECTS + 1);
    }

    #[test]
    fn only_redirect_statuses_are_followed() {
        for status in [301, 302, 303, 307, 308] {
            assert!(super::is_redirect(status), "{status} must redirect");
        }
        for status in [200, 204, 300, 304, 305, 306, 399] {
            assert!(!super::is_redirect(status), "{status} must not redirect");
        }
    }

    #[test]
    fn redirect_targets_resolve_and_require_https() {
        assert_eq!(
            super::redirect_target("https://github.com/a/b", "/c").unwrap(),
            "https://github.com/c"
        );
        assert_eq!(
            super::redirect_target("https://github.com/a/b", "../d").unwrap(),
            "https://github.com/d"
        );
        assert_eq!(
            super::redirect_target(
                "https://github.com/a/b",
                "//objects.githubusercontent.com/x?y=1"
            )
            .unwrap(),
            "https://objects.githubusercontent.com/x?y=1"
        );
        assert_eq!(
            super::redirect_target("https://github.com/a/b", "HTTPS://EXAMPLE.COM/Z").unwrap(),
            "https://example.com/Z"
        );
        for rejected in [
            "http://example.com/",
            "ftp://example.com/x",
            "javascript:alert(1)",
        ] {
            let error = super::redirect_target("https://github.com/a", rejected).unwrap_err();
            assert_eq!(
                error.message, "redirect target must use HTTPS",
                "{rejected}"
            );
        }
        // Malformed hosts are rejected by WinInet when the request opens; the
        // redirect policy only decides whether a destination may be requested.
    }

    #[test]
    fn invalid_urls_reach_native_url_validation() {
        let error = super::get("https://", 1024).unwrap_err();
        assert_eq!(error.status, None);
        assert!(
            error.message.starts_with("InternetOpenUrlW failed"),
            "session setup must succeed before invalid URLs are rejected: {}",
            error.message
        );
    }
}

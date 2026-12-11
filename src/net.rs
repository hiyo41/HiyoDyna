use std::io::Read as _;
use std::time::Duration;

const USER_AGENT: &str = concat!("HiyoDyna/", env!("CARGO_PKG_VERSION"));
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds connection, headers, redirects, and body reads as one operation.
#[cfg(not(test))]
const TOTAL_TIMEOUT: Duration = Duration::from_secs(600);
#[cfg(test)]
const TOTAL_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_REDIRECTS: usize = 10;
const READ_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct HttpError {
    pub status: Option<u32>,
    pub message: String,
}

pub(crate) fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>, HttpError> {
    get_with_timeout(url, max_bytes, TOTAL_TIMEOUT)
}

pub(crate) fn get_with_timeout(
    url: &str,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>, HttpError> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if attempt
                .previous()
                .last()
                .is_some_and(|previous| !redirect_is_safe(previous, attempt.url()))
            {
                return attempt.error("refusing to redirect from HTTPS to HTTP");
            }
            attempt.follow()
        }))
        .build()
        .map_err(request_error)?;
    let response = client.get(url).send().map_err(request_error)?;
    read_response(response, max_bytes)
}

pub(crate) fn redirect_is_safe(previous: &reqwest::Url, next: &reqwest::Url) -> bool {
    previous.scheme() != "https" || next.scheme() == "https"
}

fn read_response(
    mut response: reqwest::blocking::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, HttpError> {
    let status = response.status();
    if !status.is_success() {
        let status = u32::from(status.as_u16());
        return Err(HttpError {
            status: Some(status),
            message: format!("HTTP {status}"),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(size_error(max_bytes));
    }

    let mut body = Vec::with_capacity(max_bytes.min(READ_BUFFER_BYTES));
    let mut buffer = [0_u8; READ_BUFFER_BYTES];
    loop {
        let read = response.read(&mut buffer).map_err(|error| HttpError {
            status: None,
            message: error.to_string(),
        })?;
        if read == 0 {
            return Ok(body);
        }
        if body.len().saturating_add(read) > max_bytes {
            return Err(size_error(max_bytes));
        }
        body.extend_from_slice(&buffer[..read]);
    }
}

fn size_error(max_bytes: usize) -> HttpError {
    HttpError {
        status: None,
        message: format!("response exceeds {max_bytes} bytes"),
    }
}

fn request_error(error: reqwest::Error) -> HttpError {
    let message = if error.is_timeout() {
        format!("request timed out: {error}")
    } else {
        error.to_string()
    };
    HttpError {
        status: error.status().map(|status| u32::from(status.as_u16())),
        message,
    }
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn serve(
        request_count: usize,
        respond: impl Fn(usize, &mut TcpStream) + Send + 'static,
    ) -> (String, Arc<AtomicUsize>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let observed = requests.clone();
        let thread = std::thread::spawn(move || {
            for index in 0..request_count {
                let (mut stream, _) = listener.accept().unwrap();
                observed.fetch_add(1, Ordering::AcqRel);
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request);
                respond(index, &mut stream);
            }
        });
        (format!("http://{address}"), requests, thread)
    }

    fn response(stream: &mut TcpStream, status: &str, body: &[u8]) {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
    }

    fn assert_timeout(error: super::HttpError, started: Instant) {
        let message = error.message.to_ascii_lowercase();
        assert!(
            message.contains("timed out") || message.contains("timeout"),
            "expected a request timeout, got: {}",
            error.message
        );
        assert!(error.status.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "request exceeded its bounded test budget"
        );
    }

    #[test]
    fn rejects_an_invalid_url_without_a_status() {
        let error = super::get("not-a-url", 1024).unwrap_err();
        assert_eq!(error.status, None);
        assert!(!error.message.is_empty());
    }

    #[test]
    fn gets_a_loopback_response() {
        let (url, requests, server) = serve(1, |_, stream| response(stream, "200 OK", b"loopback"));
        let body = super::get(&url, 1024)
            .unwrap_or_else(|error| panic!("loopback request failed: {}", error.message));
        assert_eq!(body, b"loopback");
        assert_eq!(requests.load(Ordering::Acquire), 1);
        server.join().unwrap();
    }

    #[test]
    fn preserves_a_loopback_http_error_status() {
        let (url, _, server) = serve(1, |_, stream| response(stream, "404 Not Found", b"missing"));
        let error = super::get(&url, 1024).unwrap_err();
        assert_eq!(error.status, Some(404));
        assert_eq!(error.message, "HTTP 404");
        server.join().unwrap();
    }

    #[test]
    fn rejects_a_loopback_body_over_the_size_cap() {
        let (url, _, server) = serve(1, |_, stream| response(stream, "200 OK", b"12345"));
        let error = super::get(&url, 4).unwrap_err();
        assert_eq!(error.status, None);
        assert_eq!(error.message, "response exceeds 4 bytes");
        server.join().unwrap();
    }

    #[test]
    fn redirect_policy_refuses_https_to_loopback_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let next = reqwest::Url::parse(&format!("http://{}/asset", listener.local_addr().unwrap()))
            .unwrap();
        let previous = reqwest::Url::parse("https://updates.example.test/release").unwrap();
        assert!(!super::redirect_is_safe(&previous, &next));
    }

    #[test]
    fn follows_a_loopback_http_redirect() {
        let (url, requests, server) = serve(2, |index, stream| {
            if index == 0 {
                write!(
                    stream,
                    "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            } else {
                response(stream, "200 OK", b"redirected");
            }
        });
        let body = super::get(&format!("{url}/start"), 1024)
            .unwrap_or_else(|error| panic!("loopback redirect failed: {}", error.message));
        assert_eq!(body, b"redirected");
        assert_eq!(requests.load(Ordering::Acquire), 2);
        server.join().unwrap();
    }

    #[test]
    fn get_with_timeout_honors_the_caller_timeout() {
        let request =
            super::get_with_timeout("not-a-url", 1024, std::time::Duration::from_millis(200));
        assert!(request.is_err());
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            std::thread::sleep(std::time::Duration::from_secs(1));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        });
        let started = std::time::Instant::now();
        let error = super::get_with_timeout(
            &format!("http://127.0.0.1:{port}/"),
            1024,
            std::time::Duration::from_millis(200),
        )
        .unwrap_err();
        assert_timeout(error, started);
    }

    #[test]
    fn slow_loopback_headers_obey_the_total_timeout() {
        let (url, requests, _server) = serve(1, |_, stream| {
            std::thread::sleep(Duration::from_secs(1));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
        });
        let started = Instant::now();
        let error = super::get(&url, 1024).unwrap_err();
        assert_timeout(error, started);
        assert_eq!(requests.load(Ordering::Acquire), 1);
    }

    #[test]
    fn slow_loopback_redirects_obey_the_total_timeout() {
        let (url, requests, _server) = serve(2, |index, stream| {
            if index == 0 {
                write!(
                    stream,
                    "HTTP/1.1 302 Found\r\nLocation: /slow\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            } else {
                std::thread::sleep(Duration::from_secs(1));
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let started = Instant::now();
        let error = super::get(&format!("{url}/start"), 1024).unwrap_err();
        assert_timeout(error, started);
        assert_eq!(requests.load(Ordering::Acquire), 2);
    }
}

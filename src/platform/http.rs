//! A minimal HTTPS client over WinHTTP, the HTTP client built into Windows:
//! `get` for the update checks and downloads, `request` for the feedback
//! form's report. Synchronous: call it from a worker thread only.
//!
//! - HTTPS only. For `get`, redirects (GitHub sends release downloads on to
//!   its file host) are followed by WinHTTP, which refuses HTTPS-to-HTTP
//!   ones; the final URL is checked again before anything is read. A
//!   request may instead never follow one.
//! - The caller's User-Agent, no cookies, and the system proxy settings.
//! - Timeouts on every step, an overall deadline, and a size cap.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_NAME_NOT_RESOLVED,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_TIMEOUT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_OPTION_URL, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_TYPE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RETRY_AFTER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR};

use crate::update;

/// Per-step timeouts, in milliseconds.
const RESOLVE_MS: i32 = 15_000;
const CONNECT_MS: i32 = 15_000;
const SEND_MS: i32 = 30_000;
const RECEIVE_MS: i32 = 30_000;

/// The server answered with something other than 200.
#[derive(Debug)]
pub struct HttpStatus(pub u32);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            404 => write!(f, "not found on GitHub (HTTP 404)"),
            403 | 429 => write!(f, "GitHub refused the request for now (HTTP {}); try again later", self.0),
            s => write!(f, "GitHub answered HTTP {s}"),
        }
    }
}

impl std::error::Error for HttpStatus {}

/// An open WinHTTP handle, closed on drop.
struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void, step: Step) -> Result<Self, Error> {
        if h.is_null() {
            return Err(Error::WinHttp(step, windows::core::Error::from_thread()));
        }
        Ok(Self(h))
    }

    fn set_u32(&self, option: u32, value: u32) -> windows::core::Result<()> {
        unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// How `request` goes about it.
pub struct Options<'a> {
    pub user_agent: &'a str,
    /// Redirects are followed (up to 5, never from HTTPS to HTTP) and the
    /// address they end at must be HTTPS. Otherwise a redirect is never
    /// followed: it is the answer.
    pub follow_redirects: bool,
    /// WinHTTP's own timeouts for each step, in milliseconds: resolving the
    /// name, connecting, sending and receiving.
    pub timeouts: [i32; 4],
    /// The whole transfer, checked as the body is read.
    pub deadline: Duration,
    /// The largest body read.
    pub max_bytes: usize,
    /// Read the answer further only when its status is this one; any other
    /// ends the request at once, with nothing else read. With None, every
    /// answer is read, with its Content-Type and Retry-After.
    pub accept: Option<u32>,
}

/// An answer, whatever its status.
pub struct Response {
    pub status: u32,
    pub content_type: Option<String>,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
    /// Where the redirects ended, when they are followed; empty otherwise.
    pub final_url: String,
}

/// Why `request` got no answer, or an answer it couldn't read.
#[derive(Debug)]
pub enum Error {
    NotHttps,
    /// A WinHTTP call failed at this step.
    WinHttp(Step, windows::core::Error),
    /// The redirects ended at an address that isn't HTTPS.
    InsecureRedirect,
    /// The body is over `max_bytes`: by its Content-Length, or as read.
    TooLarge(Option<u32>),
    /// `deadline` passed while the body was read.
    TooSlow,
}

/// Where in the request a WinHTTP call failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Start,
    Timeouts,
    Redirects,
    Connect,
    Open,
    Send,
    Receive,
    Read,
}

impl Step {
    fn words(self) -> &'static str {
        match self {
            Step::Start => "starting WinHTTP",
            Step::Timeouts => "setting timeouts",
            Step::Redirects => "setting the redirect policy",
            Step::Connect => "connecting",
            Step::Open => "opening the request",
            Step::Send => "sending the request",
            Step::Receive => "waiting for the answer",
            Step::Read => "reading the answer",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotHttps => write!(f, "not an HTTPS URL"),
            Error::WinHttp(step, e) => write!(f, "network error while {} ({e})", step.words()),
            Error::InsecureRedirect => write!(f, "the server redirected to a non-HTTPS address"),
            Error::TooLarge(Some(len)) => write!(f, "the answer is too large ({len} bytes)"),
            Error::TooLarge(None) => write!(f, "the answer is too large"),
            Error::TooSlow => write!(f, "the answer took too long"),
        }
    }
}

impl std::error::Error for Error {}

/// Sends one request to `url` and reads the answer, whatever its status
/// (see `Options::accept`). `body` is the request body and its type.
pub fn request(method: &str, url: &str, body: Option<(&str, &[u8])>, opts: &Options) -> Result<Response, Error> {
    let started = Instant::now();
    let Some((host, path)) = update::split_https_url(url) else {
        return Err(Error::NotHttps);
    };
    unsafe {
        let agent = HSTRING::from(opts.user_agent);
        let session = Handle::new(
            WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            Step::Start,
        )?;
        // Children (the connection and the request) inherit these.
        let [resolve, connect, send, receive] = opts.timeouts;
        WinHttpSetTimeouts(session.0, resolve, connect, send, receive).map_err(|e| Error::WinHttp(Step::Timeouts, e))?;
        // TLS 1.2 and 1.3 where Windows has 1.3; older builds reject the 1.3
        // flag, so fall back to 1.2 alone. GitHub needs 1.2 at least.
        if session
            .set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3)
            .is_err()
        {
            let _ = session.set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2);
        }
        if opts.follow_redirects {
            // The default policy already refuses HTTPS-to-HTTP; set it
            // anyway so the rule is visible here.
            let _ = session.set_u32(WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP);
            let _ = session.set_u32(WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 5);
        } else {
            // A redirect would send the request on to wherever it points.
            session
                .set_u32(WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)
                .map_err(|e| Error::WinHttp(Step::Redirects, e))?;
        }

        let connect = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0), Step::Connect)?;
        let request = Handle::new(
            WinHttpOpenRequest(
                connect.0,
                &HSTRING::from(method),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            Step::Open,
        )?;
        let _ = request.set_u32(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES);

        match body {
            Some((content_type, data)) => {
                let headers: Vec<u16> = format!("Content-Type: {content_type}\r\n").encode_utf16().collect();
                let len = u32::try_from(data.len()).map_err(|_| Error::TooLarge(None))?;
                WinHttpSendRequest(request.0, Some(&headers), Some(data.as_ptr().cast()), len, len, 0)
            }
            None => WinHttpSendRequest(request.0, None, None, 0, 0, 0),
        }
        .map_err(|e| Error::WinHttp(Step::Send, e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| Error::WinHttp(Step::Receive, e))?;

        let mut final_url = String::new();
        if opts.follow_redirects {
            // Where the redirects ended up.
            final_url = query_url(&request).unwrap_or_default();
            if !final_url.starts_with("https://") {
                return Err(Error::InsecureRedirect);
            }
        }
        let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        let mut response = Response { status, content_type: None, retry_after: None, body: Vec::new(), final_url };
        match opts.accept {
            Some(wanted) if status != wanted => return Ok(response),
            Some(_) => {}
            None => {
                response.content_type = query_string(&request, WINHTTP_QUERY_CONTENT_TYPE);
                response.retry_after = query_string(&request, WINHTTP_QUERY_RETRY_AFTER);
            }
        }
        if let Some(len) = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH)
            && len as usize > opts.max_bytes
        {
            return Err(Error::TooLarge(Some(len)));
        }

        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if started.elapsed() > opts.deadline {
                return Err(Error::TooSlow);
            }
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                .map_err(|e| Error::WinHttp(Step::Read, e))?;
            if read == 0 {
                break;
            }
            if response.body.len() + read as usize > opts.max_bytes {
                return Err(Error::TooLarge(None));
            }
            response.body.extend_from_slice(&buf[..read as usize]);
        }
        Ok(response)
    }
}

/// Fetches `url` and returns the body. Fails on anything but a 200, on a
/// body over `max_bytes`, and if the whole transfer takes longer than
/// `deadline`.
pub fn get(url: &str, max_bytes: usize, deadline: Duration) -> Result<Vec<u8>> {
    let started = Instant::now();
    let agent = update::user_agent();
    let opts = Options {
        user_agent: &agent,
        follow_redirects: true,
        timeouts: [RESOLVE_MS, CONNECT_MS, SEND_MS, RECEIVE_MS],
        deadline,
        max_bytes,
        accept: Some(200),
    };
    let response = request("GET", url, None, &opts).map_err(|e| match e {
        Error::NotHttps => anyhow!("not an HTTPS URL: {url}"),
        Error::WinHttp(step, e) => friendly(e, github_words(step)),
        Error::InsecureRedirect => anyhow!("the server redirected to a non-HTTPS address"),
        Error::TooLarge(Some(len)) => anyhow!("the file is larger than expected ({len} bytes)"),
        Error::TooLarge(None) => anyhow!("the file is larger than expected (over {max_bytes} bytes)"),
        Error::TooSlow => anyhow!("the download took too long"),
    })?;
    if response.status != 200 {
        return Err(HttpStatus(response.status).into());
    }
    let host_now = update::split_https_url(&response.final_url).map(|(h, _)| h).unwrap_or("?");
    log::info!("update: fetched {} bytes from {host_now} in {} ms", response.body.len(), started.elapsed().as_millis());
    Ok(response.body)
}

/// A failed step as the update errors name it.
fn github_words(step: Step) -> &'static str {
    match step {
        Step::Receive => "waiting for GitHub",
        Step::Read => "reading the response",
        step => step.words(),
    }
}

/// A numeric response header.
fn query_number(request: &Handle, level: u32) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            level | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut value as *mut u32).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
    }
    .ok()?;
    Some(value)
}

/// A response header as text, if the answer has it.
fn query_string(request: &Handle, level: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut size = std::mem::size_of_val(&buf) as u32;
    unsafe {
        WinHttpQueryHeaders(request.0, level, PCWSTR::null(), Some(buf.as_mut_ptr().cast()), &mut size, std::ptr::null_mut())
    }
    .ok()?;
    let len = (size as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// The request's current URL, after any redirects.
fn query_url(request: &Handle) -> Option<String> {
    let mut size = 0u32;
    // The first call only reports the size (in bytes) and fails.
    let _ = unsafe { WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, None, &mut size) };
    if size == 0 || size > 64 * 1024 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    unsafe { WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, Some(buf.as_mut_ptr().cast()), &mut size) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// A WinHTTP error in words a person can act on.
fn friendly(e: windows::core::Error, what: &str) -> anyhow::Error {
    // WinHTTP errors arrive as HRESULTs wrapping a Win32 code.
    let hr = e.code().0 as u32;
    let code = if hr & 0xFFFF_0000 == 0x8007_0000 { hr & 0xFFFF } else { hr };
    let text = match code {
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "couldn't find github.com; are you offline?".to_string(),
        ERROR_WINHTTP_CANNOT_CONNECT => "couldn't connect to GitHub; are you offline?".to_string(),
        ERROR_WINHTTP_TIMEOUT => "GitHub didn't answer in time".to_string(),
        ERROR_WINHTTP_CONNECTION_ERROR => "the connection to GitHub dropped".to_string(),
        ERROR_WINHTTP_SECURE_FAILURE => "the secure connection to GitHub failed".to_string(),
        _ => format!("network error while {what} ({e})"),
    };
    anyhow!(text)
}

//! A minimal HTTPS GET over WinHTTP, the HTTP client built into Windows,
//! for the update checks. Synchronous: call it from a worker thread only.
//!
//! - HTTPS only. Redirects (GitHub sends release downloads on to its file
//!   host) are followed by WinHTTP, which refuses HTTPS-to-HTTP ones; the
//!   final URL is checked again before anything is read.
//! - A generic User-Agent, no cookies, and the system proxy settings.
//! - Timeouts on every step, an overall deadline, and a size cap.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use windows::Win32::Networking::WinHttp::{
    ERROR_WINHTTP_CANNOT_CONNECT, ERROR_WINHTTP_CONNECTION_ERROR, ERROR_WINHTTP_NAME_NOT_RESOLVED,
    ERROR_WINHTTP_SECURE_FAILURE, ERROR_WINHTTP_TIMEOUT, INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_OPTION_URL,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::core::{HSTRING, PCWSTR, w};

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
    fn new(h: *mut c_void, what: &str) -> Result<Self> {
        if h.is_null() {
            return Err(friendly(windows::core::Error::from_thread(), what));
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

/// Fetches `url` and returns the body. Fails on anything but a 200, on a
/// body over `max_bytes`, and if the whole transfer takes longer than
/// `deadline`.
pub fn get(url: &str, max_bytes: usize, deadline: Duration) -> Result<Vec<u8>> {
    let started = Instant::now();
    let Some((host, path)) = update::split_https_url(url) else {
        bail!("not an HTTPS URL: {url}");
    };
    unsafe {
        let agent = HSTRING::from(update::user_agent());
        let session = Handle::new(
            WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            "starting WinHTTP",
        )?;
        // Children (the connection and the request) inherit these.
        WinHttpSetTimeouts(session.0, RESOLVE_MS, CONNECT_MS, SEND_MS, RECEIVE_MS).map_err(|e| friendly(e, "setting timeouts"))?;
        // TLS 1.2 and 1.3 where Windows has 1.3; older builds reject the 1.3
        // flag, so fall back to 1.2 alone. GitHub needs 1.2 at least.
        if session
            .set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3)
            .is_err()
        {
            let _ = session.set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2);
        }
        // The default policy already refuses HTTPS-to-HTTP; set it anyway
        // so the rule is visible here.
        let _ = session.set_u32(WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP);
        let _ = session.set_u32(WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 5);

        let connect = Handle::new(
            WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0),
            "connecting",
        )?;
        let request = Handle::new(
            WinHttpOpenRequest(
                connect.0,
                w!("GET"),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "opening the request",
        )?;
        let _ = request.set_u32(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES);

        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| friendly(e, "sending the request"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| friendly(e, "waiting for GitHub"))?;

        // Where the redirects ended up.
        let final_url = query_url(&request).unwrap_or_default();
        if !final_url.starts_with("https://") {
            bail!("the server redirected to a non-HTTPS address");
        }
        let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        if status != 200 {
            return Err(HttpStatus(status).into());
        }
        if let Some(len) = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH)
            && len as usize > max_bytes
        {
            bail!("the file is larger than expected ({len} bytes)");
        }

        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if started.elapsed() > deadline {
                bail!("the download took too long");
            }
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                .map_err(|e| friendly(e, "reading the response"))?;
            if read == 0 {
                break;
            }
            if body.len() + read as usize > max_bytes {
                bail!("the file is larger than expected (over {max_bytes} bytes)");
            }
            body.extend_from_slice(&buf[..read as usize]);
        }
        let host_now = update::split_https_url(&final_url).map(|(h, _)| h).unwrap_or("?");
        log::info!("update: fetched {} bytes from {host_now} in {} ms", body.len(), started.elapsed().as_millis());
        Ok(body)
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

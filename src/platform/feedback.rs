//! Sending a feedback report: the HTTPS POST to the relay over WinHTTP, on
//! a worker thread, and what Windows says about the PC for the report. The
//! rest (the payload, the answers, the messages) is in `crate::feedback`.
//!
//! - HTTPS to the relay's host only. Redirects are not followed at all, so
//!   the report can't be sent on to another host.
//! - A generic User-Agent (`feedback::user_agent`), no cookies, and the
//!   system proxy settings.
//! - Per-step timeouts adding up to 15 s, and a cap on the answer's size.
//! - The log gets the status and the relay's short error, never the text.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE,
    WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURE_PROTOCOLS,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RETRY_AFTER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::Config;
use crate::feedback::{self, MAX_RESPONSE_BYTES, MSG_GENERIC, MSG_NETWORK, Outcome, Pending, RELAY_URL, Report, SystemInfo};
use crate::update::split_https_url;

/// Per-step timeouts, in milliseconds: 15 s in all.
const RESOLVE_MS: i32 = 2_000;
const CONNECT_MS: i32 = 3_000;
const SEND_MS: i32 = 3_000;
const RECEIVE_MS: i32 = 7_000;
/// Reading the answer stops past this, whatever the steps took.
const DEADLINE: Duration = Duration::from_secs(15);

/// What Windows says about this PC, for the report: the Windows build,
/// the graphics card the app encodes on, and the mode of the monitor it
/// captures (Settings' choice).
pub fn system_info(cfg: &Config) -> SystemInfo {
    static GPU: OnceLock<String> = OnceLock::new();
    let gpu = GPU.get_or_init(|| super::video::gpu_name().unwrap_or_default()).clone();
    SystemInfo { os: os_version(), gpu, display: super::capture::display_mode(super::capture::monitor(cfg.video.monitor)) }
}

/// "Windows 11 26300.7019", from the build number and update revision in
/// the registry (the version APIs report what the manifest asks for).
fn os_version() -> String {
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let mut buf = [0u16; 32];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let Some(build) = read.is_ok().then(|| String::from_utf16_lossy(&buf[..len])).and_then(|s| s.trim().parse().ok()) else {
        return String::new();
    };
    let mut revision = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut revision as *mut u32).cast()),
            Some(&mut size),
        )
    };
    feedback::os_line(build, read.is_ok().then_some(revision))
}

/// Sends `report` on a worker thread and puts the outcome in `pending`.
/// Nothing waits for the thread: if the app quits first, it simply ends
/// with the process.
pub fn spawn(report: Report, pending: Pending) {
    let slot = pending.clone();
    let started = std::thread::Builder::new().name("feedback".into()).spawn(move || {
        super::background_thread();
        let outcome = send(&report);
        if let Ok(mut s) = slot.lock() {
            *s = Some(outcome);
        }
    });
    if let Err(e) = started {
        log::error!("feedback: couldn't start the worker thread: {e}");
        if let Ok(mut s) = pending.lock() {
            *s = Some(Outcome::Failed(MSG_GENERIC.into()));
        }
    }
}

fn send(report: &Report) -> Outcome {
    let started = Instant::now();
    let kind = report.kind.label().to_ascii_lowercase();
    match post(RELAY_URL, &report.to_json()) {
        Ok(r) => {
            let outcome = feedback::outcome(r.status, r.content_type.as_deref(), r.retry_after.as_deref(), &r.body);
            let ms = started.elapsed().as_millis();
            match &outcome {
                Outcome::Sent { number: Some(n) } => log::info!("feedback: {kind} report sent as #{n} in {ms} ms"),
                Outcome::Sent { number: None } => log::info!("feedback: {kind} report sent in {ms} ms (HTTP {})", r.status),
                Outcome::Failed(_) => log::warn!(
                    "feedback: the relay answered HTTP {} ({}) in {ms} ms{}{}",
                    r.status,
                    r.content_type.as_deref().unwrap_or("no type"),
                    r.retry_after.as_deref().map(|s| format!(", Retry-After {}", feedback::field(s))).unwrap_or_default(),
                    relay_error(&r).map(|e| format!(": {e}")).unwrap_or_default(),
                ),
            }
            outcome
        }
        Err(e) => {
            log::warn!("feedback: couldn't reach the relay after {} ms: {e:#}", started.elapsed().as_millis());
            Outcome::Failed(MSG_NETWORK.into())
        }
    }
}

/// The relay's own `error` sentence, for the log, cut short.
fn relay_error(r: &Response) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(&r.body).ok()?;
    Some(feedback::field(v.get("error")?.as_str()?))
}

struct Response {
    status: u32,
    content_type: Option<String>,
    retry_after: Option<String>,
    body: Vec<u8>,
}

/// An open WinHTTP handle, closed on drop.
struct Handle(*mut c_void);

impl Handle {
    fn new(h: *mut c_void, what: &str) -> Result<Self> {
        if h.is_null() {
            return Err(anyhow!("{what}: {}", windows::core::Error::from_thread()));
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

/// POSTs `json` to `url` and returns the answer, whatever its status.
fn post(url: &str, json: &str) -> Result<Response> {
    let started = Instant::now();
    let Some((host, path)) = split_https_url(url) else { bail!("not an HTTPS URL") };
    unsafe {
        let agent = HSTRING::from(feedback::user_agent());
        let session = Handle::new(
            WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            "starting WinHTTP",
        )?;
        WinHttpSetTimeouts(session.0, RESOLVE_MS, CONNECT_MS, SEND_MS, RECEIVE_MS)?;
        if session
            .set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3)
            .is_err()
        {
            let _ = session.set_u32(WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2);
        }
        // A redirect would send the report on to wherever it points.
        session.set_u32(WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER)?;
        let connect = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0), "connecting")?;
        let request = Handle::new(
            WinHttpOpenRequest(
                connect.0,
                w!("POST"),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ),
            "opening the request",
        )?;
        let _ = request.set_u32(WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_DISABLE_COOKIES);
        // Exactly this type: the relay refuses others.
        let headers: Vec<u16> = "Content-Type: application/json\r\n".encode_utf16().collect();
        let body = json.as_bytes();
        let len = u32::try_from(body.len())?;
        WinHttpSendRequest(request.0, Some(&headers), Some(body.as_ptr().cast()), len, len, 0)
            .map_err(|e| anyhow!("sending: {e}"))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| anyhow!("waiting for the answer: {e}"))?;
        let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
        let content_type = query_string(&request, WINHTTP_QUERY_CONTENT_TYPE);
        let retry_after = query_string(&request, WINHTTP_QUERY_RETRY_AFTER);
        if let Some(n) = query_number(&request, WINHTTP_QUERY_CONTENT_LENGTH)
            && n as usize > MAX_RESPONSE_BYTES
        {
            bail!("the answer is too large ({n} bytes, HTTP {status})");
        }
        let mut body = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            if started.elapsed() > DEADLINE {
                bail!("the answer took too long (HTTP {status})");
            }
            let mut read = 0u32;
            WinHttpReadData(request.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
                .map_err(|e| anyhow!("reading the answer: {e}"))?;
            if read == 0 {
                break;
            }
            if body.len() + read as usize > MAX_RESPONSE_BYTES {
                bail!("the answer is too large (HTTP {status})");
            }
            body.extend_from_slice(&buf[..read as usize]);
        }
        Ok(Response { status, content_type, retry_after, body })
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

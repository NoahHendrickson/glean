//! Sending a feedback report: the HTTPS POST to the relay (`http::request`,
//! over WinHTTP), on a worker thread, and what Windows says about the PC
//! for the report. The rest (the payload, the answers, the messages) is in
//! `crate::feedback`.
//!
//! - HTTPS to the relay's host only. Redirects are not followed at all, so
//!   the report can't be sent on to another host.
//! - A generic User-Agent (`feedback::user_agent`), no cookies, and the
//!   system proxy settings.
//! - Per-step timeouts adding up to 15 s, and a cap on the answer's size.
//! - The log gets the status, the time taken and the app's own words for
//!   the outcome (`feedback::log_line`), never anything from the answer's body.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::core::w;

use super::http;
use crate::config::Config;
use crate::feedback::{self, Category, MAX_RESPONSE_BYTES, MSG_GENERIC, Outcome, Pending, RELAY_URL, Report, SystemInfo};

/// Per-step timeouts, in milliseconds (resolve, connect, send, receive):
/// 15 s in all.
const TIMEOUTS: [i32; 4] = [2_000, 3_000, 3_000, 7_000];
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
    let agent = feedback::user_agent();
    let opts = http::Options {
        user_agent: &agent,
        // The report must not be sent on to wherever a redirect points.
        follow_redirects: false,
        timeouts: TIMEOUTS,
        deadline: DEADLINE,
        max_bytes: MAX_RESPONSE_BYTES,
        accept: None,
    };
    let json = report.to_json();
    // Exactly this type: the relay refuses others.
    let body = Some(("application/json", json.as_bytes()));
    let (outcome, status, category, error) = match http::request("POST", RELAY_URL, body, &opts) {
        Ok(r) => {
            let outcome = feedback::outcome(r.status, r.content_type.as_deref(), r.retry_after.as_deref(), &r.body);
            (outcome, Some(r.status), Category::of_status(r.status), None)
        }
        Err(e) => {
            let (outcome, category) = feedback::no_answer(e.may_have_reached_server());
            (outcome, None, category, Some(e.to_string()))
        }
    };
    let line = feedback::log_line(report.kind, status, started.elapsed(), category, error.as_deref());
    if matches!(outcome, Outcome::Sent { .. }) {
        log::info!("{line}");
    } else {
        log::warn!("{line}");
    }
    outcome
}

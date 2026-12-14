//! The relay's answer, as the form shows it and as the log records it.

use std::time::Duration;

use serde::Deserialize;

use super::report::ReportKind;

/// How a send ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// With the issue's number, if the relay said it.
    Sent { number: Option<u64> },
    /// A plain sentence to show.
    Failed(String),
}

pub const MSG_NETWORK: &str = "Couldn't reach the report service. Check your connection and try again.";
/// The relay may have filed it: a gateway error, no answer in time, or the
/// connection lost after the report went out.
pub const MSG_UNCONFIRMED: &str = "We couldn't confirm that your report was filed. Sending again may create a duplicate.";
const MSG_UNAVAILABLE: &str = "Reports can't be sent right now. Try again later.";
const MSG_REJECTED: &str = "The report service didn't accept this report. Check the text and try again.";
pub const MSG_GENERIC: &str = "The report couldn't be sent. Try again later.";
const MSG_TOO_MANY: &str = "Too many reports from this connection just now.";

/// The relay's JSON answer. Every field is optional: anything else is
/// ignored.
#[derive(Deserialize, Default)]
struct Answer {
    ok: Option<bool>,
    number: Option<u64>,
    error: Option<String>,
}

/// The relay's answer as an outcome, and its category for the log. Only a
/// 201 means the issue was filed; its body adds the number when it can be
/// read. The body is read as JSON only when `content_type` says it is JSON:
/// the host's own firewall answers some requests in plain text. `body` is
/// None when it couldn't be read (too large, too slow, or the connection
/// lost on the way): the status and headers still decide, so a 201 is still
/// a filed report.
pub fn outcome(status: u32, content_type: Option<&str>, retry_after: Option<&str>, body: Option<&[u8]>) -> (Outcome, Category) {
    let answer: Option<Answer> = body.filter(|_| is_json(content_type)).and_then(|b| serde_json::from_slice(b).ok());
    let failed = |s: &str| Outcome::Failed(s.to_string());
    match status {
        201 => {
            let number = answer.filter(|a| a.ok != Some(false)).and_then(|a| a.number).filter(|&n| n > 0);
            (Outcome::Sent { number }, Category::Filed)
        }
        429 => (Outcome::Failed(too_many(retry_after)), Category::RateLimited),
        503 => (failed(MSG_UNAVAILABLE), Category::Unavailable),
        400 => {
            let shown = match answer.and_then(|a| a.error).filter(|e| plain(e)) {
                Some(e) => Outcome::Failed(e.trim().to_string()),
                None => failed(MSG_REJECTED),
            };
            (shown, Category::Rejected)
        }
        // The relay's contract: a gateway error can come after the issue
        // was created.
        502 | 504 => (failed(MSG_UNCONFIRMED), Category::Unconfirmed),
        _ => (failed(MSG_GENERIC), Category::Unexpected),
    }
}

/// The media type, before any parameters, is `application/json`.
fn is_json(content_type: Option<&str>) -> bool {
    content_type.and_then(|t| t.split(';').next()).is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
}

/// The longest wait read from `Retry-After`; anything longer is not believed.
const MAX_RETRY_AFTER: u64 = 24 * 60 * 60;

/// "Too many reports ... Try again in N minutes.", from `Retry-After` in
/// seconds. Without one (the host's firewall sends none), or with anything
/// but a plain number of seconds up to a day, about 10 minutes.
fn too_many(retry_after: Option<&str>) -> String {
    let secs = retry_after
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&s| s <= MAX_RETRY_AFTER);
    let when = match secs {
        None => "about 10 minutes".to_string(),
        Some(0..=60) => "a minute".to_string(),
        Some(s) => format!("{} minutes", s.div_ceil(60)),
    };
    format!("{MSG_TOO_MANY} Try again in {when}.")
}

/// A send that ended without an answer. `maybe_sent`: the report may have
/// reached the relay (the connection was lost after it went out), so it may
/// have been filed.
pub fn no_answer(maybe_sent: bool) -> (Outcome, Category) {
    if maybe_sent {
        (Outcome::Failed(MSG_UNCONFIRMED.into()), Category::Unconfirmed)
    } else {
        (Outcome::Failed(MSG_NETWORK.into()), Category::NotSent)
    }
}

/// How a send ended, in the app's own words, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Filed,
    RateLimited,
    Unavailable,
    Rejected,
    /// It may have been filed: see `MSG_UNCONFIRMED`.
    Unconfirmed,
    /// The report never left the PC.
    NotSent,
    /// Any other answer.
    Unexpected,
}

impl Category {
    fn words(self) -> &'static str {
        match self {
            Category::Filed => "filed",
            Category::RateLimited => "refused: too many reports",
            Category::Unavailable => "refused: service unavailable",
            Category::Rejected => "refused: report rejected",
            Category::Unconfirmed => "not confirmed",
            Category::NotSent => "not sent",
            Category::Unexpected => "failed: unexpected answer",
        }
    }
}

/// The log line for a finished send. Only the status code is taken from
/// the answer: its body (which could repeat the report's text), its type
/// and its other headers never reach the log. `error` is the app's own
/// description of a failure: of the request, or of reading the answer's
/// body.
pub fn log_line(kind: ReportKind, status: Option<u32>, elapsed: Duration, category: Category, error: Option<&str>) -> String {
    let kind = kind.label().to_ascii_lowercase();
    let status = status.map(|s| format!(" (HTTP {s})")).unwrap_or_default();
    let error = error.map(|e| format!(": {e}")).unwrap_or_default();
    format!("feedback: {kind} report {} after {} ms{status}{error}", category.words(), elapsed.as_millis())
}

/// A sentence from the relay that is fit to show as it is: short, one line,
/// and no markup or JSON.
fn plain(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars().count() <= 160
        && !s.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '{' | '}' | '[' | ']' | '\\' | '`'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the form shows for this answer.
    fn shown(status: u32, content_type: Option<&str>, retry_after: Option<&str>, body: &[u8]) -> Outcome {
        outcome(status, content_type, retry_after, Some(body)).0
    }

    const JSON: Option<&str> = Some("application/json; charset=utf-8");

    #[test]
    fn answers_map_to_messages() {
        let created = br#"{"ok": true, "number": 123, "url": "https://github.com/x/y/issues/123"}"#;
        assert_eq!(shown(201, JSON, None, created), Outcome::Sent { number: Some(123) });
        assert_eq!(shown(201, JSON, None, b"garbage"), Outcome::Sent { number: None });
        assert_eq!(shown(201, None, None, created), Outcome::Sent { number: None });
        assert_eq!(shown(201, None, None, b""), Outcome::Sent { number: None });
        assert_eq!(shown(200, JSON, None, br#"{"ok": false}"#), Outcome::Failed(MSG_GENERIC.into()));

        let msg = |status, ct, retry: Option<&str>, body: &[u8]| shown(status, ct, retry, body);
        let failed = |s: &str| Outcome::Failed(s.into());
        let limited = br#"{"ok": false, "error": "Slow down."}"#;
        assert_eq!(
            msg(429, JSON, Some("600"), limited),
            failed("Too many reports from this connection just now. Try again in 10 minutes.")
        );
        assert_eq!(msg(429, JSON, Some("61"), limited), failed("Too many reports from this connection just now. Try again in 2 minutes."));
        assert_eq!(msg(429, JSON, Some("30"), limited), failed("Too many reports from this connection just now. Try again in a minute."));
        // The host's firewall: plain text, no Retry-After.
        let firewall = msg(429, Some("text/plain"), None, b"Too Many Requests");
        assert_eq!(firewall, failed("Too many reports from this connection just now. Try again in about 10 minutes."));
        // A date in Retry-After isn't read.
        assert_eq!(msg(429, JSON, Some("Wed, 21 Oct 2026 07:28:00 GMT"), b""), firewall);

        assert_eq!(msg(503, JSON, None, br#"{"ok": false, "error": "Not configured."}"#), failed(MSG_UNAVAILABLE));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "The text is empty."}"#), failed("The text is empty."));
        // The relay's own sentence only when it is JSON, short and plain.
        assert_eq!(msg(400, Some("text/plain"), None, br#"{"ok": false, "error": "The text is empty."}"#), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "<html>bad</html>"}"#), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, br#"{"ok": false, "error": "line one\nline two"}"#), failed(MSG_REJECTED));
        let long = format!(r#"{{"ok": false, "error": "{}"}}"#, "word ".repeat(60));
        assert_eq!(msg(400, JSON, None, long.as_bytes()), failed(MSG_REJECTED));
        assert_eq!(msg(400, JSON, None, b"not json"), failed(MSG_REJECTED));
        for status in [200, 202, 204, 301, 302, 404, 405, 413, 500, 0] {
            assert_eq!(msg(status, JSON, None, br#"{"ok": false, "error": "Something internal."}"#), failed(MSG_GENERIC), "{status}");
        }
    }

    #[test]
    fn a_201_with_only_ok_is_sent_without_a_number() {
        assert_eq!(outcome(201, JSON, None, Some(br#"{"ok":true}"#)), (Outcome::Sent { number: None }, Category::Filed));
    }

    #[test]
    fn each_answer_has_its_category() {
        let category = |status| outcome(status, JSON, None, Some(b"{}")).1;
        assert_eq!(category(201), Category::Filed);
        assert_eq!(category(429), Category::RateLimited);
        assert_eq!(category(503), Category::Unavailable);
        assert_eq!(category(400), Category::Rejected);
        assert_eq!(category(502), Category::Unconfirmed);
        assert_eq!(category(504), Category::Unconfirmed);
        for status in [200, 202, 404, 500, 0] {
            assert_eq!(category(status), Category::Unexpected, "{status}");
        }
    }

    #[test]
    fn an_answer_whose_body_was_not_read_keeps_its_status_and_headers() {
        assert_eq!(outcome(201, JSON, None, None), (Outcome::Sent { number: None }, Category::Filed));
        let (wait, category) = outcome(429, JSON, Some("120"), None);
        assert_eq!(wait, Outcome::Failed("Too many reports from this connection just now. Try again in 2 minutes.".into()));
        assert_eq!(category, Category::RateLimited);
        assert_eq!(outcome(200, JSON, None, None), (Outcome::Failed(MSG_GENERIC.into()), Category::Unexpected));
        assert_eq!(outcome(400, JSON, None, None), (Outcome::Failed(MSG_REJECTED.into()), Category::Rejected));
        assert_eq!(outcome(502, JSON, None, None), (Outcome::Failed(MSG_UNCONFIRMED.into()), Category::Unconfirmed));
    }

    #[test]
    fn only_201_means_sent() {
        let generic = Outcome::Failed("The report couldn't be sent. Try again later.".into());
        assert_eq!(shown(200, Some("text/html"), None, b"<html>Welcome</html>"), generic);
        assert_eq!(shown(200, JSON, None, b"{}"), generic);
        assert_eq!(shown(200, JSON, None, br#"{"ok": true, "number": 5}"#), generic);
        assert_eq!(shown(204, None, None, b""), generic);
        // A 201 whose body can't be read still filed the issue.
        assert_eq!(shown(201, JSON, None, b"{not json"), Outcome::Sent { number: None });
        assert_eq!(shown(201, Some("text/html"), None, b"<html></html>"), Outcome::Sent { number: None });
    }

    #[test]
    fn gateway_errors_may_have_filed_it() {
        let unconfirmed = Outcome::Failed("We couldn't confirm that your report was filed. Sending again may create a duplicate.".into());
        for status in [502, 504] {
            assert_eq!(shown(status, JSON, None, br#"{"ok": false}"#), unconfirmed, "{status}");
            assert_eq!(shown(status, Some("text/html"), None, b"<html>Bad gateway</html>"), unconfirmed, "{status}");
        }
    }

    #[test]
    fn json_is_the_media_type_and_retry_after_plain_seconds() {
        let rejected = Outcome::Failed("The report service didn't accept this report. Check the text and try again.".into());
        let body = br#"{"ok": false, "error": "The text is empty."}"#;
        assert_eq!(shown(400, Some("text/plain; note=json"), None, body), rejected);
        assert_eq!(shown(400, Some("application/jsonx"), None, body), rejected);
        assert_eq!(shown(400, Some("application/problem+json"), None, body), rejected);
        let ok = Outcome::Failed("The text is empty.".into());
        assert_eq!(shown(400, Some("Application/JSON"), None, body), ok);
        assert_eq!(shown(400, Some(" application/json ; charset=utf-8"), None, body), ok);
        let wait = |retry| match shown(429, None, Some(retry), b"") {
            Outcome::Failed(m) => m,
            o => panic!("{o:?}"),
        };
        let generic = "Too many reports from this connection just now. Try again in about 10 minutes.";
        assert_eq!(wait("18446744073709551615"), generic);
        assert_eq!(wait("86401"), generic);
        assert_eq!(wait("+60"), generic);
        assert_eq!(wait("1.5"), generic);
        assert_eq!(wait("-1"), generic);
        assert_eq!(wait("86400"), "Too many reports from this connection just now. Try again in 1440 minutes.");
        assert_eq!(wait(" 120 "), "Too many reports from this connection just now. Try again in 2 minutes.");
    }

    #[test]
    fn nothing_from_an_answer_but_its_status_reaches_the_log() {
        let secret = "MY-SECRET-REPORT-TEXT";
        let error = format!(r#"{{"ok": false, "error": "{secret}", "number": 4242}}"#);
        let types = [Some("application/json"), Some(secret), None];
        for status in [200, 201, 400, 429, 500, 502, 503, 504] {
            for ct in types {
                let (o, category) = outcome(status, ct, Some(secret), Some(error.as_bytes()));
                let line = log_line(ReportKind::Bug, Some(status), Duration::from_millis(812), category, None);
                assert!(!line.contains(secret) && !line.contains("4242"), "{line}");
                assert!(line.contains(&format!("HTTP {status}")) && line.contains("812 ms"), "{line}");
                // The category agrees with the outcome.
                assert_eq!(matches!(o, Outcome::Sent { .. }), category == Category::Filed, "{status}");
            }
        }
        assert_eq!(
            log_line(ReportKind::Feedback, Some(201), Duration::from_millis(90), Category::Filed, None),
            "feedback: feedback report filed after 90 ms (HTTP 201)"
        );
        let (o, c) = no_answer(false);
        assert_eq!((o, c), (Outcome::Failed(MSG_NETWORK.into()), Category::NotSent));
        let line = log_line(ReportKind::Bug, None, Duration::from_secs(2), c, Some("couldn't resolve the name"));
        assert_eq!(line, "feedback: bug report not sent after 2000 ms: couldn't resolve the name");
        assert_eq!(no_answer(true), (Outcome::Failed(MSG_UNCONFIRMED.into()), Category::Unconfirmed));
    }
}

//! Self-update: the parts that don't need Windows, so they are tested on
//! any OS.
//!
//! Releases are published on GitHub (see `scripts/release.sh`) with three
//! files: `glean.exe`, its minisign signature, and `latest.json`, which
//! names the version, the download URL, the signature and the SHA-256.
//! glean reads `latest.json` from the "latest release" link, and installs
//! a download only if all of these hold:
//! - the minisign signature verifies against the public key built into
//!   this binary;
//! - the signature's trusted comment is exactly `glean <version>` (or
//!   `rewind <version>`, the name before the rename), so an older signed
//!   build can't be passed off as a newer one;
//! - the version is strictly newer than the running one;
//! - the SHA-256 matches, and the file is at most `MAX_EXE_BYTES`.
//!
//! The network, file swap and UI live in `platform::updater`.

use std::fmt;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The version of this build.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where the newest release's `latest.json` lives. GitHub redirects this to
/// the newest non-draft, non-prerelease release's asset.
pub const FEED_URL: &str = "https://github.com/NoahHendrickson/glean/releases/latest/download/latest.json";

/// Every download URL must start with this: the project's own releases.
pub const DOWNLOAD_PREFIX: &str = "https://github.com/NoahHendrickson/glean/releases/download/";

/// The same releases under the repo's name before it was renamed to glean.
/// GitHub redirects it; the bridge release, 0.4.0, uses it, since copies of
/// rewind accept no other address.
pub const LEGACY_DOWNLOAD_PREFIX: &str = "https://github.com/NoahHendrickson/rewind/releases/download/";

/// The names a release can be signed as (`<name> <version>`): glean, and
/// rewind before the rename.
const SIGNED_NAMES: [&str; 2] = ["glean", "rewind"];

/// The release signing key (minisign key ID E2283F2416F3455C). Only the
/// matching secret key can sign an update glean will install.
pub const PUBLIC_KEY: &str = "RWRcRfMWJD8o4jnOWLeVc+doBZEN3cl0GKRxGwM7T2JhEgA1ppSnBQ0Q";

/// The largest `glean.exe` accepted. The real one is a few MB.
pub const MAX_EXE_BYTES: usize = 50 * 1024 * 1024;

/// The largest `latest.json` accepted.
pub const MAX_FEED_BYTES: usize = 64 * 1024;

/// The command-line argument the old version passes to the new one, so it
/// waits for the old one to exit instead of quitting as a second instance.
pub const AFTER_UPDATE_ARG: &str = "--after-update";

/// A generic User-Agent with nothing about the user or the PC in it.
pub fn user_agent() -> String {
    format!("glean-updater/{CURRENT_VERSION}")
}

/// A `major.minor.patch` version. Nothing else (no pre-release or build
/// suffix) is accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// Parses "1.2.3" (an optional leading "v" is allowed, as in tag names).
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.');
        let mut next = || -> Option<u64> {
            let p = parts.next()?;
            // Digits only: no signs, spaces or empty parts. Leading zeros
            // ("01") are rejected so each version has one spelling.
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || (p.len() > 1 && p.starts_with('0')) {
                return None;
            }
            p.parse().ok()
        };
        let v = Version { major: next()?, minor: next()?, patch: next()? };
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// `latest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Release {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub pub_date: String,
    pub url: String,
    /// The whole `glean.exe.minisig` file.
    pub signature: String,
    /// SHA-256 of `glean.exe`, as hex.
    pub sha256: String,
}

impl Release {
    /// Parses and sanity-checks `latest.json`. The signature itself is only
    /// checked against the downloaded file, in `verify`.
    pub fn parse(json: &[u8]) -> Result<Self> {
        if json.len() > MAX_FEED_BYTES {
            bail!("the update feed is too large");
        }
        let r: Release = serde_json::from_slice(json).context("the update feed is malformed")?;
        if Version::parse(&r.version).is_none() {
            bail!("the update feed has an invalid version {:?}", r.version);
        }
        let ours = [DOWNLOAD_PREFIX, LEGACY_DOWNLOAD_PREFIX]
            .iter()
            .any(|prefix| r.url.starts_with(prefix) && r.url.len() > prefix.len());
        if !ours {
            bail!("the update feed points somewhere other than glean's GitHub releases");
        }
        if parse_hex32(&r.sha256).is_none() {
            bail!("the update feed has an invalid SHA-256");
        }
        minisign_verify::Signature::decode(&r.signature).map_err(|_| anyhow::anyhow!("the update feed has an invalid signature"))?;
        Ok(r)
    }

    pub fn parsed_version(&self) -> Option<Version> {
        Version::parse(&self.version)
    }

    /// Whether this release is strictly newer than `current`. An unparsable
    /// version on either side is never newer.
    pub fn is_newer_than(&self, current: &str) -> bool {
        match (self.parsed_version(), Version::parse(current)) {
            (Some(new), Some(cur)) => new > cur,
            _ => false,
        }
    }

    /// The first meaningful line of the release notes, without Markdown
    /// heading or list markers, for a one-line "What's new".
    pub fn summary(&self) -> Option<String> {
        self.notes
            .lines()
            .map(|l| l.trim().trim_start_matches(['#', '-', '*', ' ']).trim())
            .find(|l| !l.is_empty())
            .map(str::to_string)
    }
}

/// Parses a feed and returns the release if it is newer than `current`.
pub fn check(json: &[u8], current: &str) -> Result<Option<Release>> {
    let release = Release::parse(json)?;
    Ok(release.is_newer_than(current).then_some(release))
}

/// Checks a downloaded `glean.exe` against its release entry. Every check
/// must pass; see the module docs.
pub fn verify(exe: &[u8], release: &Release, current: &str, public_key: &str) -> Result<()> {
    if exe.len() > MAX_EXE_BYTES {
        bail!("the download is larger than {} MB", MAX_EXE_BYTES / (1024 * 1024));
    }
    if exe.is_empty() {
        bail!("the download is empty");
    }
    if !release.is_newer_than(current) {
        bail!("version {} is not newer than {current}", release.version);
    }
    let expected = parse_hex32(&release.sha256).context("the release has an invalid SHA-256")?;
    let actual: [u8; 32] = Sha256::digest(exe).into();
    if actual != expected {
        bail!("the download's SHA-256 doesn't match the release");
    }
    let key = minisign_verify::PublicKey::from_base64(public_key)
        .map_err(|e| anyhow::anyhow!("the built-in update key is invalid: {e}"))?;
    let sig = minisign_verify::Signature::decode(&release.signature)
        .map_err(|e| anyhow::anyhow!("the release signature is malformed: {e}"))?;
    // Legacy (non-prehashed) signatures are refused: minisign has made
    // prehashed ones by default for years, and the release script uses it.
    key.verify(exe, &sig, false).map_err(|e| anyhow::anyhow!("the download's signature is invalid: {e}"))?;
    // The trusted comment is covered by the signature, so this ties the
    // signed file to the version it claims to be.
    let comment = sig.trusted_comment();
    if !SIGNED_NAMES.iter().any(|name| comment == format!("{name} {}", release.version)) {
        bail!("the signature is for {comment:?}, not \"glean {}\"", release.version);
    }
    Ok(())
}

/// SHA-256 of `bytes` as lowercase hex, as `latest.json` stores it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_hex32(s: &str) -> Option<[u8; 32]> {
    let s = s.trim().as_bytes();
    if s.len() != 64 {
        return None;
    }
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; 32];
    for (i, pair) in s.chunks(2).enumerate() {
        out[i] = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}

/// Splits an `https://host/path` URL into the host and the path (with any
/// query). Anything but plain HTTPS on the default port is refused.
pub fn split_https_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_ok = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    host_ok.then_some((host, path))
}

/// The result of the last finished check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    Failed(String),
}

/// How the status line should look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Normal,
    /// An update is waiting.
    Good,
    Error,
}

/// What the app knows about updates, shown in the overlay's Settings tab.
/// Owned by the UI thread; workers report back through window messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateState {
    /// A check is running on a worker thread.
    pub checking: bool,
    /// The new version is being downloaded and verified.
    pub downloading: bool,
    /// The newest release, if it is newer than this build. Kept until a
    /// later check says this build is up to date.
    pub available: Option<Release>,
    pub last_check: Option<CheckOutcome>,
    /// Why the last install attempt didn't go ahead.
    pub install_error: Option<String>,
}

impl UpdateState {
    pub fn busy(&self) -> bool {
        self.checking || self.downloading
    }

    /// Marks a check as started. False if one is already running or an
    /// update is downloading.
    pub fn begin_check(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        self.checking = true;
        true
    }

    pub fn finish_check(&mut self, result: Result<Option<Release>, String>) {
        self.checking = false;
        match result {
            // Fresh release details: an earlier failed install is history.
            Ok(Some(release)) => {
                self.install_error = None;
                self.available = Some(release);
                self.last_check = None;
            }
            Ok(None) => {
                self.available = None;
                self.install_error = None;
                self.last_check = Some(CheckOutcome::UpToDate);
            }
            // A failed check keeps a release found earlier.
            Err(e) => self.last_check = Some(CheckOutcome::Failed(e)),
        }
    }

    /// Marks a download as started and returns the release to fetch. None
    /// if there is nothing to install or work is already running.
    pub fn begin_download(&mut self) -> Option<Release> {
        if self.busy() {
            return None;
        }
        let release = self.available.clone()?;
        self.downloading = true;
        self.install_error = None;
        Some(release)
    }

    /// The download or install didn't go ahead; the update stays offered.
    pub fn install_failed(&mut self, reason: String) {
        self.downloading = false;
        self.install_error = Some(reason);
    }

    /// The download is verified; the swap happens next.
    pub fn download_finished(&mut self) {
        self.downloading = false;
    }

    /// The first line of the last install error: what went wrong, in a few
    /// words. The lines after it say what to do (`error_details`).
    pub fn install_error_line(&self) -> Option<&str> {
        self.install_error.as_deref().map(|e| e.lines().next().unwrap_or_default())
    }

    /// Lines of an install error after its first, which say what to do.
    /// Shown under the status line, which only has room for one.
    pub fn error_details(&self) -> Vec<&str> {
        match &self.install_error {
            Some(e) => e.lines().skip(1).map(str::trim).filter(|l| !l.is_empty()).collect(),
            None => Vec::new(),
        }
    }

    /// The line next to the "Check for updates" button.
    pub fn status_line(&self) -> Option<(String, Tone)> {
        let version = self.available.as_ref().map(|r| r.version.as_str());
        if self.downloading {
            return Some(("Downloading...".into(), Tone::Normal));
        }
        if self.checking {
            return Some(("Checking...".into(), Tone::Normal));
        }
        if let Some(first) = self.install_error_line() {
            return Some((format!("Not updated: {first}"), Tone::Error));
        }
        if let Some(v) = version {
            return Some((format!("Update available {v}"), Tone::Good));
        }
        match &self.last_check {
            Some(CheckOutcome::UpToDate) => Some(("Up to date".into(), Tone::Normal)),
            Some(CheckOutcome::Failed(e)) => Some((format!("Couldn't check: {e}"), Tone::Error)),
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/update/fixture.bin");
    /// Signed by a throwaway test key with trusted comment "rewind 0.2.0",
    /// the name before the rename.
    const FIXTURE_SIG: &str = include_str!("../tests/fixtures/update/fixture.bin.minisig");
    const TEST_KEY_FILE: &str = include_str!("../tests/fixtures/update/test.pub");
    /// The same file signed by another throwaway key as "glean 0.2.0".
    const GLEAN_SIG: &str = include_str!("../tests/fixtures/update/fixture.bin.glean.minisig");
    const GLEAN_KEY_FILE: &str = include_str!("../tests/fixtures/update/test-glean.pub");

    fn test_key() -> &'static str {
        TEST_KEY_FILE.lines().nth(1).unwrap().trim()
    }

    fn glean_key() -> &'static str {
        GLEAN_KEY_FILE.lines().nth(1).unwrap().trim()
    }

    fn release(version: &str, bytes: &[u8]) -> Release {
        Release {
            version: version.into(),
            notes: String::new(),
            pub_date: "2026-12-10T12:00:00Z".into(),
            url: format!("{DOWNLOAD_PREFIX}v{version}/glean.exe"),
            signature: FIXTURE_SIG.into(),
            sha256: sha256_hex(bytes),
        }
    }

    #[test]
    fn versions() {
        let v = |s| Version::parse(s);
        assert_eq!(v("0.1.0"), Some(Version { major: 0, minor: 1, patch: 0 }));
        assert_eq!(v("v1.20.3"), Some(Version { major: 1, minor: 20, patch: 3 }));
        for bad in ["", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.3-beta", "1..3", "-1.2.3", "01.2.3", "1.2. 3", "+1.2.3"] {
            assert_eq!(v(bad), None, "{bad:?}");
        }
        // Numeric, not string, comparison.
        assert!(v("0.10.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("0.99.99"));
        assert!(v("0.1.1") > v("0.1.0"));
        assert_eq!(v("0.1.0"), v("v0.1.0"));
        assert_eq!(v("2.3.4").unwrap().to_string(), "2.3.4");
        assert!(Version::parse(CURRENT_VERSION).is_some(), "Cargo.toml version must be major.minor.patch");
    }

    #[test]
    fn newer_only() {
        let r = release("0.2.0", FIXTURE);
        assert!(r.is_newer_than("0.1.0"));
        assert!(r.is_newer_than("0.1.99"));
        assert!(!r.is_newer_than("0.2.0"));
        assert!(!r.is_newer_than("0.10.0"));
        assert!(!r.is_newer_than("garbage"));
    }

    fn feed(version: &str, url: &str, sha: &str) -> String {
        serde_json::json!({
            "version": version,
            "notes": "## Fixes\n- Clips no longer stutter.\n",
            "pub_date": "2026-12-10T12:00:00Z",
            "url": url,
            "signature": FIXTURE_SIG,
            "sha256": sha,
        })
        .to_string()
    }

    #[test]
    fn parses_feed() {
        let sha = sha256_hex(FIXTURE);
        let url = format!("{DOWNLOAD_PREFIX}v0.2.0/glean.exe");
        let r = Release::parse(feed("0.2.0", &url, &sha).as_bytes()).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.signature, FIXTURE_SIG);
        assert_eq!(r.summary().as_deref(), Some("Fixes"));
        assert_eq!(check(feed("0.2.0", &url, &sha).as_bytes(), "0.1.0").unwrap(), Some(r.clone()));
        assert_eq!(check(feed("0.2.0", &url, &sha).as_bytes(), "0.2.0").unwrap(), None);

        // Missing notes and date are fine; missing anything else isn't.
        let minimal = serde_json::json!({"version": "0.2.0", "url": url, "signature": FIXTURE_SIG, "sha256": sha});
        assert!(Release::parse(minimal.to_string().as_bytes()).is_ok());
        let no_sig = serde_json::json!({"version": "0.2.0", "url": url, "sha256": sha});
        assert!(Release::parse(no_sig.to_string().as_bytes()).is_err());

        assert!(Release::parse(b"not json").is_err());
        assert!(Release::parse(feed("0.2", &url, &sha).as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", "http://github.com/NoahHendrickson/glean/releases/download/v0.2.0/glean.exe", &sha).as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", "https://example.com/glean.exe", &sha).as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", "https://github.com/someone/else/releases/download/v0.2.0/glean.exe", &sha).as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", DOWNLOAD_PREFIX, &sha).as_bytes()).is_err());
        // The bridge release's address, under the old repo name.
        let legacy = format!("{LEGACY_DOWNLOAD_PREFIX}v0.4.0/glean.exe");
        assert!(Release::parse(feed("0.4.0", &legacy, &sha).as_bytes()).is_ok());
        assert!(Release::parse(feed("0.2.0", LEGACY_DOWNLOAD_PREFIX, &sha).as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", &url, "abc").as_bytes()).is_err());
        assert!(Release::parse(feed("0.2.0", &url, &"g".repeat(64)).as_bytes()).is_err());
        let huge = " ".repeat(MAX_FEED_BYTES + 1);
        assert!(Release::parse(huge.as_bytes()).is_err());
    }

    #[test]
    fn verifies_a_real_signature() {
        let r = release("0.2.0", FIXTURE);
        verify(FIXTURE, &r, "0.1.0", test_key()).unwrap();
        // Upper-case hex in the feed is fine too.
        let upper = Release { sha256: r.sha256.to_uppercase(), ..r.clone() };
        verify(FIXTURE, &upper, "0.1.0", test_key()).unwrap();
    }

    #[test]
    fn accepts_both_names() {
        // "rewind 0.2.0" above; "glean 0.2.0" here.
        let r = Release { signature: GLEAN_SIG.into(), ..release("0.2.0", FIXTURE) };
        verify(FIXTURE, &r, "0.1.0", glean_key()).unwrap();
        // Still bound to its version and key.
        let r = Release { signature: GLEAN_SIG.into(), ..release("0.3.0", FIXTURE) };
        let e = verify(FIXTURE, &r, "0.1.0", glean_key()).unwrap_err();
        assert!(e.to_string().contains("glean 0.2.0"), "{e}");
        let r = Release { signature: GLEAN_SIG.into(), ..release("0.2.0", FIXTURE) };
        assert!(verify(FIXTURE, &r, "0.1.0", test_key()).is_err());
    }

    #[test]
    fn rejects_tampered_bytes() {
        let mut bytes = FIXTURE.to_vec();
        bytes[3] ^= 1;
        // With the feed's original hash: the hash check catches it.
        let r = release("0.2.0", FIXTURE);
        let e = verify(&bytes, &r, "0.1.0", test_key()).unwrap_err();
        assert!(e.to_string().contains("SHA-256"), "{e}");
        // With a hash that matches the tampered file: the signature does.
        let r = release("0.2.0", &bytes);
        let e = verify(&bytes, &r, "0.1.0", test_key()).unwrap_err();
        assert!(e.to_string().contains("signature is invalid"), "{e}");
    }

    #[test]
    fn rejects_another_key() {
        // The real release key didn't sign the fixture.
        let r = release("0.2.0", FIXTURE);
        let e = verify(FIXTURE, &r, "0.1.0", PUBLIC_KEY).unwrap_err();
        assert!(e.to_string().contains("signature is invalid"), "{e}");
        assert!(minisign_verify::PublicKey::from_base64(PUBLIC_KEY).is_ok(), "the release key must decode");
    }

    #[test]
    fn rejects_a_replayed_version() {
        // A validly signed 0.2.0 presented as 0.3.0: the trusted comment
        // doesn't match.
        let r = release("0.3.0", FIXTURE);
        let e = verify(FIXTURE, &r, "0.1.0", test_key()).unwrap_err();
        assert!(e.to_string().contains("rewind 0.2.0"), "{e}");
        // And a signed build that isn't newer than what's running.
        let r = release("0.2.0", FIXTURE);
        assert!(verify(FIXTURE, &r, "0.2.0", test_key()).is_err());
        assert!(verify(FIXTURE, &r, "0.3.0", test_key()).is_err());
    }

    #[test]
    fn rejects_bad_sizes_and_signatures() {
        let r = release("0.2.0", FIXTURE);
        assert!(verify(&[], &release("0.2.0", &[]), "0.1.0", test_key()).is_err());
        let big = vec![0u8; MAX_EXE_BYTES + 1];
        let e = verify(&big, &r, "0.1.0", test_key()).unwrap_err();
        assert!(e.to_string().contains("larger"), "{e}");
        let garbled = Release { signature: "untrusted comment: x\nnot base64\n".into(), ..r.clone() };
        assert!(verify(FIXTURE, &garbled, "0.1.0", test_key()).is_err());
        // A signature with its trusted comment edited no longer verifies.
        let edited = Release { signature: FIXTURE_SIG.replace("rewind 0.2.0", "rewind 0.3.0"), ..release("0.3.0", FIXTURE) };
        let e = verify(FIXTURE, &edited, "0.1.0", test_key()).unwrap_err();
        assert!(e.to_string().contains("signature is invalid"), "{e}");
    }

    #[test]
    fn urls() {
        assert_eq!(split_https_url(FEED_URL), Some(("github.com", "/NoahHendrickson/glean/releases/latest/download/latest.json")));
        assert_eq!(split_https_url("https://example.com"), Some(("example.com", "/")));
        assert_eq!(split_https_url("https://a.b/c?d=e"), Some(("a.b", "/c?d=e")));
        assert_eq!(split_https_url("http://example.com/x"), None);
        assert_eq!(split_https_url("https://user@example.com/x"), None);
        assert_eq!(split_https_url("https://example.com:8443/x"), None);
        assert_eq!(split_https_url("https:///x"), None);
        assert!(user_agent().starts_with("glean-updater/"));
    }

    #[test]
    fn summary_line() {
        let mut r = release("0.2.0", FIXTURE);
        assert_eq!(r.summary(), None);
        r.notes = "\n\n  - Faster saves\n- Other\n".into();
        assert_eq!(r.summary().as_deref(), Some("Faster saves"));
        r.notes = "# glean 0.2.0".into();
        assert_eq!(r.summary().as_deref(), Some("glean 0.2.0"));
    }

    #[test]
    fn state_machine() {
        let mut s = UpdateState::default();
        assert_eq!(s.status_line(), None);
        assert_eq!(s.begin_download(), None, "nothing to install yet");

        assert!(s.begin_check());
        assert!(!s.begin_check(), "one check at a time");
        assert_eq!(s.status_line().unwrap().0, "Checking...");
        s.finish_check(Err("no internet connection".into()));
        assert_eq!(s.status_line(), Some(("Couldn't check: no internet connection".into(), Tone::Error)));

        assert!(s.begin_check());
        s.finish_check(Ok(None));
        assert_eq!(s.status_line(), Some(("Up to date".into(), Tone::Normal)));

        let r = release("0.2.0", FIXTURE);
        assert!(s.begin_check());
        s.finish_check(Ok(Some(r.clone())));
        assert_eq!(s.status_line(), Some(("Update available 0.2.0".into(), Tone::Good)));

        // A failed check later keeps the update on offer.
        assert!(s.begin_check());
        s.finish_check(Err("timed out".into()));
        assert_eq!(s.available, Some(r.clone()));

        assert_eq!(s.begin_download(), Some(r.clone()));
        assert!(!s.begin_check(), "no checks while downloading");
        assert_eq!(s.begin_download(), None, "one download at a time");
        assert_eq!(s.status_line().unwrap().0, "Downloading...");
        s.install_failed("a recording started".into());
        assert_eq!(s.status_line(), Some(("Not updated: a recording started".into(), Tone::Error)));
        assert_eq!(s.available, Some(r.clone()), "still offered after a failure");
        assert!(s.error_details().is_empty());
        s.install_failed("the folder isn't writable\nMove glean.exe.\n".into());
        assert_eq!(s.status_line().unwrap().0, "Not updated: the folder isn't writable");
        assert_eq!(s.error_details(), vec!["Move glean.exe."]);

        // A check that finds the same release clears it too.
        assert!(s.begin_check());
        s.finish_check(Ok(Some(r.clone())));
        assert_eq!(s.install_error, None);

        // Retrying clears the error.
        s.install_failed("the folder isn't writable".into());
        assert_eq!(s.begin_download(), Some(r.clone()));
        assert_eq!(s.install_error, None);
        s.download_finished();
        assert!(!s.busy());

        // Once up to date, the offer goes away.
        assert!(s.begin_check());
        s.finish_check(Ok(None));
        assert_eq!(s.available, None);
    }
}

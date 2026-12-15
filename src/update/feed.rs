use std::cmp::Ordering;
use std::fmt;

use base64ct::{Base64, Encoding};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use reqwest::Url;
use serde::{Deserialize, Serialize};

use super::status::UpdateFailure;

/// Prefix of every signed feed message for domain separation.
pub const SIGNING_CONTEXT: &[u8] = b"unified-input-update-feed-v1\n";

pub const SCHEMA: u32 = 1;

pub const CHANNEL: &str = "stable";

/// Archive kind installed by the in-app macOS updater (ZIP holding `Unified Input.app`).
pub const KIND_APP_ZIP: &str = "app-zip";

/// Disk image kind offered for manual macOS downloads, if present.
pub const KIND_DMG: &str = "dmg";

/// Feeds larger than this are refused unread.
pub const MAX_FEED_BYTES: usize = 64 * 1024;

/// Archives larger than this are refused.
pub const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    pub payload: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub schema: u32,
    pub app: String,
    pub channel: String,
    pub version: String,
    pub build: u64,
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_url: Option<String>,
    pub artifacts: Vec<Artifact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub os: String,
    pub arch: String,
    pub kind: String,
    pub minimum_os: String,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

impl Release {
    pub fn artifact(&self, os: &str, arch: &str, kind: &str) -> Option<&Artifact> {
        self.artifacts
            .iter()
            .find(|artifact| artifact.os == os && artifact.arch == arch && artifact.kind == kind)
    }
}

#[derive(Debug, Clone)]
pub struct Origins {
    pub artifact_prefix: String,
    pub notes_prefix: String,
    pub redirect_hosts: Vec<String>,
    pub https_only: bool,
}

impl Origins {
    pub fn github() -> Self {
        Self {
            artifact_prefix: "https://github.com/rselbach/unified-input/releases/download/"
                .to_owned(),
            notes_prefix: "https://github.com/rselbach/unified-input/".to_owned(),
            redirect_hosts: [
                "github.com",
                "objects.githubusercontent.com",
                "release-assets.githubusercontent.com",
                "rselbach.github.io",
            ]
            .map(str::to_owned)
            .to_vec(),
            https_only: true,
        }
    }

    pub fn allows_artifact(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        if !url.starts_with(self.artifact_prefix.as_str()) {
            return false;
        }
        let rest = &url[self.artifact_prefix.len()..];
        self.allows_scheme(&parsed)
            && (!self.https_only || parsed.port().is_none())
            && parsed.as_str() == url
            && !rest.is_empty()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && !has_traversal_segment(rest)
    }

    pub fn allows_notes(&self, url: &str) -> bool {
        let Ok(parsed) = Url::parse(url) else {
            return false;
        };
        if !url.starts_with(self.notes_prefix.as_str()) {
            return false;
        }
        let rest = &url[self.notes_prefix.len()..];
        self.allows_scheme(&parsed)
            && (!self.https_only || parsed.port().is_none())
            && parsed.as_str() == url
            && !rest.is_empty()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && !has_traversal_segment(rest)
    }

    pub fn allows_redirect(&self, url: &Url) -> bool {
        self.allows_scheme(url)
            && (!self.https_only || url.port().is_none())
            && url.username().is_empty()
            && url.password().is_none()
            && url
                .host_str()
                .is_some_and(|host| self.redirect_hosts.iter().any(|allowed| allowed == host))
    }

    fn allows_scheme(&self, url: &Url) -> bool {
        match url.scheme() {
            "https" => true,
            "http" => !self.https_only,
            _ => false,
        }
    }
}

fn has_traversal_segment(rest: &str) -> bool {
    rest.split('/').any(|seg| {
        seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case("%2e")
            || seg.eq_ignore_ascii_case("%2e%2e")
            || seg.eq_ignore_ascii_case("%2e.")
            || seg.eq_ignore_ascii_case(".%2e")
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedError {
    Malformed(String),
    BadSignature,
    WrongIdentity(String),
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(why) => write!(f, "malformed update feed: {why}"),
            Self::BadSignature => f.write_str("the update feed's signature does not verify"),
            Self::WrongIdentity(why) => write!(f, "the update feed is not Unified Input's: {why}"),
        }
    }
}

impl std::error::Error for FeedError {}

/// Parses a base64 Ed25519 verifying public key.
pub fn verifying_key(base64: &str) -> Result<VerifyingKey, String> {
    let bytes = Base64::decode_vec(base64.trim())
        .map_err(|error| format!("public key is not base64: {error}"))?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "public key is not 32 bytes".to_owned())?;
    VerifyingKey::from_bytes(&bytes).map_err(|error| format!("invalid public key: {error}"))
}

/// Parses a base64 32-byte Ed25519 seed.
pub fn signing_key(base64: &str) -> Result<SigningKey, String> {
    let bytes = Base64::decode_vec(base64.trim())
        .map_err(|_| "the signing key is not base64".to_owned())?;
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "the signing key is not a 32-byte Ed25519 seed".to_owned())?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Signs `release` with `key` and encodes the JSON envelope.
pub fn seal(release: &Release, key: &SigningKey) -> Vec<u8> {
    let payload = serde_json::to_vec(release).unwrap_or_default();
    let signature = key.sign(&signed_message(&payload));
    let envelope = Envelope {
        payload: Base64::encode_string(&payload),
        signature: Base64::encode_string(&signature.to_bytes()),
    };
    let mut bytes = serde_json::to_vec_pretty(&envelope).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

/// Verifies `feed` against `key`, Unified Input's identity, and `origins` before parsing payload fields.
pub fn open(feed: &[u8], key: &VerifyingKey, origins: &Origins) -> Result<Release, FeedError> {
    let malformed = |why: &str| FeedError::Malformed(why.to_owned());
    if feed.len() > MAX_FEED_BYTES {
        return Err(malformed("too large"));
    }
    let envelope: Envelope =
        serde_json::from_slice(feed).map_err(|_| malformed("not an envelope"))?;
    let payload = Base64::decode_vec(&envelope.payload)
        .map_err(|_| malformed("payload is not base64"))?;
    let signature = Base64::decode_vec(&envelope.signature)
        .ok()
        .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
        .ok_or_else(|| malformed("signature is not 64 base64 bytes"))?;
    key.verify_strict(
        &signed_message(&payload),
        &Signature::from_bytes(&signature),
    )
    .map_err(|_| FeedError::BadSignature)?;
    let release: Release =
        serde_json::from_slice(&payload).map_err(|error| malformed(&error.to_string()))?;
    check(&release, origins)?;
    Ok(release)
}

fn signed_message(payload: &[u8]) -> Vec<u8> {
    [SIGNING_CONTEXT, payload].concat()
}

fn check(release: &Release, origins: &Origins) -> Result<(), FeedError> {
    let identity = |why: String| Err(FeedError::WrongIdentity(why));
    let malformed = |why: String| Err(FeedError::Malformed(why));
    if release.schema != SCHEMA {
        return identity(format!("schema {}", release.schema));
    }
    if release.app != super::BUNDLE_ID {
        return identity(format!("app {}", release.app));
    }
    if release.channel != CHANNEL {
        return identity(format!("channel {}", release.channel));
    }
    if !is_version(&release.version) {
        return malformed(format!("version {:?}", release.version));
    }
    if release.build == 0 {
        return malformed("build 0".to_owned());
    }
    if !is_rfc3339(&release.published_at) {
        return malformed(format!("published_at {:?}", release.published_at));
    }
    if let Some(notes) = &release.notes_url
        && !origins.allows_notes(notes)
    {
        return malformed(format!("notes URL {notes}"));
    }
    for artifact in &release.artifacts {
        if artifact.os.is_empty() || artifact.arch.is_empty() || artifact.kind.is_empty() {
            return malformed("empty artifact metadata".to_owned());
        }
        if !is_sha256(&artifact.sha256) {
            return malformed(format!("SHA-256 of {}", artifact.url));
        }
        if artifact.size == 0 || artifact.size > MAX_ARTIFACT_BYTES {
            return malformed(format!("size of {}", artifact.url));
        }
        if OsVersion::parse(&artifact.minimum_os).is_none() {
            return malformed(format!("minimum OS {:?}", artifact.minimum_os));
        }
        if !origins.allows_artifact(&artifact.url) {
            return malformed(format!("artifact URL {}", artifact.url));
        }
    }
    Ok(())
}

/// Validates a strict RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|[+-]HH:MM)`).
pub fn is_rfc3339(text: &str) -> bool {
    let b = text.as_bytes();
    if b.len() < 20 {
        return false;
    }
    let digits = |range: std::ops::Range<usize>| -> Option<u32> {
        let slice = b.get(range)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    let (Some(year), Some(month), Some(day)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return false;
    };
    if b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't') {
        return false;
    }
    let (Some(hour), Some(minute), Some(second)) = (digits(11..13), digits(14..16), digits(17..19))
    else {
        return false;
    };
    if b[13] != b':' || b[16] != b':' {
        return false;
    }
    if !(1..=12).contains(&month) || day == 0 {
        return false;
    }
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    if day > max_day || hour > 23 || minute > 59 || second > 60 {
        return false;
    }
    let mut pos = 19;
    if b.get(pos) == Some(&b'.') {
        pos += 1;
        let frac_start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == frac_start {
            return false;
        }
    }
    match b.get(pos) {
        Some(b'Z' | b'z') => pos + 1 == b.len(),
        Some(b'+' | b'-') => {
            if pos + 6 != b.len() || b[pos + 3] != b':' {
                return false;
            }
            let (Some(oh), Some(om)) = (digits(pos + 1..pos + 3), digits(pos + 4..pos + 6)) else {
                return false;
            };
            oh <= 23 && om <= 59
        }
        _ => false,
    }
}

fn is_version(text: &str) -> bool {
    (1..=64).contains(&text.len())
        && text.as_bytes()[0].is_ascii_digit()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

pub(crate) fn is_sha256(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Dotted OS version such as `"14.0"` or `"15.3.1"`; missing components default to zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OsVersion([u32; 3]);

impl OsVersion {
    /// Parses `"14"`, `"14.0"`, or `"14.0.1"`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = [0; 3];
        for (index, part) in text.trim().split('.').enumerate() {
            let slot = parts.get_mut(index)?;
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            *slot = part.parse().ok()?;
        }
        Some(Self(parts))
    }
}

impl PartialOrd for OsVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OsVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

/// Running self-replaceable install description (used on macOS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub build: u64,
    pub os_version: OsVersion,
    pub replaceable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    RequiresNewerOs { minimum_os: String },
    Install(Artifact),
    DownloadOnly(Artifact),
}

/// Decides what `release` means for `install`. Only a strictly higher build is an update.
pub fn decide(release: &Release, install: &Install) -> Decision {
    if release.build <= install.build {
        return Decision::UpToDate;
    }
    let zip = release.artifact(super::OS, super::ARCH, KIND_APP_ZIP);
    let dmg = release.artifact(super::OS, super::ARCH, KIND_DMG);
    let chosen = match install.replaceable {
        true => zip,
        false => dmg.or(zip),
    };
    let Some(artifact) = chosen else {
        return Decision::UpToDate;
    };
    let minimum = OsVersion::parse(&artifact.minimum_os).unwrap_or(OsVersion([u32::MAX; 3]));
    if minimum > install.os_version {
        return Decision::RequiresNewerOs {
            minimum_os: artifact.minimum_os.clone(),
        };
    }
    match install.replaceable {
        true => Decision::Install(artifact.clone()),
        false => Decision::DownloadOnly(artifact.clone()),
    }
}

/// Externally managed package target (e.g., Linux `deb`, `rpm`, `pkg.tar.zst`, `tar.gz`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadTarget {
    /// Installed semantic version; equal or older versions are never offered.
    pub version: semver::Version,
    /// Feed platform, such as `"linux"`.
    pub os: String,
    /// Feed architecture, such as `"x86_64"` or `"arm64"`.
    pub arch: String,
    /// Package kind, such as `"deb"`, `"rpm"`, `"pkg.tar.zst"`, or `"tar.gz"`.
    pub kind: String,
}

impl DownloadTarget {
    pub fn decide(&self, release: &Release) -> Result<Option<Artifact>, UpdateFailure> {
        let version =
            semver::Version::parse(&release.version).map_err(|_| UpdateFailure::Untrusted)?;
        if !version.cmp_precedence(&self.version).is_gt() {
            return Ok(None);
        }
        release
            .artifact(&self.os, &self.arch, &self.kind)
            .cloned()
            .map(Some)
            .ok_or(UpdateFailure::Check)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; 32])
    }

    fn artifact(os: &str, arch: &str, kind: &str, minimum_os: &str) -> Artifact {
        Artifact {
            os: os.to_owned(),
            arch: arch.to_owned(),
            kind: kind.to_owned(),
            minimum_os: minimum_os.to_owned(),
            url: format!(
                "https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput-0.2.0-{os}-{arch}.{kind}"
            ),
            size: 1024,
            sha256: SHA.to_owned(),
        }
    }

    fn release() -> Release {
        Release {
            schema: SCHEMA,
            app: super::super::BUNDLE_ID.to_owned(),
            channel: CHANNEL.to_owned(),
            version: "0.2.0".to_owned(),
            build: 42,
            published_at: "2026-12-15T12:00:00Z".to_owned(),
            notes_url: Some(
                "https://github.com/rselbach/unified-input/releases/tag/v0.2.0".to_owned(),
            ),
            artifacts: vec![
                artifact(super::super::OS, super::super::ARCH, KIND_APP_ZIP, "14.0"),
                artifact(super::super::OS, super::super::ARCH, KIND_DMG, "14.0"),
            ],
        }
    }

    fn open_with(feed: &[u8], seed: u8) -> Result<Release, FeedError> {
        open(feed, &key(seed).verifying_key(), &Origins::github())
    }

    fn reseal_payload(feed: &[u8], edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut envelope: Envelope = serde_json::from_slice(feed).unwrap();
        let mut payload = Base64::decode_vec(&envelope.payload).unwrap();
        edit(&mut payload);
        envelope.payload = Base64::encode_string(&payload);
        serde_json::to_vec(&envelope).unwrap()
    }

    #[test]
    fn a_sealed_release_opens_with_the_matching_key_only() {
        let feed = seal(&release(), &key(1));
        assert_eq!(open_with(&feed, 1).unwrap(), release());
        assert_eq!(open_with(&feed, 2), Err(FeedError::BadSignature));
    }

    #[test]
    fn tampering_with_the_payload_breaks_the_signature() {
        let feed = seal(&release(), &key(1));
        let tampered = reseal_payload(&feed, |payload| {
            let text = String::from_utf8(payload.clone()).unwrap();
            *payload = text.replace("\"build\":42", "\"build\":43").into_bytes();
        });
        assert_eq!(open_with(&tampered, 1), Err(FeedError::BadSignature));
    }

    #[test]
    fn raw_signature_without_domain_context_fails() {
        let payload = serde_json::to_vec(&release()).unwrap();
        let raw = key(1).sign(&payload);
        let envelope = Envelope {
            payload: Base64::encode_string(&payload),
            signature: Base64::encode_string(&raw.to_bytes()),
        };
        let feed = serde_json::to_vec(&envelope).unwrap();
        assert_eq!(open_with(&feed, 1), Err(FeedError::BadSignature));
    }

    #[test]
    fn identity_and_fields_are_checked_after_the_signature() {
        type Edit = fn(&mut Release);
        let cases: HashMap<&str, (Edit, bool)> = HashMap::from([
            (
                "another app",
                (
                    (|r: &mut Release| r.app = "edu.greendale.unified-input".to_owned()) as Edit,
                    true,
                ),
            ),
            ("another channel", (|r| r.channel = "beta".to_owned(), true)),
            ("a future schema", (|r| r.schema = 2, true)),
            (
                "an unsafe version",
                (|r| r.version = "../0.2.0".to_owned(), false),
            ),
            ("build 0", (|r| r.build = 0, false)),
            (
                "bad published_at",
                (|r| r.published_at = "yesterday".to_owned(), false),
            ),
            (
                "a bad hash",
                (|r| r.artifacts[0].sha256 = "AB".repeat(32), false),
            ),
            ("an empty artifact", (|r| r.artifacts[0].size = 0, false)),
            (
                "a bad minimum OS",
                (|r| r.artifacts[0].minimum_os = "14.x".to_owned(), false),
            ),
            (
                "a download elsewhere",
                (
                    |r| {
                        r.artifacts[0].url =
                            "https://greendale.edu/rselbach/unified-input/releases/download/x.zip"
                                .to_owned()
                    },
                    false,
                ),
            ),
            (
                "notes elsewhere",
                (
                    |r| r.notes_url = Some("https://greendale.edu/notes".to_owned()),
                    false,
                ),
            ),
            (
                "notes query",
                (
                    |r| {
                        r.notes_url = Some(
                            "https://github.com/rselbach/unified-input/releases/tag/v0.2.0?t=1"
                                .to_owned(),
                        )
                    },
                    false,
                ),
            ),
            (
                "notes fragment",
                (
                    |r| {
                        r.notes_url = Some(
                            "https://github.com/rselbach/unified-input/releases/tag/v0.2.0#top"
                                .to_owned(),
                        )
                    },
                    false,
                ),
            ),
        ]);
        for (name, (edit, identity)) in cases {
            let mut tc = release();
            edit(&mut tc);
            let got = open_with(&seal(&tc, &key(1)), 1).unwrap_err();
            let want = match identity {
                true => matches!(got, FeedError::WrongIdentity(_)),
                false => matches!(got, FeedError::Malformed(_)),
            };
            assert!(want, "{name}: {got:?}");
        }
    }

    #[test]
    fn malformed_envelopes_are_refused() {
        let cases = HashMap::from([
            ("not json", b"Troy and Abed in the morning".to_vec()),
            ("empty object", b"{}".to_vec()),
            (
                "short signature",
                br#"{"payload":"e30=","signature":"AAAA"}"#.to_vec(),
            ),
            ("too large", vec![b' '; MAX_FEED_BYTES + 1]),
        ]);
        for (name, feed) in cases {
            assert!(
                matches!(open_with(&feed, 1), Err(FeedError::Malformed(_))),
                "{name}"
            );
        }
    }

    #[test]
    fn artifact_and_notes_urls_reject_traversal_and_query_fragments() {
        let origins = Origins::github();
        assert!(origins.allows_artifact(
            "https://github.com/rselbach/unified-input/releases/download/v0.2.0/UnifiedInput-0.2.0-macos-arm64.zip"
        ));
        for bad in [
            "http://github.com/rselbach/unified-input/releases/download/v0.2.0/x.zip",
            "https://github.com/rselbach/unified-input/releases/download/",
            "https://github.com/rselbach/unified-input/releases/download/../../evil/x.zip",
            "https://github.com/rselbach/unified-input/releases/download/v2/%2e%2e/x.zip",
            "https://github.com/rselbach/unified-input/releases/download/v2/%2E%2E/x.zip",
            "https://github.com/rselbach/unified-input/releases/download/v2/x.zip?token=1",
            "https://github.com/rselbach/unified-input/releases/download/v2/x.zip#frag",
            "https://github.com/rselbach/unified-input-evil/releases/download/v2/x.zip",
        ] {
            assert!(!origins.allows_artifact(bad), "{bad}");
        }
        assert!(origins.allows_notes(
            "https://github.com/rselbach/unified-input/releases/tag/v0.2.0"
        ));
        for bad_notes in [
            "https://github.com/rselbach/unified-input/",
            "https://github.com/rselbach/unified-input/releases/tag/v0.2.0?foo=bar",
            "https://github.com/rselbach/unified-input/releases/tag/v0.2.0#section",
            "https://github.com/rselbach/unified-input/%2e%2e/other",
            "https://greendale.edu/notes",
        ] {
            assert!(!origins.allows_notes(bad_notes), "{bad_notes}");
        }
    }

    #[test]
    fn rfc3339_validation() {
        for good in [
            "2026-12-15T12:00:00Z",
            "2024-02-29T23:59:59.123456+02:30",
            "2026-01-01t00:00:00-05:00",
        ] {
            assert!(is_rfc3339(good), "{good}");
        }
        for bad in [
            "",
            "2026-12-15",
            "2025-02-29T12:00:00Z",
            "2026-13-01T12:00:00Z",
            "2026-12-15T24:00:00Z",
            "2026-12-15T12:00:00.",
            "2026-12-15T12:00:00",
            "2026-12-15T12:00:00+25:00",
        ] {
            assert!(!is_rfc3339(bad), "{bad}");
        }
    }

    #[test]
    fn decisions_respect_build_replaceability_and_minimum_os() {
        let install = |build, os: &str, replaceable| Install {
            build,
            os_version: OsVersion::parse(os).unwrap(),
            replaceable,
        };
        let mut newer_os = release();
        newer_os.artifacts[0].minimum_os = "15.1".to_owned();
        let mut dmg_only = release();
        dmg_only.artifacts.retain(|a| a.kind == KIND_DMG);

        assert_eq!(decide(&release(), &install(42, "14.0", true)), Decision::UpToDate);
        assert_eq!(decide(&release(), &install(43, "14.0", true)), Decision::UpToDate);
        assert_eq!(
            decide(&release(), &install(41, "14.0", true)),
            Decision::Install(artifact(
                super::super::OS,
                super::super::ARCH,
                KIND_APP_ZIP,
                "14.0"
            ))
        );
        assert_eq!(
            decide(&release(), &install(41, "14.0", false)),
            Decision::DownloadOnly(artifact(
                super::super::OS,
                super::super::ARCH,
                KIND_DMG,
                "14.0"
            ))
        );
        assert_eq!(
            decide(&newer_os, &install(41, "15.0", true)),
            Decision::RequiresNewerOs {
                minimum_os: "15.1".to_owned()
            }
        );
        assert_eq!(decide(&dmg_only, &install(41, "14.0", true)), Decision::UpToDate);
    }

    #[test]
    fn download_target_compares_semver_precedence_and_matches_package() {
        let linux_deb = artifact("linux", "x86_64", "deb", "0");
        let mut rel = release();
        rel.version = "0.2.0".to_owned();
        rel.artifacts = vec![linux_deb.clone()];

        let target = DownloadTarget {
            version: semver::Version::parse("0.1.0").unwrap(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            kind: "deb".to_owned(),
        };
        assert_eq!(target.decide(&rel), Ok(Some(linux_deb)));

        // Equal or older semver (including build metadata ignored by cmp_precedence) -> UpToDate (None).
        let same = DownloadTarget {
            version: semver::Version::parse("0.2.0+greendale").unwrap(),
            ..target.clone()
        };
        assert_eq!(same.decide(&rel), Ok(None));

        let newer_installed = DownloadTarget {
            version: semver::Version::parse("0.3.0").unwrap(),
            ..target.clone()
        };
        assert_eq!(newer_installed.decide(&rel), Ok(None));

        // Missing package kind returns Check error.
        let rpm = DownloadTarget {
            kind: "rpm".to_owned(),
            ..target.clone()
        };
        assert_eq!(rpm.decide(&rel), Err(UpdateFailure::Check));

        // Invalid semver in feed returns Untrusted.
        rel.version = "not-semver".to_owned();
        assert_eq!(target.decide(&rel), Err(UpdateFailure::Untrusted));
    }

    #[test]
    fn the_pinned_key_parses() {
        verifying_key(super::super::PUBLIC_KEY).unwrap();
    }
}

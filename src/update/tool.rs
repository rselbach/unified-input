//! Release signing and verification CLI for `unified-input update-tool`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use ed25519_dalek::{SigningKey, VerifyingKey};

use super::feed::{self, Artifact, KIND_APP_ZIP, Origins, Release};
use super::transport::{Transport, sha256_file};

const MAX_KEY_STDIN_BYTES: u64 = 4096;

pub async fn main(args: &[&str]) -> Result<()> {
    match args.first().copied() {
        Some("sign-feed") => sign_feed(&args[1..], std::io::stdin()),
        Some("verify-feed") => verify_feed(&args[1..]).await,
        _ => bail!("usage: unified-input update-tool sign-feed|verify-feed ..."),
    }
}

struct ParsedArgs {
    options: HashMap<String, String>,
    repeated: HashMap<String, Vec<String>>,
    flags: Vec<String>,
    positional: Vec<String>,
}

impl ParsedArgs {
    fn parse(
        args: &[&str],
        single_options: &[&str],
        repeated_options: &[&str],
        flags: &[&str],
    ) -> Result<Self> {
        let mut parsed = Self {
            options: HashMap::new(),
            repeated: HashMap::new(),
            flags: Vec::new(),
            positional: Vec::new(),
        };
        let mut iter = args.iter();
        while let Some(&arg) = iter.next() {
            let Some(name) = arg.strip_prefix("--") else {
                parsed.positional.push(arg.to_owned());
                continue;
            };
            if flags.contains(&name) {
                parsed.flags.push(name.to_owned());
                continue;
            }
            if repeated_options.contains(&name) {
                let value = iter
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--{name} needs a value"))?;
                parsed
                    .repeated
                    .entry(name.to_owned())
                    .or_default()
                    .push((*value).to_owned());
                continue;
            }
            if single_options.contains(&name) {
                let value = iter
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--{name} needs a value"))?;
                parsed.options.insert(name.to_owned(), (*value).to_owned());
                continue;
            }
            bail!("unknown option --{name}");
        }
        Ok(parsed)
    }

    fn get(&self, name: &str) -> Result<&str> {
        self.options
            .get(name)
            .map(String::as_str)
            .ok_or_else(|| anyhow::anyhow!("missing --{name}"))
    }

    fn flag(&self, name: &str) -> bool {
        self.flags.iter().any(|flag| flag == name)
    }
}

fn read_signing_key(reader: impl Read, pinned: &VerifyingKey) -> Result<SigningKey> {
    let mut text = String::new();
    reader
        .take(MAX_KEY_STDIN_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| anyhow::anyhow!("could not read the key from stdin: {error}"))?;
    if text.len() as u64 > MAX_KEY_STDIN_BYTES {
        bail!("signing key input exceeds {MAX_KEY_STDIN_BYTES} bytes");
    }
    let key = feed::signing_key(&text).map_err(anyhow::Error::msg)?;
    if key.verifying_key() != *pinned {
        bail!("the signing key does not match PUBLIC_KEY");
    }
    Ok(key)
}

fn parse_artifact(spec: &str) -> Result<Artifact> {
    let parts: Vec<&str> = spec.splitn(6, ',').collect();
    if parts.len() != 6 || parts.iter().any(|p| p.is_empty()) {
        bail!(
            "--artifact must be <os>,<arch>,<kind>,<min_os>,<file>,<url> (got {spec:?})"
        );
    }
    let [os, arch, kind, minimum_os, file, url] = [
        parts[0], parts[1], parts[2], parts[3], parts[4], parts[5],
    ];
    let file_path = Path::new(file);
    let size = std::fs::metadata(file_path)
        .map_err(|error| anyhow::anyhow!("could not read {}: {error}", file_path.display()))?
        .len();
    let sha256 = sha256_file(file_path)
        .map_err(|error| anyhow::anyhow!("could not hash {}: {error}", file_path.display()))?;
    Ok(Artifact {
        os: os.to_owned(),
        arch: arch.to_owned(),
        kind: kind.to_owned(),
        minimum_os: minimum_os.to_owned(),
        url: url.to_owned(),
        size,
        sha256,
    })
}

fn sign_feed(args: &[&str], stdin: impl Read) -> Result<()> {
    let pinned = feed::verifying_key(super::PUBLIC_KEY).map_err(anyhow::Error::msg)?;
    sign_feed_with(args, stdin, &pinned, &Origins::github())
}

fn sign_feed_with(
    args: &[&str],
    stdin: impl Read,
    pinned: &VerifyingKey,
    origins: &Origins,
) -> Result<()> {
    let parsed = ParsedArgs::parse(
        args,
        &["version", "build", "published-at", "notes-url", "out"],
        &["artifact"],
        &[],
    )?;
    if !parsed.positional.is_empty() {
        bail!("unexpected positional argument {}", parsed.positional[0]);
    }
    let version = parsed.get("version")?.to_owned();
    let build: u64 = parsed
        .get("build")?
        .parse()
        .map_err(|_| anyhow::anyhow!("--build is not a valid integer"))?;
    if build == 0 {
        bail!("--build must be greater than 0");
    }
    let published_at = parsed.get("published-at")?.to_owned();
    if !feed::is_rfc3339(&published_at) {
        bail!("--published-at is not valid RFC 3339: {published_at:?}");
    }
    let notes_url = parsed.options.get("notes-url").cloned();
    let artifact_specs = parsed
        .repeated
        .get("artifact")
        .filter(|list| !list.is_empty())
        .ok_or_else(|| anyhow::anyhow!("at least one --artifact is required"))?;
    let mut artifacts = Vec::with_capacity(artifact_specs.len());
    for spec in artifact_specs {
        artifacts.push(parse_artifact(spec)?);
    }

    let release = Release {
        schema: feed::SCHEMA,
        app: super::BUNDLE_ID.to_owned(),
        channel: feed::CHANNEL.to_owned(),
        version,
        build,
        published_at,
        notes_url,
        artifacts,
    };

    let key = read_signing_key(stdin, pinned)?;
    let sealed = feed::seal(&release, &key);
    let opened = feed::open(&sealed, pinned, origins)?;
    if opened != release {
        bail!("the sealed feed does not round-trip");
    }

    let out = PathBuf::from(parsed.get("out")?);
    write_atomic(&out, &sealed)?;
    println!(
        "signed {} build {} into {}",
        release.version,
        release.build,
        out.display()
    );
    Ok(())
}

fn write_atomic(out: &Path, bytes: &[u8]) -> Result<()> {
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".update-feed-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(out).map_err(|error| error.error)?;
    Ok(())
}

async fn verify_feed(args: &[&str]) -> Result<()> {
    let pinned = feed::verifying_key(super::PUBLIC_KEY).map_err(anyhow::Error::msg)?;
    verify_feed_with(args, &pinned, &Origins::github()).await
}

async fn verify_feed_with(
    args: &[&str],
    pinned: &VerifyingKey,
    origins: &Origins,
) -> Result<()> {
    let parsed = ParsedArgs::parse(
        args,
        &["version", "build", "os", "arch"],
        &[],
        &["download"],
    )?;
    let [file] = parsed.positional.as_slice() else {
        bail!(
            "usage: unified-input update-tool verify-feed FILE [--version V] [--build N] [--os OS] [--arch ARCH] [--download]"
        );
    };
    let bytes = std::fs::read(file)
        .map_err(|error| anyhow::anyhow!("could not read {file}: {error}"))?;
    let release = feed::open(&bytes, pinned, origins)?;
    if let Some(version) = parsed.options.get("version")
        && *version != release.version
    {
        bail!("the feed is version {}, not {version}", release.version);
    }
    if let Some(build) = parsed.options.get("build")
        && *build != release.build.to_string()
    {
        bail!("the feed is build {}, not {build}", release.build);
    }
    if release.artifacts.is_empty() {
        bail!("the feed has no artifacts");
    }
    if parsed.options.contains_key("os") || parsed.options.contains_key("arch") {
        let os = parsed
            .options
            .get("os")
            .map(String::as_str)
            .unwrap_or(super::OS);
        let arch = parsed
            .options
            .get("arch")
            .map(String::as_str)
            .unwrap_or(super::ARCH);
        let found = if os == "macos" {
            release.artifact(os, arch, KIND_APP_ZIP).is_some()
        } else {
            release
                .artifacts
                .iter()
                .any(|artifact| artifact.os == os && artifact.arch == arch)
        };
        if !found {
            bail!("the feed has no matching artifact for {os}/{arch}");
        }
    }
    if parsed.flag("download") {
        download_all(&release, origins).await?;
    }
    println!("verified {} build {}", release.version, release.build);
    Ok(())
}

async fn download_all(release: &Release, origins: &Origins) -> Result<()> {
    let transport =
        Transport::new(origins.clone(), "UnifiedInput-release-check").map_err(anyhow::Error::msg)?;
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    for artifact in &release.artifacts {
        let file = transport
            .download(artifact, dir, &|_| {})
            .await
            .map_err(|error| anyhow::anyhow!("{}: {error}", artifact.url))?;
        println!("downloaded and verified {}", artifact.url);
        std::fs::remove_file(&file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64ct::{Base64, Encoding};

    use super::*;
    use crate::update::transport::tests::{Behavior, Server};

    #[tokio::test]
    async fn sign_and_verify_round_trip_with_download() {
        let server = Server::start().await;
        let dir = tempfile::tempdir().unwrap();
        let zip_file = dir.path().join("UnifiedInput-0.2.0-macos-arm64.zip");
        let zip_bytes = b"Greendale release zip bytes for Troy Barnes";
        std::fs::write(&zip_file, zip_bytes).unwrap();
        let zip_url = server.url("/releases/v0.2.0/UnifiedInput-0.2.0-macos-arm64.zip");
        server.put(
            "/releases/v0.2.0/UnifiedInput-0.2.0-macos-arm64.zip",
            zip_bytes.to_vec(),
            Behavior::Serve,
        );

        let key = SigningKey::from_bytes(&[11; 32]);
        let key_b64 = Base64::encode_string(key.as_bytes());
        let out_file = dir.path().join("site/update.json");
        let artifact_arg = format!(
            "macos,arm64,app-zip,14.0,{},{zip_url}",
            zip_file.display()
        );
        let notes_url = server.url("/notes/v0.2.0");
        let out_str = out_file.to_str().unwrap();

        sign_feed_with(
            &[
                "--version",
                "0.2.0",
                "--build",
                "42",
                "--published-at",
                "2026-12-15T12:00:00Z",
                "--notes-url",
                &notes_url,
                "--artifact",
                &artifact_arg,
                "--out",
                out_str,
            ],
            key_b64.as_bytes(),
            &key.verifying_key(),
            &server.origins(),
        )
        .unwrap();

        verify_feed_with(
            &[
                out_str,
                "--version",
                "0.2.0",
                "--build",
                "42",
                "--os",
                "macos",
                "--arch",
                "arm64",
                "--download",
            ],
            &key.verifying_key(),
            &server.origins(),
        )
        .await
        .unwrap();

        // Wrong version / build / platform fails.
        assert!(
            verify_feed_with(
                &[out_str, "--version", "0.3.0"],
                &key.verifying_key(),
                &server.origins()
            )
            .await
            .is_err()
        );
        assert!(
            verify_feed_with(
                &[out_str, "--os", "linux", "--arch", "x86_64"],
                &key.verifying_key(),
                &server.origins()
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn wrong_key_and_oversized_stdin_and_bad_rfc3339_are_rejected() {
        let pinned = feed::verifying_key(super::super::PUBLIC_KEY).unwrap();
        let stranger = Base64::encode_string(&[4u8; 32]);
        let err = read_signing_key(stranger.as_bytes(), &pinned).unwrap_err();
        assert!(err.to_string().contains("does not match"));

        let oversized = vec![b'A'; (MAX_KEY_STDIN_BYTES + 10) as usize];
        let err = read_signing_key(oversized.as_slice(), &pinned).unwrap_err();
        assert!(err.to_string().contains("exceeds"));

        let dir = tempfile::tempdir().unwrap();
        let zip_file = dir.path().join("a.zip");
        std::fs::write(&zip_file, b"abc").unwrap();
        let out_file = dir.path().join("out.json");
        let spec = format!(
            "macos,arm64,app-zip,14.0,{},https://github.com/rselbach/unified-input/releases/download/v0.2.0/a.zip",
            zip_file.display()
        );
        let key = SigningKey::from_bytes(&[3; 32]);
        let key_b64 = Base64::encode_string(key.as_bytes());
        let err = sign_feed_with(
            &[
                "--version",
                "0.2.0",
                "--build",
                "1",
                "--published-at",
                "not-a-timestamp",
                "--artifact",
                &spec,
                "--out",
                out_file.to_str().unwrap(),
            ],
            key_b64.as_bytes(),
            &key.verifying_key(),
            &Origins::github(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("RFC 3339"));
    }
}

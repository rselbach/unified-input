//! Cross-platform newline-delimited JSON IPC service for `unified-input --updater`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use super::feed::{self, DownloadTarget, Origins, OsVersion};
use super::status::{
    UpdateCaption, UpdateControl, UpdateSnapshot, UpdateStatus, update_caption, update_control,
};
#[cfg(target_os = "macos")]
use super::updater::MacInstaller;
use super::updater::{Config, Host, Schedule, Updater};

#[cfg(test)]
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TestOverrides {
    pub(crate) feed_url: Option<String>,
    pub(crate) public_key: Option<String>,
    pub(crate) artifact_prefix: Option<String>,
    pub(crate) notes_prefix: Option<String>,
    pub(crate) redirect_hosts: Option<Vec<String>>,
    pub(crate) https_only: Option<bool>,
    pub(crate) state_dir: Option<PathBuf>,
    #[allow(dead_code)]
    pub(crate) code_requirement: Option<String>,
    pub(crate) background_checks: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct InitMessage {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    bundle_path: Option<String>,
    version: String,
    build: u64,
    #[allow(dead_code)]
    parent_pid: u32,
    os_version: String,
    package_kind: Option<String>,
    #[cfg(test)]
    #[serde(default)]
    test: Option<TestOverrides>,
    #[cfg(not(test))]
    #[serde(default)]
    test: Option<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum ClientCommand {
    Check,
    SetAutomatic { automatic: bool },
    Restart,
    Download,
}

#[derive(Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum OutEvent {
    Snapshot {
        status: UpdateStatus,
        control: UpdateControl,
        caption: Option<UpdateCaption>,
        automatic: bool,
        last_check: Option<u64>,
        notes_url: Option<String>,
    },
    OpenUrl {
        url: String,
    },
    Terminate,
    RestartResult {
        applied: bool,
    },
    Error {
        message: String,
    },
}

enum HostSignal {
    Changed,
    OpenUrl(String),
    Terminate,
}

struct ProtocolHost {
    tx: mpsc::UnboundedSender<HostSignal>,
}

impl Host for ProtocolHost {
    fn changed(&self) {
        drop(self.tx.send(HostSignal::Changed));
    }

    fn open_url(&self, url: &str) {
        drop(self.tx.send(HostSignal::OpenUrl(url.to_owned())));
    }

    fn terminate(&self) {
        drop(self.tx.send(HostSignal::Terminate));
    }
}

pub async fn main() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .try_init();
    run_session(BufReader::new(tokio::io::stdin()), tokio::io::stdout()).await
}

async fn run_session<R, W>(mut reader: R, mut writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Ok(());
    }
    let init: InitMessage = match serde_json::from_str(&line) {
        Ok(init) => init,
        Err(error) => {
            write_event(
                &mut writer,
                &OutEvent::Error {
                    message: format!("invalid init message: {error}"),
                },
            )
            .await?;
            return Err(error.into());
        }
    };

    #[cfg(not(test))]
    if init.test.is_some() {
        let message = "test overrides are not permitted in release builds".to_owned();
        write_event(&mut writer, &OutEvent::Error { message: message.clone() }).await?;
        anyhow::bail!(message);
    }

    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel();
    let host = Arc::new(ProtocolHost { tx: signal_tx });

    let started = match build_updater(&init, host) {
        Ok(started) => started,
        Err(message) => {
            write_event(&mut writer, &OutEvent::Error { message: message.clone() }).await?;
            anyhow::bail!(message);
        }
    };

    let Some((updater, os_name)) = started else {
        // Disabled mode: emit initial disabled snapshot and stay alive until stdin EOF.
        let disabled = UpdateSnapshot::default();
        let os_name = default_os_name();
        write_event(&mut writer, &snapshot_event(&disabled, os_name)).await?;
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<ClientCommand>(&line) {
                Ok(ClientCommand::Restart) => {
                    write_event(&mut writer, &OutEvent::RestartResult { applied: false }).await?;
                }
                Ok(_) => {}
                Err(error) => {
                    write_event(
                        &mut writer,
                        &OutEvent::Error {
                            message: format!("invalid command: {error}"),
                        },
                    )
                    .await?;
                }
            }
        }
    };

    write_event(&mut writer, &snapshot_event(&updater.snapshot(), os_name)).await?;

    loop {
        line.clear();
        tokio::select! {
            biased;
            Some(sig) = signal_rx.recv() => {
                write_signal(&mut writer, &updater, os_name, sig).await?;
            }
            read = reader.read_line(&mut line) => {
                let n = read?;
                if n == 0 {
                    while let Ok(sig) = signal_rx.try_recv() {
                        write_signal(&mut writer, &updater, os_name, sig).await?;
                    }
                    return Ok(());
                }
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<ClientCommand>(&line) {
                    Ok(ClientCommand::Check) => updater.check_now(),
                    Ok(ClientCommand::SetAutomatic { automatic }) => {
                        updater.set_automatic_checks(automatic);
                    }
                    Ok(ClientCommand::Download) => updater.open_download(),
                    Ok(ClientCommand::Restart) => {
                        let restart_fut = updater.restart_to_update_async();
                        tokio::pin!(restart_fut);
                        let applied = loop {
                            tokio::select! {
                                biased;
                                Some(sig) = signal_rx.recv() => {
                                    write_signal(&mut writer, &updater, os_name, sig).await?;
                                }
                                applied = &mut restart_fut => break applied,
                            }
                        };
                        while let Ok(sig) = signal_rx.try_recv() {
                            write_signal(&mut writer, &updater, os_name, sig).await?;
                        }
                        write_event(&mut writer, &OutEvent::RestartResult { applied }).await?;
                    }
                    Err(error) => {
                        write_event(
                            &mut writer,
                            &OutEvent::Error {
                                message: format!("invalid command: {error}"),
                            },
                        )
                        .await?;
                    }
                }
            }
        }
    }
}

fn default_os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "Linux"
    }
}

struct ResolvedSettings {
    feed_url: String,
    public_key_b64: String,
    origins: Origins,
    state_dir: PathBuf,
    background_checks: bool,
    #[cfg(all(test, target_os = "macos"))]
    code_requirement: Option<String>,
}

fn resolve_settings(init: &InitMessage) -> Result<ResolvedSettings, String> {
    let state_dir = crate::paths::state()
        .map(|p| p.join("updates"))
        .map_err(|error| format!("cannot resolve state directory: {error}"))?;
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut settings = ResolvedSettings {
        feed_url: super::FEED_URL.to_owned(),
        public_key_b64: super::PUBLIC_KEY.to_owned(),
        origins: Origins::github(),
        state_dir,
        background_checks: true,
        #[cfg(all(test, target_os = "macos"))]
        code_requirement: None,
    };

    #[cfg(test)]
    if let Some(overrides) = &init.test {
        if let Some(v) = &overrides.feed_url {
            settings.feed_url = v.clone();
        }
        if let Some(v) = &overrides.public_key {
            settings.public_key_b64 = v.clone();
        }
        if let Some(v) = &overrides.artifact_prefix {
            settings.origins.artifact_prefix = v.clone();
        }
        if let Some(v) = &overrides.notes_prefix {
            settings.origins.notes_prefix = v.clone();
        }
        if let Some(v) = &overrides.redirect_hosts {
            settings.origins.redirect_hosts = v.clone();
        }
        if let Some(v) = overrides.https_only {
            settings.origins.https_only = v;
        }
        if let Some(v) = &overrides.state_dir {
            settings.state_dir = v.clone();
        }
        #[cfg(target_os = "macos")]
        if let Some(v) = &overrides.code_requirement {
            settings.code_requirement = Some(v.clone());
        }
        if let Some(v) = overrides.background_checks {
            settings.background_checks = v;
        }
    }
    #[cfg(not(test))]
    let _ = init;

    Ok(settings)
}

fn build_updater(
    init: &InitMessage,
    host: Arc<dyn Host>,
) -> Result<Option<(Updater, &'static str)>, String> {
    let settings = resolve_settings(init)?;
    let public_key = feed::verifying_key(&settings.public_key_b64)?;
    let os_version = OsVersion::parse(&init.os_version)
        .unwrap_or_else(|| OsVersion::parse("0").expect("constant OS version"));
    let version_label = if init.version.is_empty() {
        env!("CARGO_PKG_VERSION")
    } else {
        init.version.as_str()
    };

    #[cfg(target_os = "macos")]
    {
        if let Some(bundle_path) = init.bundle_path.as_deref().filter(|p| !p.is_empty())
            && init.build > 0
        {
            if init.parent_pid == 0 {
                return Err("parent_pid must be non-zero for macOS self-updates".to_owned());
            }
            let config = Config {
                feed_url: settings.feed_url,
                origins: settings.origins,
                public_key,
                build: init.build,
                os_version,
                state_dir: settings.state_dir,
                background_checks: settings.background_checks,
                automatic_default: true,
                schedule: Schedule::default(),
                user_agent: format!("UnifiedInput/{version_label} (macOS)"),
            };
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut installer = MacInstaller::new(
                PathBuf::from(bundle_path),
                init.build,
                init.parent_pid,
                os_version,
                Vec::new(),
            );
            #[cfg(test)]
            if let Some(req) = settings.code_requirement {
                installer = installer.with_requirement(req);
            }
            let updater = Updater::start(config, Arc::new(installer), host, &Handle::current())?;
            return Ok(Some((updater, "macOS")));
        }
        if init.bundle_path.is_none()
            && let Some(kind) = init.package_kind.as_deref().filter(|k| !k.is_empty())
        {
            let version = semver::Version::parse(&init.version)
                .map_err(|error| format!("invalid semantic version {:?}: {error}", init.version))?;
            let config = Config {
                feed_url: settings.feed_url,
                origins: settings.origins,
                public_key,
                build: init.build,
                os_version,
                state_dir: settings.state_dir,
                background_checks: settings.background_checks,
                automatic_default: true,
                schedule: Schedule::default(),
                user_agent: format!("UnifiedInput/{version_label} (Linux)"),
            };
            let target = DownloadTarget {
                version,
                os: "linux".to_owned(),
                arch: super::ARCH.to_owned(),
                kind: kind.to_owned(),
            };
            let updater =
                Updater::start_download_only(config, target, host, &Handle::current())?;
            return Ok(Some((updater, "Linux")));
        }
        Ok(None)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let Ok(version) = semver::Version::parse(&init.version) else {
            return Ok(None);
        };
        let kind = match init.package_kind.as_deref().filter(|k| !k.is_empty()) {
            Some(kind) => kind.to_owned(),
            None => std::env::current_exe()
                .map(|exe| super::detect_package_kind(&exe).to_owned())
                .unwrap_or_else(|_| "tar.gz".to_owned()),
        };
        let config = Config {
            feed_url: settings.feed_url,
            origins: settings.origins,
            public_key,
            build: init.build,
            os_version,
            state_dir: settings.state_dir,
            background_checks: settings.background_checks,
            automatic_default: true,
            schedule: Schedule::default(),
            user_agent: format!("UnifiedInput/{version_label} (Linux)"),
        };
        let target = DownloadTarget {
            version,
            os: super::OS.to_owned(),
            arch: super::ARCH.to_owned(),
            kind,
        };
        let updater = Updater::start_download_only(config, target, host, &Handle::current())?;
        Ok(Some((updater, "Linux")))
    }
}

fn snapshot_event(snapshot: &UpdateSnapshot, os_name: &str) -> OutEvent {
    let last_check = snapshot
        .last_check
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    OutEvent::Snapshot {
        control: update_control(&snapshot.status),
        caption: update_caption(&snapshot.status, os_name),
        status: snapshot.status.clone(),
        automatic: snapshot.automatic,
        last_check,
        notes_url: snapshot.notes_url.clone(),
    }
}

async fn write_signal<W: AsyncWrite + Unpin>(
    writer: &mut W,
    updater: &Updater,
    os_name: &str,
    signal: HostSignal,
) -> Result<()> {
    match signal {
        HostSignal::Changed => {
            write_event(writer, &snapshot_event(&updater.snapshot(), os_name)).await
        }
        HostSignal::OpenUrl(url) => write_event(writer, &OutEvent::OpenUrl { url }).await,
        HostSignal::Terminate => write_event(writer, &OutEvent::Terminate).await,
    }
}

async fn write_event<W: AsyncWrite + Unpin>(writer: &mut W, event: &OutEvent) -> Result<()> {
    let mut line = serde_json::to_string(event)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use base64ct::{Base64, Encoding};
    use ed25519_dalek::SigningKey;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::update::feed::{CHANNEL, Release, SCHEMA};
    use crate::update::transport::tests::{Behavior, Server, artifact_for};

    async fn read_json(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF waiting for event");
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn disabled_mode_emits_disabled_snapshot_and_exits_on_eof() {
        let (mut client_in, server_in) = tokio::io::duplex(4096);
        let (server_out, client_out) = tokio::io::duplex(4096);
        let task = tokio::spawn(run_session(BufReader::new(server_in), server_out));
        let mut reader = BufReader::new(client_out);

        let init = json!({
            "bundle_path": null,
            "version": "0.1.0",
            "build": 0,
            "parent_pid": 99999,
            "os_version": "15.0.0",
            "package_kind": null
        });
        client_in
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        let first = read_json(&mut reader).await;
        assert_eq!(first["event"], "snapshot");
        assert_eq!(first["status"]["state"], "disabled");
        assert_eq!(first["control"]["enabled"], false);
        assert_eq!(first["control"]["action"], "check");

        client_in
            .write_all(b"{\"command\":\"restart\"}\n")
            .await
            .unwrap();
        let res = read_json(&mut reader).await;
        assert_eq!(res, json!({"event": "restart_result", "applied": false}));

        drop(client_in);
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn download_only_protocol_round_trip_checks_toggles_and_opens_download() {
        let server = Server::start().await;
        let deb_path = "/releases/v0.2.0/UnifiedInput-0.2.0-linux-arm64.deb";
        server.put(deb_path, b"greendale-deb".to_vec(), Behavior::Serve);
        let mut deb = artifact_for(&server, deb_path, b"greendale-deb");
        deb.os = "linux".to_owned();
        deb.arch = super::super::ARCH.to_owned();
        deb.kind = "deb".to_owned();
        deb.minimum_os = "0".to_owned();

        let key = SigningKey::from_bytes(&[7; 32]);
        let release = Release {
            schema: SCHEMA,
            app: super::super::BUNDLE_ID.to_owned(),
            channel: CHANNEL.to_owned(),
            version: "0.2.0".to_owned(),
            build: 77,
            published_at: "2026-12-15T12:00:00Z".to_owned(),
            notes_url: Some(server.url("/notes/v0.2.0")),
            artifacts: vec![deb],
        };
        server.put("/update.json", feed::seal(&release, &key), Behavior::Serve);

        let state = tempfile::tempdir().unwrap();
        let (mut client_in, server_in) = tokio::io::duplex(8192);
        let (server_out, client_out) = tokio::io::duplex(8192);
        let task = tokio::spawn(run_session(BufReader::new(server_in), server_out));
        let mut reader = BufReader::new(client_out);

        let init = json!({
            "bundle_path": null,
            "version": "0.1.0",
            "build": 0,
            "parent_pid": 12345,
            "os_version": "0",
            "package_kind": "deb",
            "test": {
                "feed_url": server.url("/update.json"),
                "public_key": Base64::encode_string(key.verifying_key().as_bytes()),
                "artifact_prefix": format!("{}/releases/", server.base),
                "notes_prefix": format!("{}/notes/", server.base),
                "redirect_hosts": ["127.0.0.1"],
                "https_only": false,
                "state_dir": state.path(),
                "background_checks": false
            }
        });
        client_in
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();

        let initial = read_json(&mut reader).await;
        assert_eq!(initial["event"], "snapshot");
        assert_eq!(initial["status"]["state"], "idle");
        assert_eq!(initial["automatic"], true);

        client_in
            .write_all(b"{\"command\":\"set_automatic\",\"automatic\":false}\n")
            .await
            .unwrap();
        let toggled = read_json(&mut reader).await;
        assert_eq!(toggled["event"], "snapshot");
        assert_eq!(toggled["automatic"], false);

        client_in
            .write_all(b"{\"command\":\"check\"}\n")
            .await
            .unwrap();
        let available = loop {
            let ev = read_json(&mut reader).await;
            if ev["event"] == "snapshot" && ev["status"]["state"] == "available" {
                break ev;
            }
        };
        assert_eq!(available["status"]["version"], "0.2.0");
        assert_eq!(available["control"]["action"], "download");
        assert_eq!(available["notes_url"], server.url("/notes/v0.2.0"));

        client_in
            .write_all(b"{\"command\":\"download\"}\n")
            .await
            .unwrap();
        let open_ev = read_json(&mut reader).await;
        assert_eq!(
            open_ev,
            json!({"event": "open_url", "url": server.url(deb_path)})
        );

        drop(client_in);
        task.await.unwrap().unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn macos_protocol_stages_real_bundle_and_restarts() {
        use std::process::{Command, Stdio};

        let root = tempfile::tempdir().unwrap();
        let make_app = |dir: &std::path::Path, version: &str, build: u64| {
            let app = dir.join(super::super::APP_NAME);
            std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            std::fs::copy("/usr/bin/true", app.join("Contents/MacOS/UnifiedInput")).unwrap();
            std::fs::write(
                app.join("Contents/Info.plist"),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>CFBundleIdentifier</key><string>{}</string>\
                     <key>CFBundleExecutable</key><string>UnifiedInput</string>\
                     <key>CFBundleShortVersionString</key><string>{version}</string>\
                     <key>CFBundleVersion</key><string>{build}</string>\
                     <key>LSMinimumSystemVersion</key><string>14.0</string>\
                     </dict></plist>",
                    super::super::BUNDLE_ID
                ),
            )
            .unwrap();
            let status = Command::new("/usr/bin/codesign")
                .args([
                    "--force",
                    "--sign",
                    "-",
                    "--identifier",
                    super::super::BUNDLE_ID,
                ])
                .arg(&app)
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
            app
        };

        let installed = make_app(&root.path().join("Applications"), "0.1.0", 41);
        let update_app = make_app(&root.path().join("source"), "0.2.0", 42);
        let zip_file = root.path().join("UnifiedInput.zip");
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
            .arg(&update_app)
            .arg(&zip_file)
            .status()
            .unwrap();
        assert!(status.success());
        let zip_bytes = std::fs::read(&zip_file).unwrap();

        let server = Server::start().await;
        let zip_path = "/releases/v0.2.0/UnifiedInput-0.2.0-macos-arm64.zip";
        server.put(zip_path, zip_bytes.clone(), Behavior::Serve);
        let key = SigningKey::from_bytes(&[12; 32]);
        let release = Release {
            schema: SCHEMA,
            app: super::super::BUNDLE_ID.to_owned(),
            channel: CHANNEL.to_owned(),
            version: "0.2.0".to_owned(),
            build: 42,
            published_at: "2026-12-15T12:00:00Z".to_owned(),
            notes_url: Some(server.url("/notes/v0.2.0")),
            artifacts: vec![artifact_for(&server, zip_path, &zip_bytes)],
        };
        server.put("/update.json", feed::seal(&release, &key), Behavior::Serve);

        let state = tempfile::tempdir().unwrap();
        let (mut client_in, server_in) = tokio::io::duplex(8192);
        let (server_out, client_out) = tokio::io::duplex(8192);
        let task = tokio::spawn(run_session(BufReader::new(server_in), server_out));
        let mut reader = BufReader::new(client_out);

        let init = json!({
            "bundle_path": installed,
            "version": "0.1.0",
            "build": 41,
            "parent_pid": 999_999,
            "os_version": "15.0.0",
            "package_kind": null,
            "test": {
                "feed_url": server.url("/update.json"),
                "public_key": Base64::encode_string(key.verifying_key().as_bytes()),
                "artifact_prefix": format!("{}/releases/", server.base),
                "notes_prefix": format!("{}/notes/", server.base),
                "redirect_hosts": ["127.0.0.1"],
                "https_only": false,
                "state_dir": state.path(),
                "code_requirement": format!("identifier \"{}\"", super::super::BUNDLE_ID),
                "background_checks": false
            }
        });
        client_in
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();

        let initial = read_json(&mut reader).await;
        assert_eq!(initial["status"]["state"], "idle");

        client_in
            .write_all(b"{\"command\":\"check\"}\n")
            .await
            .unwrap();
        let ready = loop {
            let ev = read_json(&mut reader).await;
            if ev["event"] == "snapshot" && ev["status"]["state"] == "ready" {
                break ev;
            }
        };
        assert_eq!(ready["status"]["version"], "0.2.0");
        assert_eq!(ready["control"]["action"], "restart");

        drop(client_in);
        task.await.unwrap().unwrap();
    }
}

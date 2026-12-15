#[cfg(target_os = "macos")]
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use ed25519_dalek::VerifyingKey;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::feed::{self, Artifact, Decision, DownloadTarget, Install, Origins, OsVersion, Release};
#[cfg(target_os = "macos")]
use super::install::Expected;
use super::install::{ApplyError, InstallError, Staged};
use super::prefs::Prefs;
use super::status::{UpdateFailure, UpdateSnapshot, UpdateStatus};
use super::transport::{TransferError, Transport};

/// Schedule controlling background checks and restart feed refresh timeouts.
#[derive(Debug, Clone, Copy)]
pub struct Schedule {
    pub launch_delay: Duration,
    pub poll: Duration,
    pub interval: Duration,
    pub restart_refresh: Duration,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            launch_delay: Duration::from_secs(10),
            poll: Duration::from_secs(60 * 60),
            interval: Duration::from_secs(24 * 60 * 60),
            restart_refresh: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub feed_url: String,
    pub origins: Origins,
    pub public_key: VerifyingKey,
    pub build: u64,
    pub os_version: OsVersion,
    pub state_dir: PathBuf,
    pub background_checks: bool,
    pub automatic_default: bool,
    pub schedule: Schedule,
    pub user_agent: String,
}

/// UI host callbacks invoked by the updater worker.
pub trait Host: Send + Sync {
    fn changed(&self);
    fn open_url(&self, url: &str);
    fn terminate(&self);
}

pub trait Installer: Send + Sync {
    fn replaceable(&self) -> bool;
    fn remove_leftovers(&self);
    fn stage(&self, zip: &Path, release: &Release) -> Result<Staged, InstallError>;
    fn apply(&self, staged: &Staged) -> Result<(), ApplyError>;
    fn discard(&self, staged: &Staged);
}

/// macOS bundle installer that swaps `Unified Input.app` and waits for the GUI `parent_pid` to exit.
#[cfg(target_os = "macos")]
pub struct MacInstaller {
    bundle: PathBuf,
    build: u64,
    parent_pid: u32,
    os_version: OsVersion,
    open_args: Vec<OsString>,
    requirement: String,
}

#[cfg(target_os = "macos")]
impl MacInstaller {
    pub fn new(
        bundle: PathBuf,
        build: u64,
        parent_pid: u32,
        os_version: OsVersion,
        open_args: Vec<OsString>,
    ) -> Self {
        Self {
            bundle,
            build,
            parent_pid,
            os_version,
            open_args,
            requirement: super::CODE_REQUIREMENT.to_owned(),
        }
    }

    #[cfg(test)]
    pub fn with_requirement(mut self, requirement: String) -> Self {
        self.requirement = requirement;
        self
    }
}

#[cfg(target_os = "macos")]
impl Installer for MacInstaller {
    fn replaceable(&self) -> bool {
        super::install::replaceable(&self.bundle)
    }

    fn remove_leftovers(&self) {
        super::install::remove_leftovers(&self.bundle);
    }

    fn stage(&self, zip: &Path, release: &Release) -> Result<Staged, InstallError> {
        let expected = Expected::for_release(release, self.os_version, &self.requirement);
        super::install::stage(zip, &self.bundle, &expected)
    }

    fn apply(&self, staged: &Staged) -> Result<(), ApplyError> {
        super::install::apply(staged, self.build, self.parent_pid, &self.open_args)
    }

    fn discard(&self, staged: &Staged) {
        super::install::discard(staged);
    }
}

enum Command {
    Check,
    Restart(oneshot::Sender<bool>),
}

struct StagedEntry {
    staged: Staged,
    notes_url: Option<String>,
}

struct State {
    status: UpdateStatus,
    prefs: Prefs,
    staged: Option<StagedEntry>,
    download_url: Option<String>,
    notes_url: Option<String>,
    stranded: bool,
    failed_build: Option<u64>,
}

struct Shared {
    state: Mutex<State>,
    prefs_write: Mutex<()>,
    prefs_file: PathBuf,
    host: Arc<dyn Host>,
    finished: AtomicUsize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_status(&self, status: UpdateStatus) {
        {
            let mut state = self.lock();
            if state.status == status {
                return;
            }
            state.status = status;
        }
        self.host.changed();
    }

    fn update_prefs<E>(&self, change: impl FnOnce(&mut Prefs) -> Result<(), E>) -> Result<(), E> {
        let _write = self
            .prefs_write
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let in_memory = self.lock().prefs.clone();
        let updated = Prefs::update_locked(&self.prefs_file, &in_memory, change)?;
        self.lock().prefs = updated;
        Ok(())
    }
}

/// Handle to the running background updater worker. Cheap to clone.
#[derive(Clone)]
pub struct Updater {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<Command>,
}

impl Updater {
    /// Starts the self-replacing updater worker on `runtime`.
    pub fn start(
        config: Config,
        installer: Arc<dyn Installer>,
        host: Arc<dyn Host>,
        runtime: &Handle,
    ) -> Result<Self, String> {
        Self::start_worker(config, Some(installer), None, host, runtime)
    }

    /// Starts signed update checks for an externally packaged installation (e.g., Linux).
    pub fn start_download_only(
        config: Config,
        target: DownloadTarget,
        host: Arc<dyn Host>,
        runtime: &Handle,
    ) -> Result<Self, String> {
        Self::start_worker(config, None, Some(target), host, runtime)
    }

    fn start_worker(
        config: Config,
        installer: Option<Arc<dyn Installer>>,
        download_target: Option<DownloadTarget>,
        host: Arc<dyn Host>,
        runtime: &Handle,
    ) -> Result<Self, String> {
        let transport = Transport::new(config.origins.clone(), &config.user_agent)?;
        let prefs_file = config.state_dir.join("updater.json");
        let mut prefs = Prefs::load(&prefs_file, config.automatic_default);
        prefs.highest_build_seen = prefs.highest_build_seen.max(config.build);
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                status: UpdateStatus::Idle,
                prefs,
                staged: None,
                download_url: None,
                notes_url: None,
                stranded: false,
                failed_build: None,
            }),
            prefs_write: Mutex::new(()),
            prefs_file,
            host,
            finished: AtomicUsize::new(0),
        });
        let (commands, receiver) = mpsc::unbounded_channel();
        let worker = Worker {
            shared: shared.clone(),
            config,
            transport,
            installer,
            download_target,
        };
        drop(runtime.spawn(worker.run(receiver)));
        Ok(Self { shared, commands })
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        let state = self.shared.lock();
        UpdateSnapshot {
            status: state.status.clone(),
            automatic: state.prefs.automatic_checks,
            last_check: state.prefs.last_check_time(),
            notes_url: state.notes_url.clone(),
        }
    }

    pub fn check_now(&self) {
        drop(self.commands.send(Command::Check));
    }

    /// Updates and persists the automatic-check preference.
    pub fn set_automatic_checks(&self, enabled: bool) {
        let saved = self.shared.update_prefs(|prefs| {
            prefs.automatic_checks = enabled;
            Ok::<(), ()>(())
        });
        if saved.is_ok() {
            self.shared.host.changed();
        }
    }

    fn begin_restart(&self) -> Option<oneshot::Receiver<bool>> {
        {
            let mut state = self.shared.lock();
            let UpdateStatus::Ready { version } = &state.status else {
                return None;
            };
            state.staged.as_ref()?;
            state.status = UpdateStatus::Installing {
                version: version.clone(),
            };
        }
        self.shared.host.changed();
        let (reply, answer) = oneshot::channel();
        if self.commands.send(Command::Restart(reply)).is_err() {
            return None;
        }
        Some(answer)
    }

    /// Claims a ready update, refreshes briefly for a newer release, swaps bundles, and relaunches.
    /// Call off any async runtime thread.
    #[allow(dead_code)]
    pub fn restart_to_update(&self) -> bool {
        let Some(answer) = self.begin_restart() else {
            return false;
        };
        answer.blocking_recv().unwrap_or(false)
    }

    /// Async version of [`Self::restart_to_update`] safe to await on any Tokio runtime.
    pub async fn restart_to_update_async(&self) -> bool {
        let Some(answer) = self.begin_restart() else {
            return false;
        };
        answer.await.unwrap_or(false)
    }

    /// Opens the manual download URL when [`UpdateStatus::Available`] is active.
    pub fn open_download(&self) {
        let url = {
            let state = self.shared.lock();
            match state.status {
                UpdateStatus::Available { .. } => state.download_url.clone(),
                _ => None,
            }
        };
        if let Some(url) = url {
            self.shared.host.open_url(&url);
        }
    }
}

struct Worker {
    shared: Arc<Shared>,
    config: Config,
    transport: Transport,
    installer: Option<Arc<dyn Installer>>,
    download_target: Option<DownloadTarget>,
}

impl Worker {
    async fn run(self, mut commands: mpsc::UnboundedReceiver<Command>) {
        if let Some(installer) = self.installer.clone() {
            drop(tokio::task::spawn_blocking(move || installer.remove_leftovers()).await);
        }

        let schedule = self.config.schedule;
        let mut next = Instant::now() + schedule.launch_delay;
        let mut launch_check = true;
        loop {
            let command = tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => command,
                    None => return,
                },
                () = tokio::time::sleep_until(next), if self.config.background_checks => {
                    next = Instant::now() + schedule.poll;
                    let due = self.background_check_due(launch_check);
                    launch_check = false;
                    if !due {
                        continue;
                    }
                    Command::Check
                }
            };
            match command {
                Command::Check => {
                    self.check().await;
                }
                Command::Restart(reply) => {
                    let (relaunching, replacement) = self.restart().await;
                    let _receiver_closed = reply.send(relaunching);
                    if let Some(release) = replacement {
                        let outcome = self.act(&release).await;
                        let (status, dropped) = self.settle(outcome);
                        self.discard_staged(dropped).await;
                        self.shared.set_status(status);
                    }
                }
            }
            self.shared.finished.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn background_check_due(&self, launch_check: bool) -> bool {
        let state = self.shared.lock();
        let old_enough = state.prefs.last_check_time().is_none_or(|last| {
            last.elapsed()
                .map_or(true, |age| age >= self.config.schedule.interval)
        });
        state.prefs.automatic_checks && (launch_check || old_enough)
    }

    async fn check(&self) {
        {
            let mut state = self.shared.lock();
            if state.stranded || matches!(state.status, UpdateStatus::Installing { .. }) {
                return;
            }
            state.status = UpdateStatus::Checking;
        }
        self.shared.host.changed();
        let outcome = match self.fetch().await {
            Ok(release) => self.act(&release).await,
            Err(failure) => Err(failure),
        };
        let (status, dropped) = self.settle(outcome);
        self.discard_staged(dropped).await;
        self.shared.set_status(status);
    }

    async fn discard_staged(&self, staged: Option<StagedEntry>) {
        if let Some(entry) = staged
            && let Some(installer) = self.installer.clone()
        {
            drop(tokio::task::spawn_blocking(move || installer.discard(&entry.staged)).await);
        }
    }

    fn settle(
        &self,
        outcome: Result<UpdateStatus, UpdateFailure>,
    ) -> (UpdateStatus, Option<StagedEntry>) {
        let mut state = self.shared.lock();
        let Some((version, staged_notes)) = state
            .staged
            .as_ref()
            .map(|entry| (entry.staged.version().to_owned(), entry.notes_url.clone()))
        else {
            return (
                outcome.unwrap_or_else(|failure| UpdateStatus::Failed { failure }),
                None,
            );
        };
        match outcome {
            Ok(status @ (UpdateStatus::UpToDate | UpdateStatus::Available { .. })) => {
                (status, state.staged.take())
            }
            Ok(status @ UpdateStatus::Ready { .. }) => (status, None),
            Ok(_) | Err(_) => {
                state.notes_url = staged_notes;
                (UpdateStatus::Ready { version }, None)
            }
        }
    }

    async fn fetch(&self) -> Result<Release, UpdateFailure> {
        let bytes = self
            .transport
            .fetch_feed(&self.config.feed_url)
            .await
            .map_err(|_| UpdateFailure::Check)?;
        let release = feed::open(&bytes, &self.config.public_key, &self.config.origins)
            .map_err(|_| UpdateFailure::Untrusted)?;
        let shared = self.shared.clone();
        let build = release.build;
        let min_build = self.config.build;
        tokio::task::spawn_blocking(move || {
            shared.update_prefs(|prefs| {
                let floor = prefs.highest_build_seen.max(min_build);
                if build < floor {
                    return Err(UpdateFailure::Untrusted);
                }
                prefs.highest_build_seen = build;
                prefs.set_last_check(SystemTime::now());
                Ok(())
            })
        })
        .await
        .unwrap_or(Err(UpdateFailure::Check))?;
        Ok(release)
    }

    fn install(&self) -> Install {
        Install {
            build: self.config.build,
            os_version: self.config.os_version,
            replaceable: self
                .installer
                .as_ref()
                .is_some_and(|installer| installer.replaceable()),
        }
    }

    async fn act(&self, release: &Release) -> Result<UpdateStatus, UpdateFailure> {
        if let Some(target) = &self.download_target {
            let artifact = target.decide(release)?;
            {
                let mut state = self.shared.lock();
                state.download_url = artifact.as_ref().map(|a| a.url.clone());
                state.notes_url = artifact.as_ref().and_then(|_| release.notes_url.clone());
            }
            return Ok(match artifact {
                Some(_) => UpdateStatus::Available {
                    version: release.version.clone(),
                },
                None => UpdateStatus::UpToDate,
            });
        }
        let install = self.install();
        match feed::decide(release, &install) {
            Decision::UpToDate => {
                {
                    let mut state = self.shared.lock();
                    state.download_url = None;
                    state.notes_url = None;
                }
                let downloads = self.config.state_dir.join("downloads");
                drop(tokio::task::spawn_blocking(move || prune(&downloads, None)).await);
                Ok(UpdateStatus::UpToDate)
            }
            Decision::RequiresNewerOs { minimum_os } => {
                self.shared.lock().notes_url = release.notes_url.clone();
                Err(UpdateFailure::RequiresNewerOs {
                    version: release.version.clone(),
                    minimum_os,
                })
            }
            Decision::DownloadOnly(artifact) => {
                {
                    let mut state = self.shared.lock();
                    state.download_url = Some(artifact.url);
                    state.notes_url = release.notes_url.clone();
                }
                Ok(UpdateStatus::Available {
                    version: release.version.clone(),
                })
            }
            Decision::Install(artifact) => {
                let result = self.download_and_stage(release, &artifact).await;
                self.shared.lock().failed_build = result.is_err().then_some(release.build);
                result
            }
        }
    }

    async fn download_and_stage(
        &self,
        release: &Release,
        artifact: &Artifact,
    ) -> Result<UpdateStatus, UpdateFailure> {
        let ready = UpdateStatus::Ready {
            version: release.version.clone(),
        };
        let already = self
            .shared
            .lock()
            .staged
            .as_ref()
            .is_some_and(|entry| entry.staged.build() == release.build);
        if already {
            return Ok(ready);
        }
        let downloads = self.config.state_dir.join("downloads");
        let prune_dir = downloads.clone();
        let keep_sha = artifact.sha256.clone();
        drop(tokio::task::spawn_blocking(move || prune(&prune_dir, Some(&keep_sha))).await);

        let shared = self.shared.clone();
        let version = release.version.clone();
        let size = artifact.size.max(1);
        let shown = AtomicU8::new(u8::MAX);
        let progress = move |written: u64| {
            let percent = u8::try_from(written.saturating_mul(100) / size).unwrap_or(100);
            if shown.swap(percent, Ordering::Relaxed) != percent {
                shared.set_status(UpdateStatus::Downloading {
                    version: version.clone(),
                    percent,
                });
            }
        };
        progress(0);
        let (zip, _download_lock) = self
            .transport
            .download_locked(artifact, &downloads, &progress)
            .await
            .map_err(|error| match error {
                TransferError::Mismatch(_) => UpdateFailure::Verify,
                TransferError::Network(_) | TransferError::Http(_) | TransferError::Io(_) => {
                    UpdateFailure::Download
                }
            })?;
        let installer = self.installer.clone().ok_or(UpdateFailure::Install)?;
        let archive = zip.clone();
        let owned = release.clone();
        let staged = tokio::task::spawn_blocking(move || installer.stage(&archive, &owned))
            .await
            .unwrap_or_else(|error| Err(InstallError::Failed(error.to_string())));
        if staged.is_err() {
            drop(tokio::fs::remove_file(&zip).await);
        }
        let staged = staged.map_err(|error| match error {
            InstallError::Rejected(_) => UpdateFailure::Verify,
            InstallError::Failed(_) => UpdateFailure::Install,
        })?;
        let earlier = {
            let mut state = self.shared.lock();
            state.notes_url = release.notes_url.clone();
            state.staged.replace(StagedEntry {
                staged,
                notes_url: release.notes_url.clone(),
            })
        };
        self.discard_staged(earlier).await;
        Ok(ready)
    }

    fn replaces(&self, release: &Release, staged: &Staged) -> bool {
        release.build > staged.build()
            && self.shared.lock().failed_build != Some(release.build)
            && matches!(feed::decide(release, &self.install()), Decision::Install(_))
    }

    async fn restart(&self) -> (bool, Option<Release>) {
        let Some(installer) = self.installer.clone() else {
            return (false, None);
        };
        let staged = {
            let state = self.shared.lock();
            match (&state.status, &state.staged) {
                (UpdateStatus::Installing { .. }, Some(entry)) => entry.staged.clone(),
                _ => return (false, None),
            }
        };
        if let Ok(Ok(release)) =
            tokio::time::timeout(self.config.schedule.restart_refresh, self.fetch()).await
        {
            if matches!(
                feed::decide(&release, &self.install()),
                Decision::UpToDate | Decision::DownloadOnly(_)
            ) {
                let outcome = self.act(&release).await;
                let (status, dropped) = self.settle(outcome);
                self.discard_staged(dropped).await;
                self.shared.set_status(status);
                return (false, None);
            }
            if self.replaces(&release, &staged) {
                self.shared.set_status(UpdateStatus::Checking);
                return (false, Some(release));
            }
        }
        let applying = installer.clone();
        let target = staged.clone();
        let applied = tokio::task::spawn_blocking(move || applying.apply(&target))
            .await
            .unwrap_or_else(|error| {
                Err(ApplyError::NotApplied(InstallError::Failed(
                    error.to_string(),
                )))
            });
        let failure = match applied {
            Ok(()) => {
                self.shared.host.terminate();
                return (true, None);
            }
            Err(ApplyError::NotApplied(error)) => {
                let dropped = self.shared.lock().staged.take();
                self.discard_staged(dropped).await;
                match error {
                    InstallError::Rejected(_) => UpdateFailure::Verify,
                    InstallError::Failed(_) => UpdateFailure::Install,
                }
            }
            Err(ApplyError::Stranded { .. }) => {
                self.shared.lock().stranded = true;
                UpdateFailure::Relaunch {
                    version: staged.version().to_owned(),
                }
            }
        };
        self.shared.set_status(UpdateStatus::Failed { failure });
        (false, None)
    }
}

fn prune(downloads: &Path, keep: Option<&str>) {
    prune_with(downloads, keep, |_| {});
}

fn prune_with(downloads: &Path, keep: Option<&str>, mut on_remove: impl FnMut(&Path)) {
    let Ok(entries) = std::fs::read_dir(downloads) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.ends_with(".lock") {
            continue;
        }
        if keep.is_some_and(|keep| name_str.starts_with(keep)) {
            continue;
        }
        let path = entry.path();
        let _lock = if name_str.ends_with(".download") {
            let lock_path = super::transport::download_lock_path(&path);
            match super::transport::try_lock_download(&lock_path) {
                Ok(Some(lock)) => Some(lock),
                Ok(None) | Err(_) => continue,
            }
        } else {
            None
        };
        on_remove(&path);
        drop(std::fs::remove_file(&path));
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::SigningKey;

    use super::*;
    use crate::update::feed::{CHANNEL, KIND_APP_ZIP, KIND_DMG, SCHEMA};
    use crate::update::install::Expected;
    use crate::update::transport::tests::{Behavior, Server, artifact_for};

    const ZIP_PATH: &str = "/releases/v0.2.0/UnifiedInput.zip";
    const DMG_PATH: &str = "/releases/v0.2.0/UnifiedInput.dmg";
    const DEB_PATH: &str = "/releases/v0.2.0/UnifiedInput-linux-x86_64.deb";

    #[derive(Default)]
    struct FakeHost {
        changes: AtomicUsize,
        opened: Mutex<Vec<String>>,
        terminated: AtomicUsize,
    }

    impl Host for FakeHost {
        fn changed(&self) {
            self.changes.fetch_add(1, Ordering::SeqCst);
        }

        fn open_url(&self, url: &str) {
            self.opened.lock().unwrap().push(url.to_owned());
        }

        fn terminate(&self) {
            self.terminated.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct FakeInstaller {
        replaceable: bool,
        stage_error: Mutex<Option<InstallError>>,
        apply_error: Mutex<Option<ApplyError>>,
        log: Mutex<Vec<String>>,
    }

    impl FakeInstaller {
        fn new(replaceable: bool) -> Self {
            Self {
                replaceable,
                stage_error: Mutex::new(None),
                apply_error: Mutex::new(None),
                log: Mutex::new(Vec::new()),
            }
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    impl Installer for FakeInstaller {
        fn replaceable(&self) -> bool {
            self.replaceable
        }

        fn remove_leftovers(&self) {
            self.log.lock().unwrap().push("clean".to_owned());
        }

        fn stage(&self, zip: &Path, release: &Release) -> Result<Staged, InstallError> {
            let bytes = std::fs::read(zip).unwrap();
            self.log
                .lock()
                .unwrap()
                .push(format!("stage {} {}", release.build, bytes.len()));
            if let Some(error) = self.stage_error.lock().unwrap().take() {
                return Err(error);
            }
            Ok(Staged::detached(
                PathBuf::from(format!("/Applications/.unified-input-update-{}", release.build)),
                PathBuf::from("/Applications/Unified Input.app"),
                Expected::for_release(release, OsVersion::parse("14.0").unwrap(), "anything"),
            ))
        }

        fn apply(&self, staged: &Staged) -> Result<(), ApplyError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("apply {}", staged.build()));
            match self.apply_error.lock().unwrap().take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }

        fn discard(&self, staged: &Staged) {
            self.log
                .lock()
                .unwrap()
                .push(format!("discard {}", staged.build()));
        }
    }

    fn signing_key() -> SigningKey {
        SigningKey::from_bytes(&[9; 32])
    }

    fn zip_body(build: u64) -> Vec<u8> {
        format!("Troy Barnes and Abed Nadir update {build}")
            .into_bytes()
            .repeat(1000)
    }

    struct Fixture {
        server: Server,
        host: Arc<FakeHost>,
        installer: Arc<FakeInstaller>,
        updater: Updater,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        async fn new(build: u64, replaceable: bool) -> Self {
            let schedule = Schedule {
                launch_delay: Duration::from_millis(50),
                poll: Duration::from_millis(50),
                interval: Duration::from_secs(3600),
                restart_refresh: Duration::from_secs(5),
            };
            Self::scheduled(build, replaceable, false, tempfile::tempdir().unwrap(), schedule).await
        }

        async fn scheduled(
            build: u64,
            replaceable: bool,
            background_checks: bool,
            dir: tempfile::TempDir,
            schedule: Schedule,
        ) -> Self {
            let server = Server::start().await;
            server.put(ZIP_PATH, Vec::new(), Behavior::Serve);
            server.put(DMG_PATH, b"dmg".to_vec(), Behavior::Serve);
            let fixture_host = Arc::new(FakeHost::default());
            let installer = Arc::new(FakeInstaller::new(replaceable));
            let config = Config {
                feed_url: server.url("/update.json"),
                origins: server.origins(),
                public_key: signing_key().verifying_key(),
                build,
                os_version: OsVersion::parse("14.0").unwrap(),
                state_dir: dir.path().to_path_buf(),
                background_checks,
                automatic_default: true,
                schedule,
                user_agent: "UnifiedInput/test".to_owned(),
            };
            let updater = Updater::start(
                config,
                installer.clone(),
                fixture_host.clone(),
                &Handle::current(),
            )
            .unwrap();
            Self {
                server,
                host: fixture_host,
                installer,
                updater,
                _dir: dir,
            }
        }

        fn publish(&self, build: u64) {
            self.publish_signed(build, &signing_key());
        }

        fn publish_signed(&self, build: u64, key: &SigningKey) {
            self.server.replace_body(ZIP_PATH, zip_body(build));
            let mut zip = artifact_for(&self.server, ZIP_PATH, &zip_body(build));
            zip.kind = KIND_APP_ZIP.to_owned();
            let mut dmg = artifact_for(&self.server, DMG_PATH, b"dmg");
            dmg.kind = KIND_DMG.to_owned();
            let release = Release {
                schema: SCHEMA,
                app: crate::update::BUNDLE_ID.to_owned(),
                channel: CHANNEL.to_owned(),
                version: format!("0.2.{build}"),
                build,
                published_at: "2026-12-15T12:00:00Z".to_owned(),
                notes_url: Some(self.server.url("/notes/v0.2.0")),
                artifacts: vec![zip, dmg],
            };
            self.server
                .put("/update.json", feed::seal(&release, key), Behavior::Serve);
        }

        async fn finish(&self, send: impl FnOnce(&Updater)) -> UpdateStatus {
            let before = self.updater.shared.finished.load(Ordering::SeqCst);
            send(&self.updater);
            for _ in 0..500 {
                if self.updater.shared.finished.load(Ordering::SeqCst) > before {
                    return self.updater.snapshot().status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("command never finished");
        }

        async fn check(&self) -> UpdateStatus {
            self.finish(Updater::check_now).await
        }

        async fn settle(&self, done: impl Fn(&UpdateStatus) -> bool) -> UpdateStatus {
            for _ in 0..500 {
                let status = self.updater.snapshot().status;
                if done(&status) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("status stuck at {:?}", self.updater.snapshot().status);
        }

        fn logged(&self, prefix: &str) -> Vec<String> {
            self.installer
                .log()
                .into_iter()
                .filter(|line| line.starts_with(prefix))
                .collect()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_newer_release_downloads_stages_and_restarts() {
        let fixture = Fixture::new(41, true).await;
        fixture.publish(42);
        let status = fixture.check().await;
        assert_eq!(
            status,
            UpdateStatus::Ready {
                version: "0.2.42".to_owned(),
            }
        );
        let snap = fixture.updater.snapshot();
        assert!(snap.last_check.is_some());
        assert_eq!(snap.notes_url, Some(fixture.server.url("/notes/v0.2.0")));

        assert!(fixture.updater.restart_to_update_async().await);
        assert_eq!(
            fixture.updater.snapshot().status,
            UpdateStatus::Installing {
                version: "0.2.42".to_owned()
            }
        );
        assert_eq!(fixture.host.terminated.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.installer.log().last().map(String::as_str),
            Some("apply 42")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn read_only_install_offers_download() {
        let fixture = Fixture::new(41, false).await;
        fixture.publish(42);
        let status = fixture.check().await;
        assert_eq!(
            status,
            UpdateStatus::Available {
                version: "0.2.42".to_owned(),
            }
        );
        fixture.updater.open_download();
        assert_eq!(
            *fixture.host.opened.lock().unwrap(),
            vec![fixture.server.url(DMG_PATH)]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn staged_update_survives_failed_checks_and_replays() {
        let fixture = Fixture::new(41, true).await;
        fixture.publish(42);
        assert!(matches!(fixture.check().await, UpdateStatus::Ready { .. }));

        fixture
            .server
            .put("/update.json", Vec::new(), Behavior::Fail);
        assert!(matches!(fixture.check().await, UpdateStatus::Ready { .. }));

        fixture.publish(40);
        assert!(matches!(fixture.check().await, UpdateStatus::Ready { .. }));

        fixture.publish(43);
        assert_eq!(
            fixture.check().await,
            UpdateStatus::Ready {
                version: "0.2.43".to_owned()
            }
        );
        assert_eq!(fixture.logged("discard"), ["discard 42"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_refreshes_for_newer_release_and_handles_stranded_swap() {
        let fixture = Fixture::new(41, true).await;
        fixture.publish(42);
        fixture.check().await;

        fixture.publish(43);
        assert!(!fixture.updater.restart_to_update_async().await);
        let settled = fixture
            .settle(|s| matches!(s, UpdateStatus::Ready { version } if version == "0.2.43"))
            .await;
        assert_eq!(
            settled,
            UpdateStatus::Ready {
                version: "0.2.43".to_owned()
            }
        );

        *fixture.installer.apply_error.lock().unwrap() = Some(ApplyError::Stranded {
            previous: PathBuf::from("/Applications/.unified-input-update-43/Unified Input.app"),
            why: "no launcher".to_owned(),
        });
        assert!(!fixture.updater.restart_to_update_async().await);
        assert_eq!(
            fixture.updater.snapshot().status,
            UpdateStatus::Failed {
                failure: UpdateFailure::Relaunch {
                    version: "0.2.43".to_owned()
                }
            }
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn downgrade_and_bad_signature_are_refused() {
        let fixture = Fixture::new(42, true).await;
        fixture.publish(41);
        assert_eq!(
            fixture.check().await,
            UpdateStatus::Failed {
                failure: UpdateFailure::Untrusted
            }
        );

        fixture.publish_signed(43, &SigningKey::from_bytes(&[8; 32]));
        assert_eq!(
            fixture.check().await,
            UpdateStatus::Failed {
                failure: UpdateFailure::Untrusted
            }
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_does_not_wait_on_hanging_replacement_download() {
        let fixture = Fixture::new(41, true).await;
        fixture.publish(42);
        assert!(matches!(fixture.check().await, UpdateStatus::Ready { .. }));
        assert_eq!(fixture.server.requests(ZIP_PATH).len(), 1);

        fixture.publish(43);
        fixture.server.behave(ZIP_PATH, Behavior::Hang);
        let replied = tokio::time::timeout(
            Duration::from_secs(5),
            fixture.updater.restart_to_update_async(),
        )
        .await;
        assert_eq!(replied, Ok(false));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn background_checks_run_on_launch_and_repeat_on_interval() {
        let schedule = Schedule {
            launch_delay: Duration::from_millis(50),
            poll: Duration::from_millis(50),
            interval: Duration::from_millis(80),
            restart_refresh: Duration::from_secs(5),
        };
        let fixture =
            Fixture::scheduled(41, true, true, tempfile::tempdir().unwrap(), schedule).await;
        fixture.publish(41);

        for _ in 0..500 {
            if fixture.updater.shared.finished.load(Ordering::SeqCst) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(fixture.updater.snapshot().status, UpdateStatus::UpToDate);
        assert_eq!(fixture.server.requests("/update.json").len(), 1);

        fixture.publish(42);
        // Backdate last_check so the next poll triggers immediately.
        fixture.updater.shared.lock().prefs.last_check = Some(1);
        for _ in 0..500 {
            if fixture.updater.shared.finished.load(Ordering::SeqCst) >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            fixture.updater.snapshot().status,
            UpdateStatus::Ready {
                version: "0.2.42".to_owned()
            }
        );

        fixture.updater.set_automatic_checks(false);
        tokio::time::sleep(Duration::from_millis(30)).await;
        let count = fixture.server.requests("/update.json").len();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fixture.server.requests("/update.json").len(), count);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn linux_download_only_offers_matching_package() {
        let server = Server::start().await;
        server.put(DEB_PATH, b"deb-bytes".to_vec(), Behavior::Serve);
        let mut deb = artifact_for(&server, DEB_PATH, b"deb-bytes");
        deb.os = "linux".to_owned();
        deb.arch = "x86_64".to_owned();
        deb.kind = "deb".to_owned();
        deb.minimum_os = "0".to_owned();

        let release = Release {
            schema: SCHEMA,
            app: crate::update::BUNDLE_ID.to_owned(),
            channel: CHANNEL.to_owned(),
            version: "0.2.0".to_owned(),
            build: 50,
            published_at: "2026-12-15T12:00:00Z".to_owned(),
            notes_url: Some(server.url("/notes/v0.2.0")),
            artifacts: vec![deb],
        };
        server.put(
            "/update.json",
            feed::seal(&release, &signing_key()),
            Behavior::Serve,
        );

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(FakeHost::default());
        let config = Config {
            feed_url: server.url("/update.json"),
            origins: server.origins(),
            public_key: signing_key().verifying_key(),
            build: 0,
            os_version: OsVersion::parse("0").unwrap(),
            state_dir: dir.path().to_path_buf(),
            background_checks: false,
            automatic_default: true,
            schedule: Schedule::default(),
            user_agent: "UnifiedInput/test (Linux)".to_owned(),
        };
        let target = DownloadTarget {
            version: semver::Version::parse("0.1.0").unwrap(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            kind: "deb".to_owned(),
        };
        let updater =
            Updater::start_download_only(config, target, host.clone(), &Handle::current()).unwrap();

        let before = updater.shared.finished.load(Ordering::SeqCst);
        updater.check_now();
        for _ in 0..500 {
            if updater.shared.finished.load(Ordering::SeqCst) > before {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            updater.snapshot().status,
            UpdateStatus::Available {
                version: "0.2.0".to_owned()
            }
        );
        updater.open_download();
        assert_eq!(*host.opened.lock().unwrap(), vec![server.url(DEB_PATH)]);
    }

    #[test]
    fn prune_skips_locked_downloads_and_removes_unlocked_ones() {
        let dir = tempfile::tempdir().unwrap();
        let locked_dl = dir.path().join("aaaa.download");
        let unlocked_dl = dir.path().join("bbbb.download");
        let kept_dl = dir.path().join("cccc.download");
        std::fs::write(&locked_dl, b"in-flight").unwrap();
        std::fs::write(&unlocked_dl, b"stale").unwrap();
        std::fs::write(&kept_dl, b"keep-me").unwrap();

        let locked_lock = super::super::transport::download_lock_path(&locked_dl);
        let guard = super::super::transport::try_lock_download(&locked_lock)
            .unwrap()
            .expect("lock acquired");

        let mut removed_while_locked = Vec::new();
        prune_with(dir.path(), Some("cccc"), |path| {
            let lock_path = super::super::transport::download_lock_path(path);
            let contended = super::super::transport::try_lock_download(&lock_path).unwrap();
            assert!(contended.is_none());
            removed_while_locked.push(path.to_path_buf());
        });

        assert_eq!(removed_while_locked, vec![unlocked_dl.clone()]);
        assert!(locked_dl.exists());
        assert!(!unlocked_dl.exists());
        assert!(kept_dl.exists());
        drop(guard);

        prune(dir.path(), Some("cccc"));
        assert!(!locked_dl.exists());
    }
}

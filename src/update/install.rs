#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs;
#[cfg(any(target_os = "macos", test))]
use std::io::Write;
use std::io::{Read, Seek, SeekFrom};
#[cfg(any(target_os = "macos", test))]
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
#[cfg(any(target_os = "macos", test))]
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{Access, FlockOperation};
use serde::{Deserialize, Serialize};

use super::feed::{OsVersion, Release};

/// Staging folders next to the installed bundle start with this prefix.
pub const STAGING_PREFIX: &str = ".unified-input-update-";

const RECEIPT: &str = "receipt.json";
const LOCK_TRIES: u32 = 10;
const RELAUNCH_WAIT_TENTHS: u32 = 600;

const WAITER: &str = r#"pid="$1"; shift; i=0
while /bin/kill -0 "$pid" 2>/dev/null; do
  i=$((i + 1))
  if [ "$i" -gt "$WAIT_TENTHS" ]; then
    exit 1
  fi
  /bin/sleep 0.1
done
exec "$@""#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    Rejected(String),
    Failed(String),
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(why) | Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for InstallError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    NotApplied(InstallError),
    Stranded { previous: PathBuf, why: String },
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotApplied(error) => error.fmt(f),
            Self::Stranded { previous, why } => write!(
                f,
                "{why}; the update is installed and the previous app is at {}",
                previous.display()
            ),
        }
    }
}

impl std::error::Error for ApplyError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub bundle_id: String,
    pub version: String,
    pub build: u64,
    pub os_version: OsVersion,
    pub requirement: String,
}

impl Expected {
    pub fn for_release(release: &Release, os_version: OsVersion, requirement: &str) -> Self {
        Self {
            bundle_id: super::BUNDLE_ID.to_owned(),
            version: release.version.clone(),
            build: release.build,
            os_version,
            requirement: requirement.to_owned(),
        }
    }
}

/// Verified unpacked app bundle waiting in a sibling staging directory locked by receipt.
#[derive(Debug, Clone)]
pub struct Staged {
    pub folder: PathBuf,
    pub app: PathBuf,
    pub installed: PathBuf,
    pub expected: Expected,
    receipt: Option<Arc<fs::File>>,
}

impl Staged {
    pub fn build(&self) -> u64 {
        self.expected.build
    }

    pub fn version(&self) -> &str {
        &self.expected.version
    }

    #[cfg(test)]
    pub(crate) fn detached(folder: PathBuf, installed: PathBuf, expected: Expected) -> Self {
        Self {
            app: folder.join(super::APP_NAME),
            folder,
            installed,
            expected,
            receipt: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Receipt {
    installed: PathBuf,
    build: u64,
}

/// Returns whether `bundle` canonicalizes to a writable, non-translocated path whose parent is also writable.
pub fn replaceable(bundle: &Path) -> bool {
    if !bundle.is_absolute() {
        return false;
    }
    let Ok(bundle) = fs::canonicalize(bundle) else {
        return false;
    };
    let translocated = bundle
        .components()
        .any(|component| component.as_os_str() == "AppTranslocation");
    let writable = |path: &Path| rustix::fs::access(path, Access::WRITE_OK).is_ok();
    !translocated && bundle.parent().is_some_and(writable) && writable(&bundle)
}

/// Unpacks `zip` into a sibling staging folder beside `installed` and verifies the bundle inside.
#[cfg(target_os = "macos")]
pub fn stage(zip: &Path, installed: &Path, expected: &Expected) -> Result<Staged, InstallError> {
    let installed =
        fs::canonicalize(installed).map_err(|error| failed("resolve", installed, &error))?;
    let parent = installed
        .parent()
        .ok_or_else(|| InstallError::Failed("the app has no parent folder".to_owned()))?;
    let (folder, receipt) = claim_folder(parent, &installed, expected.build)?;
    let unpack_dir = folder.join("unpack");
    let create_unpack = || -> std::io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&unpack_dir)
    };
    let staged = Staged {
        app: unpack_dir.join(super::APP_NAME),
        folder,
        installed,
        expected: expected.clone(),
        receipt: Some(Arc::new(receipt)),
    };
    if let Err(error) = create_unpack() {
        discard(&staged);
        return Err(failed("create", &unpack_dir, &error));
    }
    let result = unpack(zip, &unpack_dir).and_then(|()| verify_bundle(&staged.app, expected));
    if let Err(error) = result {
        discard(&staged);
        return Err(error);
    }
    Ok(staged)
}

#[cfg(any(target_os = "macos", test))]
fn claim_folder(
    parent: &Path,
    installed: &Path,
    build: u64,
) -> Result<(PathBuf, fs::File), InstallError> {
    static ATTEMPT: AtomicU32 = AtomicU32::new(0);
    let receipt = serde_json::to_vec(&Receipt {
        installed: installed.to_path_buf(),
        build,
    })
    .map_err(|error| InstallError::Failed(format!("could not write the receipt: {error}")))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    for _ in 0..16 {
        let attempt = ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let name = format!(
            "{STAGING_PREFIX}{build}-{}-{nanos:x}-{attempt}",
            std::process::id()
        );
        let folder = parent.join(name);
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&folder) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(failed("create", &folder, &error)),
        }
        let path = folder.join(RECEIPT);
        let written = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| {
                // Lock before writing so concurrent cleanup ignores an incomplete receipt.
                rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive)?;
                file.write_all(&receipt)?;
                file.sync_all()?;
                Ok(file)
            });
        return match written {
            Ok(file) => Ok((folder, file)),
            Err(error) => {
                drop(remove_staging_folder(&folder));
                Err(failed("write", &path, &error))
            }
        };
    }
    Err(InstallError::Failed(
        "could not create a staging folder".to_owned(),
    ))
}

fn owned_and_free(folder: &Path, installed: &Path) -> Option<fs::File> {
    let path = folder.join(RECEIPT);
    let is_file = fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_file());
    if !is_file {
        return None;
    }
    let mut file = fs::File::open(&path).ok()?;
    if !try_lock(&file) {
        return None;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let receipt: Receipt = serde_json::from_slice(&bytes).ok()?;
    (receipt.installed == installed).then_some(file)
}

fn try_lock(file: &fs::File) -> bool {
    for _ in 1..LOCK_TRIES {
        if rustix::fs::flock(file, FlockOperation::NonBlockingLockExclusive).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    rustix::fs::flock(file, FlockOperation::NonBlockingLockExclusive).is_ok()
}

/// Removes a staged update owned by this process.
pub fn discard(staged: &Staged) {
    if check_owned(staged).is_err() {
        return;
    }
    drop(remove_staging_folder(&staged.folder));
}

/// Removes unheld staging folders belonging to `installed`.
pub fn remove_leftovers(installed: &Path) {
    let Ok(installed) = fs::canonicalize(installed) else {
        return;
    };
    let Some(parent) = installed.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(STAGING_PREFIX));
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if !named || !is_dir {
            continue;
        }
        let folder = entry.path();
        let Some(_receipt) = owned_and_free(&folder, &installed) else {
            continue;
        };
        drop(remove_staging_folder(&folder));
    }
}

/// Atomically swaps `staged` with `installed` and spawns a detached waiter polling `parent_pid`.
#[cfg(target_os = "macos")]
pub fn apply(
    staged: &Staged,
    running_build: u64,
    parent_pid: u32,
    open_args: &[OsString],
) -> Result<(), ApplyError> {
    let mut command = vec![OsString::from("/usr/bin/open")];
    command.extend(open_args.iter().cloned());
    command.push(staged.installed.clone().into_os_string());
    apply_with(staged, running_build, &swap, || {
        run_after_exit(parent_pid, &command)
    })
}

#[cfg(target_os = "macos")]
fn apply_with(
    staged: &Staged,
    running_build: u64,
    swap_fn: &dyn Fn(&Path, &Path) -> Result<(), InstallError>,
    relaunch: impl FnOnce() -> Result<(), InstallError>,
) -> Result<(), ApplyError> {
    let _installed =
        lock_installed(&staged.installed, running_build).map_err(ApplyError::NotApplied)?;
    check_owned(staged).map_err(ApplyError::NotApplied)?;
    verify_bundle(&staged.app, &staged.expected).map_err(ApplyError::NotApplied)?;
    swap_fn(&staged.app, &staged.installed).map_err(ApplyError::NotApplied)?;
    let Err(error) = relaunch() else {
        return Ok(());
    };
    match swap_fn(&staged.app, &staged.installed) {
        Ok(()) => Err(ApplyError::NotApplied(error)),
        Err(undo) => Err(ApplyError::Stranded {
            previous: staged.app.clone(),
            why: format!("{error}, and undoing the swap failed: {undo}"),
        }),
    }
}

#[cfg(target_os = "macos")]
fn lock_installed(installed: &Path, running_build: u64) -> Result<fs::File, InstallError> {
    let bundle = fs::File::open(installed).map_err(|error| failed("open", installed, &error))?;
    if !try_lock(&bundle) {
        return Err(InstallError::Failed(
            "another Unified Input instance is updating this copy".to_owned(),
        ));
    }
    let locked = bundle
        .metadata()
        .map_err(|error| failed("inspect", installed, &error))?;
    let current =
        fs::symlink_metadata(installed).map_err(|error| failed("inspect", installed, &error))?;
    let build = plist_value(&installed.join("Contents/Info.plist"), "CFBundleVersion");
    let same = (locked.dev(), locked.ino()) == (current.dev(), current.ino())
        && build.as_deref() == Ok(running_build.to_string().as_str());
    if !same {
        return Err(InstallError::Failed(format!(
            "{} is no longer build {running_build}",
            installed.display()
        )));
    }
    Ok(bundle)
}

fn check_owned(staged: &Staged) -> Result<(), InstallError> {
    let refused = |why: &str| {
        Err(InstallError::Rejected(format!(
            "the staged update at {} {why}",
            staged.folder.display()
        )))
    };
    let Some(receipt) = &staged.receipt else {
        return refused("has no receipt");
    };
    let held = receipt
        .metadata()
        .map_err(|error| failed("inspect", &staged.folder, &error))?;
    let Ok(on_disk) = fs::symlink_metadata(staged.folder.join(RECEIPT)) else {
        return refused("lost its receipt");
    };
    if (held.dev(), held.ino()) != (on_disk.dev(), on_disk.ino()) {
        return refused("has a replaced receipt");
    }
    let mut bytes = Vec::new();
    fs::File::open(staged.folder.join(RECEIPT))
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .map_err(|error| failed("read", &staged.folder, &error))?;
    let want = Receipt {
        installed: staged.installed.clone(),
        build: staged.expected.build,
    };
    match serde_json::from_slice::<Receipt>(&bytes) {
        Ok(receipt) if receipt == want => Ok(()),
        _ => refused("belongs to another install"),
    }
}

/// Launches a detached `/bin/sh` process polling `pid` every 0.1s (up to 60s) before `exec`ing `command`.
pub fn run_after_exit(pid: u32, command: &[OsString]) -> Result<(), InstallError> {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(WAITER)
        .arg("unified-input-relaunch")
        .arg(pid.to_string())
        .args(command)
        .env("WAIT_TENTHS", RELAUNCH_WAIT_TENTHS.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(drop)
        .map_err(|error| InstallError::Failed(format!("could not start the relauncher: {error}")))
}

#[cfg(target_os = "macos")]
fn swap(a: &Path, b: &Path) -> Result<(), InstallError> {
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        a,
        rustix::fs::CWD,
        b,
        rustix::fs::RenameFlags::EXCHANGE,
    )
    .map_err(|error| {
        InstallError::Failed(format!(
            "could not swap {} and {}: {error}",
            a.display(),
            b.display()
        ))
    })
}

#[cfg(target_os = "macos")]
fn unpack(zip: &Path, folder: &Path) -> Result<(), InstallError> {
    validate_zip(zip)?;
    let output = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(folder)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| InstallError::Failed(format!("could not run ditto: {error}")))?;
    if !output.status.success() {
        return Err(InstallError::Rejected(format!(
            "could not unpack the update: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

const MAX_UNCOMPRESSED_ZIP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ZIP_ENTRIES: u64 = 100_000;
const MAX_ZIP_CD_BYTES: u64 = 64 * 1024 * 1024;

/// Pure-Rust ZIP archive security validator run before unpacking.
pub fn validate_zip(zip: &Path) -> Result<(), InstallError> {
    let reject = |why: &str| InstallError::Rejected(format!("invalid update archive: {why}"));
    let mut file = fs::File::open(zip).map_err(|e| failed("open", zip, &e))?;
    let file_len = file
        .metadata()
        .map_err(|e| failed("read", zip, &e))?
        .len();
    if file_len < 22 {
        return Err(reject("truncated ZIP archive"));
    }

    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| failed("seek", zip, &e))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)
        .map_err(|e| failed("read", zip, &e))?;

    let eocd_pos = (0..=tail_len - 22)
        .rev()
        .find(|&i| {
            if tail[i..i + 4] != [0x50, 0x4b, 0x05, 0x06] {
                return false;
            }
            let comment_len = usize::from(u16::from_le_bytes([tail[i + 20], tail[i + 21]]));
            i + 22 + comment_len == tail_len
        })
        .ok_or_else(|| reject("missing ZIP end-of-central-directory"))?;
    let eocd = &tail[eocd_pos..];
    let disk_num = u16::from_le_bytes([eocd[4], eocd[5]]);
    let cd_start_disk = u16::from_le_bytes([eocd[6], eocd[7]]);
    if disk_num != 0 || cd_start_disk != 0 {
        return Err(reject("multi-disk ZIP archives are unsupported"));
    }
    let mut entries = u64::from(u16::from_le_bytes([eocd[10], eocd[11]]));
    let mut cd_size = u64::from(u32::from_le_bytes([
        eocd[12], eocd[13], eocd[14], eocd[15],
    ]));
    let mut cd_offset = u64::from(u32::from_le_bytes([
        eocd[16], eocd[17], eocd[18], eocd[19],
    ]));

    if entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
        if eocd_pos < 20 || tail[eocd_pos - 20..eocd_pos - 16] != [0x50, 0x4b, 0x06, 0x07] {
            return Err(reject("missing ZIP64 locator"));
        }
        let loc = &tail[eocd_pos - 20..eocd_pos];
        let z64_offset = u64::from_le_bytes(loc[8..16].try_into().unwrap_or([0; 8]));
        file.seek(SeekFrom::Start(z64_offset))
            .map_err(|e| failed("seek", zip, &e))?;
        let mut z64 = [0u8; 56];
        file.read_exact(&mut z64)
            .map_err(|e| failed("read", zip, &e))?;
        if z64[0..4] != [0x50, 0x4b, 0x06, 0x06] {
            return Err(reject("invalid ZIP64 end-of-central-directory"));
        }
        entries = u64::from_le_bytes(z64[32..40].try_into().unwrap_or([0; 8]));
        cd_size = u64::from_le_bytes(z64[40..48].try_into().unwrap_or([0; 8]));
        cd_offset = u64::from_le_bytes(z64[48..56].try_into().unwrap_or([0; 8]));
    }

    if entries > MAX_ZIP_ENTRIES {
        return Err(reject("too many archive entries"));
    }
    if cd_size > MAX_ZIP_CD_BYTES {
        return Err(reject("central directory too large"));
    }
    if cd_offset
        .checked_add(cd_size)
        .is_none_or(|end| end > file_len)
    {
        return Err(reject("central directory exceeds archive size"));
    }
    let cd_len = usize::try_from(cd_size).map_err(|_| reject("central directory too large"))?;
    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| failed("seek", zip, &e))?;
    let mut cd = vec![0u8; cd_len];
    file.read_exact(&mut cd)
        .map_err(|e| failed("read", zip, &e))?;

    let mut pos = 0usize;
    let mut total_uncompressed = 0u64;
    let mut symlinks = HashSet::new();
    let mut paths = Vec::new();
    for _ in 0..entries {
        if pos + 46 > cd.len() || cd[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(reject("malformed central directory header"));
        }
        let method = u16::from_le_bytes([cd[pos + 10], cd[pos + 11]]);
        if !matches!(method, 0 | 8) {
            return Err(reject("unsupported compression method"));
        }
        let mut comp_size = u64::from(u32::from_le_bytes([
            cd[pos + 20],
            cd[pos + 21],
            cd[pos + 22],
            cd[pos + 23],
        ]));
        let mut uncomp_size = u64::from(u32::from_le_bytes([
            cd[pos + 24],
            cd[pos + 25],
            cd[pos + 26],
            cd[pos + 27],
        ]));
        let name_len = usize::from(u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]));
        let extra_len = usize::from(u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]));
        let comment_len = usize::from(u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]));
        let ext_attrs =
            u32::from_le_bytes([cd[pos + 38], cd[pos + 39], cd[pos + 40], cd[pos + 41]]);
        let mut local_offset = u64::from(u32::from_le_bytes([
            cd[pos + 42],
            cd[pos + 43],
            cd[pos + 44],
            cd[pos + 45],
        ]));

        let name_start = pos + 46;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd.len() {
            return Err(reject("truncated central directory entry"));
        }
        let name = std::str::from_utf8(&cd[name_start..extra_start])
            .map_err(|_| reject("non-UTF-8 entry name"))?;

        // Parse ZIP64 extra field (0x0001) if any 32-bit field is saturated.
        if uncomp_size == 0xFFFF_FFFF || comp_size == 0xFFFF_FFFF || local_offset == 0xFFFF_FFFF {
            let extra = &cd[extra_start..extra_start + extra_len];
            let mut ep = 0;
            while ep + 4 <= extra.len() {
                let id = u16::from_le_bytes([extra[ep], extra[ep + 1]]);
                let sz = usize::from(u16::from_le_bytes([extra[ep + 2], extra[ep + 3]]));
                ep += 4;
                if ep + sz > extra.len() {
                    break;
                }
                if id == 0x0001 {
                    let mut p = ep;
                    if uncomp_size == 0xFFFF_FFFF && p + 8 <= ep + sz {
                        uncomp_size =
                            u64::from_le_bytes(extra[p..p + 8].try_into().unwrap_or([0; 8]));
                        p += 8;
                    }
                    if comp_size == 0xFFFF_FFFF && p + 8 <= ep + sz {
                        comp_size =
                            u64::from_le_bytes(extra[p..p + 8].try_into().unwrap_or([0; 8]));
                        p += 8;
                    }
                    if local_offset == 0xFFFF_FFFF && p + 8 <= ep + sz {
                        local_offset =
                            u64::from_le_bytes(extra[p..p + 8].try_into().unwrap_or([0; 8]));
                    }
                    break;
                }
                ep += sz;
            }
        }

        total_uncompressed = total_uncompressed
            .checked_add(uncomp_size)
            .filter(|&total| total <= MAX_UNCOMPRESSED_ZIP_BYTES)
            .ok_or_else(|| reject("uncompressed size exceeds limit"))?;

        let root = validate_zip_entry_path(name).map_err(reject)?;

        let unix_attrs = ext_attrs >> 16;
        if (unix_attrs & 0o6000) != 0 {
            return Err(reject("setuid or setgid entry is not allowed"));
        }
        let unix_mode = unix_attrs & 0o170000;
        if !matches!(unix_mode, 0 | 0o100000 | 0o040000 | 0o120000) {
            return Err(reject("unsupported special file entry"));
        }

        let data_offset = validate_local_header(
            &mut file,
            file_len,
            local_offset,
            name,
            method,
            comp_size,
            uncomp_size,
        )
        .map_err(reject)?;

        let trimmed = name.trim_end_matches('/');
        if unix_mode == 0o120000 {
            if root != ZipRoot::App || method != 0 || comp_size != uncomp_size || comp_size > 4096 {
                return Err(reject("unsupported symlink entry"));
            }
            let target = read_stored_entry(&mut file, data_offset, comp_size as usize)
                .map_err(|_| reject("unreadable symlink entry"))?;
            let target_str =
                std::str::from_utf8(&target).map_err(|_| reject("non-UTF-8 symlink target"))?;
            validate_zip_symlink_target(name, target_str).map_err(reject)?;
            symlinks.insert(trimmed.to_owned());
        }
        if root == ZipRoot::App {
            paths.push(trimmed.to_owned());
        }

        pos = next_pos;
    }
    if pos != cd.len() {
        return Err(reject("trailing central directory data"));
    }
    if !symlinks.is_empty() {
        for path in &paths {
            for (idx, _) in path.match_indices('/') {
                if symlinks.contains(&path[..idx]) {
                    return Err(reject("entry traverses symlink"));
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZipRoot {
    App,
    MacOsX,
}

fn validate_zip_entry_path(name: &str) -> Result<ZipRoot, &'static str> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return Err("unsafe entry path");
    }
    let trimmed = name.trim_end_matches('/');
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("traversal segment in entry path");
        }
    }
    let app_prefix = format!("{}/", super::APP_NAME);
    if trimmed == super::APP_NAME || trimmed.starts_with(&app_prefix) {
        return Ok(ZipRoot::App);
    }
    let macosx_dot = format!("__MACOSX/._{}", super::APP_NAME);
    let macosx_app = format!("__MACOSX/{}", super::APP_NAME);
    let macosx_app_prefix = format!("__MACOSX/{}/", super::APP_NAME);
    if trimmed == "__MACOSX"
        || trimmed == macosx_dot
        || trimmed == macosx_app
        || trimmed.starts_with(&macosx_app_prefix)
    {
        return Ok(ZipRoot::MacOsX);
    }
    Err("entry outside Unified Input.app/")
}

fn validate_zip_symlink_target(entry_name: &str, target: &str) -> Result<(), &'static str> {
    if target.is_empty() || target.starts_with('/') || target.contains('\0') {
        return Err("symlink escapes Unified Input.app/");
    }
    let mut depth = entry_name
        .trim_end_matches('/')
        .split('/')
        .count()
        .saturating_sub(1);
    for segment in target.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if depth <= 1 {
                    return Err("symlink escapes Unified Input.app/");
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    Ok(())
}

fn validate_local_header(
    file: &mut fs::File,
    file_len: u64,
    local_offset: u64,
    cd_name: &str,
    cd_method: u16,
    cd_comp_size: u64,
    cd_uncomp_size: u64,
) -> Result<u64, &'static str> {
    file.seek(SeekFrom::Start(local_offset))
        .map_err(|_| "unreadable local header")?;
    let mut header = [0u8; 30];
    file.read_exact(&mut header)
        .map_err(|_| "truncated local header")?;
    if header[0..4] != [0x50, 0x4b, 0x03, 0x04] {
        return Err("bad local header");
    }
    let flags = u16::from_le_bytes([header[6], header[7]]);
    let method = u16::from_le_bytes([header[8], header[9]]);
    if method != cd_method {
        return Err("local header method mismatch");
    }
    if (flags & 0x0008) == 0 {
        let comp = u32::from_le_bytes([header[18], header[19], header[20], header[21]]);
        let uncomp = u32::from_le_bytes([header[22], header[23], header[24], header[25]]);
        if comp != 0xFFFF_FFFF && u64::from(comp) != cd_comp_size {
            return Err("local header compressed size mismatch");
        }
        if uncomp != 0xFFFF_FFFF && u64::from(uncomp) != cd_uncomp_size {
            return Err("local header uncompressed size mismatch");
        }
    }
    let name_len = usize::from(u16::from_le_bytes([header[26], header[27]]));
    let extra_len = u64::from(u16::from_le_bytes([header[28], header[29]]));
    if name_len != cd_name.len() {
        return Err("local header name mismatch");
    }
    let mut lfh_name = vec![0u8; name_len];
    file.read_exact(&mut lfh_name)
        .map_err(|_| "truncated local header name")?;
    if lfh_name.as_slice() != cd_name.as_bytes() {
        return Err("local header name mismatch");
    }
    let data_offset = local_offset
        .checked_add(30)
        .and_then(|v| v.checked_add(name_len as u64))
        .and_then(|v| v.checked_add(extra_len))
        .ok_or("local header offset overflow")?;
    if data_offset
        .checked_add(cd_comp_size)
        .is_none_or(|end| end > file_len)
    {
        return Err("entry data exceeds archive size");
    }
    Ok(data_offset)
}

fn read_stored_entry(file: &mut fs::File, data_offset: u64, size: usize) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(data_offset))?;
    let mut data = vec![0u8; size];
    file.read_exact(&mut data)?;
    Ok(data)
}

#[cfg(target_os = "macos")]
pub fn verify_bundle(app: &Path, expected: &Expected) -> Result<(), InstallError> {
    let rejected = |why: String| Err(InstallError::Rejected(why));
    let is_dir = fs::symlink_metadata(app).is_ok_and(|meta| meta.file_type().is_dir());
    if !is_dir {
        return rejected(format!("the update has no {} folder", super::APP_NAME));
    }
    let plist = app.join("Contents/Info.plist");
    let value = |key: &str| plist_value(&plist, key);
    let bundle_id = value("CFBundleIdentifier")?;
    if bundle_id != expected.bundle_id {
        return rejected(format!(
            "the update is {bundle_id}, not {}",
            expected.bundle_id
        ));
    }
    let version = value("CFBundleShortVersionString")?;
    if version != expected.version {
        return rejected(format!(
            "the update is version {version}, not {}",
            expected.version
        ));
    }
    let build = value("CFBundleVersion")?;
    if build != expected.build.to_string() {
        return rejected(format!(
            "the update is build {build}, not {}",
            expected.build
        ));
    }
    let minimum = value("LSMinimumSystemVersion")?;
    match OsVersion::parse(&minimum) {
        Some(minimum) if minimum <= expected.os_version => {}
        _ => return rejected(format!("the update needs macOS {minimum}")),
    }
    let executable = value("CFBundleExecutable")?;
    if executable.is_empty() || executable.contains('/') || executable.starts_with('.') {
        return rejected(format!("the update's executable is {executable:?}"));
    }
    let header = read_head(&app.join("Contents/MacOS").join(&executable))?;
    if !has_host_cpu(&header) {
        return rejected(format!(
            "the update has no {} executable",
            super::ARCH
        ));
    }
    let output = Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(format!("-R={}", expected.requirement.trim()))
        .arg(app)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| InstallError::Failed(format!("could not run codesign: {error}")))?;
    if !output.status.success() {
        return rejected(format!(
            "the update's code signature is not Unified Input's notarized Developer ID: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn plist_value(plist: &Path, key: &str) -> Result<String, InstallError> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(plist)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| InstallError::Failed(format!("could not run plutil: {error}")))?;
    if !output.status.success() {
        return Err(InstallError::Rejected(format!(
            "the update's Info.plist has no {key}"
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn read_head(path: &Path) -> Result<Vec<u8>, InstallError> {
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(4096).read_to_end(&mut head))
        .map_err(|_| InstallError::Rejected("the update's executable is unreadable".to_owned()))?;
    Ok(head)
}

const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

#[cfg(any(target_os = "macos", test))]
fn has_host_cpu(head: &[u8]) -> bool {
    let want = match super::ARCH {
        "arm64" => CPU_TYPE_ARM64,
        "x86_64" => CPU_TYPE_X86_64,
        _ => return false,
    };
    has_macho_cpu(head, want)
}

#[cfg(any(target_os = "macos", test))]
fn has_macho_cpu(head: &[u8], cpu_type: u32) -> bool {
    let word = |at: usize, big: bool| -> Option<u32> {
        let bytes: [u8; 4] = head.get(at..at + 4)?.try_into().ok()?;
        Some(match big {
            true => u32::from_be_bytes(bytes),
            false => u32::from_le_bytes(bytes),
        })
    };
    match word(0, true) {
        Some(0xcffa_edfe) => word(4, false) == Some(cpu_type),
        Some(magic @ (0xcafe_babe | 0xcafe_babf)) => {
            let stride = if magic == 0xcafe_babe { 20 } else { 32 };
            let count = word(4, true).unwrap_or(0).min(16) as usize;
            (0..count).any(|index| word(8 + index * stride, true) == Some(cpu_type))
        }
        _ => false,
    }
}

fn remove_staging_folder(folder: &Path) -> Result<(), InstallError> {
    let named = folder
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(STAGING_PREFIX));
    if !named {
        return Err(InstallError::Failed(format!(
            "refused to remove {}",
            folder.display()
        )));
    }
    match fs::symlink_metadata(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(failed("inspect", folder, &error)),
        Ok(meta) if meta.file_type().is_dir() => {
            make_writable(folder);
            fs::remove_dir_all(folder).map_err(|error| failed("remove", folder, &error))
        }
        Ok(_) => fs::remove_file(folder).map_err(|error| failed("remove", folder, &error)),
    }
}

fn make_writable(folder: &Path) {
    if let Ok(meta) = fs::symlink_metadata(folder) {
        let mut permissions = meta.permissions();
        permissions.set_mode(permissions.mode() | 0o700);
        drop(fs::set_permissions(folder, permissions));
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            make_writable(&entry.path());
        }
    }
}

fn failed(action: &str, path: &Path, error: &std::io::Error) -> InstallError {
    InstallError::Failed(format!("could not {action} {}: {error}", path.display()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    struct ZipEntrySpec<'a> {
        cd_name: &'a str,
        lfh_name: &'a str,
        cd_method: u16,
        lfh_method: u16,
        ext_attrs: u32,
        data: &'a [u8],
        cd_uncomp_override: Option<u32>,
    }

    impl<'a> ZipEntrySpec<'a> {
        fn file(name: &'a str, data: &'a [u8]) -> Self {
            Self {
                cd_name: name,
                lfh_name: name,
                cd_method: 0,
                lfh_method: 0,
                ext_attrs: 0o100644 << 16,
                data,
                cd_uncomp_override: None,
            }
        }

        fn symlink(name: &'a str, target: &'a str) -> Self {
            Self {
                cd_name: name,
                lfh_name: name,
                cd_method: 0,
                lfh_method: 0,
                ext_attrs: 0o120777 << 16,
                data: target.as_bytes(),
                cd_uncomp_override: None,
            }
        }
    }

    fn build_synthetic_zip(entries: &[ZipEntrySpec<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for e in entries {
            let local_offset = out.len() as u32;
            let comp_len = e.data.len() as u32;
            let uncomp_len = e.cd_uncomp_override.unwrap_or(comp_len);

            // Local file header
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&e.lfh_method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // time
            out.extend_from_slice(&0u16.to_le_bytes()); // date
            out.extend_from_slice(&0u32.to_le_bytes()); // crc32
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&(e.lfh_name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(e.lfh_name.as_bytes());
            out.extend_from_slice(e.data);

            // Central directory header
            cd.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            cd.extend_from_slice(&0x031eu16.to_le_bytes()); // version made by (Unix)
            cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
            cd.extend_from_slice(&0u16.to_le_bytes()); // flags
            cd.extend_from_slice(&e.cd_method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // time
            cd.extend_from_slice(&0u16.to_le_bytes()); // date
            cd.extend_from_slice(&0u32.to_le_bytes()); // crc32
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&(e.cd_name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk number
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            cd.extend_from_slice(&e.ext_attrs.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(e.cd_name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // End of central directory
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    fn write_zip(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn zip_validator_accepts_app_and_macosx_and_valid_internal_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = build_synthetic_zip(&[
            ZipEntrySpec::file("Unified Input.app/Contents/Info.plist", b"greendale"),
            ZipEntrySpec::file("__MACOSX/Unified Input.app/Contents/._Info.plist", b"meta"),
            ZipEntrySpec::symlink(
                "Unified Input.app/Contents/Current",
                "Info.plist",
            ),
        ]);
        let p = write_zip(dir.path(), "good.zip", &bytes);
        validate_zip(&p).unwrap();
    }

    #[test]
    fn zip_validator_blocks_malicious_archives() {
        let dir = tempfile::tempdir().unwrap();

        let bad_cases: Vec<(&str, Vec<ZipEntrySpec<'_>>)> = vec![
            (
                "traversal",
                vec![ZipEntrySpec::file("Unified Input.app/../evil", b"x")],
            ),
            (
                "absolute path",
                vec![ZipEntrySpec::file("/tmp/evil", b"x")],
            ),
            (
                "backslash",
                vec![ZipEntrySpec::file("Unified Input.app\\evil", b"x")],
            ),
            (
                "nul byte",
                vec![ZipEntrySpec::file("Unified Input.app/a\0b", b"x")],
            ),
            (
                "outside allowlist",
                vec![ZipEntrySpec::file("Greendale.app/Contents/Info.plist", b"x")],
            ),
            (
                "setuid",
                vec![ZipEntrySpec {
                    ext_attrs: 0o104755 << 16,
                    ..ZipEntrySpec::file("Unified Input.app/Contents/MacOS/bin", b"x")
                }],
            ),
            (
                "setgid",
                vec![ZipEntrySpec {
                    ext_attrs: 0o102755 << 16,
                    ..ZipEntrySpec::file("Unified Input.app/Contents/MacOS/bin", b"x")
                }],
            ),
            (
                "special file fifo",
                vec![ZipEntrySpec {
                    ext_attrs: 0o010644 << 16,
                    ..ZipEntrySpec::file("Unified Input.app/Contents/pipe", b"")
                }],
            ),
            (
                "bad compression method",
                vec![ZipEntrySpec {
                    cd_method: 12,
                    lfh_method: 12,
                    ..ZipEntrySpec::file("Unified Input.app/Contents/Info.plist", b"x")
                }],
            ),
            (
                "lfh/cd name mismatch",
                vec![ZipEntrySpec {
                    cd_name: "Unified Input.app/Contents/Info.plist",
                    lfh_name: "Unified Input.app/Contents/Evil.plist",
                    ..ZipEntrySpec::file("Unified Input.app/Contents/Info.plist", b"x")
                }],
            ),
            (
                "lfh/cd method mismatch",
                vec![ZipEntrySpec {
                    cd_method: 0,
                    lfh_method: 8,
                    ..ZipEntrySpec::file("Unified Input.app/Contents/Info.plist", b"x")
                }],
            ),
            (
                "lfh/cd size mismatch",
                vec![ZipEntrySpec {
                    cd_uncomp_override: Some(999),
                    ..ZipEntrySpec::file("Unified Input.app/Contents/Info.plist", b"x")
                }],
            ),
            (
                "absolute symlink",
                vec![ZipEntrySpec::symlink(
                    "Unified Input.app/Contents/link",
                    "/etc/passwd",
                )],
            ),
            (
                "escaping relative symlink",
                vec![ZipEntrySpec::symlink(
                    "Unified Input.app/Contents/link",
                    "../../outside",
                )],
            ),
            (
                "traverse through symlink",
                vec![
                    ZipEntrySpec::symlink("Unified Input.app/Contents/Dir", "MacOS"),
                    ZipEntrySpec::file("Unified Input.app/Contents/Dir/payload", b"troy"),
                ],
            ),
        ];

        for (idx, (name, specs)) in bad_cases.iter().enumerate() {
            let bytes = build_synthetic_zip(specs);
            let p = write_zip(dir.path(), &format!("case-{idx}.zip"), &bytes);
            let got = validate_zip(&p);
            assert!(
                matches!(got, Err(InstallError::Rejected(_))),
                "case {name}: expected Rejected, got {got:?}"
            );
        }

        // Oversized uncompressed total across entries (> 2 GiB).
        let huge = ZipEntrySpec {
            cd_uncomp_override: Some(1_500_000_000),
            ..ZipEntrySpec::file("Unified Input.app/Contents/a", b"x")
        };
        let huge2 = ZipEntrySpec {
            cd_uncomp_override: Some(1_500_000_000),
            ..ZipEntrySpec::file("Unified Input.app/Contents/b", b"x")
        };
        // Set LFH flag bit 3 (data descriptor) so LFH size mismatch doesn't trigger first.
        let mut bytes = build_synthetic_zip(&[huge, huge2]);
        // Patch LFH flags for both entries to 0x0008.
        let mut i = 0;
        while i + 8 < bytes.len() {
            if bytes[i..i + 4] == [0x50, 0x4b, 0x03, 0x04] {
                bytes[i + 6] = 0x08;
            }
            i += 1;
        }
        let p = write_zip(dir.path(), "huge.zip", &bytes);
        let got = validate_zip(&p);
        assert!(matches!(got, Err(InstallError::Rejected(_))), "{got:?}");
    }

    #[test]
    fn mach_o_headers_name_their_architectures() {
        let thin = |cpu: u32| {
            let mut head = 0xfeed_facf_u32.to_le_bytes().to_vec();
            head.extend(cpu.to_le_bytes());
            head
        };
        let fat = |cpus: &[u32]| {
            let mut head = 0xcafe_babe_u32.to_be_bytes().to_vec();
            head.extend((cpus.len() as u32).to_be_bytes());
            for cpu in cpus {
                head.extend(cpu.to_be_bytes());
                head.extend([0; 16]);
            }
            head
        };
        assert!(has_macho_cpu(&thin(CPU_TYPE_ARM64), CPU_TYPE_ARM64));
        assert!(!has_macho_cpu(&thin(CPU_TYPE_X86_64), CPU_TYPE_ARM64));
        assert!(has_macho_cpu(
            &fat(&[CPU_TYPE_X86_64, CPU_TYPE_ARM64]),
            CPU_TYPE_ARM64
        ));
        assert!(!has_macho_cpu(&fat(&[CPU_TYPE_X86_64]), CPU_TYPE_ARM64));
        assert!(!has_macho_cpu(b"#!/bin/sh\n", CPU_TYPE_ARM64));
    }

    #[test]
    fn make_writable_unlocks_unreadable_directory_before_removal() {
        let root = tempfile::tempdir().unwrap();
        let locked = root.path().join(format!("{STAGING_PREFIX}99"));
        let nested = locked.join("unpack/Unified Input.app");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("Info.plist"), b"greendale").unwrap();
        fs::set_permissions(&nested, fs::Permissions::from_mode(0o000)).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        remove_staging_folder(&locked).unwrap();
        assert!(!locked.exists());
    }

    #[cfg(target_os = "macos")]
    mod macos_tests {
        use std::time::Instant;

        use super::*;

        const TEST_ID: &str = super::super::super::BUNDLE_ID;
        const TEST_REQUIREMENT: &str = "identifier \"com.rselbach.UnifiedInput\"";

        pub(crate) fn bundle(root: &Path, id: &str, version: &str, build: u64) -> PathBuf {
            let app = root.join(super::super::super::APP_NAME);
            fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            fs::copy("/usr/bin/true", app.join("Contents/MacOS/UnifiedInput")).unwrap();
            fs::write(
                app.join("Contents/Info.plist"),
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                     <key>CFBundleIdentifier</key><string>{id}</string>\
                     <key>CFBundleExecutable</key><string>UnifiedInput</string>\
                     <key>CFBundleShortVersionString</key><string>{version}</string>\
                     <key>CFBundleVersion</key><string>{build}</string>\
                     <key>LSMinimumSystemVersion</key><string>14.0</string>\
                     </dict></plist>"
                ),
            )
            .unwrap();
            let status = Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-", "--identifier", id])
                .arg(&app)
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
            app
        }

        pub(crate) fn zip(app: &Path, out: &Path) {
            let status = Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
                .arg(app)
                .arg(out)
                .status()
                .unwrap();
            assert!(status.success());
        }

        fn expected(version: &str, build: u64) -> Expected {
            Expected {
                bundle_id: TEST_ID.to_owned(),
                version: version.to_owned(),
                build,
                os_version: OsVersion::parse("14.0").unwrap(),
                requirement: TEST_REQUIREMENT.to_owned(),
            }
        }

        fn version(app: &Path) -> String {
            plist_value(&app.join("Contents/Info.plist"), "CFBundleVersion").unwrap()
        }

        fn names(dir: &Path) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn installed_and_update(root: &Path) -> (PathBuf, PathBuf) {
            let installed = bundle(&root.join("Applications"), TEST_ID, "0.1.0", 41);
            let update = bundle(&root.join("source"), TEST_ID, "0.2.0", 42);
            let archive = root.join("UnifiedInput.zip");
            zip(&update, &archive);
            (installed, archive)
        }

        fn no_relaunch() -> Result<(), InstallError> {
            Ok(())
        }

        #[test]
        fn the_developer_id_requirement_compiles() {
            let status = Command::new("/usr/bin/csreq")
                .arg(format!("-r={}", super::super::super::CODE_REQUIREMENT.trim()))
                .arg("-t")
                .stdout(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success());
        }

        #[test]
        fn only_the_promised_app_passes() {
            let root = tempfile::tempdir().unwrap();
            let app = bundle(&root.path().join("good"), TEST_ID, "0.2.0", 42);
            verify_bundle(&app, &expected("0.2.0", 42)).unwrap();

            let cases = [
                ("another version", expected("0.2.1", 42)),
                ("another build", expected("0.2.0", 43)),
                (
                    "too old an OS",
                    Expected {
                        os_version: OsVersion::parse("13.5").unwrap(),
                        ..expected("0.2.0", 42)
                    },
                ),
                (
                    "ad hoc is not Developer ID",
                    Expected {
                        requirement: super::super::super::CODE_REQUIREMENT.to_owned(),
                        ..expected("0.2.0", 42)
                    },
                ),
            ];
            for (name, tc) in cases {
                let got = verify_bundle(&app, &tc);
                assert!(
                    matches!(got, Err(InstallError::Rejected(_))),
                    "{name}: {got:?}"
                );
            }

            let other = bundle(
                &root.path().join("other"),
                "edu.greendale.UnifiedInput",
                "0.2.0",
                42,
            );
            assert!(verify_bundle(&other, &expected("0.2.0", 42)).is_err());

            fs::write(app.join("Contents/MacOS/UnifiedInput"), b"Senor Chang").unwrap();
            assert!(verify_bundle(&app, &expected("0.2.0", 42)).is_err());
        }

        #[test]
        fn a_zip_stages_beside_the_app_and_swaps_in() {
            let root = tempfile::tempdir().unwrap();
            let (installed, archive) = installed_and_update(root.path());
            let lookalike = installed.with_file_name(format!("{STAGING_PREFIX}42"));
            fs::create_dir_all(lookalike.join("Troy")).unwrap();

            let staged = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            assert_ne!(staged.folder, lookalike);
            assert!(lookalike.join("Troy").exists());
            assert_eq!(staged.installed, fs::canonicalize(&installed).unwrap());

            apply_with(&staged, 41, &swap, no_relaunch).unwrap();
            assert_eq!(version(&installed), "42");
            assert_eq!(version(&staged.app), "41");

            remove_leftovers(&installed);
            assert!(staged.folder.exists());
            let folder = staged.folder.clone();
            drop(staged);
            remove_leftovers(&installed);
            assert!(!folder.exists());
            assert!(lookalike.join("Troy").exists());
            assert_eq!(version(&installed), "42");
        }

        #[test]
        fn a_rejected_update_leaves_nothing_behind() {
            let root = tempfile::tempdir().unwrap();
            let installed = bundle(&root.path().join("Applications"), TEST_ID, "0.1.0", 41);
            let update = bundle(
                &root.path().join("source"),
                "edu.greendale.UnifiedInput",
                "0.2.0",
                42,
            );
            let archive = root.path().join("UnifiedInput.zip");
            zip(&update, &archive);
            let got = stage(&archive, &installed, &expected("0.2.0", 42));
            assert!(matches!(got, Err(InstallError::Rejected(_))), "{got:?}");
            assert_eq!(
                names(installed.parent().unwrap()),
                [super::super::super::APP_NAME]
            );
        }

        #[test]
        fn cleanup_removes_only_this_installs_free_staging_folders() {
            let root = tempfile::tempdir().unwrap();
            let (installed, archive) = installed_and_update(root.path());
            let parent = installed.parent().unwrap().to_path_buf();
            let copy = parent.join("Unified Input Copy.app");
            fs::create_dir_all(&copy).unwrap();
            fs::create_dir_all(parent.join("Greendale.app/Contents")).unwrap();
            fs::create_dir_all(parent.join(format!("{STAGING_PREFIX}7/Contents"))).unwrap();
            fs::create_dir_all(parent.join(format!("{STAGING_PREFIX}8"))).unwrap();
            fs::write(parent.join(format!("{STAGING_PREFIX}8")).join(RECEIPT), b"Pierce").unwrap();
            fs::write(parent.join(format!("{STAGING_PREFIX}9")), b"file").unwrap();

            let ours = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            let theirs = stage(&archive, &copy, &expected("0.2.0", 42)).unwrap();
            let held = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            let (ours_folder, theirs_folder) = (ours.folder.clone(), theirs.folder.clone());
            drop(ours);
            drop(theirs);
            let other = fs::File::open(held.folder.join(RECEIPT)).unwrap();
            let held_folder = held.folder.clone();
            drop(held);
            rustix::fs::flock(&other, FlockOperation::NonBlockingLockExclusive).unwrap();

            remove_leftovers(&installed);
            assert!(!ours_folder.exists());
            assert!(theirs_folder.exists());
            assert!(held_folder.exists());

            drop(other);
            remove_leftovers(&installed);
            assert!(!held_folder.exists());
            remove_leftovers(&copy);
            assert!(!theirs_folder.exists());
            assert_eq!(
                names(&parent),
                [
                    format!("{STAGING_PREFIX}7"),
                    format!("{STAGING_PREFIX}8"),
                    format!("{STAGING_PREFIX}9"),
                    "Greendale.app".to_owned(),
                    "Unified Input Copy.app".to_owned(),
                    super::super::super::APP_NAME.to_owned(),
                ]
            );
            assert!(remove_staging_folder(&installed).is_err());
        }

        #[test]
        fn a_tampered_or_replaced_staged_app_is_refused_at_restart() {
            let root = tempfile::tempdir().unwrap();
            let (installed, archive) = installed_and_update(root.path());

            let tampered = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            fs::write(
                tampered.app.join("Contents/MacOS/UnifiedInput"),
                b"Chang was here",
            )
            .unwrap();
            let got = apply_with(&tampered, 41, &swap, no_relaunch);
            assert!(matches!(
                got,
                Err(ApplyError::NotApplied(InstallError::Rejected(_)))
            ));
            assert_eq!(version(&installed), "41");

            let relabeled = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            fs::remove_file(relabeled.folder.join(RECEIPT)).unwrap();
            fs::write(relabeled.folder.join(RECEIPT), b"{}").unwrap();
            let got = apply_with(&relabeled, 41, &swap, no_relaunch);
            assert!(matches!(got, Err(ApplyError::NotApplied(_))));
            assert_eq!(version(&installed), "41");
            discard(&relabeled);
            assert!(relabeled.folder.exists());
        }

        #[test]
        fn a_failed_relaunch_undoes_the_swap_or_reports_the_stranded_app() {
            let root = tempfile::tempdir().unwrap();
            let (installed, archive) = installed_and_update(root.path());
            let no_launcher = || Err(InstallError::Failed("no launcher".to_owned()));

            let staged = stage(&archive, &installed, &expected("0.2.0", 42)).unwrap();
            let got = apply_with(&staged, 41, &swap, no_launcher);
            assert!(matches!(got, Err(ApplyError::NotApplied(_))));
            assert_eq!(version(&installed), "41");

            let swaps = AtomicU32::new(0);
            let undo_fails = |a: &Path, b: &Path| match swaps.fetch_add(1, Ordering::SeqCst) {
                0 => swap(a, b),
                _ => Err(InstallError::Failed("volume went away".to_owned())),
            };
            let got = apply_with(&staged, 41, &undo_fails, no_launcher);
            assert!(matches!(got, Err(ApplyError::Stranded { .. })));
            assert_eq!(version(&installed), "42");
            assert_eq!(version(&staged.app), "41");
        }

        #[test]
        fn translocated_and_read_only_apps_are_not_replaceable() {
            let root = tempfile::tempdir().unwrap();
            let app = root.path().join(super::super::super::APP_NAME);
            fs::create_dir_all(&app).unwrap();
            assert!(replaceable(&app));

            let translocated = root
                .path()
                .join("AppTranslocation/x")
                .join(super::super::super::APP_NAME);
            fs::create_dir_all(&translocated).unwrap();
            assert!(!replaceable(&translocated));

            // Read-only bundle rejected.
            let ro_dir = root.path().join("readonly");
            let ro_app = ro_dir.join(super::super::super::APP_NAME);
            fs::create_dir_all(&ro_app).unwrap();
            fs::set_permissions(&ro_app, fs::Permissions::from_mode(0o555)).unwrap();
            assert!(!replaceable(&ro_app));
            fs::set_permissions(&ro_app, fs::Permissions::from_mode(0o755)).unwrap();

            assert!(!replaceable(Path::new("/System/Applications/Calculator.app")));
            assert!(!replaceable(Path::new(super::super::super::APP_NAME)));
        }

        #[test]
        fn the_relauncher_waits_for_the_parent_process() {
            let root = tempfile::tempdir().unwrap();
            let marker = root.path().join("relaunched");
            let mut old = Command::new("/bin/sleep").arg("1").spawn().unwrap();
            let started = Instant::now();
            run_after_exit(
                old.id(),
                &[
                    OsString::from("/usr/bin/touch"),
                    marker.clone().into_os_string(),
                ],
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(300));
            assert!(!marker.exists());
            old.wait().unwrap();
            while !marker.exists() && started.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(marker.exists());
        }
    }
}

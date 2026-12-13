use anyhow::{Context, Result, bail};
use std::{
    fs::{self, File, TryLockError},
    path::Path,
};

pub struct InstanceLock {
    // Keep the same inode on disk so a competing process cannot lock a replacement.
    file: File,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        // A concurrently spawned child can still hold a copy until exec.
        let _ = self.file.unlock();
    }
}

impl InstanceLock {
    pub fn acquire(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .with_context(|| format!("cannot open lock {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(TryLockError::WouldBlock) => bail!(
                "unified-input is already running ({} is locked)",
                path.display()
            ),
            Err(TryLockError::Error(e)) => Err(e).context("cannot lock unified-input instance"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contends_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("greendale/unified-input.lock");
        let lock = InstanceLock::acquire(&path).unwrap();
        let error = InstanceLock::acquire(&path).err().unwrap();
        assert!(error.to_string().contains("already running"));
        drop(lock);
        InstanceLock::acquire(&path).unwrap();
    }
}

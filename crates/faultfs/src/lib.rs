//! Fault-injecting file layer.
//!
//! This crate wraps file IO so tests can simulate crashes and disk faults:
//! torn writes, partial sync, and injected IO errors. Production code uses the
//! same API with a no-op fault controller.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A controllable fault plan. Tests configure this; production uses `default()`.
#[derive(Debug, Default, Clone)]
pub struct FaultPlan {
    /// Fail the next write matching this path (or any path if None) with an error.
    pub fail_next_write: Option<PathMatch>,
    /// Fail the next fsync/sync_data matching this path.
    pub fail_next_sync: Option<PathMatch>,
    /// Torn write: write only `keep_bytes` of the next write, then return error.
    pub torn_next_write: Option<TornWrite>,
    /// If set, writes are appended to a kill log and panic after N total writes.
    pub crash_after_writes: Option<usize>,
    /// Total writes observed (for crash_after_writes).
    pub writes_seen: usize,
    /// Per-path persisted byte limits (simulates partial fsync / lost tail).
    /// Bytes beyond the limit are discarded on "crash" (reopen through FaultFs).
    pub persisted_len: HashMap<PathBuf, u64>,
}

#[derive(Debug, Clone)]
pub struct PathMatch {
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct TornWrite {
    pub path: Option<PathBuf>,
    pub keep_bytes: usize,
}

#[derive(Debug, Default)]
pub struct FaultState {
    pub plan: FaultPlan,
    pub write_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct FaultController {
    inner: Arc<Mutex<FaultState>>,
}

impl FaultController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_plan(plan: FaultPlan) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FaultState {
                plan,
                write_count: 0,
            })),
        }
    }

    pub fn set_plan(&self, plan: FaultPlan) {
        let mut g = self.inner.lock();
        g.plan = plan;
    }

    pub fn reset(&self) {
        *self.inner.lock() = FaultState::default();
    }

    pub fn fail_next_write(&self, path: Option<PathBuf>) {
        self.inner.lock().plan.fail_next_write = Some(PathMatch { path });
    }

    pub fn fail_next_sync(&self, path: Option<PathBuf>) {
        self.inner.lock().plan.fail_next_sync = Some(PathMatch { path });
    }

    pub fn torn_next_write(&self, keep_bytes: usize, path: Option<PathBuf>) {
        self.inner.lock().plan.torn_next_write = Some(TornWrite { path, keep_bytes });
    }

    pub fn crash_after_writes(&self, n: usize) {
        self.inner.lock().plan.crash_after_writes = Some(n);
    }

    pub fn writes_seen(&self) -> usize {
        self.inner.lock().write_count
    }

    fn before_write(&self, path: &Path, buf_len: usize) -> io::Result<WriteDecision> {
        let mut g = self.inner.lock();
        g.write_count += 1;
        let count = g.write_count;
        if let Some(limit) = g.plan.crash_after_writes {
            if count > limit {
                return Err(io::Error::other(format!(
                    "faultfs: simulated crash after {} writes (at write #{})",
                    limit, count
                )));
            }
        }
        if let Some(rule) = g.plan.fail_next_write.clone() {
            if rule.path.as_ref().map(|p| p == path).unwrap_or(true) {
                g.plan.fail_next_write = None;
                return Err(io::Error::other("faultfs: injected write error"));
            }
        }
        if let Some(rule) = g.plan.torn_next_write.clone() {
            if rule.path.as_ref().map(|p| p == path).unwrap_or(true) {
                g.plan.torn_next_write = None;
                let keep = rule.keep_bytes.min(buf_len);
                return Ok(WriteDecision::Torn { keep });
            }
        }
        Ok(WriteDecision::Allow)
    }

    fn before_sync(&self, path: &Path) -> io::Result<()> {
        let mut g = self.inner.lock();
        if let Some(rule) = g.plan.fail_next_sync.clone() {
            if rule.path.as_ref().map(|p| p == path).unwrap_or(true) {
                g.plan.fail_next_sync = None;
                return Err(io::Error::other("faultfs: injected sync error"));
            }
        }
        Ok(())
    }

    pub fn note_persisted_len(&self, path: PathBuf, len: u64) {
        let mut g = self.inner.lock();
        let entry = g.plan.persisted_len.entry(path).or_insert(0);
        if len > *entry {
            *entry = len;
        }
    }

    pub fn persisted_len(&self, path: &Path) -> Option<u64> {
        self.inner.lock().plan.persisted_len.get(path).copied()
    }
}

enum WriteDecision {
    Allow,
    Torn { keep: usize },
}

/// A file handle that consults a [`FaultController`].
pub struct FaultFile {
    path: PathBuf,
    file: File,
    faults: FaultController,
}

impl FaultFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn sync_all(&self) -> io::Result<()> {
        self.faults.before_sync(&self.path)?;
        self.file.sync_all()?;
        let len = self.file.metadata()?.len();
        self.faults.note_persisted_len(self.path.clone(), len);
        Ok(())
    }

    pub fn sync_data(&self) -> io::Result<()> {
        self.faults.before_sync(&self.path)?;
        self.file.sync_data()?;
        let len = self.file.metadata()?.len();
        self.faults.note_persisted_len(self.path.clone(), len);
        Ok(())
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        self.file.set_len(size)
    }

    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.file.metadata()
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            path: self.path.clone(),
            file: self.file.try_clone()?,
            faults: self.faults.clone(),
        })
    }
}

impl Read for FaultFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Write for FaultFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.faults.before_write(&self.path, buf.len())? {
            WriteDecision::Allow => self.file.write(buf),
            WriteDecision::Torn { keep } => {
                if keep > 0 {
                    self.file.write_all(&buf[..keep])?;
                    self.file.sync_data()?; // force partial bytes to disk to simulate torn sector/page
                }
                Err(io::Error::other(format!(
                    "faultfs: torn write after {} of {} bytes",
                    keep,
                    buf.len()
                )))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for FaultFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

/// Filesystem wrapper that opens files with fault injection attached.
#[derive(Clone, Debug, Default)]
pub struct FaultFs {
    faults: FaultController,
}

impl FaultFs {
    pub fn new(faults: FaultController) -> Self {
        Self { faults }
    }

    pub fn faults(&self) -> &FaultController {
        &self.faults
    }

    pub fn open(&self, path: impl AsRef<Path>) -> io::Result<FaultFile> {
        let path = path.as_ref().to_path_buf();
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        Ok(FaultFile {
            path,
            file,
            faults: self.faults.clone(),
        })
    }

    pub fn create(&self, path: impl AsRef<Path>) -> io::Result<FaultFile> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(FaultFile {
            path,
            file,
            faults: self.faults.clone(),
        })
    }

    pub fn open_or_create(&self, path: impl AsRef<Path>) -> io::Result<FaultFile> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        Ok(FaultFile {
            path,
            file,
            faults: self.faults.clone(),
        })
    }

    pub fn exists(&self, path: impl AsRef<Path>) -> bool {
        path.as_ref().exists()
    }

    pub fn remove_file(&self, path: impl AsRef<Path>) -> io::Result<()> {
        fs::remove_file(path)
    }

    /// Simulate crash recovery by truncating files to their last persisted length
    /// when the controller has a recorded persisted length.
    pub fn apply_crash_truncation(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref().to_path_buf();
        if let Some(len) = self.faults.persisted_len(&path) {
            let file = OpenOptions::new().write(true).open(&path)?;
            file.set_len(len)?;
            file.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn torn_write_leaves_partial_bytes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let faults = FaultController::new();
        let fs = FaultFs::new(faults.clone());
        let mut f = fs.create(&path).unwrap();
        f.write_all(&[1, 2, 3, 4]).unwrap();
        f.sync_all().unwrap();

        faults.torn_next_write(2, Some(path.clone()));
        let err = f.write_all(&[9, 9, 9, 9]).unwrap_err();
        assert!(err.to_string().contains("torn"));

        let mut reopened = fs.open(&path).unwrap();
        let mut buf = Vec::new();
        reopened.read_to_end(&mut buf).unwrap();
        // original 4 bytes + 2 torn bytes
        assert_eq!(buf, vec![1, 2, 3, 4, 9, 9]);
    }

    #[test]
    fn injected_sync_error() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("data.bin");
        let faults = FaultController::new();
        let fs = FaultFs::new(faults.clone());
        let mut f = fs.create(&path).unwrap();
        f.write_all(&[1]).unwrap();
        faults.fail_next_sync(Some(path.clone()));
        let err = f.sync_all().unwrap_err();
        assert!(err.to_string().contains("injected sync"));
    }
}

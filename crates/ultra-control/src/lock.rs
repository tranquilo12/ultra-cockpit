//! One-writer lock for the ledger: an exclusive advisory `flock(2)` on `<db_parent>/daemon.lock`.
//!
//! The kernel releases the lock when the process ends, also after a crash. The lock file stays on
//! disk. Do not unlink it: a second process could then lock a new inode while the first process
//! still holds the old one.
//!
//! Use only `std`, `libc` and `thiserror` here. `ultra-cli` compiles this file with `#[path]`,
//! because it does not depend on `ultra-control`.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LOCK_FILE_NAME: &str = "daemon.lock";
/// `launchctl kickstart -k` can start the new daemon before the old one exits.
const RETRY_STEP: Duration = Duration::from_millis(50);
const RETRY_LIMIT: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("cannot lock {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("the ledger is in use: another process holds {}", path.display())]
    Held { path: PathBuf },
}

/// Exclusive right to write the ledger. Dropping the value releases it.
#[derive(Debug)]
pub struct LedgerLock {
    file: File,
}

impl LedgerLock {
    /// Lock the ledger at `db_path`. Waits at most 3 s for the current holder.
    pub fn acquire_for_db(db_path: &Path) -> Result<Self, LockError> {
        Self::acquire_for_db_with_timeout(db_path, RETRY_LIMIT, RETRY_STEP)
    }

    /// As [`Self::acquire_for_db`], with an explicit wait. A zero `timeout` tries one time.
    pub fn acquire_for_db_with_timeout(
        db_path: &Path,
        timeout: Duration,
        step: Duration,
    ) -> Result<Self, LockError> {
        let parent = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent.join(LOCK_FILE_NAME);
        let io_error = |source| LockError::Io {
            path: path.clone(),
            source,
        };

        std::fs::create_dir_all(parent).map_err(io_error)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(io_error)?;

        let started = Instant::now();
        loop {
            // SAFETY: `file` owns an open descriptor for the duration of the call, and `flock`
            // does not access memory of this process.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self { file });
            }
            let error = io::Error::last_os_error();
            if !matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) {
                return Err(io_error(error));
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(LockError::Held { path });
            }
            std::thread::sleep(step.min(remaining));
        }
    }
}

impl Drop for LedgerLock {
    fn drop(&mut self) {
        // Unlock before the close. A child process between `fork` and `exec` shares this open
        // file, and a close alone would keep the lock until that child runs `exec`.
        // SAFETY: `self.file` is still open here, and `flock` does not access memory.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

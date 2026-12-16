//! Offline tests for the ledger writer lock and the daemon's `SIGTERM` exit code.
//! Each daemon gets a private temporary `HOME`, ledger, socket and status file. HTTP listeners
//! and telemetry collectors are off.

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ultra_control::lock::{LedgerLock, LockError};
use ultra_store::{LedgerWriter, OpenMode};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const PROCESS_LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);

/// Short directory name: a macOS socket path has a limit of 104 bytes.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TestResult<Self> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = std::env::temp_dir().join(format!("uc-{}", &id[..8]));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A spawned `ultra-daemon` that cannot outlive its test.
struct Daemon(Child);

impl Daemon {
    fn spawn(dir: &TempDir) -> TestResult<Self> {
        let log = std::fs::File::create(dir.join("daemon.log"))?;
        let child = Command::new(env!("CARGO_BIN_EXE_ultra-daemon"))
            .env_clear()
            .env("HOME", &dir.0)
            .env("PATH", "/usr/bin:/bin")
            .env("ULTRA_DB_PATH", dir.join("cockpit.db"))
            .env("ULTRA_SOCKET_PATH", dir.join("d.sock"))
            .env("ULTRA_SHM_PATH", dir.join("status.shm"))
            .env("ULTRA_BIND_HTTP", "0")
            .env("ULTRA_DISABLE_COLLECTORS", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        Ok(Self(child))
    }

    fn wait_for_socket(&mut self, socket: &Path) -> TestResult {
        let started = Instant::now();
        while UnixStream::connect(socket).is_err() {
            if let Some(status) = self.0.try_wait()? {
                return Err(format!("daemon exited before it listened: {status}").into());
            }
            if started.elapsed() > PROCESS_LIMIT {
                return Err("daemon socket did not appear".into());
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    fn terminate(&self) -> TestResult {
        let pid = libc::pid_t::try_from(self.0.id())?;
        // SAFETY: `kill` takes plain integers. `pid` is our child, which we did not reap yet,
        // so the operating system cannot give this PID to another process.
        if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    fn wait_for_exit(&mut self) -> TestResult<ExitStatus> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            if started.elapsed() > PROCESS_LIMIT {
                return Err("daemon did not exit".into());
            }
            std::thread::sleep(POLL);
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn try_lock_once(db: &Path) -> Result<LedgerLock, LockError> {
    LedgerLock::acquire_for_db_with_timeout(db, Duration::ZERO, POLL)
}

/// Create the schema, close the writer, then insert one `ACTIVE` lease. Release 1 refuses lease
/// changes through `LedgerWriter` on a file ledger, so the row goes in with the system client.
/// The schema constraints and triggers still check it.
fn seed_active_lease(db: &Path) -> TestResult {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    drop(LedgerWriter::open_file(db, OpenMode::CreateOrOpen, now)?);
    let insert = format!(
        "PRAGMA foreign_keys = ON;
         INSERT INTO leases (lease_id, idempotency_key, owner_id, lane, accelerator, state,
             rate_max_mcu_h, ttl_s, tail_s, reserved_mcu, created_wall_s, job_label,
             hardware_key, quarantined)
         VALUES ('test-lease', 'test-lease', 'TPSExperiments', 'GPU', 'G4', 'ACTIVE',
             12880, 2100, 960, (12880 * (2100 + 960) + 3599) / 3600, {now}, 'test job',
             'VARIANT_GPU/G4/SHAPE_STANDARD', 1);"
    );
    let output = Command::new("/usr/bin/sqlite3")
        .args(["-batch", "-bail", "-init", "/dev/null"])
        .arg(db)
        .arg(insert)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(())
}

#[test]
fn concurrent_ledger_lock_rejects_second_writer() -> TestResult {
    let dir = TempDir::new()?;
    let db = dir.join("cockpit.db");
    let lock_file = dir.join("daemon.lock");

    let first = LedgerLock::acquire_for_db(&db)?;
    assert_eq!(
        std::fs::metadata(&lock_file)?.permissions().mode() & 0o777,
        0o600
    );
    drop(LedgerWriter::open_file(&db, OpenMode::CreateOrOpen, 1)?);
    let ledger_before = std::fs::read(&db)?;

    let second = LedgerLock::acquire_for_db_with_timeout(&db, Duration::from_millis(100), POLL);
    assert!(matches!(second, Err(LockError::Held { .. })), "{second:?}");
    assert_eq!(std::fs::read(&db)?, ledger_before);

    drop(first);
    let _third = try_lock_once(&db)?;
    assert!(lock_file.exists(), "the lock file must never be unlinked");
    Ok(())
}

#[test]
fn daemon_leaves_ledger_shm_and_socket_alone_while_locked() -> TestResult {
    let dir = TempDir::new()?;
    let db = dir.join("cockpit.db");
    // Stands for the live socket of the process that holds the lock.
    std::fs::write(dir.join("d.sock"), b"owned by the holder")?;
    let _held = LedgerLock::acquire_for_db(&db)?;

    let status = Daemon::spawn(&dir)?.wait_for_exit()?;

    assert!(!status.success(), "{status}");
    assert_eq!(std::fs::read(dir.join("d.sock"))?, b"owned by the holder");
    assert!(!db.exists());
    assert!(!dir.join("status.shm").exists());
    Ok(())
}

#[test]
fn sigterm_exits_cleanly_when_idle_and_nonzero_when_active_lease_exists() -> TestResult {
    for (with_lease, expected_code) in [(false, 0), (true, 1)] {
        let dir = TempDir::new()?;
        let db = dir.join("cockpit.db");
        let socket = dir.join("d.sock");
        if with_lease {
            seed_active_lease(&db)?;
        }

        let mut daemon = Daemon::spawn(&dir)?;
        daemon.wait_for_socket(&socket)?;
        daemon.terminate()?;
        let status = daemon.wait_for_exit()?;

        let log = std::fs::read_to_string(dir.join("daemon.log"))?;
        assert_eq!(
            status.code(),
            Some(expected_code),
            "with_lease={with_lease}, status={status}\n{log}"
        );
        assert!(!socket.exists(), "the IPC task must finish before exit");
        let _relocked = try_lock_once(&db)?;
    }
    Ok(())
}

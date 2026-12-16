//! Zero-syscall 4 KiB `mmap` seqlock status header (`status.shm`, mode `0600`).
//!
//! Enables ~15–25 ns reads of scalar cockpit admission, fleet allowance, and up to four
//! per-account CU status slots from any local process without socket round-trips or SQLite queries.

use std::ffi::CString;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{AdmissionBannerState, CockpitSnapshot, SocketEvidenceState};

pub const SHM_MAGIC: u64 = 0x554C_5452_4153_4831; // "ULTRASH1"
pub const SHM_VERSION: u32 = 3;
pub const SHM_PAGE_BYTES: usize = 4096;
pub const SHM_MAX_ACCOUNTS: usize = 4;

pub const ACCOUNT_FLAG_ENABLED: u8 = 1 << 0;
pub const ACCOUNT_FLAG_DUPLICATE: u8 = 1 << 1;

#[repr(C)]
pub struct AccountShmSlot {
    pub colab_available_mcu: AtomicI64,
    pub live_rate_mcu_h: AtomicI64,
    pub observed_wall_s: AtomicI64,
    pub short_code: [AtomicU8; 4],
    pub balance_recorded: AtomicU8,
    pub stale: AtomicU8,
    pub active_assignments: AtomicU8,
    pub flags: AtomicU8,
}

const _: () = assert!(std::mem::size_of::<AccountShmSlot>() == 32);

#[repr(C, align(64))]
pub struct StatusShmPage {
    pub magic: AtomicU64,
    pub version: AtomicU32,
    pub daemon_pid: AtomicU32,
    pub seqlock: AtomicU64,
    /// Non-zero and new for each daemon instance. A change means that the daemon restarted.
    pub daemon_instance_id: AtomicU64,
    pub snapshot_seq: AtomicU64,
    pub captured_wall_s: AtomicI64,
    pub ledger_age_s: AtomicU64,
    pub combined_rate_mcu_h: AtomicI64,
    pub max_combined_rate_mcu_h: AtomicI64,
    pub colab_available_mcu: AtomicI64,
    pub colab_floor_mcu: AtomicI64,
    pub gcp_spent_uusd: AtomicI64,
    pub gcp_hourly_uusd: AtomicI64,
    pub admission_state: AtomicU8,
    pub reconciliation_pending: AtomicU8,
    pub colab_balance_recorded: AtomicU8,
    pub colab_socket_evidence: AtomicU8,
    pub active_lease_count: AtomicU8,
    pub outbox_pending_count: AtomicU8,
    pub account_count: AtomicU8,
    /// `1` if `ledger_age_s` is a real age. `0` if it is unknown, for example with an empty history.
    pub ledger_age_known: AtomicU8,
    pub accounts: [AccountShmSlot; SHM_MAX_ACCOUNTS],
    _reserved: [u8; SHM_PAGE_BYTES - 240],
}

// Keep this list equal to the `_Static_assert` list in `CUltraShm/ultra_shm.c`.
const _: () = assert!(std::mem::size_of::<StatusShmPage>() == SHM_PAGE_BYTES);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, seqlock) == 16);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, daemon_instance_id) == 24);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, gcp_hourly_uusd) == 96);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, admission_state) == 104);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, outbox_pending_count) == 109);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, account_count) == 110);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, ledger_age_known) == 111);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, accounts) == 112);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountShmCopy {
    pub colab_available_mcu: i64,
    pub live_rate_mcu_h: i64,
    pub observed_wall_s: i64,
    pub short_code: [u8; 4],
    pub balance_recorded: bool,
    pub stale: bool,
    pub active_assignments: u8,
    pub enabled: bool,
    pub duplicate_subject: bool,
}

impl AccountShmCopy {
    pub fn short_code_str(&self) -> String {
        let end = self
            .short_code
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.short_code.len());
        String::from_utf8_lossy(&self.short_code[..end]).into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusShmCopy {
    pub daemon_pid: u32,
    pub daemon_instance_id: u64,
    pub snapshot_seq: u64,
    pub captured_wall_s: i64,
    pub ledger_age_s: u64,
    pub combined_rate_mcu_h: i64,
    pub max_combined_rate_mcu_h: i64,
    pub colab_available_mcu: i64,
    pub colab_floor_mcu: i64,
    pub gcp_spent_uusd: i64,
    pub gcp_hourly_uusd: i64,
    pub admission_state: AdmissionBannerState,
    pub reconciliation_pending: bool,
    pub colab_balance_recorded: bool,
    pub colab_socket_evidence: SocketEvidenceState,
    pub active_lease_count: u8,
    pub outbox_pending_count: u8,
    pub account_count: u8,
    pub ledger_age_known: bool,
    pub accounts: [AccountShmCopy; SHM_MAX_ACCOUNTS],
}

fn encode_admission(s: AdmissionBannerState) -> u8 {
    match s {
        AdmissionBannerState::Allow => 0,
        AdmissionBannerState::Hold => 1,
        AdmissionBannerState::Blocked => 2,
    }
}

fn decode_admission(v: u8) -> AdmissionBannerState {
    match v {
        0 => AdmissionBannerState::Allow,
        1 => AdmissionBannerState::Hold,
        _ => AdmissionBannerState::Blocked,
    }
}

fn encode_socket(s: SocketEvidenceState) -> u8 {
    match s {
        SocketEvidenceState::Pass => 0,
        SocketEvidenceState::Stale => 1,
        SocketEvidenceState::Violation => 2,
        SocketEvidenceState::Unknown => 3,
    }
}

fn decode_socket(v: u8) -> SocketEvidenceState {
    match v {
        0 => SocketEvidenceState::Pass,
        1 => SocketEvidenceState::Stale,
        2 => SocketEvidenceState::Violation,
        _ => SocketEvidenceState::Unknown,
    }
}

fn encode_short_code(code: &str) -> [u8; 4] {
    let mut out = [0u8; 4];
    for (dst, src) in out.iter_mut().zip(code.bytes()) {
        *dst = src;
    }
    out
}

fn clear_slot(slot: &AccountShmSlot) {
    slot.colab_available_mcu.store(0, Ordering::Relaxed);
    slot.live_rate_mcu_h.store(0, Ordering::Relaxed);
    slot.observed_wall_s.store(0, Ordering::Relaxed);
    for dst in &slot.short_code {
        dst.store(0, Ordering::Relaxed);
    }
    slot.balance_recorded.store(0, Ordering::Relaxed);
    slot.stale.store(1, Ordering::Relaxed);
    slot.active_assignments.store(0, Ordering::Relaxed);
    slot.flags.store(0, Ordering::Relaxed);
}

/// Non-zero identifier for one daemon instance: `/dev/urandom`, else a clock, pid and counter mix.
fn new_daemon_instance_id() -> u64 {
    urandom_u64()
        .filter(|&id| id != 0)
        .unwrap_or_else(fallback_instance_id)
}

fn urandom_u64() -> Option<u64> {
    let mut bytes = [0u8; 8];
    std::fs::File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn fallback_instance_id() -> u64 {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let call = CALLS.fetch_add(1, Ordering::Relaxed);
    let mut x = nanos
        ^ (u64::from(std::process::id()) << 32)
        ^ call.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    // splitmix64 finalizer: spreads the few changing input bits over the whole word.
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)).max(1)
}

pub struct StatusShmWriter {
    ptr: NonNull<StatusShmPage>,
    daemon_instance_id: u64,
}

// SAFETY: `StatusShmWriter` owns the mmap region exclusively on the writer side and updates
// fields only via atomics fenced by the even/odd seqlock.
unsafe impl Send for StatusShmWriter {}
unsafe impl Sync for StatusShmWriter {}

impl StatusShmWriter {
    /// Open the page for one daemon instance, with a new random `daemon_instance_id`.
    pub fn open_or_create(path: &Path) -> std::io::Result<Self> {
        Self::open_or_create_with_instance(path, new_daemon_instance_id())
    }

    /// Open the page with a caller-supplied instance identifier.
    ///
    /// `0` means "no instance". It is rejected with `InvalidInput`, and no file is touched.
    pub fn open_or_create_with_instance(path: &Path, instance_id: u64) -> std::io::Result<Self> {
        if instance_id == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "daemon_instance_id must not be 0",
            ));
        }
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        // SAFETY: `c_path` is valid NUL-terminated; mode is strictly `0o600`.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr(),
                libc::O_RDWR | libc::O_CREAT,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: Enforce `0o600` even if `umask` or an existing file had looser bits.
        unsafe {
            libc::fchmod(fd, 0o600);
        }
        // SAFETY: `fd` is a valid open descriptor; ensure exact 4 KiB page backing.
        let trunc_rc = unsafe { libc::ftruncate(fd, SHM_PAGE_BYTES as libc::off_t) };
        if trunc_rc != 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(err);
        }
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SHM_PAGE_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        unsafe { libc::close(fd) };
        if mapped == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let Some(ptr) = NonNull::new(mapped.cast::<StatusShmPage>()) else {
            return Err(std::io::Error::other("mmap returned null"));
        };
        let writer = Self {
            ptr,
            daemon_instance_id: instance_id,
        };
        writer.reset_page();
        Ok(writer)
    }

    pub fn daemon_instance_id(&self) -> u64 {
        self.daemon_instance_id
    }

    fn page(&self) -> &StatusShmPage {
        // SAFETY: `ptr` points to a valid 4 KiB aligned `MAP_SHARED` page for the lifetime of `self`.
        unsafe { self.ptr.as_ref() }
    }

    /// Mark the seqlock odd. This also recovers from an odd value left by a dead writer.
    fn begin_write(&self) -> u64 {
        let p = self.page();
        let prev = p.seqlock.load(Ordering::Relaxed);
        let odd = if (prev & 1) == 0 {
            prev.wrapping_add(1)
        } else {
            prev.wrapping_add(2)
        };
        p.seqlock.store(odd, Ordering::Release);
        fence(Ordering::Release);
        odd
    }

    fn end_write(&self, odd: u64) {
        fence(Ordering::Release);
        self.page()
            .seqlock
            .store(odd.wrapping_add(1), Ordering::Release);
    }

    fn store_identity(&self) {
        let p = self.page();
        p.magic.store(SHM_MAGIC, Ordering::Relaxed);
        p.version.store(SHM_VERSION, Ordering::Relaxed);
        p.daemon_pid.store(std::process::id(), Ordering::Relaxed);
        p.daemon_instance_id
            .store(self.daemon_instance_id, Ordering::Relaxed);
    }

    /// Replace the page of an earlier daemon (of any layout version) with fail-closed values.
    ///
    /// Until the first publish, readers see `Blocked`, an unknown ledger age and
    /// `captured_wall_s == 0`, so the page is not live. A zero page alone would decode as `Allow`.
    fn reset_page(&self) {
        let p = self.page();
        let odd = self.begin_write();
        self.store_identity();
        for field in [&p.snapshot_seq, &p.ledger_age_s] {
            field.store(0, Ordering::Relaxed);
        }
        for field in [
            &p.captured_wall_s,
            &p.combined_rate_mcu_h,
            &p.max_combined_rate_mcu_h,
            &p.colab_available_mcu,
            &p.colab_floor_mcu,
            &p.gcp_spent_uusd,
            &p.gcp_hourly_uusd,
        ] {
            field.store(0, Ordering::Relaxed);
        }
        for field in [
            &p.reconciliation_pending,
            &p.colab_balance_recorded,
            &p.active_lease_count,
            &p.outbox_pending_count,
            &p.account_count,
            &p.ledger_age_known,
        ] {
            field.store(0, Ordering::Relaxed);
        }
        p.admission_state.store(
            encode_admission(AdmissionBannerState::Blocked),
            Ordering::Relaxed,
        );
        p.colab_socket_evidence.store(
            encode_socket(SocketEvidenceState::Unknown),
            Ordering::Relaxed,
        );
        p.accounts.iter().for_each(clear_slot);
        self.end_write(odd);
    }

    /// Publish a snapshot. The ledger age is known only if the snapshot has a reading for it.
    pub fn publish(&self, snap: &CockpitSnapshot) {
        self.publish_with_age_known(snap, snap.known_ledger_age_s().is_some());
    }

    /// Publish a snapshot with an explicit statement about `ledger_age_s`.
    ///
    /// With `ledger_age_known == false` the page stores an age of `0`.
    pub fn publish_with_age_known(&self, snap: &CockpitSnapshot, ledger_age_known: bool) {
        let p = self.page();
        let odd = self.begin_write();

        self.store_identity();
        p.snapshot_seq.store(snap.snapshot_seq, Ordering::Relaxed);
        p.captured_wall_s
            .store(snap.captured_wall_s, Ordering::Relaxed);
        p.ledger_age_s.store(
            if ledger_age_known { snap.ledger_age_s } else { 0 },
            Ordering::Relaxed,
        );
        p.ledger_age_known
            .store(u8::from(ledger_age_known), Ordering::Relaxed);
        p.combined_rate_mcu_h
            .store(snap.combined_rate_mcu_h.0, Ordering::Relaxed);
        p.max_combined_rate_mcu_h
            .store(snap.max_combined_rate_mcu_h.0, Ordering::Relaxed);
        p.colab_available_mcu
            .store(snap.allowances.colab_available_mcu.0, Ordering::Relaxed);
        p.colab_floor_mcu
            .store(snap.allowances.colab_floor_mcu.0, Ordering::Relaxed);
        p.gcp_spent_uusd
            .store(snap.allowances.gcp_spent_uusd.0, Ordering::Relaxed);
        p.gcp_hourly_uusd
            .store(snap.allowances.gcp_hourly_uusd.0, Ordering::Relaxed);
        p.admission_state
            .store(encode_admission(snap.admission_state), Ordering::Relaxed);
        p.reconciliation_pending.store(
            u8::from(snap.reconciliation_pending),
            Ordering::Relaxed,
        );
        p.colab_balance_recorded.store(
            u8::from(snap.allowances.colab_balance_recorded),
            Ordering::Relaxed,
        );
        p.colab_socket_evidence.store(
            encode_socket(snap.colab_socket_evidence),
            Ordering::Relaxed,
        );
        p.active_lease_count.store(
            snap.active_leases.len().min(u8::MAX as usize) as u8,
            Ordering::Relaxed,
        );
        p.outbox_pending_count.store(
            snap.outbox_pending.len().min(u8::MAX as usize) as u8,
            Ordering::Relaxed,
        );

        let count = snap.accounts.len().min(SHM_MAX_ACCOUNTS);
        p.account_count.store(count as u8, Ordering::Relaxed);
        for (idx, slot) in p.accounts.iter().enumerate() {
            if let Some(acct) = snap.accounts.get(idx) {
                let current_reading = acct.current_reading();
                let stale = acct.monitor.as_ref().is_none_or(|m| m.stale);
                let live_rate = current_reading.map_or(0, |r| r.rate_mcu_h.0);
                let observed_wall = acct.newest_observation_wall_s().unwrap_or(0);
                let assignments = current_reading
                    .map_or(0, |r| r.active_assignments.min(u32::from(u8::MAX)) as u8);
                let code = encode_short_code(&acct.profile.short_code);
                let mut flags = 0u8;
                if acct.profile.enabled {
                    flags |= ACCOUNT_FLAG_ENABLED;
                }
                if acct.duplicate_of_profile_id.is_some() {
                    flags |= ACCOUNT_FLAG_DUPLICATE;
                }
                slot.colab_available_mcu
                    .store(acct.colab_available_mcu.0, Ordering::Relaxed);
                slot.live_rate_mcu_h.store(live_rate, Ordering::Relaxed);
                slot.observed_wall_s.store(observed_wall, Ordering::Relaxed);
                for (dst, byte) in slot.short_code.iter().zip(code) {
                    dst.store(byte, Ordering::Relaxed);
                }
                slot.balance_recorded
                    .store(u8::from(acct.colab_balance_recorded), Ordering::Relaxed);
                slot.stale.store(u8::from(stale), Ordering::Relaxed);
                slot.active_assignments
                    .store(assignments, Ordering::Relaxed);
                slot.flags.store(flags, Ordering::Relaxed);
            } else {
                clear_slot(slot);
            }
        }

        self.end_write(odd);
    }
}

impl Drop for StatusShmWriter {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was mapped with length `SHM_PAGE_BYTES`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), SHM_PAGE_BYTES);
        }
    }
}

pub struct StatusShmReader {
    ptr: NonNull<StatusShmPage>,
}

// SAFETY: `StatusShmReader` maps `PROT_READ, MAP_SHARED` and reads only via atomics.
unsafe impl Send for StatusShmReader {}
unsafe impl Sync for StatusShmReader {}

impl StatusShmReader {
    pub fn open_ro(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        if meta.len() < SHM_PAGE_BYTES as u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "status.shm smaller than 4096 bytes",
            ));
        }
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        // SAFETY: `c_path` is NUL-terminated and opened strictly `O_RDONLY`.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SHM_PAGE_BYTES,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        unsafe { libc::close(fd) };
        if mapped == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        let Some(ptr) = NonNull::new(mapped.cast::<StatusShmPage>()) else {
            return Err(std::io::Error::other("mmap returned null"));
        };
        Ok(Self { ptr })
    }

    #[inline(always)]
    fn page(&self) -> &StatusShmPage {
        // SAFETY: `ptr` points to a valid 4 KiB read-only shared page for `self`.
        unsafe { self.ptr.as_ref() }
    }

    /// Lock-free, zero-syscall consistent seqlock read (~15 ns).
    #[inline]
    pub fn read_consistent(&self) -> Option<StatusShmCopy> {
        let p = self.page();
        for _ in 0..16 {
            let s1 = p.seqlock.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }
            if p.magic.load(Ordering::Relaxed) != SHM_MAGIC
                || p.version.load(Ordering::Relaxed) != SHM_VERSION
            {
                return None;
            }
            let mut accounts = [AccountShmCopy::default(); SHM_MAX_ACCOUNTS];
            let account_count = p
                .account_count
                .load(Ordering::Relaxed)
                .min(SHM_MAX_ACCOUNTS as u8);
            for (dst, src) in accounts.iter_mut().zip(p.accounts.iter()) {
                let mut code = [0u8; 4];
                for i in 0..4 {
                    code[i] = src.short_code[i].load(Ordering::Relaxed);
                }
                let flags = src.flags.load(Ordering::Relaxed);
                *dst = AccountShmCopy {
                    colab_available_mcu: src.colab_available_mcu.load(Ordering::Relaxed),
                    live_rate_mcu_h: src.live_rate_mcu_h.load(Ordering::Relaxed),
                    observed_wall_s: src.observed_wall_s.load(Ordering::Relaxed),
                    short_code: code,
                    balance_recorded: src.balance_recorded.load(Ordering::Relaxed) != 0,
                    stale: src.stale.load(Ordering::Relaxed) != 0,
                    active_assignments: src.active_assignments.load(Ordering::Relaxed),
                    enabled: (flags & ACCOUNT_FLAG_ENABLED) != 0,
                    duplicate_subject: (flags & ACCOUNT_FLAG_DUPLICATE) != 0,
                };
            }
            let copy = StatusShmCopy {
                daemon_pid: p.daemon_pid.load(Ordering::Relaxed),
                daemon_instance_id: p.daemon_instance_id.load(Ordering::Relaxed),
                snapshot_seq: p.snapshot_seq.load(Ordering::Relaxed),
                captured_wall_s: p.captured_wall_s.load(Ordering::Relaxed),
                ledger_age_s: p.ledger_age_s.load(Ordering::Relaxed),
                combined_rate_mcu_h: p.combined_rate_mcu_h.load(Ordering::Relaxed),
                max_combined_rate_mcu_h: p.max_combined_rate_mcu_h.load(Ordering::Relaxed),
                colab_available_mcu: p.colab_available_mcu.load(Ordering::Relaxed),
                colab_floor_mcu: p.colab_floor_mcu.load(Ordering::Relaxed),
                gcp_spent_uusd: p.gcp_spent_uusd.load(Ordering::Relaxed),
                gcp_hourly_uusd: p.gcp_hourly_uusd.load(Ordering::Relaxed),
                admission_state: decode_admission(p.admission_state.load(Ordering::Relaxed)),
                reconciliation_pending: p.reconciliation_pending.load(Ordering::Relaxed) != 0,
                colab_balance_recorded: p.colab_balance_recorded.load(Ordering::Relaxed) != 0,
                colab_socket_evidence: decode_socket(
                    p.colab_socket_evidence.load(Ordering::Relaxed),
                ),
                active_lease_count: p.active_lease_count.load(Ordering::Relaxed),
                outbox_pending_count: p.outbox_pending_count.load(Ordering::Relaxed),
                account_count,
                ledger_age_known: p.ledger_age_known.load(Ordering::Relaxed) != 0,
                accounts,
            };
            fence(Ordering::Acquire);
            let s2 = p.seqlock.load(Ordering::Relaxed);
            if s1 == s2 {
                return Some(copy);
            }
            std::hint::spin_loop();
        }
        None
    }
}

impl Drop for StatusShmReader {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was mapped with length `SHM_PAGE_BYTES`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast::<libc::c_void>(), SHM_PAGE_BYTES);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AccountProfileView, AccountReading, AccountSnapshotView, AllowanceSummaryView, ColabAuth,
        ColabMonitor, DoctorReport, PROTOCOL_VERSION, SettlementStatusView,
    };
    use std::path::PathBuf;
    use ultra_domain::{FlowCredits, MicroUsd, MilliCu};

    /// One directory for each test, because the tests run in parallel threads of one process.
    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ultra-shm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn with_history(snap: &mut CockpitSnapshot, account: usize) {
        snap.accounts[account].monitor = Some(Box::new(ColabMonitor {
            history: vec![AccountReading {
                observed_wall_s: 1_797_000_095,
                balance_mcu: MilliCu(1_400_000),
                rate_mcu_h: MilliCu::ZERO,
                active_assignments: 0,
            }],
            ..ColabMonitor::default()
        }));
    }

    fn sample_snapshot(seq: u64) -> CockpitSnapshot {
        CockpitSnapshot {
            protocol_version: PROTOCOL_VERSION,
            snapshot_seq: seq,
            captured_wall_s: 1_797_000_100,
            ledger_age_s: 5,
            daemon_connected: true,
            reconciliation_pending: false,
            admission_state: AdmissionBannerState::Allow,
            admission_reason: "healthy".into(),
            mac_binding_status: "Loopback only".into(),
            colab_socket_evidence: SocketEvidenceState::Pass,
            colab_socket_detail: "ok".into(),
            active_leases: vec![],
            combined_rate_mcu_h: MilliCu(12_880),
            max_combined_rate_mcu_h: MilliCu(36_000),
            outbox_pending: vec![],
            settlement: SettlementStatusView {
                label: "Clear".into(),
                cooldown_remaining_s: None,
                awaiting_balance_refresh: false,
            },
            allowances: AllowanceSummaryView {
                colab_balance_recorded: true,
                colab_available_mcu: MilliCu(2_400_000),
                colab_active_cap_mcu: MilliCu(1_840_000),
                colab_floor_mcu: MilliCu(80_000),
                colab_day83_unlocked: false,
                oldest_tranche_age_days: 12,
                gcp_spent_uusd: MicroUsd(1_250_000),
                gcp_active_cap_uusd: MicroUsd(72_000_000),
                gcp_hourly_uusd: MicroUsd(0),
                gcp_hourly_stop_uusd: MicroUsd(500_000),
                flow_video_used: FlowCredits(0),
                flow_video_cap: FlowCredits(19_000),
                flow_music_used: FlowCredits(0),
                flow_music_cap: FlowCredits(58_000),
                coding_window_label: "93%".into(),
                jules_deadline_note: None,
            },
            owners: vec![],
            gates: vec![],
            bench_receipts: vec![],
            doctor: DoctorReport {
                checked_wall_s: 1_797_000_100,
                all_passed: true,
                mac_loopback_ok: true,
                checks: vec![],
            },
            recent_events: vec![],
            search_results: vec![],
            search_query: String::new(),
            diagnostics_latency_ms_tenths: 1,
            agy_quota: None,
            gcp_billing: None,
            local_services: vec![],
            colab_api: None,
            accounts: vec![
                AccountSnapshotView {
                    profile: AccountProfileView {
                        profile_id: "per".into(),
                        alias: "Personal".into(),
                        short_code: "PER".into(),
                        display_order: 0,
                        enabled: true,
                        colab_auth: ColabAuth::Oauth,
                        keychain_service: "google-colab-cli".into(),
                        keychain_account: "oauth_token".into(),
                        gcp_project_id: None,
                        bq_billing_table: None,
                        gcloud_config: None,
                        adc_credentials_path: None,
                        verified_subject_id: None,
                    },
                    duplicate_of_profile_id: None,
                    colab_balance_recorded: true,
                    colab_available_mcu: MilliCu(1_400_000),
                    colab_floor_mcu: MilliCu(80_000),
                    combined_rate_mcu_h: MilliCu::ZERO,
                    max_combined_rate_mcu_h: MilliCu(18_000),
                    active_lease_count: 0,
                    reconciliation_pending: false,
                    gcp_spent_uusd: MicroUsd(1_250_000),
                    gcp_active_cap_uusd: MicroUsd(36_000_000),
                    gcp_hourly_uusd: MicroUsd::ZERO,
                    flow_video_cap: FlowCredits(9_500),
                    flow_music_cap: FlowCredits(29_000),
                    g1_passed: false,
                    g11_passed: false,
                    monitor: None,
                    gcp_billing: None,
                    colab_api: None,
                    agy: None,
                },
                AccountSnapshotView {
                    profile: AccountProfileView {
                        profile_id: "lsc".into(),
                        alias: "LSC".into(),
                        short_code: "LSC".into(),
                        display_order: 1,
                        enabled: true,
                        colab_auth: ColabAuth::Oauth,
                        keychain_service: "ultra-cockpit.colab".into(),
                        keychain_account: "lsc".into(),
                        gcp_project_id: None,
                        bq_billing_table: None,
                        gcloud_config: None,
                        adc_credentials_path: None,
                        verified_subject_id: None,
                    },
                    duplicate_of_profile_id: None,
                    colab_balance_recorded: true,
                    colab_available_mcu: MilliCu(1_000_000),
                    colab_floor_mcu: MilliCu(80_000),
                    combined_rate_mcu_h: MilliCu::ZERO,
                    max_combined_rate_mcu_h: MilliCu(18_000),
                    active_lease_count: 0,
                    reconciliation_pending: false,
                    gcp_spent_uusd: MicroUsd::ZERO,
                    gcp_active_cap_uusd: MicroUsd(36_000_000),
                    gcp_hourly_uusd: MicroUsd::ZERO,
                    flow_video_cap: FlowCredits(9_500),
                    flow_music_cap: FlowCredits(29_000),
                    g1_passed: false,
                    g11_passed: false,
                    monitor: None,
                    gcp_billing: None,
                    colab_api: None,
                    agy: None,
                },
            ],
            runtime_leases: vec![],
            stop_timelines: vec![],
            settlements: vec![],
            owner_monthly_usage: vec![],
            hardware_catalog: vec![],
            pending_approvals: vec![],
            stop_worker_alert: None,
        }
    }

    #[test]
    fn mmap_seqlock_roundtrip_is_exact() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("status.shm");
        let writer = StatusShmWriter::open_or_create(&path).unwrap();
        let reader = StatusShmReader::open_ro(&path).unwrap();

        writer.publish(&sample_snapshot(42));
        let got = reader.read_consistent().unwrap();
        assert_eq!(got.snapshot_seq, 42);
        assert_eq!(got.admission_state, AdmissionBannerState::Allow);
        assert_eq!(got.combined_rate_mcu_h, 12_880);
        assert_eq!(got.colab_available_mcu, 2_400_000);
        assert_eq!(got.gcp_spent_uusd, 1_250_000);
        assert!(got.colab_balance_recorded);
        assert_eq!(got.account_count, 2);
        assert_eq!(got.accounts[0].short_code_str(), "PER");
        assert_eq!(got.accounts[0].colab_available_mcu, 1_400_000);
        assert_eq!(got.accounts[1].short_code_str(), "LSC");
        assert_eq!(got.accounts[1].colab_available_mcu, 1_000_000);
        assert_eq!(got.daemon_instance_id, writer.daemon_instance_id());
        assert_ne!(got.daemon_instance_id, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn instance_id_is_new_for_each_writer_and_zero_is_rejected() {
        let dir = temp_dir("instance");
        let path = dir.join("status.shm");
        let err = StatusShmWriter::open_or_create_with_instance(&path, 0)
            .err()
            .unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!path.exists());

        let first = StatusShmWriter::open_or_create(&path)
            .unwrap()
            .daemon_instance_id();
        let second = StatusShmWriter::open_or_create(&path)
            .unwrap()
            .daemon_instance_id();
        assert!(first != 0 && second != 0 && first != second);
        assert_ne!(fallback_instance_id(), fallback_instance_id());

        let explicit = StatusShmWriter::open_or_create_with_instance(&path, u64::MAX).unwrap();
        let reader = StatusShmReader::open_ro(&path).unwrap();
        assert_eq!(reader.read_consistent().unwrap().daemon_instance_id, u64::MAX);
        assert_eq!(explicit.daemon_instance_id(), u64::MAX);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ledger_age_is_known_only_with_a_reading_of_the_primary_account() {
        let dir = temp_dir("age");
        let path = dir.join("status.shm");
        let writer = StatusShmWriter::open_or_create(&path).unwrap();
        let reader = StatusShmReader::open_ro(&path).unwrap();
        let read = || {
            let got = reader.read_consistent().unwrap();
            (got.ledger_age_known, got.ledger_age_s)
        };

        // Seeded accounts and a recorded balance flag, but no history: the age is unknown.
        let mut snap = sample_snapshot(1);
        writer.publish(&snap);
        assert_eq!(read(), (false, 0));

        // History of a non-primary account does not give the age of the primary account.
        with_history(&mut snap, 1);
        writer.publish(&snap);
        assert_eq!(read(), (false, 0));

        with_history(&mut snap, 0);
        writer.publish(&snap);
        assert_eq!(read(), (true, 5));

        writer.publish_with_age_known(&snap, false);
        assert_eq!(read(), (false, 0));
        writer.publish_with_age_known(&sample_snapshot(2), true);
        assert_eq!(read(), (true, 5));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_replaces_an_old_or_torn_page_with_fail_closed_values() {
        let dir = temp_dir("reopen");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("status.shm");
        // All ones: an odd seqlock and arbitrary bytes at every offset, as an old layout can leave.
        std::fs::write(&path, [0xFF_u8; SHM_PAGE_BYTES]).unwrap();

        let writer = StatusShmWriter::open_or_create(&path).unwrap();
        let reader = StatusShmReader::open_ro(&path).unwrap();
        let assert_fail_closed = |instance_id: u64| {
            let got = reader.read_consistent().unwrap();
            assert_eq!(got.daemon_instance_id, instance_id);
            assert_eq!(got.admission_state, AdmissionBannerState::Blocked);
            assert_eq!(got.colab_socket_evidence, SocketEvidenceState::Unknown);
            assert_eq!(got.captured_wall_s, 0);
            assert!(!got.ledger_age_known);
            assert!(!got.colab_balance_recorded);
            assert_eq!(got.account_count, 0);
            assert!(got.accounts.iter().all(|a| a.stale && !a.enabled));
        };
        assert_fail_closed(writer.daemon_instance_id());

        // A restarted daemon does not expose the last snapshot of the earlier daemon.
        writer.publish(&sample_snapshot(7));
        drop(writer);
        let restarted = StatusShmWriter::open_or_create(&path).unwrap();
        assert_fail_closed(restarted.daemon_instance_id());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

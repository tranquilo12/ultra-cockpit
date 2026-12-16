//! Zero-syscall 4 KiB `mmap` seqlock status header (`status.shm`, mode `0600`).
//!
//! Enables ~15–25 ns reads of scalar cockpit admission, fleet allowance, and up to four
//! per-account CU status slots from any local process without socket round-trips or SQLite queries.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering, fence};

use crate::{AdmissionBannerState, CockpitSnapshot, SocketEvidenceState};

pub const SHM_MAGIC: u64 = 0x554C_5452_4153_4831; // "ULTRASH1"
pub const SHM_VERSION: u32 = 2;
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
    pub _pad0: u8,
    pub accounts: [AccountShmSlot; SHM_MAX_ACCOUNTS],
    _reserved: [u8; SHM_PAGE_BYTES - 232],
}

const _: () = assert!(std::mem::size_of::<StatusShmPage>() == SHM_PAGE_BYTES);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, account_count) == 102);
const _: () = assert!(std::mem::offset_of!(StatusShmPage, accounts) == 104);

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

pub struct StatusShmWriter {
    ptr: NonNull<StatusShmPage>,
}

// SAFETY: `StatusShmWriter` owns the mmap region exclusively on the writer side and updates
// fields only via atomics fenced by the even/odd seqlock.
unsafe impl Send for StatusShmWriter {}
unsafe impl Sync for StatusShmWriter {}

impl StatusShmWriter {
    pub fn open_or_create(path: &Path) -> std::io::Result<Self> {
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
        let writer = Self { ptr };
        let page = writer.page();
        page.magic.store(SHM_MAGIC, Ordering::Relaxed);
        page.version.store(SHM_VERSION, Ordering::Relaxed);
        page.daemon_pid.store(std::process::id(), Ordering::Relaxed);
        let cur = page.seqlock.load(Ordering::Relaxed);
        if (cur & 1) != 0 {
            page.seqlock.store(cur.wrapping_add(1), Ordering::Release);
        }
        Ok(writer)
    }

    fn page(&self) -> &StatusShmPage {
        // SAFETY: `ptr` points to a valid 4 KiB aligned `MAP_SHARED` page for the lifetime of `self`.
        unsafe { self.ptr.as_ref() }
    }

    pub fn publish(&self, snap: &CockpitSnapshot) {
        let p = self.page();
        let prev = p.seqlock.load(Ordering::Relaxed);
        let odd = if (prev & 1) == 0 {
            prev.wrapping_add(1)
        } else {
            prev.wrapping_add(2)
        };
        p.seqlock.store(odd, Ordering::Release);
        fence(Ordering::Release);

        p.magic.store(SHM_MAGIC, Ordering::Relaxed);
        p.version.store(SHM_VERSION, Ordering::Relaxed);
        p.daemon_pid.store(std::process::id(), Ordering::Relaxed);
        p.snapshot_seq.store(snap.snapshot_seq, Ordering::Relaxed);
        p.captured_wall_s
            .store(snap.captured_wall_s, Ordering::Relaxed);
        p.ledger_age_s.store(snap.ledger_age_s, Ordering::Relaxed);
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
                let current_reading = acct.monitor.as_ref().and_then(|m| {
                    if m.stale || m.storage_error {
                        return None;
                    }
                    let c = m.check.as_ref()?;
                    if c.issue.is_some() {
                        return None;
                    }
                    c.reading.as_ref()
                });
                let stale = acct.monitor.as_ref().is_none_or(|m| m.stale);
                let live_rate = current_reading.map_or(0, |r| r.rate_mcu_h.0);
                let observed_wall = current_reading
                    .map(|r| r.observed_wall_s)
                    .or_else(|| {
                        acct.monitor
                            .as_ref()
                            .and_then(|m| m.history.first().map(|r| r.observed_wall_s))
                    })
                    .unwrap_or(0);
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
        }

        fence(Ordering::Release);
        p.seqlock.store(odd.wrapping_add(1), Ordering::Release);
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
        AccountProfileView, AccountSnapshotView, AllowanceSummaryView, ColabAuth, DoctorReport,
        PROTOCOL_VERSION, SettlementStatusView,
    };
    use ultra_domain::{FlowCredits, MicroUsd, MilliCu};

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
        }
    }

    #[test]
    fn mmap_seqlock_roundtrip_is_exact() {
        let dir = std::env::temp_dir().join(format!("ultra-shm-test-{}", std::process::id()));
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

        let _ = std::fs::remove_dir_all(&dir);
    }
}

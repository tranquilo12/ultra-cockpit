use std::borrow::Cow;
use std::sync::OnceLock;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
#[cfg(not(target_os = "macos"))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Dual-clock sample captured on macOS to distinguish awake time from sleep gaps (P0-4).
///
/// - `uptime_ns`: `CLOCK_UPTIME_RAW` (excludes macOS sleep)
/// - `monotonic_ns`: `CLOCK_MONOTONIC_RAW` (includes macOS sleep)
/// - `boot_uuid`: `kern.bootsessionuuid` (zero-alloc borrowed `&'static str` on live host reads)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSample {
    pub boot_uuid: Cow<'static, str>,
    pub uptime_ns: u64,
    pub monotonic_ns: u64,
    pub wall_s: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SleepDetection {
    FirstSample,
    Normal { sleep_gap_s: u64 },
    SleepGapDetected { sleep_gap_s: u64 },
    RebootDetected,
}

/// Pure deterministic sleep-gap calculator (P0-4):
/// `sleep_gap = max(0, (monotonic_now - monotonic_prev) - (uptime_now - uptime_prev))`
pub fn detect_sleep_gap(
    prev: Option<&ClockSample>,
    now: &ClockSample,
    tolerance_s: u64,
) -> SleepDetection {
    let Some(prev) = prev else {
        return SleepDetection::FirstSample;
    };
    if !prev.boot_uuid.is_empty() && prev.boot_uuid != now.boot_uuid {
        return SleepDetection::RebootDetected;
    }
    if now.monotonic_ns < prev.monotonic_ns || now.uptime_ns < prev.uptime_ns {
        return SleepDetection::RebootDetected;
    }
    let continuous_elapsed_ns = now.monotonic_ns - prev.monotonic_ns;
    let awake_elapsed_ns = now.uptime_ns - prev.uptime_ns;
    let sleep_gap_ns = continuous_elapsed_ns.saturating_sub(awake_elapsed_ns);
    let sleep_gap_s = sleep_gap_ns / 1_000_000_000;
    if sleep_gap_s > tolerance_s {
        SleepDetection::SleepGapDetected { sleep_gap_s }
    } else {
        SleepDetection::Normal { sleep_gap_s }
    }
}

/// Blindness age that raises the alert.
pub const BLIND_ALERT_S: i64 = 60;
/// Blindness age that stops the lease.
pub const BLIND_STOP_S: i64 = 900;

/// True if either clock says that a lease is past its deadline.
///
/// The continuous clock counts sleep and ignores a change of the wall clock. The wall clock still
/// holds after a reboot, which restarts the continuous clock.
pub fn deadline_passed(
    deadline_wall_s: Option<i64>,
    deadline_monotonic_ns: Option<u64>,
    now_wall_s: i64,
    now_monotonic_ns: u64,
) -> bool {
    deadline_wall_s.is_some_and(|deadline| now_wall_s >= deadline)
        || deadline_monotonic_ns.is_some_and(|deadline| now_monotonic_ns >= deadline)
}

/// What the daemon does about a lease whose account it cannot read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlindVerdict {
    Sighted,
    Alert { blind_s: i64 },
    Stop { blind_s: i64 },
}

/// `last_success_wall_s` is the newest verified account reading. `watching_since_wall_s` is the
/// start of the daemon, or its last wake: a stop needs that long without a reading while the
/// daemon could make one, so a wake does not stop a lease before the first new read.
pub fn blind_verdict(
    last_success_wall_s: Option<i64>,
    lease_created_wall_s: i64,
    watching_since_wall_s: i64,
    now_wall_s: i64,
) -> BlindVerdict {
    let since = last_success_wall_s.map_or(lease_created_wall_s, |at| at.max(lease_created_wall_s));
    let blind_s = now_wall_s.saturating_sub(since);
    let watched_s = now_wall_s.saturating_sub(since.max(watching_since_wall_s));
    if watched_s >= BLIND_STOP_S {
        BlindVerdict::Stop { blind_s }
    } else if blind_s >= BLIND_ALERT_S {
        BlindVerdict::Alert { blind_s }
    } else {
        BlindVerdict::Sighted
    }
}

pub trait SystemClockSource: Send + Sync {
    fn sample(&self) -> ClockSample;
}

pub struct HostMacClock;

impl SystemClockSource for HostMacClock {
    fn sample(&self) -> ClockSample {
        read_host_clock()
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_continuous_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
}

#[cfg(target_os = "macos")]
static MACH_TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
#[cfg(target_os = "macos")]
static WALL_SYNC_MONO_NS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "macos")]
static WALL_OFFSET_NS: AtomicI64 = AtomicI64::new(0);

#[cfg(target_os = "macos")]
#[inline]
fn wall_s_fast(mono_ns: u64) -> i64 {
    let last_sync = WALL_SYNC_MONO_NS.load(Ordering::Acquire);
    let offset = WALL_OFFSET_NS.load(Ordering::Relaxed);
    if offset != 0 && mono_ns.saturating_sub(last_sync) < 50_000_000 {
        let approx_ns = (i128::from(mono_ns) + i128::from(offset)).max(0);
        return (approx_ns / 1_000_000_000) as i64;
    }
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    // SAFETY: `tv` is a valid `libc::timeval` pointer; null `tz` is standard.
    let rc = unsafe { libc::gettimeofday(&mut tv, std::ptr::null_mut()) };
    if rc != 0 {
        return 0;
    }
    let wall_ns = i128::from(tv.tv_sec)
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(tv.tv_usec).saturating_mul(1_000));
    let new_offset = (wall_ns - i128::from(mono_ns)) as i64;
    WALL_OFFSET_NS.store(new_offset, Ordering::Relaxed);
    WALL_SYNC_MONO_NS.store(mono_ns.max(1), Ordering::Release);
    tv.tv_sec
}

#[cfg(target_os = "macos")]
#[inline]
fn mach_timebase_cached() -> (u64, u64) {
    *MACH_TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
        // SAFETY: `info` is a valid aligned `MachTimebaseInfo` struct.
        let rc = unsafe { mach_timebase_info(&mut info) };
        if rc == 0 && info.denom > 0 {
            (u64::from(info.numer.max(1)), u64::from(info.denom))
        } else {
            (1, 1)
        }
    })
}

#[cfg(target_os = "macos")]
#[inline]
fn ticks_to_ns(ticks: u64, numer: u64, denom: u64) -> u64 {
    if numer == denom {
        ticks
    } else {
        ((u128::from(ticks) * u128::from(numer)) / u128::from(denom)) as u64
    }
}

#[cfg(not(target_os = "macos"))]
fn clock_gettime_ns(_clock_id: i32) -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

static BOOT_UUID: OnceLock<String> = OnceLock::new();

#[cfg(target_os = "macos")]
fn query_boot_uuid_sysctl() -> String {
    let mut len: libc::size_t = 0;
    // SAFETY: `c"kern.bootsessionuuid"` is NUL-terminated; passing null `oldp` queries length only.
    let rc_len = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc_len != 0 || len == 0 || len > 256 {
        return "unknown-boot".to_string();
    }
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` has exact capacity `len` returned by `sysctlbyname`, and `len` is updated in-place.
    let rc_val = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            buf.as_mut_ptr().cast::<libc::c_void>(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc_val == 0 && len > 0 {
        let valid_len = len.min(buf.len());
        let trimmed = std::str::from_utf8(&buf[..valid_len])
            .unwrap_or("")
            .trim_end_matches('\0')
            .trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    "unknown-boot".to_string()
}

#[cfg(not(target_os = "macos"))]
fn query_boot_uuid_sysctl() -> String {
    "unknown-boot".to_string()
}

/// Cached boot session UUID (immutable across process lifetime; zero subprocess spawns).
pub fn boot_uuid_cached() -> &'static str {
    BOOT_UUID.get_or_init(query_boot_uuid_sysctl).as_str()
}

#[inline]
pub fn read_host_clock() -> ClockSample {
    #[cfg(target_os = "macos")]
    let (wall_s, uptime_ns, monotonic_ns) = {
        let (numer, denom) = mach_timebase_cached();
        // SAFETY: `mach_absolute_time` and `mach_continuous_time` have no preconditions.
        let (up_ticks, mono_ticks) = unsafe { (mach_absolute_time(), mach_continuous_time()) };
        let uptime_ns = ticks_to_ns(up_ticks, numer, denom);
        let monotonic_ns = ticks_to_ns(mono_ticks, numer, denom);
        let wall_s = wall_s_fast(monotonic_ns);
        (wall_s, uptime_ns, monotonic_ns)
    };
    #[cfg(not(target_os = "macos"))]
    let (wall_s, uptime_ns, monotonic_ns) = (
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        clock_gettime_ns(0),
        clock_gettime_ns(0),
    );
    ClockSample {
        boot_uuid: Cow::Borrowed(boot_uuid_cached()),
        uptime_ns,
        monotonic_ns,
        wall_s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_macos_sleep_gap_precisely() {
        let prev = ClockSample {
            boot_uuid: "boot-a".into(),
            uptime_ns: 100_000_000_000,
            monotonic_ns: 100_000_000_000,
            wall_s: 1_796_000_000,
        };
        // Awake advanced 60s, continuous monotonic advanced 660s -> 600s sleep gap!
        let now = ClockSample {
            boot_uuid: "boot-a".into(),
            uptime_ns: 160_000_000_000,
            monotonic_ns: 760_000_000_000,
            wall_s: 1_796_000_660,
        };
        assert_eq!(
            detect_sleep_gap(Some(&prev), &now, 5),
            SleepDetection::SleepGapDetected { sleep_gap_s: 600 }
        );
    }

    #[test]
    fn detects_reboot_via_boot_uuid_change() {
        let prev = ClockSample {
            boot_uuid: "boot-a".into(),
            uptime_ns: 100_000_000_000,
            monotonic_ns: 100_000_000_000,
            wall_s: 1_796_000_000,
        };
        let now = ClockSample {
            boot_uuid: "boot-b".into(),
            uptime_ns: 10_000_000_000,
            monotonic_ns: 10_000_000_000,
            wall_s: 1_796_000_900,
        };
        assert_eq!(
            detect_sleep_gap(Some(&prev), &now, 5),
            SleepDetection::RebootDetected
        );
    }

    #[test]
    fn either_clock_can_pass_a_deadline() {
        assert!(!deadline_passed(Some(100), Some(1_000), 99, 999));
        assert!(
            deadline_passed(Some(100), Some(1_000), 100, 0),
            "wall clock"
        );
        assert!(
            deadline_passed(Some(100), Some(1_000), 0, 1_000),
            "continuous clock"
        );
        assert!(!deadline_passed(None, None, i64::MAX, u64::MAX));
    }

    #[test]
    fn blindness_alerts_at_60_s_and_stops_at_900_s_of_watching() {
        use BlindVerdict::{Alert, Sighted, Stop};
        assert_eq!(blind_verdict(Some(1_000), 0, 0, 1_059), Sighted);
        assert_eq!(
            blind_verdict(Some(1_000), 0, 0, 1_060),
            Alert { blind_s: 60 }
        );
        assert_eq!(
            blind_verdict(Some(1_000), 0, 0, 1_899),
            Alert { blind_s: 899 }
        );
        assert_eq!(
            blind_verdict(Some(1_000), 0, 0, 1_900),
            Stop { blind_s: 900 }
        );
        // Without a reading, the lease creation is the start.
        assert_eq!(blind_verdict(None, 1_000, 0, 1_900), Stop { blind_s: 900 });
        // After a wake at 5,000 the alert shows at once, and the stop waits 900 s more.
        assert_eq!(
            blind_verdict(Some(1_000), 0, 5_000, 5_001),
            Alert { blind_s: 4_001 }
        );
        assert_eq!(
            blind_verdict(Some(1_000), 0, 5_000, 5_900),
            Stop { blind_s: 4_900 }
        );
    }

    #[test]
    fn host_clock_boot_uuid_is_cached_and_fast() {
        let first = read_host_clock();
        assert!(!first.boot_uuid.is_empty());
        assert_ne!(first.boot_uuid, "unknown-boot");
        let t0 = std::time::Instant::now();
        for _ in 0..1_000 {
            let s = read_host_clock();
            std::hint::black_box(s.uptime_ns);
        }
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(50),
            "1000 clock samples should not spawn subprocesses"
        );
    }
}

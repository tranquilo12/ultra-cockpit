use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Dual-clock sample captured on macOS to distinguish awake time from sleep gaps (P0-4).
///
/// - `uptime_ns`: `CLOCK_UPTIME_RAW` (excludes macOS sleep)
/// - `monotonic_ns`: `CLOCK_MONOTONIC_RAW` (includes macOS sleep)
/// - `boot_uuid`: `kern.bootsessionuuid` (reboot invalidates stored monotonic samples)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockSample {
    pub boot_uuid: String,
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
fn clock_gettime_ns(clock_id: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid aligned pointer to `libc::timespec`.
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    if rc == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
        (ts.tv_sec as u64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.tv_nsec as u64)
    } else {
        0
    }
}

#[cfg(not(target_os = "macos"))]
fn clock_gettime_ns(_clock_id: i32) -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

fn read_boot_uuid() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "unknown-boot".to_string()
}

pub fn read_host_clock() -> ClockSample {
    let wall_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(target_os = "macos")]
    let (uptime_ns, monotonic_ns) = (
        clock_gettime_ns(libc::CLOCK_UPTIME_RAW),
        clock_gettime_ns(libc::CLOCK_MONOTONIC_RAW),
    );
    #[cfg(not(target_os = "macos"))]
    let (uptime_ns, monotonic_ns) = (clock_gettime_ns(0), clock_gettime_ns(0));
    ClockSample {
        boot_uuid: read_boot_uuid(),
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
}

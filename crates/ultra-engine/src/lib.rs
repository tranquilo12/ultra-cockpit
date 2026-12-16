//! Application orchestration: admission, settlement, macOS dual-clock sleep recovery, and gate state.
//!
//! No HTTP stack and no terminal presentation live here.

pub mod clock;
pub mod service;

pub use clock::{
    BLIND_ALERT_S, BLIND_STOP_S, BlindVerdict, ClockSample, HostMacClock, SleepDetection,
    SystemClockSource, blind_verdict, deadline_passed, detect_sleep_gap, read_host_clock,
};
pub use service::{CockpitEngine, EngineError};

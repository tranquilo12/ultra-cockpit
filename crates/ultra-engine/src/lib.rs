//! Application orchestration: admission, settlement, macOS dual-clock sleep recovery, and gate state.
//!
//! No HTTP stack and no terminal presentation live here.

pub mod clock;
pub mod service;

pub use clock::{ClockSample, SleepDetection, SystemClockSource, detect_sleep_gap, read_host_clock};
pub use service::{CockpitEngine, EngineError};

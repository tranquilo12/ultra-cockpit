//! Pure, deterministic domain types and mathematical invariants for Google AI Ultra 5x.
//!
//! No I/O, no SQL, no HTTP, no async runtime, and no system clock calls live here.

pub mod admission;
pub mod allowance;
pub mod lease;
pub mod taint;
pub mod units;
pub mod verdict;

pub use admission::{
    AdmissionBlockReason, AdmissionDecision, AdmissionInput, AdmissionPolicy, GcpAdmissionInput,
    GcpDecision,
};
pub use allowance::{OwnerBudget, UltraPlanSpec, verified_rev21_plan};
pub use lease::{Accelerator, LaneKind, LeaseState};
pub use taint::{DataTier, Provenance, Sink, TaintError, TaintLabel};
pub use units::{FlowCredits, MicroUsd, MilliCu, Seconds, UnitError, checked_reserved_mcu};
pub use verdict::{BenchReceipt, BenchVerdict, VerdictFailure};

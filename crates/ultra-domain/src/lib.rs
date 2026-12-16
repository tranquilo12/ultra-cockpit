//! Pure, deterministic domain types and mathematical invariants for Google AI Ultra 5x.
//!
//! No I/O, no SQL, no HTTP, no async runtime, and no system clock calls live here.

pub mod accounting;
pub mod admission;
pub mod allowance;
pub mod hardware;
pub mod lease;
pub mod taint;
pub mod units;
pub mod verdict;

pub use accounting::{
    DomainMathError, G11Error, G11Sample, G11Verdict, LeaseAttribution, LeaseBurnEstimate,
    SettlementAttribution, attribute_monthly_settlement, ceil_rate_to_mcu_h,
    compute_g11_calibrated_rate, evaluate_g11_sample, floor_cu_to_mcu,
};
pub use admission::{
    AdmissionBlockReason, AdmissionDecision, AdmissionInput, AdmissionPolicy,
    CalibrationApprovalSpec, CapScope, GcpAdmissionInput, GcpDecision, RuntimeAdmissionDecision,
    RuntimeAdmissionInput, RuntimeLeaseSummary, WorkloadProfile, evaluate_attach_g4,
    evaluate_calibration, evaluate_runtime_admission,
};
pub use allowance::{OwnerBudget, UltraPlanSpec, verified_rev21_plan};
pub use hardware::{CatalogError, HardwareCatalogEntry, HardwareSpecKey};
pub use lease::{
    Accelerator, LaneKind, LeaseState, SleepPolicy, can_transition_to_voided,
    can_transition_with_latch,
};
pub use taint::{DataTier, Provenance, Sink, TaintError, TaintLabel};
pub use units::{FlowCredits, MicroUsd, MilliCu, Seconds, UnitError, checked_reserved_mcu};
pub use verdict::{BenchReceipt, BenchVerdict, VerdictFailure};

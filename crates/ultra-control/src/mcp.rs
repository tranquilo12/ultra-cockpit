//! MCP policy boundary on `127.0.0.1:4011` (P0-5 / Sec. 2.6).
//!
//! Exposes strictly seven approved Draft 2020-12 JSON Schema tools (never blind upstream mirror),
//! validates HTTP `Origin` headers per MCP 2025-11-25 transport rules, and verifies active
//! `LeaseGrant` + taint sink policy before permitting any workload operation.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ultra_domain::{DataTier, Provenance, Sink, TaintLabel};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

/// Seven approved Draft 2020-12 MCP policy tools (`ultra-cockpit` local boundary).
pub fn approved_seven_tools() -> Vec<McpToolDef> {
    let schema = |props: Value, req: &[&str]| {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": props,
            "required": req
        })
    };
    vec![
        McpToolDef {
            name: "ultra_lease_request",
            description: "Request an atomic Colab GPU/TPU lease subject to 18,000 mCU/h and 40.0 CU Hard Cliff proof.",
            input_schema: schema(
                json!({
                    "idempotency_key": {"type": "string", "minLength": 8},
                    "account_id": {"type": "string", "minLength": 1, "maxLength": 32},
                    "owner_id": {"type": "string"},
                    "accelerator": {"type": "string", "enum": ["G4", "A100-80G", "L4", "TPU v6e-1", "TPU v5e-1"]},
                    "ttl_s": {"type": "integer", "minimum": 60, "maximum": 21600},
                    "job_label": {"type": "string", "minLength": 1, "maxLength": 120}
                }),
                &[
                    "idempotency_key",
                    "owner_id",
                    "accelerator",
                    "ttl_s",
                    "job_label",
                ],
            ),
        },
        McpToolDef {
            name: "ultra_lease_status",
            description: "Read current active leases, settlement cooldown, and admission banner state.",
            input_schema: schema(json!({}), &[]),
        },
        McpToolDef {
            name: "ultra_lease_stop",
            description: "Priority emergency stop / unassign() request for one lease or all active lanes.",
            input_schema: schema(
                json!({
                    "idempotency_key": {"type": "string", "minLength": 8},
                    "lease_id": {"type": ["string", "null"]},
                    "reason": {"type": "string", "minLength": 1}
                }),
                &["idempotency_key", "reason"],
            ),
        },
        McpToolDef {
            name: "ultra_manifest_dispatch",
            description: "Dispatch a SHA-pinned Zero-Port workload manifest bound to an active LeaseGrant and clean taint class.",
            input_schema: schema(
                json!({
                    "idempotency_key": {"type": "string", "minLength": 8},
                    "lease_id": {"type": "string"},
                    "manifest_sha256": {"type": "string", "pattern": "^[a-f0-9]{64}$"},
                    "data_tier": {"type": "integer", "enum": [1, 2, 3]},
                    "provenance_bits": {"type": "integer", "minimum": 0, "maximum": 31}
                }),
                &[
                    "idempotency_key",
                    "lease_id",
                    "manifest_sha256",
                    "data_tier",
                    "provenance_bits",
                ],
            ),
        },
        McpToolDef {
            name: "ultra_budget_summary",
            description: "Inspect twelve-owner monthly allocations, GCP microdollar ceiling, and Flow clocks.",
            input_schema: schema(json!({}), &[]),
        },
        McpToolDef {
            name: "ultra_gate_status",
            description: "Read the latest G1–G12 live verification gate audit sequence.",
            input_schema: schema(json!({}), &[]),
        },
        McpToolDef {
            name: "ultra_doctor_report",
            description: "Run read-only host audit over five macOS credential directories and localhost bindings.",
            input_schema: schema(json!({}), &[]),
        },
    ]
}

/// Validate that an incoming HTTP `Origin` header is strictly localhost (MCP 2025-11-25 transport rule).
pub fn is_allowed_origin(origin: Option<&str>) -> bool {
    match origin {
        None => true, // Non-browser CLI/MCP clients omit Origin
        Some(o) => {
            o == "http://127.0.0.1"
                || o.starts_with("http://127.0.0.1:")
                || o == "http://localhost"
                || o.starts_with("http://localhost:")
        }
    }
}

/// Policy guard for `ultra_manifest_dispatch`: validates taint label against Zero-Port Colab sink
/// before any execution payload is allowed (P0-5).
pub fn validate_colab_dispatch_policy(
    tier_rank: i64,
    prov_bits: i64,
) -> Result<TaintLabel, String> {
    let tier = DataTier::from_rank(tier_rank).map_err(|e| e.to_string())?;
    let prov = Provenance::from_bits(prov_bits).map_err(|e| e.to_string())?;
    let label = TaintLabel::new(tier, prov);
    label
        .check_sink(Sink::ColabZeroPort)
        .map_err(|e| e.to_string())?;
    Ok(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_exactly_seven_draft_2020_12_tools() {
        let tools = approved_seven_tools();
        assert_eq!(tools.len(), 7);
        for t in &tools {
            assert_eq!(
                t.input_schema["$schema"],
                "https://json-schema.org/draft/2020-12/schema"
            );
            assert_eq!(t.input_schema["additionalProperties"], false);
        }
    }

    #[test]
    fn blocks_t0_and_d9_colab_dispatch_and_foreign_origin() {
        assert!(validate_colab_dispatch_policy(3, 8).is_err()); // T0 + D9
        assert!(validate_colab_dispatch_policy(3, 0).is_err()); // T0
        assert!(validate_colab_dispatch_policy(2, 1).is_ok()); // T1 + INKLING
        assert!(is_allowed_origin(None));
        assert!(is_allowed_origin(Some("http://127.0.0.1:4011")));
        assert!(!is_allowed_origin(Some("https://evil.example")));
    }
}

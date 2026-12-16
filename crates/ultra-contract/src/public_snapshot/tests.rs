use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::{CockpitSnapshot, PublicSnapshot};

const GOLDEN: &str = include_str!("../../fixtures/v4_public_snapshot.json");
const INSTANCE_ID: u64 = 0xF1E2_D3C4_B5A6_9788;

/// A snapshot with every field filled. Each string that must not reach HTTP holds `SENTINEL`.
fn populated_snapshot() -> CockpitSnapshot {
    let quota = json!({
        "observed_wall_s": 1, "cli_version": "SENTINEL-agy-version", "ok": false,
        "summary_label": "SENTINEL-agy-summary",
        "buckets": [{"id": "SENTINEL-bucket", "group": "SENTINEL-group", "window": "SENTINEL-window",
                     "remaining_pct": 5, "reset_iso": "SENTINEL-reset"}],
        "error": "SENTINEL-agy-error"
    });
    let billing = json!({
        "observed_wall_s": 1, "invoice_month": "SENTINEL-month",
        "latest_export_time": "SENTINEL-export", "gross_uusd": 0, "credits_uusd": 0, "net_uusd": 0,
        "hourly_gross_uusd": 0, "source_label": "SENTINEL-source",
        "top_services": [{"service_name": "SENTINEL-service", "project_id": "SENTINEL-project",
                          "gross_uusd": 0, "credits_uusd": 0}],
        "error": "SENTINEL-billing-error"
    });
    let reading = json!({"observed_wall_s": 1_797_000_095, "balance_mcu": 1_400_000,
                         "rate_mcu_h": 2977, "active_assignments": 1});
    let monitor = json!({
        "check": {
            "checked_wall_s": 1_797_000_095, "auth": "oauth", "account_id": "SENTINEL-subject",
            "stage": "ledger", "issue": null, "reading": reading,
            "inventory": {
                "tier": "SENTINEL-tier", "subscription_error": null,
                "runtimes": [{"name": "SENTINEL-runtime", "hardware": "SENTINEL-hardware"}],
                "runtimes_error": null, "eligible": ["SENTINEL-eligible"], "eligibility_error": null
            }
        },
        "history_account_id": "SENTINEL-history-subject", "history": [reading],
        "manual": null, "stale": false, "storage_error": false, "max_age_s": 900,
        "estimated_minutes": 1, "local_reserved_mcu": 0, "pending_mcu": 0
    });
    let colab_api = |monitor: Value| {
        json!({
            "project_id": "SENTINEL-api-project", "colaboratory_enabled": true,
            "notebook_enabled": false, "billing_budgets_enabled": false,
            "colab_cli_installed": true, "checked_wall_s": 1_797_000_090,
            "summary": "SENTINEL-colab-summary", "live_rate_mcu_h": 0, "active_assignments": 0,
            "monitor": monitor
        })
    };
    let profile = |id: &str, alias: &str, code: &str, enabled: bool| {
        json!({
            "profile_id": id, "alias": alias, "short_code": code, "display_order": 0,
            "enabled": enabled, "colab_auth": "oauth",
            "keychain_service": "SENTINEL-keychain-service",
            "keychain_account": "SENTINEL-keychain-account",
            "gcp_project_id": "SENTINEL-gcp-project",
            "bq_billing_table": "SENTINEL-bq-table",
            "gcloud_config": "SENTINEL-gcloud-config",
            "adc_credentials_path": "SENTINEL-adc-path",
            "verified_subject_id": "SENTINEL-verified-subject"
        })
    };
    let leases = json!([{
        "lease_id": "lease-0001", "account_id": "per", "owner_id": "vox", "lane": "Gpu",
        "accelerator": "L4Ada", "state": "Active", "rate_max_mcu_h": 2977,
        "reserved_mcu": 7443, "ttl_s": 3600, "tail_s": 5400,
        "created_wall_s": 1_797_000_000, "release_confirmed_wall_s": null,
        "job_label": "SENTINEL-job-label"
    }]);
    let outbox = json!([{
        "outbox_id": 1, "lease_id": "lease-0001", "effect_kind": "SENTINEL-effect",
        "status": "SENTINEL-outbox-status", "attempts": 1, "created_wall_s": 1_797_000_000
    }]);
    let allowances = json!({
        "colab_balance_recorded": true, "colab_available_mcu": 1_400_000,
        "colab_active_cap_mcu": 0, "colab_floor_mcu": 80_000, "colab_day83_unlocked": false,
        "oldest_tranche_age_days": 0, "gcp_spent_uusd": 0, "gcp_active_cap_uusd": 0,
        "gcp_hourly_uusd": 0, "gcp_hourly_stop_uusd": 0, "flow_video_used": 0,
        "flow_video_cap": 0, "flow_music_used": 0, "flow_music_cap": 0,
        "coding_window_label": "SENTINEL-coding-window",
        "jules_deadline_note": "SENTINEL-jules-note"
    });
    let owners = json!([{
        "owner_id": "vox", "colab_used_mcu": 1000, "colab_reserved_mcu": 7443,
        "colab_remaining_mcu": 91_557, "colab_limit_mcu": 100_000, "gcp_used_uusd": 25_000,
        "gcp_limit_uusd": 3_000_000, "flow_video_used": 1, "flow_video_limit": 100,
        "flow_music_used": 2, "flow_music_limit": 200
    }]);
    let gates = json!([{
        "gate_id": "G1", "gate_seq": 3, "status": "Pass",
        "evidence_summary": "SENTINEL-gate-summary", "detail": "SENTINEL-gate-detail",
        "verified_wall_s": 1_797_000_000, "age_label": "SENTINEL-age-label"
    }]);
    let receipts = json!([{
        "receipt_id": "SENTINEL-receipt", "model_rev": "SENTINEL-model",
        "experiment": "SENTINEL-experiment", "kl_divergence": 0.5, "ppl_delta_pct": 0.5,
        "delta_nll": 0.5, "tier4_passed": 1, "tier4_total": 2, "verdict": "Fail",
        "created_wall_s": 1
    }]);
    let doctor = json!({
        "checked_wall_s": 1_797_000_100, "all_passed": false, "mac_loopback_ok": true,
        "checks": [{"check_id": "bin-uv", "category": "toolchain", "ok": false,
                    "summary": "SENTINEL-doctor-summary", "detail": "SENTINEL-doctor-detail"}]
    });
    let events = json!([
        {"event_id": 8, "wall_s": 1_797_000_060, "summary": "SENTINEL-event", "severity": "WARN"},
        {"event_id": 7, "wall_s": 1_797_000_050, "summary": "SENTINEL-event", "severity": "INFO"}
    ]);
    let hits = json!([{
        "hit_id": "SENTINEL-hit", "source_repo": "SENTINEL-repo", "title": "SENTINEL-title",
        "snippet": "SENTINEL-snippet", "rrf_score": 0.5, "tier": "T2Public", "provenance": 0
    }]);
    let services = json!([{
        "service_id": "cockpit-mcp", "label": "SENTINEL-label",
        "endpoint": "SENTINEL-endpoint", "ok": true, "status_text": "SENTINEL-status-text",
        "detail": "SENTINEL-probe-detail", "latency_ms": 3, "checked_wall_s": 1_797_000_090
    }]);
    let accounts = json!([
        {
            "profile": profile("per", "Personal", "PER", true),
            "duplicate_of_profile_id": null, "colab_balance_recorded": true,
            "colab_available_mcu": 1_400_000, "colab_floor_mcu": 80_000,
            "combined_rate_mcu_h": 2977, "max_combined_rate_mcu_h": 18000,
            "active_lease_count": 1, "reconciliation_pending": false, "gcp_spent_uusd": 0,
            "gcp_active_cap_uusd": 0, "gcp_hourly_uusd": 0, "flow_video_cap": 0,
            "flow_music_cap": 0, "g1_passed": true, "g11_passed": false,
            "monitor": monitor.clone(), "gcp_billing": billing,
            "colab_api": colab_api(monitor.clone()),
            "agy": {"is_active_cli_account": true, "observed_wall_s": 1, "quota": quota}
        },
        {
            "profile": profile("lsc", "LSC", "LSC", false),
            "duplicate_of_profile_id": "per", "colab_balance_recorded": false,
            "colab_available_mcu": 0, "colab_floor_mcu": 80_000, "combined_rate_mcu_h": 0,
            "max_combined_rate_mcu_h": 18000, "active_lease_count": 0,
            "reconciliation_pending": true, "gcp_spent_uusd": 0, "gcp_active_cap_uusd": 0,
            "gcp_hourly_uusd": 0, "flow_video_cap": 0, "flow_music_cap": 0,
            "g1_passed": false, "g11_passed": false, "monitor": null, "gcp_billing": null,
            "colab_api": null, "agy": null
        }
    ]);
    let snapshot = json!({
        "protocol_version": 3, "snapshot_seq": 42, "captured_wall_s": 1_797_000_100,
        "ledger_age_s": 5, "daemon_connected": true, "reconciliation_pending": false,
        "admission_state": "Blocked", "admission_reason": "SENTINEL-admission-reason",
        "mac_binding_status": "SENTINEL-mac-binding", "colab_socket_evidence": "Unknown",
        "colab_socket_detail": "SENTINEL-socket-detail",
        "active_leases": leases,
        "combined_rate_mcu_h": 2977, "max_combined_rate_mcu_h": 18000,
        "outbox_pending": outbox,
        "settlement": {"label": "SENTINEL-settlement-label", "cooldown_remaining_s": 600,
                       "awaiting_balance_refresh": true},
        "allowances": allowances,
        "owners": owners,
        "gates": gates,
        "bench_receipts": receipts,
        "doctor": doctor,
        "recent_events": events,
        "search_results": hits,
        "search_query": "SENTINEL-query", "diagnostics_latency_ms_tenths": 1,
        "agy_quota": quota.clone(), "gcp_billing": billing.clone(),
        "local_services": services,
        "colab_api": colab_api(monitor.clone()),
        "accounts": accounts
    });
    serde_json::from_value(snapshot).unwrap()
}

fn public_json() -> String {
    let snap = populated_snapshot();
    let public =
        PublicSnapshot::from_cockpit_snapshot(&snap, INSTANCE_ID, snap.known_ledger_age_s());
    serde_json::to_string(&public).unwrap()
}

#[test]
fn producer_output_equals_the_golden_fixture() {
    let produced: Value = serde_json::from_str(&public_json()).unwrap();
    let golden: Value = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(produced, golden);

    // The fixture decodes and encodes without loss. The identifier is above `i64::MAX`.
    let typed: PublicSnapshot = serde_json::from_str(GOLDEN).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), golden);
    assert_eq!(typed.daemon_instance_id, INSTANCE_ID);

    let bytes = postcard::to_allocvec(&typed).unwrap();
    assert_eq!(
        postcard::from_bytes::<PublicSnapshot>(&bytes).unwrap(),
        typed
    );
}

#[test]
fn no_private_value_reaches_the_public_json() {
    let full = serde_json::to_string(&populated_snapshot()).unwrap();
    let public = public_json();
    for sentinel in [
        "SENTINEL-keychain-service",
        "SENTINEL-keychain-account",
        "SENTINEL-adc-path",
        "SENTINEL-gcloud-config",
        "SENTINEL-bq-table",
        "SENTINEL-gcp-project",
        "SENTINEL-doctor-detail",
        "SENTINEL-colab-summary",
    ] {
        // The source really holds the value, so its absence from the output means something.
        assert!(full.contains(sentinel), "source lacks {sentinel}");
        assert!(!public.contains(sentinel), "public JSON has {sentinel}");
    }
    assert!(
        !public.contains("SENTINEL"),
        "public JSON has another private value: {public}"
    );
}

#[test]
fn account_view_has_exactly_the_allowlisted_keys() {
    let public: Value = serde_json::from_str(&public_json()).unwrap();
    let keys: BTreeSet<&str> = public["accounts"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let allowed = BTreeSet::from([
        "profile_id",
        "alias",
        "short_code",
        "enabled",
        "duplicate_of_profile_id",
        "colab_balance_recorded",
        "colab_available_mcu",
        "colab_floor_mcu",
        "combined_rate_mcu_h",
        "max_combined_rate_mcu_h",
        "active_lease_count",
        "reconciliation_pending",
        "stale",
        "observed_wall_s",
        "g1_passed",
        "g11_passed",
    ]);
    assert_eq!(keys, allowed);
}

#[test]
fn unknown_ledger_age_stays_unknown_and_a_stale_monitor_marks_the_account() {
    let mut snap = populated_snapshot();
    let monitor = snap.accounts[0].monitor.as_mut().unwrap();
    monitor.history.clear();
    monitor.storage_error = true;

    let public = PublicSnapshot::from_cockpit_snapshot(&snap, 1, snap.known_ledger_age_s());

    assert_eq!(public.ledger_age_s, None);
    assert!(public.accounts[0].stale);
    assert_eq!(public.accounts[0].observed_wall_s, None);
}

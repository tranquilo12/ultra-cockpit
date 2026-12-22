import CryptoKit
import XCTest
@testable import UltraCockpitCore

final class ContractDecodingTests: XCTestCase {
    func testV4GoldenFixtures() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        func load<T: Codable & Equatable>(_ name: String, as type: T.Type) throws -> T {
            let data = try Data(contentsOf: root.appendingPathComponent("crates/ultra-contract/fixtures/" + name))
            let value = try JSONDecoder().decode(T.self, from: data)
            let encoded = try JSONEncoder().encode(value)
            XCTAssertEqual(try JSONDecoder().decode(T.self, from: encoded), value)
            let original = try JSONSerialization.jsonObject(with: data) as AnyObject
            let roundTrip = try JSONSerialization.jsonObject(with: encoded) as AnyObject
            XCTAssertTrue(original.isEqual(roundTrip), "Fixture fields changed: \(name)")
            return value
        }
        _ = try load("v4_public_snapshot.json", as: PublicSnapshot.self)
        let lease = try load("v4_runtime_lease_voided.json", as: RuntimeLeaseV4View.self)
        XCTAssertEqual(lease.state, .voided)
        XCTAssertTrue(lease.state.isTerminal)
        XCTAssertFalse(lease.state.occupiesLane)
        XCTAssertFalse(lease.state.holdsReservation)
        _ = try load("v4_stop_timeline.json", as: StopTimelineView.self)
        let envelope = try load("v4_ipc_envelope.json", as: PublicIpcEnvelope.self)
        XCTAssertEqual(try envelope.request.canonicalRequestHash(), envelope.human_auth?.canonical_request_sha256)

        // Encodable omits nil optional fields on AccountUpsertRequest, so verify typed round-trip and hash directly.
        let upsertData = try Data(
            contentsOf: root.appendingPathComponent("crates/ultra-contract/fixtures/v4_upsert_account_envelope.json"))
        let upsertEnvelope = try JSONDecoder().decode(PublicIpcEnvelope.self, from: upsertData)
        let encodedUpsert = try JSONEncoder().encode(upsertEnvelope)
        let decodedRoundTrip = try JSONDecoder().decode(PublicIpcEnvelope.self, from: encodedUpsert)
        XCTAssertEqual(decodedRoundTrip, upsertEnvelope)
        XCTAssertEqual(
            try upsertEnvelope.request.canonicalRequestHash(), upsertEnvelope.human_auth?.canonical_request_sha256)
        XCTAssertEqual(
            try upsertEnvelope.request.canonicalRequestHash(),
            "828a7b7c3e3b4b4c5dcdb865dfe6a4e2e72c77f650c3eed68f29f8341e5f73c6")
    }

    func testSurfaceAndDaemonInstanceState() {
        XCTAssertFalse(SurfaceTickerState.hasVisibleSurface(popover: false, controlCentre: false))
        XCTAssertTrue(SurfaceTickerState.hasVisibleSurface(popover: true, controlCentre: false))
        XCTAssertTrue(SurfaceTickerState.hasVisibleSurface(popover: false, controlCentre: true))
        XCTAssertFalse(DaemonInstanceTracker.changed(previous: nil, current: 1))
        XCTAssertFalse(DaemonInstanceTracker.changed(previous: 1, current: 0))
        XCTAssertFalse(DaemonInstanceTracker.changed(previous: 1, current: 1))
        XCTAssertTrue(DaemonInstanceTracker.changed(previous: 1, current: 2))
    }

    /// The canonical form follows `write_canonical_json` in `crates/ultra-contract/src/v4.rs`:
    /// keys in byte order, no whitespace, no `null` members, and no escape of `/` or non-ASCII
    /// text. `PublicIpcRequest::canonical_request_hash` in Rust gave the two digests below.
    func testUpsertAccountCanonicalHashMatchesTheRustRules() throws {
        func sha256(_ text: String) -> String {
            SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
        }

        let bare = PublicIpcRequest.upsertAccount(
            AccountUpsertRequest(
                profile_id: "per", alias: "Personal", short_code: "PER", colab_auth: "oauth",
                keychain_service: "google-colab-cli", keychain_account: "oauth_token",
                gcp_project_id: nil, bq_billing_table: nil, gcloud_config: nil,
                adc_credentials_path: nil, enabled: true))
        let bareJson = #"{"UpsertAccount":{"alias":"Personal","colab_auth":"oauth","enabled":true,"#
            + #""keychain_account":"oauth_token","keychain_service":"google-colab-cli","#
            + #""profile_id":"per","short_code":"PER"}}"#
        XCTAssertEqual(try bare.canonicalRequestHash(), sha256(bareJson))
        XCTAssertEqual(
            try bare.canonicalRequestHash(),
            "6962972ab6d3544f7790973858777758984ff30a6f9b56914246275ca927f4da")

        let full = PublicIpcRequest.upsertAccount(
            AccountUpsertRequest(
                profile_id: "lsc", alias: "Société", short_code: "LSC", colab_auth: "adc",
                keychain_service: "ultra-cockpit.colab", keychain_account: "lsc",
                gcp_project_id: "sim-quota-project",
                bq_billing_table: "sim-quota-project.billing.export_v1", gcloud_config: "lsc",
                adc_credentials_path: "/Users/example/.config/gcloud/adc.json", enabled: false))
        let fullJson = #"{"UpsertAccount":{"adc_credentials_path":"/Users/example/.config/gcloud/adc.json","#
            + #""alias":"Société","bq_billing_table":"sim-quota-project.billing.export_v1","#
            + #""colab_auth":"adc","enabled":false,"gcloud_config":"lsc","#
            + #""gcp_project_id":"sim-quota-project","keychain_account":"lsc","#
            + #""keychain_service":"ultra-cockpit.colab","profile_id":"lsc","short_code":"LSC"}}"#
        XCTAssertEqual(try full.canonicalRequestHash(), sha256(fullJson))
        XCTAssertEqual(
            try full.canonicalRequestHash(),
            "cdca3578879a94f221db3efdc8f2734289a5f0580b5660270ca02eac90ec1840")
    }

    func testDecodesRealSnapshotEnvelopeWithOptionalTelemetry() throws {
        let json = """
        {
          "protocol_version": 1,
          "ok": true,
          "idempotency_key": "",
          "payload": {
            "Snapshot": {
              "protocol_version": 1,
              "snapshot_seq": 42,
              "captured_wall_s": 1797266898,
              "ledger_age_s": 5,
              "daemon_connected": true,
              "reconciliation_pending": false,
              "admission_state": "Allow",
              "admission_reason": "healthy",
              "mac_binding_status": "Loopback only",
              "colab_socket_evidence": "Pass",
              "colab_socket_detail": "ok",
              "active_leases": [
                {
                  "lease_id": "lease-g4-1",
                  "owner_id": "TPSExperiments",
                  "lane": "Gpu",
                  "accelerator": "G4Blackwell",
                  "state": "Active",
                  "rate_max_mcu_h": 12880,
                  "reserved_mcu": 16315,
                  "ttl_s": 2100,
                  "tail_s": 960,
                  "created_wall_s": 1797266800,
                  "release_confirmed_wall_s": null,
                  "job_label": "DSpark D1-D8 judge"
                }
              ],
              "combined_rate_mcu_h": 12880,
              "max_combined_rate_mcu_h": 18000,
              "outbox_pending": [],
              "settlement": {
                "label": "Clear",
                "cooldown_remaining_s": null,
                "awaiting_balance_refresh": false
              },
              "allowances": {
                "colab_balance_recorded": true,
                "colab_available_mcu": 750000,
                "colab_active_cap_mcu": 920000,
                "colab_floor_mcu": 80000,
                "colab_day83_unlocked": false,
                "oldest_tranche_age_days": 12,
                "gcp_spent_uusd": 1303715,
                "gcp_active_cap_uusd": 36000000,
                "gcp_hourly_uusd": 25000,
                "gcp_hourly_stop_uusd": 500000,
                "flow_video_used": 100,
                "flow_video_cap": 9500,
                "flow_music_used": 0,
                "flow_music_cap": 29000,
                "coding_window_label": "Gemini 97% 5h · 99% 7d | 3P 100%",
                "jules_deadline_note": "Archive Jules before 2026-12-31"
              },
              "owners": [
                {
                  "owner_id": "TPSExperiments",
                  "colab_used_mcu": 16315,
                  "colab_limit_mcu": 460000,
                  "gcp_used_uusd": 0,
                  "gcp_limit_uusd": 0,
                  "flow_video_used": 0,
                  "flow_video_limit": 0,
                  "flow_music_used": 0,
                  "flow_music_limit": 0
                }
              ],
              "gates": [
                {
                  "gate_id": "G9",
                  "gate_seq": 6,
                  "status": "Pass",
                  "evidence_summary": "Zstandard CLI v1.6.0",
                  "detail": "ok",
                  "verified_wall_s": 1797238685,
                  "age_label": "7h"
                }
              ],
              "bench_receipts": [],
              "doctor": {
                "checked_wall_s": 1797266898,
                "all_passed": true,
                "mac_loopback_ok": true,
                "checks": [
                  {
                    "check_id": "mac_loopback",
                    "category": "Sockets",
                    "ok": true,
                    "summary": "Loopback only",
                    "detail": "All listeners bound to 127.0.0.1"
                  }
                ]
              },
              "recent_events": [],
              "search_results": [],
              "search_query": "",
              "diagnostics_latency_ms_tenths": 1,
              "agy_quota": {
                "observed_wall_s": 1797266890,
                "cli_version": "1.2.3",
                "ok": true,
                "summary_label": "Gemini 97% 5h · 99% 7d | 3P 100%",
                "buckets": [
                  {
                    "id": "gemini-5h",
                    "group": "Gemini",
                    "window": "5h",
                    "remaining_pct": 97,
                    "reset_iso": "2026-12-14T22:00:00Z"
                  }
                ],
                "error": null
              },
              "gcp_billing": {
                "observed_wall_s": 1797266880,
                "invoice_month": "202612",
                "latest_export_time": "2026-12-14T16:00:00Z",
                "gross_uusd": 1303715,
                "credits_uusd": -1303715,
                "net_uusd": 0,
                "hourly_gross_uusd": 0,
                "source_label": "BigQuery REST",
                "top_services": [
                  {
                    "service_name": "BigQuery",
                    "project_id": "my-ai-searcher-1681174227601",
                    "gross_uusd": 1303715,
                    "credits_uusd": -1303715
                  }
                ],
                "error": null
              },
              "local_services": [
                {
                  "service_id": "mlx",
                  "label": "MLX Spark",
                  "endpoint": "127.0.0.1:18128/v1/models",
                  "ok": true,
                  "status_text": "200 OK",
                  "detail": "1 model loaded",
                  "latency_ms": 2,
                  "checked_wall_s": 1797266895
                }
              ],
              "colab_api": {
                "project_id": "my-ai-searcher-1681174227601",
                "colaboratory_enabled": true,
                "notebook_enabled": true,
                "billing_budgets_enabled": true,
                "colab_cli_installed": true,
                "checked_wall_s": 1797266885,
                "summary": "APIs & CLI ready",
                "live_rate_mcu_h": null,
                "active_assignments": 0
              }
            }
          }
        }
        """
        let resp = try JSONDecoder().decode(IpcResponse.self, from: Data(json.utf8))
        XCTAssertTrue(resp.ok)
        guard case .snapshot(let snap) = resp.payload else {
            return XCTFail("Expected Snapshot payload")
        }
        XCTAssertEqual(snap.snapshotSeq, 42)
        XCTAssertEqual(snap.activeLeases.count, 1)
        XCTAssertEqual(snap.activeLeases[0].accelerator, .g4Blackwell)
        XCTAssertEqual(snap.activeLeases[0].state, .active)
        XCTAssertEqual(snap.allowances.colabAvailableMcu, 750_000)
        XCTAssertEqual(snap.agyQuota?.buckets.first?.remainingPct, 97)
        XCTAssertEqual(snap.gcpBilling?.creditsUusd, -1_303_715)
        XCTAssertEqual(snap.localServices.first?.latencyMs, 2)
        XCTAssertEqual(snap.colabApi?.activeAssignments, 0)
    }

    func testEncodesIpcEnvelopeMatchingRustSerdeWireFormat() throws {
        let subEnv = IpcEnvelope(
            idempotencyKey: "k-1",
            caller: "ultra-menubar",
            request: .subscribe(sinceSeq: 7)
        )
        let subObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(subEnv)) as? [String: Any]
        XCTAssertEqual(subObj?["protocol_version"] as? Int, 3)
        XCTAssertEqual(subObj?["idempotency_key"] as? String, "k-1")
        XCTAssertEqual(subObj?["caller"] as? String, "ultra-menubar")
        let subReq = subObj?["request"] as? [String: Any]
        let subBody = subReq?["Subscribe"] as? [String: Any]
        XCTAssertEqual(subBody?["since_seq"] as? Int, 7)

        let syncEnv = IpcEnvelope(idempotencyKey: "k-2", request: .syncTelemetryWait)
        let syncObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(syncEnv)) as? [String: Any]
        XCTAssertEqual(syncObj?["request"] as? String, "SyncTelemetryWait")

        let stopEnv = IpcEnvelope(
            idempotencyKey: "k-3",
            request: .stopTargets(leaseIds: ["lease-1", "lease-2"], reason: "op stop")
        )
        let stopObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(stopEnv)) as? [String: Any]
        let stopReq = (stopObj?["request"] as? [String: Any])?["StopTargets"] as? [String: Any]
        XCTAssertEqual(stopReq?["lease_ids"] as? [String], ["lease-1", "lease-2"])
        XCTAssertEqual(stopReq?["reason"] as? String, "op stop")

        let refreshAcctEnv = IpcEnvelope(idempotencyKey: "k-4", request: .refreshColabAccount(profileId: "lsc"))
        let refreshAcctObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(refreshAcctEnv)) as? [String: Any]
        let refreshBody = (refreshAcctObj?["request"] as? [String: Any])?["RefreshColabAccount"] as? [String: Any]
        XCTAssertEqual(refreshBody?["profile_id"] as? String, "lsc")

        let setAgyEnv = IpcEnvelope(idempotencyKey: "k-5", request: .setActiveAgyAccount(profileId: "lsc"))
        let setAgyObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(setAgyEnv)) as? [String: Any]
        let setAgyBody = (setAgyObj?["request"] as? [String: Any])?["SetActiveAgyAccount"] as? [String: Any]
        XCTAssertEqual(setAgyBody?["profile_id"] as? String, "lsc")

        let recEnv = IpcEnvelope(
            idempotencyKey: "k-6",
            request: .recordBalanceRefresh(
                accountId: "lsc",
                balanceMcu: 1_000_000,
                observedWallS: 1_797_000_000,
                oldestTrancheAgeDays: 2
            )
        )
        let recObj = try JSONSerialization.jsonObject(with: try JSONEncoder().encode(recEnv)) as? [String: Any]
        let recBody = (recObj?["request"] as? [String: Any])?["RecordBalanceRefresh"] as? [String: Any]
        XCTAssertEqual(recBody?["account_id"] as? String, "lsc")
        XCTAssertEqual(recBody?["balance_mcu"] as? Int, 1_000_000)
    }

    func testDecodesStopAcceptedAndErrorPayloads() throws {
        let stopJson = """
        {
          "protocol_version": 1,
          "ok": true,
          "idempotency_key": "k-stop",
          "payload": {
            "StopAccepted": {
              "outcome": "StopRequested",
              "affected_lease_ids": ["lease-g4-1"],
              "outbox_ids": [9]
            }
          }
        }
        """
        let stopResp = try JSONDecoder().decode(IpcResponse.self, from: Data(stopJson.utf8))
        guard case .stopAccepted(let outcome, let ids, let outboxIds) = stopResp.payload else {
            return XCTFail("Expected StopAccepted")
        }
        XCTAssertEqual(outcome, .stopRequested)
        XCTAssertEqual(ids, ["lease-g4-1"])
        XCTAssertEqual(outboxIds, [9])

        let errJson = """
        {
          "protocol_version": 1,
          "ok": false,
          "idempotency_key": "k-err",
          "payload": {
            "Error": {
              "code": "stop_error",
              "message": "unknown lease"
            }
          }
        }
        """
        let errResp = try JSONDecoder().decode(IpcResponse.self, from: Data(errJson.utf8))
        XCTAssertFalse(errResp.ok)
        guard case .error(let code, let message) = errResp.payload else {
            return XCTFail("Expected Error")
        }
        XCTAssertEqual(code, "stop_error")
        XCTAssertEqual(message, "unknown lease")
    }

    func testCockpitFormattersPreventNegativeZeroAndNormalizeLabels() {
        XCTAssertEqual(CockpitFormatters.usd(-472), "$0.00")
        XCTAssertEqual(CockpitFormatters.usd(0), "$0.00")
        XCTAssertEqual(CockpitFormatters.usd(-5_000), "-$0.005")
        XCTAssertEqual(CockpitFormatters.usd(-5_001), "-$0.01")
        XCTAssertEqual(CockpitFormatters.usd(-10_000), "-$0.01")
        XCTAssertEqual(CockpitFormatters.usd(999_500), "$1.00")
        XCTAssertEqual(CockpitFormatters.usd(25_000), "$0.025")

        XCTAssertEqual(CockpitFormatters.usdCompact(-472), "$0.00")
        XCTAssertEqual(CockpitFormatters.usdCompact(-5_000), "-$0.01")
        XCTAssertEqual(CockpitFormatters.usdCompact(999_000), "$1.00")

        XCTAssertEqual(CockpitFormatters.agyBucketShortLabel(group: "Gemini Models", window: "5h"), "Gemini 5h")
        XCTAssertEqual(CockpitFormatters.agyBucketShortLabel(group: "Gemini Models", window: "weekly"), "Gemini 7d")
        XCTAssertEqual(CockpitFormatters.agyBucketShortLabel(group: "Claude and GPT models", window: "5h"), "Claude/GPT 5h")
        XCTAssertEqual(CockpitFormatters.agyBucketShortLabel(group: "Claude and GPT models", window: "weekly"), "Claude/GPT 7d")

        XCTAssertEqual(CockpitFormatters.agyBucketDisplayLabel(group: "Gemini Models", window: "weekly"), "Gemini Weekly")
        XCTAssertEqual(CockpitFormatters.agyBucketDisplayLabel(group: "Gemini Models", window: "5h"), "Gemini 5h burst")
        XCTAssertEqual(CockpitFormatters.agyBucketDisplayLabel(group: "Claude and GPT models", window: "weekly"), "Claude/GPT 7d")
        XCTAssertEqual(CockpitFormatters.agyBucketDisplayLabel(group: "Claude and GPT models", window: "5h"), "Claude/GPT 5h")

        let g7d = AgyQuotaBucketView(id: "g-w", group: "Gemini Models", window: "weekly", remainingPct: 51, resetIso: nil)
        let g5h = AgyQuotaBucketView(id: "g-5", group: "Gemini Models", window: "5h", remainingPct: 91, resetIso: nil)
        let c7d = AgyQuotaBucketView(id: "c-w", group: "Claude and GPT models", window: "weekly", remainingPct: 100, resetIso: nil)
        let c5h = AgyQuotaBucketView(id: "c-5", group: "Claude and GPT models", window: "5h", remainingPct: 100, resetIso: nil)
        XCTAssertLessThan(CockpitFormatters.agyBucketSortOrder(g7d), CockpitFormatters.agyBucketSortOrder(g5h))
        XCTAssertLessThan(CockpitFormatters.agyBucketSortOrder(g5h), CockpitFormatters.agyBucketSortOrder(c7d))
        XCTAssertLessThan(CockpitFormatters.agyBucketSortOrder(c7d), CockpitFormatters.agyBucketSortOrder(c5h))

        XCTAssertEqual(CockpitFormatters.parseUtcWallSeconds("1970-01-01T00:00:00Z"), 0)
        XCTAssertEqual(CockpitFormatters.parseUtcWallSeconds("2026-12-21T07:31:09Z"), 1_797_838_269)
        XCTAssertEqual(CockpitFormatters.parseUtcWallSeconds("2026-12-15 10:15:55.435720+00"), 1_797_329_755)
        XCTAssertNil(CockpitFormatters.parseUtcWallSeconds("not-a-date"))
        XCTAssertNil(CockpitFormatters.parseUtcWallSeconds("2026-13-01T00:00:00Z"))
        XCTAssertNil(CockpitFormatters.parseUtcWallSeconds("2026-12-15T10:15:55+05:30"))

        let nowWall: Int64 = 1_797_333_294 // 2026-12-15T11:14:54Z
        XCTAssertEqual(
            CockpitFormatters.resetCountdownShort(resetIso: "2026-12-21T07:31:09Z", nowWallS: nowWall),
            "5d 20h"
        )
        XCTAssertEqual(
            CockpitFormatters.resetCountdownShort(resetIso: "2026-12-15T14:47:14Z", nowWallS: nowWall),
            "3h 32m"
        )
        XCTAssertEqual(
            CockpitFormatters.resetCountdownShort(resetIso: "2026-12-15T11:56:54Z", nowWallS: nowWall),
            "42m"
        )
        XCTAssertEqual(
            CockpitFormatters.resetCountdownShort(resetIso: "2026-12-15T10:00:00Z", nowWallS: nowWall),
            "soon"
        )
        XCTAssertNil(CockpitFormatters.resetCountdownShort(resetIso: nil, nowWallS: nowWall))

        XCTAssertEqual(CockpitFormatters.invoiceMonthLabel("202612"), "Dec 2026")
        XCTAssertEqual(CockpitFormatters.invoiceMonthLabel("bad"), "bad")

        for gid in ["G9", "G10", "G12"] {
            let info = CockpitFormatters.gatePlainInfo(gid)
            XCTAssertTrue(info.isMacLocal)
            XCTAssertFalse(info.title.isEmpty)
            XCTAssertFalse(info.purpose.isEmpty)
        }
        for gid in ["G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G11"] {
            let info = CockpitFormatters.gatePlainInfo(gid)
            XCTAssertFalse(info.isMacLocal)
            XCTAssertFalse(info.title.isEmpty)
            XCTAssertFalse(info.purpose.isEmpty)
        }

        XCTAssertEqual(HudTab.overview.label, "Usage")
        XCTAssertEqual(HudTab.services.label, "Services")
        XCTAssertEqual(HudTab.gates.label, "Checks")

        XCTAssertEqual(CockpitFormatters.serviceShortName("MLX Local (T0)"), "MLX Local")
        XCTAssertEqual(CockpitFormatters.serviceShortName("Prometheus"), "Prometheus")
        XCTAssertEqual(CockpitFormatters.serviceShortName("  LiteLLM Proxy  "), "LiteLLM Proxy")
        XCTAssertEqual(CockpitFormatters.serviceShortName("(internal)"), "(internal)")

        XCTAssertEqual(CockpitFormatters.serviceShortPort("127.0.0.1:18128/v1/models"), ":18128")
        XCTAssertEqual(CockpitFormatters.serviceShortPort("http://127.0.0.1:4001/health"), ":4001")
        XCTAssertEqual(CockpitFormatters.serviceShortPort("localhost"), "localhost")

        XCTAssertEqual(CockpitFormatters.cuRate(12_880), "12.9 CU/h")
        XCTAssertEqual(CockpitFormatters.cuRate(100_000), "100 CU/h")
        XCTAssertEqual(CockpitFormatters.cuWholeOrTenth(750_000), "750")
        XCTAssertEqual(CockpitFormatters.cuWholeOrTenth(12_880), "12.9")
        XCTAssertEqual(CockpitFormatters.cuCompactSplit(1_400_000), "1.4k")
        XCTAssertEqual(CockpitFormatters.cuCompactSplit(1_000_000), "1.0k")
        XCTAssertEqual(CockpitFormatters.cuCompactSplit(999_500), "1.0k")
        XCTAssertEqual(CockpitFormatters.cuCompactSplit(750_000), "750")
        XCTAssertEqual(CockpitFormatters.cuCompactSplit(84_500), "84.5")

        XCTAssertEqual(CockpitFormatters.gateShortTopic("G10"), "sqlite_vec")
        XCTAssertEqual(CockpitFormatters.commaInt(29_000), "29,000")
    }

    func testPrimaryAgyFiveHourPctFallbackParsesWithoutRegex() throws {
        func snapshotWithLabel(_ label: String) -> CockpitSnapshot {
            CockpitSnapshot(
                snapshotSeq: 1,
                capturedWallS: 1_797_000_000,
                ledgerAgeS: 5,
                daemonConnected: true,
                reconciliationPending: false,
                admissionState: .hold,
                admissionReason: "hold",
                macBindingStatus: "Loopback only",
                colabSocketEvidence: .unknown,
                colabSocketDetail: "",
                activeLeases: [],
                combinedRateMcuH: 0,
                maxCombinedRateMcuH: 18_000,
                outboxPending: [],
                settlement: SettlementStatusView(label: "Clear", cooldownRemainingS: nil, awaitingBalanceRefresh: false),
                allowances: AllowanceSummaryView(
                    colabBalanceRecorded: false,
                    colabAvailableMcu: 1_000_000,
                    colabActiveCapMcu: 920_000,
                    colabFloorMcu: 80_000,
                    colabDay83Unlocked: false,
                    oldestTrancheAgeDays: 1,
                    gcpSpentUusd: 0,
                    gcpActiveCapUusd: 36_000_000,
                    gcpHourlyUusd: 0,
                    gcpHourlyStopUusd: 500_000,
                    flowVideoUsed: 0,
                    flowVideoCap: 9_500,
                    flowMusicUsed: 0,
                    flowMusicCap: 29_000,
                    codingWindowLabel: label,
                    julesDeadlineNote: nil
                ),
                owners: [],
                gates: [],
                benchReceipts: [],
                doctor: DoctorReport(checkedWallS: 1_797_000_000, allPassed: true, macLoopbackOk: true, checks: []),
                recentEvents: [],
                agyQuota: nil
            )
        }

        XCTAssertEqual(SafetyEngine.primaryAgyFiveHourPct(snapshot: snapshotWithLabel("Gemini 17% 5h · 72% 7d")), 17)
        XCTAssertEqual(SafetyEngine.primaryAgyFiveHourPct(snapshot: snapshotWithLabel("Gemini 8%5h")), 8)
        XCTAssertEqual(SafetyEngine.primaryAgyFiveHourPct(snapshot: snapshotWithLabel("72% 7d · 14% 5h")), 14)
        XCTAssertEqual(SafetyEngine.primaryAgyFiveHourPct(snapshot: snapshotWithLabel("100% 5h")), 100)
        XCTAssertNil(SafetyEngine.primaryAgyFiveHourPct(snapshot: snapshotWithLabel("unavailable")))
    }

    func testApproveGceBuildCanonicalHashMatchesRust() throws {
        let spec = GceBuildSpec(
            profile_id: "per",
            owner_id: "RedOrca",
            project_id: "my-ai-searcher-1681174227601",
            zone: "us-central1-a",
            machine_type: "e2-standard-8",
            provisioning_model: .standard,
            disk_size_gb: 60,
            vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64",
            service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com",
            network: "global/networks/default",
            bootstrap_sha256: String(repeating: "a", count: 64),
            bundle_gcs_uri: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/b1.tar.gz",
            bundle_generation: "1700000000001",
            bundle_sha256: String(repeating: "b", count: 64),
            output_gcs_prefix: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds",
            sleep_policy: .stopOnSleep
        )
        let req = PublicIpcRequest.approveGceBuild(
            GceApprovalRequest(
                spec: spec,
                max_ttl_s: 3_600,
                max_reservation_uusd: 341_250,
                expires_wall_s: 1_797_000_900
            )
        )
        XCTAssertEqual(
            try req.canonicalRequestHash(),
            "a68020025fbd9b1883d1978d069c20ad1b88e4e2238c27e74f33830e581751f6"
        )

        let status = GceStatusView(
            gce_leases: [
                GceLeaseView(
                    lease_id: "gce-1", profile_id: "per", owner_id: "RedOrca", build_id: "b1",
                    instance_name: "redorca-iso-b1", numeric_instance_id: "777",
                    project_id: "my-ai-searcher-1681174227601", zone: "us-central1-a",
                    machine_type: "e2-standard-8", disk_size_gb: 60, state: .running,
                    sleep_policy: .stopOnSleep, hourly_rate_uusd: 315_000,
                    reserved_uusd: 341_250, settled_uusd: nil, ttl_s: 3_600, tail_s: 300,
                    created_wall_s: 1_797_000_000, deadline_wall_s: 1_797_003_600,
                    stop_requested_wall_s: nil, release_confirmed_wall_s: nil,
                    output_manifest_uri: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds/b1/manifest.json",
                    last_error: nil
                )
            ],
            pending_gce_approvals: [
                GceApprovalSummaryView(
                    approval_id: "gce-app-1", profile_id: "per", owner_id: "RedOrca",
                    project_id: "my-ai-searcher-1681174227601", zone: "us-central1-a",
                    machine_type: "e2-standard-8",
                    bundle_sha256: String(repeating: "b", count: 64),
                    bootstrap_sha256: String(repeating: "a", count: 64),
                    max_ttl_s: 3_600, max_reservation_uusd: 341_250,
                    expires_wall_s: 1_797_000_900, consumed_by_lease_id: nil
                )
            ],
            open_count: 1
        )
        let encoded = try JSONEncoder().encode(status)
        let decoded = try JSONDecoder().decode(GceStatusView.self, from: encoded)
        XCTAssertEqual(decoded, status)
    }
}

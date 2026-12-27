import AppKit
import SwiftUI
import XCTest

@testable import UltraCockpit
@testable import UltraCockpitCore

/// The control paths of the real `CockpitStore` against `StandInDaemon`, and the text of each
/// Touch ID prompt. No test shows a prompt or opens the socket of the installed daemon.
@MainActor
final class CockpitStoreControlTests: XCTestCase {
    private let fixtures = MatrixFixtures()
    private let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

    // MARK: - Touch ID prompt text

    func testTouchIdPromptNamesTheValuesOfEachGatedRequest() throws {
        let gated: [(PublicIpcRequest, String)] = [
            (
                .approveRuntime(runtimeApproval(.interactiveCompute, .keepRunning, ttl: 1_800)),
                "approve one L4 runtime for account per, owner ultra-cockpit: Interactive compute, "
                    + "at most 30 min (1800 s) and 7.443 CU. Risk: it keeps running while Mac sleeps."
            ),
            (
                .approveRuntime(
                    RuntimeApprovalRequest(
                        profile_id: "lsc", owner_id: "TPSExperiments",
                        hardware_key: MatrixFixtures.tpu, workload: .unattendedExecution,
                        sleep_policy: .stopOnSleep, max_ttl_s: 90, max_reservation_mcu: 500,
                        expires_wall_s: fixtures.now + 900)),
                "approve one TPU V5E1 runtime for account lsc, owner TPSExperiments: "
                    + "Unattended execution, at most 1 min 30 s (90 s) and 0.500 CU. "
                    + "It stops when the Mac sleeps."
            ),
            (
                .approveCalibration(
                    CalibrationApprovalRequest(
                        profile_id: "lsc", owner_id: "ultra-cockpit",
                        hardware_key: MatrixFixtures.l4, diagnostic_sha256: sha,
                        max_ttl_s: 1_200, max_reservation_mcu: 33_000,
                        expires_wall_s: fixtures.now + 900)),
                "approve one L4 calibration for account lsc, owner ultra-cockpit: "
                    + "at most 20 min (1200 s) and 33.000 CU, diagnostic 0123456789ab"
            ),
            (
                .startCalibration(
                    StartCalibrationRequest(
                        approval_id: "appr-1", profile_id: "per", ttl_s: 45,
                        diagnostic_sha256: sha)),
                "start calibration appr-1 for account per, 45 s, diagnostic 0123456789ab"
            ),
            (
                .clearReconciliation(ClearReconciliationRequest(note: "compared with Colab")),
                "clear the reconciliation hold: compared with Colab"
            ),
            (
                .confirmAmbiguousAbsent(
                    ConfirmAmbiguousAbsentRequest(lease_id: "lease-1", note: "checked the console")),
                "confirm that the runtime of lease lease-1 does not exist: checked the console"
            ),
            (
                .clearUnresolvedHold(
                    ClearUnresolvedHoldRequest(settlement_id: "set-1", note: "no charge in Colab")),
                "close the unresolved charge set-1: no charge in Colab"
            ),
            (
                .upsertAccount(
                    AccountUpsertRequest(
                        profile_id: "lsc", alias: "LSC", short_code: "LSC", colab_auth: "oauth",
                        keychain_service: "ultra-cockpit.colab", keychain_account: "lsc",
                        gcp_project_id: nil, bq_billing_table: nil, gcloud_config: nil,
                        adc_credentials_path: nil, enabled: false)),
                "save account lsc (LSC), disabled, with Keychain item ultra-cockpit.colab/lsc"
            ),
        ]
        for (request, expected) in gated {
            XCTAssertEqual(try HumanAuthBridge.reason(for: request), expected)
        }
        XCTAssertEqual(
            Set(gated.map { Self.name(of: $0.0) }),
            [
                "approveRuntime", "approveCalibration", "startCalibration", "clearReconciliation",
                "confirmAmbiguousAbsent", "clearUnresolvedHold", "upsertAccount",
            ])
    }

    func testGceApprovalShowsTheAccountAndProject() throws {
        let spec = GceBuildSpec(
            profile_id: "lsc", owner_id: "build", project_id: "fixture-project", zone: "zone-a",
            machine_type: "e2-standard-8", provisioning_model: .standard, disk_size_gb: 60,
            vm_image: "image", service_account: "fixture", network: "network", bootstrap_sha256: sha,
            bundle_gcs_uri: "gs://fixture/test", bundle_generation: "1", bundle_sha256: sha,
            output_gcs_prefix: "gs://fixture/out", sleep_policy: .stopOnSleep)
        let prompt = try HumanAuthBridge.reason(for: .approveGceBuild(
            GceApprovalRequest(spec: spec, max_ttl_s: 600, max_reservation_uusd: 500_000, expires_wall_s: 100)))
        XCTAssertTrue(prompt.contains("account lsc"))
        XCTAssertTrue(prompt.contains("project fixture-project"))
    }

    func testStopsDisconnectAndUngatedRequestsNeverAskForTouchId() {
        let ungated: [PublicIpcRequest] = [
            // Tier 1: a stop must never wait for a prompt.
            .stopSelected(StopSelectedRequest(lease_ids: ["lease-1"], reason: "r")),
            .stopAllConfirmed(StopAllConfirmedRequest(expected_lease_ids: ["lease-1"], reason: "r")),
            .disconnect(DisconnectRequest(lease_id: "lease-1", connection_id: nil)),
            // Signed client.
            .requestRuntime(launch(approvalId: "appr-1")),
            .connectRuntime(ConnectRuntimeRequest(lease_id: "lease-1")),
            .setActiveAgyAccount(SetActiveAgyAccountRequest(profile_id: "per")),
            .recordGcpSpend(
                RecordGcpSpendRequest(
                    account_id: nil, owner_id: "o", project_id: "p", route: "r", cost_uusd: 1)),
            .recordFlowUsage(
                RecordFlowUsageRequest(owner_id: "o", video_delta: 1, music_delta: 0, note: "n")),
            .triggerReconcile,
            .syncTelemetry,
            .syncTelemetryWait,
            .refreshColab,
            .refreshColabAccount(RefreshColabAccountRequest(profile_id: "per")),
            .runLocalProbes,
            // Reads.
            .ping,
            .getSnapshot,
            .subscribe(SubscribeRequest(since_seq: 0)),
            .runDoctor,
            .search(SearchRequest(query: "q", limit: 1)),
        ]
        for request in ungated {
            XCTAssertThrowsError(try HumanAuthBridge.reason(for: request), Self.name(of: request)) {
                guard case HumanAuthError.notHumanGated = $0 else {
                    return XCTFail("\(Self.name(of: request)) gave \($0)")
                }
            }
        }
        // 26 request cases, of which 7 are human-gated.
        XCTAssertEqual(Set(ungated.map { Self.name(of: $0) }).count, 19)
    }

    /// No `default`: a new request case stops the build here.
    private static func name(of request: PublicIpcRequest) -> String {
        switch request {
        case .stopSelected: "stopSelected"
        case .stopAllConfirmed: "stopAllConfirmed"
        case .disconnect: "disconnect"
        case .approveRuntime: "approveRuntime"
        case .approveCalibration: "approveCalibration"
        case .startCalibration: "startCalibration"
        case .clearReconciliation: "clearReconciliation"
        case .confirmAmbiguousAbsent: "confirmAmbiguousAbsent"
        case .clearUnresolvedHold: "clearUnresolvedHold"
        case .upsertAccount: "upsertAccount"
        case .requestRuntime: "requestRuntime"
        case .connectRuntime: "connectRuntime"
        case .setActiveAgyAccount: "setActiveAgyAccount"
        case .recordGcpSpend: "recordGcpSpend"
        case .recordFlowUsage: "recordFlowUsage"
        case .triggerReconcile: "triggerReconcile"
        case .syncTelemetry: "syncTelemetry"
        case .syncTelemetryWait: "syncTelemetryWait"
        case .refreshColab: "refreshColab"
        case .refreshColabAccount: "refreshColabAccount"
        case .ping: "ping"
        case .getSnapshot: "getSnapshot"
        case .subscribe: "subscribe"
        case .runDoctor: "runDoctor"
        case .runLocalProbes: "runLocalProbes"
        case .runGateVerifiers: "runGateVerifiers"
        case .search: "search"
        case .approveGceBuild: "approveGceBuild"
        case .requestGceBuild: "requestGceBuild"
        case .stopGceBuilds: "stopGceBuilds"
        case .getGceStatus: "getGceStatus"
        }
    }

    // MARK: - Daemon restart

    func testNewDaemonInstanceInTheStatusPageDropsTheStateOfTheOldDaemon() async throws {
        let snapshot = oneLeaseSnapshot(sequence: 812)
        let (daemon, store) = try await connected(snapshot, instanceId: 0xA11CE)
        defer { close(daemon, store) }
        try await fill(daemon, store)

        // The same instance keeps the state.
        daemon.reply("RunDoctor", payload: try StandInDaemon.snapshotPayload(oneLeaseSnapshot(sequence: 813)))
        store.runDoctor()
        try await wait("the doctor snapshot arrives") { store.snapshot?.snapshotSeq == 813 }
        XCTAssertEqual(store.activeConnectionsByLeaseId.count, 1)
        XCTAssertEqual(store.issuedRuntimeApprovals.count, 1)
        XCTAssertNotNil(store.lastAdmission)

        // Another daemon wrote the page. The store sees it when the old socket closes.
        try daemon.writeStatusPage(snapshotSeq: 1, capturedWallS: fixtures.now, instanceId: 0xB0B)
        daemon.stop()
        try await wait("the store sees the closed socket") { !store.daemonConnected }

        XCTAssertNil(store.snapshot)
        XCTAssertEqual(store.activeConnectionsByLeaseId, [:])
        XCTAssertEqual(store.issuedRuntimeApprovals, [:])
        XCTAssertNil(store.lastAdmission)
    }

    func testOldApprovalReplyCannotRestoreStateAfterADaemonRestart() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 20))
        defer { close(daemon, store) }
        let approval = fixtures.approval(
            "old", kind: .runtime, owner: "ultra-cockpit", ttl: 600, ceiling: 7_443)
        let summary = String(decoding: try JSONEncoder().encode(approval), as: UTF8.self)
        let gate = daemon.enqueueHeldReply("ApproveRuntime", payload: "{\"ApprovalIssued\":\(summary)}")
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            HumanAuthProof(policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                           authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }
        let request = runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 600)
        let task = Task { await store.approveRuntime(request) }
        try await wait("approval reaches original daemon") { !daemon.received("ApproveRuntime").isEmpty }
        try daemon.writeStatusPage(snapshotSeq: 1, capturedWallS: fixtures.now, instanceId: 0xAAA)
        try daemon.push(oneLeaseSnapshot(sequence: 1))
        try await wait("new daemon responds") { store.snapshot?.snapshotSeq == 1 }
        gate.signal()
        let result = await task.value
        XCTAssertFalse(result.ok)
        XCTAssertTrue(store.issuedRuntimeApprovals.isEmpty)
    }

    func testAProfileCannotBorrowAnotherAccountsBalanceOrReadingAge() throws {
        let profiles = fixtures.accounts()
        let other = try XCTUnwrap(profiles.last?.monitor)
        let mixed = AccountSnapshotView(profile: profiles[0].profile, monitor: other)
        let snapshot = fixtures.snapshot(accounts: [mixed])
        let estimate = SafetyEngine.estimateLaunch(
            snapshot: snapshot, profileId: "per", ownerId: "ultra-cockpit",
            rateMcuH: 2_977, ttlS: 600, nowWallS: fixtures.now)
        XCTAssertNil(estimate.balanceMcu)
        XCTAssertNil(estimate.postAdmissionMcu)
        XCTAssertNil(SafetyEngine.knownLedgerAgeS(snapshot: snapshot, accountId: "per", nowWallS: fixtures.now))
        XCTAssertNil(SafetyEngine.knownLedgerAgeS(
            snapshot: fixtures.snapshot(), accountId: "removed", nowWallS: fixtures.now))
    }

    func testOnlyEnabledProfileUsesItsOwnCachedQuotaAndSpend() async throws {
        let lsc = try XCTUnwrap(fixtures.accounts().last)
        let (daemon, store) = try await connected(fixtures.snapshot(accounts: [lsc]))
        defer { close(daemon, store) }
        XCTAssertTrue(store.accountScopeOptions.isEmpty)
        XCTAssertEqual(store.displayedAccount?.profile.profileId, "lsc")
        XCTAssertEqual(store.scopedAgyQuota, lsc.agy?.quota)
        XCTAssertFalse(store.agyIsLiveForScope)
        XCTAssertTrue(store.agyScopeTag.hasPrefix("Inactive"))
        XCTAssertEqual(store.scopedGcpSpentUusd, lsc.gcpSpentUusd)
        XCTAssertNil(store.scopedGcpBilling)
    }

    func testLastProfileRemovalClearsTheSavedChoice() async throws {
        let (daemon, store) = try await connected(fixtures.snapshot(sequence: 1))
        defer { close(daemon, store) }
        store.selectedAccountId = "lsc"
        try daemon.push(fixtures.snapshot(sequence: 2, accounts: []))
        try await wait("no profiles") { store.snapshot?.snapshotSeq == 2 }
        XCTAssertNil(store.selectedAccountId)
        XCTAssertNil(store.selectedAccount)
    }

    func testLateRefreshDoesNotRestoreAnotherDaemonsProfiles() async throws {
        let old = fixtures.snapshot(sequence: 100)
        let (daemon, store) = try await connected(old)
        defer { close(daemon, store) }
        store.selectedAccountId = "lsc"
        let gate = daemon.enqueueHeldReply(
            "RefreshColabAccount", payload: try StandInDaemon.snapshotPayload(old))
        store.syncTelemetry(colabOnly: true)
        try await wait("refresh reaches the old daemon") { !daemon.received("RefreshColabAccount").isEmpty }
        try daemon.writeStatusPage(snapshotSeq: 1, capturedWallS: fixtures.now, instanceId: 0xB0B)
        try daemon.push(fixtures.snapshot(sequence: 1, accounts: [fixtures.accounts()[0]]))
        try await wait("new profiles arrive") { store.snapshot?.snapshotSeq == 1 }
        gate.signal()
        try await wait("late refresh ends") { !store.isBusyAction }
        XCTAssertEqual(store.snapshot?.snapshotSeq, 1)
        XCTAssertEqual(store.enabledAccounts.map(\.id), ["per"])
    }

    func testAccountSwitchAndReturnDuringApprovalRequiresNewReview() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        store.selectedAccountId = "per"
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            await MainActor.run {
                store.selectedAccountId = "lsc"
                store.selectedAccountId = "per"
            }
            return HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }
        defer { store.authorizerForTesting = nil }
        let result = await store.approveRuntime(runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 600))
        XCTAssertFalse(result.ok)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
    }

    func testIdentityMismatchDuringApprovalStopsBeforeDispatch() async throws {
        let (daemon, store) = try await connected(fixtures.snapshot(sequence: 1))
        defer { close(daemon, store) }
        let accounts = fixtures.accounts()
        let mixed = AccountSnapshotView(profile: accounts[0].profile, monitor: accounts[1].monitor)
        let changed = fixtures.snapshot(sequence: 2, accounts: [mixed, accounts[1]])
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            try daemon.push(changed)
            try await self.wait("changed identity arrives") { store.snapshot?.snapshotSeq == 2 }
            return HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }
        defer { store.authorizerForTesting = nil }
        let result = await store.approveRuntime(runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 600))
        XCTAssertFalse(result.ok)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
    }

    func testAddAccountCannotReplaceAProfileOrReuseItsShortCode() async throws {
        let (daemon, store) = try await connected(fixtures.snapshot(sequence: 1))
        defer { close(daemon, store) }
        store.authorizerForTesting = { _ in
            XCTFail("An existing ID or short code must fail before authentication")
            throw HumanAuthError.notHumanGated
        }
        for (id, code) in [("per", "NEW"), ("new", "LSC")] {
            let result = await store.upsertAccount(AccountUpsertRequest(
                profile_id: id, alias: "New", short_code: code, colab_auth: "oauth",
                keychain_service: "test", keychain_account: id, gcp_project_id: nil,
                bq_billing_table: nil, gcloud_config: nil, adc_credentials_path: nil, enabled: true))
            XCTAssertFalse(result.ok)
        }
        XCTAssertTrue(daemon.received("UpsertAccount").isEmpty)
    }

    func testHiddenPanelCannotOverwriteANewProfileDuringAuthorization() async throws {
        let initial = fixtures.snapshot(sequence: 1, accounts: [fixtures.accounts()[0]])
        let (daemon, store) = try await connected(initial)
        defer { close(daemon, store) }
        let newProfiles = fixtures.snapshot(sequence: 2, alert: "Second profile arrived")
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            await MainActor.run { store.isPanelVisible = false }
            try daemon.push(newProfiles)
            try await self.wait("hidden update") { store.persistentStopAlert == "Second profile arrived" }
            return HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }
        defer { store.authorizerForTesting = nil }
        let result = await store.upsertAccount(AccountUpsertRequest(
            profile_id: "lsc", alias: "New", short_code: "NEW", colab_auth: "oauth",
            keychain_service: "test", keychain_account: "lsc", gcp_project_id: nil,
            bq_billing_table: nil, gcloud_config: nil, adc_credentials_path: nil, enabled: true))
        XCTAssertEqual(store.snapshot?.snapshotSeq, 1, "The hidden surface must keep its old data")
        XCTAssertFalse(result.ok)
        XCTAssertTrue(daemon.received("UpsertAccount").isEmpty)
    }

    func testBadGceStopReplyReloadsStatusBeforeReturning() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        daemon.reply("GetGceStatus", payload: Self.emptyGce)
        await store.refreshGceStatus()
        let count = daemon.received("GetGceStatus").count
        daemon.reply("StopGceBuilds", payload: "{")
        let result = await store.stopGceBuilds(leaseIds: ["gce-1"], reason: "test")
        XCTAssertFalse(result.ok)
        XCTAssertEqual(daemon.received("GetGceStatus").count, count + 1)
        XCTAssertNotNil(store.gceStatus)
        XCTAssertTrue(store.canConfirmStopAll)
    }

    func testJoinedGceStatusIsVisibleWhenEachCallerReturns() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        await store.refreshGceStatus()
        let count = daemon.received("GetGceStatus").count
        let gate = daemon.enqueueHeldReply("GetGceStatus", payload: Self.emptyGce)
        let first = Task { await store.refreshGceStatus() }
        try await wait("status request") { daemon.received("GetGceStatus").count > count }
        // The main actor releases the reply only after this caller joins the first.
        Task { @MainActor in gate.signal() }
        let status = await store.refreshGceStatus()
        XCTAssertNotNil(status)
        XCTAssertEqual(store.gceStatus, status)
        _ = await first.value
        XCTAssertEqual(daemon.received("GetGceStatus").count, count + 1)
    }

    func testReopeningNeedsAFreshGceListBeforeStopAll() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        daemon.reply("GetGceStatus", payload: Self.emptyGce)
        _ = await store.refreshGceStatus()
        XCTAssertTrue(store.canConfirmStopAll)
        store.isPanelVisible = false
        let gate = daemon.enqueueHeldReply("GetGceStatus", payload: Self.emptyGce)
        store.isPanelVisible = true
        XCTAssertFalse(store.canConfirmStopAll)
        gate.signal()
        try await wait("new GCE list arrives") { store.canConfirmStopAll }
    }

    // MARK: - Tier 1 never waits

    func testStopAllChecksTheReviewedSetAtDispatchAcrossAccounts() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        let id = MatrixFixtures.activeLease
        daemon.reply("StopAllConfirmed", payload: stopAccepted([id]))
        XCTAssertNil(store.gceStatus)
        store.stopAllConfirmed(expectedLeaseIds: [id], reason: "no GCE observation")
        try await wait("first action settled") { !store.isStoppingAction }
        XCTAssertTrue(daemon.received("StopAllConfirmed").isEmpty)

        daemon.reply("GetGceStatus", payload: Self.emptyGce)
        _ = await store.refreshGceStatus()
        store.selectedAccountId = "per"
        let second = MatrixFixtures.tpuLease
        try daemon.push(fixtures.snapshot(sequence: 2, leases: [
            fixtures.lease(id, state: .active),
            fixtures.lease(second, state: .active, profile: "lsc")
        ]))
        try await wait("new lease arrives") { store.snapshot?.snapshotSeq == 2 }
        store.stopAllConfirmed(expectedLeaseIds: [id], reason: "stale confirmation")
        try await wait("second action settled") { !store.isStoppingAction }
        XCTAssertTrue(daemon.received("StopAllConfirmed").isEmpty)
        daemon.reply("StopAllConfirmed", payload: stopAccepted([id, second]))
        store.stopAllConfirmed(expectedLeaseIds: [id, second], reason: "reviewed both accounts")
        try await wait("stop reaches daemon") { !store.isStoppingAction }
        XCTAssertEqual(daemon.received("StopAllConfirmed").count, 1)
        XCTAssertEqual(daemon.received("StopAllConfirmed").first?["expected_lease_ids"] as? [String],
                       [id, second].sorted())
    }

    private static let emptyGce = #"{"GceStatus":{"gce_leases":[],"pending_gce_approvals":[],"open_count":0}}"#

    func testStopsSucceedWhileASlowSyncIsStillInFlight() async throws {
        let lease = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 812))
        defer { close(daemon, store) }
        daemon.reply("ConnectRuntime", payload: connectionReady)
        await store.connectRuntime(leaseId: lease.lease_id)
        XCTAssertNotNil(store.activeConnectionsByLeaseId[lease.lease_id])

        daemon.reply("GetGceStatus", payload: Self.emptyGce)
        _ = await store.refreshGceStatus()
        daemon.hold("SyncTelemetryWait")
        daemon.reply("StopSelected", payload: stopAccepted([lease.lease_id]))
        daemon.reply("StopAllConfirmed", payload: stopAccepted([lease.lease_id]))
        store.syncTelemetry()
        try await wait("the sync reaches the daemon") { !daemon.received("SyncTelemetryWait").isEmpty }
        XCTAssertTrue(store.isBusyAction)

        store.stopSelected(leaseIds: [lease.lease_id], reason: "test")
        try await wait("the stop is answered") { !store.isStoppingAction }
        XCTAssertTrue(store.isBusyAction, "the sync must still be in flight")
        XCTAssertEqual(store.statusBanner, "Stop requested · 1 lease(s)")
        XCTAssertNil(store.persistentStopAlert)
        XCTAssertNil(store.activeConnectionsByLeaseId[lease.lease_id])
        XCTAssertEqual(
            daemon.received("StopSelected").first?["lease_ids"] as? [String], [lease.lease_id])

        store.statusBanner = nil
        store.stopAllConfirmed(expectedLeaseIds: [lease.lease_id], reason: "test")
        try await wait("Stop All is answered") { !store.isStoppingAction }
        XCTAssertTrue(store.isBusyAction)
        XCTAssertEqual(store.statusBanner, "Stop requested · 1 lease(s)")
        XCTAssertNil(store.persistentStopAlert)
        XCTAssertEqual(
            daemon.received("StopAllConfirmed").first?["expected_lease_ids"] as? [String],
            [lease.lease_id])

        daemon.release("SyncTelemetryWait")
        try await wait("the sync ends") { !store.isBusyAction }
    }

    // MARK: - Persistent stop alert

    func testRefusedStopStaysThroughCleanSnapshotsUntilTheStopIsRecorded() async throws {
        let id = MatrixFixtures.activeLease
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 812))
        defer { close(daemon, store) }
        daemon.reply(
            "StopSelected",
            payload: "{\"Error\":{\"code\":\"rejected\",\"message\":\"the lease is not open\"}}")

        store.stopSelected(leaseIds: [id], reason: "test")
        try await wait("the refusal arrives") { store.persistentStopAlert != nil }
        let refusal = "Stop refused for \(id). rejected: the lease is not open"
        XCTAssertEqual(store.persistentStopAlert, refusal)

        for sequence in [813, 814] as [UInt64] {
            try daemon.push(oneLeaseSnapshot(sequence: sequence))
            try await wait("snapshot \(sequence)") { store.snapshot?.snapshotSeq == sequence }
            XCTAssertEqual(store.persistentStopAlert, refusal)
        }

        // The ledger now holds a stop for the lease, so the condition ended.
        try daemon.push(
            fixtures.snapshot(
                sequence: 815,
                leases: [fixtures.lease(id, state: .stopRequested, stopAgo: 5)]))
        try await wait("snapshot 815") { store.snapshot?.snapshotSeq == 815 }
        XCTAssertNil(store.persistentStopAlert)
    }

    func testFailedStopStaysUntilTheOperatorDismissesIt() async throws {
        let id = MatrixFixtures.activeLease
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 812))
        defer { close(daemon, store) }

        // The stand-in answers `Ack`, which is not a stop result.
        store.stopSelected(leaseIds: [id], reason: "test")
        try await wait("the failure arrives") { store.persistentStopAlert != nil }
        let failure = "Stop result unknown for \(id): unexpected reply."
        XCTAssertEqual(store.persistentStopAlert, failure)

        try daemon.push(oneLeaseSnapshot(sequence: 813))
        try await wait("snapshot 813") { store.snapshot?.snapshotSeq == 813 }
        XCTAssertEqual(store.persistentStopAlert, failure)

        store.dismissStopAlert()
        XCTAssertNil(store.persistentStopAlert)
        try daemon.push(oneLeaseSnapshot(sequence: 814))
        try await wait("snapshot 814") { store.snapshot?.snapshotSeq == 814 }
        XCTAssertNil(store.persistentStopAlert)
    }

    // MARK: - HUD and window limits

    func testHudAndPinnedPanelStayInsideTheVisibleScreen() {
        XCTAssertEqual(HudMetrics.maxHeight(visibleScreenHeight: 875), 700)
        XCTAssertEqual(HudMetrics.maxHeight(visibleScreenHeight: 640), 632)
        XCTAssertEqual(HudMetrics.maxHeight(visibleScreenHeight: 100), 320)

        let visible = NSRect(x: 0, y: 0, width: 1_440, height: 640)
        // A canvas taller than the screen shrinks, and its top comes down to the screen.
        let tall = NSRect(x: 100, y: -20, width: 408, height: 760)
        XCTAssertEqual(
            AppDelegate.pinnedPanelFrame(tall, contentHeight: 600, visible: visible),
            NSRect(x: 100, y: 0, width: 408, height: 640))
        // A panel dragged low moves up until its content shows.
        let low = NSRect(x: 100, y: -500, width: 408, height: 640)
        XCTAssertEqual(
            AppDelegate.pinnedPanelFrame(low, contentHeight: 600, visible: visible),
            NSRect(x: 100, y: -40, width: 408, height: 640))
        // A panel that fits does not move.
        let fits = NSRect(x: 100, y: 0, width: 408, height: 640)
        XCTAssertEqual(AppDelegate.pinnedPanelFrame(fits, contentHeight: 500, visible: visible), fits)
    }

    /// More than the matrix shows: many released runtimes wait for settlement, with a stop alert.
    func testHudStaysWithinTheLimitWithManyRuntimesAndAStopAlert() async throws {
        let open = [
            fixtures.lease(MatrixFixtures.activeLease, state: .active),
            fixtures.lease(
                MatrixFixtures.tpuLease, state: .stopRequested, profile: "lsc",
                hardware: MatrixFixtures.tpu, stopAgo: 75),
        ]
        let released = (1...6).map { number in
            fixtures.lease(
                "lease-released-\(number)", state: .settling, profile: "lsc", stopAgo: 500,
                releaseAgo: 480)
        }
        let snapshot = fixtures.snapshot(
            accounts: fixtures.accounts(.blind, leases: 1), leases: open + released,
            alert: String(repeating: "Stop not confirmed. Check it in Google Colab. ", count: 12))
        let (daemon, store) = try await connected(snapshot)
        defer { close(daemon, store) }
        store.isPanelVisible = true
        store.statusBanner = String(repeating: "Sync failed: the daemon did not answer. ", count: 8)

        store.activeTab = .overview
        let view = CockpitPanel(store: store, initialTab: nil, onExpand: {}, onCollapse: {})
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        let window = NSWindow(
            contentRect: NSRect(x: -30_000, y: -30_000, width: 408, height: 760),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.orderFrontRegardless()
        defer { window.close() }
        func descendants(_ view: NSView) -> [NSView] {
            [view] + view.subviews.flatMap(descendants)
        }
        for limit: CGFloat in [HudMetrics.maxHeight, 480, 320] {
            store.hudMaxHeight = limit
            window.setContentSize(PanelLayout.compactSize(limit: limit))
            try await Task.sleep(for: .milliseconds(150))
            let views = descendants(host)
            let footer = try XCTUnwrap(views.compactMap { $0 as? NSSegmentedControl }
                .first { $0.label(forSegment: 0) == "Usage" })
            let frame = footer.convert(footer.bounds, to: host)
            XCTAssertTrue(host.bounds.contains(frame), "Footer \(frame) outside \(host.bounds)")
            let scrollers = views.compactMap { $0 as? NSScrollView }
            print("Panel at \(limit) pt · footer \(frame) · scrollers \(scrollers.map(\.bounds))")
            let body = try XCTUnwrap(scrollers.last, "No body at \(limit) pt")
            XCTAssertGreaterThan(body.bounds.height, 60, "The panel at \(limit) pt must still scroll.")
            XCTAssertLessThanOrEqual(host.bounds.height, limit)
        }
    }

    func testMenuBarSpeaksItsStatusAndSeverity() {
        func presentation(_ text: String, _ tone: SemanticTone) -> MenuBarPresentation {
            MenuBarPresentation(text: text, tone: tone, outlinedDot: false, layoutSignature: text)
        }
        XCTAssertEqual(StatusBarRenderer.spokenValue(presentation("12.9 CU/h", .active)), "12.9 CU/h, runtime active")
        XCTAssertEqual(StatusBarRenderer.spokenValue(presentation("SET", .warning)), "settlement cooldown, warning")
        XCTAssertEqual(
            StatusBarRenderer.spokenValue(presentation("SET 14:22", .warning)),
            "settlement cooldown 14:22, warning")
        XCTAssertEqual(StatusBarRenderer.spokenValue(presentation("BLOCK", .critical)), "BLOCK, critical")
        XCTAssertEqual(StatusBarRenderer.spokenValue(presentation("ULTRA", .muted)), "not connected")
    }

    // MARK: - Harness

    private func runtimeApproval(
        _ workload: WorkloadProfile, _ sleep: SleepPolicy, ttl: UInt64
    ) -> RuntimeApprovalRequest {
        RuntimeApprovalRequest(
            profile_id: "per", owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4,
            workload: workload, sleep_policy: sleep, max_ttl_s: ttl, max_reservation_mcu: 7_443,
            expires_wall_s: fixtures.now + 900)
    }

    private func launch(approvalId: String) -> RuntimeLeaseRequest {
        RuntimeLeaseRequest(
            profile_id: "per", owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4,
            workload: .interactiveCompute, sleep_policy: .stopOnSleep, ttl_s: 1_800, tail_s: nil,
            job_label: "interactive", approval_id: approvalId, replacing_lease_id: nil)
    }

    private func oneLeaseSnapshot(sequence: UInt64) -> CockpitSnapshot {
        fixtures.snapshot(
            sequence: sequence, accounts: fixtures.accounts(leases: 1),
            leases: [fixtures.lease(MatrixFixtures.activeLease, state: .active)])
    }

    private var connectionReady: String {
        "{\"ConnectionReady\":{\"loopback_url\":\"http://127.0.0.1:52814/s/s1\","
            + "\"local_session_id\":\"s1\"}}"
    }

    private func stopAccepted(_ leaseIds: [String]) -> String {
        let ids = leaseIds.map { "\"\($0)\"" }.joined(separator: ",")
        return "{\"StopAccepted\":{\"outcome\":\"StopRequested\",\"affected_lease_ids\":[\(ids)],"
            + "\"outbox_ids\":[1]}}"
    }

    /// A store that received `snapshot` from a new stand-in daemon.
    private func connected(
        _ snapshot: CockpitSnapshot, instanceId: UInt64 = 0x5EED_0001
    ) async throws -> (StandInDaemon, CockpitStore) {
        let daemon = try StandInDaemon()
        try daemon.snapshot(snapshot)
        try daemon.writeStatusPage(
            snapshotSeq: snapshot.snapshotSeq, capturedWallS: fixtures.now, instanceId: instanceId)
        try daemon.start()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        // Both come from UserDefaults, so an earlier test could leave another value.
        store.selectedAccountId = nil
        store.activeTab = .overview
        store.isPanelVisible = true
        store.start()
        // The first snapshot also starts a status request. Let the default reply finish
        // before a test configures the next reply or joins an existing request.
        try await wait("the first snapshot and initial status reply") {
            store.snapshot != nil && store.gceStatusUnavailable
        }
        return (daemon, store)
    }

    private func close(_ daemon: StandInDaemon, _ store: CockpitStore) {
        store.stop()
        daemon.remove()
    }

    /// Give the store a proxy, an issued approval and a launch decision.
    private func fill(_ daemon: StandInDaemon, _ store: CockpitStore) async throws {
        let approval = fixtures.approval(
            "appr-1", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800, ceiling: 7_443)
        let summary = String(decoding: try JSONEncoder().encode(approval), as: UTF8.self)
        daemon.reply("ConnectRuntime", payload: connectionReady)
        daemon.reply("ApproveRuntime", payload: "{\"ApprovalIssued\":\(summary)}")
        daemon.reply(
            "RequestRuntime",
            payload: "{\"RuntimeRejected\":{\"decision\":{\"allowed\":false,\"effective_tail_s\":960,"
                + "\"proposed_reserved_mcu\":7443,\"combined_rate_mcu_h\":5954,"
                + "\"remaining_rate_capacity_mcu_h\":12046,\"overrun_exposure_mcu\":0,"
                + "\"required_floor_mcu\":80000,\"projected_post_admission_mcu\":727614,"
                + "\"projected_worst_case_after_overrun_mcu\":728507,\"reasons\":[]}}}")
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }

        await store.connectRuntime(leaseId: MatrixFixtures.activeLease)
        await store.approveRuntime(runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 1_800))
        await store.requestRuntime(launch(approvalId: "appr-other"))
        XCTAssertEqual(store.activeConnectionsByLeaseId.count, 1)
        XCTAssertEqual(store.issuedRuntimeApprovals.count, 1)
        XCTAssertNotNil(store.lastAdmission)
    }

    func testAnotherSelectedProfileBlocksTheLaunchBeforeIPC() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        store.selectedAccountId = "lsc"
        let result = await store.requestRuntime(launch(approvalId: "per-only"))
        XCTAssertFalse(result.ok)
        XCTAssertTrue(daemon.received("RequestRuntime").isEmpty)
    }

    func testChangingScopeWhileAuthenticatingCancelsTheApproval() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }
        store.selectedAccountId = "per"
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            await MainActor.run {
                XCTAssertTrue(store.isAuthenticating)
                store.selectedAccountId = "lsc"
            }
            return HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }
        defer { store.authorizerForTesting = nil }
        let result = await store.approveRuntime(runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 600))
        XCTAssertFalse(store.isAuthenticating)
        XCTAssertFalse(result.ok)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
    }

    func testHumanAuthFinishedCallbackFiresOnApprovalSuccessAndFailure() async throws {
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 1))
        defer { close(daemon, store) }

        let approval = fixtures.approval(
            "appr-1", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800, ceiling: 7_443)
        let summary = String(decoding: try JSONEncoder().encode(approval), as: UTF8.self)
        daemon.reply("ApproveRuntime", payload: "{\"ApprovalIssued\":\(summary)}")
        daemon.reply(
            "RequestRuntime",
            payload: "{\"RuntimeRejected\":{\"decision\":{\"allowed\":false,\"effective_tail_s\":960,"
                + "\"proposed_reserved_mcu\":7443,\"combined_rate_mcu_h\":5954,"
                + "\"remaining_rate_capacity_mcu_h\":12046,\"overrun_exposure_mcu\":0,"
                + "\"required_floor_mcu\":80000,\"projected_post_admission_mcu\":727614,"
                + "\"projected_worst_case_after_overrun_mcu\":728507,\"reasons\":[]}}}")

        var callbacks = 0
        store.onHumanAuthFinished = { callbacks += 1 }
        let proofTime = fixtures.now
        store.authorizerForTesting = { request in
            HumanAuthProof(
                policy_nonce: "nonce", canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofTime, biometry_or_passcode: "passcode")
        }

        let okResult = await store.approveRuntime(
            runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 1_800))
        XCTAssertTrue(okResult.ok)
        XCTAssertEqual(callbacks, 1)

        struct Cancelled: Error {}
        store.authorizerForTesting = { _ in throw Cancelled() }
        let failedResult = await store.approveRuntime(
            runtimeApproval(.interactiveCompute, .stopOnSleep, ttl: 1_800))
        XCTAssertFalse(failedResult.ok)
        XCTAssertEqual(callbacks, 2)

        await store.requestRuntime(launch(approvalId: "appr-1"))
        XCTAssertEqual(callbacks, 2)
    }

    func testStaleGceStatusDoesNotClearFailedStopAndOlderEpochRefreshIsDiscarded() async throws {
        let gceLeaseJson = """
        {"lease_id":"gce-1","profile_id":"per","owner_id":"RedOrca","build_id":"b-1",
         "instance_name":"uc-iso-1","numeric_instance_id":"123","project_id":"p","zone":"z",
         "machine_type":"e2-standard-8","disk_size_gb":60,"state":"Running",
         "sleep_policy":"StopOnSleep","hourly_rate_uusd":315000,"reserved_uusd":341250,
         "settled_uusd":null,"ttl_s":3600,"tail_s":300,"created_wall_s":1700000000,
         "deadline_wall_s":1700003600,"stop_requested_wall_s":null,
         "release_confirmed_wall_s":null,"output_manifest_uri":"gs://b/m.json","last_error":null}
        """
        let emptyGce = "{\"GceStatus\":{\"gce_leases\":[],\"pending_gce_approvals\":[],\"open_count\":0}}"
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 10))
        defer { close(daemon, store) }

        // Populate a fresh GCE status showing no open GCE VM (stale snapshot after a later failure).
        daemon.reply("GetGceStatus", payload: emptyGce)
        let loaded = await store.refreshGceStatus()
        XCTAssertNotNil(loaded)

        // Hold the next refresh that fires after the stop failure.
        daemon.hold("GetGceStatus")
        daemon.reply("StopGceBuilds", payload: "{\"Error\":{\"code\":\"INTERNAL\",\"message\":\"boom\"}}")
        let fail = await Task { @MainActor () -> ActionResult in
            // Use detached helper so StopGceBuilds returns after recording failure while refresh waits.
            let res = await withTaskGroup(of: ActionResult?.self) { group in
                group.addTask { @MainActor in
                    await store.stopGceBuilds(leaseIds: ["gce-1"], reason: "test")
                }
                try? await Task.sleep(for: .milliseconds(50))
                // Release after checking alert survives a snapshot push while stale.
                try? daemon.push(oneLeaseSnapshot(sequence: 11))
                try? await Task.sleep(for: .milliseconds(50))
                let alertWhileStale = store.persistentStopAlert
                XCTAssertNotNil(alertWhileStale)
                daemon.release("GetGceStatus")
                return await group.next() ?? nil
            }
            return res ?? ActionResult(ok: false, message: "missing")
        }.value
        XCTAssertFalse(fail.ok)

        // Now verify an older-epoch GetGceStatus reply arriving after reconnect is discarded.
        daemon.reply("GetGceStatus", payload: "{\"GceStatus\":{\"gce_leases\":[\(gceLeaseJson)],\"pending_gce_approvals\":[],\"open_count\":1}}")
        let countBefore = daemon.received("GetGceStatus").count
        daemon.hold("GetGceStatus")
        let oldRefresh = Task { @MainActor in await store.refreshGceStatus() }
        try await wait("held GetGceStatus arrives") { daemon.received("GetGceStatus").count > countBefore }
        // Simulate daemon restart / disconnect bumping gceConnectionEpoch.
        daemon.stop()
        try await wait("disconnect clears gceStatus") { store.gceStatus == nil && store.gceStatusUnavailable }
        daemon.release("GetGceStatus")
        let staleResult = await oldRefresh.value
        XCTAssertNil(staleResult)
        XCTAssertNil(store.gceStatus)
    }

    func testPreFailureGetGceStatusRefreshCannotClearStopFailureAlert() async throws {
        let gceLeaseJson = """
        {"lease_id":"gce-1","profile_id":"per","owner_id":"RedOrca","build_id":"b-1",
         "instance_name":"uc-iso-1","numeric_instance_id":"123","project_id":"p","zone":"z",
         "machine_type":"e2-standard-8","disk_size_gb":60,"state":"Running",
         "sleep_policy":"StopOnSleep","hourly_rate_uusd":315000,"reserved_uusd":341250,
         "settled_uusd":null,"ttl_s":3600,"tail_s":300,"created_wall_s":1700000000,
         "deadline_wall_s":1700003600,"stop_requested_wall_s":null,
         "release_confirmed_wall_s":null,"output_manifest_uri":"gs://b/m.json","last_error":null}
        """
        let emptyGce = "{\"GceStatus\":{\"gce_leases\":[],\"pending_gce_approvals\":[],\"open_count\":0}}"
        let openGce = "{\"GceStatus\":{\"gce_leases\":[\(gceLeaseJson)],\"pending_gce_approvals\":[],\"open_count\":1}}"
        let (daemon, store) = try await connected(oneLeaseSnapshot(sequence: 20))
        defer { close(daemon, store) }

        daemon.reply("GetGceStatus", payload: emptyGce)
        let initial = await store.refreshGceStatus()
        XCTAssertNotNil(initial)

        let countBefore = daemon.received("GetGceStatus").count
        let gate1 = daemon.enqueueHeldReply("GetGceStatus", payload: emptyGce)
        let gate2 = daemon.enqueueHeldReply("GetGceStatus", payload: openGce)
        daemon.reply("StopGceBuilds", payload: "{\"Error\":{\"code\":\"INTERNAL\",\"message\":\"boom\"}}")

        // 1. Start pre-failure GetGceStatus refresh and confirm it reached the daemon.
        let preFailure = Task { @MainActor in await store.refreshGceStatus() }
        try await wait("pre-failure GetGceStatus arrives") { daemon.received("GetGceStatus").count >= countBefore + 1 }

        // 2. Trigger stop failure, invalidating preFailure and starting post-failure refresh #2.
        let stopTask = Task { @MainActor in await store.stopGceBuilds(leaseIds: ["gce-1"], reason: "test") }
        try await wait("stop failure alert and post-failure refresh") {
            store.persistentStopAlert != nil && daemon.received("GetGceStatus").count >= countBefore + 2
        }

        // 3. Release pre-failure emptyGce reply: it MUST be discarded and leave the alert intact.
        gate1.signal()
        let discarded = await preFailure.value
        XCTAssertNil(discarded)
        XCTAssertNotNil(store.persistentStopAlert)

        // 4. Release post-failure openGce reply: lease is still open, so alert stays.
        gate2.signal()
        let stopResult = await stopTask.value
        XCTAssertFalse(stopResult.ok)
        XCTAssertNotNil(store.persistentStopAlert)

        // 5. Only a subsequent fresh post-failure GetGceStatus clears the alert.
        daemon.reply("GetGceStatus", payload: emptyGce)
        let fresh = await store.refreshGceStatus()
        XCTAssertNotNil(fresh)
        XCTAssertNil(store.persistentStopAlert)
    }

    private func wait(_ what: String, until condition: @MainActor () -> Bool) async throws {
        for _ in 0..<500 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("Timed out: \(what)")
    }
}

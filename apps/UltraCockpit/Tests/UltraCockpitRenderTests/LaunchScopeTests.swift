import AppKit
import SwiftUI
import XCTest

@testable import UltraCockpit
@testable import UltraCockpitCore

/// Account-scope, target-locking, CLI-vs-profile identity, and live action-boundary tests for
/// `LaunchCalibrationView` and `LaunchScope` at the 944 pt Control Centre panel width.
///
/// Uses `StandInDaemon` and synthetic `MatrixFixtures` only — never touches real services,
/// sockets, credentials, or Touch ID.
@MainActor
final class LaunchScopeTests: XCTestCase {
    private let fixtures = MatrixFixtures()

    // MARK: - 1. Rendered View: LSC selected with PER first

    func testSelectingLscWithPerFirstRendersOnlyLscTargetsApprovalsEstimatesAndDecisions() async throws {
        let apprPerRt = fixtures.approval(
            "appr-per-rt-101", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
            ceiling: 7_443, profile: "per")
        let apprLscRt = fixtures.approval(
            "appr-lsc-rt-202", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
            ceiling: 7_443, profile: "lsc")
        let apprPerC1 = ApprovalSummaryView(
            approval_id: "appr-per-c1-303", kind: .calibration, profile_id: "per",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_200,
            max_reservation_mcu: 33_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalCalibrationDiagnostic.sha256)
        let apprLscC1 = ApprovalSummaryView(
            approval_id: "appr-lsc-c1-404", kind: .calibration, profile_id: "lsc",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_200,
            max_reservation_mcu: 33_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalCalibrationDiagnostic.sha256)

        let snap = fixtures.snapshot(
            accounts: fixtures.accounts(),
            approvals: [apprPerRt, apprLscRt, apprPerC1, apprLscC1])
        let (daemon, store) = try await connected(
            snap, selectedAccountId: "lsc", gcePayload: mixedGceStatusPayload())
        defer { close(daemon, store) }

        // Foreign refusal from PER must never leak into LSC.
        store.showAdmissionForRendering(
            AdmissionOutcome(
                isCalibration: false, approvalId: apprPerRt.approval_id, profileId: "per",
                leaseId: nil, decision: try decodeDecision(Self.perRefusalJson)))

        try await withHostedLaunch(store: store) { root in
            let dump = Self.collectRenderedTexts(in: root).joined(separator: "\n")

            XCTAssertTrue(
                dump.contains("LSC (lsc)"),
                "Expected target account LSC (lsc) in rendered text:\n\(dump)")
            XCTAssertTrue(
                dump.contains(MatrixFixtures.lscSubject),
                "Expected LSC verified subject in rendered text:\n\(dump)")
            XCTAssertTrue(
                dump.contains("318.600"),
                "Expected LSC balance forecast (318.600 CU) in rendered text:\n\(dump)")
            XCTAssertTrue(
                dump.contains("appr-lsc-rt-202"),
                "Expected LSC open runtime approval in rendered text:\n\(dump)")
            XCTAssertTrue(dump.contains("Form values · interactive"), "An earlier approval has no saved job label")
            XCTAssertTrue(
                dump.contains("Active agy CLI: Personal (PER)")
                    && dump.contains("Launch target LSC"),
                "Expected CLI identity vs selected profile distinction:\n\(dump)")

            XCTAssertFalse(
                dump.contains(MatrixFixtures.perSubject),
                "PER subject leaked while LSC was selected:\n\(dump)")
            XCTAssertFalse(
                dump.contains("742.300"),
                "PER balance forecast (742.300 CU) leaked while LSC was selected:\n\(dump)")
            XCTAssertFalse(
                dump.contains("appr-per-rt-101"),
                "PER runtime approval leaked while LSC was selected:\n\(dump)")
            XCTAssertFalse(
                dump.contains("appr-per-c1-303"),
                "PER C1 approval leaked while LSC was selected:\n\(dump)")
            XCTAssertFalse(
                dump.contains("lease-per-foreign-999"),
                "PER admission refusal leaked while LSC was selected:\n\(dump)")
            XCTAssertFalse(
                dump.contains("my-ai-searcher-1681174227601"),
                "Hardcoded PER GCP project leaked while LSC was selected:\n\(dump)")
        }
    }

    // MARK: - 2. Rendered View & Tracker: Deliberate choice on All with multiple accounts

    func testAllScopeWithMultipleAccountsRequiresDeliberateChoice() async throws {
        let apprPer = fixtures.approval(
            "appr-per-all-1", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
            ceiling: 7_443, profile: "per")
        let apprLsc = fixtures.approval(
            "appr-lsc-all-2", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
            ceiling: 7_443, profile: "lsc")
        let snap = fixtures.snapshot(accounts: fixtures.accounts(), approvals: [apprPer, apprLsc])
        let (daemon, store) = try await connected(snap, selectedAccountId: nil)
        defer { close(daemon, store) }
        installPasscodeAuthorizer(on: store)

        // Verify pure target resolution and boundary blocking on All before deliberate choice.
        let initialSync = LaunchTargetTracker().synced(storeScope: nil, snapshot: snap)
        XCTAssertEqual(initialSync.resolution, .needsDeliberateChoice)
        XCTAssertNil(
            LaunchScope.frozenScope(
                resolution: initialSync.resolution,
                storeSelectedAccountId: store.selectedAccountId,
                snapshot: snap,
                daemonConnected: true,
                isControlBusy: false))

        let blocked = await LaunchScope.executeApproveRuntime(
            frozen: nil,
            store: store,
            ownerId: "ultra-cockpit",
            hardwareKey: MatrixFixtures.l4,
            workload: .interactiveCompute,
            sleepPolicy: .stopOnSleep,
            ttlS: 1_800,
            rawJobLabel: "interactive")
        XCTAssertFalse(blocked.ok)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)

        // Rendered view on All shows deliberate-choice prompt and zero PER/LSC leaks.
        try await withHostedLaunch(store: store) { root in
            let dump = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(
                dump.contains("Choose one target account"),
                "Expected deliberate-choice prompt on All scope:\n\(dump)")
            XCTAssertFalse(
                dump.contains("742.300"),
                "All scope with multiple accounts must not pre-populate PER forecast:\n\(dump)")
            XCTAssertFalse(
                dump.contains("appr-per-all-1"),
                "All scope without deliberate target choice must not expose PER approvals:\n\(dump)")
        }

        // Deliberately choosing LSC in All scope unlocks LSC and never targets PER.
        let chosen = initialSync.tracker.choosingInAllScope("lsc", storeScope: nil, snapshot: snap)
        XCTAssertEqual(chosen.resolution.activeProfileId, "lsc")
        XCTAssertEqual(
            LaunchScope.runtimeApprovals(
                for: chosen.resolution.activeProfileId,
                in: snap,
                issuedJobLabels: [:]).map(\.approval_id),
            ["appr-lsc-all-2"])

        // Switching store scope from healthy "lsc" back to nil ("All") requires deliberate choice again.
        let scopedLsc = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: snap)
        XCTAssertEqual(scopedLsc.resolution.activeProfileId, "lsc")
        let backToAll = scopedLsc.tracker.synced(storeScope: nil, snapshot: snap)
        XCTAssertEqual(backToAll.resolution, .needsDeliberateChoice)
    }

    // MARK: - 3. Rendered View & Tracker: Never retarget when target disables or disappears

    func testDisappearingOrDisabledTargetNeverRetargetsToAnotherAccount() async throws {
        let allAccounts = fixtures.accounts()
        let initial = fixtures.snapshot(sequence: 812, accounts: allAccounts)
        let (daemon, store) = try await connected(initial, selectedAccountId: "lsc")
        defer { close(daemon, store) }
        installPasscodeAuthorizer(on: store)

        try await withHostedLaunch(store: store) { root in
            let beforeDump = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(beforeDump.contains("318.600"))

            // Step A: Disable LSC while PER remains enabled.
            // CockpitStore automatically clears selectedAccountId -> nil and enabledAccounts -> [per].
            // LaunchCalibrationView MUST latch LSC as disabled and NEVER retarget to PER!
            let lscDisabledAccounts: [AccountSnapshotView] = allAccounts.map { acct in
                guard acct.profile.profileId == "lsc" else { return acct }
                let disabledProfile = AccountProfileView(
                    profileId: acct.profile.profileId, alias: acct.profile.alias,
                    shortCode: acct.profile.shortCode, displayOrder: acct.profile.displayOrder,
                    enabled: false, colabAuth: acct.profile.colabAuth,
                    keychainService: acct.profile.keychainService,
                    keychainAccount: acct.profile.keychainAccount,
                    gcpProjectId: acct.profile.gcpProjectId,
                    verifiedSubjectId: acct.profile.verifiedSubjectId)
                return AccountSnapshotView(
                    profile: disabledProfile,
                    colabBalanceRecorded: acct.colabBalanceRecorded,
                    colabAvailableMcu: acct.colabAvailableMcu,
                    monitor: acct.monitor, agy: acct.agy)
            }
            let disabledSnap = fixtures.snapshot(sequence: 813, accounts: lscDisabledAccounts)
            try daemon.push(disabledSnap)
            try await self.wait("snapshot 813 arrives") { store.snapshot?.snapshotSeq == 813 }
            try await self.settle()

            XCTAssertNil(store.selectedAccountId, "Store clears selectedAccountId when LSC disables")
            XCTAssertEqual(store.enabledAccounts.map(\.profile.profileId), ["per"])

            let disabledDump = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(
                disabledDump.contains("Account LSC is disabled"),
                "Expected explicit disabled-account alert for LSC:\n\(disabledDump)")
            XCTAssertFalse(
                disabledDump.contains("742.300"),
                "Disabling LSC silently retargeted forecast to PER:\n\(disabledDump)")
            XCTAssertFalse(
                disabledDump.contains(MatrixFixtures.perSubject),
                "Disabling LSC silently retargeted subject to PER:\n\(disabledDump)")

            // Step B: Remove LSC completely from snapshot.accounts while PER remains the sole account.
            // Even with ordered.count == 1 ([per]), the latched tracker MUST stay on missing "lsc"!
            let perAlone = allAccounts.filter { $0.profile.profileId == "per" }
            try daemon.push(fixtures.snapshot(sequence: 814, accounts: perAlone))
            try await self.wait("snapshot 814 arrives") { store.snapshot?.snapshotSeq == 814 }
            try await self.settle()

            let missingDump = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(
                missingDump.contains("Account lsc is no longer in the daemon snapshot"),
                "Expected explicit missing-account alert for lsc:\n\(missingDump)")
            XCTAssertFalse(
                missingDump.contains("742.300"),
                "Removing LSC silently retargeted forecast to PER:\n\(missingDump)")
            XCTAssertFalse(
                missingDump.contains(MatrixFixtures.perSubject),
                "Removing LSC silently retargeted subject to PER:\n\(missingDump)")
            XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
        }

        // Also verify single-account setup pins its sole account and never retargets if disabled later.
        let perOnly = fixtures.accounts().filter { $0.profile.profileId == "per" }
        let singleSnap = fixtures.snapshot(sequence: 1, accounts: perOnly)
        let singleSync = LaunchTargetTracker().synced(storeScope: nil, snapshot: singleSnap)
        XCTAssertEqual(singleSync.resolution.activeProfileId, "per")

        let perDisabledPlusLsc: [AccountSnapshotView] = fixtures.accounts().map { acct in
            guard acct.profile.profileId == "per" else { return acct }
            let p = AccountProfileView(
                profileId: "per", alias: "Personal", shortCode: "PER", displayOrder: 0,
                enabled: false, verifiedSubjectId: MatrixFixtures.perSubject)
            return AccountSnapshotView(profile: p)
        }
        let nextSync = singleSync.tracker.synced(
            storeScope: nil,
            snapshot: fixtures.snapshot(sequence: 2, accounts: perDisabledPlusLsc))
        XCTAssertEqual(
            nextSync.resolution,
            .unavailable(profileId: "per", displayLabel: "Personal (PER)", reason: .disabled))
    }

    // MARK: - 4. All Workflows (Launch, C1, G2, G3, GCE) & Frozen Request Integrity on LSC

    func testAllWorkflowsTargetLscAndFreezeApprovedParameters() async throws {
        let accountsWithLscProject = fixtures.accounts().map { acct -> AccountSnapshotView in
            guard acct.profile.profileId == "lsc" else { return acct }
            let profile = AccountProfileView(
                profileId: acct.profile.profileId, alias: acct.profile.alias,
                shortCode: acct.profile.shortCode, displayOrder: acct.profile.displayOrder,
                colabAuth: acct.profile.colabAuth, keychainService: acct.profile.keychainService,
                keychainAccount: acct.profile.keychainAccount, gcpProjectId: "lsc-iso-project",
                verifiedSubjectId: acct.profile.verifiedSubjectId)
            return AccountSnapshotView(
                profile: profile, colabBalanceRecorded: acct.colabBalanceRecorded,
                colabAvailableMcu: acct.colabAvailableMcu, monitor: acct.monitor, agy: acct.agy)
        }

        let apprPerRt = fixtures.approval(
            "appr-per-rt", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800, ceiling: 7_443,
            profile: "per")
        let apprLscRt = fixtures.approval(
            "appr-lsc-rt", kind: .runtime, owner: "TPSExperiments", ttl: 1_800, ceiling: 7_443,
            profile: "lsc")
        let apprPerC1 = ApprovalSummaryView(
            approval_id: "appr-per-c1", kind: .calibration, profile_id: "per",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_200,
            max_reservation_mcu: 33_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalCalibrationDiagnostic.sha256)
        let apprLscC1 = ApprovalSummaryView(
            approval_id: "appr-lsc-c1", kind: .calibration, profile_id: "lsc",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_200,
            max_reservation_mcu: 33_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalCalibrationDiagnostic.sha256)
        let apprPerG2 = ApprovalSummaryView(
            approval_id: "appr-per-g2", kind: .calibration, profile_id: "per",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 600,
            max_reservation_mcu: 30_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalG2SignalProbe.sha256)
        let apprLscG2 = ApprovalSummaryView(
            approval_id: "appr-lsc-g2", kind: .calibration, profile_id: "lsc",
            owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 600,
            max_reservation_mcu: 30_000, expires_wall_s: fixtures.now + 840,
            consumed_by_lease_id: nil, diagnostic_sha256: CanonicalG2SignalProbe.sha256)
        let apprLscG3 = fixtures.approval(
            "appr-lsc-g3", kind: .runtime, owner: "ultra-cockpit", ttl: 7_200, ceiling: 10_420,
            profile: "lsc")

        let initialSnap = fixtures.snapshot(
            sequence: 100,
            accounts: accountsWithLscProject,
            approvals: [
                apprPerRt, apprLscRt, apprPerC1, apprLscC1, apprPerG2, apprLscG2, apprLscG3,
            ])
        let (daemon, store) = try await connected(
            initialSnap, selectedAccountId: "lsc", gcePayload: mixedGceStatusPayload())
        defer { close(daemon, store) }
        installPasscodeAuthorizer(on: store)
        _ = await store.refreshGceStatus()

        let resolution = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: initialSnap).resolution
        let frozen = try XCTUnwrap(
            LaunchScope.frozenScope(
                resolution: resolution,
                storeSelectedAccountId: store.selectedAccountId,
                snapshot: initialSnap,
                daemonConnected: store.daemonConnected,
                isControlBusy: store.isControlBusy))
        XCTAssertEqual(frozen.targetProfileId, "lsc")

        // Scoped approval lists contain ONLY LSC items.
        XCTAssertEqual(
            LaunchScope.c1Approvals(for: "lsc", in: initialSnap).map(\.approval_id),
            ["appr-lsc-c1"])
        XCTAssertEqual(
            LaunchScope.g2Approvals(for: "lsc", in: initialSnap).map(\.approval_id),
            ["appr-lsc-g2"])
        XCTAssertEqual(
            LaunchScope.gceApprovals(for: "lsc", in: store.gceStatus).map(\.approval_id),
            ["gce-appr-lsc-1"])

        // 4a. Approve Runtime freezes workload, sleepPolicy, and jobLabel; reserved G3 label is rejected.
        let reservedRejected = await LaunchScope.executeApproveRuntime(
            frozen: frozen, store: store, ownerId: "TPSExperiments",
            hardwareKey: MatrixFixtures.l4, workload: .supervisedExecution,
            sleepPolicy: .keepRunning, ttlS: 1_800, rawJobLabel: CanonicalG3IdleProbe.jobLabel)
        XCTAssertFalse(reservedRejected.ok)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)

        let rtJson = String(decoding: try JSONEncoder().encode(apprLscRt), as: UTF8.self)
        daemon.reply("ApproveRuntime", payload: "{\"ApprovalIssued\":\(rtJson)}")
        let rtApproved = await LaunchScope.executeApproveRuntime(
            frozen: frozen, store: store, ownerId: "TPSExperiments",
            hardwareKey: MatrixFixtures.l4, workload: .supervisedExecution,
            sleepPolicy: .keepRunning, ttlS: 1_800, rawJobLabel: "frozen-sweep")
        XCTAssertTrue(rtApproved.ok)
        XCTAssertEqual(daemon.received("ApproveRuntime").last?["profile_id"] as? String, "lsc")

        try await withHostedLaunch(store: store) { root in
            let text = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(text.contains("frozen-sweep"), text)
            XCTAssertTrue(text.contains("Supervised execution"))
            XCTAssertTrue(text.contains("Keeps running on sleep"))
        }

        // Even if the form later changes to `.interactiveCompute`, `.stopOnSleep`, `"mutated-label"`,
        // Launch Runtime sends the frozen values from approval time!
        daemon.reply("RequestRuntime", payload: Self.admittedPayload("lease-lsc-rt-1"))
        let rtLaunched = await LaunchScope.executeLaunchRuntime(
            frozen: frozen, store: store, approvalId: apprLscRt.approval_id,
            fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
            fallbackRawJobLabel: "mutated-label")
        XCTAssertTrue(rtLaunched.ok)
        let sentRuntime = try XCTUnwrap(daemon.received("RequestRuntime").last)
        XCTAssertEqual(sentRuntime["profile_id"] as? String, "lsc")
        XCTAssertEqual(sentRuntime["workload"] as? String, WorkloadProfile.supervisedExecution.rawValue)
        XCTAssertEqual(sentRuntime["sleep_policy"] as? String, SleepPolicy.keepRunning.rawValue)
        XCTAssertEqual(sentRuntime["job_label"] as? String, "frozen-sweep")

        // 4b. Calibration C1 & Drill G2 target LSC with distinct diagnostic SHA-256 values.
        let c1Json = String(decoding: try JSONEncoder().encode(apprLscC1), as: UTF8.self)
        daemon.reply("ApproveCalibration", payload: "{\"ApprovalIssued\":\(c1Json)}")
        daemon.reply("StartCalibration", payload: Self.admittedPayload("lease-lsc-cal-1"))

        let c1Approved = await LaunchScope.executeApproveCalibration(
            frozen: frozen, store: store, ownerId: "ultra-cockpit",
            hardwareKey: CanonicalCalibrationDiagnostic.defaultHardwareKey,
            diagnosticSha256: CanonicalCalibrationDiagnostic.sha256,
            maxTtlS: CanonicalCalibrationDiagnostic.maxTtlS,
            maxReservationMcu: CanonicalCalibrationDiagnostic.maxReservationMcu)
        XCTAssertTrue(c1Approved.ok)
        XCTAssertEqual(daemon.received("ApproveCalibration").last?["profile_id"] as? String, "lsc")
        XCTAssertEqual(
            daemon.received("ApproveCalibration").last?["diagnostic_sha256"] as? String,
            CanonicalCalibrationDiagnostic.sha256)

        // Starting C1 with a G2 approval ID must be rejected by diagnostic SHA check before IPC!
        let wrongDiag = await LaunchScope.executeStartCalibration(
            frozen: frozen, store: store, approvalId: apprLscG2.approval_id,
            diagnosticSha256: CanonicalCalibrationDiagnostic.sha256,
            maxTtlCapS: CanonicalCalibrationDiagnostic.maxTtlS)
        XCTAssertFalse(wrongDiag.ok)
        XCTAssertTrue(daemon.received("StartCalibration").isEmpty)

        let c1Started = await LaunchScope.executeStartCalibration(
            frozen: frozen, store: store, approvalId: apprLscC1.approval_id,
            diagnosticSha256: CanonicalCalibrationDiagnostic.sha256,
            maxTtlCapS: CanonicalCalibrationDiagnostic.maxTtlS)
        XCTAssertTrue(c1Started.ok)
        XCTAssertEqual(daemon.received("StartCalibration").last?["profile_id"] as? String, "lsc")

        let g2Started = await LaunchScope.executeStartCalibration(
            frozen: frozen, store: store, approvalId: apprLscG2.approval_id,
            diagnosticSha256: CanonicalG2SignalProbe.sha256,
            maxTtlCapS: CanonicalG2SignalProbe.maxTtlS)
        XCTAssertTrue(g2Started.ok)
        XCTAssertEqual(
            daemon.received("StartCalibration").last?["diagnostic_sha256"] as? String,
            CanonicalG2SignalProbe.sha256)

        // 4c. Drill G3 targets LSC and isolates G3 approvals from normal runtime launches.
        let g3Json = String(decoding: try JSONEncoder().encode(apprLscG3), as: UTF8.self)
        daemon.reply("ApproveRuntime", payload: "{\"ApprovalIssued\":\(g3Json)}")
        let g3Approved = await LaunchScope.executeApproveG3(
            frozen: frozen, store: store, ownerId: "ultra-cockpit")
        XCTAssertTrue(g3Approved.ok)
        XCTAssertEqual(
            LaunchScope.g3Approvals(
                for: "lsc", in: initialSnap, issuedJobLabels: store.issuedRuntimeJobLabels
            ).map(\.approval_id),
            ["appr-lsc-g3"])
        XCTAssertFalse(
            LaunchScope.runtimeApprovals(
                for: "lsc", in: initialSnap, issuedJobLabels: store.issuedRuntimeJobLabels
            ).map(\.approval_id).contains("appr-lsc-g3"),
            "G3 soak approval must not appear in normal runtime approvals")

        let g3Started = await LaunchScope.executeStartG3(
            frozen: frozen, store: store, approvalId: apprLscG3.approval_id)
        XCTAssertTrue(g3Started.ok)
        XCTAssertEqual(daemon.received("RequestRuntime").last?["profile_id"] as? String, "lsc")
        XCTAssertEqual(
            daemon.received("RequestRuntime").last?["job_label"] as? String,
            CanonicalG3IdleProbe.jobLabel)

        // 4d. GCE ISO Build uses LSC's gcpProjectId ("lsc-iso-project"), never hardcoded PER project.
        let gceApprovalJson = """
        {"GceApprovalIssued":{"approval_id":"gce-appr-lsc-new","profile_id":"lsc",
         "owner_id":"RedOrca","project_id":"lsc-iso-project","zone":"us-central1-a",
         "machine_type":"e2-standard-8","bundle_sha256":"\(String(repeating: "b", count: 64))",
         "bootstrap_sha256":"\(String(repeating: "a", count: 64))","max_ttl_s":3600,
         "max_reservation_uusd":350000,"expires_wall_s":\(fixtures.now + 900),
         "consumed_by_lease_id":null}}
        """.replacingOccurrences(of: "\n", with: "")
        daemon.reply("ApproveGceBuild", payload: gceApprovalJson)
        let gceDraft = GceFormDraft(
            bundleUri: "gs://lsc-iso-project-batch-processing/redorca/bundles/b1.tar.zst",
            bundleGeneration: "1700000000123",
            bundleSha256: String(repeating: "b", count: 64),
            bootstrapSha256: String(repeating: "a", count: 64))
        let gceApproved = await LaunchScope.executeApproveGceBuild(
            frozen: frozen, store: store, draft: gceDraft)
        XCTAssertTrue(gceApproved.ok)
        let sentGceSpec = try XCTUnwrap(
            daemon.received("ApproveGceBuild").last?["spec"] as? [String: Any])
        XCTAssertEqual(sentGceSpec["profile_id"] as? String, "lsc")
        XCTAssertEqual(sentGceSpec["project_id"] as? String, "lsc-iso-project")
        XCTAssertEqual(sentGceSpec["owner_id"] as? String, "RedOrca")

        // Also verify Calibration C1 task auto-entry when store holds a calibration refusal on LSC.
        store.showAdmissionForRendering(
            AdmissionOutcome(
                isCalibration: true, approvalId: apprLscC1.approval_id, profileId: "lsc",
                leaseId: nil, decision: try decodeDecision(Self.lscCalRefusalJson)))
        try await withHostedLaunch(store: store) { root in
            let calDump = Self.collectRenderedTexts(in: root).joined(separator: "\n")
            XCTAssertTrue(
                calDump.contains("appr-lsc-c1"),
                "Expected LSC C1 approval in rendered Calibration view:\n\(calDump)")
            XCTAssertTrue(
                calDump.contains("CombinedRateExceeded"),
                "Expected LSC calibration refusal in rendered Calibration view:\n\(calDump)")
            XCTAssertFalse(
                calDump.contains("appr-per-c1"),
                "PER C1 approval must not appear in LSC Calibration view:\n\(calDump)")
        }
    }

    // MARK: - 5. Live Action-Boundary Guards (Stale, Duplicate, Unverified, Changed Scope, Lost Connection)

    func testActionBoundariesRejectStaleDuplicateUnverifiedChangedScopeAndLostConnection() async throws {
        // 5a. Duplicate identity (both explicit duplicateOfProfileId and unflagged shared subject)
        do {
            let dupSnap = fixtures.snapshot(accounts: fixtures.accounts(.duplicate))
            let res = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: dupSnap).resolution
            XCTAssertEqual(
                LaunchScope.evaluateTargetBoundary(
                    resolution: res, snapshot: dupSnap, daemonConnected: true, isControlBusy: false),
                .duplicateIdentity(otherProfileId: "per"))

            // Unflagged shared subject across two enabled accounts without duplicateOfProfileId
            let unflaggedAccounts = fixtures.accounts().map { acct -> AccountSnapshotView in
                guard acct.profile.profileId == "lsc" else { return acct }
                let p = AccountProfileView(
                    profileId: "lsc", alias: "LSC", shortCode: "LSC", displayOrder: 1,
                    verifiedSubjectId: MatrixFixtures.perSubject)
                return AccountSnapshotView(profile: p)
            }
            let unflaggedSnap = fixtures.snapshot(accounts: unflaggedAccounts)
            let unflaggedRes = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: unflaggedSnap).resolution
            XCTAssertEqual(
                LaunchScope.evaluateTargetBoundary(
                    resolution: unflaggedRes, snapshot: unflaggedSnap, daemonConnected: true,
                    isControlBusy: false),
                .duplicateIdentity(otherProfileId: "per"))
        }

        // 5b. Empty or whitespace verifiedSubjectId & monitor subject mismatch
        do {
            for rawSubject in [nil, "", "   "] {
                let accts = fixtures.accounts().map { acct -> AccountSnapshotView in
                    guard acct.profile.profileId == "lsc" else { return acct }
                    let p = AccountProfileView(
                        profileId: "lsc", alias: "LSC", shortCode: "LSC", displayOrder: 1,
                        verifiedSubjectId: rawSubject)
                    return AccountSnapshotView(profile: p)
                }
                let snap = fixtures.snapshot(accounts: accts)
                let res = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: snap).resolution
                XCTAssertEqual(
                    LaunchScope.evaluateTargetBoundary(
                        resolution: res, snapshot: snap, daemonConnected: true, isControlBusy: false),
                    .unverifiedIdentity(label: "LSC"))
            }

            // Monitor observed a different Google account subject than verifiedSubjectId
            let mismatchedAccts = fixtures.accounts().map { acct -> AccountSnapshotView in
                guard acct.profile.profileId == "lsc" else { return acct }
                let p = AccountProfileView(
                    profileId: "lsc", alias: "LSC", shortCode: "LSC", displayOrder: 1,
                    verifiedSubjectId: "different-verified-subject-id")
                return AccountSnapshotView(
                    profile: p, colabBalanceRecorded: true, colabAvailableMcu: 318_600,
                    monitor: acct.monitor)
            }
            let mismatchSnap = fixtures.snapshot(accounts: mismatchedAccts)
            let mismatchRes = LaunchTargetTracker().synced(storeScope: "lsc", snapshot: mismatchSnap).resolution
            XCTAssertEqual(
                LaunchScope.evaluateTargetBoundary(
                    resolution: mismatchRes, snapshot: mismatchSnap, daemonConnected: true,
                    isControlBusy: false),
                .monitorSubjectMismatch(
                    observed: MatrixFixtures.lscSubject, verified: "different-verified-subject-id"))
        }

        // 5c. Stale frozen controls when scope changes, approval expires/consumes, or daemon disconnects
        do {
            let expired = ApprovalSummaryView(
                approval_id: "appr-lsc-expired", kind: .runtime, profile_id: "lsc",
                owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_800,
                max_reservation_mcu: 7_443, expires_wall_s: fixtures.now - 5,
                consumed_by_lease_id: nil)
            let consumed = ApprovalSummaryView(
                approval_id: "appr-lsc-consumed", kind: .runtime, profile_id: "lsc",
                owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4, max_ttl_s: 1_800,
                max_reservation_mcu: 7_443, expires_wall_s: fixtures.now + 600,
                consumed_by_lease_id: "lease-already-used")
            let foreign = fixtures.approval(
                "appr-per-foreign", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
                ceiling: 7_443, profile: "per")
            let valid = fixtures.approval(
                "appr-lsc-valid", kind: .runtime, owner: "ultra-cockpit", ttl: 1_800,
                ceiling: 7_443, profile: "lsc")

            let snap = fixtures.snapshot(
                accounts: fixtures.accounts(),
                approvals: [expired, consumed, foreign, valid])
            let (daemon, store) = try await connected(snap, selectedAccountId: "lsc")
            defer { close(daemon, store) }
            installPasscodeAuthorizer(on: store)

            let frozenLsc = LaunchFrozenScope(
                storeSelectedAccountId: "lsc",
                targetProfileId: "lsc",
                verifiedSubjectId: MatrixFixtures.lscSubject,
                selectionEpoch: 4)

            // In-view All-mode picker epoch drift rejects stale frozen control before IPC
            let staleEpochRes = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: valid.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive", liveSelectionEpoch: 5)
            XCTAssertFalse(staleEpochRes.ok)
            XCTAssertEqual(staleEpochRes.message, LaunchBoundaryGuard.scopeChanged.message)

            // Unknown/removed owner rejected before IPC
            let badOwnerRes = await LaunchScope.executeApproveRuntime(
                frozen: frozenLsc, store: store, ownerId: "nonexistent-owner",
                hardwareKey: MatrixFixtures.l4, workload: .interactiveCompute,
                sleepPolicy: .stopOnSleep, ttlS: 1_800, rawJobLabel: "interactive",
                liveSelectionEpoch: 4)
            XCTAssertFalse(badOwnerRes.ok)

            // Expired approval rejected before IPC
            let expRes = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: expired.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive")
            XCTAssertFalse(expRes.ok)

            // Consumed approval rejected before IPC
            let conRes = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: consumed.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive")
            XCTAssertFalse(conRes.ok)

            // Foreign PER approval rejected before IPC
            let forRes = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: foreign.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive")
            XCTAssertFalse(forRes.ok)

            // Missing GCP project on default LSC fixture blocks GCE build approval before IPC
            let noProjRes = await LaunchScope.executeApproveGceBuild(
                frozen: frozenLsc,
                store: store,
                draft: GceFormDraft(
                    bundleUri: "gs://bucket/b.tar.zst",
                    bundleGeneration: "123",
                    bundleSha256: String(repeating: "a", count: 64),
                    bootstrapSha256: String(repeating: "b", count: 64)))
            XCTAssertFalse(noProjRes.ok)

            // Scope changed after control was rendered ("lsc" -> "per") blocks stale frozen control!
            store.selectedAccountId = "per"
            let staleScopeRes = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: valid.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive")
            XCTAssertFalse(staleScopeRes.ok)
            XCTAssertEqual(staleScopeRes.message, LaunchBoundaryGuard.scopeChanged.message)

            // Restore scope to "lsc", then lose daemon connection -> blocked before IPC!
            store.selectedAccountId = "lsc"
            daemon.stop()
            try await wait("store detects disconnect") { !store.daemonConnected }
            let offlineApprove = await LaunchScope.executeApproveRuntime(
                frozen: frozenLsc, store: store, ownerId: "ultra-cockpit",
                hardwareKey: MatrixFixtures.l4, workload: .interactiveCompute,
                sleepPolicy: .stopOnSleep, ttlS: 1_800, rawJobLabel: "interactive")
            XCTAssertFalse(offlineApprove.ok)
            XCTAssertEqual(offlineApprove.message, LaunchBoundaryGuard.disconnected.message)
            try await withHostedLaunch(store: store) { root in
                let text = Self.collectRenderedTexts(in: root).joined(separator: "\n")
                XCTAssertFalse(text.contains("318.600"), "A disconnected forecast cannot use a live balance.")
            }

            let offlineLaunch = await LaunchScope.executeLaunchRuntime(
                frozen: frozenLsc, store: store, approvalId: valid.approval_id,
                fallbackWorkload: .interactiveCompute, fallbackSleepPolicy: .stopOnSleep,
                fallbackRawJobLabel: "interactive")
            XCTAssertFalse(offlineLaunch.ok)

            XCTAssertTrue(daemon.received("RequestRuntime").isEmpty)
            XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
            XCTAssertTrue(daemon.received("ApproveGceBuild").isEmpty)
        }
    }

    // MARK: - Hosting & Text Extraction Harness (Zero Deprecated AppKit APIs)

    private struct LiveLaunchSurface: View {
        @Bindable var store: CockpitStore

        var body: some View {
            ScrollView {
                if let snapshot = store.snapshot {
                    LaunchCalibrationView(
                        store: store, snapshot: snapshot, initialSleepPolicy: .stopOnSleep)
                        .padding(20)
                }
            }
            .frame(width: 944, alignment: .topLeading)
        }
    }

    private func withHostedLaunch(
        store: CockpitStore,
        _ body: (NSView) async throws -> Void
    ) async throws {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: LiveLaunchSurface(store: store))
        host.sizingOptions = []
        let window = NSWindow(
            contentRect: NSRect(x: -30_000, y: -30_000, width: 944, height: 680),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        window.orderFrontRegardless()
        defer { window.close() }
        try await settle()
        _ = await store.refreshGceStatus()
        try await settle()
        try await body(host)
    }

    static func collectRenderedTexts(
        in root: NSView, visit: (String, CGRect) -> Void = { _, _ in }
    ) -> [String] {
        var seen = Set<String>()
        var ordered: [String] = []
        func record(_ raw: String?) {
            guard let text = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
                  !text.isEmpty, seen.insert(text).inserted else { return }
            ordered.append(text)
        }

        func walkView(_ view: NSView) {
            if let tf = view as? NSTextField {
                visit(tf.stringValue, tf.accessibilityFrame())
                record(tf.stringValue)
                record(tf.placeholderString)
            }
            if let btn = view as? NSButton {
                record(btn.title)
            }
            if let pop = view as? NSPopUpButton {
                record(pop.titleOfSelectedItem)
            }
            walkAx(view)
            for sub in view.subviews { walkView(sub) }
        }

        var visitedAx = Set<ObjectIdentifier>()
        func walkAx(_ element: Any) {
            let obj = element as AnyObject
            guard visitedAx.insert(ObjectIdentifier(obj)).inserted else { return }
            guard let ax = element as? NSAccessibilityProtocol else { return }
            record(ax.accessibilityTitle())
            record(ax.accessibilityLabel())
            if let val = ax.accessibilityValue() as? String {
                record(val)
                visit(val, ax.accessibilityFrame())
            }
            if let children = ax.accessibilityChildren() {
                for child in children { walkAx(child) }
            }
        }

        walkView(root)
        return ordered
    }

    // MARK: - Daemon & Fixture Helpers

    private static let perRefusalJson = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":7443,
        "combined_rate_mcu_h":5954,"remaining_rate_capacity_mcu_h":12046,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":727614,
        "projected_worst_case_after_overrun_mcu":728507,"reasons":[{"LaneOccupied":
        {"lane":"Gpu","existing_lease_id":"lease-per-foreign-999"}}]}
        """

    private static let lscCalRefusalJson = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":33000,
        "combined_rate_mcu_h":20977,"remaining_rate_capacity_mcu_h":0,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":300000,
        "projected_worst_case_after_overrun_mcu":285600,"reasons":[{"CombinedRateExceeded":
        {"combined_mcu_h":20977,"cap_mcu_h":18000}}]}
        """

    private static func admittedPayload(_ leaseId: String) -> String {
        """
        {"RuntimeAdmitted":{"lease_id":"\(leaseId)","decision":{"allowed":true,
         "effective_tail_s":960,"proposed_reserved_mcu":2283,"combined_rate_mcu_h":2977,
         "remaining_rate_capacity_mcu_h":15023,"overrun_exposure_mcu":0,
         "required_floor_mcu":80000,"projected_post_admission_mcu":312646,
         "projected_worst_case_after_overrun_mcu":312646,"reasons":[]}}}
        """.replacingOccurrences(of: "\n", with: "")
    }

    private func decodeDecision(_ json: String) throws -> RuntimeAdmissionDecision {
        try JSONDecoder().decode(RuntimeAdmissionDecision.self, from: Data(json.utf8))
    }

    private func mixedGceStatusPayload() -> String {
        let shaA = String(repeating: "a", count: 64)
        let shaB = String(repeating: "b", count: 64)
        let exp = fixtures.now + 840
        return """
        {"GceStatus":{"gce_leases":[],"pending_gce_approvals":[
          {"approval_id":"gce-appr-per-1","profile_id":"per","owner_id":"RedOrca",
           "project_id":"sim-quota-project","zone":"us-central1-a","machine_type":"e2-standard-8",
           "bundle_sha256":"\(shaB)","bootstrap_sha256":"\(shaA)","max_ttl_s":3600,
           "max_reservation_uusd":341250,"expires_wall_s":\(exp),"consumed_by_lease_id":null},
          {"approval_id":"gce-appr-lsc-1","profile_id":"lsc","owner_id":"RedOrca",
           "project_id":"lsc-iso-project","zone":"us-central1-a","machine_type":"e2-standard-8",
           "bundle_sha256":"\(shaB)","bootstrap_sha256":"\(shaA)","max_ttl_s":3600,
           "max_reservation_uusd":341250,"expires_wall_s":\(exp),"consumed_by_lease_id":null}
        ],"open_count":0}}
        """.replacingOccurrences(of: "\n", with: "")
    }

    private func installPasscodeAuthorizer(on store: CockpitStore) {
        let proofWall = fixtures.now
        store.authorizerForTesting = { request in
            HumanAuthProof(
                policy_nonce: "nonce-\(UUID().uuidString.lowercased())",
                canonical_request_sha256: try request.canonicalRequestHash(),
                authenticated_wall_s: proofWall,
                biometry_or_passcode: "passcode")
        }
    }

    private func connected(
        _ snapshot: CockpitSnapshot,
        selectedAccountId: String?,
        gcePayload: String = "{\"GceStatus\":{\"gce_leases\":[],\"pending_gce_approvals\":[],\"open_count\":0}}"
    ) async throws -> (StandInDaemon, CockpitStore) {
        let daemon = try StandInDaemon()
        try daemon.snapshot(snapshot)
        daemon.reply("GetGceStatus", payload: gcePayload)
        try daemon.writeStatusPage(snapshotSeq: snapshot.snapshotSeq, capturedWallS: fixtures.now)
        try daemon.start()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        store.selectedAccountId = selectedAccountId
        store.activeTab = .services
        store.isPanelVisible = true
        store.start()
        try await wait("initial snapshot") { store.snapshot != nil }
        return (daemon, store)
    }

    private func close(_ daemon: StandInDaemon, _ store: CockpitStore) {
        store.stop()
        daemon.remove()
    }

    private func settle() async throws {
        try await Task.sleep(for: .milliseconds(160))
    }

    private func wait(_ what: String, until condition: () -> Bool) async throws {
        for _ in 0..<400 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("Timed out: \(what)")
    }
}

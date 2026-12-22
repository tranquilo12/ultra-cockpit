import SwiftUI
import UltraCockpitCore

/// The workload profiles that the daemon admits. Monitoring and calibration are not launches.
private let launchWorkloads: [WorkloadProfile] = [
    .interactiveCompute, .supervisedExecution, .unattendedExecution, .externalStorage,
    .agentExecution,
]

/// An approval lasts this long. The daemon refuses it after that.
private let approvalLifetimeS: Int64 = 900

/// The runtime launch composer and the one bounded calibration.
struct LaunchCalibrationView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot
    @State private var accountId = ""
    @State private var ownerId = "ultra-cockpit"
    @State private var hardwareKey = CanonicalCalibrationDiagnostic.defaultHardwareKey
    @State private var workload: WorkloadProfile = .interactiveCompute
    @State private var sleepPolicy: SleepPolicy
    @State private var ttlMinutes = 30.0
    @State private var jobLabel = "interactive"
    @State private var calibrationAccountId = ""
    @State private var calibrationOwnerId = "ultra-cockpit"
    @State private var gceBundleUri = "gs://my-ai-searcher-1681174227601-batch-processing/redorca/bundles/"
    @State private var gceBundleGen = ""
    @State private var gceBundleSha = ""
    @State private var gceBootstrapSha = ""
    @State private var gceMessage: String?
    @State private var message: String?
    @Environment(\.colorScheme) private var scheme

    init(store: CockpitStore, snapshot: CockpitSnapshot, initialSleepPolicy: SleepPolicy) {
        self.store = store
        self.snapshot = snapshot
        _sleepPolicy = State(initialValue: initialSleepPolicy)
    }

    private var accounts: [AccountSnapshotView] {
        snapshot.accounts.filter(\.profile.enabled)
            .sorted { $0.profile.displayOrder < $1.profile.displayOrder }
    }

    private func account(_ id: String) -> AccountSnapshotView? {
        accounts.first { $0.profile.profileId == id } ?? accounts.first
    }

    /// The minutes field takes any number, so each use goes through the bounds.
    private var minutes: UInt64 { SafetyEngine.boundedTtlMinutes(ttlMinutes) }
    private var ttlS: UInt64 { minutes * 60 }

    private var hardware: HardwareCatalogItemView? {
        snapshot.hardwareCatalog.first { $0.hardware_key == hardwareKey }
    }

    /// The daemon reserves at the measured rate of an allocatable entry, else it refuses.
    private var admissionRate: Int64? {
        guard let hardware, hardware.allocatable else { return nil }
        return hardware.calibrated_rate_mcu_h
    }

    private var estimate: RuntimeLaunchEstimate? {
        guard let rate = admissionRate, let account = account(accountId) else { return nil }
        return SafetyEngine.estimateLaunch(
            snapshot: snapshot, profileId: account.profile.profileId, ownerId: ownerId,
            rateMcuH: rate, ttlS: ttlS, nowWallS: store.clockWallS)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            composer
            pendingRuntimeApprovals
            gceBuildCard
            calibration
            safetyDrills
        }
        .onAppear {
            chooseDefaults()
            Task { await store.refreshGceStatus() }
        }
    }

    private func chooseDefaults() {
        if accountId.isEmpty { accountId = accounts.first?.profile.profileId ?? "" }
        if calibrationAccountId.isEmpty { calibrationAccountId = accountId }
        if hardware == nil, let first = snapshot.hardwareCatalog.first {
            hardwareKey = first.hardware_key
        }
    }

    // MARK: - Pickers

    private func accountPicker(_ title: String, selection: Binding<String>) -> some View {
        Picker(title, selection: selection) {
            ForEach(accounts) { item in
                let suffix = item.duplicateOfProfileId.map { " · duplicate of \($0)" }
                    ?? (item.profile.verifiedSubjectId.map { !$0.isEmpty } == true ? "" : " · unverified")
                Text("\(item.profile.displayLabel)\(suffix)")
                    .tag(item.profile.profileId)
            }
        }
        .font(CC.body)
    }

    private func ownerPicker(_ title: String, selection: Binding<String>) -> some View {
        Picker(title, selection: selection) {
            ForEach(snapshot.owners) { owner in
                Text(owner.ownerId).tag(owner.ownerId)
            }
        }
        .font(CC.body)
    }

    // MARK: - Composer

    private var composer: some View {
        CCSection(title: "New runtime", note: "Approve with Touch ID, then launch.") {
            HStack(alignment: .top, spacing: 28) {
                form.frame(maxWidth: 420, alignment: .leading)
                forecast.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: 8) {
            accountPicker("Account", selection: $accountId)
            if let account = account(accountId) {
                CCNote("Google subject: \(account.profile.verifiedSubjectId ?? "not verified yet")")
                    .textSelection(.enabled)
                if let first = account.duplicateOfProfileId {
                    CCNote("Same Google account as \(first).", tone: HudInk.warning(scheme))
                }
            }
            ownerPicker("Owner", selection: $ownerId)
            if snapshot.hardwareCatalog.isEmpty {
                CCNote("The hardware catalogue is empty. Refresh an account under Accounts & Gates.")
            }
            Picker("Hardware", selection: $hardwareKey) {
                ForEach(snapshot.hardwareCatalog, id: \.hardware_key) { item in
                    let rate = item.calibrated_rate_mcu_h.map { "\(CC.cu($0)) CU/h measured" }
                        ?? "not measured"
                    Text("\(SafetyEngine.hardwareLabel(item.hardware_key)) · \(rate)")
                        .tag(item.hardware_key)
                }
            }
            .font(CC.body)
            hardwareDetail
            Picker("Workload", selection: $workload) {
                ForEach(launchWorkloads, id: \.self) { Text(CC.workload($0)).tag($0) }
            }
            .font(CC.body)
            Picker("On Mac sleep", selection: $sleepPolicy) {
                Text("Stop on sleep").tag(SleepPolicy.stopOnSleep)
                Text("Keep running").tag(SleepPolicy.keepRunning)
            }
            .pickerStyle(.segmented)
            .font(CC.body)
            if sleepPolicy == .keepRunning {
                CCNote(
                    "Sleep risk: the runtime continues and uses compute units while this Mac sleeps. A sleeping Mac cannot send a stop.",
                    tone: HudInk.warning(scheme))
            }
            HStack(spacing: 8) {
                Text("Time limit").font(CC.body).accessibilityHidden(true)
                Slider(value: $ttlMinutes, in: 5...240, step: 5) {
                    Text("Time limit")
                }
                .labelsHidden()
                .accessibilityValue("\(minutes) minutes")
                TextField("Minutes", value: $ttlMinutes, format: .number.precision(.fractionLength(0)))
                    .textFieldStyle(.roundedBorder)
                    .font(CC.body.monospacedDigit())
                    .multilineTextAlignment(.trailing)
                    .frame(width: 56)
                    .accessibilityLabel("Time limit in minutes")
                Text("min").font(CC.note).foregroundStyle(HudInk.muted(scheme))
            }
            HStack(spacing: 8) {
                Text("Job label").font(CC.body).accessibilityHidden(true)
                TextField("Job label", text: $jobLabel)
                    .labelsHidden()
                    .textFieldStyle(.roundedBorder)
                    .font(CC.body)
                    .accessibilityLabel("Job label")
            }
        }
    }

    private var hardwareDetail: some View {
        let account = account(accountId)
        func state(_ passed: Bool) -> String { passed ? "pass" : "not passed" }
        let gates = "G1 \(state(account?.g1Passed == true)) · "
            + "G4 \(state(SafetyEngine.gatePassed("G4", in: snapshot))) · "
            + "G11 \(state(account?.g11Passed == true))"
        var lines: [String] = []
        if let hardware {
            lines.append(
                "\(hardware.eligible ? "Eligible" : "Not eligible") · \(hardware.allocatable ? "allocatable" : "not allocatable")"
                    + (hardware.rate_observed_wall_s.map { " · measured \(CC.time($0))" } ?? ""))
        }
        if let planning = SafetyEngine.planningRateMcuH(hardwareKey) {
            lines.append("Planning reference \(CC.rate(planning)). Admission does not use it.")
        }
        lines.append(gates)
        return CCNote(lines.joined(separator: "\n"))
    }

    private var forecast: some View {
        let draft = estimate
        let subject = account(accountId)?.profile.verifiedSubjectId
        return VStack(alignment: .leading, spacing: 8) {
            if let draft {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(label: "Rate, CU/h", value: CC.cu(draft.rateMcuH), numeric: true)
                    CCFact(
                        label: "Time limit + tail, s", value: "\(ttlS) + \(draft.tailS)",
                        numeric: true)
                    CCFact(
                        label: "Expected reservation, CU", value: CC.cu(draft.reservedMcu),
                        numeric: true)
                    CCFact(
                        label: "Approval ceiling (\(SafetyEngine.preGateTailS) s tail), CU",
                        value: CC.cu(draft.ceilingMcu), numeric: true)
                    CCFact(
                        label: "Combined rate after / cap, CU/h",
                        value: "\(CC.cu(draft.combinedRateMcuH)) / \(CC.cu(draft.maxCombinedRateMcuH))",
                        numeric: true)
                    CCFact(
                        label: "Current balance, CU",
                        value: draft.balanceMcu.map(CC.cu) ?? "unknown", numeric: true)
                    CCFact(
                        label: "Open reservations, CU", value: CC.cu(draft.openReservedMcu),
                        numeric: true)
                    CCFact(
                        label: "Balance after ceiling, CU",
                        value: draft.postAdmissionMcu.map(CC.cu) ?? "unknown", numeric: true)
                    CCFact(label: "Reserve floor, CU", value: CC.cu(draft.floorMcu), numeric: true)
                    CCFact(
                        label: "Owner budget after ceiling, CU",
                        value: draft.ownerRemainingAfterMcu.map(CC.cu) ?? "unknown", numeric: true)
                }
                ForEach(draft.warnings, id: \.self) { CCNote($0, tone: HudInk.warning(scheme)) }
                CCNote("Local forecast. The daemon decides, and it also counts delayed charges and overrun.")
            } else {
                CCNote(
                    "This hardware has no measured rate that admission accepts. The daemon refuses the launch.",
                    tone: HudInk.warning(scheme))
            }
            if subject == nil {
                CCNote("Verify the Google identity of this account before you approve.", tone: HudInk.warning(scheme))
            }
            Button("Approve with Touch ID") {
                guard let draft, let account = account(accountId) else { return }
                let request = RuntimeApprovalRequest(
                    profile_id: account.profile.profileId, owner_id: ownerId,
                    hardware_key: hardwareKey, workload: workload, sleep_policy: sleepPolicy,
                    max_ttl_s: ttlS, max_reservation_mcu: draft.ceilingMcu,
                    expires_wall_s: Int64(Date().timeIntervalSince1970) + approvalLifetimeS)
                Task {
                    let result = await store.approveRuntime(request)
                    message = result.message
                }
            }
            .buttonStyle(CCButtonStyle(role: .focal))
            .disabled(draft == nil || subject == nil || ttlS == 0 || store.isControlBusy)
            .accessibilityHint("Approves one runtime with these exact values.")
            if let message {
                CCNote(message, tone: HudInk.primary(scheme)).textSelection(.enabled)
            }
        }
    }

    // MARK: - Approvals and launch

    private var pendingRuntimeApprovals: some View {
        let pending = snapshot.pendingApprovals.filter {
            $0.kind == .runtime
                && store.issuedRuntimeJobLabels[$0.approval_id] != CanonicalG3IdleProbe.jobLabel
        }
        return CCSection(title: "Approved, not launched") {
            if pending.isEmpty {
                CCNote("No runtime approval is open.")
            } else {
                approvalGrid(pending) { approval in
                    Button("Launch Runtime") { launch(approval) }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(store.isControlBusy)
                        .accessibilityLabel("Launch runtime for approval \(approval.approval_id)")
                }
                if pending.contains(where: { store.issuedRuntimeApprovals[$0.approval_id] == nil }) {
                    CCNote("For an approval from another session, Launch takes workload, sleep policy and job label from the form above. The daemon refuses a mismatch and names the field.")
                }
            }
            refusal(calibration: false)
        }
    }

    private func launch(_ approval: ApprovalSummaryView) {
        let issued = store.issuedRuntimeApprovals[approval.approval_id]
        let request = RuntimeLeaseRequest(
            profile_id: approval.profile_id, owner_id: approval.owner_id,
            hardware_key: approval.hardware_key,
            workload: issued?.workload ?? workload,
            sleep_policy: issued?.sleep_policy ?? sleepPolicy,
            ttl_s: approval.max_ttl_s, tail_s: nil,
            job_label: jobLabel.isEmpty ? "interactive" : jobLabel,
            approval_id: approval.approval_id, replacing_lease_id: nil)
        Task { await store.requestRuntime(request) }
    }

    private func approvalGrid<Action: View>(
        _ approvals: [ApprovalSummaryView],
        @ViewBuilder action: @escaping (ApprovalSummaryView) -> Action
    ) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 7) {
            GridRow {
                CCHead(text: "Approval")
                CCHead(text: "Hardware")
                CCHead(text: "Max seconds", numeric: true)
                CCHead(text: "Max CU", numeric: true)
                CCHead(text: "Expires in", numeric: true)
                CCHead(text: "")
            }
            ForEach(approvals, id: \.approval_id) { approval in
                CCRule().gridCellUnsizedAxes(.horizontal)
                GridRow(alignment: .center) {
                    CCPair(
                        top: "\(approval.profile_id) · \(approval.owner_id)",
                        bottom: approval.approval_id)
                        .ccFill()
                    Text(SafetyEngine.hardwareLabel(approval.hardware_key)).font(CC.body)
                    CCNumber(column: "Maximum seconds", value: "\(approval.max_ttl_s)")
                    CCNumber(column: "Maximum CU", value: CC.cu(approval.max_reservation_mcu))
                    CCNumber(
                        column: "Expires in",
                        value: CC.countdown(to: approval.expires_wall_s, now: store.clockWallS))
                    action(approval).gridColumnAlignment(.trailing)
                }
            }
        }
    }

    @ViewBuilder
    private func refusal(calibration: Bool) -> some View {
        if let outcome = store.lastAdmission, outcome.isCalibration == calibration {
            if let leaseId = outcome.leaseId {
                CCNote("Admitted as \(leaseId). Follow it under Runtimes & Stop.", tone: HudInk.primary(scheme))
            } else {
                CCAlert(
                    title: "The daemon refused the launch",
                    message: SafetyEngine.refusalLines(outcome.decision).joined(separator: "\n"))
                CCNote(
                    "Proposed reservation \(CC.cu(outcome.decision.proposed_reserved_mcu)) CU · "
                        + "tail \(outcome.decision.effective_tail_s) s · combined "
                        + "\(CC.rate(outcome.decision.combined_rate_mcu_h)) · floor "
                        + "\(CC.cu(outcome.decision.required_floor_mcu)) CU · balance after "
                        + "\(CC.cu(outcome.decision.projected_post_admission_mcu)) CU")
            }
        }
    }

    // MARK: - Calibration C1

    private var calibration: some View {
        let pending = snapshot.pendingApprovals.filter {
            $0.kind == .calibration
                && ($0.diagnostic_sha256 == nil
                    || $0.diagnostic_sha256 == CanonicalCalibrationDiagnostic.sha256)
        }
        let account = account(calibrationAccountId)
        let verified = account?.profile.verifiedSubjectId != nil
        return CCSection(title: "Calibration C1", note: "One bounded measurement run.") {
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                CCFact(label: "Hardware", value: "GPU L4 STANDARD")
                CCFact(
                    label: "Limits",
                    value: "≤ \(CC.cu(CanonicalCalibrationDiagnostic.maxReservationMcu)) CU reserved · ≤ 1,200 s active")
                CCFact(label: "Program", value: "Read-only private diagnostic")
                CCFact(label: "SHA-256", value: CanonicalCalibrationDiagnostic.sha256)
                CCFact(label: "Local proxy", value: "Off during calibration")
            }
            HStack(alignment: .firstTextBaseline, spacing: 16) {
                VStack(alignment: .leading, spacing: 4) {
                    accountPicker("Account", selection: $calibrationAccountId)
                    CCNote("Google subject: \(account?.profile.verifiedSubjectId ?? "not verified yet")")
                        .textSelection(.enabled)
                }
                .frame(maxWidth: 340, alignment: .leading)
                ownerPicker("Owner", selection: $calibrationOwnerId)
                    .frame(maxWidth: 260, alignment: .leading)
                Spacer(minLength: 0)
                Button("Approve C1") {
                    guard let account else { return }
                    let request = CalibrationApprovalRequest(
                        profile_id: account.profile.profileId, owner_id: calibrationOwnerId,
                        hardware_key: CanonicalCalibrationDiagnostic.defaultHardwareKey,
                        diagnostic_sha256: CanonicalCalibrationDiagnostic.sha256,
                        max_ttl_s: CanonicalCalibrationDiagnostic.maxTtlS,
                        max_reservation_mcu: CanonicalCalibrationDiagnostic.maxReservationMcu,
                        expires_wall_s: Int64(Date().timeIntervalSince1970) + approvalLifetimeS)
                    Task { await store.approveCalibration(request) }
                }
                .buttonStyle(CCButtonStyle())
                .disabled(!verified || store.isControlBusy)
                .accessibilityHint("Asks for Touch ID or your password.")
            }
            if !verified {
                CCNote("The daemon refuses an approval until the Google identity of this account is verified.")
            }
            if pending.isEmpty {
                CCNote("No calibration approval is open.")
            } else {
                approvalGrid(pending) { approval in
                    let busy = snapshot.runtimeLeases.contains {
                        $0.workload == .calibration && $0.profile_id == approval.profile_id
                            && !$0.state.isTerminal
                    }
                    Button(busy ? "In use" : "Start C1") {
                        Task {
                            await store.startCalibration(
                                approvalId: approval.approval_id, profileId: approval.profile_id,
                                ttlS: min(approval.max_ttl_s, CanonicalCalibrationDiagnostic.maxTtlS))
                        }
                    }
                    .buttonStyle(CCButtonStyle(role: .focal))
                    .disabled(busy || store.isControlBusy)
                    .accessibilityLabel("Start calibration with approval \(approval.approval_id)")
                }
                if let outcome = store.lastAdmission, outcome.isCalibration, outcome.leaseId == nil,
                   pending.contains(where: { $0.approval_id == outcome.approvalId }) {
                    CCNote(
                        "Approval \(outcome.approvalId ?? "") is preserved after the refusal. Start it again when the reason is gone.",
                        tone: HudInk.primary(scheme))
                }
            }
            refusal(calibration: true)
        }
    }

    // MARK: - Safety Drills (G2 & G3)

    private var g3Hardware: HardwareCatalogItemView? {
        snapshot.hardwareCatalog.first {
            $0.hardware_key == CanonicalG3IdleProbe.defaultHardwareKey
        }
    }

    private var g3AdmissionRate: Int64? {
        guard let hw = g3Hardware, hw.allocatable else { return nil }
        return hw.calibrated_rate_mcu_h
    }

    private var g3Estimate: RuntimeLaunchEstimate? {
        guard let rate = g3AdmissionRate, let account = account(calibrationAccountId) else {
            return nil
        }
        return SafetyEngine.estimateLaunch(
            snapshot: snapshot, profileId: account.profile.profileId, ownerId: calibrationOwnerId,
            rateMcuH: rate, ttlS: CanonicalG3IdleProbe.defaultTtlS, nowWallS: store.clockWallS)
    }

    private var safetyDrills: some View {
        let account = account(calibrationAccountId)
        let verified = account?.profile.verifiedSubjectId != nil
        let pendingG2 = snapshot.pendingApprovals.filter {
            $0.kind == .calibration && $0.diagnostic_sha256 == CanonicalG2SignalProbe.sha256
        }
        let pendingG3 = snapshot.pendingApprovals.filter {
            $0.kind == .runtime
                && store.issuedRuntimeJobLabels[$0.approval_id] == CanonicalG3IdleProbe.jobLabel
        }
        let maxG3BurnMcu = g3AdmissionRate.map { ($0 * Int64(CanonicalG3IdleProbe.defaultTtlS) + 3_599) / 3_600 }
        return CCSection(
            title: "Safety Drills — G2 & G3",
            note: "Touch ID approved, zero-attach verification on \(account?.profile.displayLabel ?? "selected account")."
        ) {
            VStack(alignment: .leading, spacing: 14) {
                Text("G2 · SIGSTOP / SIGTERM probe")
                    .font(CC.body.weight(.semibold))
                    .foregroundStyle(HudInk.primary(scheme))
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(label: "Hardware", value: "GPU L4 STANDARD")
                    CCFact(
                        label: "Limits",
                        value: "≤ \(CC.cu(CanonicalG2SignalProbe.maxReservationMcu)) CU reserved · ≤ 600 s active · ~0.10 CU actual")
                    CCFact(label: "Program", value: "SIGSTOP state T -> queued SIGTERM -> SIGCONT checkpoint + cleanup")
                    CCFact(label: "SHA-256", value: CanonicalG2SignalProbe.sha256)
                    CCFact(label: "Local proxy", value: "Off during probe; daemon calls DELETE after result")
                }
                HStack(alignment: .firstTextBaseline, spacing: 16) {
                    CCNote("Uses the account and owner selected in Calibration C1 above.")
                    Spacer(minLength: 0)
                    Button("Approve G2") {
                        guard let account else { return }
                        let request = CalibrationApprovalRequest(
                            profile_id: account.profile.profileId, owner_id: calibrationOwnerId,
                            hardware_key: CanonicalG2SignalProbe.defaultHardwareKey,
                            diagnostic_sha256: CanonicalG2SignalProbe.sha256,
                            max_ttl_s: CanonicalG2SignalProbe.maxTtlS,
                            max_reservation_mcu: CanonicalG2SignalProbe.maxReservationMcu,
                            expires_wall_s: Int64(Date().timeIntervalSince1970) + approvalLifetimeS)
                        Task { await store.approveCalibration(request) }
                    }
                    .buttonStyle(CCButtonStyle())
                    .disabled(!verified || store.isControlBusy)
                    .accessibilityHint("Asks for Touch ID or your password to approve G2.")
                }
                if pendingG2.isEmpty {
                    CCNote("No G2 probe approval is open.")
                } else {
                    approvalGrid(pendingG2) { approval in
                        let busy = snapshot.runtimeLeases.contains {
                            $0.workload == .calibration && $0.profile_id == approval.profile_id
                                && !$0.state.isTerminal
                        }
                        Button(busy ? "In use" : "Start G2") {
                            Task {
                                await store.startCalibration(
                                    approvalId: approval.approval_id, profileId: approval.profile_id,
                                    ttlS: min(approval.max_ttl_s, CanonicalG2SignalProbe.maxTtlS),
                                    diagnosticSha256: CanonicalG2SignalProbe.sha256)
                            }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(busy || store.isControlBusy)
                        .accessibilityLabel("Start G2 signal probe with approval \(approval.approval_id)")
                    }
                }

                CCRule()

                Text("G3 · Unattended idle cutoff soak")
                    .font(CC.body.weight(.semibold))
                    .foregroundStyle(HudInk.primary(scheme))
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(
                        label: "Hardware",
                        value: g3AdmissionRate.map { "GPU L4 STANDARD · \(CC.cu($0)) CU/h measured" }
                            ?? "GPU L4 STANDARD · not calibrated")
                    CCFact(label: "Hard TTL", value: "120 min (7,200 s) · StopOnSleep")
                    CCFact(
                        label: "Reservation ceiling",
                        value: g3Estimate.map { "\(CC.cu($0.ceilingMcu)) CU" } ?? "unavailable")
                    CCFact(
                        label: "Max 2h burn",
                        value: maxG3BurnMcu.map { "≤ \(CC.cu($0)) CU ceiling" } ?? "unavailable")
                    CCFact(label: "Local proxy", value: "Off (passive list_runtimes only)")
                }
                HStack(alignment: .firstTextBaseline, spacing: 16) {
                    CCNote("Passes when Google drops the idle runtime twice (≥ 15 s apart); fails if it survives 120 min.")
                    Spacer(minLength: 0)
                    Button("Approve G3") {
                        guard let account, let draft = g3Estimate else { return }
                        let request = RuntimeApprovalRequest(
                            profile_id: account.profile.profileId, owner_id: calibrationOwnerId,
                            hardware_key: CanonicalG3IdleProbe.defaultHardwareKey,
                            workload: CanonicalG3IdleProbe.workload,
                            sleep_policy: CanonicalG3IdleProbe.sleepPolicy,
                            max_ttl_s: CanonicalG3IdleProbe.defaultTtlS,
                            max_reservation_mcu: draft.ceilingMcu,
                            expires_wall_s: Int64(Date().timeIntervalSince1970) + approvalLifetimeS)
                        Task {
                            let result = await store.approveRuntime(
                                request, jobLabel: CanonicalG3IdleProbe.jobLabel)
                            message = result.message
                        }
                    }
                    .buttonStyle(CCButtonStyle())
                    .disabled(!verified || g3Estimate == nil || store.isControlBusy)
                    .accessibilityHint("Asks for Touch ID or your password to approve G3.")
                }
                if pendingG3.isEmpty {
                    CCNote("No G3 soak approval is open.")
                } else {
                    approvalGrid(pendingG3) { approval in
                        Button("Start G3") {
                            let request = RuntimeLeaseRequest(
                                profile_id: approval.profile_id, owner_id: approval.owner_id,
                                hardware_key: approval.hardware_key,
                                workload: CanonicalG3IdleProbe.workload,
                                sleep_policy: CanonicalG3IdleProbe.sleepPolicy,
                                ttl_s: approval.max_ttl_s, tail_s: nil,
                                job_label: CanonicalG3IdleProbe.jobLabel,
                                approval_id: approval.approval_id, replacing_lease_id: nil)
                            Task { await store.requestRuntime(request) }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(store.isControlBusy)
                        .accessibilityLabel("Start G3 idle cutoff soak with approval \(approval.approval_id)")
                    }
                }
            }
        }
    }

    // MARK: - GCE ISO Build (Phase 1 Standard)

    private var gceBuildCard: some View {
        let verified = account(accountId)?.profile.verifiedSubjectId.map { !$0.isEmpty } == true
        let ready = verified
            && gceBundleUri.hasPrefix("gs://")
            && !gceBundleGen.isEmpty
            && gceBundleSha.count == 64
            && gceBootstrapSha.count == 64
        return CCSection(
            title: "GCE ISO Build (Standard · e2-standard-8)",
            note: "Max 60 min · 60 GB disk · $0.341250 reservation (< $0.50 breaker)."
        ) {
            Button("Approve GCE Build") {
                guard let acct = account(accountId) else { return }
                let spec = GceBuildSpec(
                    profile_id: acct.profile.profileId,
                    owner_id: "RedOrca",
                    project_id: "my-ai-searcher-1681174227601",
                    zone: "us-central1-a",
                    machine_type: "e2-standard-8",
                    provisioning_model: .standard,
                    disk_size_gb: 60,
                    vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64",
                    service_account: "redorca-iso-builder@my-ai-searcher-1681174227601.iam.gserviceaccount.com",
                    network: "global/networks/default",
                    bootstrap_sha256: gceBootstrapSha,
                    bundle_gcs_uri: gceBundleUri,
                    bundle_generation: gceBundleGen,
                    bundle_sha256: gceBundleSha,
                    output_gcs_prefix: "gs://my-ai-searcher-1681174227601-batch-processing/redorca/builds",
                    sleep_policy: .stopOnSleep
                )
                let req = GceApprovalRequest(
                    spec: spec,
                    max_ttl_s: 3_600,
                    max_reservation_uusd: 350_000,
                    expires_wall_s: Int64(Date().timeIntervalSince1970) + approvalLifetimeS
                )
                Task {
                    let res = await store.approveGceBuild(req)
                    gceMessage = res.message
                }
            }
            .buttonStyle(CCButtonStyle(role: .focal))
            .disabled(!ready || store.isControlBusy)
        } content: {
            VStack(alignment: .leading, spacing: 6) {
                TextField("Bundle GCS URI (gs://...)", text: $gceBundleUri)
                    .textFieldStyle(.roundedBorder).font(CC.code)
                TextField("Bundle GCS generation (digits)", text: $gceBundleGen)
                    .textFieldStyle(.roundedBorder).font(CC.code)
                TextField("Bundle SHA-256 (64 hex)", text: $gceBundleSha)
                    .textFieldStyle(.roundedBorder).font(CC.code)
                TextField("Bootstrap script SHA-256 (64 hex)", text: $gceBootstrapSha)
                    .textFieldStyle(.roundedBorder).font(CC.code)
                if let gceMessage { CCNote(gceMessage) }
            }
        }
    }
}

import SwiftUI
import UltraCockpitCore

/// The workload profiles that the daemon admits. Monitoring and calibration are not launches.
private let launchWorkloads: [WorkloadProfile] = [
    .interactiveCompute, .supervisedExecution, .unattendedExecution, .externalStorage,
    .agentExecution,
]

/// Task-led runtime launch composer, Calibration C1, Safety Drills (G2 & G3), and GCE ISO Build.
/// Uses one unified target resolver across every workflow and never falls back to `accounts.first`.
struct LaunchCalibrationView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot

    @State private var tracker = LaunchTargetTracker()
    @State private var selectionEpoch: UInt64 = 0
    @State private var selectedTask: LaunchTask = .runtime
    @State private var didChooseInitialTask = false
    @State private var ownerId = "ultra-cockpit"
    @State private var hardwareKey = CanonicalCalibrationDiagnostic.defaultHardwareKey
    @State private var workload: WorkloadProfile = .interactiveCompute
    @State private var sleepPolicy: SleepPolicy
    @State private var ttlMinutes = 30.0
    @State private var jobLabel = "interactive"
    @State private var gceDraftsByProfile: [String: GceFormDraft] = [:]
    @State private var feedback: LaunchScopedFeedback?
    @State private var issuedG2ApprovalIds: Set<String> = []
    @Environment(\.colorScheme) private var scheme

    init(store: CockpitStore, snapshot: CockpitSnapshot, initialSleepPolicy: SleepPolicy) {
        self.store = store
        self.snapshot = snapshot
        _sleepPolicy = State(initialValue: initialSleepPolicy)
    }

    // MARK: - Derived Scope & Readiness

    private var connected: Bool {
        store.daemonConnected && snapshot.daemonConnected
    }

    /// Synchronous pure target resolution — accurate even before `.onAppear`/`.onChange` fires.
    private var resolution: LaunchTargetResolution {
        tracker.synced(storeScope: store.selectedAccountId, snapshot: snapshot).resolution
    }

    private var targetAccount: AccountSnapshotView? {
        resolution.selectedAccount
    }

    private var activeProfileId: String? {
        resolution.activeProfileId
    }

    private var enabledAccounts: [AccountSnapshotView] {
        LaunchScope.enabledAccounts(in: snapshot)
    }

    private var targetBoundaryGuard: LaunchBoundaryGuard? {
        LaunchScope.evaluateTargetBoundary(
            resolution: resolution,
            snapshot: snapshot,
            daemonConnected: connected,
            isControlBusy: store.isControlBusy)
    }

    private var frozenScope: LaunchFrozenScope? {
        LaunchScope.frozenScope(
            resolution: resolution,
            storeSelectedAccountId: store.selectedAccountId,
            snapshot: snapshot,
            daemonConnected: connected,
            isControlBusy: store.isControlBusy,
            selectionEpoch: selectionEpoch)
    }

    private var minutes: UInt64 { SafetyEngine.boundedTtlMinutes(ttlMinutes) }
    private var ttlS: UInt64 { minutes * 60 }

    private var hardware: HardwareCatalogItemView? {
        snapshot.hardwareCatalog.first { $0.hardware_key == hardwareKey }
    }

    private var admissionRate: Int64? {
        guard let hardware, hardware.eligible, hardware.allocatable,
              let rate = hardware.calibrated_rate_mcu_h, rate > 0
        else { return nil }
        return rate
    }

    private var estimate: RuntimeLaunchEstimate? {
        guard connected, let rate = admissionRate, let account = targetAccount else { return nil }
        return SafetyEngine.estimateLaunch(
            snapshot: snapshot,
            profileId: account.profile.profileId,
            ownerId: ownerId,
            rateMcuH: rate,
            ttlS: ttlS,
            nowWallS: store.clockWallS)
    }

    private var currentGceDraft: GceFormDraft {
        guard let id = activeProfileId else { return GceFormDraft() }
        return gceDraftsByProfile[id] ?? GceFormDraft()
    }

    private func gceDraftBinding(_ keyPath: WritableKeyPath<GceFormDraft, String>) -> Binding<String> {
        Binding(
            get: { currentGceDraft[keyPath: keyPath] },
            set: { newValue in
                guard let id = activeProfileId else { return }
                var draft = gceDraftsByProfile[id] ?? GceFormDraft()
                draft[keyPath: keyPath] = newValue
                gceDraftsByProfile[id] = draft
            }
        )
    }

    // MARK: - Body

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            targetSection
            if targetAccount != nil {
                taskBar
                admissionOutcomeView(for: selectedTask)
                activeTaskContent
                    .panelReveal(on: selectedTask)
            }
        }
        .onAppear {
            commitTrackerAndDefaults()
            if !didChooseInitialTask {
                selectedTask = LaunchScope.initialTask(
                    for: activeProfileId,
                    lastAdmission: store.lastAdmission,
                    snapshot: snapshot)
                didChooseInitialTask = true
            }
            Task { _ = await store.refreshGceStatus() }
        }
        .onChange(of: store.selectedAccountId) { _, _ in
            selectionEpoch &+= 1
            commitTrackerAndDefaults()
            clearMismatchedFeedback()
        }
        .onChange(of: snapshot.snapshotSeq) { _, _ in
            let prevTarget = tracker.pinnedProfileId
            commitTrackerAndDefaults()
            if tracker.pinnedProfileId != prevTarget || targetAccount == nil {
                selectionEpoch &+= 1
            }
            clearMismatchedFeedback()
        }
    }

    private func commitTrackerAndDefaults() {
        tracker = tracker.synced(storeScope: store.selectedAccountId, snapshot: snapshot).tracker
        if hardware == nil, let first = snapshot.hardwareCatalog.first {
            hardwareKey = first.hardware_key
        }
        if !snapshot.owners.isEmpty,
           !snapshot.owners.contains(where: { $0.ownerId == ownerId }),
           let firstOwner = snapshot.owners.first
        {
            ownerId = firstOwner.ownerId
        }
    }

    private func clearMismatchedFeedback() {
        if let current = feedback, current.profileId != activeProfileId {
            feedback = nil
        }
    }

    private func recordFeedback(_ result: ActionResult, profileId: String, task: LaunchTask) {
        feedback = LaunchScopedFeedback(profileId: profileId, task: task, text: result.message)
    }

    // MARK: - Unified Target Scope & Identity Header

    private var targetSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 18) {
                    targetAccountControl
                    ownerControl
                    Spacer(minLength: 0)
                }
                VStack(alignment: .leading, spacing: 8) {
                    targetAccountControl
                    ownerControl
                }
            }

            if let account = targetAccount {
                targetIdentityFacts(for: account)
                if snapshot.reconciliationPending || account.reconciliationPending {
                    CCNote(
                        "Reconciliation hold is active. The daemon refuses new launches until reconciliation is cleared under Budgets & Settlements.",
                        tone: HudInk.warning(scheme))
                }
            }

            if let guardIssue = targetBoundaryGuard, guardIssue != .controlBusy {
                let isCritical: Bool = {
                    switch guardIssue {
                    case .disconnected, .targetDisabled, .targetMissing, .duplicateIdentity,
                         .monitorSubjectMismatch:
                        return true
                    case .noAccounts, .needsDeliberateChoice, .scopeChanged, .unverifiedIdentity,
                         .controlBusy:
                        return false
                    }
                }()
                CCAlert(
                    title: guardIssue.alertTitle,
                    message: guardIssue.message,
                    tone: isCritical ? HudInk.critical(scheme) : HudInk.warning(scheme))
            }
        }
    }

    @ViewBuilder
    private var targetAccountControl: some View {
        switch resolution {
        case .selected(let account, let lockedByStoreScope) where lockedByStoreScope:
            HStack(spacing: 6) {
                Text("Target account")
                    .font(CC.note)
                    .foregroundStyle(HudInk.muted(scheme))
                Text("\(account.profile.alias) (\(account.profile.profileId))")
                    .font(CC.strong)
                    .foregroundStyle(HudInk.primary(scheme))
                    .textSelection(.enabled)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Target account")
            .accessibilityValue("\(account.profile.alias) (\(account.profile.profileId))")
        case .unavailable(let profileId, let label, _) where store.selectedAccountId != nil:
            HStack(spacing: 6) {
                Text("Target account")
                    .font(CC.note)
                    .foregroundStyle(HudInk.muted(scheme))
                Text("\(label) (\(profileId)) · unavailable")
                    .font(CC.strong)
                    .foregroundStyle(HudInk.critical(scheme))
                    .textSelection(.enabled)
            }
        default:
            let selectionBinding = Binding<String>(
                get: {
                    switch resolution {
                    case .selected(let account, _): return account.profile.profileId
                    case .unavailable(let profileId, _, _): return "__unavailable__:\(profileId)"
                    case .noAccounts, .needsDeliberateChoice: return ""
                    }
                },
                set: { nextId in
                    guard !nextId.hasPrefix("__unavailable__:") else { return }
                    selectionEpoch &+= 1
                    tracker = tracker.choosingInAllScope(
                        nextId.isEmpty ? nil : nextId,
                        storeScope: store.selectedAccountId,
                        snapshot: snapshot
                    ).tracker
                    clearMismatchedFeedback()
                }
            )
            Picker("Target account", selection: selectionBinding) {
                Text("Choose an account…").tag("")
                if case .unavailable(let missingId, let missingLabel, let reason) = resolution {
                    let tag = reason == .disabled ? "disabled" : "removed"
                    Text("\(missingLabel) · \(tag)").tag("__unavailable__:\(missingId)")
                }
                ForEach(enabledAccounts) { item in
                    let suffix: String = {
                        if let dup = LaunchScope.duplicateProfileId(of: item, in: snapshot) {
                            return " · duplicate of \(dup)"
                        }
                        return LaunchScope.verifiedSubject(of: item) == nil ? " · unverified" : ""
                    }()
                    Text("\(item.profile.displayLabel)\(suffix)")
                        .tag(item.profile.profileId)
                }
            }
            .font(CC.body)
            .frame(maxWidth: 340, alignment: .leading)
            .disabled(store.isControlBusy)
            .accessibilityHint("Choose the exact target account before approving or launching.")
        }
    }

    private var ownerControl: some View {
        Group {
            if snapshot.owners.isEmpty {
                CCNote("No budget owners loaded.", tone: HudInk.warning(scheme))
            } else {
                Picker("Owner", selection: $ownerId) {
                    ForEach(snapshot.owners) { owner in
                        Text(owner.ownerId).tag(owner.ownerId)
                    }
                }
                .font(CC.body)
                .frame(maxWidth: 280, alignment: .leading)
                .disabled(selectedTask == .gceBuild)
                .help(
                    selectedTask == .gceBuild
                        ? "Phase 1 GCE ISO builds always charge budget owner RedOrca."
                        : "Project owner budget charged for this operation.")
            }
        }
    }

    private func targetIdentityFacts(for account: AccountSnapshotView) -> some View {
        let subject = LaunchScope.verifiedSubject(of: account)
        let identity = subject ?? "not verified"
        let cli = LaunchScope.cliIdentitySummary(for: account, in: snapshot)
        return CCNote("Google ID \(identity) · \(cli)", tone: subject == nil ? HudInk.warning(scheme) : nil)
            .help(LaunchScope.profileAuthDescription(account.profile))
            .textSelection(.enabled)
    }

    // MARK: - Task Selector Bar

    private var taskBar: some View {
        VStack(alignment: .leading, spacing: 6) {
            ViewThatFits(in: .horizontal) {
                taskButtons(shortLabels: false)
                taskButtons(shortLabels: true)
            }
            CCRule()
        }
    }

    private func taskButtons(shortLabels: Bool) -> some View {
        HStack(spacing: 6) {
            ForEach(LaunchTask.allCases) { item in
                let selected = selectedTask == item
                let openCount = LaunchScope.openApprovalCount(
                    for: item,
                    profileId: activeProfileId,
                    snapshot: snapshot,
                    gceStatus: store.gceStatus,
                    issuedJobLabels: store.issuedRuntimeJobLabels)
                let labelText = (shortLabels ? item.shortTitle : item.title)
                    + (openCount > 0 ? " (\(openCount))" : "")
                Button {
                    selectedTask = item
                } label: {
                    Text(labelText)
                        .font(CC.strong.monospacedDigit())
                        .foregroundStyle(selected ? HudInk.primary(scheme) : HudInk.secondary(scheme))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(
                            selected ? HudInk.primary(scheme).opacity(0.10) : .clear,
                            in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .fixedSize()
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(item.title)
                .accessibilityValue(openCount > 0 ? "\(openCount) open approval(s)" : "")
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
            Spacer(minLength: 0)
        }
    }

    @ViewBuilder
    private var activeTaskContent: some View {
        switch selectedTask {
        case .runtime:
            VStack(alignment: .leading, spacing: 22) {
                if !runtimeApprovals.isEmpty { pendingRuntimeApprovalsSection }
                runtimeComposerSection
            }
        case .calibrationC1:
            calibrationSection
        case .safetyDrills:
            safetyDrillsSection
        case .gceBuild:
            gceBuildSection
        }
    }

    // MARK: - Task 1: Runtime Launch

    private var runtimeComposerSection: some View {
        CCSection(title: "New runtime", note: "Approve with Touch ID, then launch.") {
            ViewThatFits(in: .horizontal) {
                // Measure the two columns at their useful widths. A long note can wrap.
                // Its single-line width must not push the approval below the entire form.
                HStack(alignment: .top, spacing: 20) {
                    runtimeForm.frame(minWidth: 310, idealWidth: 310, maxWidth: .infinity, alignment: .leading)
                    runtimeForecast.frame(minWidth: 300, idealWidth: 300, maxWidth: .infinity, alignment: .leading)
                }
                VStack(alignment: .leading, spacing: 16) {
                    runtimeForm
                    CCRule()
                    runtimeForecast
                }
            }
        }
    }

    private var runtimeForm: some View {
        let reservedLabelCollision = LaunchScope.normalizedRuntimeJobLabel(jobLabel) == nil
        return VStack(alignment: .leading, spacing: 8) {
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
            if reservedLabelCollision {
                CCNote(
                    "Job label \(CanonicalG3IdleProbe.jobLabel) is reserved for the G3 soak drill. Choose another label.",
                    tone: HudInk.warning(scheme))
            }
        }
    }

    private var hardwareDetail: some View {
        func state(_ passed: Bool) -> String { passed ? "pass" : "not passed" }
        var lines: [String] = []
        if let hardware {
            lines.append(
                "\(hardware.eligible ? "Eligible" : "Not eligible") · \(hardware.allocatable ? "allocatable" : "not allocatable")"
                    + (hardware.rate_observed_wall_s.map { " · measured \(CC.time($0))" } ?? ""))
        }
        if let account = targetAccount {
            lines.append(
                "Gates (\(account.profile.shortCode)): G1 \(state(account.g1Passed)) · "
                    + "G4 \(state(SafetyEngine.gatePassed("G4", in: snapshot))) · "
                    + "G11 \(state(account.g11Passed))")
        } else {
            lines.append("Select a target account to inspect account-scoped G1 and G11 gates.")
        }
        return CCNote(lines.joined(separator: "\n"))
    }

    private var runtimeForecast: some View {
        let draft = estimate
        let frozen = frozenScope
        let validJobLabel = LaunchScope.normalizedRuntimeJobLabel(jobLabel) != nil
        let canApprove = frozen != nil
            && draft != nil
            && !ownerId.isEmpty
            && ttlS > 0
            && validJobLabel
        return VStack(alignment: .leading, spacing: 8) {
            if !connected {
                CCNote("Reconnect to the daemon for a current forecast.")
            } else if let draft {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(label: "Approval ceiling, CU", value: CC.cu(draft.ceilingMcu), numeric: true)
                    CCFact(label: "Balance after ceiling / floor, CU",
                           value: "\(draft.postAdmissionMcu.map(CC.cu) ?? "unknown") / \(CC.cu(draft.floorMcu))",
                           numeric: true)
                    CCFact(label: "Combined rate / cap, CU/h",
                           value: "\(CC.cu(draft.combinedRateMcuH)) / \(CC.cu(draft.maxCombinedRateMcuH))",
                           numeric: true)
                }
                ForEach(draft.warnings, id: \.self) { CCNote($0, tone: HudInk.warning(scheme)) }
            } else {
                CCNote(
                    "This hardware has no measured rate that admission accepts. Run Calibration C1 first.",
                    tone: HudInk.warning(scheme))
            }

            let capturedFrozen = frozen
            let capturedOwner = ownerId
            let capturedHw = hardwareKey
            let capturedWorkload = workload
            let capturedSleep = sleepPolicy
            let capturedTtl = ttlS
            let capturedLabel = jobLabel
            Button("Approve with Touch ID") {
                guard let capturedFrozen else { return }
                Task {
                    let result = await LaunchScope.executeApproveRuntime(
                        frozen: capturedFrozen,
                        store: store,
                        ownerId: capturedOwner,
                        hardwareKey: capturedHw,
                        workload: capturedWorkload,
                        sleepPolicy: capturedSleep,
                        ttlS: capturedTtl,
                        rawJobLabel: capturedLabel,
                        liveSelectionEpoch: selectionEpoch)
                    recordFeedback(result, profileId: capturedFrozen.targetProfileId, task: .runtime)
                }
            }
            .buttonStyle(CCButtonStyle(role: .focal))
            .disabled(!canApprove)
            .accessibilityHint("Approves one runtime on the selected account with these exact values.")

            scopedFeedbackNote(for: .runtime)
            if let draft {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(label: "Current balance, CU", value: draft.balanceMcu.map(CC.cu) ?? "unknown", numeric: true)
                    CCFact(label: "Open reservations, CU", value: CC.cu(draft.openReservedMcu), numeric: true)
                    CCFact(label: "Rate, CU/h", value: CC.cu(draft.rateMcuH), numeric: true)
                    if let planning = SafetyEngine.planningRateMcuH(hardwareKey) {
                        CCFact(label: "Planning only, CU/h", value: CC.cu(planning), numeric: true)
                    }
                    CCFact(label: "Time limit + tail, s", value: "\(ttlS) + \(draft.tailS)", numeric: true)
                    CCFact(label: "Expected reservation, CU", value: CC.cu(draft.reservedMcu), numeric: true)
                    CCFact(label: "Owner budget after ceiling, CU",
                           value: draft.ownerRemainingAfterMcu.map(CC.cu) ?? "unknown", numeric: true)
                }
                CCNote("The local estimate uses a \(SafetyEngine.preGateTailS) s tail for the approval ceiling. The daemon decides admission.")
            }
        }
    }

    private var runtimeApprovals: [ApprovalSummaryView] {
        LaunchScope.runtimeApprovals(
            for: activeProfileId,
            in: snapshot,
            issuedJobLabels: store.issuedRuntimeJobLabels)
    }

    private var pendingRuntimeApprovalsSection: some View {
        let pending = runtimeApprovals
        let frozen = frozenScope
        let validFallbackLabel = LaunchScope.normalizedRuntimeJobLabel(jobLabel) != nil
        return CCSection(title: "Available approvals") {
            VStack(alignment: .leading, spacing: 10) {
                approvalRecords(pending) { approval in
                    let active = LaunchScope.isApprovalActive(approval, nowWallS: store.clockWallS)
                    let hasIssued = store.issuedRuntimeApprovals[approval.approval_id] != nil
                    let canLaunch = frozen != nil
                        && active
                        && (hasIssued || validFallbackLabel)
                    let capturedFrozen = frozen
                    let capturedWorkload = workload
                    let capturedSleep = sleepPolicy
                    let capturedLabel = jobLabel
                    Button(active ? "Launch Runtime" : "Expired") {
                        guard let capturedFrozen else { return }
                        Task {
                            let result = await LaunchScope.executeLaunchRuntime(
                                frozen: capturedFrozen,
                                store: store,
                                approvalId: approval.approval_id,
                                fallbackWorkload: capturedWorkload,
                                fallbackSleepPolicy: capturedSleep,
                                fallbackRawJobLabel: capturedLabel,
                                liveSelectionEpoch: selectionEpoch)
                            recordFeedback(
                                result, profileId: capturedFrozen.targetProfileId, task: .runtime)
                        }
                    }
                    .buttonStyle(CCButtonStyle(role: .focal))
                    .disabled(!canLaunch)
                    .accessibilityLabel("Launch runtime for approval \(approval.approval_id)")
                }
                if pending.contains(where: { store.issuedRuntimeApprovals[$0.approval_id] == nil }) {
                    CCNote("For an earlier session, check the workload, sleep policy and job label in the form below. The daemon checks the approval.")
                }
            }
        }
    }

    // MARK: - Task 2: Calibration C1

    private var calibrationSection: some View {
        let pending = LaunchScope.c1Approvals(for: activeProfileId, in: snapshot)
        let frozen = frozenScope
        let canApprove = frozen != nil && !ownerId.isEmpty
        return CCSection(title: "Calibration C1", note: "One bounded measurement run on the selected target.") {
            VStack(alignment: .leading, spacing: 12) {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(label: "Hardware", value: "GPU L4 STANDARD")
                    CCFact(
                        label: "Limits",
                        value: "≤ \(CC.cu(CanonicalCalibrationDiagnostic.maxReservationMcu)) CU reserved · ≤ 1,200 s active")
                    CCFact(label: "Program", value: "Read-only private diagnostic · Local proxy off")
                }
                HStack(alignment: .center, spacing: 16) {
                    CCNote(
                        targetAccount.map {
                            "Targets \($0.profile.displayLabel) (\($0.profile.profileId)) · owner \(ownerId)."
                        } ?? "Choose a target account above before approving Calibration C1.")
                    Spacer(minLength: 0)
                    let capturedFrozen = frozen
                    let capturedOwner = ownerId
                    Button("Approve C1") {
                        guard let capturedFrozen else { return }
                        Task {
                            let result = await LaunchScope.executeApproveCalibration(
                                frozen: capturedFrozen,
                                store: store,
                                ownerId: capturedOwner,
                                hardwareKey: CanonicalCalibrationDiagnostic.defaultHardwareKey,
                                diagnosticSha256: CanonicalCalibrationDiagnostic.sha256,
                                maxTtlS: CanonicalCalibrationDiagnostic.maxTtlS,
                                maxReservationMcu: CanonicalCalibrationDiagnostic.maxReservationMcu,
                                liveSelectionEpoch: selectionEpoch)
                            recordFeedback(
                                result, profileId: capturedFrozen.targetProfileId,
                                task: .calibrationC1)
                        }
                    }
                    .buttonStyle(CCButtonStyle(role: pending.isEmpty ? .focal : .plain))
                    .disabled(!canApprove)
                    .accessibilityHint("Asks for Touch ID or your login password to approve C1.")
                }

                scopedFeedbackNote(for: .calibrationC1)

                if activeProfileId == nil {
                    CCNote("Choose a target account above to inspect open Calibration C1 approvals.")
                } else if pending.isEmpty {
                    CCNote("No Calibration C1 approval is open for \(targetAccount?.profile.displayLabel ?? "this account").")
                } else {
                    approvalRecords(pending) { approval in
                        let busy = LaunchScope.isCalibrationBusy(
                            profileId: approval.profile_id, in: snapshot)
                        let active = LaunchScope.isApprovalActive(approval, nowWallS: store.clockWallS)
                        let canStart = frozen != nil && !busy && active
                        let capturedFrozen = frozen
                        let label = !active ? "Expired" : (busy ? "In use" : "Start C1")
                        Button(label) {
                            guard let capturedFrozen else { return }
                            Task {
                                let result = await LaunchScope.executeStartCalibration(
                                    frozen: capturedFrozen,
                                    store: store,
                                    approvalId: approval.approval_id,
                                    diagnosticSha256: CanonicalCalibrationDiagnostic.sha256,
                                    maxTtlCapS: CanonicalCalibrationDiagnostic.maxTtlS,
                                    liveSelectionEpoch: selectionEpoch)
                                recordFeedback(
                                    result, profileId: capturedFrozen.targetProfileId,
                                    task: .calibrationC1)
                            }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(!canStart)
                        .accessibilityLabel("Start calibration with approval \(approval.approval_id)")
                    }
                    if let outcome = LaunchScope.scopedAdmission(
                        store.lastAdmission,
                        for: .calibrationC1,
                        profileId: activeProfileId,
                        snapshot: snapshot,
                        issuedJobLabels: store.issuedRuntimeJobLabels,
                        g2ApprovalIds: issuedG2ApprovalIds),
                        outcome.leaseId == nil,
                        pending.contains(where: { $0.approval_id == outcome.approvalId })
                    {
                        CCNote(
                            "The refusal did not use approval \(outcome.approvalId ?? "").",
                            tone: HudInk.primary(scheme))
                            .textSelection(.enabled)
                    }
                }
                CCDisclosure(title: "Diagnostic SHA-256") {
                    Text(CanonicalCalibrationDiagnostic.sha256).font(CC.code).textSelection(.enabled)
                }
            }
        }
    }

    // MARK: - Task 3: Safety Drills (G2 & G3)

    private var g3Hardware: HardwareCatalogItemView? {
        snapshot.hardwareCatalog.first {
            $0.hardware_key == CanonicalG3IdleProbe.defaultHardwareKey
        }
    }

    private var g3AdmissionRate: Int64? {
        guard let hw = g3Hardware, hw.eligible, hw.allocatable,
              let rate = hw.calibrated_rate_mcu_h, rate > 0
        else { return nil }
        return rate
    }

    private var g3Estimate: RuntimeLaunchEstimate? {
        guard connected, let rate = g3AdmissionRate, let account = targetAccount else { return nil }
        return SafetyEngine.estimateLaunch(
            snapshot: snapshot,
            profileId: account.profile.profileId,
            ownerId: ownerId,
            rateMcuH: rate,
            ttlS: CanonicalG3IdleProbe.defaultTtlS,
            nowWallS: store.clockWallS)
    }

    private var safetyDrillsSection: some View {
        let frozen = frozenScope
        let pendingG2 = LaunchScope.g2Approvals(for: activeProfileId, in: snapshot)
        let pendingG3 = LaunchScope.g3Approvals(
            for: activeProfileId, in: snapshot, issuedJobLabels: store.issuedRuntimeJobLabels)
        let maxG3BurnMcu = g3AdmissionRate.map {
            ($0 * Int64(CanonicalG3IdleProbe.defaultTtlS) + 3_599) / 3_600
        }
        let targetName = targetAccount?.profile.displayLabel ?? "selected account"

        return CCSection(
            title: "Safety Drills — G2 & G3",
            note: "Touch ID approved, zero-attach verification on \(targetName)."
        ) {
            VStack(alignment: .leading, spacing: 16) {
                // G2 Drill
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: 12) {
                        Text("G2 · SIGSTOP / SIGTERM probe")
                            .font(CC.strong)
                            .foregroundStyle(HudInk.primary(scheme))
                        Text("GPU L4 · ≤ \(CC.cu(CanonicalG2SignalProbe.maxReservationMcu)) CU · ≤ 600 s")
                            .font(CC.note.monospacedDigit())
                            .foregroundStyle(HudInk.muted(scheme))
                        Spacer(minLength: 0)
                        let capturedFrozen = frozen
                        let capturedOwner = ownerId
                        Button("Approve G2") {
                            guard let capturedFrozen else { return }
                            Task {
                                let result = await LaunchScope.executeApproveCalibration(
                                    frozen: capturedFrozen,
                                    store: store,
                                    ownerId: capturedOwner,
                                    hardwareKey: CanonicalG2SignalProbe.defaultHardwareKey,
                                    diagnosticSha256: CanonicalG2SignalProbe.sha256,
                                    maxTtlS: CanonicalG2SignalProbe.maxTtlS,
                                    maxReservationMcu: CanonicalG2SignalProbe.maxReservationMcu,
                                    liveSelectionEpoch: selectionEpoch)
                                recordFeedback(
                                    result, profileId: capturedFrozen.targetProfileId,
                                    task: .safetyDrills)
                            }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(frozen == nil || ownerId.isEmpty)
                        .accessibilityHint("Asks for Touch ID or your login password to approve G2.")
                    }

                    CCDisclosure(title: "G2 protocol details & pinned SHA-256") {
                        Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                            CCFact(
                                label: "Program",
                                value: "SIGSTOP state T -> queued SIGTERM -> SIGCONT checkpoint + cleanup")
                            CCFact(label: "SHA-256", value: CanonicalG2SignalProbe.sha256)
                            CCFact(
                                label: "Local proxy",
                                value: "Off during probe; daemon calls DELETE after result")
                        }
                    }

                    if activeProfileId == nil {
                        CCNote("Choose a target account above to inspect open G2 approvals.")
                    } else if pendingG2.isEmpty {
                        CCNote("No G2 probe approval is open for \(targetName).")
                    } else {
                        approvalRecords(pendingG2) { approval in
                            let busy = LaunchScope.isCalibrationBusy(
                                profileId: approval.profile_id, in: snapshot)
                            let active = LaunchScope.isApprovalActive(
                                approval, nowWallS: store.clockWallS)
                            let canStart = frozen != nil && !busy && active
                            let capturedFrozen = frozen
                            let label = !active ? "Expired" : (busy ? "In use" : "Start G2")
                            Button(label) {
                                guard let capturedFrozen else { return }
                                issuedG2ApprovalIds.insert(approval.approval_id)
                                Task {
                                    let result = await LaunchScope.executeStartCalibration(
                                        frozen: capturedFrozen,
                                        store: store,
                                        approvalId: approval.approval_id,
                                        diagnosticSha256: CanonicalG2SignalProbe.sha256,
                                        maxTtlCapS: CanonicalG2SignalProbe.maxTtlS,
                                        liveSelectionEpoch: selectionEpoch)
                                    recordFeedback(
                                        result, profileId: capturedFrozen.targetProfileId,
                                        task: .safetyDrills)
                                }
                            }
                            .buttonStyle(CCButtonStyle(role: .focal))
                            .disabled(!canStart)
                            .accessibilityLabel("Start G2 signal probe with approval \(approval.approval_id)")
                        }
                    }
                }

                CCRule()

                // G3 Drill
                VStack(alignment: .leading, spacing: 8) {
                    HStack(alignment: .firstTextBaseline, spacing: 12) {
                        Text("G3 · Unattended idle cutoff soak")
                            .font(CC.strong)
                            .foregroundStyle(HudInk.primary(scheme))
                        Text("120 min (7,200 s) · StopOnSleep")
                            .font(CC.note.monospacedDigit())
                            .foregroundStyle(HudInk.muted(scheme))
                        Spacer(minLength: 0)
                        let capturedFrozen = frozen
                        let capturedOwner = ownerId
                        Button("Approve G3") {
                            guard let capturedFrozen else { return }
                            Task {
                                let result = await LaunchScope.executeApproveG3(
                                    frozen: capturedFrozen,
                                    store: store,
                                    ownerId: capturedOwner,
                                    liveSelectionEpoch: selectionEpoch)
                                recordFeedback(
                                    result, profileId: capturedFrozen.targetProfileId,
                                    task: .safetyDrills)
                            }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                        .disabled(frozen == nil || g3Estimate == nil || ownerId.isEmpty)
                        .accessibilityHint("Asks for Touch ID or your login password to approve G3.")
                    }

                    Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                        CCFact(
                            label: "Hardware",
                            value: g3AdmissionRate.map { "GPU L4 STANDARD · \(CC.cu($0)) CU/h measured" }
                                ?? "GPU L4 STANDARD · not calibrated")
                        CCFact(
                            label: "Reservation ceiling",
                            value: g3Estimate.map { "\(CC.cu($0.ceilingMcu)) CU" } ?? "unavailable")
                        CCFact(
                            label: "Max 2h burn",
                            value: maxG3BurnMcu.map { "≤ \(CC.cu($0)) CU ceiling" } ?? "unavailable")
                        CCFact(label: "Local proxy", value: "Off (passive list_runtimes only)")
                    }
                    CCNote("Passes when Google drops the idle runtime twice (≥ 15 s apart); fails if it survives 120 min.")

                    if activeProfileId == nil {
                        CCNote("Choose a target account above to inspect open G3 approvals.")
                    } else if pendingG3.isEmpty {
                        CCNote("No G3 soak approval is open for \(targetName).")
                    } else {
                        approvalRecords(pendingG3) { approval in
                            let active = LaunchScope.isApprovalActive(
                                approval, nowWallS: store.clockWallS)
                            let canStart = frozen != nil && active
                            let capturedFrozen = frozen
                            Button(active ? "Start G3" : "Expired") {
                                guard let capturedFrozen else { return }
                                Task {
                                    let result = await LaunchScope.executeStartG3(
                                        frozen: capturedFrozen,
                                        store: store,
                                        approvalId: approval.approval_id,
                                        liveSelectionEpoch: selectionEpoch)
                                    recordFeedback(
                                        result, profileId: capturedFrozen.targetProfileId,
                                        task: .safetyDrills)
                                }
                            }
                            .buttonStyle(CCButtonStyle(role: .focal))
                            .disabled(!canStart)
                            .accessibilityLabel("Start G3 idle cutoff soak with approval \(approval.approval_id)")
                        }
                    }
                }

                scopedFeedbackNote(for: .safetyDrills)
            }
        }
    }

    // MARK: - Task 4: GCE ISO Build (Phase 1 Standard)

    private var gceBuildSection: some View {
        let frozen = frozenScope
        let draft = currentGceDraft
        let projectId = LaunchScope.validGcpProjectId(of: targetAccount)
        let problems = LaunchScope.gceFormProblems(account: targetAccount, draft: draft)
        let specReady = targetAccount.flatMap { LaunchScope.buildGceSpec(account: $0, draft: draft) } != nil
        let canApprove = frozen != nil && specReady
        let pendingGce = LaunchScope.gceApprovals(for: activeProfileId, in: store.gceStatus)
        let openGce = LaunchScope.openGceLeases(for: activeProfileId, in: store.gceStatus)

        return CCSection(
            title: "GCE ISO Build (Standard · e2-standard-8)",
            note: "Max 60 min · 60 GB disk · $0.341250 reservation (< $0.50 breaker) · owner RedOrca."
        ) {
            HStack(spacing: 8) {
                Button("Refresh GCE") {
                    Task { _ = await store.refreshGceStatus() }
                }
                .buttonStyle(CCButtonStyle())
                .disabled(!connected)

                let capturedFrozen = frozen
                let capturedDraft = draft
                Button("Approve GCE Build") {
                    guard let capturedFrozen else { return }
                    Task {
                        let result = await LaunchScope.executeApproveGceBuild(
                            frozen: capturedFrozen,
                            store: store,
                            draft: capturedDraft,
                            liveSelectionEpoch: selectionEpoch)
                        recordFeedback(
                            result, profileId: capturedFrozen.targetProfileId, task: .gceBuild)
                    }
                }
                .buttonStyle(CCButtonStyle(role: .focal))
                .disabled(!canApprove)
            }
        } content: {
            VStack(alignment: .leading, spacing: 10) {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    CCFact(
                        label: "GCP project",
                        value: projectId ?? "not configured on selected account",
                        tone: projectId == nil ? HudInk.warning(scheme) : nil)
                    CCFact(label: "Budget owner", value: "RedOrca")
                    CCFact(label: "Machine & zone", value: "e2-standard-8 · us-central1-a · StopOnSleep")
                }

                let bundlePlaceholder = projectId.map {
                    "Bundle GCS URI (gs://\($0)-batch-processing/redorca/bundles/…)"
                } ?? "Bundle GCS URI (gs://…)"

                VStack(alignment: .leading, spacing: 6) {
                    TextField(bundlePlaceholder, text: gceDraftBinding(\.bundleUri))
                        .textFieldStyle(.roundedBorder)
                        .font(CC.code)
                        .disabled(targetAccount == nil || projectId == nil)
                        .accessibilityLabel("Bundle GCS URI")
                    TextField("Bundle GCS generation (digits)", text: gceDraftBinding(\.bundleGeneration))
                        .textFieldStyle(.roundedBorder)
                        .font(CC.code)
                        .disabled(targetAccount == nil || projectId == nil)
                        .accessibilityLabel("Bundle GCS generation")
                    TextField("Bundle SHA-256 (64 lowercase hex)", text: gceDraftBinding(\.bundleSha256))
                        .textFieldStyle(.roundedBorder)
                        .font(CC.code)
                        .disabled(targetAccount == nil || projectId == nil)
                        .accessibilityLabel("Bundle SHA-256")
                    TextField("Bootstrap script SHA-256 (64 lowercase hex)", text: gceDraftBinding(\.bootstrapSha256))
                        .textFieldStyle(.roundedBorder)
                        .font(CC.code)
                        .disabled(targetAccount == nil || projectId == nil)
                        .accessibilityLabel("Bootstrap script SHA-256")
                }

                ForEach(problems, id: \.self) {
                    CCNote($0, tone: HudInk.warning(scheme))
                }
                scopedFeedbackNote(for: .gceBuild)

                CCRule()

                if store.gceStatus == nil || store.gceStatusUnavailable {
                    CCNote(
                        "GCE build status is currently unavailable. Refresh GCE when connected.",
                        tone: HudInk.warning(scheme))
                } else if activeProfileId == nil {
                    CCNote("Choose a target account above to inspect open GCE approvals and builds.")
                } else {
                    if pendingGce.isEmpty {
                        CCNote("No GCE build approval is open for \(targetAccount?.profile.displayLabel ?? "this account").")
                    } else {
                        CCRecords(
                            rows: pendingGce,
                            id: { $0.approval_id },
                            title: "GCE Approval",
                            columns: ["Max seconds", "Max USD", "Expires in"],
                            actionWidth: 0,
                            metrics: { item in
                                [
                                    CCMetric(name: "Max seconds", value: "\(item.max_ttl_s)"),
                                    CCMetric(
                                        name: "Max USD",
                                        value: CockpitFormatters.usd(item.max_reservation_uusd)),
                                    CCMetric(
                                        name: "Expires in",
                                        value: CC.countdown(to: item.expires_wall_s, now: store.clockWallS)),
                                ]
                            },
                            identity: { item in
                                CCPair(
                                    top: item.approval_id,
                                    bottom: "\(item.profile_id) · \(item.project_id) · \(item.machine_type)",
                                    code: true)
                            },
                            actions: { _ in EmptyView() })
                    }

                    if !openGce.isEmpty {
                        Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                            ForEach(openGce) { lease in
                                CCFact(
                                    label: "Active GCE build",
                                    value: "\(lease.build_id) · \(lease.instance_name) · \(lease.state.shortLabel) · follow or stop under Runtimes & Stop")
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: - Shared Scoped Tables & Outcomes

    private func approvalRecords<Action: View>(
        _ approvals: [ApprovalSummaryView],
        @ViewBuilder action: @escaping (ApprovalSummaryView) -> Action
    ) -> some View {
        CCRecords(
            rows: approvals,
            id: { $0.approval_id },
            title: "Approval",
            columns: ["Max seconds", "Max CU", "Expires in"],
            actionWidth: 140,
            metrics: { approval in
                let expired = !LaunchScope.isApprovalActive(approval, nowWallS: store.clockWallS)
                return [
                    CCMetric(name: "Max seconds", value: "\(approval.max_ttl_s)"),
                    CCMetric(name: "Max CU", value: CC.cu(approval.max_reservation_mcu)),
                    CCMetric(
                        name: "Expires in",
                        value: CC.countdown(to: approval.expires_wall_s, now: store.clockWallS),
                        tone: expired ? HudInk.warning(scheme) : nil),
                ]
            },
            identity: { approval in
                VStack(alignment: .leading, spacing: 3) {
                    CCPair(
                        top: approval.approval_id,
                        bottom: "\(approval.profile_id) · \(approval.owner_id) · \(SafetyEngine.hardwareLabel(approval.hardware_key))",
                        code: true)
                    if selectedTask == .runtime {
                        let issued = store.issuedRuntimeApprovals[approval.approval_id]
                        let policy = issued?.sleep_policy ?? sleepPolicy
                        let savedLabel = store.issuedRuntimeJobLabels[approval.approval_id]
                        let source = issued == nil || savedLabel == nil ? "Form values" : "Approved"
                        CCNote("\(source) · \(savedLabel ?? jobLabel) · \(CC.workload(issued?.workload ?? workload)) · \(CC.sleep(policy))",
                               tone: policy == .keepRunning ? HudInk.warning(scheme) : nil)
                            .textSelection(.enabled)
                        if policy == .keepRunning {
                            CCNote("This job uses compute units while the Mac sleeps.", tone: HudInk.warning(scheme))
                        }
                    }
                }
            },
            actions: action)
    }

    @ViewBuilder
    private func scopedFeedbackNote(for task: LaunchTask) -> some View {
        if let feedback,
           feedback.profileId == activeProfileId,
           feedback.task == task
        {
            CCNote(feedback.text, tone: HudInk.primary(scheme))
                .textSelection(.enabled)
        }
    }

    @ViewBuilder
    private func admissionOutcomeView(for task: LaunchTask) -> some View {
        if let outcome = LaunchScope.scopedAdmission(
            store.lastAdmission,
            for: task,
            profileId: activeProfileId,
            snapshot: snapshot,
            issuedJobLabels: store.issuedRuntimeJobLabels,
            g2ApprovalIds: issuedG2ApprovalIds)
        {
            if let leaseId = outcome.leaseId {
                CCNote(
                    "Admitted as \(leaseId). Follow it under Runtimes & Stop.",
                    tone: HudInk.primary(scheme))
                    .textSelection(.enabled)
            } else {
                let retry = outcome.decision.reasons.contains { $0.code == "LaneOccupied" }
                    ? "Check Runtimes & Stop. Retry when the lane is free and all other checks pass."
                    : "Retry after you resolve the refusal."
                CCAlert(
                    title: "The daemon refused the launch",
                    message: (SafetyEngine.refusalLines(outcome.decision) + [retry]).joined(separator: "\n"))
                CCNote(
                    "Proposed reservation \(CC.cu(outcome.decision.proposed_reserved_mcu)) CU · "
                        + "tail \(outcome.decision.effective_tail_s) s · combined "
                        + "\(CC.rate(outcome.decision.combined_rate_mcu_h)) · floor "
                        + "\(CC.cu(outcome.decision.required_floor_mcu)) CU · balance after "
                        + "\(CC.cu(outcome.decision.projected_post_admission_mcu)) CU")
                    .textSelection(.enabled)
            }
        }
    }
}

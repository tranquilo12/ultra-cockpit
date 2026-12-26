import Foundation
import UltraCockpitCore

/// Specialist workflows inside `LaunchCalibrationView`. Task selection avoids rendering all four
/// workflows as one long page while keeping every workflow one click away.
enum LaunchTask: String, CaseIterable, Identifiable, Sendable {
    case runtime
    case calibrationC1
    case safetyDrills
    case gceBuild

    var id: String { rawValue }

    var title: String {
        switch self {
        case .runtime: "Runtime Launch"
        case .calibrationC1: "Calibration C1"
        case .safetyDrills: "Safety Drills (G2 & G3)"
        case .gceBuild: "GCE ISO Build"
        }
    }

    var shortTitle: String {
        switch self {
        case .runtime: "Runtime"
        case .calibrationC1: "Calibration C1"
        case .safetyDrills: "Safety Drills"
        case .gceBuild: "GCE Build"
        }
    }
}

/// Why a previously selected target profile cannot be used. Operations never retarget silently.
enum UnavailableTargetReason: Equatable, Sendable {
    case disabled
    case missing
}

/// Resolved target account state for `LaunchCalibrationView`.
enum LaunchTargetResolution: Equatable, Sendable {
    case noAccounts
    case needsDeliberateChoice
    case selected(account: AccountSnapshotView, lockedByStoreScope: Bool)
    case unavailable(profileId: String, displayLabel: String, reason: UnavailableTargetReason)

    var selectedAccount: AccountSnapshotView? {
        guard case .selected(let account, _) = self else { return nil }
        return account
    }

    var activeProfileId: String? {
        selectedAccount?.profile.profileId
    }
}

/// Tracks target selection across snapshot updates and scope switches without ever falling back
/// to `accounts.first` when multiple accounts exist or when a chosen target disappears/disables.
struct LaunchTargetTracker: Equatable, Sendable {
    private(set) var pinnedProfileId: String?
    private(set) var lastObservedStoreScope: String?

    init(pinnedProfileId: String? = nil, lastObservedStoreScope: String? = nil) {
        self.pinnedProfileId = pinnedProfileId
        self.lastObservedStoreScope = lastObservedStoreScope
    }

    /// Pure resolution that works on the very first render pass before `.onAppear`/`.onChange`.
    func synced(
        storeScope rawStoreScope: String?,
        snapshot: CockpitSnapshot
    ) -> (tracker: LaunchTargetTracker, resolution: LaunchTargetResolution) {
        let storeScope = rawStoreScope.flatMap { $0.isEmpty ? nil : $0 }
        let ordered = snapshot.accounts.sorted { $0.profile.displayOrder < $1.profile.displayOrder }

        var next = self

        // 1. Explicit panel/store account scope locks the target strictly to that profile.
        if let scopeId = storeScope {
            next.pinnedProfileId = scopeId
            next.lastObservedStoreScope = scopeId
            return (next, Self.resolvePinned(scopeId, in: ordered, lockedByStoreScope: true))
        }

        // 2. Store scope is nil ("All"). Check whether we just transitioned out of a scoped account.
        if let previousScope = lastObservedStoreScope {
            next.lastObservedStoreScope = nil
            if let prevAccount = ordered.first(where: { $0.profile.profileId == previousScope }) {
                if !prevAccount.profile.enabled {
                    // CockpitStore cleared selectedAccountId because the target became disabled.
                    // Latch the disabled target so we never retarget to a remaining account.
                    next.pinnedProfileId = previousScope
                    return (
                        next,
                        .unavailable(
                            profileId: previousScope,
                            displayLabel: prevAccount.profile.displayLabel,
                            reason: .disabled)
                    )
                }
                // Operator deliberately switched scope from a healthy single account to All.
                if ordered.count > 1 {
                    next.pinnedProfileId = nil
                    return (next, .needsDeliberateChoice)
                }
                next.pinnedProfileId = prevAccount.profile.profileId
                return (next, .selected(account: prevAccount, lockedByStoreScope: false))
            } else {
                // CockpitStore cleared selectedAccountId because the target disappeared.
                next.pinnedProfileId = previousScope
                return (
                    next,
                    .unavailable(
                        profileId: previousScope,
                        displayLabel: previousScope,
                        reason: .missing)
                )
            }
        }

        // 3. Store scope remained nil ("All"). Honor an existing pinned target without fallback.
        if let pinned = pinnedProfileId {
            return (next, Self.resolvePinned(pinned, in: ordered, lockedByStoreScope: false))
        }

        // 4. Unpinned "All" scope: auto-select only in a true single-account configuration.
        if ordered.isEmpty {
            return (next, .noAccounts)
        }
        if ordered.count == 1, let sole = ordered.first {
            next.pinnedProfileId = sole.profile.profileId
            if sole.profile.enabled {
                return (next, .selected(account: sole, lockedByStoreScope: false))
            }
            return (
                next,
                .unavailable(
                    profileId: sole.profile.profileId,
                    displayLabel: sole.profile.displayLabel,
                    reason: .disabled)
            )
        }
        return (next, .needsDeliberateChoice)
    }

    /// Deliberate operator account choice while in `All` scope (`storeScope == nil`).
    func choosingInAllScope(
        _ profileId: String?,
        storeScope rawStoreScope: String?,
        snapshot: CockpitSnapshot
    ) -> (tracker: LaunchTargetTracker, resolution: LaunchTargetResolution) {
        let storeScope = rawStoreScope.flatMap { $0.isEmpty ? nil : $0 }
        guard storeScope == nil else {
            return synced(storeScope: storeScope, snapshot: snapshot)
        }
        var next = self
        next.lastObservedStoreScope = nil
        let chosen = profileId.flatMap { $0.isEmpty ? nil : $0 }
        next.pinnedProfileId = chosen
        return next.synced(storeScope: nil, snapshot: snapshot)
    }

    private static func resolvePinned(
        _ profileId: String,
        in ordered: [AccountSnapshotView],
        lockedByStoreScope: Bool
    ) -> LaunchTargetResolution {
        guard let found = ordered.first(where: { $0.profile.profileId == profileId }) else {
            return .unavailable(profileId: profileId, displayLabel: profileId, reason: .missing)
        }
        guard found.profile.enabled else {
            return .unavailable(
                profileId: profileId,
                displayLabel: found.profile.displayLabel,
                reason: .disabled)
        }
        return .selected(account: found, lockedByStoreScope: lockedByStoreScope)
    }
}

/// Frozen scope and identity captured when a control renders, re-checked live before any IPC call.
struct LaunchFrozenScope: Equatable, Sendable {
    let storeSelectedAccountId: String?
    let targetProfileId: String
    let verifiedSubjectId: String
    let selectionEpoch: UInt64

    init(
        storeSelectedAccountId: String?,
        targetProfileId: String,
        verifiedSubjectId: String,
        selectionEpoch: UInt64 = 0
    ) {
        self.storeSelectedAccountId = storeSelectedAccountId
        self.targetProfileId = targetProfileId
        self.verifiedSubjectId = verifiedSubjectId
        self.selectionEpoch = selectionEpoch
    }
}

/// Scoped transient feedback so an approval/refusal message never leaks across accounts or tasks.
struct LaunchScopedFeedback: Equatable, Sendable {
    let profileId: String
    let task: LaunchTask
    let text: String
}

/// Per-account GCE draft inputs so typing on one profile never populates another profile's form.
struct GceFormDraft: Equatable, Sendable {
    var bundleUri: String = ""
    var bundleGeneration: String = ""
    var bundleSha256: String = ""
    var bootstrapSha256: String = ""
}

/// Concrete reason why an action boundary is blocked.
enum LaunchBoundaryGuard: Equatable, Sendable {
    case disconnected
    case noAccounts
    case needsDeliberateChoice
    case targetDisabled(label: String)
    case targetMissing(profileId: String)
    case scopeChanged
    case duplicateIdentity(otherProfileId: String)
    case unverifiedIdentity(label: String)
    case monitorSubjectMismatch(observed: String, verified: String)
    case controlBusy

    var alertTitle: String {
        switch self {
        case .disconnected: "Daemon disconnected"
        case .noAccounts: "No account configured"
        case .needsDeliberateChoice: "Choose a target account"
        case .targetDisabled, .targetMissing: "Target account unavailable"
        case .scopeChanged: "Account scope changed"
        case .duplicateIdentity: "Duplicate Google identity"
        case .unverifiedIdentity: "Google identity not verified"
        case .monitorSubjectMismatch: "Google subject mismatch"
        case .controlBusy: "Control request in progress"
        }
    }

    var message: String {
        switch self {
        case .disconnected:
            "Values shown are the last known ones. Reconnect the daemon before approving or launching."
        case .noAccounts:
            "Add and verify an account under Accounts & Gates before approving or launching."
        case .needsDeliberateChoice:
            "Choose one target account to see the forecast, approvals and launch controls."
        case .targetDisabled(let label):
            "Account \(label) is disabled. Select an enabled account."
        case .targetMissing(let id):
            "Account \(id) is no longer in the daemon snapshot. Select an enabled account."
        case .scopeChanged:
            "The selected account scope changed. Review the target account and try again."
        case .duplicateIdentity(let other):
            "This profile is signed into the same Google account as \(other). Disable or re-authenticate the duplicate profile under Accounts & Gates."
        case .unverifiedIdentity(let label):
            "Refresh and verify the Google identity of \(label) under Accounts & Gates before approving or launching."
        case .monitorSubjectMismatch(let observed, let verified):
            "Latest Colab check observed subject \(CC.short(observed)), which differs from verified profile subject \(CC.short(verified)). Refresh the account first."
        case .controlBusy:
            "Another approval or launch is currently waiting for authorization or the daemon."
        }
    }
}

/// Pure domain rules and live `@MainActor` boundary executor for `LaunchCalibrationView`.
enum LaunchScope {
    static let approvalLifetimeS: Int64 = 900

    static func enabledAccounts(in snapshot: CockpitSnapshot) -> [AccountSnapshotView] {
        snapshot.accounts.filter(\.profile.enabled)
            .sorted { $0.profile.displayOrder < $1.profile.displayOrder }
    }

    static func verifiedSubject(of account: AccountSnapshotView) -> String? {
        guard let raw = account.profile.verifiedSubjectId?
            .trimmingCharacters(in: .whitespacesAndNewlines),
            !raw.isEmpty
        else { return nil }
        return raw
    }

    /// Detects both daemon-flagged duplicates (`duplicateOfProfileId`) and unflagged duplicate
    /// Google subject IDs shared across enabled profiles.
    static func duplicateProfileId(
        of account: AccountSnapshotView,
        in snapshot: CockpitSnapshot
    ) -> String? {
        if let explicit = account.duplicateOfProfileId?
            .trimmingCharacters(in: .whitespacesAndNewlines),
            !explicit.isEmpty
        {
            return explicit
        }
        guard let subject = verifiedSubject(of: account) else { return nil }
        for other in snapshot.accounts where other.profile.enabled && other.profile.profileId != account.profile.profileId {
            guard verifiedSubject(of: other) == subject else { continue }
            // If `other` already marks itself as a duplicate of `account`, `account` remains the canonical primary.
            if other.duplicateOfProfileId == account.profile.profileId { continue }
            return other.profile.profileId
        }
        return nil
    }

    static func monitorSubjectMismatch(
        of account: AccountSnapshotView
    ) -> (observed: String, verified: String)? {
        guard let verified = verifiedSubject(of: account),
              let observed = (account.monitor ?? account.colabApi?.monitor)?.check?.accountId?
                  .trimmingCharacters(in: .whitespacesAndNewlines),
              !observed.isEmpty,
              observed != verified
        else { return nil }
        return (observed, verified)
    }

    static func profileAuthDescription(_ profile: AccountProfileView) -> String {
        if profile.colabAuth == "adc" {
            if let cfg = profile.gcloudConfig, !cfg.isEmpty {
                return "ADC · gcloud \(cfg)"
            }
            return "ADC"
        }
        return "OAuth · \(profile.keychainService)/\(profile.keychainAccount)"
    }

    /// Explicitly distinguishes host `agy` CLI identity from the selected daemon profile.
    static func cliIdentitySummary(
        for account: AccountSnapshotView,
        in snapshot: CockpitSnapshot
    ) -> String {
        let target = account.profile.alias
        guard let cli = snapshot.accounts.first(where: { $0.profile.enabled && $0.agy?.isActiveCliAccount == true }) else {
            return "CLI unlinked · Launch target \(target)"
        }
        if cli.id == account.id { return "CLI and launch target · \(target)" }
        return "Active agy CLI: \(cli.profile.displayLabel) · Launch target \(target)"
    }

    /// Evaluates target readiness before task-specific parameter checks.
    static func evaluateTargetBoundary(
        resolution: LaunchTargetResolution,
        snapshot: CockpitSnapshot,
        daemonConnected: Bool,
        isControlBusy: Bool
    ) -> LaunchBoundaryGuard? {
        if !daemonConnected || !snapshot.daemonConnected {
            return .disconnected
        }
        switch resolution {
        case .noAccounts:
            return .noAccounts
        case .needsDeliberateChoice:
            return .needsDeliberateChoice
        case .unavailable(let profileId, let label, let reason):
            return reason == .disabled ? .targetDisabled(label: label) : .targetMissing(profileId: profileId)
        case .selected(let account, _):
            return profileIssue(account, in: snapshot) ?? (isControlBusy ? .controlBusy : nil)
        }
    }

    /// Use the same identity policy for the form, the click and the return from Touch ID.
    static func profileIssue(
        _ account: AccountSnapshotView, in snapshot: CockpitSnapshot
    ) -> LaunchBoundaryGuard? {
        guard account.profile.enabled else { return .targetDisabled(label: account.profile.displayLabel) }
        if let other = duplicateProfileId(of: account, in: snapshot) {
            return .duplicateIdentity(otherProfileId: other)
        }
        guard verifiedSubject(of: account) != nil,
              (account.monitor ?? account.colabApi?.monitor)?.check?.issue != "identity" else {
            return .unverifiedIdentity(label: account.profile.displayLabel)
        }
        if let mismatch = monitorSubjectMismatch(of: account) {
            return .monitorSubjectMismatch(observed: mismatch.observed, verified: mismatch.verified)
        }
        return nil
    }

    static func frozenScope(
        resolution: LaunchTargetResolution,
        storeSelectedAccountId: String?,
        snapshot: CockpitSnapshot,
        daemonConnected: Bool,
        isControlBusy: Bool,
        selectionEpoch: UInt64 = 0
    ) -> LaunchFrozenScope? {
        guard evaluateTargetBoundary(
            resolution: resolution,
            snapshot: snapshot,
            daemonConnected: daemonConnected,
            isControlBusy: isControlBusy) == nil,
            let account = resolution.selectedAccount,
            let subject = verifiedSubject(of: account)
        else { return nil }
        let normalizedScope = storeSelectedAccountId.flatMap { $0.isEmpty ? nil : $0 }
        if let normalizedScope, normalizedScope != account.profile.profileId {
            return nil
        }
        return LaunchFrozenScope(
            storeSelectedAccountId: normalizedScope,
            targetProfileId: account.profile.profileId,
            verifiedSubjectId: subject,
            selectionEpoch: selectionEpoch)
    }

    // MARK: - Scoped Projections (Strict Profile Filtering)

    static func normalizedRuntimeJobLabel(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        let candidate = trimmed.isEmpty ? "interactive" : trimmed
        if candidate == CanonicalG3IdleProbe.jobLabel {
            return nil
        }
        return candidate
    }

    static func runtimeApprovals(
        for profileId: String?,
        in snapshot: CockpitSnapshot,
        issuedJobLabels: [String: String]
    ) -> [ApprovalSummaryView] {
        guard let profileId else { return [] }
        return snapshot.pendingApprovals.filter {
            $0.profile_id == profileId
                && $0.kind == .runtime
                && $0.consumed_by_lease_id == nil
                && issuedJobLabels[$0.approval_id] != CanonicalG3IdleProbe.jobLabel
        }
    }

    static func c1Approvals(
        for profileId: String?,
        in snapshot: CockpitSnapshot
    ) -> [ApprovalSummaryView] {
        guard let profileId else { return [] }
        return snapshot.pendingApprovals.filter {
            $0.profile_id == profileId
                && $0.kind == .calibration
                && $0.consumed_by_lease_id == nil
                && ($0.diagnostic_sha256 == nil
                    || $0.diagnostic_sha256 == CanonicalCalibrationDiagnostic.sha256)
        }
    }

    static func g2Approvals(
        for profileId: String?,
        in snapshot: CockpitSnapshot
    ) -> [ApprovalSummaryView] {
        guard let profileId else { return [] }
        return snapshot.pendingApprovals.filter {
            $0.profile_id == profileId
                && $0.kind == .calibration
                && $0.consumed_by_lease_id == nil
                && $0.diagnostic_sha256 == CanonicalG2SignalProbe.sha256
        }
    }

    static func g3Approvals(
        for profileId: String?,
        in snapshot: CockpitSnapshot,
        issuedJobLabels: [String: String]
    ) -> [ApprovalSummaryView] {
        guard let profileId else { return [] }
        return snapshot.pendingApprovals.filter {
            $0.profile_id == profileId
                && $0.kind == .runtime
                && $0.consumed_by_lease_id == nil
                && issuedJobLabels[$0.approval_id] == CanonicalG3IdleProbe.jobLabel
        }
    }

    static func gceApprovals(
        for profileId: String?,
        in gceStatus: GceStatusView?
    ) -> [GceApprovalSummaryView] {
        guard let profileId, let gceStatus else { return [] }
        return gceStatus.pending_gce_approvals.filter {
            $0.profile_id == profileId && $0.consumed_by_lease_id == nil
        }
    }

    static func openGceLeases(
        for profileId: String?,
        in gceStatus: GceStatusView?
    ) -> [GceLeaseView] {
        guard let profileId, let gceStatus else { return [] }
        return gceStatus.gce_leases.filter {
            $0.profile_id == profileId && !$0.state.isTerminal
        }
    }

    static func openApprovalCount(
        for task: LaunchTask,
        profileId: String?,
        snapshot: CockpitSnapshot,
        gceStatus: GceStatusView?,
        issuedJobLabels: [String: String]
    ) -> Int {
        switch task {
        case .runtime:
            runtimeApprovals(for: profileId, in: snapshot, issuedJobLabels: issuedJobLabels).count
        case .calibrationC1:
            c1Approvals(for: profileId, in: snapshot).count
        case .safetyDrills:
            g2Approvals(for: profileId, in: snapshot).count
                + g3Approvals(for: profileId, in: snapshot, issuedJobLabels: issuedJobLabels).count
        case .gceBuild:
            gceApprovals(for: profileId, in: gceStatus).count
        }
    }

    static func isApprovalActive(_ approval: ApprovalSummaryView, nowWallS: Int64) -> Bool {
        approval.consumed_by_lease_id == nil && approval.expires_wall_s > nowWallS
    }

    static func isCalibrationBusy(profileId: String, in snapshot: CockpitSnapshot) -> Bool {
        snapshot.runtimeLeases.contains {
            $0.workload == .calibration && $0.profile_id == profileId && !$0.state.isTerminal
        }
    }

    /// Scopes `store.lastAdmission` strictly to the active target profile AND matching workflow.
    static func scopedAdmission(
        _ outcome: AdmissionOutcome?,
        for task: LaunchTask,
        profileId: String?,
        snapshot: CockpitSnapshot,
        issuedJobLabels: [String: String],
        g2ApprovalIds: Set<String>
    ) -> AdmissionOutcome? {
        guard let outcome, let profileId, outcome.profileId == profileId else { return nil }
        let isG2Approval: Bool = {
            guard let id = outcome.approvalId else { return false }
            if g2ApprovalIds.contains(id) { return true }
            return snapshot.pendingApprovals.contains {
                $0.approval_id == id && $0.diagnostic_sha256 == CanonicalG2SignalProbe.sha256
            }
        }()
        let isG3Approval: Bool = {
            guard let id = outcome.approvalId else { return false }
            return issuedJobLabels[id] == CanonicalG3IdleProbe.jobLabel
        }()

        switch task {
        case .runtime:
            return (!outcome.isCalibration && !isG3Approval) ? outcome : nil
        case .calibrationC1:
            return (outcome.isCalibration && !isG2Approval) ? outcome : nil
        case .safetyDrills:
            return (outcome.isCalibration && isG2Approval) || (!outcome.isCalibration && isG3Approval)
                ? outcome : nil
        case .gceBuild:
            return nil
        }
    }

    static func initialTask(
        for profileId: String?,
        lastAdmission: AdmissionOutcome?,
        snapshot: CockpitSnapshot
    ) -> LaunchTask {
        guard let profileId, let outcome = lastAdmission, outcome.profileId == profileId else {
            return .runtime
        }
        if outcome.isCalibration {
            let isG2 = outcome.approvalId.map { id in
                snapshot.pendingApprovals.contains {
                    $0.approval_id == id && $0.diagnostic_sha256 == CanonicalG2SignalProbe.sha256
                }
            } ?? false
            return isG2 ? .safetyDrills : .calibrationC1
        }
        return .runtime
    }

    // MARK: - GCE Validation (Matches ultra-domain evaluate_gce_admission)

    static func validGcpProjectId(of account: AccountSnapshotView?) -> String? {
        guard let raw = account?.profile.gcpProjectId?
            .trimmingCharacters(in: .whitespacesAndNewlines),
            !raw.isEmpty,
            raw.count <= 63,
            raw.utf8.allSatisfy({
                ($0 >= UInt8(ascii: "a") && $0 <= UInt8(ascii: "z"))
                    || ($0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9"))
                    || $0 == UInt8(ascii: "-")
            })
        else { return nil }
        return raw
    }

    static func isValidGsUri(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.hasPrefix("gs://")
            && trimmed.count > 6
            && !trimmed.contains(where: \.isWhitespace)
    }

    static func isValidDigits(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        return !trimmed.isEmpty
            && trimmed.utf8.allSatisfy { $0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9") }
    }

    static func isValidLowerHexSha256(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.count == 64 else { return false }
        return trimmed.utf8.allSatisfy {
            ($0 >= UInt8(ascii: "0") && $0 <= UInt8(ascii: "9"))
                || ($0 >= UInt8(ascii: "a") && $0 <= UInt8(ascii: "f"))
        }
    }

    static func gceFormProblems(
        account: AccountSnapshotView?,
        draft: GceFormDraft
    ) -> [String] {
        guard let account else { return [] }
        var problems: [String] = []
        if validGcpProjectId(of: account) == nil {
            problems.append(
                "No valid GCP project ID is configured on \(account.profile.displayLabel). Configure it under Accounts & Gates.")
        }
        if !draft.bundleUri.isEmpty && !isValidGsUri(draft.bundleUri) {
            problems.append("Bundle GCS URI must begin with gs:// and contain no spaces.")
        }
        if !draft.bundleGeneration.isEmpty && !isValidDigits(draft.bundleGeneration) {
            problems.append("Bundle generation must contain digits only.")
        }
        if !draft.bundleSha256.isEmpty && !isValidLowerHexSha256(draft.bundleSha256) {
            problems.append("Bundle SHA-256 must be 64 lowercase hexadecimal characters.")
        }
        if !draft.bootstrapSha256.isEmpty && !isValidLowerHexSha256(draft.bootstrapSha256) {
            problems.append("Bootstrap SHA-256 must be 64 lowercase hexadecimal characters.")
        }
        return problems
    }

    static func buildGceSpec(
        account: AccountSnapshotView,
        draft: GceFormDraft
    ) -> GceBuildSpec? {
        guard let projectId = validGcpProjectId(of: account),
              isValidGsUri(draft.bundleUri),
              isValidDigits(draft.bundleGeneration),
              isValidLowerHexSha256(draft.bundleSha256),
              isValidLowerHexSha256(draft.bootstrapSha256)
        else { return nil }
        let uri = draft.bundleUri.trimmingCharacters(in: .whitespacesAndNewlines)
        let gen = draft.bundleGeneration.trimmingCharacters(in: .whitespacesAndNewlines)
        let bundleSha = draft.bundleSha256.trimmingCharacters(in: .whitespacesAndNewlines)
        let bootSha = draft.bootstrapSha256.trimmingCharacters(in: .whitespacesAndNewlines)
        return GceBuildSpec(
            profile_id: account.profile.profileId,
            owner_id: "RedOrca",
            project_id: projectId,
            zone: "us-central1-a",
            machine_type: "e2-standard-8",
            provisioning_model: .standard,
            disk_size_gb: 60,
            vm_image: "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64",
            service_account: "redorca-iso-builder@\(projectId).iam.gserviceaccount.com",
            network: "global/networks/default",
            bootstrap_sha256: bootSha,
            bundle_gcs_uri: uri,
            bundle_generation: gen,
            bundle_sha256: bundleSha,
            output_gcs_prefix: "gs://\(projectId)-batch-processing/redorca/builds",
            sleep_policy: .stopOnSleep
        )
    }

    // MARK: - Live Action Boundary Verification & Execution

    /// Re-verifies live store connection, scope, account status, and identity right before IPC.
    @MainActor
    static func verifyLiveBoundary(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        liveSelectionEpoch: UInt64? = nil
    ) -> Result<(CockpitSnapshot, AccountSnapshotView), ActionResult> {
        guard let frozen else {
            return .failure(ActionResult(ok: false, message: "Select a valid, verified target account first."))
        }
        if let liveSelectionEpoch, liveSelectionEpoch != frozen.selectionEpoch {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.scopeChanged.message))
        }
        guard store.isPanelVisible, store.daemonConnected,
              let liveSnapshot = store.snapshot, liveSnapshot.daemonConnected
        else {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.disconnected.message))
        }
        guard !store.isControlBusy else {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.controlBusy.message))
        }
        let liveScope = store.selectedAccountId.flatMap { $0.isEmpty ? nil : $0 }
        guard liveScope == frozen.storeSelectedAccountId else {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.scopeChanged.message))
        }
        if let liveScope, liveScope != frozen.targetProfileId {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.scopeChanged.message))
        }
        guard let liveAccount = liveSnapshot.accounts.first(where: { $0.profile.profileId == frozen.targetProfileId }) else {
            return .failure(
                ActionResult(
                    ok: false,
                    message: LaunchBoundaryGuard.targetMissing(profileId: frozen.targetProfileId).message))
        }
        if let issue = profileIssue(liveAccount, in: liveSnapshot) {
            return .failure(ActionResult(ok: false, message: issue.message))
        }
        guard verifiedSubject(of: liveAccount) == frozen.verifiedSubjectId else {
            return .failure(ActionResult(ok: false, message: LaunchBoundaryGuard.scopeChanged.message))
        }
        return .success((liveSnapshot, liveAccount))
    }

    @MainActor
    private static func verifyLiveApproval(
        _ approvalId: String,
        expectedKind: ApprovalKind,
        expectedProfileId: String,
        expectedDiagnosticSha: String?? = nil,
        in liveSnapshot: CockpitSnapshot,
        nowWallS: Int64
    ) -> Result<ApprovalSummaryView, ActionResult> {
        guard let live = liveSnapshot.pendingApprovals.first(where: { $0.approval_id == approvalId }) else {
            return .failure(ActionResult(ok: false, message: "Approval \(approvalId) is no longer open."))
        }
        guard live.profile_id == expectedProfileId, live.kind == expectedKind else {
            return .failure(ActionResult(ok: false, message: "Approval \(approvalId) does not match the selected target."))
        }
        guard live.consumed_by_lease_id == nil else {
            return .failure(ActionResult(ok: false, message: "Approval \(approvalId) was already consumed."))
        }
        guard live.expires_wall_s > nowWallS else {
            return .failure(ActionResult(ok: false, message: "Approval \(approvalId) has expired."))
        }
        if let expectedDiagnosticSha {
            if let requiredSha = expectedDiagnosticSha {
                if requiredSha == CanonicalCalibrationDiagnostic.sha256 {
                    guard live.diagnostic_sha256 == nil || live.diagnostic_sha256 == requiredSha else {
                        return .failure(ActionResult(ok: false, message: "Approval \(approvalId) is for a different diagnostic."))
                    }
                } else {
                    guard live.diagnostic_sha256 == requiredSha else {
                        return .failure(ActionResult(ok: false, message: "Approval \(approvalId) is for a different diagnostic."))
                    }
                }
            }
        }
        return .success(live)
    }

    private static func validAdmissionRate(
        for hardwareKey: String,
        in snapshot: CockpitSnapshot
    ) -> Int64? {
        guard let hw = snapshot.hardwareCatalog.first(where: { $0.hardware_key == hardwareKey }),
              hw.eligible, hw.allocatable,
              let rate = hw.calibrated_rate_mcu_h, rate > 0
        else { return nil }
        return rate
    }

    private static func validOwner(_ ownerId: String, in snapshot: CockpitSnapshot) -> Bool {
        !ownerId.isEmpty && snapshot.owners.contains { $0.ownerId == ownerId }
    }

    @MainActor
    private static func approvalExpiryWallS(store: CockpitStore) -> Int64 {
        max(Int64(Date().timeIntervalSince1970), store.liveWallS) + approvalLifetimeS
    }

    @MainActor
    static func executeApproveRuntime(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        ownerId: String,
        hardwareKey: String,
        workload: WorkloadProfile,
        sleepPolicy: SleepPolicy,
        ttlS: UInt64,
        rawJobLabel: String,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            guard validOwner(ownerId, in: liveSnapshot), ttlS > 0 else {
                return ActionResult(ok: false, message: "Choose a valid owner and time limit.")
            }
            guard let jobLabel = normalizedRuntimeJobLabel(rawJobLabel) else {
                return ActionResult(
                    ok: false,
                    message: "Job label \(CanonicalG3IdleProbe.jobLabel) is reserved for the G3 soak drill.")
            }
            guard let rate = validAdmissionRate(for: hardwareKey, in: liveSnapshot) else {
                return ActionResult(ok: false, message: "Selected hardware has no measured allocatable rate.")
            }
            let estimate = SafetyEngine.estimateLaunch(
                snapshot: liveSnapshot,
                profileId: liveAccount.profile.profileId,
                ownerId: ownerId,
                rateMcuH: rate,
                ttlS: ttlS,
                nowWallS: store.liveWallS)
            let request = RuntimeApprovalRequest(
                profile_id: liveAccount.profile.profileId,
                owner_id: ownerId,
                hardware_key: hardwareKey,
                workload: workload,
                sleep_policy: sleepPolicy,
                max_ttl_s: ttlS,
                max_reservation_mcu: estimate.ceilingMcu,
                expires_wall_s: approvalExpiryWallS(store: store))
            return await store.approveRuntime(request, jobLabel: jobLabel)
        }
    }

    @MainActor
    static func executeLaunchRuntime(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        approvalId: String,
        fallbackWorkload: WorkloadProfile,
        fallbackSleepPolicy: SleepPolicy,
        fallbackRawJobLabel: String,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            let now = max(store.clockWallS, store.liveWallS)
            switch verifyLiveApproval(
                approvalId, expectedKind: .runtime,
                expectedProfileId: liveAccount.profile.profileId,
                in: liveSnapshot, nowWallS: now)
            {
            case .failure(let err): return err
            case .success(let liveApproval):
                guard store.issuedRuntimeJobLabels[approvalId] != CanonicalG3IdleProbe.jobLabel else {
                    return ActionResult(ok: false, message: "Approval \(approvalId) belongs to the G3 drill.")
                }
                let issued = store.issuedRuntimeApprovals[approvalId]
                if let issued {
                    guard issued.profile_id == liveApproval.profile_id,
                          issued.owner_id == liveApproval.owner_id,
                          issued.hardware_key == liveApproval.hardware_key
                    else {
                        return ActionResult(
                            ok: false,
                            message: "Approval \(approvalId) metadata does not match the recorded request.")
                    }
                }
                let jobLabel: String
                if let frozenLabel = store.issuedRuntimeJobLabels[approvalId] {
                    jobLabel = frozenLabel
                } else if let normalized = normalizedRuntimeJobLabel(fallbackRawJobLabel) {
                    jobLabel = normalized
                } else {
                    return ActionResult(
                        ok: false,
                        message: "Job label \(CanonicalG3IdleProbe.jobLabel) is reserved for the G3 soak drill.")
                }
                let request = RuntimeLeaseRequest(
                    profile_id: liveApproval.profile_id,
                    owner_id: liveApproval.owner_id,
                    hardware_key: liveApproval.hardware_key,
                    workload: issued?.workload ?? fallbackWorkload,
                    sleep_policy: issued?.sleep_policy ?? fallbackSleepPolicy,
                    ttl_s: liveApproval.max_ttl_s,
                    tail_s: nil,
                    job_label: jobLabel,
                    approval_id: liveApproval.approval_id,
                    replacing_lease_id: nil)
                return await store.requestRuntime(request)
            }
        }
    }

    @MainActor
    static func executeApproveCalibration(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        ownerId: String,
        hardwareKey: String,
        diagnosticSha256: String,
        maxTtlS: UInt64,
        maxReservationMcu: Int64,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            guard validOwner(ownerId, in: liveSnapshot) else {
                return ActionResult(ok: false, message: "Choose a valid owner.")
            }
            let request = CalibrationApprovalRequest(
                profile_id: liveAccount.profile.profileId,
                owner_id: ownerId,
                hardware_key: hardwareKey,
                diagnostic_sha256: diagnosticSha256,
                max_ttl_s: maxTtlS,
                max_reservation_mcu: maxReservationMcu,
                expires_wall_s: approvalExpiryWallS(store: store))
            return await store.approveCalibration(request)
        }
    }

    @MainActor
    static func executeStartCalibration(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        approvalId: String,
        diagnosticSha256: String,
        maxTtlCapS: UInt64,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            guard !isCalibrationBusy(profileId: liveAccount.profile.profileId, in: liveSnapshot) else {
                return ActionResult(ok: false, message: "A calibration lease is already active on \(liveAccount.profile.displayLabel).")
            }
            let now = max(store.clockWallS, store.liveWallS)
            switch verifyLiveApproval(
                approvalId, expectedKind: .calibration,
                expectedProfileId: liveAccount.profile.profileId,
                expectedDiagnosticSha: .some(diagnosticSha256),
                in: liveSnapshot, nowWallS: now)
            {
            case .failure(let err): return err
            case .success(let liveApproval):
                return await store.startCalibration(
                    approvalId: liveApproval.approval_id,
                    profileId: liveApproval.profile_id,
                    ttlS: min(liveApproval.max_ttl_s, maxTtlCapS),
                    diagnosticSha256: diagnosticSha256)
            }
        }
    }

    @MainActor
    static func executeApproveG3(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        ownerId: String,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            guard validOwner(ownerId, in: liveSnapshot) else {
                return ActionResult(ok: false, message: "Choose a valid owner.")
            }
            guard let rate = validAdmissionRate(
                for: CanonicalG3IdleProbe.defaultHardwareKey, in: liveSnapshot)
            else {
                return ActionResult(ok: false, message: "L4 hardware must be calibrated before approving G3.")
            }
            let estimate = SafetyEngine.estimateLaunch(
                snapshot: liveSnapshot,
                profileId: liveAccount.profile.profileId,
                ownerId: ownerId,
                rateMcuH: rate,
                ttlS: CanonicalG3IdleProbe.defaultTtlS,
                nowWallS: store.liveWallS)
            let request = RuntimeApprovalRequest(
                profile_id: liveAccount.profile.profileId,
                owner_id: ownerId,
                hardware_key: CanonicalG3IdleProbe.defaultHardwareKey,
                workload: CanonicalG3IdleProbe.workload,
                sleep_policy: CanonicalG3IdleProbe.sleepPolicy,
                max_ttl_s: CanonicalG3IdleProbe.defaultTtlS,
                max_reservation_mcu: estimate.ceilingMcu,
                expires_wall_s: approvalExpiryWallS(store: store))
            return await store.approveRuntime(request, jobLabel: CanonicalG3IdleProbe.jobLabel)
        }
    }

    @MainActor
    static func executeStartG3(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        approvalId: String,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (liveSnapshot, liveAccount)):
            let now = max(store.clockWallS, store.liveWallS)
            switch verifyLiveApproval(
                approvalId, expectedKind: .runtime,
                expectedProfileId: liveAccount.profile.profileId,
                in: liveSnapshot, nowWallS: now)
            {
            case .failure(let err): return err
            case .success(let liveApproval):
                guard store.issuedRuntimeJobLabels[approvalId] == CanonicalG3IdleProbe.jobLabel else {
                    return ActionResult(ok: false, message: "Approval \(approvalId) is not a G3 soak approval.")
                }
                let request = RuntimeLeaseRequest(
                    profile_id: liveApproval.profile_id,
                    owner_id: liveApproval.owner_id,
                    hardware_key: liveApproval.hardware_key,
                    workload: CanonicalG3IdleProbe.workload,
                    sleep_policy: CanonicalG3IdleProbe.sleepPolicy,
                    ttl_s: liveApproval.max_ttl_s,
                    tail_s: nil,
                    job_label: CanonicalG3IdleProbe.jobLabel,
                    approval_id: liveApproval.approval_id,
                    replacing_lease_id: nil)
                return await store.requestRuntime(request)
            }
        }
    }

    @MainActor
    static func executeApproveGceBuild(
        frozen: LaunchFrozenScope?,
        store: CockpitStore,
        draft: GceFormDraft,
        liveSelectionEpoch: UInt64? = nil
    ) async -> ActionResult {
        switch verifyLiveBoundary(
            frozen: frozen, store: store, liveSelectionEpoch: liveSelectionEpoch)
        {
        case .failure(let err): return err
        case .success(let (_, liveAccount)):
            guard let spec = buildGceSpec(account: liveAccount, draft: draft) else {
                return ActionResult(
                    ok: false,
                    message: "Complete all GCE build inputs and ensure a valid GCP project ID is configured on \(liveAccount.profile.displayLabel).")
            }
            let request = GceApprovalRequest(
                spec: spec,
                max_ttl_s: 3_600,
                max_reservation_uusd: 350_000,
                expires_wall_s: approvalExpiryWallS(store: store))
            return await store.approveGceBuild(request)
        }
    }
}

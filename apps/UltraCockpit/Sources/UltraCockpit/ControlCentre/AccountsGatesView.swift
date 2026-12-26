import SwiftUI
import UltraCockpitCore

/// The values of the account sheet. `UpsertAccount` replaces each column, so an edit starts
/// from every stored value.
private struct AccountDraft: Identifiable {
    let id = UUID()
    var original: AccountProfileView?
    var isNew: Bool { original == nil }
    var profileId = ""
    var alias = ""
    var shortCode = ""
    var colabAuth = "oauth"
    var keychainService = "ultra-cockpit.colab"
    var keychainAccount = ""
    var gcpProjectId = ""
    var bqBillingTable = ""
    var gcloudConfig = ""
    var adcCredentialsPath = ""
    var enabled = true

    init() {}

    init(_ profile: AccountProfileView) {
        original = profile
        profileId = profile.profileId
        alias = profile.alias
        shortCode = profile.shortCode
        colabAuth = profile.colabAuth
        keychainService = profile.keychainService
        keychainAccount = profile.keychainAccount
        gcpProjectId = profile.gcpProjectId ?? ""
        bqBillingTable = profile.bqBillingTable ?? ""
        gcloudConfig = profile.gcloudConfig ?? ""
        adcCredentialsPath = profile.adcCredentialsPath ?? ""
        enabled = profile.enabled
    }

    var request: AccountUpsertRequest {
        func text(_ value: String) -> String { value.trimmingCharacters(in: .whitespacesAndNewlines) }
        func optional(_ value: String) -> String? { text(value).isEmpty ? nil : text(value) }
        return AccountUpsertRequest(
            profile_id: text(profileId), alias: text(alias), short_code: text(shortCode).uppercased(),
            colab_auth: colabAuth, keychain_service: text(keychainService),
            keychain_account: text(keychainAccount), gcp_project_id: optional(gcpProjectId),
            bq_billing_table: optional(bqBillingTable), gcloud_config: optional(gcloudConfig),
            adc_credentials_path: optional(adcCredentialsPath), enabled: enabled)
    }
}

/// Accounts, safety gates and the host doctor.
struct AccountsGatesView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot
    @State private var draft: AccountDraft?
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            accounts
            gates
            doctor
        }
        .sheet(item: $draft) { AccountSheet(store: store, draft: $0) }
    }

    /// Account management always shows each account. Only the marker follows the selection.
    private var accounts: some View {
        CCSection(title: "Accounts", note: "All accounts") {
            Button("Add account…") { draft = AccountDraft() }
                .buttonStyle(CCButtonStyle())
        } content: {
            VStack(alignment: .leading, spacing: 10) {
                Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 9) {
                    GridRow {
                        CCHead(text: "Account")
                        CCHead(text: "Colab check")
                        CCHead(text: "agy CLI")
                        CCHead(text: "")
                    }
                    ForEach(snapshot.accounts.sorted { $0.profile.displayOrder < $1.profile.displayOrder }) {
                        CCRule().gridCellUnsizedAxes(.horizontal)
                        accountRow($0)
                    }
                }
                CCNote("Set active tells the cockpit which account the agy CLI uses. It does not sign in to the CLI, and it does not change the account selection.")
            }
        }
    }

    private func accountRow(_ account: AccountSnapshotView) -> some View {
        let profile = account.profile
        let connected = store.daemonConnected && snapshot.daemonConnected
        let monitor = account.scopedMonitor
        let now = store.clockWallS
        let checked = monitor?.check.map {
            "Checked \(CockpitFormatters.ageShort(UInt64(max(0, now - $0.checkedWallS)))) ago"
        } ?? "Never checked"
        let current = monitor?.current(at: now, connected: connected)
        let active = account.agy?.isActiveCliAccount == true
        let selected = store.selectedAccountId == profile.profileId
        let meta = [
            profile.alias.caseInsensitiveCompare(profile.profileId) == .orderedSame ? "" : profile.profileId,
            profile.colabAuth, profile.enabled ? "" : "disabled", selected ? "in view" : "",
        ].filter { !$0.isEmpty }.joined(separator: " · ")
        return GridRow(alignment: .top) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(profile.displayLabel).font(CC.strong).foregroundStyle(HudInk.primary(scheme))
                    Text(meta).font(CC.note).foregroundStyle(HudInk.muted(scheme))
                }
                Text(profile.verifiedSubjectId.map { "Google \($0)" } ?? "Google identity not verified")
                    .font(CC.note.monospacedDigit())
                    .foregroundStyle(
                        profile.verifiedSubjectId == nil ? HudInk.warning(scheme) : HudInk.muted(scheme))
                    .textSelection(.enabled)
                    .help(profile.verifiedSubjectId ?? "")
                if let first = account.duplicateOfProfileId {
                    CCNote("Same Google account as \(store.accountName(first))", tone: HudInk.warning(scheme))
                }
            }
            .lineLimit(1)
            .truncationMode(.middle)
            .ccFill()
            VStack(alignment: .leading, spacing: 2) {
                Text(monitor?.connection(at: now, connected: connected) ?? "No monitor")
                    .font(CC.body)
                    .foregroundStyle(HudInk.primary(scheme))
                    .lineLimit(3)
                    .fixedSize(horizontal: false, vertical: true)
                Text(checked)
                    .font(CC.note)
                    .foregroundStyle(current == nil ? HudInk.warning(scheme) : HudInk.muted(scheme))
            }
            .ccFill()
            if active {
                Text("Active")
                    .font(CC.strong)
                    .foregroundStyle(HudInk.accent(scheme))
                    .padding(.vertical, 5)
                    .fixedSize()
                    .accessibilityLabel("\(profile.alias) is the active agy account")
            } else {
                Button("Set active") { store.setActiveAgyAccount(profileId: profile.profileId) }
                    .buttonStyle(CCButtonStyle())
                    .disabled(store.isBusyAction || !profile.enabled)
                    .accessibilityLabel("Set \(profile.alias) as the active agy account")
            }
            HStack(spacing: 6) {
                Button("Check") { store.refreshAccount(profile.profileId) }
                    .buttonStyle(CCButtonStyle())
                    .disabled(store.isBusyAction)
                    .accessibilityLabel("Check Colab for \(profile.alias)")
                Button("Edit…") { draft = AccountDraft(profile) }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Edit account \(profile.alias)")
            }
            .gridColumnAlignment(.trailing)
        }
    }

    // MARK: - Gates

    private var gates: some View {
        let byId = Dictionary(snapshot.gates.map { ($0.gateId, $0) }, uniquingKeysWith: { first, _ in first })
        let ids = (1...12).map { "G\($0)" }
        let passing = ids.filter { byId[$0]?.status == .pass }
        let attention = ids.filter { byId[$0]?.status != .pass }
        return CCSection(title: "Safety gates", note: "All accounts · \(passing.count) of 12 pass") {
            VStack(alignment: .leading, spacing: 10) {
                if !attention.isEmpty { gateGrid(attention, byId) }
                if !passing.isEmpty {
                    CCDisclosure(
                        title: "\(passing.count) passing gate\(passing.count == 1 ? "" : "s")"
                    ) { gateGrid(passing, byId) }
                }
                ForEach(store.enabledAccounts.filter { store.isInScope($0.profile.profileId) }) { account in
                    CCNote(
                        "For \(account.profile.alias): G1 \(account.g1Passed ? "passes" : "does not pass"), G11 \(account.g11Passed ? "passes" : "does not pass").",
                        tone: account.g1Passed && account.g11Passed ? nil : HudInk.warning(scheme))
                }
            }
        }
    }

    private func gateGrid(_ ids: [String], _ byId: [String: GateRecordView]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 7) {
            ForEach(ids, id: \.self) { id in
                let gate = byId[id]
                let info = CockpitFormatters.gatePlainInfo(id)
                let status = gate?.status
                GridRow(alignment: .top) {
                    Text(id).font(CC.strong.monospacedDigit()).foregroundStyle(HudInk.primary(scheme))
                    VStack(alignment: .leading, spacing: 1) {
                        Text(info.title).font(CC.body).foregroundStyle(HudInk.primary(scheme))
                        CCNote(
                            info.purpose
                                + (status == .pass ? "" : gate.map { " \($0.evidenceSummary)." } ?? ""))
                    }
                    .help(gate.map { "\($0.evidenceSummary)\n\($0.detail)" } ?? info.purpose)
                    .ccFill()
                    Text(status?.rawValue.capitalized ?? "No record")
                        .font(CC.strong)
                        .foregroundStyle(
                            status == .fail ? HudInk.critical(scheme)
                                : (status == .pass ? HudInk.primary(scheme) : HudInk.warning(scheme)))
                        .fixedSize()
                        .accessibilityLabel("\(id) status")
                        .accessibilityValue(status?.rawValue ?? "No record")
                    CCNumber(column: "\(id) verified", value: CC.time(gate?.verifiedWallS))
                        .gridColumnAlignment(.trailing)
                }
            }
        }
    }

    // MARK: - Host doctor

    private var doctor: some View {
        let checks = snapshot.doctor.checks
        let failing = checks.filter { !$0.ok }
        let passing = checks.filter(\.ok)
        return CCSection(title: "Host doctor", note: "This Mac · checked \(CC.time(snapshot.doctor.checkedWallS))") {
            HStack(spacing: 6) {
                Button("Run probes") { store.runProbes() }
                Button("Run doctor") { store.runDoctor() }
            }
            .buttonStyle(CCButtonStyle())
            .disabled(store.isBusyAction || !store.daemonConnected)
        } content: {
            VStack(alignment: .leading, spacing: 10) {
                if checks.isEmpty { CCNote("No doctor result yet.") }
                if !failing.isEmpty { doctorGrid(failing) }
                if !passing.isEmpty {
                    CCDisclosure(
                        title: "\(passing.count) passing check\(passing.count == 1 ? "" : "s")"
                    ) { doctorGrid(passing) }
                }
            }
        }
    }

    private func doctorGrid(_ checks: [DoctorCheckView]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 6) {
            ForEach(checks) { check in
                GridRow(alignment: .top) {
                    CCNote(check.category.capitalized).fixedSize()
                    Text(check.summary)
                        .font(CC.body)
                        .foregroundStyle(HudInk.primary(scheme))
                        .fixedSize(horizontal: false, vertical: true)
                        .help(check.detail)
                        .ccFill()
                    Text(check.ok ? "OK" : "Needs attention")
                        .font(CC.strong)
                        .foregroundStyle(check.ok ? HudInk.primary(scheme) : HudInk.warning(scheme))
                        .fixedSize()
                        .gridColumnAlignment(.trailing)
                        .accessibilityLabel("\(check.summary) result")
                        .accessibilityValue(check.ok ? "OK" : "Needs attention")
                }
            }
        }
    }
}

/// Add or edit one account. Only the names of the Keychain item go to the daemon.
private struct AccountSheet: View {
    let store: CockpitStore
    @State var draft: AccountDraft
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme
    @State private var failure: String?
    @State private var working = false
    @FocusState private var firstFocused: Bool

    var body: some View {
        let problems = CockpitStore.accountProblems(
            draft.request, replacing: draft.original, in: store.daemonConnected ? store.snapshot : nil)
        VStack(alignment: .leading, spacing: 10) {
            Text(draft.isNew ? "Add account" : "Edit account \(draft.profileId)")
                .font(CC.heading)
                .accessibilityAddTraits(.isHeader)
            CCNote(
                "The daemon stores the Keychain service and account names only. Never type an OAuth token or a refresh token here.",
                tone: HudInk.primary(scheme))
            Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 6) {
                field("Profile ID", $draft.profileId, locked: !draft.isNew, focus: true)
                field("Alias", $draft.alias)
                field("Short code", $draft.shortCode)
                GridRow {
                    label("Colab sign-in")
                    Picker("Colab sign-in", selection: $draft.colabAuth) {
                        Text("OAuth").tag("oauth")
                        Text("ADC").tag("adc")
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }
                field("Keychain service", $draft.keychainService)
                field("Keychain account", $draft.keychainAccount)
                field("GCP project ID", $draft.gcpProjectId, optional: true)
                field("BigQuery billing table", $draft.bqBillingTable, optional: true)
                field("gcloud configuration", $draft.gcloudConfig, optional: true)
                field("ADC credentials path", $draft.adcCredentialsPath, optional: true)
                GridRow {
                    label("Enabled")
                    Toggle("Enabled", isOn: $draft.enabled).labelsHidden()
                }
            }
            ForEach(problems, id: \.self) { CCNote($0, tone: HudInk.warning(scheme)) }
            if let failure {
                Text(failure)
                    .font(CC.body)
                    .foregroundStyle(HudInk.critical(scheme))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }
                    .buttonStyle(CCButtonStyle())
                    .keyboardShortcut(.cancelAction)
                Button("Save with Touch ID") {
                    working = true
                    failure = nil
                    let request = draft.request
                    Task {
                        let result = await store.upsertAccount(request, replacing: draft.original)
                        working = false
                        if result.ok {
                            dismiss()
                        } else {
                            failure = result.message
                        }
                    }
                }
                .buttonStyle(CCButtonStyle(role: .focal))
                .disabled(!problems.isEmpty || working)
                .keyboardShortcut(.return, modifiers: .command)
            }
        }
        .padding(20)
        .frame(width: 500)
        .onAppear { firstFocused = draft.isNew }
    }

    private func label(_ text: String) -> some View {
        Text(text)
            .font(CC.note)
            .foregroundStyle(HudInk.muted(scheme))
            .accessibilityHidden(true)
    }

    private func field(
        _ name: String, _ text: Binding<String>, locked: Bool = false, optional: Bool = false,
        focus: Bool = false
    ) -> some View {
        GridRow {
            label(name)
            let box = TextField(optional ? "Optional" : "", text: text)
                .textFieldStyle(.roundedBorder)
                .font(CC.body)
                .disabled(locked)
                .accessibilityLabel(name)
            if focus {
                box.focused($firstFocused)
            } else {
                box
            }
        }
    }
}

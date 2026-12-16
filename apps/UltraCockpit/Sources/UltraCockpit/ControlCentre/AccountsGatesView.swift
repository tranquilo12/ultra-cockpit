import SwiftUI
import UltraCockpitCore

/// The values of the account sheet. `UpsertAccount` replaces each column, so an edit starts
/// from every stored value.
private struct AccountDraft: Identifiable {
    let id = UUID()
    var isNew = true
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
        isNew = false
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

    private var accounts: some View {
        CCSection(title: "Accounts") {
            Button("Add account…") { draft = AccountDraft() }
                .buttonStyle(CCButtonStyle())
        } content: {
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 7) {
                GridRow {
                    CCHead(text: "Account")
                    CCHead(text: "Google subject")
                    CCHead(text: "Colab check")
                    CCHead(text: "agy CLI")
                    CCHead(text: "")
                }
                ForEach(snapshot.accounts.sorted { $0.profile.displayOrder < $1.profile.displayOrder }) {
                    CCRule().gridCellUnsizedAxes(.horizontal)
                    accountRow($0)
                }
            }
        }
    }

    private func accountRow(_ account: AccountSnapshotView) -> some View {
        let profile = account.profile
        let connected = store.daemonConnected && snapshot.daemonConnected
        let monitor = account.monitor ?? account.colabApi?.monitor
        let now = store.clockWallS
        let checked = monitor?.check.map {
            "Checked \(CockpitFormatters.ageShort(UInt64(max(0, now - $0.checkedWallS)))) ago"
        } ?? "Never checked"
        let current = monitor?.current(at: now, connected: connected)
        let active = account.agy?.isActiveCliAccount == true
        return GridRow(alignment: .center) {
            CCPair(
                top: profile.displayLabel,
                bottom: (profile.alias.caseInsensitiveCompare(profile.profileId) == .orderedSame
                    ? "" : "\(profile.profileId) · ")
                    + "\(profile.colabAuth)\(profile.enabled ? "" : " · disabled")")
                .ccFill()
            CCPair(
                top: profile.verifiedSubjectId ?? "not verified",
                bottom: account.duplicateOfProfileId.map { "Duplicate of \($0)" } ?? "Unique",
                bottomTone: account.duplicateOfProfileId == nil ? nil : HudInk.warning(scheme),
                code: true)
            CCPair(
                top: monitor?.connection(at: now, connected: connected) ?? "No monitor",
                bottom: checked,
                bottomTone: current == nil ? HudInk.warning(scheme) : nil)
            if active {
                Text("Active")
                    .font(CC.strong)
                    .foregroundStyle(HudInk.accent(scheme))
                    .accessibilityLabel("\(profile.alias) is the active agy account")
            } else {
                Button("Set active") { store.setActiveAgyAccount(profileId: profile.profileId) }
                    .buttonStyle(CCButtonStyle())
                    .disabled(store.isBusyAction || !profile.enabled)
                    .accessibilityLabel("Set \(profile.alias) as the active agy account")
            }
            HStack(spacing: 6) {
                Button("Refresh") { store.refreshAccount(profile.profileId) }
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

    private var gates: some View {
        let byId = Dictionary(snapshot.gates.map { ($0.gateId, $0) }, uniquingKeysWith: { first, _ in first })
        return CCSection(title: "Safety gates", note: "G1 to G12") {
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                GridRow {
                    CCHead(text: "Gate")
                    CCHead(text: "Proves")
                    CCHead(text: "Status")
                    CCHead(text: "Verified", numeric: true)
                }
                CCRule().gridCellUnsizedAxes(.horizontal)
                ForEach((1...12).map { "G\($0)" }, id: \.self) { id in
                    let gate = byId[id]
                    let info = CockpitFormatters.gatePlainInfo(id)
                    let failed = gate?.status == .fail
                    GridRow {
                        Text("\(id) · \(info.title)").font(CC.body).lineLimit(1)
                        Text(info.purpose)
                            .font(CC.note)
                            .foregroundStyle(HudInk.muted(scheme))
                            .lineLimit(1)
                            .help(gate.map { "\($0.evidenceSummary)\n\($0.detail)" } ?? info.purpose)
                            .ccFill()
                        Text(gate?.status.rawValue.uppercased() ?? "NO RECORD")
                            .font(CC.strong)
                            .foregroundStyle(
                                failed ? HudInk.critical(scheme)
                                    : (gate?.status == .pass ? HudInk.primary(scheme) : HudInk.muted(scheme)))
                            .accessibilityLabel("\(id) status")
                            .accessibilityValue(gate?.status.rawValue ?? "No record")
                        CCNumber(column: "\(id) verified", value: CC.time(gate?.verifiedWallS))
                    }
                }
            }
        }
    }

    private var doctor: some View {
        CCSection(title: "Host doctor", note: "Checked \(CC.time(snapshot.doctor.checkedWallS))") {
            HStack(spacing: 6) {
                Button("Run probes") { store.runProbes() }
                Button("Run doctor") { store.runDoctor() }
            }
            .buttonStyle(CCButtonStyle())
            .disabled(store.isBusyAction || !store.daemonConnected)
        } content: {
            if snapshot.doctor.checks.isEmpty {
                CCNote("No doctor result yet.")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 4) {
                    GridRow {
                        CCHead(text: "Category")
                        CCHead(text: "Check")
                        CCHead(text: "Result", numeric: true)
                    }
                    CCRule().gridCellUnsizedAxes(.horizontal)
                    ForEach(snapshot.doctor.checks) { check in
                        GridRow {
                            Text(check.category).font(CC.body).lineLimit(1)
                            Text(check.summary)
                                .font(CC.body)
                                .lineLimit(2)
                                .help(check.detail)
                                .ccFill()
                            Text(check.ok ? "OK" : "ATTENTION")
                                .font(CC.strong)
                                .foregroundStyle(check.ok ? HudInk.primary(scheme) : HudInk.warning(scheme))
                                .accessibilityLabel("\(check.summary) result")
                                .accessibilityValue(check.ok ? "OK" : "Needs attention")
                        }
                    }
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
        let problems = SafetyEngine.accountFormProblems(draft.request)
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
                        let result = await store.upsertAccount(request)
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

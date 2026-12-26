import SwiftUI
import UltraCockpitCore

extension SettlementRecordView {
    /// An unresolved charge that the operator can close.
    var holdsCharge: Bool { unresolved_mcu > 0 && resolved_wall_s == nil }
}

/// Monthly project budgets, settlements and the two recovery actions.
struct BudgetsSettlementsView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot
    @State private var noteRequest: AuditNoteRequest?
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            if snapshot.reconciliationPending {
                recoveryStrip
            }
            usage
            settlements
        }
        .sheet(item: $noteRequest) { AuditNoteSheet(request: $0) }
    }

    private var recoveryStrip: some View {
        HStack(alignment: .center, spacing: 12) {
            CCAlert(
                title: "Reconciliation is pending for all accounts",
                message: "The daemon admits no new runtime. Compare Google Colab with the ledger, then clear the hold.",
                tone: HudInk.warning(scheme))
            Button("Clear reconciliation…") {
                noteRequest = AuditNoteRequest(
                    id: "reconciliation",
                    title: "Clear the reconciliation hold",
                    explanation: "Write what you compared. New launches become possible again.",
                    confirm: "Clear with Touch ID"
                ) { note in
                    await store.clearReconciliation(note: note)
                }
            }
            .buttonStyle(CCButtonStyle(role: .focal))
        }
    }

    /// A monthly budget belongs to a project owner, so the account selection does not filter it.
    private var usage: some View {
        let rows = snapshot.ownerMonthlyUsage
        let idle = rows.filter {
            $0.colab_limit_mcu == 0 && $0.colab_settled_mcu == 0 && $0.colab_reserved_mcu == 0
                && $0.colab_unresolved_mcu == 0
        }
        let idleIds = Set(idle.map(\.owner_id))
        let months = Set(rows.map(\.month)).sorted().joined(separator: ", ")
        return CCSection(
            title: "Project budgets",
            note: "All accounts · UTC month \(months.isEmpty ? "—" : months) · compute units"
        ) {
            if rows.isEmpty {
                CCNote("The daemon sent no monthly usage.")
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ViewThatFits(in: .horizontal) {
                        budgetGrid(rows, hiding: idleIds, bars: true)
                        budgetGrid(rows, hiding: idleIds, bars: false)
                    }
                    if !idle.isEmpty {
                        CCDisclosure(title: "\(idle.count) owners without a budget or a charge") {
                            CCNote(idle.map(\.owner_id).joined(separator: " · ")).textSelection(.enabled)
                        }
                    }
                }
            }
        }
    }

    private func budgetGrid(
        _ rows: [OwnerMonthlyUsageView], hiding idle: Set<String>, bars: Bool
    ) -> some View {
        let mixedMonths = Set(rows.map(\.month)).count > 1
        return Grid(alignment: .leading, horizontalSpacing: bars ? 18 : 10, verticalSpacing: 6) {
            GridRow {
                CCHead(text: "Owner")
                if mixedMonths { CCHead(text: "Month") }
                if bars { CCHead(text: "Used") }
                CCHead(text: "Remaining", numeric: true)
                CCHead(text: "Cap", numeric: true)
                CCHead(text: "Settled", numeric: true)
                CCHead(text: "Reserved", numeric: true)
                CCHead(text: "Unresolved", numeric: true)
            }
            CCRule().gridCellUnsizedAxes(.horizontal)
            ForEach(rows.filter { !idle.contains($0.owner_id) }, id: \.owner_id) { row in
                let used = row.colab_settled_mcu + row.colab_reserved_mcu + row.colab_unresolved_mcu
                let over = row.colab_remaining_mcu < 0
                GridRow {
                    Text(row.owner_id)
                        .font(CC.body)
                        .foregroundStyle(HudInk.primary(scheme))
                        .lineLimit(1)
                        .help(row.owner_id)
                        .ccFill()
                    if mixedMonths { Text(row.month).font(CC.body.monospacedDigit()).lineLimit(1) }
                    if bars {
                        QuietProgressBar(
                            fraction: row.colab_limit_mcu > 0
                                ? Double(used) / Double(row.colab_limit_mcu) : (used > 0 ? 1 : 0),
                            tint: over ? HudInk.warning(scheme) : HudInk.secondary(scheme))
                            .frame(width: 96)
                    }
                    CCNumber(
                        column: "\(row.owner_id) remaining", value: CC.cu(row.colab_remaining_mcu),
                        tone: over ? HudInk.warning(scheme) : nil)
                    CCNumber(column: "\(row.owner_id) monthly cap", value: CC.cu(row.colab_limit_mcu))
                    CCNumber(column: "\(row.owner_id) settled", value: CC.cu(row.colab_settled_mcu))
                    CCNumber(column: "\(row.owner_id) reserved", value: CC.cu(row.colab_reserved_mcu))
                    CCNumber(
                        column: "\(row.owner_id) unresolved", value: CC.cu(row.colab_unresolved_mcu),
                        tone: row.colab_unresolved_mcu > 0 ? HudInk.warning(scheme) : nil)
                }
            }
            CCRule().gridCellUnsizedAxes(.horizontal)
            total(rows, mixedMonths: mixedMonths, bars: bars)
        }
    }

    private func total(_ rows: [OwnerMonthlyUsageView], mixedMonths: Bool, bars: Bool) -> some View {
        func sum(_ value: KeyPath<OwnerMonthlyUsageView, Int64>) -> String {
            CC.cu(rows.reduce(0) { $0 + $1[keyPath: value] })
        }
        return GridRow {
            Text("Total · \(rows.count) owners")
                .font(CC.strong)
                .foregroundStyle(HudInk.primary(scheme))
                .lineLimit(1)
            if mixedMonths { Text("").accessibilityHidden(true) }
            if bars { Text("").accessibilityHidden(true) }
            CCNumber(column: "Total remaining", value: sum(\.colab_remaining_mcu))
            CCNumber(column: "Total monthly cap", value: sum(\.colab_limit_mcu))
            CCNumber(column: "Total settled", value: sum(\.colab_settled_mcu))
            CCNumber(column: "Total reserved", value: sum(\.colab_reserved_mcu))
            CCNumber(column: "Total unresolved", value: sum(\.colab_unresolved_mcu))
        }
    }

    // MARK: - Settlements

    private var settlements: some View {
        let shown = snapshot.settlements.filter { store.isInScope($0.profile_id) }
        let hidden = snapshot.settlements.filter { !store.isInScope($0.profile_id) }
        let held = hidden.filter(\.holdsCharge).count
        return CCSection(title: "Settlements", note: "\(store.scopeName) · compute units · open ones first") {
            VStack(alignment: .leading, spacing: 12) {
                if shown.isEmpty {
                    CCNote(
                        hidden.isEmpty ? "No runtime has a settlement yet."
                            : "\(store.scopeName) has no settlement.")
                } else {
                    CCRecords(
                        rows: shown, id: { $0.settlement_id }, title: "Runtime",
                        columns: ["Reserved", "Estimated", "Observed", "Settled", "Unresolved", "Unattributed"],
                        identityWidth: 180, metricWidth: 72, actionWidth: 106, metrics: metrics,
                        identity: { row in
                            CCPair(
                                top: "\(store.accountName(row.profile_id)) · \(row.owner_id)",
                                bottom: row.lease_id)
                        },
                        actions: outcome)
                }
                if !hidden.isEmpty {
                    CCOtherAccounts(
                        text: "\(hidden.count) more in other accounts"
                            + (held > 0 ? ", \(held) with an unresolved charge." : "."),
                        store: store)
                }
            }
        }
    }

    private func metrics(_ row: SettlementRecordView) -> [CCMetric] {
        [
            CCMetric(name: "Reserved", value: CC.cu(row.reserved_mcu)),
            CCMetric(name: "Estimated", value: CC.cu(row.estimated_mcu)),
            CCMetric(name: "Observed", value: row.observed_delta_mcu.map(CC.cu) ?? "—"),
            CCMetric(name: "Settled", value: CC.cu(row.settled_mcu)),
            CCMetric(
                name: "Unresolved", value: CC.cu(row.unresolved_mcu),
                tone: row.holdsCharge ? HudInk.warning(scheme) : nil),
            CCMetric(name: "Unattributed", value: CC.cu(row.unattributed_mcu)),
        ]
    }

    @ViewBuilder
    private func outcome(_ row: SettlementRecordView) -> some View {
        if row.holdsCharge {
            Button("Clear hold…") {
                noteRequest = AuditNoteRequest(
                    id: row.settlement_id,
                    title: "Close the unresolved charge",
                    explanation: "\(CC.cu(row.unresolved_mcu)) CU of lease \(row.lease_id) stays held until Google shows the charge. Close it only if you checked that no charge will come.",
                    confirm: "Close with Touch ID"
                ) { note in
                    await store.clearUnresolvedHold(settlementId: row.settlement_id, note: note)
                }
            }
            .buttonStyle(CCButtonStyle())
            .accessibilityLabel("Clear unresolved hold of lease \(row.lease_id)")
        } else if let resolved = row.resolved_wall_s {
            CCPair(top: "Resolved", bottom: CC.time(resolved))
        } else {
            CCPair(top: "Open", bottom: "Waits for a charge")
        }
    }
}

import SwiftUI
import UltraCockpitCore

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
                title: "Reconciliation is pending",
                message: "The daemon admits no new runtime. Compare Google Colab with the ledger, then clear the hold.")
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

    private var usage: some View {
        let rows = snapshot.ownerMonthlyUsage
        let month = rows.first?.month ?? "—"
        // The section note names the month. A column repeats it only if the rows differ.
        let mixedMonths = Set(rows.map(\.month)).count > 1
        return CCSection(title: "Project budgets", note: "UTC month \(month) · compute units") {
            if rows.isEmpty {
                CCNote("The daemon sent no monthly usage.")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 18, verticalSpacing: 4) {
                    GridRow {
                        CCHead(text: "Owner")
                        if mixedMonths { CCHead(text: "UTC month") }
                        CCHead(text: "Settled", numeric: true)
                        CCHead(text: "Reserved", numeric: true)
                        CCHead(text: "Unresolved", numeric: true)
                        CCHead(text: "Remaining", numeric: true)
                        CCHead(text: "Monthly cap", numeric: true)
                    }
                    CCRule().gridCellUnsizedAxes(.horizontal)
                    ForEach(rows, id: \.owner_id) { row in
                        GridRow {
                            Text(row.owner_id).font(CC.body).lineLimit(1).ccFill()
                            if mixedMonths {
                                Text(row.month).font(CC.body.monospacedDigit()).lineLimit(1)
                            }
                            CCNumber(column: "\(row.owner_id) settled", value: CC.cu(row.colab_settled_mcu))
                            CCNumber(column: "\(row.owner_id) reserved", value: CC.cu(row.colab_reserved_mcu))
                            CCNumber(
                                column: "\(row.owner_id) unresolved",
                                value: CC.cu(row.colab_unresolved_mcu),
                                tone: row.colab_unresolved_mcu > 0 ? HudInk.warning(scheme) : nil)
                            CCNumber(column: "\(row.owner_id) remaining", value: CC.cu(row.colab_remaining_mcu))
                            CCNumber(column: "\(row.owner_id) monthly cap", value: CC.cu(row.colab_limit_mcu))
                        }
                    }
                    CCRule().gridCellUnsizedAxes(.horizontal)
                    total(rows, mixedMonths: mixedMonths)
                }
            }
        }
    }

    private func total(_ rows: [OwnerMonthlyUsageView], mixedMonths: Bool) -> some View {
        func sum(_ value: KeyPath<OwnerMonthlyUsageView, Int64>) -> String {
            CC.cu(rows.reduce(0) { $0 + $1[keyPath: value] })
        }
        return GridRow {
            Text("Total · \(rows.count) owners").font(CC.strong)
            if mixedMonths { Text("") }
            CCNumber(column: "Total settled", value: sum(\.colab_settled_mcu))
            CCNumber(column: "Total reserved", value: sum(\.colab_reserved_mcu))
            CCNumber(column: "Total unresolved", value: sum(\.colab_unresolved_mcu))
            CCNumber(column: "Total remaining", value: sum(\.colab_remaining_mcu))
            CCNumber(column: "Total monthly cap", value: sum(\.colab_limit_mcu))
        }
    }

    private var settlements: some View {
        CCSection(title: "Settlements", note: "Compute units. Open ones first.") {
            if snapshot.settlements.isEmpty {
                CCNote("No runtime has a settlement yet.")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 7) {
                    GridRow {
                        CCHead(text: "Lease")
                        CCHead(text: "Reserved", numeric: true)
                        CCHead(text: "Estimated", numeric: true)
                        CCHead(text: "Observed", numeric: true)
                        CCHead(text: "Settled", numeric: true)
                        CCHead(text: "Unresolved", numeric: true)
                        CCHead(text: "Unattributed", numeric: true)
                        CCHead(text: "Resolved", numeric: true, leadingGap: 16)
                        CCHead(text: "")
                    }
                    ForEach(snapshot.settlements, id: \.settlement_id) { row in
                        CCRule().gridCellUnsizedAxes(.horizontal)
                        settlement(row)
                    }
                }
            }
        }
    }

    private func settlement(_ row: SettlementRecordView) -> some View {
        let held = row.unresolved_mcu > 0 && row.resolved_wall_s == nil
        return GridRow(alignment: .center) {
            CCPair(top: row.lease_id, bottom: "\(row.profile_id) · \(row.owner_id)")
                .ccFill()
            CCNumber(column: "Reserved", value: CC.cu(row.reserved_mcu))
            CCNumber(column: "Estimated", value: CC.cu(row.estimated_mcu))
            CCNumber(column: "Observed delta", value: row.observed_delta_mcu.map(CC.cu) ?? "—")
            CCNumber(column: "Settled", value: CC.cu(row.settled_mcu))
            CCNumber(
                column: "Unresolved", value: CC.cu(row.unresolved_mcu),
                tone: held ? HudInk.warning(scheme) : nil)
            CCNumber(column: "Unattributed", value: CC.cu(row.unattributed_mcu))
            CCNumber(column: "Resolved", value: CC.time(row.resolved_wall_s), leadingGap: 16)
            Group {
                if held {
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
                } else {
                    Text("").accessibilityHidden(true)
                }
            }
            .gridColumnAlignment(.trailing)
        }
    }
}

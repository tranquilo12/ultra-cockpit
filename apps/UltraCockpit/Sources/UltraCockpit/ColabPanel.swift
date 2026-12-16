import SwiftUI
import UltraCockpitCore

/// The only clock input is the existing HUD tick. This view never polls a provider.
struct ColabPanel: View {
    let snapshot: CockpitSnapshot
    let monitor: ColabMonitor
    let connected: Bool
    let age: UInt64
    @State private var expanded = false
    @Environment(\.colorScheme) private var colorScheme

    private var now: Int64 { Int64(Date().timeIntervalSince1970) }

    var body: some View {
        let at = now
        let current = monitor.current(at: at, connected: connected)
        let check = monitor.check
        let account = check?.accountId ?? monitor.historyAccountId
        VStack(alignment: .leading, spacing: 5) {
            Text(monitor.connection(at: at, connected: connected))
                .foregroundStyle(current == nil ? HudInk.warning(colorScheme) : HudInk.secondary(colorScheme))
            if let account {
                let prefix = check?.accountId == nil ? "Previous account" : "Account"
                Text("\(prefix) · \(account.prefix(10)) · \(check?.inventory.tierLabel ?? "Tier unknown")")
                    .foregroundStyle(HudInk.secondary(colorScheme))
            }
            if let reading = current {
                HStack {
                    Text("\(ColabMonitor.units(reading.balanceMcu)) CU").fontWeight(.semibold)
                    Spacer()
                    Text("\(ColabMonitor.units(reading.rateMcuH)) CU/h")
                    Spacer()
                    Text(reading.assignmentLabel)
                }.monospacedDigit()
                Text("Google account · \(CockpitFormatters.ageShort(age)) ago")
                    .font(.system(size: 11))
                if let check {
                    Text(check.inventory.summary)
                        .help("Eligibility does not guarantee available hardware. Expand the list for details.")
                }
                if let estimate = monitor.forecast(at: at, connected: connected) {
                    Text("Estimate to \(CockpitFormatters.cuShort(snapshot.allowances.colabFloorMcu)) CU floor · \(estimate)")
                        .help("This assumes a constant account rate. Session duration and grant expiry are unknown.")
                } else if reading.rateMcuH == 0 {
                    Text("No time estimate at zero usage")
                } else {
                    Text("Time estimate unavailable")
                }
            } else if let last = monitor.history.first {
                Text("Last good balance · \(ColabMonitor.units(last.balanceMcu)) CU · \(CockpitFormatters.ageShort(age)) ago")
                Text("Current rate and assignment count unknown")
            } else {
                Text("Balance, rate and assignment count unknown")
            }
            if check?.issue == "credentials_missing" || check?.issue == "rejected" {
                Text(check?.auth == "adc" ? "Check the ADC sign-in in Terminal." :
                     "Run colab usage in Terminal to sign in. Then select Refresh.")
                    .textSelection(.enabled)
            }
            if let manual = monitor.manual {
                Text("Manual · \(ColabMonitor.units(manual.balanceMcu)) CU · \(date(manual.observedWallS))")
                    .foregroundStyle(HudInk.secondary(colorScheme))
            }
            DisclosureGroup("Runtimes, budgets and history", isExpanded: $expanded) {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(snapshot.admissionReason)
                        if let check, check.accountId != nil {
                            inventory(check)
                        } else {
                            Text("Runtime inventory unavailable")
                        }
                        HairlineDivider()
                        Text("Local project budgets · CU").fontWeight(.medium)
                        if monitor.localReservedMcu > 0 {
                            Text("Local reservations have no verified Google account.")
                        }
                        Text("Reserved \(ColabMonitor.units(monitor.localReservedMcu)) · Known holds \(ColabMonitor.units(monitor.pendingMcu))")
                        Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 4) {
                            GridRow {
                                Text("Project")
                                Text("Reserved").gridColumnAlignment(.trailing)
                                Text("Available").gridColumnAlignment(.trailing)
                            }
                            ForEach(snapshot.owners.filter { $0.colabLimitMcu > 0 }) { owner in
                                GridRow {
                                    Text(owner.ownerId)
                                    Text(owner.colabReservedMcu.map(ColabMonitor.units) ?? "—")
                                    Text(owner.colabRemainingMcu.map(ColabMonitor.units) ?? "—")
                                }
                            }
                        }.monospacedDigit()
                        HairlineDivider()
                        Text("Account history · Local time").fontWeight(.medium)
                        if monitor.history.isEmpty { Text("No verified readings") }
                        ForEach(Array(monitor.history.enumerated()), id: \.offset) { _, row in
                            HStack {
                                Text(date(row.observedWallS))
                                Spacer()
                                Text("\(ColabMonitor.units(row.balanceMcu)) CU")
                                Text("\(ColabMonitor.units(row.rateMcuH)) CU/h")
                            }.monospacedDigit()
                        }
                        Text("Session charges and grant expiry are unknown.")
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
                    .font(.system(size: 11))
                    .padding(.vertical, 4)
                }.frame(height: 166)
            }
        }
        .font(.system(size: 12))
        .foregroundStyle(HudInk.primary(colorScheme))
        .fixedSize(horizontal: false, vertical: true)
    }

    private func date(_ timestamp: Int64) -> String {
        Date(timeIntervalSince1970: TimeInterval(timestamp)).formatted(date: .abbreviated, time: .shortened)
    }

    @ViewBuilder
    private func inventory(_ check: ColabCheck) -> some View {
        let items = check.inventory
        Text("Google inventory · \(date(check.checkedWallS))").fontWeight(.medium)
        if let error = items.subscriptionError {
            Text("Subscription · \(ColabCheck.reason(error))")
        }
        if let runtimes = items.runtimes {
            if runtimes.isEmpty { Text("Google listed no runtimes.") }
            ForEach(runtimes, id: \.name) { runtime in
                Text("External · \(runtime.hardware) · \(runtime.name)")
            }
        } else {
            Text("Runtimes · \(ColabCheck.reason(items.runtimesError))")
        }
        if let eligible = items.eligible {
            Text("Eligible configurations · Capacity unknown").fontWeight(.medium)
            if eligible.isEmpty { Text("None listed") }
            ForEach(items.hardwareLines, id: \.self) { line in
                Text(line).fixedSize(horizontal: false, vertical: true)
            }
        } else {
            Text("Hardware · \(ColabCheck.reason(items.eligibilityError))")
        }
    }
}

import SwiftUI
import UltraCockpitCore

/// The only clock input is the existing HUD tick. This view never polls a provider.
struct ColabPanel: View {
    let snapshot: CockpitSnapshot
    let monitor: ColabMonitor
    let connected: Bool
    let age: UInt64
    let now: Int64
    var profile: AccountProfileView? = nil
    var floorMcu: Int64? = nil
    var duplicateOf: String? = nil
    @State private var expanded = false
    @State private var disclosureHovered = false
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let at = now
        let current = monitor.current(at: at, connected: connected)
        let check = monitor.check
        let account = check?.accountId ?? monitor.historyAccountId
        let effectiveFloor = floorMcu ?? snapshot.allowances.colabFloorMcu
        VStack(alignment: .leading, spacing: 5) {
            Text(monitor.connection(at: at, connected: connected))
                .foregroundStyle(current == nil ? HudInk.warning(colorScheme) : HudInk.secondary(colorScheme))
            if let dup = duplicateOf {
                Text("Same Google account as \(dup) — excluded from fleet totals.")
                    .font(.system(size: 11))
                    .foregroundStyle(HudInk.warning(colorScheme))
            }
            if let profile {
                let idSnippet = account.map { " · \($0.prefix(10))" } ?? ""
                let tier = check?.inventory.tierLabel ?? "Tier unknown"
                Text("\(profile.alias) (\(profile.shortCode))\(idSnippet) · \(tier)")
                    .foregroundStyle(HudInk.secondary(colorScheme))
            } else if let account {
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
                    .accessibilityElement(children: .combine)
                    .accessibilityLabel("Colab balance, rate and assignments")
                    .accessibilityValue("\(ColabMonitor.units(reading.balanceMcu)) compute units, \(ColabMonitor.units(reading.rateMcuH)) compute units per hour, \(reading.assignmentLabel)")
                Text("Google account · \(CockpitFormatters.ageShort(age)) ago")
                    .font(.system(size: 11))
                if let check {
                    Text(check.inventory.summary)
                        .help("Eligibility does not guarantee available hardware. Expand the list for details.")
                }
                if let estimate = monitor.forecast(at: at, connected: connected) {
                    Text("Estimate to \(CockpitFormatters.cuShort(effectiveFloor)) CU floor · \(estimate)")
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
                let signInCmd = profile.map { "ultra account auth \($0.shortCode)" } ?? "colab usage"
                Text(check?.auth == "adc" ? "Check the ADC sign-in in Terminal." :
                     "Run \(signInCmd) in Terminal to sign in. Then select Refresh.")
                    .textSelection(.enabled)
            }
            if let manual = monitor.manual {
                Text("Manual · \(ColabMonitor.units(manual.balanceMcu)) CU · \(date(manual.observedWallS))")
                    .foregroundStyle(HudInk.secondary(colorScheme))
            }
            Button {
                withAnimation(HudMotion.expand) {
                    expanded.toggle()
                }
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "chevron.right")
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(HudInk.secondary(colorScheme))
                        .frame(width: 10)
                        .rotationEffect(.degrees(expanded ? 90 : 0))
                    Text("Runtimes, budgets and history")
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(disclosureHovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme))
                    Spacer(minLength: 0)
                }
                .padding(.vertical, 2)
                .contentShape(Rectangle())
            }
            .buttonStyle(QuietPressButtonStyle(pressedScale: 0.99))
            .accessibilityLabel("Runtimes, budgets and history")
            .accessibilityValue(expanded ? "Expanded" : "Collapsed")
            .accessibilityHint("Show or hide details.")
            .onHover { isOver in
                withAnimation(HudMotion.hover) {
                    disclosureHovered = isOver
                }
            }

            AccordionReveal(isExpanded: expanded) {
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

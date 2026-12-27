import SwiftUI
import UltraCockpitCore

enum ColabDetail: String, CaseIterable {
    case summary = "Summary"
    case runtimes = "Runtimes"
    case budgets = "Budgets"
    case history = "History"
}

/// Only the selected detail reads its rows. An account change replaces the values at once.
struct ColabPanel: View {
    let snapshot: CockpitSnapshot
    let monitor: ColabMonitor
    let connected: Bool
    let now: Int64
    let profile: AccountProfileView?
    let floorMcu: Int64?
    let duplicateOf: String?
    @Binding var detail: ColabDetail
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Namespace private var selection

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let duplicateOf {
                Text("Same Google account as \(duplicateOf). Fleet totals exclude this profile.")
                    .foregroundStyle(HudInk.warning(scheme))
            }
            if let reading = monitor.current(at: now, connected: connected) {
                metrics(reading)
            } else {
                unavailable
            }
            navigation
            VStack(alignment: .leading, spacing: 10) {
                switch detail {
                case .summary: summary
                case .runtimes: inventory
                case .budgets: budgets
                case .history: history
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .panelReveal(on: detail)
        }
        .font(CC.body)
        .foregroundStyle(HudInk.primary(scheme))
        .fixedSize(horizontal: false, vertical: true)
    }

    private func metrics(_ reading: AccountReading) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            metric("Balance · CU", CC.cu(reading.balanceMcu), alignment: .leading)
            Spacer(minLength: 0)
            metric("Rate · CU/h", CC.cu(reading.rateMcuH))
            Spacer(minLength: 0)
            metric("Assignments", String(reading.activeAssignments))
        }
        .padding(.top, 4)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Colab balance, rate and assignments")
        .accessibilityValue("\(CC.cu(reading.balanceMcu)) compute units, \(CC.cu(reading.rateMcuH)) compute units per hour, \(reading.assignmentLabel)")
    }

    private func metric(_ name: String, _ value: String, alignment: HorizontalAlignment = .trailing) -> some View {
        VStack(alignment: alignment, spacing: 3) {
            Text(name).font(CC.note).foregroundStyle(HudInk.secondary(scheme))
            Text(value).font(.system(size: 17, weight: .medium).monospacedDigit())
                .lineLimit(1).minimumScaleFactor(0.75).textSelection(.enabled)
        }
    }

    @ViewBuilder
    private var unavailable: some View {
        Text(monitor.connection(at: now, connected: connected))
            .foregroundStyle(HudInk.warning(scheme))
        if let last = monitor.history.first {
            Text("Last balance · \(CC.cu(last.balanceMcu)) CU · \(CC.time(last.observedWallS))")
                .monospacedDigit()
            CCNote("Current rate and assignment count unknown")
        } else {
            CCNote("Balance, rate and assignment count unknown")
        }
        if let check = monitor.check, check.issue == "credentials_missing" || check.issue == "rejected" {
            let command = profile.map { "ultra account auth \($0.shortCode)" } ?? "colab usage"
            Text(check.auth == "adc" ? "Check the ADC sign-in in Terminal." :
                 "Run \(command) in Terminal to sign in. Then select Refresh.")
                .textSelection(.enabled)
        }
    }

    private var navigation: some View {
        HStack(spacing: 0) {
            ForEach(ColabDetail.allCases, id: \.self) { item in
                let selected = item == detail
                Button { detail = item } label: {
                    Text(item.rawValue)
                        .font(CC.strong)
                        .foregroundStyle(selected ? HudInk.accent(scheme) : HudInk.secondary(scheme))
                        .frame(maxWidth: .infinity, minHeight: 28)
                        .contentShape(Rectangle())
                        .overlay(alignment: .bottom) {
                            if selected {
                                Rectangle().fill(HudInk.accent(scheme)).frame(height: 2)
                                    .matchedGeometryEffect(id: "detail", in: selection)
                            }
                        }
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
        .background(alignment: .bottom) { HairlineDivider() }
        .animation(reduceMotion ? nil : HudMotion.selection, value: detail)
    }

    @ViewBuilder
    private var summary: some View {
        if let check = monitor.check {
            HStack {
                Text(check.inventory.tierLabel).font(CC.strong).textSelection(.enabled)
                Spacer(minLength: 8)
                if let reading = monitor.current(at: now, connected: connected) {
                    let age = UInt64(max(0, now - reading.observedWallS))
                    CCNote("\(check.source) · \(CockpitFormatters.ageShort(age)) ago")
                }
            }
            if check.accountId != nil {
                Text(check.inventory.summary)
                    .help("Eligibility does not guarantee available hardware. Select Runtimes for details.")
            }
        }
        if let estimate = monitor.forecast(at: now, connected: connected) {
            let floor = floorMcu ?? snapshot.allowances.colabFloorMcu
            Text("Estimate to \(CockpitFormatters.cuShort(floor)) CU floor · \(estimate)")
                .help("This assumes a constant account rate. Session duration and grant expiry are unknown.")
        } else if let reading = monitor.current(at: now, connected: connected), reading.rateMcuH > 0 {
            CCNote("Time estimate unavailable")
        }
        if let manual = monitor.manual {
            CCNote("Manual · \(CC.cu(manual.balanceMcu)) CU · \(CC.time(manual.observedWallS))")
        }
    }

    @ViewBuilder
    private var inventory: some View {
        Text(snapshot.admissionReason).textSelection(.enabled)
        if let check = monitor.check, check.accountId != nil {
            let items = check.inventory
            CCNote("Google inventory · \(CC.time(check.checkedWallS)) local time")
            if let error = items.subscriptionError {
                Text("Subscription · \(ColabCheck.reason(error))")
            }
            if let runtimes = items.runtimes {
                if runtimes.isEmpty { Text("Google listed no runtimes.") }
                ForEach(runtimes, id: \.name) { runtime in
                    CCPair(top: "External · \(runtime.hardware)", bottom: runtime.name)
                        .textSelection(.enabled)
                }
            } else {
                Text("Runtimes · \(ColabCheck.reason(items.runtimesError))")
            }
            HairlineDivider()
            if let eligible = items.eligible {
                HStack(alignment: .firstTextBaseline) {
                    Text("Eligible configurations").font(CC.heading)
                    Spacer(minLength: 4)
                    CCNote("Capacity unknown")
                }
                if eligible.isEmpty { Text("None listed") }
                configurations(eligible)
            } else {
                Text("Hardware · \(ColabCheck.reason(items.eligibilityError))")
            }
        } else {
            CCNote("Runtime inventory unavailable")
        }
    }

    /// Keep unfamiliar configurations verbatim. Only Google can report capacity.
    private func configurations(_ values: [String]) -> some View {
        let options = ColabHardware(values)
        return VStack(alignment: .leading, spacing: 8) {
            if !options.models.isEmpty {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 6) {
                    GridRow {
                        CCHead(text: "Hardware")
                        CCHead(text: "Standard")
                        CCHead(text: "High memory")
                    }
                    HairlineDivider().gridCellUnsizedAxes(.horizontal)
                    ForEach(options.models, id: \.self) { model in
                        GridRow {
                            Text(model == "CPU NONE" ? "CPU" : model).ccFill().textSelection(.enabled)
                            eligibility(options.standard.contains(model))
                            eligibility(options.highMemory.contains(model))
                        }
                        .accessibilityElement(children: .combine)
                    }
                }
            }
            ForEach(options.other, id: \.self) { Text($0).textSelection(.enabled) }
        }
    }

    private func eligibility(_ eligible: Bool) -> some View {
        Text(eligible ? "Yes" : "—")
            .foregroundStyle(eligible ? HudInk.primary(scheme) : HudInk.muted(scheme))
            .accessibilityLabel(eligible ? "Eligible" : "Unlisted")
    }

    private var budgets: some View {
        let owners = snapshot.owners.filter { $0.colabLimitMcu > 0 }
        return VStack(alignment: .leading, spacing: 10) {
            Text("Local project budgets").font(CC.heading)
            CCNote("All accounts · Compute units")
            if monitor.localReservedMcu > 0 {
                Text("Local reservations have no verified Google account.")
                    .foregroundStyle(HudInk.warning(scheme))
            }
            Text("Reserved \(CC.cu(monitor.localReservedMcu)) · Known holds \(CC.cu(monitor.pendingMcu))")
                .monospacedDigit()
            if owners.isEmpty {
                CCNote("No project budgets")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 8) {
                    GridRow {
                        CCHead(text: "Project")
                        CCHead(text: "Reserved", numeric: true)
                        CCHead(text: "Available", numeric: true)
                    }
                    HairlineDivider().gridCellUnsizedAxes(.horizontal)
                    ForEach(owners) { owner in
                        GridRow {
                            Text(owner.ownerId).ccFill()
                            CCNumber(column: "Reserved", value: owner.colabReservedMcu.map(CC.cu) ?? "—")
                            CCNumber(column: "Available", value: owner.colabRemainingMcu.map(CC.cu) ?? "—")
                        }
                    }
                }
                .textSelection(.enabled)
            }
        }
    }

    @ViewBuilder
    private var history: some View {
        if let account = monitor.check?.accountId ?? monitor.historyAccountId {
            let label = monitor.check?.accountId == nil ? "Previous account" : profile?.displayLabel ?? "Account"
            CCNote("\(label) · \(account.prefix(10))").textSelection(.enabled)
        }
        if monitor.history.isEmpty {
            CCNote("No verified readings")
        } else {
            Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 8) {
                GridRow {
                    CCHead(text: "Local time")
                    CCHead(text: "Balance · CU", numeric: true)
                    CCHead(text: "Rate · CU/h", numeric: true)
                }
                HairlineDivider().gridCellUnsizedAxes(.horizontal)
                ForEach(monitor.history.indices, id: \.self) { index in
                    let row = monitor.history[index]
                    GridRow {
                        Text(CC.time(row.observedWallS)).monospacedDigit().ccFill()
                        CCNumber(column: "Balance", value: CC.cu(row.balanceMcu))
                        CCNumber(column: "Rate", value: CC.cu(row.rateMcuH))
                    }
                }
            }
            .textSelection(.enabled)
        }
        CCNote("Session charges and grant expiry are unknown.")
    }
}

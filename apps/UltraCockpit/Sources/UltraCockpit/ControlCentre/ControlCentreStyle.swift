import SwiftUI
import UltraCockpitCore

/// The Control Centre uses three type sizes, plum ink, hairline rules and one accent.
/// Warning and critical ink show only risks and stop controls.
enum CC {
    static let heading = Font.system(size: 15, weight: .semibold)
    static let body = Font.system(size: 12)
    static let strong = Font.system(size: 12, weight: .semibold)
    static let note = Font.system(size: 11)
    static let code = Font.system(size: 11, design: .monospaced)

    /// Three decimals, so that a column of CU values aligns on the point.
    static func cu(_ mcu: Int64) -> String {
        let sign = mcu < 0 ? "-" : ""
        let magnitude = mcu.magnitude
        return sign + "\(magnitude / 1_000)." + String(format: "%03llu", magnitude % 1_000)
    }

    static func rate(_ mcuH: Int64) -> String { cu(mcuH) + " CU/h" }

    /// `20:16:05` today, `Dec 15, 20:16` on another day of this year. One 24-hour clock, so
    /// that a column of times aligns.
    static func time(_ wallS: Int64?, now: Date = Date()) -> String {
        guard let wallS else { return "—" }
        let date = Date(timeIntervalSince1970: TimeInterval(wallS))
        let calendar = Calendar.current
        if calendar.isDate(date, inSameDayAs: now) { return todayFormat.string(from: date) }
        return calendar.isDate(date, equalTo: now, toGranularity: .year)
            ? dayFormat.string(from: date)
            : yearFormat.string(from: date)
    }

    private static let todayFormat = fixedFormat("HH:mm:ss")
    private static let dayFormat = fixedFormat("MMM d, HH:mm")
    private static let yearFormat = fixedFormat("MMM d yyyy, HH:mm")

    private static func fixedFormat(_ pattern: String) -> DateFormatter {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = pattern
        return formatter
    }

    static func duration(_ seconds: Int64) -> String {
        let s = max(0, seconds)
        if s >= 3_600 { return "\(s / 3_600)h \(String(format: "%02lld", (s % 3_600) / 60))m" }
        return "\(s / 60)m \(String(format: "%02lld", s % 60))s"
    }

    static func countdown(to deadline: Int64?, now: Int64) -> String {
        guard let deadline else { return "—" }
        return deadline > now ? duration(deadline - now) : "due"
    }

    static func workload(_ profile: WorkloadProfile) -> String {
        switch profile {
        case .accountMonitor: "Account monitor"
        case .interactiveCompute: "Interactive compute"
        case .supervisedExecution: "Supervised execution"
        case .unattendedExecution: "Unattended execution"
        case .externalStorage: "External storage"
        case .agentExecution: "Agent execution"
        case .calibration: "Calibration"
        }
    }

    static func sleep(_ policy: SleepPolicy) -> String {
        policy == .stopOnSleep ? "Stops on sleep" : "Keeps running on sleep"
    }

    static func short(_ id: String?) -> String {
        guard let id, !id.isEmpty else { return "not verified" }
        return id.count > 14 ? String(id.prefix(12)) + "…" : id
    }
}

struct CCRule: View {
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Rectangle()
            .fill(HudInk.divider(scheme))
            .frame(height: 1)
            .accessibilityHidden(true)
    }
}

/// A heading, an optional remark and trailing actions above one hairline.
struct CCSection<Content: View, Actions: View>: View {
    let title: String
    var note: String? = nil
    @ViewBuilder let actions: () -> Actions
    @ViewBuilder let content: () -> Content
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(title)
                    .font(CC.heading)
                    .foregroundStyle(HudInk.primary(scheme))
                    .accessibilityAddTraits(.isHeader)
                if let note {
                    Text(note)
                        .font(CC.note)
                        .foregroundStyle(HudInk.muted(scheme))
                        .lineLimit(2)
                }
                Spacer(minLength: 8)
                actions()
            }
            CCRule()
            content()
        }
    }
}

extension CCSection where Actions == EmptyView {
    init(title: String, note: String? = nil, @ViewBuilder content: @escaping () -> Content) {
        self.init(title: title, note: note, actions: { EmptyView() }, content: content)
    }
}

/// A column heading. Numeric columns align right.
struct CCHead: View {
    let text: String
    var numeric = false
    /// Extra room before a column whose values differ in form from the ones at its left.
    var leadingGap: CGFloat = 0
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Text(text)
            .font(CC.note)
            .foregroundStyle(HudInk.muted(scheme))
            .lineLimit(1)
            .padding(.leading, leadingGap)
            .gridColumnAlignment(numeric ? .trailing : .leading)
    }
}

/// A right-aligned number that VoiceOver reads with its column name.
struct CCNumber: View {
    let column: String
    let value: String
    var tone: Color? = nil
    var leadingGap: CGFloat = 0
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Text(value)
            .font(CC.body.monospacedDigit())
            .foregroundStyle(tone ?? HudInk.primary(scheme))
            .lineLimit(1)
            .fixedSize()
            .padding(.leading, leadingGap)
            .accessibilityLabel(column)
            .accessibilityValue(value)
    }
}

extension View {
    /// The column of this cell takes the free width, so that the rules reach the margin.
    func ccFill() -> some View {
        frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Two lines in one cell: the value and its context.
struct CCPair: View {
    let top: String
    let bottom: String
    var bottomTone: Color? = nil
    /// The top line is an identifier that the person can copy.
    var code = false
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(alignment: .leading, spacing: 1) {
            if code {
                Text(top)
                    .font(CC.code)
                    .foregroundStyle(HudInk.primary(scheme))
                    .textSelection(.enabled)
            } else {
                Text(top)
                    .font(CC.body)
                    .foregroundStyle(HudInk.primary(scheme))
            }
            Text(bottom)
                .font(CC.note)
                .foregroundStyle(bottomTone ?? HudInk.muted(scheme))
        }
        .lineLimit(1)
        .help("\(top)\n\(bottom)")
        .accessibilityElement(children: .combine)
    }
}

/// One labelled value in a form or a summary.
struct CCFact: View {
    let label: String
    let value: String
    var tone: Color? = nil
    /// Numbers align right. It sets the whole grid column, so give one value to all rows of a grid.
    var numeric = false
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        GridRow {
            Text(label)
                .font(CC.note)
                .foregroundStyle(HudInk.muted(scheme))
                .accessibilityHidden(true)
            Text(value)
                .font(CC.body.monospacedDigit())
                .foregroundStyle(tone ?? HudInk.primary(scheme))
                .textSelection(.enabled)
                .multilineTextAlignment(numeric ? .trailing : .leading)
                .fixedSize(horizontal: false, vertical: true)
                .gridColumnAlignment(numeric ? .trailing : .leading)
                .accessibilityLabel(label)
                .accessibilityValue(value)
        }
    }
}

struct CCNote: View {
    let text: String
    var tone: Color? = nil
    @Environment(\.colorScheme) private var scheme

    init(_ text: String, tone: Color? = nil) {
        self.text = text
        self.tone = tone
    }

    var body: some View {
        Text(text)
            .font(CC.note)
            .foregroundStyle(tone ?? HudInk.muted(scheme))
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// A quiet filled control. `focal` marks the one next step; `destructive` marks a stop.
struct CCButtonStyle: ButtonStyle {
    enum Role { case plain, focal, destructive }
    var role: Role = .plain

    func makeBody(configuration: Configuration) -> some View {
        Face(role: role, configuration: configuration)
    }

    private struct Face: View {
        let role: Role
        let configuration: Configuration
        @Environment(\.colorScheme) private var scheme
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false

        private var ink: Color {
            guard isEnabled else { return HudInk.muted(scheme) }
            switch role {
            case .plain: return HudInk.primary(scheme)
            case .focal: return HudInk.paper(scheme)
            case .destructive: return HudInk.critical(scheme)
            }
        }

        private var fill: Color {
            guard isEnabled else { return HudInk.primary(scheme).opacity(0.04) }
            switch role {
            case .plain: return HudInk.primary(scheme).opacity(hovered ? 0.13 : 0.07)
            case .focal: return HudInk.accent(scheme).opacity(hovered ? 0.88 : 1)
            case .destructive: return HudInk.critical(scheme).opacity(hovered ? 0.18 : 0.09)
            }
        }

        var body: some View {
            configuration.label
                .font(CC.strong)
                .foregroundStyle(ink)
                .lineLimit(1)
                .padding(.horizontal, 10)
                .padding(.vertical, 5)
                .background(fill, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                .overlay {
                    if role == .destructive && isEnabled {
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .strokeBorder(ink.opacity(0.45), lineWidth: 1)
                    }
                }
                .contentShape(Rectangle())
                .opacity(configuration.isPressed ? 0.65 : 1)
                .onHover { hovered = $0 }
                .fixedSize()
        }
    }
}

/// The persistent risk alert. It has no timer.
struct CCAlert: View {
    let title: String
    let message: String
    var tone: Color? = nil
    var maxLines: Int? = nil
    var dismiss: (() -> Void)? = nil
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Rectangle()
                .fill(tone ?? HudInk.critical(scheme))
                .frame(width: 2)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(title)
                    .font(CC.strong)
                    .foregroundStyle(tone ?? HudInk.critical(scheme))
                    .accessibilityAddTraits(.isHeader)
                Text(message)
                    .font(CC.body)
                    .foregroundStyle(HudInk.primary(scheme))
                    .textSelection(.enabled)
                    .lineLimit(maxLines)
                    .fixedSize(horizontal: false, vertical: true)
                    .help(message)
            }
            Spacer(minLength: 8)
            if let dismiss {
                Button("Dismiss", action: dismiss)
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Dismiss \(title)")
                    .accessibilityHint("The alert returns if the condition changes.")
            }
        }
        .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Records that never clip their actions

/// One named value of a record.
struct CCMetric {
    let name: String
    let value: String
    var tone: Color? = nil
}

/// Rows with an identity, some numbers and actions. A wide panel shows one aligned table.
/// A narrow panel puts the numbers and the actions below the identity, so no action clips.
struct CCRecords<Row, Identity: View, Actions: View>: View {
    let rows: [Row]
    let id: (Row) -> String
    let title: String
    let columns: [String]
    var identityWidth: CGFloat = 270
    var metricWidth: CGFloat = 82
    var actionWidth: CGFloat = 190
    let metrics: (Row) -> [CCMetric]
    @ViewBuilder let identity: (Row) -> Identity
    @ViewBuilder let actions: (Row) -> Actions

    var body: some View {
        ViewThatFits(in: .horizontal) {
            table
            stack
        }
    }

    private func identityFrame<V: View>(_ view: V) -> some View {
        view.frame(
            minWidth: identityWidth, idealWidth: identityWidth, maxWidth: .infinity,
            alignment: .leading)
    }

    private var table: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                identityFrame(CCHead(text: title))
                ForEach(columns, id: \.self) {
                    CCHead(text: $0).frame(width: metricWidth, alignment: .trailing)
                }
                Color.clear.frame(width: actionWidth, height: 1)
            }
            .accessibilityHidden(true)
            ForEach(rows, id: id) { row in
                CCRule()
                HStack(alignment: .top, spacing: 12) {
                    identityFrame(identity(row))
                    ForEach(metrics(row), id: \.name) {
                        CCNumber(column: $0.name, value: $0.value, tone: $0.tone)
                            .frame(width: metricWidth, alignment: .trailing)
                            .padding(.top, 5)
                    }
                    actions(row).frame(width: actionWidth, alignment: .trailing)
                }
            }
        }
    }

    private var stack: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(rows, id: id) { row in
                // The section already has a rule above the first record.
                if rows.first.map(id) != id(row) { CCRule() }
                identity(row)
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .bottom, spacing: 20) {
                        labelled(metrics(row))
                        Spacer(minLength: 0)
                        actions(row)
                    }
                    VStack(alignment: .leading, spacing: 10) {
                        labelled(metrics(row))
                        actions(row)
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func labelled(_ values: [CCMetric]) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 6) {
            ForEach(Array(stride(from: 0, to: values.count, by: 3)), id: \.self) { start in
                GridRow {
                    ForEach(values[start..<min(start + 3, values.count)], id: \.name) { metric in
                        VStack(alignment: .leading, spacing: 1) {
                            CCHead(text: metric.name).accessibilityHidden(true)
                            CCNumber(column: metric.name, value: metric.value, tone: metric.tone)
                        }
                    }
                }
            }
        }
    }
}

private extension ForEach where Content: View {
    /// Identify rows by a function, so that a wire model needs no `Identifiable` conformance.
    init<Row>(_ rows: [Row], id: @escaping (Row) -> String, @ViewBuilder content: @escaping (Row) -> Content)
    where Data == [CCIdentified<Row>], ID == String {
        self.init(rows.map { CCIdentified(id: id($0), row: $0) }, id: \.id) { content($0.row) }
    }
}

struct CCIdentified<Row> {
    let id: String
    let row: Row
}

/// Use the native disclosure control for optional details and settled records.
struct CCDisclosure<Content: View>: View {
    let title: String
    @ViewBuilder let content: () -> Content
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        DisclosureGroup {
            content().padding(.top, 6)
        } label: {
            Text(title).font(CC.body).foregroundStyle(HudInk.secondary(scheme))
        }
        .tint(HudInk.accent(scheme))
        .padding(.vertical, 3)
    }
}

/// States which rows the account selection hides, and shows them again.
struct CCOtherAccounts: View {
    let text: String
    let store: CockpitStore

    var body: some View {
        HStack(spacing: 10) {
            CCNote(text)
            Button("Show all accounts") { store.selectedAccountId = nil }
                .buttonStyle(CCButtonStyle())
        }
    }
}

extension CockpitStore {
    /// The account whose rows the Control Centre shows, or all accounts.
    var scopeName: String { selectedAccount?.profile.alias ?? "All accounts" }

    func isInScope(_ profileId: String) -> Bool {
        guard let selected = selectedAccount else { return true }
        return selected.profile.profileId == profileId
    }

    func accountName(_ profileId: String) -> String {
        snapshot?.accounts.first { $0.profile.profileId == profileId }?.profile.alias ?? profileId
    }
}

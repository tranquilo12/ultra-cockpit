import AppKit
import SwiftUI
import UltraCockpitCore

// MARK: - Ink and Surface Tokens
// Type scale of the HUD: 13 pt titles, 12 pt rows and controls, 11 pt notes.
// Plum or ivory ink carries the text. Pine marks an action or a live runtime, amber marks a
// risk and red marks a stop. The values follow the tokens of the shriramsunder.com site.

enum HudInk {
    private static func pick(_ scheme: ColorScheme, light: UInt32, dark: UInt32) -> Color {
        let hex = scheme == .dark ? dark : light
        return Color(
            .sRGB, red: Double((hex >> 16) & 0xFF) / 255, green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255)
    }

    static func paper(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0xF8F4E9, dark: 0x171422) }
    static func primary(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0x352541, dark: 0xEFE9DA) }
    static func secondary(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0x4D3F58, dark: 0xC5BDD0) }
    static func muted(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0x685B70, dark: 0xA79FB4) }
    static func accent(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0x245A48, dark: 0x79BCA0) }
    static func warning(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0x8A4614, dark: 0xE8A074) }
    static func critical(_ scheme: ColorScheme) -> Color { pick(scheme, light: 0xA3212E, dark: 0xFF7F8A) }

    static func barTrack(_ scheme: ColorScheme) -> Color {
        primary(scheme).opacity(scheme == .dark ? 0.20 : 0.15)
    }

    static func divider(_ scheme: ColorScheme) -> Color {
        primary(scheme).opacity(scheme == .dark ? 0.18 : 0.16)
    }
}

// MARK: - Unified Motion Curves & Tactile Button Style

enum HudMotion {
    static let tabSwitch: Animation = .snappy(duration: 0.22, extraBounce: 0.0)
    static let expand: Animation = .snappy(duration: 0.22, extraBounce: 0.0)
    static let hover: Animation = .easeOut(duration: 0.12)
    static let press: Animation = .easeOut(duration: 0.08)
    static let bar: Animation = .snappy(duration: 0.24, extraBounce: 0.0)
}

struct QuietPressButtonStyle: ButtonStyle {
    var pressedScale: CGFloat = 0.975

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? pressedScale : 1.0)
            .opacity(configuration.isPressed ? 0.84 : 1.0)
            .animation(HudMotion.press, value: configuration.isPressed)
    }
}

/// The one translucent surface of the panel: system material under a paper tint, and a 1 pt rim.
/// The tint keeps the ink readable on any desktop. Reduce Transparency makes it solid paper.
struct HudSurface: ViewModifier {
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 19, style: .continuous)
        content
            .tint(HudInk.accent(colorScheme))
            .clipShape(shape)
            .background {
                if reduceTransparency || contrast == .increased {
                    shape.fill(HudInk.paper(colorScheme))
                } else {
                    ZStack {
                        shape.fill(.regularMaterial)
                        shape.fill(HudInk.paper(colorScheme).opacity(colorScheme == .dark ? 0.67 : 0.62))
                    }
                }
            }
            .overlay {
                shape.strokeBorder(
                    contrast == .increased ? HudInk.primary(colorScheme) : HudInk.divider(colorScheme),
                    lineWidth: 1)
                    .allowsHitTesting(false)
            }
    }
}

extension View {
    func hudSurface() -> some View {
        modifier(HudSurface())
    }
}

// MARK: - Pinned Header, Scrolling Body, Pinned Footer

/// Three subviews inside one height limit. The header and the footer keep their natural height.
/// The body takes its content height, or the room that is left, and then it scrolls.
///
/// A `Layout` settles in one pass, so the first drawing already obeys the limit.
struct HudColumn: Layout {
    var maxHeight: CGFloat

    private func heights(width: CGFloat, _ subviews: Subviews) -> [CGFloat] {
        let proposal = ProposedViewSize(width: width, height: nil)
        let natural = subviews.map { $0.sizeThatFits(proposal).height }
        guard natural.count == 3 else { return natural }
        let room = max(0, maxHeight - natural[0] - natural[2])
        return [natural[0], min(natural[1], room), natural[2]]
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? 376
        return CGSize(width: width, height: heights(width: width, subviews).reduce(0, +))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for (subview, height) in zip(subviews, heights(width: bounds.width, subviews)) {
            subview.place(
                at: CGPoint(x: bounds.minX, y: y), anchor: .topLeading,
                proposal: ProposedViewSize(width: bounds.width, height: height))
            y += height
        }
    }
}

// MARK: - Quiet Semantic Status Dot (Zero Halo, Zero Idle Animation)

struct QuietStatusDot: View {
    let color: Color
    var size: CGFloat = 7
    var outlined: Bool = false

    var body: some View {
        if outlined {
            Circle()
                .strokeBorder(color, lineWidth: 1.3)
                .frame(width: size, height: size)
        } else {
            Circle()
                .fill(color)
                .frame(width: size, height: size)
        }
    }
}

// MARK: - Quiet Linear Bar with Optional Reserve Cliff Tick

struct QuietProgressBar: View {
    let fraction: Double
    var tint: Color? = nil
    var height: CGFloat = 4
    var markerFraction: Double? = nil

    @Environment(\.colorScheme) private var colorScheme

    private var clamped: CGFloat {
        CGFloat(min(1.0, max(0.0, fraction)))
    }

    var body: some View {
        let fillTint = tint ?? HudInk.primary(colorScheme).opacity(0.90)
        Group {
            if let mf = markerFraction, mf > 0.01 && mf < 0.99 {
                GeometryReader { geo in
                    let w = geo.size.width
                    ZStack(alignment: .leading) {
                        barCore(fillTint: fillTint)
                        Rectangle()
                            .fill(Color.primary.opacity(0.75))
                            .frame(width: 1.5, height: height + 3)
                            .offset(x: min(w - 1.5, max(0, w * CGFloat(mf))))
                    }
                }
            } else {
                barCore(fillTint: fillTint)
            }
        }
        .frame(height: height)
        .animation(HudMotion.bar, value: clamped)
        .accessibilityHidden(true)
    }

    private func barCore(fillTint: Color) -> some View {
        Capsule()
            .fill(HudInk.barTrack(colorScheme))
            .overlay(alignment: .leading) {
                GeometryReader { geo in
                    Capsule().fill(fillTint).frame(width: geo.size.width * clamped)
                }
            }
    }
}

// MARK: - Multi-Account Scope Switch (All (2) | Personal | LSC)

struct AccountScopeOption: Identifiable, Equatable {
    let id: String // "" for All, or profileId
    let profileId: String?
    let label: String
    let dotTone: SemanticTone?
    let outlinedDot: Bool
}

struct AccountScopeSwitch: View {
    let options: [AccountScopeOption]
    @Binding var selection: String?
    var body: some View {
        ViewThatFits(in: .horizontal) {
            if options.count <= 5 {
                picker.pickerStyle(.segmented).fixedSize()
            }
            picker.pickerStyle(.menu).lineLimit(1)
        }
        .accessibilityHint("Selects the profile to display. The active CLI login stays the same.")
    }

    private var picker: some View {
        Picker("Account", selection: $selection) {
            ForEach(options) { option in
                let attention = option.dotTone == .warning || option.dotTone == .critical
                let mark = attention ? "⚠︎ " : (option.outlinedDot ? "○ " : "")
                Text(mark + option.label)
                    .tag(option.profileId)
                    .accessibilityLabel(option.label)
                    .accessibilityValue(attention ? "Needs attention" : (option.outlinedDot ? "No current reading" : ""))
            }
        }
        .font(.system(size: 12))
        .labelsHidden()
    }
}

// MARK: - Quiet Controls

struct BorderlessIconButton: View {
    let systemName: String
    var tint: Color? = nil
    var isDisabled: Bool = false
    let help: String
    /// The short spoken name. Without one, VoiceOver reads the help text.
    var accessibilityLabel: String? = nil
    let action: () -> Void

    @State private var hovered = false
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(foreground)
                .frame(width: 24, height: 24)
                .background(
                    hovered && !isDisabled ? Color.primary.opacity(0.08) : Color.clear,
                    in: RoundedRectangle(cornerRadius: 4)
                )
                .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.92))
        .disabled(isDisabled)
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hovered = isOver
            }
        }
        .help(help)
        .accessibilityLabel(accessibilityLabel ?? help)
    }

    private var foreground: Color {
        if isDisabled { return HudInk.muted(colorScheme).opacity(0.55) }
        if let tint { return tint }
        return hovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme)
    }
}

/// Text inside a 1 pt rule, the same control as in the Control Centre. `tint` marks a stop.
struct HairlineButton: View {
    let title: String
    var systemName: String? = nil
    var tint: Color? = nil
    var isDisabled: Bool = false
    let help: String
    let action: () -> Void

    @State private var hovered = false
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                if let systemName {
                    Image(systemName: systemName)
                        .font(.system(size: 11, weight: .semibold))
                }
                Text(title)
                    .font(.system(size: 12, weight: .medium))
            }
            .foregroundStyle(ink)
            .lineLimit(1)
            .padding(.horizontal, 9)
            .padding(.vertical, 3)
            .background(
                hovered && !isDisabled ? ink.opacity(0.08) : Color.clear,
                in: RoundedRectangle(cornerRadius: 4)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 4)
                    .strokeBorder(
                        isDisabled ? HudInk.divider(colorScheme) : ink.opacity(0.55), lineWidth: 1)
            )
            .contentShape(Rectangle())
            .fixedSize()
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.97))
        .disabled(isDisabled)
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hovered = isOver
            }
        }
        .help(help)
    }

    private var ink: Color {
        if isDisabled { return HudInk.muted(colorScheme) }
        return tint ?? HudInk.primary(colorScheme)
    }
}

struct HairlineDivider: View {
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Rectangle()
            .fill(HudInk.divider(colorScheme))
            .frame(height: 1)
            .accessibilityHidden(true)
    }
}

// MARK: - Zero-Overlap Clipped Accordion Reveal

struct AccordionReveal<Content: View>: View {
    let isExpanded: Bool
    @ViewBuilder let content: () -> Content

    var body: some View {
        AccordionContainer(progress: isExpanded ? 1.0 : 0.0, content: content)
    }
}

private struct AccordionContainer<Content: View>: View, Animatable {
    var progress: CGFloat
    @ViewBuilder let content: () -> Content

    var animatableData: CGFloat {
        get { progress }
        set { progress = newValue }
    }

    var body: some View {
        if progress > 0.001 {
            AccordionLayout(progress: progress) {
                content()
                    .opacity(Double(min(1.0, progress * 1.35)))
            }
            .clipped()
            .allowsHitTesting(progress > 0.5)
        }
    }
}

private struct AccordionLayout: Layout {
    var progress: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        guard let first = subviews.first else { return .zero }
        let natural = first.sizeThatFits(proposal)
        return CGSize(
            width: proposal.width ?? natural.width,
            height: max(0, natural.height * progress)
        )
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        guard let first = subviews.first else { return }
        let natural = first.sizeThatFits(proposal)
        first.place(
            at: CGPoint(x: bounds.minX, y: bounds.minY),
            anchor: .topLeading,
            proposal: ProposedViewSize(width: bounds.width, height: natural.height)
        )
    }
}

// MARK: - Smooth Tab / Scope Morph Layout (Zero Stacking, Zero Height Stall)

private struct MorphBranchTagKey: LayoutValueKey {
    static let defaultValue: String = ""
}

extension View {
    func morphBranchTag(_ tag: String) -> some View {
        layoutValue(key: MorphBranchTagKey.self, value: tag)
    }
}

struct SmoothMorphLayout: Layout {
    let activeTag: String

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let target = subviews.first(where: { $0[MorphBranchTagKey.self] == activeTag }) ?? subviews.last
        guard let target else { return .zero }
        return target.sizeThatFits(proposal)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for subview in subviews {
            let natural = subview.sizeThatFits(ProposedViewSize(width: bounds.width, height: nil))
            subview.place(
                at: CGPoint(x: bounds.minX, y: bounds.minY),
                anchor: .topLeading,
                proposal: ProposedViewSize(width: bounds.width, height: natural.height)
            )
        }
    }
}

import AppKit
import SwiftUI
import UltraCockpitCore

// MARK: - High-Contrast Adaptive Ink & Surface Tokens (Option 2A)

enum HudInk {
    static func primary(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white : Color(white: 0.08)
    }

    static func secondary(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.80) : Color.black.opacity(0.74)
    }

    static func muted(_ scheme: ColorScheme) -> Color {
        scheme == .dark ? Color.white.opacity(0.64) : Color.black.opacity(0.58)
    }

    static func accent(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 0.42, green: 0.68, blue: 1.0)
            : Color(red: 0.08, green: 0.40, blue: 0.86)
    }

    static func warning(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 1.0, green: 0.72, blue: 0.25)
            : Color(red: 0.66, green: 0.33, blue: 0.0)
    }

    static func critical(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 1.0, green: 0.42, blue: 0.42)
            : Color(red: 0.78, green: 0.12, blue: 0.14)
    }

    static func barTrack(_ scheme: ColorScheme) -> Color {
        Color.primary.opacity(scheme == .dark ? 0.22 : 0.16)
    }

    static func divider(_ scheme: ColorScheme) -> Color {
        Color.primary.opacity(scheme == .dark ? 0.18 : 0.14)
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

struct HudTileSurface<S: InsettableShape>: ViewModifier {
    let shape: S
    @Environment(\.colorScheme) private var colorScheme

    func body(content: Content) -> some View {
        content
            .clipShape(shape)
            .background {
                ZStack {
                    shape.fill(.regularMaterial)
                    shape.fill(
                        Color(nsColor: .windowBackgroundColor)
                            .opacity(colorScheme == .dark ? 0.88 : 0.90)
                    )
                }
                .clipShape(shape)
                // Attach shadow strictly to the simple rounded shape (never the composite text subtree)
                // so CoreAnimation never re-rasterizes the tile silhouette during height animations.
                .shadow(
                    color: Color.black.opacity(colorScheme == .dark ? 0.40 : 0.16),
                    radius: 10,
                    x: 0,
                    y: 4
                )
            }
            .overlay {
                shape.strokeBorder(
                    Color.primary.opacity(colorScheme == .dark ? 0.22 : 0.16),
                    lineWidth: 1.0
                )
                .allowsHitTesting(false)
            }
    }
}

extension View {
    func hudTileSurface<S: InsettableShape>(in shape: S) -> some View {
        modifier(HudTileSurface(shape: shape))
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
    var height: CGFloat = 5.5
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
    }

    private func barCore(fillTint: Color) -> some View {
        ZStack(alignment: .leading) {
            Capsule()
                .fill(HudInk.barTrack(colorScheme))
            Rectangle()
                .fill(fillTint)
                .scaleEffect(x: clamped > 0.005 ? clamped : 0.0, y: 1.0, anchor: .leading)
        }
        .clipShape(Capsule())
    }
}

// MARK: - Quiet HUD Tab Switch (Usage | Services | Checks)

private struct TabSegmentAnchorKey: PreferenceKey {
    static var defaultValue: Anchor<CGRect>? = nil
    static func reduce(value: inout Anchor<CGRect>?, nextValue: () -> Anchor<CGRect>?) {
        if let next = nextValue() {
            value = next
        }
    }
}

private struct ScopeSegmentAnchorKey: PreferenceKey {
    static var defaultValue: Anchor<CGRect>? = nil
    static func reduce(value: inout Anchor<CGRect>?, nextValue: () -> Anchor<CGRect>?) {
        if let next = nextValue() {
            value = next
        }
    }
}

struct HudTabSwitch: View {
    @Binding var selection: HudTab
    @State private var hoveredTab: HudTab? = nil
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        HStack(spacing: 2) {
            ForEach(HudTab.allCases, id: \.self) { tab in
                segment(tab)
            }
        }
        .padding(2.5)
        .backgroundPreferenceValue(TabSegmentAnchorKey.self) { anchor in
            GeometryReader { proxy in
                if let anchor {
                    let rect = proxy[anchor]
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(Color.primary.opacity(colorScheme == .dark ? 0.24 : 0.16))
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .strokeBorder(Color.primary.opacity(colorScheme == .dark ? 0.22 : 0.14), lineWidth: 0.5)
                        )
                        .frame(width: rect.width, height: rect.height)
                        .offset(x: rect.minX, y: rect.minY)
                        .animation(HudMotion.tabSwitch, value: selection)
                }
            }
            .allowsHitTesting(false)
        }
        .background(
            Color.primary.opacity(colorScheme == .dark ? 0.12 : 0.09),
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
    }

    private func segment(_ tab: HudTab) -> some View {
        let selected = (selection == tab)
        let hovered = (hoveredTab == tab && !selected)
        return Button {
            guard selection != tab else { return }
            withAnimation(HudMotion.tabSwitch) {
                selection = tab
            }
        } label: {
            Text(tab.label)
                .font(.system(size: 11.5, weight: selected ? .semibold : .medium))
                .foregroundStyle(
                    selected || hovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme)
                )
                .padding(.horizontal, 9)
                .padding(.vertical, 3.5)
                .background {
                    if hovered {
                        RoundedRectangle(cornerRadius: 6, style: .continuous)
                            .fill(Color.primary.opacity(colorScheme == .dark ? 0.08 : 0.06))
                    }
                }
                .anchorPreference(key: TabSegmentAnchorKey.self, value: .bounds) { bounds in
                    selected ? bounds : nil
                }
                .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.97))
        .accessibilityLabel("\(tab.label) tab")
        .accessibilityValue(selected ? "Selected" : "Not selected")
        .accessibilityHint("Show \(tab.label).")
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hoveredTab = isOver ? tab : (hoveredTab == tab ? nil : hoveredTab)
            }
        }
    }
}

// MARK: - Quiet Multi-Account Scope Switch (All (2) | Personal | LSC)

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
    @State private var hoveredId: String? = nil
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options) { opt in
                segment(opt)
            }
        }
        .padding(2.5)
        .backgroundPreferenceValue(ScopeSegmentAnchorKey.self) { anchor in
            GeometryReader { proxy in
                if let anchor {
                    let rect = proxy[anchor]
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(Color.primary.opacity(colorScheme == .dark ? 0.22 : 0.14))
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .strokeBorder(Color.primary.opacity(colorScheme == .dark ? 0.20 : 0.12), lineWidth: 0.5)
                        )
                        .frame(width: rect.width, height: rect.height)
                        .offset(x: rect.minX, y: rect.minY)
                        .animation(HudMotion.tabSwitch, value: selection)
                }
            }
            .allowsHitTesting(false)
        }
        .background(
            Color.primary.opacity(colorScheme == .dark ? 0.10 : 0.07),
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
    }

    private func segment(_ opt: AccountScopeOption) -> some View {
        let selected = (selection == opt.profileId)
        let hovered = (hoveredId == opt.id && !selected)
        return Button {
            guard selection != opt.profileId else { return }
            withAnimation(HudMotion.tabSwitch) {
                selection = opt.profileId
            }
        } label: {
            HStack(spacing: 5) {
                if let tone = opt.dotTone {
                    QuietStatusDot(
                        color: dotColor(tone),
                        size: 5.5,
                        outlined: opt.outlinedDot
                    )
                }
                Text(opt.label)
                    .font(.system(size: 11, weight: selected ? .semibold : .medium))
                    .foregroundStyle(
                        selected || hovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme)
                    )
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.horizontal, 7)
            .padding(.vertical, 3.5)
            .background {
                if hovered {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(Color.primary.opacity(colorScheme == .dark ? 0.07 : 0.05))
                }
            }
            .anchorPreference(key: ScopeSegmentAnchorKey.self, value: .bounds) { bounds in
                selected ? bounds : nil
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.98))
        .accessibilityLabel("Account scope: \(opt.label)")
        .accessibilityValue(selected ? "Selected" : "Not selected")
        .accessibilityHint("Show this account scope.")
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hoveredId = isOver ? opt.id : (hoveredId == opt.id ? nil : hoveredId)
            }
        }
    }

    private func dotColor(_ tone: SemanticTone) -> Color {
        switch tone {
        case .neutral: return HudInk.primary(colorScheme)
        case .muted: return HudInk.muted(colorScheme)
        case .active: return HudInk.accent(colorScheme)
        case .warning: return HudInk.warning(colorScheme)
        case .critical: return HudInk.critical(colorScheme)
        }
    }
}

// MARK: - Quiet Controls

struct BorderlessIconButton: View {
    let systemName: String
    var tint: Color? = nil
    var isDisabled: Bool = false
    let help: String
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
                    hovered && !isDisabled ? Color.primary.opacity(0.14) : Color.clear,
                    in: RoundedRectangle(cornerRadius: 6, style: .continuous)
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
    }

    private var foreground: Color {
        if isDisabled { return HudInk.muted(colorScheme).opacity(0.55) }
        if let tint { return hovered ? tint : tint.opacity(0.90) }
        return hovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme)
    }
}

struct QuietCapsuleButton: View {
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
                        .font(.system(size: 10, weight: .semibold))
                }
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
            }
            .foregroundStyle(labelColor)
            .padding(.horizontal, 10)
            .padding(.vertical, 4)
            // A continuous capsule with a stroke draws a tick at each end. A circular one does not.
            .background(
                bgColor,
                in: Capsule(style: .circular)
            )
            .overlay(
                Capsule(style: .circular)
                    .strokeBorder(borderColor, lineWidth: 0.85)
            )
            .contentShape(Capsule(style: .circular))
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.96))
        .disabled(isDisabled)
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hovered = isOver
            }
        }
        .help(help)
    }

    private var labelColor: Color {
        if isDisabled { return HudInk.muted(colorScheme).opacity(0.55) }
        return tint ?? HudInk.primary(colorScheme)
    }

    private var bgColor: Color {
        if let tint, !isDisabled {
            return tint.opacity(hovered ? 0.26 : 0.16)
        }
        return Color.primary.opacity(hovered && !isDisabled ? 0.22 : 0.13)
    }

    private var borderColor: Color {
        if let tint, !isDisabled {
            return tint.opacity(hovered ? 0.55 : 0.34)
        }
        return Color.primary.opacity(hovered && !isDisabled ? 0.36 : 0.26)
    }
}

struct FooterTextButton: View {
    let title: String
    var isActive: Bool = false
    let help: String
    let action: () -> Void

    @State private var hovered = false
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Button(action: action) {
            HStack(spacing: 4) {
                if isActive {
                    Circle()
                        .fill(HudInk.accent(colorScheme))
                        .frame(width: 5, height: 5)
                }
                Text(title)
                    .font(.system(size: 11.5, weight: isActive ? .semibold : .medium))
                    .foregroundStyle(isActive || hovered ? HudInk.primary(colorScheme) : HudInk.secondary(colorScheme))
            }
            .padding(.horizontal, 6)
            .padding(.vertical, 3.5)
            .background(
                hovered ? Color.primary.opacity(0.12) : Color.clear,
                in: RoundedRectangle(cornerRadius: 6, style: .continuous)
            )
            .contentShape(Rectangle())
        }
        .buttonStyle(QuietPressButtonStyle(pressedScale: 0.96))
        .onHover { isOver in
            withAnimation(HudMotion.hover) {
                hovered = isOver
            }
        }
        .help(help)
    }
}

struct HairlineDivider: View {
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        Rectangle()
            .fill(HudInk.divider(colorScheme))
            .frame(height: 0.75)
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

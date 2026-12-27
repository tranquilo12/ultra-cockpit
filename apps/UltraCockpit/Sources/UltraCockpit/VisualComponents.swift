import AppKit
import SwiftUI
import UltraCockpitCore

// MARK: - Ink and Surface Tokens
// The site supplies the typefaces, paper, ink and pine. The system draws native
// controls and tabular digits. Register fonts only for this process.
enum PanelType {
    private static let registered: Void = {
        for file in ["newsreader-roman", "InstrumentSans-Variable"] {
            if let url = Bundle.module.url(forResource: file, withExtension: "ttf", subdirectory: "Fonts") {
                CTFontManagerRegisterFontsForURL(url as CFURL, .process, nil)
            }
        }
    }()

    static func heading(_ size: CGFloat) -> Font {
        _ = registered
        return .custom("Newsreader16pt-Regular", fixedSize: size).weight(.medium)
    }

    static func label(_ size: CGFloat) -> Font {
        _ = registered
        return .custom("InstrumentSans-Regular", fixedSize: size)
    }
}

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
    static let selection = Animation.timingCurve(0.22, 0.68, 0.18, 1, duration: 0.16)
    static let hover: Animation = .easeOut(duration: 0.12)
    static let press: Animation = .easeOut(duration: 0.08)
    static let bar: Animation = .snappy(duration: 0.24, extraBounce: 0.0)
}

/// Only the incoming content moves. No old account values remain in the view tree.
private struct PanelReveal<Selection: Equatable>: ViewModifier {
    let selection: Selection
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func body(content: Content) -> some View {
        content.phaseAnimator([false, true], trigger: selection) { view, start in
            view
                .transaction { $0.animation = nil }
                .opacity(start && !reduceMotion ? 0.45 : 1)
                .offset(y: start && !reduceMotion ? 4 : 0)
        } animation: { start in
            start || reduceMotion ? nil : HudMotion.selection
        }
    }
}

extension View {
    func panelReveal<Selection: Equatable>(on selection: Selection) -> some View {
        modifier(PanelReveal(selection: selection))
    }
}

struct QuietPressButtonStyle: ButtonStyle {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    var pressedScale: CGFloat = 0.975

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed && !reduceMotion ? pressedScale : 1.0)
            .opacity(configuration.isPressed ? 0.84 : 1.0)
            .animation(HudMotion.press, value: configuration.isPressed)
    }
}

/// The one translucent surface of the panel: system material under a paper tint, and a 1 pt rim.
/// The tint keeps the ink readable on any desktop. Reduce Transparency makes it solid paper.
struct HudSurface: ViewModifier {
    static let radius: CGFloat = 19
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: Self.radius, style: .continuous)
        content
            .transaction { if reduceMotion { $0.disablesAnimations = true } }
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

import SwiftUI
import UltraCockpitCore

/// The title-row controls of the Control Centre, on native glass.
/// One capsule checks the selected account. A second capsule changes the panel itself.
struct PanelToolbar: View {
    let store: CockpitStore
    let onCollapse: () -> Void
    private var connected: Bool { store.daemonConnected && (store.snapshot?.daemonConnected ?? false) }
    private var offersStart: Bool { !connected && store.snapshot != nil }
    private var checkScope: String { store.displayedAccount?.profile.alias ?? "all accounts" }

    var body: some View {
        // The container spacing is less than the gap, so the capsules never merge.
        GlassEffectContainer(spacing: 4) {
            HStack(spacing: 8) {
                if offersStart {
                    Button("Start Daemon") { store.startDaemon() }
                        .buttonStyle(CCButtonStyle(role: .focal))
                } else {
                    check
                }
                HStack(spacing: 0) {
                    PinPanelButton(store: store)
                    Divider().frame(height: 14)
                    collapse
                }
                .modifier(PanelToolbarGlass())
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Panel")
            }
        }
        .fixedSize()
        // The status text wraps before these controls lose width.
        .layoutPriority(1)
    }

    private var check: some View {
        Button { store.syncTelemetry(colabOnly: true) } label: {
            Label("Check Colab", systemImage: "arrow.clockwise")
        }
        .buttonStyle(PanelToolbarButtonStyle())
        .modifier(PanelToolbarGlass())
        .disabled(store.isBusyAction || !connected)
        .keyboardShortcut("r", modifiers: .command)
        .help("Check Colab for \(checkScope) (⌘R)")
        .accessibilityLabel("Check Colab, \(checkScope)")
    }

    /// `AppDelegate` owns Escape, because an open sheet must receive it first.
    private var collapse: some View {
        Button(action: onCollapse) {
            Label("Collapse", systemImage: "arrow.down.right.and.arrow.up.left")
        }
        .buttonStyle(PanelToolbarButtonStyle())
        .help("Return to the compact panel (Esc)")
        .accessibilityLabel("Collapse Control Centre")
    }
}

struct PinPanelButton: View {
    let store: CockpitStore
    @Environment(\.colorScheme) private var scheme

    var body: some View {
        Button { store.isPinned.toggle() } label: {
            Image(systemName: store.isPinned ? "pin.fill" : "pin")
        }
        .buttonStyle(PanelToolbarButtonStyle(
            ink: store.isPinned ? HudInk.accent(scheme) : nil, iconOnly: true))
        .keyboardShortcut("p", modifiers: [.command, .shift])
        .help((store.isPinned ? "Return the panel to the menu bar" : "Keep the panel on the desktop") + " (⇧⌘P)")
        .accessibilityLabel("Pin panel")
        .accessibilityValue(store.isPinned ? "On" : "Off")
        .accessibilityAddTraits(.isToggle)
    }
}

/// The system adapts this glass to Reduce Transparency. Increased contrast adds an ink rim,
/// as on the panel surface.
struct PanelToolbarGlass: ViewModifier {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.colorSchemeContrast) private var contrast

    func body(content: Content) -> some View {
        content
            .glassEffect(.regular, in: .capsule)
            .background(HudInk.primary(scheme).opacity(0.035), in: Capsule())
            .overlay {
                Capsule()
                    .strokeBorder(contrast == .increased ? HudInk.primary(scheme) : HudInk.divider(scheme),
                                  lineWidth: contrast == .increased ? 1 : 0.5)
                    .allowsHitTesting(false)
            }
    }
}

/// Ink, hit area, hover and focus shape. The glass belongs to the group, not to this style.
struct PanelToolbarButtonStyle: ButtonStyle {
    var ink: Color? = nil
    var iconOnly = false

    func makeBody(configuration: Configuration) -> some View {
        Face(ink: ink, iconOnly: iconOnly, configuration: configuration)
    }

    private struct Face: View {
        let ink: Color?
        let iconOnly: Bool
        let configuration: Configuration
        @Environment(\.colorScheme) private var scheme
        @Environment(\.isEnabled) private var isEnabled
        @State private var hovered = false

        private var wash: Double {
            guard isEnabled else { return 0 }
            return configuration.isPressed ? 0.18 : (hovered ? 0.09 : 0)
        }

        var body: some View {
            configuration.label
                .font(CC.strong)
                .foregroundStyle(isEnabled ? (ink ?? HudInk.primary(scheme)) : HudInk.muted(scheme))
                .lineLimit(1)
                .padding(.horizontal, iconOnly ? 0 : 11)
                .frame(width: iconOnly ? 32 : nil, height: 28)
                .background {
                    Capsule().fill(HudInk.primary(scheme).opacity(wash)).padding(2)
                }
                .contentShape(Capsule())
                .contentShape(.focusEffect, Capsule())
                .onHover { hovered = $0 }
                .animation(HudMotion.hover, value: hovered)
        }
    }
}

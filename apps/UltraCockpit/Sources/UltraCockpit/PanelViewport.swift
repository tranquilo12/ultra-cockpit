import AppKit
import SwiftUI

/// Give SwiftUI the destination size once. Core Animation moves the edge of the
/// panel while the same host keeps its controls, keyboard focus and account.
@MainActor
final class PanelViewport: NSView {
    let host: NSHostingView<CockpitPanel>
    private var aperture: CALayer?
    private var firstFrame = NSRect.zero
    private var pendingReveal = false
    private(set) var destination: NSRect?
    private var closing: CAAnimationGroup?
    var isClosing: Bool { closing != nil }
    private static let opening = "panel.open"
    private static let dismissal = "panel.close"
    private static let reveal = "panel.reveal"
    private static let initialOpacity: CGFloat = 0.25

    init(root: CockpitPanel) {
        host = NSHostingView(rootView: root)
        super.init(frame: .zero)
        wantsLayer = true
        autoresizesSubviews = false
        host.sizingOptions = []
        host.wantsLayer = true
        addSubview(host)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError() }

    /// Keep the point below the status item stationary without changing the layer anchor.
    private func iconTransform(_ button: NSRect?, in panel: NSPanel, scale: CGFloat) -> CATransform3D {
        let gutter = PanelLayout.gutter
        let localX = (button?.midX ?? panel.frame.midX) - panel.frame.minX
        let x = min(max(gutter, localX), bounds.width - gutter)
        let anchor = layer?.anchorPoint ?? .zero
        var transform = CATransform3DMakeScale(scale, scale, 1)
        transform.m41 = (x - bounds.width * anchor.x) * (1 - scale)
        transform.m42 = (bounds.height * (1 - anchor.y) - gutter) * (1 - scale)
        return transform
    }

    func open(from button: NSRect?, in panel: NSPanel) {
        let current = isClosing ? layer?.presentation() : nil
        let start = current?.transform ?? iconTransform(button, in: panel, scale: 0.84)
        let opacity = current?.opacity ?? 0
        cancelIconMotion()
        guard let layer, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return }
        let opening = iconMotion(from: start, to: CATransform3DIdentity, opacity: opacity, opening: true)
        layer.add(opening, forKey: Self.opening)
    }

    func dismiss(to button: NSRect?, in panel: NSPanel, then finish: @escaping () -> Void) {
        guard let layer, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else { return finish() }
        let current = layer.presentation() ?? layer
        let end = iconTransform(button, in: panel, scale: 0.91)
        let fade = iconMotion(from: current.transform, to: end, opacity: current.opacity, opening: false)
        fade.fillMode = .forwards
        fade.isRemovedOnCompletion = false
        cancelIconMotion()
        closing = fade
        CATransaction.begin()
        CATransaction.setCompletionBlock { [weak self, weak fade] in
            MainActor.assumeIsolated {
                guard let self, let fade, self.closing === fade else { return }
                self.cancelIconMotion()
                finish()
            }
        }
        layer.add(fade, forKey: Self.dismissal)
        CATransaction.commit()
    }

    private func iconMotion(from: CATransform3D, to: CATransform3D, opacity: Float, opening: Bool) -> CAAnimationGroup {
        let scale = CABasicAnimation(keyPath: "transform")
        scale.fromValue = NSValue(caTransform3D: from)
        scale.toValue = NSValue(caTransform3D: to)
        scale.duration = opening ? 0.21 : 0.13
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = opacity
        fade.toValue = opening ? 1 : 0
        fade.duration = 0.13
        let group = CAAnimationGroup()
        group.animations = [scale, fade]
        group.duration = scale.duration
        group.timingFunction = opening
            ? CAMediaTimingFunction(controlPoints: 0.22, 0.68, 0.18, 1)
            : CAMediaTimingFunction(name: .easeIn)
        return group
    }

    private var visibleFrameInPanel: NSRect? {
        guard let aperture else { return nil }
        return aperture.presentation()?.frame ?? firstFrame
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        // The final size can put a control outside the moving edge.
        if isClosing { return nil }
        if let visibleFrameInPanel, !visibleFrameInPanel.contains(convert(point, from: superview)) {
            return nil
        }
        return super.hitTest(point)
    }

    private func cancelIconMotion() {
        closing = nil
        layer?.removeAnimation(forKey: Self.opening)
        layer?.removeAnimation(forKey: Self.dismissal)
    }

    func cancelMotion() {
        cancelIconMotion()
        clearReveal()
    }

    private func clearReveal() {
        if aperture != nil { host.alphaValue = 1 }
        pendingReveal = false
        destination = nil
        aperture = nil
        layer?.mask = nil
        layer?.backgroundColor = nil
        host.layer?.removeAnimation(forKey: Self.reveal)
    }

    func place(in panel: NSPanel, at target: NSRect, animated: Bool) {
        let previous = panel.frame
        if !animated && previous == target && destination == nil && host.frame == bounds { return }
        // A reversal starts at the visible edge, even if the previous animation still runs.
        let start = visibleFrameInPanel?
            .offsetBy(dx: previous.minX, dy: previous.minY)
            .insetBy(dx: -PanelLayout.gutter, dy: -PanelLayout.gutter) ?? previous
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        cancelMotion()
        guard animated, panel.isVisible, start != target, let layer,
              !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion else {
            fit(panel, to: target)
            return
        }

        let canvas = previous.union(target)
        if previous != canvas { panel.setFrame(canvas, display: false) }
        func local(_ frame: NSRect) -> NSRect {
            frame.offsetBy(dx: -canvas.minX, dy: -canvas.minY)
        }
        let inset = PanelLayout.gutter
        let from = local(start).insetBy(dx: inset, dy: inset)
        host.frame = local(target)
        destination = target
        let clip = CALayer()
        clip.backgroundColor = NSColor.black.cgColor
        clip.cornerCurve = .continuous
        clip.cornerRadius = HudSurface.radius
        clip.frame = from
        layer.mask = clip
        firstFrame = from
        aperture = clip
        let dark = effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        layer.backgroundColor = NSColor(HudInk.paper(dark ? .dark : .light)).cgColor

        host.alphaValue = Self.initialOpacity
        pendingReveal = true
        needsDisplay = true
    }

    override func viewWillDraw() {
        super.viewWillDraw()
        // The new SwiftUI hierarchy can take longer to lay out than the first half
        // of the transition. Start the reveal only once that hierarchy is ready.
        guard pendingReveal, let clip = aperture, let panel = window as? NSPanel,
              let target = destination else { return }
        pendingReveal = false
        DispatchQueue.main.async { [weak self, weak clip, weak panel] in
            guard let self, let clip, let panel, self.aperture === clip else { return }
            self.reveal(clip, in: panel, at: target)
        }
    }

    private func reveal(_ clip: CALayer, in panel: NSPanel, at target: NSRect) {
        let from = firstFrame
        let to = host.frame.insetBy(dx: PanelLayout.gutter, dy: PanelLayout.gutter)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        host.alphaValue = 1
        clip.frame = to
        CATransaction.setCompletionBlock { [weak self, weak panel, weak clip] in
            MainActor.assumeIsolated {
                guard let self, let panel, let clip, self.aperture === clip else { return }
                self.clearReveal()
                self.fit(panel, to: target)
            }
        }
        func animate(_ key: String, from value: Any, to end: Any) -> CABasicAnimation {
            let animation = CABasicAnimation(keyPath: key)
            animation.fromValue = value
            animation.toValue = end
            animation.duration = 0.18
            animation.timingFunction = CAMediaTimingFunction(controlPoints: 0.22, 0.68, 0.18, 1)
            return animation
        }
        clip.add(animate("bounds.size", from: from.size, to: to.size), forKey: "size")
        clip.add(animate("position", from: CGPoint(x: from.midX, y: from.midY), to: clip.position), forKey: "position")
        host.layer?.add(animate("opacity", from: Self.initialOpacity, to: 1), forKey: Self.reveal)
    }

    private func fit(_ panel: NSPanel, to target: NSRect) {
        if panel.frame != target { panel.setFrame(target, display: false) }
        host.frame = bounds
    }
}

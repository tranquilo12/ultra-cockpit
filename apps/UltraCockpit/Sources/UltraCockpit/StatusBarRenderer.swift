import AppKit
import UltraCockpitCore

/// Zero-SwiftUI AppKit renderer for the `NSStatusBarButton`.
/// Draws a cached Retina vector 4-point Gemini star image + `NSAttributedString`
/// directly on `NSStatusBarButton` without allocating an `NSHostingView`.
@MainActor
final class StatusBarRenderer {
    private struct StarCacheKey: Hashable {
        let tone: SemanticTone
        let outlined: Bool
    }

    private var lastPresentation: MenuBarPresentation?
    private var starCache: [StarCacheKey: NSImage] = [:]

    func apply(_ presentation: MenuBarPresentation, to button: NSStatusBarButton) {
        guard presentation != lastPresentation else { return }
        lastPresentation = presentation

        button.image = starImage(for: presentation.tone, outlined: presentation.outlinedDot)
        button.imagePosition = .imageLeading
        button.imageHugsTitle = true
        button.attributedTitle = makeAttributedTitle(for: presentation)
        button.setAccessibilityLabel("Ultra Cockpit")
        button.setAccessibilityValue(Self.spokenValue(presentation))
    }

    /// The colour of the star carries the severity, so VoiceOver gets it as a word.
    static func spokenValue(_ presentation: MenuBarPresentation) -> String {
        let status: String
        switch presentation.tone {
        case .neutral: status = "normal"
        case .muted: status = "not connected"
        case .active: status = "runtime active"
        case .warning: status = "warning"
        case .critical: status = "critical"
        }
        guard presentation.text != presentation.brandLabel else { return status }
        let text = presentation.text.hasPrefix("SET")
            ? "settlement cooldown" + presentation.text.dropFirst(3)
            : presentation.text
        return "\(text), \(status)"
    }

    private func makeAttributedTitle(for presentation: MenuBarPresentation) -> NSAttributedString {
        if presentation.outlinedDot || presentation.text == presentation.brandLabel {
            return NSAttributedString(
                string: presentation.brandLabel,
                attributes: [
                    .font: NSFont.monospacedSystemFont(ofSize: 11, weight: .medium),
                    .kern: 0.3,
                    .foregroundColor: NSColor.secondaryLabelColor,
                ]
            )
        }

        let metricWeight: NSFont.Weight
        switch presentation.tone {
        case .active, .warning, .critical:
            metricWeight = .semibold
        case .neutral, .muted:
            metricWeight = .medium
        }

        let result = NSMutableAttributedString(
            string: presentation.brandLabel,
            attributes: [
                .font: NSFont.monospacedSystemFont(ofSize: 10, weight: .semibold),
                .kern: 0.3,
                .foregroundColor: NSColor.secondaryLabelColor,
                .baselineOffset: 0.4,
            ]
        )
        result.append(
            NSAttributedString(
                string: " ",
                attributes: [
                    .font: NSFont.monospacedSystemFont(ofSize: 10, weight: .regular),
                ]
            )
        )
        result.append(
            NSAttributedString(
                string: presentation.text,
                attributes: [
                    .font: NSFont.monospacedSystemFont(ofSize: 11.5, weight: metricWeight),
                    .foregroundColor: NSColor.labelColor,
                ]
            )
        )
        return result
    }

    private func starImage(for tone: SemanticTone, outlined: Bool) -> NSImage {
        let key = StarCacheKey(tone: tone, outlined: outlined)
        if let cached = starCache[key] {
            return cached
        }

        let size = NSSize(width: 11, height: 11)
        let img = NSImage(size: size, flipped: true) { bounds in
            let rect = outlined ? bounds.insetBy(dx: 0.65, dy: 0.65) : bounds.insetBy(dx: 0.25, dy: 0.25)
            let cx = rect.midX
            let cy = rect.midY
            let center = NSPoint(x: cx, y: cy)
            let top = NSPoint(x: cx, y: rect.minY)
            let right = NSPoint(x: rect.maxX, y: cy)
            let bottom = NSPoint(x: cx, y: rect.maxY)
            let left = NSPoint(x: rect.minX, y: cy)

            func addQuad(_ path: NSBezierPath, from p0: NSPoint, to p1: NSPoint, control c: NSPoint) {
                let cp1 = NSPoint(
                    x: p0.x + (2.0 / 3.0) * (c.x - p0.x),
                    y: p0.y + (2.0 / 3.0) * (c.y - p0.y)
                )
                let cp2 = NSPoint(
                    x: p1.x + (2.0 / 3.0) * (c.x - p1.x),
                    y: p1.y + (2.0 / 3.0) * (c.y - p1.y)
                )
                path.curve(to: p1, controlPoint1: cp1, controlPoint2: cp2)
            }

            let path = NSBezierPath()
            path.move(to: top)
            addQuad(path, from: top, to: right, control: center)
            addQuad(path, from: right, to: bottom, control: center)
            addQuad(path, from: bottom, to: left, control: center)
            addQuad(path, from: left, to: top, control: center)
            path.close()

            let color: NSColor
            switch tone {
            case .neutral:
                color = NSColor.black
            case .muted:
                color = NSColor.black.withAlphaComponent(0.55)
            case .active:
                color = NSColor(srgbRed: 0.30, green: 0.56, blue: 1.0, alpha: 1.0)
            case .warning:
                color = NSColor.systemOrange
            case .critical:
                color = NSColor.systemRed
            }

            if outlined {
                color.setStroke()
                path.lineWidth = 1.0
                path.lineJoinStyle = .round
                path.stroke()
            } else {
                color.setFill()
                path.fill()
            }
            return true
        }

        img.isTemplate = (tone == .neutral || tone == .muted)
        starCache[key] = img
        return img
    }
}

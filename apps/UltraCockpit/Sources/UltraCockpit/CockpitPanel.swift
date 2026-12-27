import AppKit
import SwiftUI
import UltraCockpitCore

/// Choose once on entry. A new daemon message must never move the operator to another task.
extension ControlCentreTab {
    @MainActor
    static func entry(for store: CockpitStore) -> Self {
        guard let snapshot = store.snapshot else { return .accounts }
        if store.persistentStopAlert != nil ||
            !SafetyEngine.openLeaseIds(snapshot, gceLeases: store.gceStatus?.gce_leases ?? []).isEmpty {
            return .runtimes
        }
        if snapshot.reconciliationPending ||
            snapshot.settlements.contains(where: \.holdsCharge) {
            return .budgets
        }
        if !store.daemonConnected || store.activeTab == .gates || store.enabledAccounts.isEmpty {
            return .accounts
        }
        return store.activeTab == .services ? .launch : .budgets
    }
}

/// Only the content changes. The same AppKit panel and hosting view own both layouts.
struct CockpitPanel: View {
    let store: CockpitStore
    var initialTab: ControlCentreTab?
    let onExpand: () -> Void
    let onCollapse: () -> Void

    var body: some View {
        ZStack {
            if let initialTab {
                ControlCentreView(store: store, initialTab: initialTab, onCollapse: onCollapse)
            } else {
                PopoverView(store: store, onOpenControlCentre: onExpand)
            }
        }
        .hudSurface()
        .padding(PanelLayout.gutter)
    }
}

enum PanelLayout {
    static let gutter: CGFloat = 16
    static let compactWidth: CGFloat = 376 + 2 * gutter
    // Keep the footer under the pointer when the selected tab or account changes.
    static func compactSize(limit: CGFloat) -> CGSize {
        CGSize(width: compactWidth, height: min(632, limit))
    }

    static let expandedSize = CGSize(width: 944 + 2 * gutter, height: 650 + 2 * gutter)

    /// The clear gutter sits above the visible surface. Anchor the glass to the menu bar.
    static func anchored(_ size: CGSize, button: NSRect?, visible: NSRect) -> NSRect {
        let width = min(size.width, visible.width)
        let x = (button?.midX ?? (visible.maxX - width / 2)) - width / 2
        let left = min(max(visible.minX, x.rounded()), visible.maxX - width)
        let top = min(visible.maxY, button?.minY ?? visible.maxY) + gutter - 6
        let height = min(size.height, max(0, top - visible.minY))
        return NSRect(x: left, y: top - height, width: width, height: height)
    }
}

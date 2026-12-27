import AppKit
import SwiftUI
import XCTest
@testable import UltraCockpit
@testable import UltraCockpitCore

@MainActor
final class PanelTests: XCTestCase {
    func testStopConfirmationKeepsCancelThroughDaemonReplacement() async throws {
        let fixtures = MatrixFixtures()
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let panel = NSPanel(contentRect: NSRect(x: -30000, y: -30000, width: 640, height: 400),
                            styleMask: [.titled], backing: .buffered, defer: false)
        panel.isReleasedWhenClosed = false
        defer {
            if let sheet = panel.attachedSheet { panel.endSheet(sheet) }
            panel.close()
            store.stop()
            daemon.remove()
        }
        let lease = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        try daemon.snapshot(fixtures.snapshot(sequence: 42, leases: [lease]))
        try daemon.writeStatusPage(snapshotSeq: 42, capturedWallS: fixtures.now, instanceId: 100)
        daemon.reply("GetGceStatus", payload: #"{"GceStatus":{"gce_leases":[],"pending_gce_approvals":[],"open_count":0}}"#)
        try daemon.start()
        store.isPanelVisible = true
        store.start()
        try await waitFor { store.gceStatus != nil && store.snapshot != nil }
        let frozen = try XCTUnwrap(SafetyEngine.freezeStopAll(try XCTUnwrap(store.snapshot)))
        let sheet = StopAllSheet(store: store, frozen: .constant(frozen))
        let host = NSHostingView(rootView: sheet)
        panel.contentView = host
        panel.orderFrontRegardless()
        try await waitFor { host.fittingSize.height > 120 }
        XCTAssertTrue(store.canConfirmStopAll)
        try daemon.writeStatusPage(snapshotSeq: 1, capturedWallS: fixtures.now, instanceId: 101)
        daemon.stop()
        try await waitFor { store.snapshot == nil }
        host.layoutSubtreeIfNeeded()
        XCTAssertFalse(store.canConfirmStopAll)
        XCTAssertGreaterThan(host.fittingSize.height, 120, "The dialog must still show the list and Cancel.")
        store.stopAllConfirmed(expectedLeaseIds: frozen.leaseIds, reason: "stale dialog")
        XCTAssertFalse(store.isStoppingAction)
        XCTAssertTrue(daemon.received("StopAllConfirmed").isEmpty)
    }

    func testPinnedExpansionFitsTheDisplayAtEitherEdge() {
        let screen = NSRect(x: -1280, y: 40, width: 1280, height: 640)
        for x in [-1390.0, -408.0] {
            let frame = NSRect(x: x, y: 0, width: 976, height: 682)
            let adjusted = AppDelegate.pinnedPanelFrame(frame, contentHeight: 682, visible: screen)
            XCTAssertTrue(screen.contains(adjusted), "\(adjusted) outside \(screen)")
        }
    }
}

extension PanelTests {
    func testAnchorUsesTheStatusDisplayAndRespectsShortScreens() {
        let screen = NSRect(x: -1024, y: 48, width: 1024, height: 600)
        for x in [-1024.0, -524.0, -24.0] {
            let button = NSRect(x: x, y: screen.maxY, width: 24, height: 22)
            for width in [PanelLayout.compactWidth, PanelLayout.expandedSize.width] {
                let frame = PanelLayout.anchored(CGSize(width: width, height: 682), button: button, visible: screen)
                XCTAssertEqual(frame.maxY - PanelLayout.gutter, button.minY - 6)
                XCTAssertGreaterThanOrEqual(frame.minY, screen.minY)
                XCTAssertGreaterThanOrEqual(frame.minX, screen.minX)
                XCTAssertLessThanOrEqual(frame.maxX, screen.maxX)
                XCTAssertEqual(frame.width, width)
            }
        }
        let small = NSRect(x: 0, y: 0, width: 800, height: 720)
        XCTAssertEqual(PanelLayout.anchored(PanelLayout.expandedSize, button: nil, visible: small).width, 800)
    }

    func testEntryFollowsTheTaskAndPutsStopsFirst() async throws {
        let fixtures = MatrixFixtures()
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        defer { store.stop(); daemon.remove() }
        store.isPanelVisible = true
        XCTAssertEqual(ControlCentreTab.entry(for: store), .accounts)
        try daemon.snapshot(fixtures.snapshot(sequence: 1))
        try daemon.start()
        store.start()
        try await waitFor { store.snapshot?.snapshotSeq == 1 }
        store.activeTab = .services
        XCTAssertEqual(ControlCentreTab.entry(for: store), .launch)
        store.activeTab = .gates
        XCTAssertEqual(ControlCentreTab.entry(for: store), .accounts)
        try daemon.push(fixtures.snapshot(sequence: 2, reconciliation: true))
        try await waitFor { store.snapshot?.snapshotSeq == 2 }
        XCTAssertEqual(ControlCentreTab.entry(for: store), .budgets)
        store.selectedAccountId = "lsc"
        let lease = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        try daemon.push(fixtures.snapshot(sequence: 3, reconciliation: true, leases: [lease]))
        try await waitFor { store.snapshot?.snapshotSeq == 3 }
        XCTAssertEqual(ControlCentreTab.entry(for: store), .runtimes)
        XCTAssertEqual(store.selectedAccountId, "lsc")
    }

    func testOnePanelSurvivesExpansionPinEscapeSheetAndReopen() async throws {
        let app = NSApplication.shared
        let policy = app.activationPolicy()
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        try daemon.snapshot(MatrixFixtures().snapshot())
        try daemon.start()
        store.start()
        delegate.openHUD()
        let panel = try XCTUnwrap(delegate.hudPanel)
        let host = try XCTUnwrap(panel.contentView)
        let number = panel.windowNumber
        try await waitFor { store.snapshot != nil }
        store.selectedAccountId = "lsc"
        store.activeTab = .gates
        store.isPinned = true
        try await Task.sleep(for: .milliseconds(310))
        let screen = try XCTUnwrap(panel.screen).visibleFrame
        let compact = panel.frame
        XCTAssertEqual(compact.width, PanelLayout.compactWidth)
        let start = ContinuousClock.now
        delegate.openControlCentre()
        try await waitFor {
            panel.frame.width == min(screen.width, PanelLayout.expandedSize.width)
                && (host as? PanelViewport)?.destination == nil
        }
        print("Expanded the panel in \(start.duration(to: .now)).")
        XCTAssertTrue(delegate.isExpanded)
        XCTAssertTrue(panel.isVisible)
        XCTAssertTrue(delegate.hudPanel === panel)
        XCTAssertTrue(panel.contentView === host)
        XCTAssertEqual(panel.windowNumber, number)
        XCTAssertEqual(app.activationPolicy(), policy)
        XCTAssertEqual(panel.frame.width, min(screen.width, PanelLayout.expandedSize.width))
        XCTAssertTrue(screen.contains(panel.frame))
        XCTAssertEqual(store.selectedAccountId, "lsc")

        let sheet = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 240, height: 100),
                            styleMask: [.titled], backing: .buffered, defer: false)
        sheet.isReleasedWhenClosed = false
        panel.beginSheet(sheet, completionHandler: nil)
        try await waitFor { panel.attachedSheet === sheet }
        delegate.handleEscape()
        delegate.closeHUD()
        XCTAssertTrue(delegate.isExpanded)
        XCTAssertTrue(store.isPanelVisible)
        panel.endSheet(sheet)
        try await waitFor { panel.attachedSheet == nil }

        let collapse = ContinuousClock.now
        delegate.handleEscape()
        try await waitFor { panel.frame.width == compact.width }
        print("Collapsed the panel in \(collapse.duration(to: .now)).")
        XCTAssertFalse(delegate.isExpanded)
        XCTAssertTrue(store.isPinned)
        XCTAssertTrue(store.isPanelVisible)
        XCTAssertEqual(panel.frame.width, compact.width)
        XCTAssertEqual(panel.frame.minX, compact.minX, accuracy: 1)
        XCTAssertEqual(store.selectedAccountId, "lsc")
        XCTAssertEqual(store.activeTab, .gates)
        delegate.handleEscape()
        XCTAssertFalse(store.isPanelVisible)
        XCTAssertFalse(panel.isVisible)
        delegate.openControlCentre()
        XCTAssertTrue(delegate.isExpanded)
        XCTAssertTrue(panel.isVisible)
        XCTAssertTrue(panel.contentView === host)
        delegate.closeHUD()
        delegate.restoreControlCentreFocusIfOpen()
        XCTAssertFalse(panel.isVisible)
        XCTAssertFalse(store.isPanelVisible)
    }

    func testAccountPickerAndKeyboardTabsUseTheSameLaunchTarget() async throws {
        _ = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        try daemon.snapshot(MatrixFixtures().snapshot())
        try daemon.start()
        store.selectedAccountId = "per"
        store.activeTab = .services
        store.start()
        delegate.openHUD()
        store.isPinned = true
        try await waitFor { store.snapshot != nil }
        delegate.openControlCentre()
        let panel = try XCTUnwrap(delegate.hudPanel)
        let host = try XCTUnwrap(panel.contentView)
        func picker(_ view: NSView) -> NSSegmentedControl? {
            if let control = view as? NSSegmentedControl, control.segmentCount == 3,
               control.label(forSegment: 2) == "LSC" { return control }
            for child in view.subviews {
                if let found = picker(child) { return found }
            }
            return nil
        }
        func selectAccount(_ segment: Int) throws {
            let control = try XCTUnwrap(picker(host))
            control.selectedSegment = segment
            XCTAssertTrue(control.sendAction(control.action, to: control.target))
        }
        func selectTab(_ number: String) throws {
            let event = try XCTUnwrap(NSEvent.keyEvent(
                with: .keyDown, location: .zero, modifierFlags: .command,
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: panel.windowNumber,
                context: nil, characters: number, charactersIgnoringModifiers: number,
                isARepeat: false, keyCode: 0))
            XCTAssertTrue(panel.performKeyEquivalent(with: event))
        }
        func text() -> String { LaunchScopeTests.collectRenderedTexts(in: host).joined(separator: "\n") }
        try await waitFor { text().contains("Personal (per)") && text().contains("742.300") }
        try selectAccount(2)
        try await waitFor { store.selectedAccountId == "lsc" && text().contains("318.600") }
        XCTAssertFalse(text().contains("742.300"))
        XCTAssertTrue(text().contains("Active agy CLI: Personal"))
        try selectTab("1")
        try await waitFor { !text().contains("LSC (lsc)") }
        try selectTab("4")
        try await waitFor { text().contains(MatrixFixtures.perSubject) }
        try selectTab("2")
        try await waitFor { text().contains("LSC (lsc)") && text().contains("318.600") }
        XCTAssertFalse(text().contains("742.300"))
        try selectAccount(0)
        try await waitFor { store.selectedAccountId == nil && text().contains("Choose one target account") }
        XCTAssertFalse(text().contains("318.600") || text().contains("742.300"))
        XCTAssertTrue(panel.contentView === host)
        XCTAssertTrue(daemon.received("ApproveRuntime").isEmpty)
    }

    func testColabButtonsReplaceDetailsAndResetOnAccountChange() async throws {
        _ = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        try daemon.snapshot(MatrixFixtures().snapshot())
        try daemon.start()
        store.selectedAccountId = "per"
        store.activeTab = .overview
        store.start()
        delegate.openHUD()
        store.isPinned = true
        let panel = try XCTUnwrap(delegate.hudPanel)
        let root = try XCTUnwrap(panel.contentView)
        func text() -> String { LaunchScopeTests.collectRenderedTexts(in: root).joined(separator: " ") }
        try await waitFor { text().contains("742.300") && text().contains("Colab Pro+") }
        try await Task.sleep(for: .milliseconds(275))
        let frame = panel.frame
        // The native text field gives us the position of the balance above the four tabs.
        // Deliver events to this window only. No system pointer or accessibility access is needed.
        func press(_ detail: ColabDetail) throws {
            var balance: CGRect?
            _ = LaunchScopeTests.collectRenderedTexts(in: root) { value, frame in
                if value == "742.300" { balance = frame }
            }
            let metric = panel.convertFromScreen(try XCTUnwrap(balance))
            let index = try XCTUnwrap(ColabDetail.allCases.firstIndex(of: detail))
            let width = (panel.frame.width - 2 * metric.minX) / CGFloat(ColabDetail.allCases.count)
            let point = NSPoint(x: metric.minX + width * (CGFloat(index) + 0.5), y: metric.minY - 24)
            for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
                let event = try XCTUnwrap(NSEvent.mouseEvent(
                    with: type, location: point, modifierFlags: [],
                    timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: panel.windowNumber,
                    context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
                panel.sendEvent(event)
            }
        }
        try press(.runtimes)
        try await waitFor { text().contains("GPU H100") }
        try press(.budgets)
        try await waitFor { text().contains("460.000") && !text().contains("GPU H100") }
        try press(.history)
        try await waitFor { text().contains("Local time") && !text().contains("460.000") }
        store.selectedAccountId = "lsc"
        try await waitFor { text().contains("318.600") && text().contains("Colab Pro+") }
        let firstText = text()
        XCTAssertFalse(firstText.contains("742.300") || firstText.contains("Local time"), firstText)
        XCTAssertEqual(panel.frame, frame)
    }

    func testMenuIconOpensWithGrowthAndDismissalCancelsIt() async throws {
        _ = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        for expanded in [false, true, false] {
            delegate.openHUD(expanded: expanded)
            let panel = try XCTUnwrap(delegate.hudPanel)
            let layer = try XCTUnwrap(panel.contentView?.layer)
            let opening = layer.animation(forKey: "panel.open")
            if NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
                XCTAssertNil(opening)
            } else {
                let group = try XCTUnwrap(opening as? CAAnimationGroup)
                let growth = try XCTUnwrap(group.animations?.first as? CABasicAnimation)
                XCTAssertEqual(growth.keyPath, "transform")
                let start = try XCTUnwrap(growth.fromValue as? NSValue).caTransform3DValue
                XCTAssertLessThan(start.m11, 1)
                XCTAssertEqual(start.m22, start.m11)
                let top = layer.bounds.height * (1 - layer.anchorPoint.y) - PanelLayout.gutter
                XCTAssertEqual(start.m42 + top * start.m22, top, accuracy: 0.1)
                let viewport = try XCTUnwrap(panel.contentView as? PanelViewport)
                let button = NSRect(x: panel.frame.minX + 45, y: panel.frame.maxY, width: 30, height: 22)
                viewport.open(from: button, in: panel)
                let offset = try XCTUnwrap(layer.animation(forKey: "panel.open") as? CAAnimationGroup)
                let animation = try XCTUnwrap(offset.animations?.first as? CABasicAnimation)
                let transform = try XCTUnwrap(animation.fromValue as? NSValue).caTransform3DValue
                let x = 60 - layer.bounds.width * layer.anchorPoint.x
                XCTAssertEqual(transform.m41 + x * transform.m11, x, accuracy: 0.1)
                try await Task.sleep(for: .milliseconds(55))
                print("Panel opening · anchor \(layer.anchorPoint) · scale \(layer.presentation()?.transform.m11 ?? -1)")
                XCTAssertEqual(layer.transform.m11, 1)
            }
            delegate.closeHUD()
            XCTAssertNil(layer.animation(forKey: "panel.open"))
            XCTAssertFalse(panel.isVisible)
        }
    }

    func testMenuIconCanReverseDismissal() async throws {
        let app = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        func click() {
            XCTAssertTrue(app.sendAction(NSSelectorFromString("statusItemClicked:"), to: delegate, from: nil))
        }
        click()
        let panel = try XCTUnwrap(delegate.hudPanel)
        try await Task.sleep(for: .milliseconds(280))
        let layer = try XCTUnwrap(panel.contentView?.layer)
        XCTAssertEqual(layer.presentation()?.transform.m11 ?? layer.transform.m11, 1, accuracy: 0.001)
        click()
        if !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            XCTAssertTrue(panel.isVisible)
            XCTAssertNotNil(panel.contentView?.layer?.animation(forKey: "panel.close"))
        }
        click()
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertTrue(panel.isVisible)
        XCTAssertTrue(store.isPanelVisible)
        XCTAssertNil(panel.contentView?.layer?.animation(forKey: "panel.close"))
        click()
        try await waitFor { !panel.isVisible && !store.isPanelVisible }
    }

    /// Core Animation can change the visible area without a new SwiftUI layout at each width.
    func testModesUseOnlyEndpointWidthsAndKeepTheTabScroller() async throws {
        _ = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        try daemon.snapshot(MatrixFixtures().snapshot())
        try daemon.start()
        store.activeTab = .overview
        store.selectedAccountId = "per"
        store.start()
        delegate.openHUD()
        store.isPinned = true
        let panel = try XCTUnwrap(delegate.hudPanel)
        let root = try XCTUnwrap(panel.contentView)
        let visible = try XCTUnwrap(panel.screen).visibleFrame
        let wide = min(PanelLayout.expandedSize.width, visible.width)
        try await waitFor { store.snapshot != nil }
        try await Task.sleep(for: .milliseconds(300))

        func scroll(in view: NSView) -> NSScrollView? {
            if let scroller = view as? NSScrollView { return scroller }
            return view.subviews.lazy.compactMap { scroll(in: $0) }.first
        }
        func observe(_ name: String, changesSize: Bool = false, _ action: () -> Void) async throws {
            let start = CACurrentMediaTime()
            var previous = start
            var largestGap = 0.0
            var widths = Set<CGFloat>()
            var edgeWidths = Set<Int>()
            action()
            let actionEnd = CACurrentMediaTime()
            repeat {
                try await Task.sleep(for: .milliseconds(4))
                let now = CACurrentMediaTime()
                largestGap = max(largestGap, now - previous)
                previous = now
                widths.insert(panel.frame.width)
                if let edge = root.layer?.mask?.presentation() {
                    edgeWidths.insert(Int(edge.frame.width.rounded()))
                }
            } while previous - actionEnd < 0.4 || ((root as? PanelViewport)?.destination != nil && previous - start < 2)
            print("Panel \(name) · synchronous action \(Int((actionEnd - start) * 1000)) ms")
            if changesSize, wide > PanelLayout.compactWidth, !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
                // A running animation is insufficient. Layout used to consume almost
                // the whole expansion before the first draw of the wide controls.
                let midpoint = Int((PanelLayout.compactWidth + wide) / 2 - PanelLayout.gutter * 2)
                let lower = try XCTUnwrap(edgeWidths.min())
                let upper = try XCTUnwrap(edgeWidths.max())
                print("Panel \(name) · \(edgeWidths.count) mask widths from \(lower) to \(upper) pt")
                XCTAssertLessThan(lower, midpoint)
                XCTAssertGreaterThan(upper, midpoint)
            }
            XCTAssertNil((root as? PanelViewport)?.destination)
            print("Panel \(name) · \(widths.count) widths · longest main actor sample interval \(Int(largestGap * 1000)) ms")
            XCTAssertTrue(widths.isSubset(of: [PanelLayout.compactWidth, wide]), "\(name) resized through \(widths)")
        }

        let compact = panel.frame
        try await observe("expand", changesSize: true) { delegate.openControlCentre() }
        XCTAssertEqual(panel.frame.width, wide)
        let scroller = try XCTUnwrap(scroll(in: root))
        let shortcut = try XCTUnwrap(NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: .command,
            timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: panel.windowNumber,
            context: nil, characters: "4", charactersIgnoringModifiers: "4",
            isARepeat: false, keyCode: 0))
        try await observe("accounts") { XCTAssertTrue(panel.performKeyEquivalent(with: shortcut)) }
        XCTAssertTrue(scroll(in: root) === scroller)
        XCTAssertTrue(LaunchScopeTests.collectRenderedTexts(in: root).joined().contains(MatrixFixtures.perSubject))
        try await observe("collapse", changesSize: true) { delegate.collapseControlCentre() }
        XCTAssertEqual(panel.frame, compact)
        try await observe("services") { store.activeTab = .services }
        try await observe("checks") { store.activeTab = .gates }
        XCTAssertEqual(panel.frame, compact, "The tab buttons must stay under the pointer.")
        delegate.openControlCentre()
        try await Task.sleep(for: .milliseconds(65))
        delegate.collapseControlCentre()
        try await waitFor { (root as? PanelViewport)?.destination == nil }
        XCTAssertEqual(panel.frame, compact)
        XCTAssertFalse(delegate.isExpanded)
        XCTAssertEqual((root as? PanelViewport)?.host.alphaValue, 1)
        XCTAssertNil(root.layer?.mask)
    }

    func testImmediateReversalDoesNotLeaveAWideSummary() async throws {
        _ = NSApplication.shared
        let daemon = try StandInDaemon()
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        let delegate = AppDelegate(store: store)
        defer { delegate.closeHUD(); store.stop(); daemon.remove() }
        delegate.openHUD()
        let panel = try XCTUnwrap(delegate.hudPanel)
        store.isPinned = true
        try await Task.sleep(for: .milliseconds(250))
        delegate.openControlCentre()
        delegate.collapseControlCentre()
        try await Task.sleep(for: .milliseconds(600))
        XCTAssertFalse(delegate.isExpanded)
        XCTAssertEqual(panel.frame.width, PanelLayout.compactWidth)
    }

    private func waitFor(_ predicate: () -> Bool, line: UInt = #line) async throws {
        for _ in 0..<200 {
            if predicate() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("Panel state did not settle", line: line)
    }
}

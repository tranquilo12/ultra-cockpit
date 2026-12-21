import AppKit
import SwiftUI
import UltraCockpitCore

/// Transparent `NSHostingView` subclass that passes mouse clicks through any transparent
/// headroom below the active HUD content height so the panel never needs to reallocate
/// its WindowServer backing store during tab switches, account switches, or accordions.
final class PassthroughHostingView<Content: View>: NSHostingView<Content> {
    var activeContentHeight: CGFloat = 0

    override func hitTest(_ point: NSPoint) -> NSView? {
        // `point` is in the superview's coordinate system (unflipped NSThemeFrame).
        // Convert into `self`'s local bounds before measuring distance from the top edge.
        let localPoint = convert(point, from: superview)
        guard bounds.contains(localPoint) else { return nil }
        if activeContentHeight > 0 {
            let distFromTop = isFlipped ? localPoint.y : (bounds.height - localPoint.y)
            if distFromTop > activeContentHeight + 16 {
                return nil
            }
        }
        return super.hitTest(point)
    }
}

/// Floating, borderless, transparent HUD panel hosting high-contrast frosted macOS slabs.
final class GlassHUDPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    init() {
        super.init(
            contentRect: NSRect(x: 0, y: 0, width: 408, height: 740),
            styleMask: [.borderless, .nonactivatingPanel, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        level = .statusBar
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        isReleasedWhenClosed = false
        hidesOnDeactivate = false
        isMovableByWindowBackground = false
        animationBehavior = .none
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private var statusItem: NSStatusItem?
    private let statusBarRenderer = StatusBarRenderer()
    private var hudPanel: GlassHUDPanel?
    private var hudHostingView: PassthroughHostingView<PopoverView>?
    private var controlCentreWindow: NSWindow?
    /// Open and not minimised. A hidden application keeps it, so that unhide can restore.
    private var controlCentreIsShowing = false
    private let store = CockpitStore()

    private var globalClickMonitor: Any?
    private var localKeyMonitor: Any?
    private var lastCloseTime: CFAbsoluteTime = 0
    private var lastMeasuredContentSize: CGSize = .zero
    private let outerGutter: CGFloat = 16
    private let defaultCanvasHeight: CGFloat = 760

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        installMainMenu()

        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        self.statusItem = item

        if let button = item.button {
            button.target = self
            button.action = #selector(statusItemClicked(_:))
            button.sendAction(on: [.leftMouseUp, .rightMouseUp])
            button.toolTip = "Google AI Ultra — Live Usage & Safety Cockpit"
        }

        store.onMenuBarChanged = { [weak self] presentation in
            guard let self, let button = self.statusItem?.button else { return }
            self.statusBarRenderer.apply(presentation, to: button)
        }

        store.onPinnedChanged = { [weak self] pinned in
            self?.applyPinnedState(pinned)
        }

        store.onHumanAuthFinished = { [weak self] in
            self?.restoreControlCentreFocusIfOpen()
        }

        store.start()
        if let button = item.button {
            statusBarRenderer.apply(store.currentMenuBar, to: button)
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        removeEventMonitors()
        store.stop()
    }

    // MARK: - Lazy Floating Liquid Glass HUD

    private func ensureHudPanel() -> (GlassHUDPanel, PassthroughHostingView<PopoverView>) {
        if let panel = hudPanel, let host = hudHostingView {
            return (panel, host)
        }
        let panel = GlassHUDPanel()
        panel.delegate = self

        let rootView = PopoverView(
            store: store,
            onOpenControlCentre: { [weak self] in self?.openControlCentre() }
        ) { [weak self] newSize in
            self?.handleMeasuredContentSize(newSize)
        }
        let host = PassthroughHostingView(rootView: rootView)
        // Disable automatic window-sizing constraints so SwiftUI animations never fight AppKit frame layout.
        host.sizingOptions = []
        host.wantsLayer = true
        host.layer?.backgroundColor = NSColor.clear.cgColor
        panel.contentView = host

        self.hudPanel = panel
        self.hudHostingView = host
        return (panel, host)
    }

    @objc private func statusItemClicked(_ sender: Any?) {
        if let event = NSApp.currentEvent, event.type == .rightMouseUp {
            showQuickContextMenu()
            return
        }
        toggleHUD()
    }

    private func toggleHUD() {
        if let panel = hudPanel, panel.isVisible {
            closeHUD()
        } else {
            if CFAbsoluteTimeGetCurrent() - lastCloseTime < 0.14 {
                return
            }
            openHUD()
        }
    }

    private func openHUD() {
        // The screen of the status item sets the height limit before the first layout.
        updateHudHeightCap(screen: statusItem?.button?.window?.screen)
        // Hydrate observable HUD properties BEFORE layout on first or subsequent opens.
        store.isPopoverOpen = true
        let (panel, host) = ensureHudPanel()

        // Allocate the transparent backing canvas ONCE with full vertical headroom so switching
        // tabs, accounts, or expanding accordions triggers ZERO WindowServer frame reallocations.
        // Never overwrite `lastMeasuredContentSize` / `activeContentHeight` with `host.fittingSize`
        // (which returns `.zero` when `sizingOptions == []`); `.onGeometryChange` is the single source of truth.
        let minSize = NSSize(
            width: max(408, ceil(lastMeasuredContentSize.width)),
            height: max(200, ceil(lastMeasuredContentSize.height))
        )
        let targetFrame = anchoredCanvasFrame(minContentSize: minSize)
        panel.setFrame(targetFrame, display: false)
        host.layoutSubtreeIfNeeded()
        panel.alphaValue = 0.0
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        if let layer = host.layer {
            layer.removeAnimation(forKey: "ultraHudCloseSlide")
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            let slide = CABasicAnimation(keyPath: "transform")
            let dy: CGFloat = layer.isGeometryFlipped ? -6 : 6
            slide.fromValue = NSValue(caTransform3D: CATransform3DMakeTranslation(0, dy, 0))
            slide.toValue = NSValue(caTransform3D: CATransform3DIdentity)
            slide.duration = 0.20
            slide.timingFunction = CAMediaTimingFunction(controlPoints: 0.16, 1.0, 0.30, 1.0)
            layer.add(slide, forKey: "ultraHudOpenSlide")
            CATransaction.commit()
        }

        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.16, 1.0, 0.30, 1.0)
            panel.animator().alphaValue = 1.0
        }

        installEventMonitors()
    }

    private func closeHUD() {
        guard let panel = hudPanel, panel.isVisible else { return }
        lastCloseTime = CFAbsoluteTimeGetCurrent()
        removeEventMonitors()
        store.isPopoverOpen = false

        if let layer = hudHostingView?.layer {
            layer.removeAnimation(forKey: "ultraHudOpenSlide")
            let slide = CABasicAnimation(keyPath: "transform")
            let dy: CGFloat = layer.isGeometryFlipped ? -5 : 5
            slide.fromValue = NSValue(caTransform3D: CATransform3DIdentity)
            slide.toValue = NSValue(caTransform3D: CATransform3DMakeTranslation(0, dy, 0))
            slide.duration = 0.13
            slide.timingFunction = CAMediaTimingFunction(name: .easeIn)
            layer.add(slide, forKey: "ultraHudCloseSlide")
        }

        NSAnimationContext.runAnimationGroup({ ctx in
            ctx.duration = 0.13
            ctx.timingFunction = CAMediaTimingFunction(name: .easeIn)
            panel.animator().alphaValue = 0.0
        }, completionHandler: { [weak self] in
            Task { @MainActor in
                guard let self, let panel = self.hudPanel, !self.store.isPopoverOpen else { return }
                panel.orderOut(nil)
            }
        })
    }

    private func anchoredCanvasFrame(minContentSize: NSSize) -> NSRect {
        let buttonFrame = statusItem?.button?.window?.frame
        let screen = statusItem?.button?.window?.screen ?? NSScreen.main ?? NSScreen.screens.first
        let visible = screen?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let width = max(408, ceil(minContentSize.width))
        let bottomMargin = visible.minY - outerGutter + 8

        let x: CGFloat
        let topEdge: CGFloat
        if let bf = buttonFrame {
            let centeredX = bf.midX - width / 2
            let minX = visible.minX - outerGutter + 10
            let maxX = visible.maxX - width + outerGutter - 10
            x = min(maxX, max(minX, centeredX))
            topEdge = bf.minY - 6 + outerGutter
        } else {
            x = visible.maxX - width + outerGutter - 12
            topEdge = visible.maxY + outerGutter - 8
        }

        let maxAvailableH = max(240, floor(topEdge - bottomMargin))
        let desiredH = max(ceil(minContentSize.height), defaultCanvasHeight)
        let height = min(desiredH, maxAvailableH)
        let originY = max(bottomMargin, topEdge - height)
        return NSRect(x: round(x), y: round(originY), width: width, height: height)
    }

    private func visiblePanelFrame(for panel: NSPanel) -> NSRect {
        let contentH = lastMeasuredContentSize.height > 0
            ? min(panel.frame.height, ceil(lastMeasuredContentSize.height) + 16)
            : panel.frame.height
        return NSRect(
            x: panel.frame.origin.x,
            y: panel.frame.maxY - contentH,
            width: panel.frame.width,
            height: contentH
        )
    }

    private func handleMeasuredContentSize(_ newSize: CGSize) {
        lastMeasuredContentSize = newSize
        hudHostingView?.activeContentHeight = ceil(newSize.height)

        // Only ever expand the backing canvas if content genuinely exceeds the initial 760 pt headroom.
        guard let panel = hudPanel else { return }
        let neededW = max(408, ceil(newSize.width))
        let neededH = ceil(newSize.height)
        if neededW > panel.frame.width + 1 || neededH > panel.frame.height + 1 {
            let cur = panel.frame
            let nextH = max(cur.height, neededH + 40)
            let nextFrame: NSRect
            if store.isPinned {
                nextFrame = NSRect(
                    x: round(cur.origin.x),
                    y: round(cur.maxY - nextH),
                    width: neededW,
                    height: nextH
                )
            } else {
                nextFrame = anchoredCanvasFrame(minContentSize: NSSize(width: neededW, height: nextH))
            }
            panel.setFrame(nextFrame, display: false)
        }
        clampPinnedPanel()
    }

    private func updateHudHeightCap(screen: NSScreen?) {
        guard let visible = (screen ?? NSScreen.main)?.visibleFrame else { return }
        let cap = HudMetrics.maxHeight(visibleScreenHeight: visible.height)
        if store.hudMaxHeight != cap { store.hudMaxHeight = cap }
    }

    private func clampPinnedPanel() {
        guard store.isPinned, let panel = hudPanel,
              let visible = (panel.screen ?? NSScreen.main)?.visibleFrame else { return }
        let frame = Self.pinnedPanelFrame(
            panel.frame, contentHeight: ceil(lastMeasuredContentSize.height), visible: visible)
        if frame != panel.frame { panel.setFrame(frame, display: false) }
    }

    /// A pinned panel stays where the operator put it, but it is never taller than the visible
    /// screen. Only the content shows: the canvas below it is transparent.
    static func pinnedPanelFrame(_ frame: NSRect, contentHeight: CGFloat, visible: NSRect) -> NSRect {
        let height = min(frame.height, visible.height)
        let content = min(contentHeight, height)
        let top = max(min(frame.maxY, visible.maxY), visible.minY + content)
        return NSRect(x: frame.minX, y: top - height, width: frame.width, height: height)
    }

    func windowDidChangeScreen(_ notification: Notification) {
        guard let panel = hudPanel, notification.object as? NSWindow === panel else { return }
        updateHudHeightCap(screen: panel.screen)
        clampPinnedPanel()
    }

    private func applyPinnedState(_ pinned: Bool) {
        guard let panel = hudPanel else { return }
        defer { clampPinnedPanel() }
        panel.isMovableByWindowBackground = pinned
        panel.level = pinned ? .floating : .statusBar
        panel.collectionBehavior = pinned
            ? [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
            : [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]

        if !pinned && panel.isVisible {
            let target = anchoredCanvasFrame(minContentSize: lastMeasuredContentSize)
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.24
                ctx.timingFunction = CAMediaTimingFunction(controlPoints: 0.20, 0.90, 0.30, 1.0)
                panel.animator().setFrame(target, display: true)
            }
        }
    }

    // MARK: - Event Monitors

    private func installEventMonitors() {
        removeEventMonitors()

        globalClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] _ in
            Task { @MainActor in
                guard let self, let panel = self.hudPanel, panel.isVisible, !self.store.isPinned else { return }
                let loc = NSEvent.mouseLocation
                if self.visiblePanelFrame(for: panel).contains(loc) { return }
                if let btnFrame = self.statusItem?.button?.window?.frame, btnFrame.contains(loc) {
                    return
                }
                self.closeHUD()
            }
        }

        localKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            // Escape in a Control Centre sheet belongs to that sheet.
            if event.keyCode == 53, event.window === self?.hudPanel { // Escape
                Task { @MainActor in
                    guard let self, let panel = self.hudPanel, panel.isVisible else { return }
                    if self.store.isPinned {
                        self.store.isPinned = false
                    }
                    self.closeHUD()
                }
                return nil
            }
            return event
        }
    }

    private func removeEventMonitors() {
        if let m = globalClickMonitor {
            NSEvent.removeMonitor(m)
            globalClickMonitor = nil
        }
        if let m = localKeyMonitor {
            NSEvent.removeMonitor(m)
            localKeyMonitor = nil
        }
    }

    func windowDidResignKey(_ notification: Notification) {
        guard !store.isPinned, let panel = hudPanel, panel.isVisible,
              notification.object as? NSWindow === panel else { return }
        let loc = NSEvent.mouseLocation
        if let btnFrame = statusItem?.button?.window?.frame, btnFrame.contains(loc) {
            return
        }
        closeHUD()
    }

    // MARK: - Companion Control Centre

    private func ensureControlCentre() -> NSWindow {
        if let window = controlCentreWindow { return window }
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 1040, height: 720),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "Ultra Cockpit — Control Centre"
        window.isReleasedWhenClosed = false
        window.hidesOnDeactivate = false
        window.delegate = self
        // The hosting view owns the minimum size of its window: it replaces a limit that AppKit
        // code sets. So the content states the minimum, and it sets no other size.
        let host = NSHostingView(
            rootView: ControlCentreView(store: store).frame(minWidth: 880, minHeight: 620))
        host.sizingOptions = [.minSize]
        window.contentView = host
        window.center()
        window.setFrameAutosaveName("UltraCockpitControlCentre")
        controlCentreWindow = window
        return window
    }

    private func openControlCentre() {
        if hudPanel?.isVisible == true && !store.isPinned {
            closeHUD()
        }
        // A regular app has a Dock icon and a menu bar while this window is open.
        NSApp.setActivationPolicy(.regular)
        let window = ensureControlCentre()
        controlCentreIsShowing = true
        store.isControlCentreOpen = true
        if window.isMiniaturized {
            window.deminiaturize(nil)
        }
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        // AppKit can hide the new menu bar until an activation after the change of policy.
        DispatchQueue.main.async { NSApp.activate(ignoringOtherApps: true) }
    }

    /// Restore Control Centre focus after a Touch ID / password (`LAContext`) dialog dismisses,
    /// since macOS accessory apps can otherwise drop behind the previously active app.
    private func restoreControlCentreFocusIfOpen() {
        guard controlCentreIsShowing, let window = controlCentreWindow, !window.isMiniaturized else {
            return
        }
        NSApp.setActivationPolicy(.regular)
        NSApp.unhide(nil)
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
            guard let self, self.controlCentreIsShowing, let window = self.controlCentreWindow,
                  !window.isMiniaturized else { return }
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    func windowWillClose(_ notification: Notification) {
        guard notification.object as? NSWindow === controlCentreWindow else { return }
        controlCentreIsShowing = false
        store.isControlCentreOpen = false
        NSApp.setActivationPolicy(.accessory)
    }

    func windowDidMiniaturize(_ notification: Notification) {
        guard notification.object as? NSWindow === controlCentreWindow else { return }
        controlCentreIsShowing = false
        store.isControlCentreOpen = false
    }

    func windowDidDeminiaturize(_ notification: Notification) {
        guard notification.object as? NSWindow === controlCentreWindow else { return }
        controlCentreIsShowing = true
        store.isControlCentreOpen = true
    }

    /// A hidden application shows nothing, so the Control Centre clock stops.
    func applicationDidHide(_ notification: Notification) {
        store.isControlCentreOpen = false
    }

    func applicationDidUnhide(_ notification: Notification) {
        store.isControlCentreOpen = controlCentreIsShowing
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
    }

    /// A click on the Dock icon brings back the Control Centre.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if controlCentreWindow != nil {
            openControlCentre()
        }
        return false
    }

    // MARK: - Main Menu

    private func installMainMenu() {
        let main = NSMenu()

        func submenu(_ title: String) -> NSMenu {
            let item = NSMenuItem()
            let menu = NSMenu(title: title)
            item.submenu = menu
            main.addItem(item)
            return menu
        }

        let app = submenu("Ultra Cockpit")
        app.addItem(withTitle: "Quit Ultra Cockpit", action: #selector(menuQuit), keyEquivalent: "q")
            .target = self

        // These actions have no target: AppKit sends them to the focused text field.
        let edit = submenu("Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")

        let window = submenu("Window")
        window.addItem(withTitle: "Open Control Centre", action: #selector(menuOpenControlCentre), keyEquivalent: "o")
            .target = self
        window.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        window.addItem(withTitle: "Close", action: #selector(menuCloseKeyWindow), keyEquivalent: "w")
            .target = self

        NSApp.mainMenu = main
        NSApp.windowsMenu = window
    }

    @objc private func menuOpenControlCentre() { openControlCentre() }

    /// The borderless HUD has no close button, so `performClose` cannot close it.
    @objc private func menuCloseKeyWindow() {
        if let key = NSApp.keyWindow, key === hudPanel {
            closeHUD()
        } else {
            NSApp.keyWindow?.performClose(nil)
        }
    }

    // MARK: - Right-Click Context Menu

    private func showQuickContextMenu() {
        guard let item = statusItem else { return }
        let connected = store.isDaemonConnectedLive
        let menu = NSMenu()
        menu.addItem(withTitle: (hudPanel?.isVisible == true) ? "Hide Ultra Cockpit" : "Open Ultra Cockpit", action: #selector(menuToggleHUD), keyEquivalent: "")
        menu.addItem(withTitle: store.isPinned ? "Unpin HUD" : "Pin HUD on Desktop", action: #selector(menuTogglePin), keyEquivalent: "")
        menu.addItem(withTitle: "Open Control Centre", action: #selector(menuOpenControlCentre), keyEquivalent: "o")
        menu.addItem(.separator())

        let syncItem = NSMenuItem(title: "Sync Telemetry", action: #selector(menuSyncTelemetry), keyEquivalent: "")
        syncItem.isEnabled = connected && !store.isBusyAction
        menu.addItem(syncItem)

        let probesItem = NSMenuItem(title: "Run Local Probes", action: #selector(menuRunProbes), keyEquivalent: "")
        probesItem.isEnabled = connected && !store.isBusyAction
        menu.addItem(probesItem)

        let docItem = NSMenuItem(title: "Run Host Doctor", action: #selector(menuRunDoctor), keyEquivalent: "")
        docItem.isEnabled = connected && !store.isBusyAction
        menu.addItem(docItem)

        menu.addItem(.separator())
        menu.addItem(withTitle: connected ? "Restart Daemon" : "Start Daemon", action: #selector(menuStartOrRestartDaemon), keyEquivalent: "")
        menu.addItem(withTitle: "Open Daemon Log", action: #selector(menuOpenDaemonLog), keyEquivalent: "")
        menu.addItem(.separator())
        menu.addItem(withTitle: "Quit Ultra Cockpit", action: #selector(menuQuit), keyEquivalent: "q")

        for mi in menu.items { mi.target = self }
        item.menu = menu
        item.button?.performClick(nil)
        item.menu = nil
    }

    @objc private func menuToggleHUD() { toggleHUD() }
    @objc private func menuTogglePin() {
        if hudPanel?.isVisible != true { openHUD() }
        store.isPinned.toggle()
    }
    @objc private func menuSyncTelemetry() { store.syncTelemetry() }
    @objc private func menuRunProbes() { store.runProbes() }
    @objc private func menuRunDoctor() { store.runDoctor() }
    @objc private func menuStartOrRestartDaemon() {
        if store.isDaemonConnectedLive {
            store.restartDaemon()
        } else {
            store.startDaemon()
        }
    }
    @objc private func menuOpenDaemonLog() { store.openDaemonLog() }
    @objc private func menuQuit() { NSApp.terminate(nil) }
}

@main
struct UltraCockpitApp {
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.run()
    }
}

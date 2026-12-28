import AppKit
import SwiftUI
import UltraCockpitCore

/// Floating, borderless, transparent HUD panel hosting high-contrast frosted macOS slabs.
final class GlassHUDPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    init() {
        super.init(
            contentRect: NSRect(x: 0, y: 0, width: PanelLayout.compactWidth, height: HudMetrics.maxHeight),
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
    private(set) var hudPanel: GlassHUDPanel?
    private var viewport: PanelViewport?
    private var hudHostingView: NSHostingView<CockpitPanel>? { viewport?.host }
    private let store: CockpitStore
    var isExpanded: Bool { hudHostingView?.rootView.initialTab != nil }
    private var compactAnchor: NSRect?
    private var statusButtonFrame: NSRect? {
        guard let button = statusItem?.button, let window = button.window else { return nil }
        return window.convertToScreen(button.convert(button.bounds, to: nil))
    }
    private var globalClickMonitor: Any?
    private var localKeyMonitor: Any?

    init(store: CockpitStore) {
        self.store = store
        super.init()
        store.onPinnedChanged = { [weak self] pinned in self?.applyPinnedState(pinned) }
        store.onHumanAuthFinished = { [weak self] in self?.restoreControlCentreFocusIfOpen() }
    }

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

        store.start()
        if !CommandLine.arguments.contains("--login") { openHUD() }
        if let button = item.button {
            statusBarRenderer.apply(store.currentMenuBar, to: button)
        }
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if hudPanel?.isVisible != true { openHUD() }
        return true
    }

    func applicationWillTerminate(_ notification: Notification) {
        removeEventMonitors()
        store.stop()
    }

    // MARK: - One menu bar panel

    private func ensureHudPanel() -> GlassHUDPanel {
        if let hudPanel { return hudPanel }
        let panel = GlassHUDPanel()
        panel.delegate = self
        let content = CockpitPanel(
            store: store, initialTab: nil,
            onExpand: { [weak self] in self?.openControlCentre() },
            onCollapse: { [weak self] in self?.collapseControlCentre() })
        let viewport = PanelViewport(root: content)
        panel.contentView = viewport
        hudPanel = panel
        self.viewport = viewport
        return panel
    }

    @objc private func statusItemClicked(_ sender: Any?) {
        if NSApp.currentEvent?.type == .rightMouseUp {
            showQuickContextMenu()
        } else {
            toggleHUD()
        }
    }

    private func toggleHUD() {
        guard !isPresentingDialog else { return }
        guard store.isPanelVisible, let viewport, let panel = hudPanel else { return openHUD() }
        if viewport.isClosing {
            viewport.open(from: statusButtonFrame, in: panel)
            panel.makeKeyAndOrderFront(nil)
        } else {
            viewport.dismiss(to: statusButtonFrame, in: panel) { [weak self] in self?.closeHUD() }
        }
    }

    /// Never dismiss a confirmation, account editor or system prompt from its parent.
    private var isPresentingDialog: Bool {
        store.isAuthenticating || hudPanel?.attachedSheet != nil
    }

    func openHUD(expanded: Bool = false) {
        let panel = ensureHudPanel()
        guard !isPresentingDialog else { return }
        setHeightLimit(for: statusItem?.button?.window?.screen)
        store.isPanelVisible = true
        showLayout(expanded: expanded, animated: false)
        hudHostingView?.layoutSubtreeIfNeeded()
        viewport?.open(from: statusButtonFrame, in: panel)
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        installEventMonitors()
    }

    func closeHUD() {
        guard store.isPanelVisible, !isPresentingDialog else { return }
        viewport?.cancelMotion()
        removeEventMonitors()
        store.isPanelVisible = false
        hudPanel?.orderOut(nil)
        hudHostingView?.rootView.initialTab = nil
        compactAnchor = nil
    }

    private func showLayout(expanded: Bool, animated: Bool) {
        // AppKit can lay out the host synchronously in setFrame. The expanded form
        // must never receive the narrow proposal, in either direction.
        if !expanded && isExpanded { hudHostingView?.rootView.initialTab = nil }
        resizePanel(animated: animated, expanded: expanded)
        if expanded { hudHostingView?.rootView.initialTab = ControlCentreTab.entry(for: store) }
    }

    func openControlCentre() {
        guard store.isPanelVisible else { return openHUD(expanded: true) }
        guard !isPresentingDialog, !isExpanded, viewport?.isClosing != true else { return }
        if store.isPinned { compactAnchor = viewport?.destination ?? hudPanel?.frame }
        showLayout(expanded: true, animated: true)
    }

    func collapseControlCentre() {
        guard isExpanded, !isPresentingDialog else { return }
        showLayout(expanded: false, animated: true)
    }

    private func setHeightLimit(for screen: NSScreen?) {
        guard let visible = (screen ?? NSScreen.main)?.visibleFrame else { return }
        let limit = HudMetrics.maxHeight(visibleScreenHeight: visible.height)
        if store.hudMaxHeight != limit { store.hudMaxHeight = limit }
    }

    private func resizePanel(animated: Bool, expanded: Bool? = nil) {
        guard let panel = hudPanel else { return }
        let wide = expanded ?? isExpanded
        let pinned = store.isPinned && panel.isVisible
        let screen = (pinned ? panel.screen : statusItem?.button?.window?.screen) ?? NSScreen.main
        guard let visible = screen?.visibleFrame else { return }
        let size = wide ? PanelLayout.expandedSize :
            PanelLayout.compactSize(limit: store.hudMaxHeight)
        let target: NSRect
        if pinned {
            let current = viewport?.destination ?? panel.frame
            let anchor = !wide ? compactAnchor ?? current : current
            let frame = NSRect(x: anchor.minX, y: anchor.maxY - size.height,
                               width: size.width, height: size.height)
            target = Self.pinnedPanelFrame(frame, contentHeight: size.height, visible: visible)
        } else {
            target = PanelLayout.anchored(size, button: statusButtonFrame, visible: visible)
        }
        viewport?.place(in: panel, at: target, animated: animated)
        if !wide { compactAnchor = nil }
    }

    static func pinnedPanelFrame(_ frame: NSRect, contentHeight: CGFloat, visible: NSRect) -> NSRect {
        let width = min(frame.width, visible.width)
        let height = min(frame.height, visible.height)
        let left = min(max(visible.minX, frame.minX), visible.maxX - width)
        let top = max(min(frame.maxY, visible.maxY), visible.minY + min(contentHeight, height))
        return NSRect(x: left, y: top - height, width: width, height: height)
    }

    func windowWillMove(_ notification: Notification) {
        // A manual drag of the expanded panel supersedes the old position.
        guard let panel = hudPanel, notification.object as? NSWindow === panel else { return }
        if let target = viewport?.destination {
            viewport?.place(in: panel, at: target, animated: false)
        }
        compactAnchor = nil
    }

    func windowDidChangeScreen(_ notification: Notification) {
        guard let panel = hudPanel, notification.object as? NSWindow === panel,
              store.isPanelVisible else { return }
        setHeightLimit(for: panel.screen)
        resizePanel(animated: false)
    }

    func applicationDidChangeScreenParameters(_ notification: Notification) {
        guard store.isPanelVisible else { return }
        setHeightLimit(for: hudPanel?.screen)
        resizePanel(animated: false)
    }

    private func applyPinnedState(_ pinned: Bool) {
        guard let panel = hudPanel else { return }
        compactAnchor = nil
        panel.isMovableByWindowBackground = pinned
        panel.level = pinned ? .floating : .statusBar
        panel.collectionBehavior = pinned
            ? [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
            : [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        if store.isPanelVisible { resizePanel(animated: false) }
    }

    // MARK: - Focus and keyboard

    private func installEventMonitors() {
        removeEventMonitors()
        globalClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) {
            [weak self] _ in
            guard let self, !self.store.isPinned, !self.isPresentingDialog else { return }
            let point = NSEvent.mouseLocation
            guard self.hudPanel?.frame.contains(point) != true,
                  self.statusButtonFrame?.contains(point) != true else { return }
            self.closeHUD()
        }
        localKeyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, event.window === self.hudPanel, !self.isPresentingDialog,
                  event.keyCode == 53 else { return event }
            self.handleEscape()
            return nil
        }
    }

    func handleEscape() {
        guard !isPresentingDialog else { return }
        if isExpanded {
            collapseControlCentre()
        } else {
            store.isPinned = false
            closeHUD()
        }
    }

    private func removeEventMonitors() {
        if let globalClickMonitor { NSEvent.removeMonitor(globalClickMonitor) }
        if let localKeyMonitor { NSEvent.removeMonitor(localKeyMonitor) }
        globalClickMonitor = nil
        localKeyMonitor = nil
    }

    func windowDidResignKey(_ notification: Notification) {
        guard let panel = hudPanel, notification.object as? NSWindow === panel,
              !store.isPinned, !isPresentingDialog else { return }
        // AppKit can report loss of focus before it attaches a sheet.
        Task { @MainActor [weak self] in
            guard let self, self.store.isPanelVisible, !self.store.isPinned,
                  self.hudPanel?.isKeyWindow == false, !self.isPresentingDialog,
                  self.statusButtonFrame?.contains(NSEvent.mouseLocation) != true else { return }
            self.closeHUD()
        }
    }

    func restoreControlCentreFocusIfOpen() {
        guard store.isPanelVisible, isExpanded, let panel = hudPanel, panel.isVisible,
              !NSApp.isHidden else { return }
        NSApp.activate(ignoringOtherApps: true)
        (panel.attachedSheet ?? panel).makeKeyAndOrderFront(nil)
    }

    func applicationDidHide(_ notification: Notification) {
        store.isPanelVisible = false
    }

    func applicationDidUnhide(_ notification: Notification) {
        store.isPanelVisible = hudPanel?.isVisible == true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        false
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
        let delegate = AppDelegate(store: CockpitStore())
        app.delegate = delegate
        app.run()
    }
}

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
    private var hudHostingView: NSHostingView<CockpitPanel>?
    private let store: CockpitStore
    private var compactAnchor: NSRect?
    private var compactHeight = HudMetrics.maxHeight
    private var resizeTask: Task<Void, Never>?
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
        if let button = item.button {
            statusBarRenderer.apply(store.currentMenuBar, to: button)
        }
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
            onCollapse: { [weak self] in self?.collapseControlCentre() },
            onMeasure: { [weak self] in self?.measureSummary($0) })
        let host = NSHostingView(rootView: content)
        host.sizingOptions = []
        host.wantsLayer = true
        panel.contentView = host
        hudPanel = panel
        hudHostingView = host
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
        if store.isPanelVisible {
            closeHUD()
        } else {
            openHUD()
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
        hudHostingView?.rootView.initialTab = expanded ? ControlCentreTab.entry(for: store) : nil
        resizePanel(animated: false)
        hudHostingView?.layoutSubtreeIfNeeded()
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        installEventMonitors()
    }

    func closeHUD() {
        guard store.isPanelVisible, !isPresentingDialog else { return }
        resizeTask?.cancel()
        removeEventMonitors()
        store.isPanelVisible = false
        hudPanel?.orderOut(nil)
        hudHostingView?.rootView.initialTab = nil
        compactAnchor = nil
    }

    var isExpanded: Bool { hudHostingView?.rootView.initialTab != nil }

    func openControlCentre() {
        guard store.isPanelVisible else { return openHUD(expanded: true) }
        guard !isPresentingDialog, !isExpanded else { return }
        if store.isPinned { compactAnchor = hudPanel?.frame }
        hudHostingView?.rootView.initialTab = ControlCentreTab.entry(for: store)
        resizePanel(animated: true)
    }

    func collapseControlCentre() {
        guard isExpanded, !isPresentingDialog else { return }
        hudHostingView?.rootView.initialTab = nil
        resizePanel(animated: true)
    }

    private func measureSummary(_ size: CGSize) {
        guard !isExpanded, size.height > 0 else { return }
        let height = ceil(size.height)
        guard compactHeight != height else { return }
        compactHeight = height
        if store.isPanelVisible { resizePanel(animated: false) }
    }

    private func setHeightLimit(for screen: NSScreen?) {
        guard let visible = (screen ?? NSScreen.main)?.visibleFrame else { return }
        let limit = HudMetrics.maxHeight(visibleScreenHeight: visible.height)
        if store.hudMaxHeight != limit { store.hudMaxHeight = limit }
    }

    private func resizePanel(animated: Bool) {
        // Coalesce a rapid expand/collapse before AppKit starts the first animation.
        resizeTask?.cancel()
        if animated && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion {
            resizeTask = Task { @MainActor [weak self] in
                guard !Task.isCancelled else { return }
                self?.applyFrame(animated: true)
            }
        } else {
            applyFrame(animated: false)
        }
    }

    private func applyFrame(animated: Bool) {
        guard let panel = hudPanel else { return }
        let pinned = store.isPinned && panel.isVisible
        let screen = (pinned ? panel.screen : statusItem?.button?.window?.screen) ?? NSScreen.main
        guard let visible = screen?.visibleFrame else { return }
        let size = isExpanded ? PanelLayout.expandedSize :
            CGSize(width: PanelLayout.compactWidth, height: min(compactHeight, store.hudMaxHeight))
        let target: NSRect
        if pinned {
            let anchor = !isExpanded ? compactAnchor ?? panel.frame : panel.frame
            let frame = NSRect(x: anchor.minX, y: anchor.maxY - size.height,
                               width: size.width, height: size.height)
            target = Self.pinnedPanelFrame(frame, contentHeight: size.height, visible: visible)
        } else {
            target = PanelLayout.anchored(size, button: statusItem?.button?.window?.frame, visible: visible)
        }
        if animated {
            NSAnimationContext.runAnimationGroup { context in
                context.duration = 0.20
                context.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
                panel.animator().setFrame(target, display: true)
            }
        } else if panel.frame != target {
            panel.setFrame(target, display: false)
        }
        if !isExpanded { compactAnchor = nil }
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
        if notification.object as? NSWindow === hudPanel { compactAnchor = nil }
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
        if store.isPanelVisible { resizePanel(animated: !pinned) }
    }

    // MARK: - Focus and keyboard

    private func installEventMonitors() {
        removeEventMonitors()
        globalClickMonitor = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) {
            [weak self] _ in
            guard let self, !self.store.isPinned, !self.isPresentingDialog else { return }
            let point = NSEvent.mouseLocation
            guard self.hudPanel?.frame.contains(point) != true,
                  self.statusItem?.button?.window?.frame.contains(point) != true else { return }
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
                  self.statusItem?.button?.window?.frame.contains(NSEvent.mouseLocation) != true else { return }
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

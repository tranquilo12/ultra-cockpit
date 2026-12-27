import AppKit
import SwiftUI
import XCTest

@testable import UltraCockpit
@testable import UltraCockpitCore

/// The Release 2.0 visual matrix: 15 states in light and dark, drawn from the real `PopoverView`
/// and `ControlCentreView`.
///
/// A plain `swift test` drives each state through the real store and draws nothing. To write the
/// 30 PNG files, set `ULTRA_RENDER_MATRIX_DIR`:
///
///     ULTRA_RENDER_MATRIX_DIR=/tmp/ultra-r2-visual-matrix \
///         swift test --package-path apps/UltraCockpit --filter VisualMatrixTests
@MainActor
final class VisualMatrixTests: XCTestCase {
    func testPanelFontsLoadForThisProcess() {
        _ = PanelType.heading(17)
        _ = PanelType.label(12)
        XCTAssertEqual(NSFont(name: "Newsreader16pt-Regular", size: 17)?.familyName, "Newsreader 16pt")
        XCTAssertEqual(NSFont(name: "InstrumentSans-Regular", size: 12)?.familyName, "Instrument Sans")
    }

    private enum Surface {
        case hud
        case colab(ColabDetail)
        case controlCentre(
            ControlCentreTab, sleep: SleepPolicy = .stopOnSleep, account: String? = nil)
    }

    private struct Scene {
        let name: String
        let surface: Surface
        let store: CockpitStore
        let daemon: StandInDaemon

        @MainActor
        func close() {
            store.stop()
            daemon.remove()
        }
    }

    private let fixtures = MatrixFixtures()
    /// The daemon of journey F had no G2 and G3 evidence, so its refusals use the 5,400 s tail.
    private static let beforeSupervisedGates: [String: GateStatus] = ["G2": .pending, "G3": .pending]

    func testReleaseTwoVisualMatrix() async throws {
        let directory = ProcessInfo.processInfo.environment["ULTRA_RENDER_MATRIX_DIR"]
            .flatMap { $0.isEmpty ? nil : URL(fileURLWithPath: $0, isDirectory: true) }
        if let directory {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        }
        let builders: [() async throws -> Scene] = [
            hudIdle, hudActiveRisk, hudDisconnected, runtimesAndStop, launchRefusal,
            calibration, budgetsAndSettlements, accountsAndGates, narrowDisconnected, newLaunch,
            narrowLaunch,
            { try await self.scene("12-summary", .colab(.summary), self.fixtures.snapshot()) },
            { try await self.scene("13-runtimes", .colab(.runtimes), self.fixtures.snapshot()) },
            { try await self.scene("14-budgets", .colab(.budgets), self.fixtures.snapshot()) },
            { try await self.scene("15-history", .colab(.history), self.fixtures.snapshot()) },
        ]
        for build in builders {
            let scene = try await build()
            defer { scene.close() }
            guard let directory else { continue }
            for dark in [false, true] {
                let file = "\(scene.name)-\(dark ? "dark" : "light").png"
                try await draw(scene, dark: dark, to: directory.appendingPathComponent(file))
            }
        }
    }

    // MARK: - States

    private func hudIdle() async throws -> Scene {
        try await scene("01-hud-idle", .hud, fixtures.snapshot())
    }

    private func hudActiveRisk() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let stopping = fixtures.lease(
            MatrixFixtures.tpuLease, state: .stopRequested, profile: "lsc",
            owner: "TPSExperiments", hardware: MatrixFixtures.tpu, rate: 3_554, reserved: 4_503,
            label: "tpu sweep", stopAgo: 75, runtime: "uc-2c90ab41d7f3")
        let snapshot = fixtures.snapshot(
            accounts: fixtures.accounts(.blind, leases: 1), leases: [active, stopping],
            timelines: [
                fixtures.timeline(
                    MatrixFixtures.tpuLease,
                    reached: [(.stopRequested, 75), (.stopRecorded, 75)], attempts: 3,
                    unobserved: true, manual: true)
            ],
            alert: "Stop not confirmed for \(MatrixFixtures.tpuLease) after 3 attempts. "
                + "Check it in Google Colab.")
        let scene = try await scene("02-hud-active-risk", .hud, snapshot)
        XCTAssertNotNil(scene.store.persistentStopAlert)
        let retry = RuntimeStopStatus(stopping, store: scene.store)
        XCTAssertEqual(retry.buttonTitle, "Retry Stop")
        XCTAssertEqual(retry.warning, "Stop not confirmed · 3 attempts")
        XCTAssertEqual(RuntimeStopStatus(active, store: scene.store).buttonTitle, "Stop")
        // No account has a current reading, so the count is unknown and not zero.
        XCTAssertEqual(scene.store.hudHeader.headlineMeta, "0/2 accts · assignments unknown")
        return scene
    }

    private func hudDisconnected() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let snapshot = fixtures.snapshot(accounts: fixtures.accounts(leases: 1), leases: [active])
        let scene = try await scene(
            "03-hud-disconnected", .hud, snapshot, statusPage: true)
        scene.daemon.stop()
        try await wait("the store sees the closed socket") { !scene.store.daemonConnected }
        XCTAssertNotNil(scene.store.shmFallback)
        XCTAssertFalse(scene.store.lastShmAgeLabel.isEmpty)
        // A cached quota must not carry the "Live" tag.
        try await wait("the quota tag follows the connection") {
            scene.store.agyScopeTag == "Last known"
        }
        return scene
    }

    private func runtimesAndStop() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let stopping = fixtures.lease(
            MatrixFixtures.tpuLease, state: .stopRequested, profile: "lsc",
            owner: "TPSExperiments", hardware: MatrixFixtures.tpu, rate: 3_554, reserved: 4_503,
            label: "tpu sweep", stopAgo: 190, runtime: "uc-2c90ab41d7f3")
        let cooling = fixtures.lease(
            MatrixFixtures.coolingLease, state: .settling, profile: "lsc",
            owner: "interior-architect", reserved: 1_975, label: "render batch", stopAgo: 470,
            releaseAgo: 460, runtime: "uc-91d04b6a2e58")
        let snapshot = fixtures.snapshot(
            accounts: fixtures.accounts(leases: 1), leases: [active, stopping, cooling],
            timelines: [
                fixtures.timeline(
                    MatrixFixtures.tpuLease,
                    reached: [(.stopRequested, 190), (.stopRecorded, 190)], attempts: 3,
                    unobserved: true, manual: true),
                fixtures.timeline(
                    MatrixFixtures.coolingLease,
                    reached: [
                        (.stopRequested, 470), (.stopRecorded, 470), (.providerAccepted, 462),
                        (.removalConfirmed, 460),
                    ], cooldown: 740),
                fixtures.timeline(
                    MatrixFixtures.resolvedLease,
                    reached: [
                        (.stopRequested, 8_600), (.stopRecorded, 8_600), (.providerAccepted, 8_598),
                        (.removalConfirmed, 8_596), (.postCooldownObserved, 7_200),
                        (.settlementResolved, 7_200),
                    ], cooldown: 0),
            ],
            alert: "Stop not confirmed for \(MatrixFixtures.tpuLease) after 3 attempts. "
                + "Check it in Google Colab.")
        let session = "sess-5c1f0e9a7b3d4e21"
        let scene = try await scene(
            "04-cc-runtimes-stop", .controlCentre(.runtimes), snapshot,
            replies: [
                "ConnectRuntime":
                    "{\"ConnectionReady\":{\"loopback_url\":\"http://127.0.0.1:52814/s/\(session)\","
                    + "\"local_session_id\":\"\(session)\"}}"
            ])
        await scene.store.connectRuntime(leaseId: MatrixFixtures.activeLease)
        XCTAssertNotNil(scene.store.activeConnectionsByLeaseId[MatrixFixtures.activeLease])
        scene.store.statusBanner = nil
        return scene
    }

    private func launchRefusal() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let approval = fixtures.approval(
            "appr-9d41c6b0e2f84a17", kind: .runtime, owner: "ultra-cockpit", ttl: 3_600,
            ceiling: 7_443)
        let snapshot = fixtures.snapshot(
            accounts: fixtures.accounts(leases: 1), leases: [active], approvals: [approval],
            gates: fixtures.gates(Self.beforeSupervisedGates))
        let scene = try await scene(
            "05-cc-launch-refusal", .controlCentre(.launch, sleep: .keepRunning), snapshot,
            replies: [
                "RequestRuntime": "{\"RuntimeRejected\":{\"decision\":"
                    + Refusals.launch.replacingOccurrences(of: "\n", with: "") + "}}"
            ])
        await scene.store.requestRuntime(
            RuntimeLeaseRequest(
                profile_id: "per", owner_id: "ultra-cockpit", hardware_key: MatrixFixtures.l4,
                workload: .interactiveCompute, sleep_policy: .keepRunning, ttl_s: 3_600,
                tail_s: nil, job_label: "interactive", approval_id: approval.approval_id,
                replacing_lease_id: nil))
        let admission = try XCTUnwrap(scene.store.lastAdmission)
        XCTAssertNil(admission.leaseId)
        let balance = try XCTUnwrap(scene.store.selectedAccount?.scopedMonitor?.check?.reading?.balanceMcu)
        XCTAssertEqual(admission.decision.projected_post_admission_mcu, balance - active.reserved_mcu - admission.decision.proposed_reserved_mcu)
        scene.store.statusBanner = nil
        return scene
    }

    private func calibration() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let approval = fixtures.approval(
            "appr-c1-4f8a2d61b9e07c35", kind: .calibration, owner: "ultra-cockpit", ttl: 1_200,
            ceiling: 33_000, profile: "lsc")
        let scene = try await scene(
            "06-cc-calibration-c1", .controlCentre(.launch, account: "lsc"),
            fixtures.snapshot(
                accounts: fixtures.accounts(leases: 1), leases: [active], approvals: [approval],
                gates: fixtures.gates(Self.beforeSupervisedGates)))
        let decision = try JSONDecoder().decode(
            RuntimeAdmissionDecision.self, from: Data(Refusals.calibration.utf8))
        let lscBalance = try XCTUnwrap(scene.store.selectedAccount?.scopedMonitor?.check?.reading?.balanceMcu)
        XCTAssertEqual(decision.projected_post_admission_mcu, lscBalance - decision.proposed_reserved_mcu)
        scene.store.showAdmissionForRendering(
            AdmissionOutcome(
                isCalibration: true, approvalId: approval.approval_id, profileId: "lsc",
                leaseId: nil, decision: decision))
        return scene
    }

    private func budgetsAndSettlements() async throws -> Scene {
        let snapshot = fixtures.snapshot(
            reconciliation: true, settlements: fixtures.settlements)
        XCTAssertEqual(snapshot.ownerMonthlyUsage.count, 13)
        return try await scene("07-cc-budgets-settlements", .controlCentre(.budgets), snapshot)
    }

    private func accountsAndGates() async throws -> Scene {
        let snapshot = fixtures.snapshot(
            accounts: fixtures.accounts(.duplicate),
            gates: fixtures.gates(["G2": .pending, "G3": .pending, "G7": .stale, "G8": .fail]))
        return try await scene("08-cc-accounts-gates", .controlCentre(.accounts), snapshot)
    }

    private func narrowDisconnected() async throws -> Scene {
        let scene = try await scene("09-cc-offline-small", .controlCentre(.runtimes),
                                    fixtures.snapshot(), statusPage: true)
        scene.daemon.stop()
        try await wait("the panel goes offline") { !scene.store.daemonConnected }
        return scene
    }

    private func newLaunch() async throws -> Scene {
        try await scene("10-cc-new-runtime", .controlCentre(.launch), fixtures.snapshot())
    }

    private func narrowLaunch() async throws -> Scene {
        try await scene("11-cc-launch-small", .controlCentre(.launch), fixtures.snapshot())
    }

    // MARK: - Store

    private func scene(
        _ name: String, _ surface: Surface, _ snapshot: CockpitSnapshot,
        replies: [String: String] = [:], statusPage: Bool = false
    ) async throws -> Scene {
        let daemon = try StandInDaemon()
        try daemon.snapshot(snapshot)
        daemon.reply("GetGceStatus", payload: #"{"GceStatus":{"gce_leases":[],"pending_gce_approvals":[],"open_count":0}}"#)
        for (request, payload) in replies { daemon.reply(request, payload: payload) }
        if statusPage {
            try daemon.writeStatusPage(
                snapshotSeq: snapshot.snapshotSeq, capturedWallS: snapshot.capturedWallS - 4)
        }
        try daemon.start()
        // Explicit paths: the defaults name the installed daemon.
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        store.selectedAccountId = nil
        if case .colab = surface { store.selectedAccountId = "per" }
        if case .controlCentre(.launch, _, let account) = surface {
            store.selectedAccountId = account ?? "per"
        }
        store.activeTab = .overview
        store.isPanelVisible = true
        store.start()
        try await wait("\(name) receives its snapshot") { store.snapshot != nil }
        return Scene(name: name, surface: surface, store: store, daemon: daemon)
    }

    private func wait(_ what: String, until condition: () -> Bool) async throws {
        for _ in 0..<500 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(10))
        }
        XCTFail("Timed out: \(what)")
    }

    // MARK: - Drawing

    private func draw(_ scene: Scene, dark: Bool, to url: URL) async throws {
        _ = NSApplication.shared
        switch scene.surface {
        case .hud:
            try await drawHUD(scene, dark: dark, to: url)
        case .colab(let detail):
            try await drawHUD(scene, dark: dark, to: url, detail: detail)
        case .controlCentre(let tab, let sleep, _):
            let view = ControlCentreView(
                store: scene.store, initialTab: tab, initialSleepPolicy: sleep)
                .hudSurface()
                .padding(PanelLayout.gutter)
                .background(Color(white: dark ? 0.06 : 0.80))
            // Keep the actual viewport. Enlarging a test window to the document height hides clipping.
            let size = scene.name.hasSuffix("-small") ? CGSize(width: 732, height: 558) : PanelLayout.expandedSize
            try await host(view, size: size, dark: dark) { window, host in
                try await self.settle()
                guard let scroll = Self.scrollView(in: host), let document = scroll.documentView
                else { return XCTFail("\(scene.name) has no scroll view") }
                XCTAssertEqual(host.bounds.size, size)
                XCTAssertLessThanOrEqual(document.frame.width, scroll.contentView.bounds.width + 1, scene.name)
                XCTAssertGreaterThan(scroll.contentView.bounds.height, 200)
                if tab == .launch && scene.store.lastAdmission?.isCalibration != true {
                    // The first selectable figure below the approval button must start inside
                    // the viewport. SwiftUI draws the button itself without an NSButton.
                    var balance: CGRect?
                    let texts = LaunchScopeTests.collectRenderedTexts(in: document) { value, frame in
                        if value == "742.300" { balance = frame }
                    }.joined(separator: "\n")
                    if scene.store.lastAdmission != nil {
                        XCTAssertTrue(texts.contains("LaneOccupied"))
                        XCTAssertTrue(texts.contains("appr-9d41c6b0e2f84a17"))
                        XCTAssertTrue(texts.contains("Retry"))
                    } else {
                        let frame = try XCTUnwrap(balance)
                        let viewport = window.convertToScreen(scroll.contentView.convert(scroll.contentView.bounds, to: nil))
                        XCTAssertTrue(viewport.intersects(frame), "\(scene.name): \(frame) outside \(viewport)")
                    }
                }
                try self.write(host, to: url, dark: dark)
            }
        }
    }

    /// The HUD body scrolls below its pinned header. `ImageRenderer` cannot draw a scroll view,
    /// so the HUD uses the same hosting view as the app and the Control Centre pictures.
    private func drawHUD(_ scene: Scene, dark: Bool, to url: URL, detail: ColabDetail = .summary) async throws {
        let view = PopoverView(store: scene.store, selection: (scene.store.selectedAccountId, detail))
            .hudSurface()
            .padding(PanelLayout.gutter)
            .background(Color(white: dark ? 0.06 : 0.80))
        let size = PanelLayout.compactSize(limit: scene.store.hudMaxHeight)
        try await host(view, size: size, dark: dark) { _, host in
            try await self.settle()
            XCTAssertLessThanOrEqual(host.bounds.height, HudMetrics.maxHeight)
            let scroll = try XCTUnwrap(Self.scrollView(in: host))
            let document = try XCTUnwrap(scroll.documentView)
            XCTAssertLessThanOrEqual(document.frame.width, scroll.contentView.bounds.width + 1, scene.name)
            if case .colab = scene.surface {
                let text = LaunchScopeTests.collectRenderedTexts(in: document).joined(separator: " ")
                let labels: [ColabDetail: String] = [
                    .summary: "Colab Pro+", .runtimes: "GPU H100",
                    .budgets: "460.000", .history: "Local time"
                ]
                for (page, label) in labels {
                    XCTAssertEqual(text.contains(label), page == detail, "\(scene.name) \(label): \(text)")
                }
                XCTAssertFalse(text.contains("318.600"), "Second profile in selected account")
                XCTAssertTrue(text.contains("742.300"))
            }
            try self.write(host, to: url, dark: dark)
        }
    }

    private func host<V: View>(
        _ view: V, size: CGSize, dark: Bool,
        _ body: (NSWindow, NSHostingView<V>) async throws -> Void
    ) async throws {
        let host = NSHostingView(rootView: view)
        host.sizingOptions = []
        // Far outside every screen, so that no window appears.
        let window = NSWindow(
            contentRect: NSRect(origin: NSPoint(x: -30_000, y: -30_000), size: size),
            styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.contentView = host
        window.orderFrontRegardless()
        defer { window.close() }
        try await body(window, host)
    }

    private func settle() async throws {
        try await Task.sleep(for: .milliseconds(350))
    }

    private static func scrollView(in view: NSView) -> NSScrollView? {
        if let scroll = view as? NSScrollView { return scroll }
        for child in view.subviews {
            if let found = scrollView(in: child) { return found }
        }
        return nil
    }

    private func write(_ view: NSView, to url: URL, dark: Bool) throws {
        view.layoutSubtreeIfNeeded()
        let size = view.bounds.size
        let representation = try XCTUnwrap(
            NSBitmapImageRep(
                bitmapDataPlanes: nil, pixelsWide: Int(size.width * 2),
                pixelsHigh: Int(size.height * 2), bitsPerSample: 8, samplesPerPixel: 4,
                hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0,
                bitsPerPixel: 0))
        representation.size = size
        view.cacheDisplay(in: view.bounds, to: representation)
        try write(representation, to: url, dark: dark)
    }

    private func write(_ representation: NSBitmapImageRep, to url: URL, dark: Bool) throws {
        // A wrong appearance would give a light picture with a dark name.
        let corner = try XCTUnwrap(representation.colorAt(x: 2, y: 2))
        XCTAssertEqual(corner.brightnessComponent < 0.5, dark, url.lastPathComponent)
        let interior = try XCTUnwrap(representation.colorAt(x: 70, y: 70))
        XCTAssertGreaterThan(interior.alphaComponent, 0.95, url.lastPathComponent)
        let png = try XCTUnwrap(representation.representation(using: .png, properties: [:]))
        try png.write(to: url)
    }
}

/// Synthetic refusals based on journey F in `r2_journeys.rs`. The amounts use the fixture profiles.
private enum Refusals {
    /// A second production launch while one GPU lease is open.
    static let launch = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":7443,
        "combined_rate_mcu_h":5954,"remaining_rate_capacity_mcu_h":12046,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":731086,
        "projected_worst_case_after_overrun_mcu":728507,"reasons":[{"LaneOccupied":
        {"lane":"Gpu","existing_lease_id":"lease-7f3a91c2e4b1"}}]}
        """
    /// A C1 start on the second account while the first one holds the GPU.
    static let calibration = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":33000,
        "combined_rate_mcu_h":20977,"remaining_rate_capacity_mcu_h":0,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":285600,
        "projected_worst_case_after_overrun_mcu":300013,"reasons":[{"RuntimesPresent":
        {"listed":1,"assignments":0}},{"LaneOccupied":{"lane":"Gpu",
        "existing_lease_id":"lease-7f3a91c2e4b1"}},{"CombinedRateExceeded":
        {"combined_mcu_h":20977,"cap_mcu_h":18000}}]}
        """
}

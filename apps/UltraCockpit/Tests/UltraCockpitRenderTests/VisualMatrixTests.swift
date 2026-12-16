import AppKit
import SwiftUI
import XCTest

@testable import UltraCockpit
@testable import UltraCockpitCore

/// The Release 2.0 visual matrix: 8 states in light and dark, drawn from the real `PopoverView`
/// and `ControlCentreView`.
///
/// A plain `swift test` drives each state through the real store and draws nothing. To write the
/// 16 PNG files, set `ULTRA_RENDER_MATRIX_DIR`:
///
///     ULTRA_RENDER_MATRIX_DIR=/tmp/ultra-r2-visual-matrix \
///         swift test --package-path apps/UltraCockpit --filter VisualMatrixTests
@MainActor
final class VisualMatrixTests: XCTestCase {
    private enum Surface {
        case hud
        case controlCentre(
            ControlCentreTab, sleep: SleepPolicy = .stopOnSleep, scrolledToEnd: Bool = false)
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
            calibration, budgetsAndSettlements, accountsAndGates,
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
        XCTAssertNil(try XCTUnwrap(scene.store.lastAdmission).leaseId)
        scene.store.statusBanner = nil
        return scene
    }

    private func calibration() async throws -> Scene {
        let active = fixtures.lease(MatrixFixtures.activeLease, state: .active)
        let approval = fixtures.approval(
            "appr-c1-4f8a2d61b9e07c35", kind: .calibration, owner: "ultra-cockpit", ttl: 1_200,
            ceiling: 33_000, profile: "lsc")
        let scene = try await scene(
            "06-cc-calibration-c1", .controlCentre(.launch, scrolledToEnd: true),
            fixtures.snapshot(
                accounts: fixtures.accounts(leases: 1), leases: [active], approvals: [approval],
                gates: fixtures.gates(Self.beforeSupervisedGates)))
        let decision = try JSONDecoder().decode(
            RuntimeAdmissionDecision.self, from: Data(Refusals.calibration.utf8))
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

    // MARK: - Store

    private func scene(
        _ name: String, _ surface: Surface, _ snapshot: CockpitSnapshot,
        replies: [String: String] = [:], statusPage: Bool = false
    ) async throws -> Scene {
        let daemon = try StandInDaemon()
        try daemon.snapshot(snapshot)
        for (request, payload) in replies { daemon.reply(request, payload: payload) }
        if statusPage {
            try daemon.writeStatusPage(
                snapshotSeq: snapshot.snapshotSeq, capturedWallS: snapshot.capturedWallS - 4)
        }
        try daemon.start()
        // Explicit paths: the defaults name the installed daemon.
        let store = CockpitStore(socketPath: daemon.socketPath, shmPath: daemon.shmPath)
        store.selectedAccountId = nil
        store.activeTab = .overview
        if case .hud = surface {
            store.isPopoverOpen = true
        } else {
            store.isControlCentreOpen = true
        }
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
            try drawHUD(scene, dark: dark, to: url)
        case .controlCentre(let tab, let sleep, let scrolledToEnd):
            let view = ControlCentreView(
                store: scene.store, initialTab: tab, initialSleepPolicy: sleep)
            let window = CGSize(width: 1040, height: 720)
            try await host(view, size: window, dark: dark) { window, host in
                try await self.settle()
                guard let scroll = Self.scrollView(in: host), let document = scroll.documentView
                else { return XCTFail("\(scene.name) has no scroll view") }
                let overflow = max(0, document.frame.height - scroll.contentView.bounds.height)
                if scrolledToEnd {
                    // The window of the app, scrolled to its last section.
                    scroll.contentView.scroll(to: NSPoint(x: 0, y: overflow))
                    scroll.reflectScrolledClipView(scroll.contentView)
                } else {
                    // Show all rows, so that nothing below the fold escapes inspection.
                    window.setContentSize(CGSize(width: 1040, height: 720 + overflow))
                }
                try await self.settle()
                try self.write(host, to: url, dark: dark)
            }
        }
    }

    /// The HUD is pure SwiftUI, so `ImageRenderer` draws it. `cacheDisplay` adds a tick at each
    /// end of a continuous capsule, which the screen does not show.
    private func drawHUD(_ scene: Scene, dark: Bool, to url: URL) throws {
        // The HUD is transparent around its tiles, so it needs a desktop behind it.
        let view = PopoverView(store: scene.store)
            .frame(width: 408)
            .fixedSize(horizontal: false, vertical: true)
            .background(Color(white: dark ? 0.06 : 0.80))
            .environment(\.colorScheme, dark ? .dark : .light)
        let renderer = ImageRenderer(content: view)
        renderer.scale = 2
        var drawn: CGImage?
        let appearance = try XCTUnwrap(NSAppearance(named: dark ? .darkAqua : .aqua))
        appearance.performAsCurrentDrawingAppearance { drawn = renderer.cgImage }
        let image = try XCTUnwrap(drawn, url.lastPathComponent)
        // The HUD has no scroll view. This bound catches a state that grows far past the 760 pt
        // canvas. A screen with less visible height can still cut a tall state.
        XCTAssertLessThanOrEqual(image.height / 2, 900, "\(scene.name) is too tall for the screen")
        try write(NSBitmapImageRep(cgImage: image), to: url, dark: dark)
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
        let png = try XCTUnwrap(representation.representation(using: .png, properties: [:]))
        try png.write(to: url)
    }
}

/// Decisions that the daemon printed in `r2_journeys.rs`, journey F, with the lease ID of the
/// fixtures.
private enum Refusals {
    /// A second production launch while one GPU lease is open.
    static let launch = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":7443,
        "combined_rate_mcu_h":5954,"remaining_rate_capacity_mcu_h":12046,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":727614,
        "projected_worst_case_after_overrun_mcu":728507,"reasons":[{"LaneOccupied":
        {"lane":"Gpu","existing_lease_id":"lease-7f3a91c2e4b1"}}]}
        """
    /// A C1 start on the second account while the first one holds the GPU.
    static let calibration = """
        {"allowed":false,"effective_tail_s":5400,"proposed_reserved_mcu":33000,
        "combined_rate_mcu_h":20977,"remaining_rate_capacity_mcu_h":0,"overrun_exposure_mcu":0,
        "required_floor_mcu":80000,"projected_post_admission_mcu":709500,
        "projected_worst_case_after_overrun_mcu":723913,"reasons":[{"RuntimesPresent":
        {"listed":1,"assignments":0}},{"LaneOccupied":{"lane":"Gpu",
        "existing_lease_id":"lease-7f3a91c2e4b1"}},{"CombinedRateExceeded":
        {"combined_mcu_h":20977,"cap_mcu_h":18000}}]}
        """
}

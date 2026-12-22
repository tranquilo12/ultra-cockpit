import AppKit
import SwiftUI
import UltraCockpitCore

/// Open runtimes with their stop and connect controls, then the progress of each stop.
struct RuntimesStopView: View {
    let store: CockpitStore
    let snapshot: CockpitSnapshot
    @State private var frozen: FrozenStopAll?
    @State private var reason = "Operator stop all from the Control Centre"
    @State private var noteRequest: AuditNoteRequest?
    @Environment(\.colorScheme) private var scheme

    private var open: [RuntimeLeaseV4View] { snapshot.runtimeLeases.filter { !$0.state.isTerminal } }
    private var openGce: [GceLeaseView] { (store.gceStatus?.gce_leases ?? []).filter { !$0.state.isTerminal } }

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            leases
            gceLeasesSection
            timelines
        }
        .onAppear { Task { await store.refreshGceStatus() } }
        .sheet(
            isPresented: Binding(get: { frozen != nil }, set: { if !$0 { frozen = nil } })
        ) {
            stopAllSheet
        }
        .sheet(item: $noteRequest) { AuditNoteSheet(request: $0) }
    }

    // MARK: - Open runtimes

    private var leases: some View {
        CCSection(title: "Open runtimes", note: "A stop needs no Touch ID.") {
            Button("Stop All…") {
                frozen = SafetyEngine.freezeStopAll(snapshot, gceLeases: store.gceStatus?.gce_leases ?? [])
            }
            .buttonStyle(CCButtonStyle(role: .destructive))
            .disabled(open.isEmpty && openGce.isEmpty)
            .accessibilityHint("Shows the exact runtimes before the stop is sent.")
        } content: {
            if open.isEmpty {
                CCNote("The ledger has no open runtime.")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                    GridRow {
                        CCHead(text: "Runtime")
                        CCHead(text: "Hardware")
                        CCHead(text: "State")
                        CCHead(text: "CU/h", numeric: true)
                        CCHead(text: "Reserved CU", numeric: true)
                        CCHead(text: "Deadline", numeric: true)
                        CCHead(text: "")
                    }
                    ForEach(open, id: \.lease_id) { lease in
                        CCRule().gridCellUnsizedAxes(.horizontal)
                        row(lease)
                        connectionRow(lease)
                    }
                }
            }
        }
    }

    private func row(_ lease: RuntimeLeaseV4View) -> some View {
        let stopping = store.stoppingLeaseIds.contains(lease.lease_id)
        let connected = store.activeConnectionsByLeaseId[lease.lease_id] != nil
        let attachable = lease.state == .active && lease.stop_requested_wall_s == nil && !lease.quarantined
        return GridRow(alignment: .center) {
            CCPair(
                top: "\(lease.profile_id) · \(lease.owner_id)",
                bottom: "\(lease.lease_id) · \(lease.job_label)")
                .ccFill()
            CCPair(
                top: SafetyEngine.hardwareLabel(lease.hardware_key),
                bottom: CC.workload(lease.workload))
            CCPair(
                top: lease.state.shortLabel + (lease.quarantined ? " · Quarantined" : ""),
                bottom: CC.sleep(lease.sleep_policy),
                bottomTone: lease.sleep_policy == .keepRunning ? HudInk.warning(scheme) : nil)
            CCNumber(column: "Rate, CU per hour", value: CC.cu(lease.rate_max_mcu_h))
            CCNumber(column: "Reserved CU", value: CC.cu(lease.reserved_mcu))
            CCNumber(
                column: "Time to deadline",
                value: lease.release_confirmed_wall_s == nil
                    ? CC.countdown(to: lease.deadline_wall_s, now: store.clockWallS) : "—")
            HStack(spacing: 6) {
                Button(stopping ? "Stopping…" : "Stop") {
                    store.stopSelected(
                        leaseIds: [lease.lease_id], reason: "Operator stop from the Control Centre")
                }
                .buttonStyle(CCButtonStyle(role: .destructive))
                // The provider already confirmed the release of such a lease.
                .disabled(stopping || lease.release_confirmed_wall_s != nil)
                .accessibilityLabel("Stop runtime \(lease.lease_id)")
                .accessibilityHint("Sends the stop immediately, without a prompt.")
                if connected {
                    Button("Disconnect") {
                        store.disconnect(
                            leaseId: lease.lease_id,
                            connectionId: store.activeConnectionsByLeaseId[lease.lease_id]?.local_session_id)
                    }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Disconnect runtime \(lease.lease_id)")
                    .accessibilityHint("Closes the local proxy. The Colab runtime continues to run.")
                } else if attachable {
                    Button("Connect") {
                        Task { await store.connectRuntime(leaseId: lease.lease_id) }
                    }
                    .buttonStyle(CCButtonStyle(role: .focal))
                    .disabled(store.isControlBusy)
                    .accessibilityLabel("Connect to runtime \(lease.lease_id)")
                }
                if SafetyEngine.mayConfirmAbsent(lease) {
                    Button("Confirm absent…") {
                        noteRequest = absentRequest(lease)
                    }
                    .buttonStyle(CCButtonStyle())
                    .accessibilityLabel("Confirm that runtime \(lease.lease_id) does not exist")
                }
            }
            .gridColumnAlignment(.trailing)
        }
    }

    @ViewBuilder
    private func connectionRow(_ lease: RuntimeLeaseV4View) -> some View {
        if let connection = store.activeConnectionsByLeaseId[lease.lease_id] {
            GridRow {
                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 8) {
                        Text(connection.loopback_url)
                            .font(CC.code)
                            .textSelection(.enabled)
                            .lineLimit(1)
                            .accessibilityLabel("Local Jupyter address")
                            .accessibilityValue(connection.loopback_url)
                        Button("Copy address") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(connection.loopback_url, forType: .string)
                        }
                        .buttonStyle(CCButtonStyle())
                    }
                    CCNote("This address has no provider token. Disconnect closes only this local proxy; the Colab runtime continues to run and uses compute units until you stop it.")
                }
                .gridCellColumns(7)
            }
        }
    }

    private func absentRequest(_ lease: RuntimeLeaseV4View) -> AuditNoteRequest {
        let explanation = lease.quarantined
            ? "First check Google Colab for quarantined lease \(lease.lease_id). Confirming absence releases this upgraded lease after Touch ID and clears its hold when no other lease is open."
            : "First check Google Colab for lease \(lease.lease_id). The daemon accepts this only after an unclear create, a quiet time and two absence checks. The lease then waits for settlement, so a charge still appears."
        return AuditNoteRequest(
            id: "absent-" + lease.lease_id,
            title: "Confirm that the runtime does not exist",
            explanation: explanation,
            confirm: "Confirm with Touch ID"
        ) { note in
            await store.confirmAmbiguousAbsent(leaseId: lease.lease_id, note: note)
        }
    }

    private var gceLeasesSection: some View {
        CCSection(title: "GCE ISO Builds", note: "Standard provisioning only; covered by Stop All.") {
            Button("Refresh") { Task { await store.refreshGceStatus() } }
                .buttonStyle(CCButtonStyle())
        } content: {
            if store.gceStatus == nil {
                CCAlert(
                    title: "GCE status unavailable",
                    message: "GCE build VM status is unknown. Refresh before confirming Stop All.")
            } else if openGce.isEmpty {
                CCNote("No open GCE build VM.")
            } else {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                    GridRow {
                        CCHead(text: "Build")
                        CCHead(text: "Machine")
                        CCHead(text: "State")
                        CCHead(text: "Reserved", numeric: true)
                        CCHead(text: "")
                    }
                    ForEach(openGce, id: \.lease_id) { lease in
                        CCRule().gridCellUnsizedAxes(.horizontal)
                        GridRow(alignment: .center) {
                            CCPair(top: "\(lease.owner_id) · \(lease.build_id)", bottom: lease.instance_name)
                                .ccFill()
                            CCPair(top: lease.machine_type, bottom: lease.zone)
                            CCPair(top: lease.state.shortLabel, bottom: CC.sleep(lease.sleep_policy))
                            CCNumber(column: "Reserved USD", value: String(format: "$%.2f", Double(lease.reserved_uusd) / 1_000_000.0))
                            Button("Stop") {
                                Task { await store.stopGceBuilds(leaseIds: [lease.lease_id], reason: "Control Centre GCE stop") }
                            }
                            .buttonStyle(CCButtonStyle(role: .destructive))
                            .disabled(lease.release_confirmed_wall_s != nil)
                        }
                    }
                }
            }
        }
    }

    // MARK: - Stop All

    @ViewBuilder
    private var stopAllSheet: some View {
        if let frozen {
            // Read the live snapshot here: a sheet can keep the values that it opened with.
            let live = store.snapshot ?? snapshot
            let liveGce = store.gceStatus?.gce_leases ?? []
            let drift = SafetyEngine.stopAllDrift(frozen, live, gceLeases: liveGce)
            VStack(alignment: .leading, spacing: 10) {
                Text("Stop \(frozen.leaseIds.count) runtime(s)")
                    .font(CC.heading)
                    .accessibilityAddTraits(.isHeader)
                CCNote("The daemon stops exactly these leases. It refuses the request if the open set differs.")
                ScrollView {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(frozen.lines, id: \.self) { line in
                            Text(line)
                                .font(CC.code)
                                .textSelection(.enabled)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
                CCRule()
                TextField("Reason", text: $reason)
                    .textFieldStyle(.roundedBorder)
                    .font(CC.body)
                    .accessibilityLabel("Stop reason")
                if !drift.isEmpty {
                    CCAlert(
                        title: "The open runtimes changed",
                        message: [
                            drift.added.isEmpty ? nil : "New: \(drift.added.joined(separator: ", "))",
                            drift.removed.isEmpty ? nil : "Gone: \(drift.removed.joined(separator: ", "))",
                        ].compactMap { $0 }.joined(separator: "\n"))
                } else if store.gceStatus == nil {
                    CCAlert(
                        title: "GCE status unavailable",
                        message: "Refresh GCE status before confirming Stop All.")
                }
                HStack {
                    Spacer()
                    Button("Cancel") { self.frozen = nil }
                        .buttonStyle(CCButtonStyle())
                        .keyboardShortcut(.cancelAction)
                    if store.gceStatus == nil {
                        Button("Refresh GCE") {
                            Task { _ = await store.refreshGceStatus() }
                        }
                        .buttonStyle(CCButtonStyle(role: .focal))
                    } else if !drift.isEmpty {
                        Button("Review again") {
                            self.frozen = SafetyEngine.freezeStopAll(live, gceLeases: liveGce)
                        }
                            .buttonStyle(CCButtonStyle(role: .focal))
                    }
                    Button("Stop \(frozen.leaseIds.count) runtime(s)") {
                        store.stopAllConfirmed(
                            expectedLeaseIds: frozen.leaseIds,
                            reason: reason.isEmpty ? "Operator stop all" : reason)
                        self.frozen = nil
                    }
                    .buttonStyle(CCButtonStyle(role: .destructive))
                    .disabled(!drift.isEmpty || store.gceStatus == nil)
                }
            }
            .padding(20)
            .frame(width: 520)
        }
    }

    // MARK: - Stop timelines

    private var timelines: some View {
        CCSection(
            title: "Stop progress",
            note: "Each stage shows only its own recorded evidence."
        ) {
            if snapshot.stopTimelines.isEmpty {
                CCNote("No stop is recorded.")
            } else {
                VStack(alignment: .leading, spacing: 14) {
                    ForEach(snapshot.stopTimelines, id: \.lease_id) { timeline($0) }
                }
            }
        }
    }

    private static let stages: [(StopStage, String)] = [
        (.stopRequested, "Stop requested"),
        (.stopRecorded, "Stop recorded"),
        (.providerAccepted, "Provider accepted"),
        (.removalConfirmed, "Removal confirmed"),
        (.postCooldownObserved, "After-cooldown read"),
        (.settlementResolved, "Settlement resolved"),
    ]

    private func timeline(_ timeline: StopTimelineView) -> some View {
        let elapsed = max(0, store.clockWallS - snapshot.capturedWallS)
        var facts = ["\(timeline.attempts) stop attempt(s)"]
        if let remaining = timeline.cooldown_remaining_s {
            let left = max(0, Int64(remaining) - elapsed)
            facts.append(left > 0 ? "cooldown \(CC.duration(left)) left" : "cooldown complete")
        }
        return VStack(alignment: .leading, spacing: 5) {
            HStack(spacing: 8) {
                Text(timeline.lease_id).font(CC.strong)
                Text(facts.joined(separator: " · "))
                    .font(CC.note.monospacedDigit())
                    .foregroundStyle(HudInk.muted(scheme))
            }
            .accessibilityElement(children: .combine)
            .accessibilityAddTraits(.isHeader)
            HStack(alignment: .top, spacing: 8) {
                ForEach(Self.stages, id: \.0) { stage, name in
                    let at = timeline.events.first { $0.stage == stage }?.wall_s
                    let unaccepted = stage == .providerAccepted && at == nil
                        && timeline.provider_acceptance_not_observed
                    VStack(alignment: .leading, spacing: 2) {
                        Rectangle()
                            .fill(at == nil ? HudInk.divider(scheme) : HudInk.primary(scheme))
                            .frame(height: at == nil ? 1 : 2)
                            // A fixed slot keeps the labels of all stages on one line.
                            .frame(height: 2, alignment: .bottom)
                        Text(name)
                            .font(CC.note)
                            .foregroundStyle(HudInk.muted(scheme))
                        Text(unaccepted ? "Not observed (HTTP 404)" : CC.time(at))
                            .font(CC.body.monospacedDigit())
                            .foregroundStyle(unaccepted ? HudInk.warning(scheme) : HudInk.primary(scheme))
                            .lineLimit(2)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel(name)
                    .accessibilityValue(
                        unaccepted ? "Provider acceptance not observed"
                            : (at == nil ? "Not reached" : CC.time(at)))
                }
            }
            if timeline.manual_action_required {
                // The stop alert above already tells what to do when it names this lease.
                CCNote(
                    store.persistentStopAlert?.contains(timeline.lease_id) == true
                        ? "Manual action is necessary."
                        : "Manual action is necessary: open the Google Colab console and check this runtime. The daemon cannot confirm it.",
                    tone: HudInk.critical(scheme))
            }
        }
    }
}

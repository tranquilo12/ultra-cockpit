import Foundation
import LocalAuthentication
import UltraCockpitCore

enum HumanAuthError: LocalizedError {
    case notHumanGated
    case unavailable(String)

    var errorDescription: String? {
        switch self {
        case .notHumanGated:
            return "This request does not need an approval."
        case .unavailable(let reason):
            return "Touch ID and the login password are not available: \(reason)"
        }
    }
}

/// Asks the person to approve one exact request with Touch ID or the login password.
///
/// The proof is not signed. The daemon trusts it because it also checks that this signed app sent
/// it, that its hash matches the request, its age and its one-time nonce.
struct HumanAuthBridge: Sendable {
    /// Show the system prompt. A cancelled or failed prompt throws, so there is no proof.
    func authorize(_ request: PublicIpcRequest) async throws -> HumanAuthProof {
        // The prompt names the main values. The hash covers all values of the request.
        let reason = try Self.reason(for: request)
        let hash = try request.canonicalRequestHash()

        // A new context for each request: one approval never covers the next one.
        let context = LAContext()
        defer { context.invalidate() }
        var unavailable: NSError?
        guard context.canEvaluatePolicy(.deviceOwnerAuthentication, error: &unavailable) else {
            throw HumanAuthError.unavailable(unavailable?.localizedDescription ?? "unknown reason")
        }
        // The system does not tell which of the two the person used.
        let method = context.biometryType == .touchID ? "touch_id_or_passcode" : "passcode"
        guard try await context.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)
        else {
            throw HumanAuthError.unavailable("the approval did not succeed")
        }
        return HumanAuthProof(
            policy_nonce: UUID().uuidString.lowercased(),
            canonical_request_sha256: hash,
            authenticated_wall_s: Int64(Date().timeIntervalSince1970),
            biometry_or_passcode: method
        )
    }

    /// The text that follows "UltraCockpit is trying to" in the system prompt.
    static func reason(for request: PublicIpcRequest) throws -> String {
        switch request {
        case .approveRuntime(let wanted):
            let sleep = wanted.sleep_policy == .keepRunning
                ? "Risk: it keeps running while Mac sleeps."
                : "It stops when the Mac sleeps."
            return "approve one \(SafetyEngine.hardwareLabel(wanted.hardware_key)) runtime for account "
                + "\(wanted.profile_id), owner \(wanted.owner_id): \(CC.workload(wanted.workload)), "
                + "at most \(duration(wanted.max_ttl_s)) and \(CC.cu(wanted.max_reservation_mcu)) CU. "
                + sleep
        case .approveCalibration(let wanted):
            return "approve one \(SafetyEngine.hardwareLabel(wanted.hardware_key)) calibration for account "
                + "\(wanted.profile_id), owner \(wanted.owner_id): at most \(duration(wanted.max_ttl_s)) and "
                + "\(CC.cu(wanted.max_reservation_mcu)) CU, diagnostic "
                + "\(wanted.diagnostic_sha256.prefix(12))"
        case .startCalibration(let wanted):
            return "start calibration \(wanted.approval_id) for account \(wanted.profile_id), "
                + "\(duration(wanted.ttl_s)), diagnostic \(wanted.diagnostic_sha256.prefix(12))"
        case .clearReconciliation(let wanted):
            return "clear the reconciliation hold: \(wanted.note)"
        case .confirmAmbiguousAbsent(let wanted):
            return "confirm that the runtime of lease \(wanted.lease_id) does not exist: \(wanted.note)"
        case .clearUnresolvedHold(let wanted):
            return "close the unresolved charge \(wanted.settlement_id): \(wanted.note)"
        case .upsertAccount(let wanted):
            return "save account \(wanted.profile_id) (\(wanted.alias)), "
                + "\(wanted.enabled ? "enabled" : "disabled"), with Keychain item "
                + "\(wanted.keychain_service)/\(wanted.keychain_account)"
        case .approveGceBuild(let wanted):
            return "approve one \(wanted.spec.machine_type) GCE build in \(wanted.spec.zone) "
                + "for account \(wanted.spec.profile_id), project \(wanted.spec.project_id), "
                + "owner \(wanted.spec.owner_id): at most \(duration(wanted.max_ttl_s)) and "
                + "\(CockpitFormatters.usd(wanted.max_reservation_uusd)), bootstrap "
                + "\(wanted.spec.bootstrap_sha256.prefix(12)), bundle "
                + "\(wanted.spec.bundle_sha256.prefix(12))"
        case .stopSelected, .stopAllConfirmed, .disconnect, .requestRuntime, .connectRuntime,
             .setActiveAgyAccount, .recordGcpSpend, .recordFlowUsage, .triggerReconcile,
             .syncTelemetry, .syncTelemetryWait, .refreshColab, .refreshColabAccount, .ping,
             .getSnapshot, .subscribe, .runDoctor, .runLocalProbes, .runGateVerifiers, .search,
             .requestGceBuild, .stopGceBuilds, .getGceStatus:
            // A stop must never wait for a prompt.
            throw HumanAuthError.notHumanGated
        }
    }

    /// `30 min (1800 s)`: the short form to read and the exact value that the daemon gets.
    private static func duration(_ seconds: UInt64) -> String {
        guard seconds >= 60 else { return "\(seconds) s" }
        let rest = seconds % 60
        let short = rest == 0 ? "\(seconds / 60) min" : "\(seconds / 60) min \(rest) s"
        return "\(short) (\(seconds) s)"
    }
}

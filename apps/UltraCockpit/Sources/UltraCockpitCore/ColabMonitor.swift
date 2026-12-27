import Foundation

public extension AccountSnapshotView {
    /// Legacy ledgers can report a local record time before the first account check.
    var lastLedgerObservation: Int64? {
        if let source = monitor ?? colabApi?.monitor,
           source.check == nil && profile.verifiedSubjectId == nil {
            return source.history.first?.observedWallS
        }
        return scopedMonitor?.history.first?.observedWallS
    }

    /// A failed identity check can leave the previous login's history in the ledger.
    /// Keep the sign-in error, but never display that history or use it in a forecast.
    var scopedMonitor: ColabMonitor? {
        guard let source = monitor ?? colabApi?.monitor else { return nil }
        let checked = source.check?.accountId
        // Older profiles do not carry a subject. Their check must identify the history.
        let subject = profile.verifiedSubjectId ?? checked
        let matches = subject?.isEmpty == false && checked == subject
        if matches && source.check?.issue != "identity" && source.historyAccountId == subject {
            return source
        }
        if checked == nil && source.history.isEmpty && source.historyAccountId == nil { return source }
        return ColabMonitor(
            check: checked == nil ? source.check : nil,
            historyAccountId: nil, history: [], manual: source.manual, stale: true,
            storageError: source.storageError, maxAgeS: source.maxAgeS, estimatedMinutes: nil,
            localReservedMcu: source.localReservedMcu, pendingMcu: source.pendingMcu)
    }
}

public struct AccountReading: Codable, Equatable, Sendable {
    public let observedWallS: Int64
    public let balanceMcu: Int64
    public let rateMcuH: Int64
    public let activeAssignments: UInt32

    public var assignmentLabel: String {
        activeAssignments == 1 ? "1 assignment" : "\(activeAssignments) assignments"
    }

    enum CodingKeys: String, CodingKey {
        case observedWallS = "observed_wall_s"
        case balanceMcu = "balance_mcu"
        case rateMcuH = "rate_mcu_h"
        case activeAssignments = "active_assignments"
    }
}

public struct ManualBalance: Codable, Equatable, Sendable {
    public let observedWallS: Int64
    public let balanceMcu: Int64
    enum CodingKeys: String, CodingKey {
        case observedWallS = "observed_wall_s"
        case balanceMcu = "balance_mcu"
    }
}

public struct ExternalRuntime: Codable, Equatable, Sendable {
    public let name: String
    public let hardware: String
}

/// Keep the provider order and distinguish unknown shapes from missing hardware.
public struct ColabHardware {
    public private(set) var models: [String] = []
    public private(set) var standard: [String] = []
    public private(set) var highMemory: [String] = []
    public private(set) var other: [String] = []

    public init(_ values: [String]) {
        for value in values {
            let model: String
            if value.hasSuffix(" STANDARD") {
                model = String(value.dropLast(" STANDARD".count))
                standard.append(model)
            } else if value.hasSuffix(" HIGHMEM") {
                model = String(value.dropLast(" HIGHMEM".count))
                highMemory.append(model)
            } else {
                other.append(value)
                continue
            }
            if !models.contains(model) { models.append(model) }
        }
    }
}

public struct ColabInventory: Codable, Equatable, Sendable {
    public let tier: String?
    public let subscriptionError: String?
    public let runtimes: [ExternalRuntime]?
    public let runtimesError: String?
    public let eligible: [String]?
    public let eligibilityError: String?

    public var tierLabel: String {
        switch tier {
        case "PRO_PLUS", "SUBSCRIPTION_TIER_PRO_PLUS": "Colab Pro+"
        case "PRO", "SUBSCRIPTION_TIER_PRO": "Colab Pro"
        case "FREE", "SUBSCRIPTION_TIER_FREE": "Colab Free"
        case nil, "UNSPECIFIED", "SUBSCRIPTION_TIER_UNSPECIFIED": "Tier unknown"
        default: tier?.replacingOccurrences(of: "_", with: " ") ?? "Tier unknown"
        }
    }

    public var summary: String {
        let listed = runtimes.map { $0.count == 1 ? "1 runtime listed" : "\($0.count) runtimes listed" }
        let options = eligible.map {
            $0.count == 1 ? "1 eligible configuration" : "\($0.count) eligible configurations"
        }
        return "\(listed ?? "Runtime list unknown") · \(options ?? "Eligibility unknown")"
    }

    public var hardwareLines: [String] {
        let options = ColabHardware(eligible ?? [])
        var lines = [String]()
        if !options.standard.isEmpty { lines.append("Standard · \(options.standard.joined(separator: ", "))") }
        if !options.highMemory.isEmpty { lines.append("High memory · \(options.highMemory.joined(separator: ", "))") }
        return lines + options.other
    }

    enum CodingKeys: String, CodingKey {
        case tier, runtimes, eligible
        case subscriptionError = "subscription_error"
        case runtimesError = "runtimes_error"
        case eligibilityError = "eligibility_error"
    }
}

public struct ColabCheck: Codable, Equatable, Sendable {
    public let checkedWallS: Int64
    public let auth: String
    public let accountId: String?
    public let stage: String
    public let issue: String?
    public let reading: AccountReading?
    public let inventory: ColabInventory
    enum CodingKeys: String, CodingKey {
        case checkedWallS = "checked_wall_s"
        case accountId = "account_id"
        case auth, stage, issue, reading, inventory
    }

    public var source: String {
        switch auth {
        case "oauth": "OAuth"
        case "adc": "ADC"
        default: "Configuration"
        }
    }

    public static func reason(_ issue: String?) -> String {
        switch issue {
        case "credentials_missing": "Sign-in required"
        case "credential_store": "Cannot read the credential store"
        case "cli_missing": "Colab CLI missing"
        case "cli_unsupported": "Check the Colab CLI version and Python environment"
        case "configuration": "Check ULTRA_COLAB_AUTH"
        case "rejected": "Google rejected the credential"
        case "permission": "Permission denied"
        case "service_disabled": "Colab API disabled for this project"
        case "project_unavailable": "Check the Google Cloud project"
        case "network": "Network or service error"
        case "timeout": "Request timed out"
        case "invalid_reading": "Incomplete or invalid data"
        case "identity": "Cannot verify the account"
        default: "Unknown"
        }
    }
}

public struct ColabMonitor: Codable, Equatable, Sendable {
    public let check: ColabCheck?
    public let historyAccountId: String?
    public let history: [AccountReading]
    public let manual: ManualBalance?
    public let stale: Bool
    public let storageError: Bool
    public let maxAgeS: UInt64
    public let estimatedMinutes: Int64?
    public let localReservedMcu: Int64
    public let pendingMcu: Int64
    enum CodingKeys: String, CodingKey {
        case check, history, manual, stale
        case historyAccountId = "history_account_id"
        case storageError = "storage_error"
        case maxAgeS = "max_age_s"
        case estimatedMinutes = "estimated_minutes"
        case localReservedMcu = "local_reserved_mcu"
        case pendingMcu = "pending_mcu"
    }

    public func current(at now: Int64, connected: Bool) -> AccountReading? {
        guard connected, !stale, !storageError, let check, check.issue == nil,
              let id = check.accountId, id == historyAccountId, let value = check.reading,
              value.observedWallS > 0, now >= value.observedWallS,
              UInt64(now - value.observedWallS) <= maxAgeS else { return nil }
        return value
    }

    public func forecast(at now: Int64, connected: Bool) -> String? {
        guard let value = current(at: now, connected: connected), value.rateMcuH > 0,
              pendingMcu == 0, localReservedMcu == 0, let minutes = estimatedMinutes else { return nil }
        return "\(minutes / 60) h \(minutes % 60) min"
    }

    public func connection(at now: Int64, connected: Bool) -> String {
        guard connected else { return "Daemon offline" }
        if storageError { return "Cannot save the Colab reading" }
        guard let check else { return "No account check since startup" }
        if let issue = check.issue {
            let stage = check.stage == "cli" ? "CLI" : check.stage
            return "\(check.source) · \(stage) · \(ColabCheck.reason(issue))"
        }
        let state = current(at: now, connected: connected) == nil ? "Stale" : "Connected"
        return "\(state) · \(check.source)"
    }

    public static func units(_ mcu: Int64) -> String {
        let magnitude = mcu.magnitude
        let fraction = String(format: "%03llu", magnitude % 1000)
        return "\(mcu < 0 ? "-" : "")\(magnitude / 1000)." + (fraction.last == "0" ? String(fraction.dropLast()) : fraction)
    }
}

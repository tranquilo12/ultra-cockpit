import CUltraShm
import Darwin
import Foundation

public struct AccountShmStatus: Equatable, Sendable {
    public let shortCode: String
    public let colabAvailableMcu: Int64
    public let liveRateMcuH: Int64
    public let observedWallS: Int64
    public let balanceRecorded: Bool
    public let stale: Bool
    public let activeAssignments: UInt8
    public let enabled: Bool
    public let duplicateSubject: Bool

    public init(
        shortCode: String,
        colabAvailableMcu: Int64,
        liveRateMcuH: Int64,
        observedWallS: Int64,
        balanceRecorded: Bool,
        stale: Bool,
        activeAssignments: UInt8,
        enabled: Bool,
        duplicateSubject: Bool
    ) {
        self.shortCode = shortCode
        self.colabAvailableMcu = colabAvailableMcu
        self.liveRateMcuH = liveRateMcuH
        self.observedWallS = observedWallS
        self.balanceRecorded = balanceRecorded
        self.stale = stale
        self.activeAssignments = activeAssignments
        self.enabled = enabled
        self.duplicateSubject = duplicateSubject
    }
}

public struct ShmStatus: Equatable, Sendable {
    public let daemonPid: UInt32
    /// Non-zero and new for each daemon instance. A change means that the daemon restarted.
    public let daemonInstanceId: UInt64
    public let snapshotSeq: UInt64
    public let capturedWallS: Int64
    public let ledgerAgeS: UInt64
    /// `false` when `ledgerAgeS` is not a real age, for example with an empty history.
    public let ledgerAgeKnown: Bool
    public let combinedRateMcuH: Int64
    public let maxCombinedRateMcuH: Int64
    public let colabAvailableMcu: Int64
    public let colabFloorMcu: Int64
    public let gcpSpentUusd: Int64
    public let gcpHourlyUusd: Int64
    public let admissionState: AdmissionBannerState
    public let reconciliationPending: Bool
    public let colabBalanceRecorded: Bool
    public let colabSocketEvidence: SocketEvidenceState
    public let activeLeaseCount: UInt8
    public let outboxPendingCount: UInt8
    public let accounts: [AccountShmStatus]

    public func isLive(nowWallS: Int64 = Int64(Date().timeIntervalSince1970)) -> Bool {
        guard daemonPid > 0 else { return false }
        let age = nowWallS - capturedWallS
        guard age >= -5 && age <= 60 else { return false }
        return Darwin.kill(pid_t(daemonPid), 0) == 0
    }
}

/// Zero-syscall 4 KiB `mmap` seqlock reader mirroring `crates/ultra-contract/src/shm.rs`.
public final class StatusShmClient {
    public let path: String
    private var mappedPtr: UnsafeMutableRawPointer?

    public static var defaultPath: String {
        if let env = ProcessInfo.processInfo.environment["ULTRA_SHM_PATH"], !env.isEmpty {
            return env
        }
        return "\(NSHomeDirectory())/.local/share/ultra-cockpit/status.shm"
    }

    public init(path: String = StatusShmClient.defaultPath) {
        self.path = path
    }

    deinit {
        closeMapping()
    }

    public func closeMapping() {
        if let ptr = mappedPtr {
            munmap(ptr, Int(ULTRA_SHM_PAGE_BYTES))
            mappedPtr = nil
        }
    }

    public func readConsistent() -> ShmStatus? {
        if mappedPtr == nil {
            guard openMapping() else { return nil }
        }
        guard let ptr = mappedPtr else { return nil }
        var raw = UltraShmCopy()
        guard ultra_shm_read_consistent(ptr, &raw) == 1 else {
            return nil
        }
        let count = min(Int(raw.account_count), Int(ULTRA_SHM_MAX_ACCOUNTS))
        let rawAccounts: [UltraAccountShmCopy] = [
            raw.accounts.0,
            raw.accounts.1,
            raw.accounts.2,
            raw.accounts.3,
        ]
        let decodedAccounts: [AccountShmStatus] = (0..<count).map { idx in
            let slot = rawAccounts[idx]
            let bytes = [slot.short_code.0, slot.short_code.1, slot.short_code.2, slot.short_code.3]
            let validBytes = bytes.prefix { $0 != 0 }
            let code = String(decoding: validBytes, as: UTF8.self)
            return AccountShmStatus(
                shortCode: code,
                colabAvailableMcu: slot.colab_available_mcu,
                liveRateMcuH: slot.live_rate_mcu_h,
                observedWallS: slot.observed_wall_s,
                balanceRecorded: slot.balance_recorded != 0,
                stale: slot.stale != 0,
                activeAssignments: slot.active_assignments,
                enabled: (slot.flags & UInt8(ULTRA_SHM_ACCOUNT_FLAG_ENABLED)) != 0,
                duplicateSubject: (slot.flags & UInt8(ULTRA_SHM_ACCOUNT_FLAG_DUPLICATE)) != 0
            )
        }
        return ShmStatus(
            daemonPid: raw.daemon_pid,
            daemonInstanceId: raw.daemon_instance_id,
            snapshotSeq: raw.snapshot_seq,
            capturedWallS: raw.captured_wall_s,
            ledgerAgeS: raw.ledger_age_s,
            ledgerAgeKnown: raw.ledger_age_known != 0,
            combinedRateMcuH: raw.combined_rate_mcu_h,
            maxCombinedRateMcuH: raw.max_combined_rate_mcu_h,
            colabAvailableMcu: raw.colab_available_mcu,
            colabFloorMcu: raw.colab_floor_mcu,
            gcpSpentUusd: raw.gcp_spent_uusd,
            gcpHourlyUusd: raw.gcp_hourly_uusd,
            admissionState: Self.decodeAdmission(raw.admission_state),
            reconciliationPending: raw.reconciliation_pending != 0,
            colabBalanceRecorded: raw.colab_balance_recorded != 0,
            colabSocketEvidence: Self.decodeSocket(raw.colab_socket_evidence),
            activeLeaseCount: raw.active_lease_count,
            outboxPendingCount: raw.outbox_pending_count,
            accounts: decodedAccounts
        )
    }

    private func openMapping() -> Bool {
        var st = stat()
        guard stat(path, &st) == 0, st.st_size >= Int64(ULTRA_SHM_PAGE_BYTES) else {
            return false
        }
        let fd = Darwin.open(path, O_RDONLY)
        guard fd >= 0 else { return false }
        defer { Darwin.close(fd) }

        let ptr = mmap(nil, Int(ULTRA_SHM_PAGE_BYTES), PROT_READ, MAP_SHARED, fd, 0)
        guard ptr != MAP_FAILED, let valid = ptr else {
            return false
        }
        mappedPtr = valid
        return true
    }

    private static func decodeAdmission(_ raw: UInt8) -> AdmissionBannerState {
        switch raw {
        case 0: return .allow
        case 1: return .hold
        default: return .blocked
        }
    }

    private static func decodeSocket(_ raw: UInt8) -> SocketEvidenceState {
        switch raw {
        case 0: return .pass
        case 1: return .stale
        case 2: return .violation
        default: return .unknown
        }
    }
}

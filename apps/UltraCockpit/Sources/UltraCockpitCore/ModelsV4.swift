import Foundation
import CryptoKit

public enum StopStage: String, Codable, Equatable, Sendable {
    case stopRequested = "StopRequested"
    case stopRecorded = "StopRecorded"
    case providerAccepted = "ProviderAccepted"
    case removalConfirmed = "RemovalConfirmed"
    case postCooldownObserved = "PostCooldownObserved"
    case settlementResolved = "SettlementResolved"
}

public enum ApprovalKind: String, Codable, Equatable, Sendable {
    case runtime = "Runtime"
    case calibration = "Calibration"
}

public enum WorkloadProfile: String, Codable, Equatable, Sendable {
    case accountMonitor = "AccountMonitor"
    case interactiveCompute = "InteractiveCompute"
    case supervisedExecution = "SupervisedExecution"
    case unattendedExecution = "UnattendedExecution"
    case externalStorage = "ExternalStorage"
    case agentExecution = "AgentExecution"
    case calibration = "Calibration"
}

public enum SleepPolicy: String, Codable, Equatable, Sendable {
    case stopOnSleep = "StopOnSleep"
    case keepRunning = "KeepRunning"
}

public struct PublicSnapshot: Codable, Equatable, Sendable {
    public let protocol_version: UInt32
    public let daemon_instance_id: UInt64
    public let snapshot_seq: UInt64
    public let captured_wall_s: Int64
    public let ledger_age_s: UInt64?
    public let daemon_connected: Bool
    public let admission_state: AdmissionBannerState
    public let reconciliation_pending: Bool
    public let active_leases: [PublicLeaseView]
    public let accounts: [PublicAccountView]
    public let owners: [PublicOwnerBudgetView]
    public let gates: [PublicGateView]
    public let doctor: PublicDoctorSummary
    public let settlement: PublicSettlementView
    public let services: [PublicServiceView]
    public let colab_services: PublicColabServiceView?
    public let audit: PublicAuditSummary
    public init(protocol_version: UInt32, daemon_instance_id: UInt64, snapshot_seq: UInt64, captured_wall_s: Int64, ledger_age_s: UInt64?, daemon_connected: Bool, admission_state: AdmissionBannerState, reconciliation_pending: Bool, active_leases: [PublicLeaseView], accounts: [PublicAccountView], owners: [PublicOwnerBudgetView], gates: [PublicGateView], doctor: PublicDoctorSummary, settlement: PublicSettlementView, services: [PublicServiceView], colab_services: PublicColabServiceView?, audit: PublicAuditSummary) {
        self.protocol_version = protocol_version
        self.daemon_instance_id = daemon_instance_id
        self.snapshot_seq = snapshot_seq
        self.captured_wall_s = captured_wall_s
        self.ledger_age_s = ledger_age_s
        self.daemon_connected = daemon_connected
        self.admission_state = admission_state
        self.reconciliation_pending = reconciliation_pending
        self.active_leases = active_leases
        self.accounts = accounts
        self.owners = owners
        self.gates = gates
        self.doctor = doctor
        self.settlement = settlement
        self.services = services
        self.colab_services = colab_services
        self.audit = audit
    }

    private enum CodingKeys: String, CodingKey {
        case protocol_version, daemon_instance_id, snapshot_seq, captured_wall_s, ledger_age_s, daemon_connected, admission_state, reconciliation_pending, active_leases, accounts, owners, gates, doctor, settlement, services, colab_services, audit
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(protocol_version, forKey: .protocol_version)
        try container.encode(daemon_instance_id, forKey: .daemon_instance_id)
        try container.encode(snapshot_seq, forKey: .snapshot_seq)
        try container.encode(captured_wall_s, forKey: .captured_wall_s)
        try container.encode(ledger_age_s, forKey: .ledger_age_s)
        try container.encode(daemon_connected, forKey: .daemon_connected)
        try container.encode(admission_state, forKey: .admission_state)
        try container.encode(reconciliation_pending, forKey: .reconciliation_pending)
        try container.encode(active_leases, forKey: .active_leases)
        try container.encode(accounts, forKey: .accounts)
        try container.encode(owners, forKey: .owners)
        try container.encode(gates, forKey: .gates)
        try container.encode(doctor, forKey: .doctor)
        try container.encode(settlement, forKey: .settlement)
        try container.encode(services, forKey: .services)
        try container.encode(colab_services, forKey: .colab_services)
        try container.encode(audit, forKey: .audit)
    }
}

public struct PublicAccountView: Codable, Equatable, Sendable {
    public let profile_id: String
    public let alias: String
    public let short_code: String
    public let enabled: Bool
    public let duplicate_of_profile_id: String?
    public let colab_balance_recorded: Bool
    public let colab_available_mcu: Int64
    public let colab_floor_mcu: Int64
    public let combined_rate_mcu_h: Int64
    public let max_combined_rate_mcu_h: Int64
    public let active_lease_count: UInt32
    public let reconciliation_pending: Bool
    public let stale: Bool
    public let observed_wall_s: Int64?
    public let g1_passed: Bool
    public let g11_passed: Bool
    public init(profile_id: String, alias: String, short_code: String, enabled: Bool, duplicate_of_profile_id: String?, colab_balance_recorded: Bool, colab_available_mcu: Int64, colab_floor_mcu: Int64, combined_rate_mcu_h: Int64, max_combined_rate_mcu_h: Int64, active_lease_count: UInt32, reconciliation_pending: Bool, stale: Bool, observed_wall_s: Int64?, g1_passed: Bool, g11_passed: Bool) {
        self.profile_id = profile_id
        self.alias = alias
        self.short_code = short_code
        self.enabled = enabled
        self.duplicate_of_profile_id = duplicate_of_profile_id
        self.colab_balance_recorded = colab_balance_recorded
        self.colab_available_mcu = colab_available_mcu
        self.colab_floor_mcu = colab_floor_mcu
        self.combined_rate_mcu_h = combined_rate_mcu_h
        self.max_combined_rate_mcu_h = max_combined_rate_mcu_h
        self.active_lease_count = active_lease_count
        self.reconciliation_pending = reconciliation_pending
        self.stale = stale
        self.observed_wall_s = observed_wall_s
        self.g1_passed = g1_passed
        self.g11_passed = g11_passed
    }

    private enum CodingKeys: String, CodingKey {
        case profile_id, alias, short_code, enabled, duplicate_of_profile_id, colab_balance_recorded, colab_available_mcu, colab_floor_mcu, combined_rate_mcu_h, max_combined_rate_mcu_h, active_lease_count, reconciliation_pending, stale, observed_wall_s, g1_passed, g11_passed
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(profile_id, forKey: .profile_id)
        try container.encode(alias, forKey: .alias)
        try container.encode(short_code, forKey: .short_code)
        try container.encode(enabled, forKey: .enabled)
        try container.encode(duplicate_of_profile_id, forKey: .duplicate_of_profile_id)
        try container.encode(colab_balance_recorded, forKey: .colab_balance_recorded)
        try container.encode(colab_available_mcu, forKey: .colab_available_mcu)
        try container.encode(colab_floor_mcu, forKey: .colab_floor_mcu)
        try container.encode(combined_rate_mcu_h, forKey: .combined_rate_mcu_h)
        try container.encode(max_combined_rate_mcu_h, forKey: .max_combined_rate_mcu_h)
        try container.encode(active_lease_count, forKey: .active_lease_count)
        try container.encode(reconciliation_pending, forKey: .reconciliation_pending)
        try container.encode(stale, forKey: .stale)
        try container.encode(observed_wall_s, forKey: .observed_wall_s)
        try container.encode(g1_passed, forKey: .g1_passed)
        try container.encode(g11_passed, forKey: .g11_passed)
    }
}

public struct PublicLeaseView: Codable, Equatable, Sendable {
    public let lease_id: String
    public let profile_id: String
    public let owner_id: String
    public let lane: LaneKind?
    public let hardware_key: String
    public let state: LeaseState
    public let rate_max_mcu_h: Int64
    public let reserved_mcu: Int64
    public let ttl_s: UInt64
    public let tail_s: UInt64
    public let created_wall_s: Int64
    public let release_confirmed_wall_s: Int64?
    public init(lease_id: String, profile_id: String, owner_id: String, lane: LaneKind?, hardware_key: String, state: LeaseState, rate_max_mcu_h: Int64, reserved_mcu: Int64, ttl_s: UInt64, tail_s: UInt64, created_wall_s: Int64, release_confirmed_wall_s: Int64?) {
        self.lease_id = lease_id
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.lane = lane
        self.hardware_key = hardware_key
        self.state = state
        self.rate_max_mcu_h = rate_max_mcu_h
        self.reserved_mcu = reserved_mcu
        self.ttl_s = ttl_s
        self.tail_s = tail_s
        self.created_wall_s = created_wall_s
        self.release_confirmed_wall_s = release_confirmed_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case lease_id, profile_id, owner_id, lane, hardware_key, state, rate_max_mcu_h, reserved_mcu, ttl_s, tail_s, created_wall_s, release_confirmed_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(lease_id, forKey: .lease_id)
        try container.encode(profile_id, forKey: .profile_id)
        try container.encode(owner_id, forKey: .owner_id)
        try container.encode(lane, forKey: .lane)
        try container.encode(hardware_key, forKey: .hardware_key)
        try container.encode(state, forKey: .state)
        try container.encode(rate_max_mcu_h, forKey: .rate_max_mcu_h)
        try container.encode(reserved_mcu, forKey: .reserved_mcu)
        try container.encode(ttl_s, forKey: .ttl_s)
        try container.encode(tail_s, forKey: .tail_s)
        try container.encode(created_wall_s, forKey: .created_wall_s)
        try container.encode(release_confirmed_wall_s, forKey: .release_confirmed_wall_s)
    }
}

public struct PublicOwnerBudgetView: Codable, Equatable, Sendable {
    public let owner_id: String
    public let colab_used_mcu: Int64
    public let colab_reserved_mcu: Int64
    public let colab_remaining_mcu: Int64
    public let colab_limit_mcu: Int64
    public let gcp_used_uusd: Int64
    public let gcp_limit_uusd: Int64
    public let flow_video_used: Int64
    public let flow_video_limit: Int64
    public let flow_music_used: Int64
    public let flow_music_limit: Int64
    public init(owner_id: String, colab_used_mcu: Int64, colab_reserved_mcu: Int64, colab_remaining_mcu: Int64, colab_limit_mcu: Int64, gcp_used_uusd: Int64, gcp_limit_uusd: Int64, flow_video_used: Int64, flow_video_limit: Int64, flow_music_used: Int64, flow_music_limit: Int64) {
        self.owner_id = owner_id
        self.colab_used_mcu = colab_used_mcu
        self.colab_reserved_mcu = colab_reserved_mcu
        self.colab_remaining_mcu = colab_remaining_mcu
        self.colab_limit_mcu = colab_limit_mcu
        self.gcp_used_uusd = gcp_used_uusd
        self.gcp_limit_uusd = gcp_limit_uusd
        self.flow_video_used = flow_video_used
        self.flow_video_limit = flow_video_limit
        self.flow_music_used = flow_music_used
        self.flow_music_limit = flow_music_limit
    }
}

public struct PublicGateView: Codable, Equatable, Sendable {
    public let gate_id: String
    public let status: GateStatus
    public let verified_wall_s: Int64?
    public init(gate_id: String, status: GateStatus, verified_wall_s: Int64?) {
        self.gate_id = gate_id
        self.status = status
        self.verified_wall_s = verified_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case gate_id, status, verified_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(gate_id, forKey: .gate_id)
        try container.encode(status, forKey: .status)
        try container.encode(verified_wall_s, forKey: .verified_wall_s)
    }
}

public struct PublicDoctorCheckView: Codable, Equatable, Sendable {
    public let check_id: String
    public let category: String
    public let ok: Bool
    public init(check_id: String, category: String, ok: Bool) {
        self.check_id = check_id
        self.category = category
        self.ok = ok
    }
}

public struct PublicDoctorSummary: Codable, Equatable, Sendable {
    public let checked_wall_s: Int64
    public let all_passed: Bool
    public let mac_loopback_ok: Bool
    public let checks: [PublicDoctorCheckView]
    public init(checked_wall_s: Int64, all_passed: Bool, mac_loopback_ok: Bool, checks: [PublicDoctorCheckView]) {
        self.checked_wall_s = checked_wall_s
        self.all_passed = all_passed
        self.mac_loopback_ok = mac_loopback_ok
        self.checks = checks
    }
}

public struct PublicSettlementView: Codable, Equatable, Sendable {
    public let cooldown_remaining_s: UInt64?
    public let awaiting_balance_refresh: Bool
    public let pending_command_count: UInt32
    public init(cooldown_remaining_s: UInt64?, awaiting_balance_refresh: Bool, pending_command_count: UInt32) {
        self.cooldown_remaining_s = cooldown_remaining_s
        self.awaiting_balance_refresh = awaiting_balance_refresh
        self.pending_command_count = pending_command_count
    }

    private enum CodingKeys: String, CodingKey {
        case cooldown_remaining_s, awaiting_balance_refresh, pending_command_count
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(cooldown_remaining_s, forKey: .cooldown_remaining_s)
        try container.encode(awaiting_balance_refresh, forKey: .awaiting_balance_refresh)
        try container.encode(pending_command_count, forKey: .pending_command_count)
    }
}

public struct PublicServiceView: Codable, Equatable, Sendable {
    public let service_id: String
    public let ok: Bool
    public let checked_wall_s: Int64
    public init(service_id: String, ok: Bool, checked_wall_s: Int64) {
        self.service_id = service_id
        self.ok = ok
        self.checked_wall_s = checked_wall_s
    }
}

public struct PublicColabServiceView: Codable, Equatable, Sendable {
    public let colaboratory_enabled: Bool
    public let notebook_enabled: Bool
    public let billing_budgets_enabled: Bool
    public let colab_cli_installed: Bool
    public let checked_wall_s: Int64?
    public init(colaboratory_enabled: Bool, notebook_enabled: Bool, billing_budgets_enabled: Bool, colab_cli_installed: Bool, checked_wall_s: Int64?) {
        self.colaboratory_enabled = colaboratory_enabled
        self.notebook_enabled = notebook_enabled
        self.billing_budgets_enabled = billing_budgets_enabled
        self.colab_cli_installed = colab_cli_installed
        self.checked_wall_s = checked_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case colaboratory_enabled, notebook_enabled, billing_budgets_enabled, colab_cli_installed, checked_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(colaboratory_enabled, forKey: .colaboratory_enabled)
        try container.encode(notebook_enabled, forKey: .notebook_enabled)
        try container.encode(billing_budgets_enabled, forKey: .billing_budgets_enabled)
        try container.encode(colab_cli_installed, forKey: .colab_cli_installed)
        try container.encode(checked_wall_s, forKey: .checked_wall_s)
    }
}

public struct PublicAuditSummary: Codable, Equatable, Sendable {
    public let event_count: UInt32
    public let attention_count: UInt32
    public let latest_event_id: Int64?
    public let latest_wall_s: Int64?
    public init(event_count: UInt32, attention_count: UInt32, latest_event_id: Int64?, latest_wall_s: Int64?) {
        self.event_count = event_count
        self.attention_count = attention_count
        self.latest_event_id = latest_event_id
        self.latest_wall_s = latest_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case event_count, attention_count, latest_event_id, latest_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(event_count, forKey: .event_count)
        try container.encode(attention_count, forKey: .attention_count)
        try container.encode(latest_event_id, forKey: .latest_event_id)
        try container.encode(latest_wall_s, forKey: .latest_wall_s)
    }
}

public struct RuntimeLeaseV4View: Codable, Equatable, Sendable {
    public let lease_id: String
    public let profile_id: String
    public let owner_id: String
    public let lane: LaneKind?
    public let hardware_key: String
    public let workload: WorkloadProfile
    public let state: LeaseState
    public let sleep_policy: SleepPolicy
    public let rate_max_mcu_h: Int64
    public let reserved_mcu: Int64
    public let ttl_s: UInt64
    public let tail_s: UInt64
    public let created_wall_s: Int64
    public let deadline_wall_s: Int64?
    public let stop_requested_wall_s: Int64?
    public let release_confirmed_wall_s: Int64?
    public let quarantined: Bool
    public let verified_subject_id: String?
    public let runtime_id: String?
    public let image_version: String?
    public let job_label: String
    public init(lease_id: String, profile_id: String, owner_id: String, lane: LaneKind?, hardware_key: String, workload: WorkloadProfile, state: LeaseState, sleep_policy: SleepPolicy, rate_max_mcu_h: Int64, reserved_mcu: Int64, ttl_s: UInt64, tail_s: UInt64, created_wall_s: Int64, deadline_wall_s: Int64?, stop_requested_wall_s: Int64?, release_confirmed_wall_s: Int64?, quarantined: Bool, verified_subject_id: String?, runtime_id: String?, image_version: String?, job_label: String) {
        self.lease_id = lease_id
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.lane = lane
        self.hardware_key = hardware_key
        self.workload = workload
        self.state = state
        self.sleep_policy = sleep_policy
        self.rate_max_mcu_h = rate_max_mcu_h
        self.reserved_mcu = reserved_mcu
        self.ttl_s = ttl_s
        self.tail_s = tail_s
        self.created_wall_s = created_wall_s
        self.deadline_wall_s = deadline_wall_s
        self.stop_requested_wall_s = stop_requested_wall_s
        self.release_confirmed_wall_s = release_confirmed_wall_s
        self.quarantined = quarantined
        self.verified_subject_id = verified_subject_id
        self.runtime_id = runtime_id
        self.image_version = image_version
        self.job_label = job_label
    }

    private enum CodingKeys: String, CodingKey {
        case lease_id, profile_id, owner_id, lane, hardware_key, workload, state, sleep_policy, rate_max_mcu_h, reserved_mcu, ttl_s, tail_s, created_wall_s, deadline_wall_s, stop_requested_wall_s, release_confirmed_wall_s, quarantined, verified_subject_id, runtime_id, image_version, job_label
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(lease_id, forKey: .lease_id)
        try container.encode(profile_id, forKey: .profile_id)
        try container.encode(owner_id, forKey: .owner_id)
        try container.encode(lane, forKey: .lane)
        try container.encode(hardware_key, forKey: .hardware_key)
        try container.encode(workload, forKey: .workload)
        try container.encode(state, forKey: .state)
        try container.encode(sleep_policy, forKey: .sleep_policy)
        try container.encode(rate_max_mcu_h, forKey: .rate_max_mcu_h)
        try container.encode(reserved_mcu, forKey: .reserved_mcu)
        try container.encode(ttl_s, forKey: .ttl_s)
        try container.encode(tail_s, forKey: .tail_s)
        try container.encode(created_wall_s, forKey: .created_wall_s)
        try container.encode(deadline_wall_s, forKey: .deadline_wall_s)
        try container.encode(stop_requested_wall_s, forKey: .stop_requested_wall_s)
        try container.encode(release_confirmed_wall_s, forKey: .release_confirmed_wall_s)
        try container.encode(quarantined, forKey: .quarantined)
        try container.encode(verified_subject_id, forKey: .verified_subject_id)
        try container.encode(runtime_id, forKey: .runtime_id)
        try container.encode(image_version, forKey: .image_version)
        try container.encode(job_label, forKey: .job_label)
    }
}

public struct StopStageEventView: Codable, Equatable, Sendable {
    public let stage: StopStage
    public let wall_s: Int64
    public init(stage: StopStage, wall_s: Int64) {
        self.stage = stage
        self.wall_s = wall_s
    }
}

public struct StopTimelineView: Codable, Equatable, Sendable {
    public let lease_id: String
    public let events: [StopStageEventView]
    public let provider_acceptance_not_observed: Bool
    public let attempts: UInt32
    public let manual_action_required: Bool
    public let cooldown_remaining_s: UInt64?
    public init(lease_id: String, events: [StopStageEventView], provider_acceptance_not_observed: Bool, attempts: UInt32, manual_action_required: Bool, cooldown_remaining_s: UInt64?) {
        self.lease_id = lease_id
        self.events = events
        self.provider_acceptance_not_observed = provider_acceptance_not_observed
        self.attempts = attempts
        self.manual_action_required = manual_action_required
        self.cooldown_remaining_s = cooldown_remaining_s
    }

    private enum CodingKeys: String, CodingKey {
        case lease_id, events, provider_acceptance_not_observed, attempts, manual_action_required, cooldown_remaining_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(lease_id, forKey: .lease_id)
        try container.encode(events, forKey: .events)
        try container.encode(provider_acceptance_not_observed, forKey: .provider_acceptance_not_observed)
        try container.encode(attempts, forKey: .attempts)
        try container.encode(manual_action_required, forKey: .manual_action_required)
        try container.encode(cooldown_remaining_s, forKey: .cooldown_remaining_s)
    }
}

public struct SettlementRecordView: Codable, Equatable, Sendable {
    public let settlement_id: String
    public let lease_id: String
    public let profile_id: String
    public let owner_id: String
    public let reserved_mcu: Int64
    public let estimated_mcu: Int64
    public let observed_delta_mcu: Int64?
    public let settled_mcu: Int64
    public let unresolved_mcu: Int64
    public let unattributed_mcu: Int64
    public let resolved_wall_s: Int64?
    public init(settlement_id: String, lease_id: String, profile_id: String, owner_id: String, reserved_mcu: Int64, estimated_mcu: Int64, observed_delta_mcu: Int64?, settled_mcu: Int64, unresolved_mcu: Int64, unattributed_mcu: Int64, resolved_wall_s: Int64?) {
        self.settlement_id = settlement_id
        self.lease_id = lease_id
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.reserved_mcu = reserved_mcu
        self.estimated_mcu = estimated_mcu
        self.observed_delta_mcu = observed_delta_mcu
        self.settled_mcu = settled_mcu
        self.unresolved_mcu = unresolved_mcu
        self.unattributed_mcu = unattributed_mcu
        self.resolved_wall_s = resolved_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case settlement_id, lease_id, profile_id, owner_id, reserved_mcu, estimated_mcu, observed_delta_mcu, settled_mcu, unresolved_mcu, unattributed_mcu, resolved_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(settlement_id, forKey: .settlement_id)
        try container.encode(lease_id, forKey: .lease_id)
        try container.encode(profile_id, forKey: .profile_id)
        try container.encode(owner_id, forKey: .owner_id)
        try container.encode(reserved_mcu, forKey: .reserved_mcu)
        try container.encode(estimated_mcu, forKey: .estimated_mcu)
        try container.encode(observed_delta_mcu, forKey: .observed_delta_mcu)
        try container.encode(settled_mcu, forKey: .settled_mcu)
        try container.encode(unresolved_mcu, forKey: .unresolved_mcu)
        try container.encode(unattributed_mcu, forKey: .unattributed_mcu)
        try container.encode(resolved_wall_s, forKey: .resolved_wall_s)
    }
}

public struct OwnerMonthlyUsageView: Codable, Equatable, Sendable {
    public let owner_id: String
    public let month: String
    public let colab_settled_mcu: Int64
    public let colab_reserved_mcu: Int64
    public let colab_unresolved_mcu: Int64
    public let colab_limit_mcu: Int64
    public let colab_remaining_mcu: Int64
    public init(owner_id: String, month: String, colab_settled_mcu: Int64, colab_reserved_mcu: Int64, colab_unresolved_mcu: Int64, colab_limit_mcu: Int64, colab_remaining_mcu: Int64) {
        self.owner_id = owner_id
        self.month = month
        self.colab_settled_mcu = colab_settled_mcu
        self.colab_reserved_mcu = colab_reserved_mcu
        self.colab_unresolved_mcu = colab_unresolved_mcu
        self.colab_limit_mcu = colab_limit_mcu
        self.colab_remaining_mcu = colab_remaining_mcu
    }
}

public struct HardwareCatalogItemView: Codable, Equatable, Sendable {
    public let hardware_key: String
    public let lane: LaneKind?
    public let eligible: Bool
    public let allocatable: Bool
    public let calibrated_rate_mcu_h: Int64?
    public let observed_vram_mb: UInt64?
    public let rate_observed_wall_s: Int64?
    public init(hardware_key: String, lane: LaneKind?, eligible: Bool, allocatable: Bool, calibrated_rate_mcu_h: Int64?, observed_vram_mb: UInt64?, rate_observed_wall_s: Int64?) {
        self.hardware_key = hardware_key
        self.lane = lane
        self.eligible = eligible
        self.allocatable = allocatable
        self.calibrated_rate_mcu_h = calibrated_rate_mcu_h
        self.observed_vram_mb = observed_vram_mb
        self.rate_observed_wall_s = rate_observed_wall_s
    }

    private enum CodingKeys: String, CodingKey {
        case hardware_key, lane, eligible, allocatable, calibrated_rate_mcu_h, observed_vram_mb, rate_observed_wall_s
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(hardware_key, forKey: .hardware_key)
        try container.encode(lane, forKey: .lane)
        try container.encode(eligible, forKey: .eligible)
        try container.encode(allocatable, forKey: .allocatable)
        try container.encode(calibrated_rate_mcu_h, forKey: .calibrated_rate_mcu_h)
        try container.encode(observed_vram_mb, forKey: .observed_vram_mb)
        try container.encode(rate_observed_wall_s, forKey: .rate_observed_wall_s)
    }
}

public struct ApprovalSummaryView: Codable, Equatable, Sendable {
    public let approval_id: String
    public let kind: ApprovalKind
    public let profile_id: String
    public let owner_id: String
    public let hardware_key: String
    public let max_ttl_s: UInt64
    public let max_reservation_mcu: Int64
    public let expires_wall_s: Int64
    public let consumed_by_lease_id: String?
    public let diagnostic_sha256: String?
    public init(approval_id: String, kind: ApprovalKind, profile_id: String, owner_id: String, hardware_key: String, max_ttl_s: UInt64, max_reservation_mcu: Int64, expires_wall_s: Int64, consumed_by_lease_id: String?, diagnostic_sha256: String? = nil) {
        self.approval_id = approval_id
        self.kind = kind
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.hardware_key = hardware_key
        self.max_ttl_s = max_ttl_s
        self.max_reservation_mcu = max_reservation_mcu
        self.expires_wall_s = expires_wall_s
        self.consumed_by_lease_id = consumed_by_lease_id
        self.diagnostic_sha256 = diagnostic_sha256
    }

    private enum CodingKeys: String, CodingKey {
        case approval_id, kind, profile_id, owner_id, hardware_key, max_ttl_s, max_reservation_mcu, expires_wall_s, consumed_by_lease_id, diagnostic_sha256
    }

    public init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        approval_id = try container.decode(String.self, forKey: .approval_id)
        kind = try container.decode(ApprovalKind.self, forKey: .kind)
        profile_id = try container.decode(String.self, forKey: .profile_id)
        owner_id = try container.decode(String.self, forKey: .owner_id)
        hardware_key = try container.decode(String.self, forKey: .hardware_key)
        max_ttl_s = try container.decode(UInt64.self, forKey: .max_ttl_s)
        max_reservation_mcu = try container.decode(Int64.self, forKey: .max_reservation_mcu)
        expires_wall_s = try container.decode(Int64.self, forKey: .expires_wall_s)
        consumed_by_lease_id = try container.decodeIfPresent(String.self, forKey: .consumed_by_lease_id)
        diagnostic_sha256 = try container.decodeIfPresent(String.self, forKey: .diagnostic_sha256)
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(approval_id, forKey: .approval_id)
        try container.encode(kind, forKey: .kind)
        try container.encode(profile_id, forKey: .profile_id)
        try container.encode(owner_id, forKey: .owner_id)
        try container.encode(hardware_key, forKey: .hardware_key)
        try container.encode(max_ttl_s, forKey: .max_ttl_s)
        try container.encode(max_reservation_mcu, forKey: .max_reservation_mcu)
        try container.encode(expires_wall_s, forKey: .expires_wall_s)
        try container.encode(consumed_by_lease_id, forKey: .consumed_by_lease_id)
        try container.encodeIfPresent(diagnostic_sha256, forKey: .diagnostic_sha256)
    }
}

public struct RuntimeConnectionView: Codable, Equatable, Sendable {
    public let loopback_url: String
    public let local_session_id: String
    public init(loopback_url: String, local_session_id: String) {
        self.loopback_url = loopback_url
        self.local_session_id = local_session_id
    }
}

public struct HumanAuthProof: Codable, Equatable, Sendable {
    public let policy_nonce: String
    public let canonical_request_sha256: String
    public let authenticated_wall_s: Int64
    public let biometry_or_passcode: String
    public init(policy_nonce: String, canonical_request_sha256: String, authenticated_wall_s: Int64, biometry_or_passcode: String) {
        self.policy_nonce = policy_nonce
        self.canonical_request_sha256 = canonical_request_sha256
        self.authenticated_wall_s = authenticated_wall_s
        self.biometry_or_passcode = biometry_or_passcode
    }
}

public struct PublicIpcEnvelope: Codable, Equatable, Sendable {
    public let protocol_version: UInt32
    public let idempotency_key: String
    public let caller: String
    public let human_auth: HumanAuthProof?
    public let request: PublicIpcRequest
    public init(protocol_version: UInt32, idempotency_key: String, caller: String, human_auth: HumanAuthProof?, request: PublicIpcRequest) {
        self.protocol_version = protocol_version
        self.idempotency_key = idempotency_key
        self.caller = caller
        self.human_auth = human_auth
        self.request = request
    }

    private enum CodingKeys: String, CodingKey {
        case protocol_version, idempotency_key, caller, human_auth, request
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(protocol_version, forKey: .protocol_version)
        try container.encode(idempotency_key, forKey: .idempotency_key)
        try container.encode(caller, forKey: .caller)
        try container.encode(human_auth, forKey: .human_auth)
        try container.encode(request, forKey: .request)
    }
}

public struct RuntimeApprovalRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public let owner_id: String
    public let hardware_key: String
    public let workload: WorkloadProfile
    public let sleep_policy: SleepPolicy
    public let max_ttl_s: UInt64
    public let max_reservation_mcu: Int64
    public let expires_wall_s: Int64
    public init(profile_id: String, owner_id: String, hardware_key: String, workload: WorkloadProfile, sleep_policy: SleepPolicy, max_ttl_s: UInt64, max_reservation_mcu: Int64, expires_wall_s: Int64) {
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.hardware_key = hardware_key
        self.workload = workload
        self.sleep_policy = sleep_policy
        self.max_ttl_s = max_ttl_s
        self.max_reservation_mcu = max_reservation_mcu
        self.expires_wall_s = expires_wall_s
    }
}

public struct CalibrationApprovalRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public let owner_id: String
    public let hardware_key: String
    public let diagnostic_sha256: String
    public let max_ttl_s: UInt64
    public let max_reservation_mcu: Int64
    public let expires_wall_s: Int64
    public init(profile_id: String, owner_id: String, hardware_key: String, diagnostic_sha256: String, max_ttl_s: UInt64, max_reservation_mcu: Int64, expires_wall_s: Int64) {
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.hardware_key = hardware_key
        self.diagnostic_sha256 = diagnostic_sha256
        self.max_ttl_s = max_ttl_s
        self.max_reservation_mcu = max_reservation_mcu
        self.expires_wall_s = expires_wall_s
    }
}

public struct RuntimeLeaseRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public let owner_id: String
    public let hardware_key: String
    public let workload: WorkloadProfile
    public let sleep_policy: SleepPolicy
    public let ttl_s: UInt64
    public let tail_s: UInt64?
    public let job_label: String
    public let approval_id: String?
    public let replacing_lease_id: String?
    public init(profile_id: String, owner_id: String, hardware_key: String, workload: WorkloadProfile, sleep_policy: SleepPolicy, ttl_s: UInt64, tail_s: UInt64?, job_label: String, approval_id: String?, replacing_lease_id: String?) {
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.hardware_key = hardware_key
        self.workload = workload
        self.sleep_policy = sleep_policy
        self.ttl_s = ttl_s
        self.tail_s = tail_s
        self.job_label = job_label
        self.approval_id = approval_id
        self.replacing_lease_id = replacing_lease_id
    }
}

public extension AccountProfileView {
    /// `LSC` with short code `LSC` reads `LSC`, not `LSC (LSC)`.
    var repeatsShortCode: Bool {
        alias.caseInsensitiveCompare(shortCode) == .orderedSame
    }

    var displayLabel: String {
        repeatsShortCode ? alias : "\(alias) (\(shortCode))"
    }
}

public struct AccountUpsertRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public let alias: String
    public let short_code: String
    public let colab_auth: String
    public let keychain_service: String
    public let keychain_account: String
    public let gcp_project_id: String?
    public let bq_billing_table: String?
    public let gcloud_config: String?
    public let adc_credentials_path: String?
    public let enabled: Bool
    public init(profile_id: String, alias: String, short_code: String, colab_auth: String, keychain_service: String, keychain_account: String, gcp_project_id: String?, bq_billing_table: String?, gcloud_config: String?, adc_credentials_path: String?, enabled: Bool) {
        self.profile_id = profile_id
        self.alias = alias
        self.short_code = short_code
        self.colab_auth = colab_auth
        self.keychain_service = keychain_service
        self.keychain_account = keychain_account
        self.gcp_project_id = gcp_project_id
        self.bq_billing_table = bq_billing_table
        self.gcloud_config = gcloud_config
        self.adc_credentials_path = adc_credentials_path
        self.enabled = enabled
    }
}
public struct StopSelectedRequest: Codable, Equatable, Sendable {
    public let lease_ids: [String]
    public let reason: String
    public init(lease_ids: [String], reason: String) {
        self.lease_ids = lease_ids
        self.reason = reason
    }
}

public struct StopAllConfirmedRequest: Codable, Equatable, Sendable {
    public let expected_lease_ids: [String]
    public let reason: String
    public init(expected_lease_ids: [String], reason: String) {
        self.expected_lease_ids = expected_lease_ids
        self.reason = reason
    }
}

public struct DisconnectRequest: Codable, Equatable, Sendable {
    public let lease_id: String
    public let connection_id: String?
    public init(lease_id: String, connection_id: String?) {
        self.lease_id = lease_id
        self.connection_id = connection_id
    }
}

public struct StartCalibrationRequest: Codable, Equatable, Sendable {
    public let approval_id: String
    public let profile_id: String
    public let ttl_s: UInt64
    public let diagnostic_sha256: String
    public init(approval_id: String, profile_id: String, ttl_s: UInt64, diagnostic_sha256: String) {
        self.approval_id = approval_id
        self.profile_id = profile_id
        self.ttl_s = ttl_s
        self.diagnostic_sha256 = diagnostic_sha256
    }
}

public struct ClearReconciliationRequest: Codable, Equatable, Sendable {
    public let note: String
    public init(note: String) {
        self.note = note
    }
}

public struct ConfirmAmbiguousAbsentRequest: Codable, Equatable, Sendable {
    public let lease_id: String
    public let note: String
    public init(lease_id: String, note: String) {
        self.lease_id = lease_id
        self.note = note
    }
}

public struct ClearUnresolvedHoldRequest: Codable, Equatable, Sendable {
    public let settlement_id: String
    public let note: String
    public init(settlement_id: String, note: String) {
        self.settlement_id = settlement_id
        self.note = note
    }
}

public struct ConnectRuntimeRequest: Codable, Equatable, Sendable {
    public let lease_id: String
    public init(lease_id: String) {
        self.lease_id = lease_id
    }
}

public struct SetActiveAgyAccountRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public init(profile_id: String) {
        self.profile_id = profile_id
    }
}

public struct RecordGcpSpendRequest: Codable, Equatable, Sendable {
    public let account_id: String?
    public let owner_id: String
    public let project_id: String
    public let route: String
    public let cost_uusd: Int64
    public init(account_id: String?, owner_id: String, project_id: String, route: String, cost_uusd: Int64) {
        self.account_id = account_id
        self.owner_id = owner_id
        self.project_id = project_id
        self.route = route
        self.cost_uusd = cost_uusd
    }
}

public struct RecordFlowUsageRequest: Codable, Equatable, Sendable {
    public let owner_id: String
    public let video_delta: Int64
    public let music_delta: Int64
    public let note: String
    public init(owner_id: String, video_delta: Int64, music_delta: Int64, note: String) {
        self.owner_id = owner_id
        self.video_delta = video_delta
        self.music_delta = music_delta
        self.note = note
    }
}

public struct RefreshColabAccountRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public init(profile_id: String) {
        self.profile_id = profile_id
    }
}

public struct SubscribeRequest: Codable, Equatable, Sendable {
    public let since_seq: UInt64
    public init(since_seq: UInt64) {
        self.since_seq = since_seq
    }
}

public struct RunGateVerifiersRequest: Codable, Equatable, Sendable {
    public let profile_id: String
    public let gates: [String]
    public init(profile_id: String, gates: [String]) {
        self.profile_id = profile_id
        self.gates = gates
    }
}

public struct SearchRequest: Codable, Equatable, Sendable {
    public let query: String
    public let limit: UInt64
    public init(query: String, limit: UInt64) {
        self.query = query
        self.limit = limit
    }
}

private struct V4Key: CodingKey {
    var stringValue: String
    var intValue: Int? { nil }
    init?(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { return nil }
}

public enum PublicIpcRequest: Codable, Equatable, Sendable {
    case stopSelected(StopSelectedRequest)
    case stopAllConfirmed(StopAllConfirmedRequest)
    case disconnect(DisconnectRequest)
    case approveRuntime(RuntimeApprovalRequest)
    case approveCalibration(CalibrationApprovalRequest)
    case startCalibration(StartCalibrationRequest)
    case clearReconciliation(ClearReconciliationRequest)
    case confirmAmbiguousAbsent(ConfirmAmbiguousAbsentRequest)
    case clearUnresolvedHold(ClearUnresolvedHoldRequest)
    case upsertAccount(AccountUpsertRequest)
    case requestRuntime(RuntimeLeaseRequest)
    case connectRuntime(ConnectRuntimeRequest)
    case setActiveAgyAccount(SetActiveAgyAccountRequest)
    case recordGcpSpend(RecordGcpSpendRequest)
    case recordFlowUsage(RecordFlowUsageRequest)
    case triggerReconcile
    case syncTelemetry
    case syncTelemetryWait
    case refreshColab
    case refreshColabAccount(RefreshColabAccountRequest)
    case ping
    case getSnapshot
    case subscribe(SubscribeRequest)
    case runDoctor
    case runLocalProbes
    case runGateVerifiers(RunGateVerifiersRequest)
    case search(SearchRequest)
    case approveGceBuild(GceApprovalRequest)
    case requestGceBuild(GceLeaseRequest)
    case stopGceBuilds(StopGceBuildsRequest)
    case getGceStatus

    public init(from decoder: Decoder) throws {
        if let value = try? decoder.singleValueContainer().decode(String.self) {
            switch value {
            case "TriggerReconcile": self = .triggerReconcile
            case "SyncTelemetry": self = .syncTelemetry
            case "SyncTelemetryWait": self = .syncTelemetryWait
            case "RefreshColab": self = .refreshColab
            case "Ping": self = .ping
            case "GetSnapshot": self = .getSnapshot
            case "RunDoctor": self = .runDoctor
            case "RunLocalProbes": self = .runLocalProbes
            case "GetGceStatus": self = .getGceStatus
            default: throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "Unknown request"))
            }
            return
        }
        let container = try decoder.container(keyedBy: V4Key.self)
        guard container.allKeys.count == 1, let key = container.allKeys.first else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "Invalid request"))
        }
        switch key.stringValue {
        case "StopSelected": self = .stopSelected(try container.decode(StopSelectedRequest.self, forKey: key))
        case "StopAllConfirmed": self = .stopAllConfirmed(try container.decode(StopAllConfirmedRequest.self, forKey: key))
        case "Disconnect": self = .disconnect(try container.decode(DisconnectRequest.self, forKey: key))
        case "ApproveRuntime": self = .approveRuntime(try container.decode(RuntimeApprovalRequest.self, forKey: key))
        case "ApproveCalibration": self = .approveCalibration(try container.decode(CalibrationApprovalRequest.self, forKey: key))
        case "StartCalibration": self = .startCalibration(try container.decode(StartCalibrationRequest.self, forKey: key))
        case "ClearReconciliation": self = .clearReconciliation(try container.decode(ClearReconciliationRequest.self, forKey: key))
        case "ConfirmAmbiguousAbsent": self = .confirmAmbiguousAbsent(try container.decode(ConfirmAmbiguousAbsentRequest.self, forKey: key))
        case "ClearUnresolvedHold": self = .clearUnresolvedHold(try container.decode(ClearUnresolvedHoldRequest.self, forKey: key))
        case "UpsertAccount": self = .upsertAccount(try container.decode(AccountUpsertRequest.self, forKey: key))
        case "RequestRuntime": self = .requestRuntime(try container.decode(RuntimeLeaseRequest.self, forKey: key))
        case "ConnectRuntime": self = .connectRuntime(try container.decode(ConnectRuntimeRequest.self, forKey: key))
        case "SetActiveAgyAccount": self = .setActiveAgyAccount(try container.decode(SetActiveAgyAccountRequest.self, forKey: key))
        case "RecordGcpSpend": self = .recordGcpSpend(try container.decode(RecordGcpSpendRequest.self, forKey: key))
        case "RecordFlowUsage": self = .recordFlowUsage(try container.decode(RecordFlowUsageRequest.self, forKey: key))
        case "RefreshColabAccount": self = .refreshColabAccount(try container.decode(RefreshColabAccountRequest.self, forKey: key))
        case "Subscribe": self = .subscribe(try container.decode(SubscribeRequest.self, forKey: key))
        case "RunGateVerifiers": self = .runGateVerifiers(try container.decode(RunGateVerifiersRequest.self, forKey: key))
        case "Search": self = .search(try container.decode(SearchRequest.self, forKey: key))
        case "ApproveGceBuild": self = .approveGceBuild(try container.decode(GceApprovalRequest.self, forKey: key))
        case "RequestGceBuild": self = .requestGceBuild(try container.decode(GceLeaseRequest.self, forKey: key))
        case "StopGceBuilds": self = .stopGceBuilds(try container.decode(StopGceBuildsRequest.self, forKey: key))
        default: throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "Unknown request"))
        }
    }

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .stopSelected(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "StopSelected")!)
        case .stopAllConfirmed(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "StopAllConfirmed")!)
        case .disconnect(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "Disconnect")!)
        case .approveRuntime(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ApproveRuntime")!)
        case .approveCalibration(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ApproveCalibration")!)
        case .startCalibration(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "StartCalibration")!)
        case .clearReconciliation(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ClearReconciliation")!)
        case .confirmAmbiguousAbsent(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ConfirmAmbiguousAbsent")!)
        case .clearUnresolvedHold(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ClearUnresolvedHold")!)
        case .upsertAccount(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "UpsertAccount")!)
        case .requestRuntime(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RequestRuntime")!)
        case .connectRuntime(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ConnectRuntime")!)
        case .setActiveAgyAccount(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "SetActiveAgyAccount")!)
        case .recordGcpSpend(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RecordGcpSpend")!)
        case .recordFlowUsage(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RecordFlowUsage")!)
        case .triggerReconcile:
            var container = encoder.singleValueContainer()
            try container.encode("TriggerReconcile")
        case .syncTelemetry:
            var container = encoder.singleValueContainer()
            try container.encode("SyncTelemetry")
        case .syncTelemetryWait:
            var container = encoder.singleValueContainer()
            try container.encode("SyncTelemetryWait")
        case .refreshColab:
            var container = encoder.singleValueContainer()
            try container.encode("RefreshColab")
        case .refreshColabAccount(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RefreshColabAccount")!)
        case .ping:
            var container = encoder.singleValueContainer()
            try container.encode("Ping")
        case .getSnapshot:
            var container = encoder.singleValueContainer()
            try container.encode("GetSnapshot")
        case .subscribe(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "Subscribe")!)
        case .runDoctor:
            var container = encoder.singleValueContainer()
            try container.encode("RunDoctor")
        case .runLocalProbes:
            var container = encoder.singleValueContainer()
            try container.encode("RunLocalProbes")
        case .runGateVerifiers(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RunGateVerifiers")!)
        case .search(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "Search")!)
        case .approveGceBuild(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "ApproveGceBuild")!)
        case .requestGceBuild(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "RequestGceBuild")!)
        case .stopGceBuilds(let payload):
            var container = encoder.container(keyedBy: V4Key.self)
            try container.encode(payload, forKey: V4Key(stringValue: "StopGceBuilds")!)
        case .getGceStatus:
            var container = encoder.singleValueContainer()
            try container.encode("GetGceStatus")
        }
    }

    public func canonicalRequestHash() throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return SHA256.hash(data: try encoder.encode(self)).map { String(format: "%02x", $0) }.joined()
    }
}

// MARK: - GCE Phase 1 IPC v4 Models

public enum GceProvisioningModel: String, Codable, Equatable, Sendable {
    case standard = "Standard"
    case spot = "Spot"
}

public enum GceLeaseState: String, Codable, Equatable, Sendable {
    case reserved = "Reserved"
    case starting = "Starting"
    case running = "Running"
    case unknown = "Unknown"
    case stopRequested = "StopRequested"
    case releaseConfirmed = "ReleaseConfirmed"
    case settled = "Settled"
    case voided = "Voided"

    public var isTerminal: Bool { self == .settled || self == .voided }

    public var shortLabel: String {
        switch self {
        case .reserved: return "RESERVED"
        case .starting: return "STARTING"
        case .running: return "RUNNING"
        case .unknown: return "UNKNOWN"
        case .stopRequested: return "STOPPING"
        case .releaseConfirmed: return "REL_CONF"
        case .settled: return "SETTLED"
        case .voided: return "VOIDED"
        }
    }
}

public struct GceBuildSpec: Codable, Equatable, Sendable {
    public let profile_id: String
    public let owner_id: String
    public let project_id: String
    public let zone: String
    public let machine_type: String
    public let provisioning_model: GceProvisioningModel
    public let disk_size_gb: UInt32
    public let vm_image: String
    public let service_account: String
    public let network: String
    public let bootstrap_sha256: String
    public let bundle_gcs_uri: String
    public let bundle_generation: String
    public let bundle_sha256: String
    public let output_gcs_prefix: String
    public let sleep_policy: SleepPolicy

    public init(
        profile_id: String, owner_id: String, project_id: String, zone: String,
        machine_type: String, provisioning_model: GceProvisioningModel, disk_size_gb: UInt32,
        vm_image: String, service_account: String, network: String, bootstrap_sha256: String,
        bundle_gcs_uri: String, bundle_generation: String, bundle_sha256: String,
        output_gcs_prefix: String, sleep_policy: SleepPolicy
    ) {
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.project_id = project_id
        self.zone = zone
        self.machine_type = machine_type
        self.provisioning_model = provisioning_model
        self.disk_size_gb = disk_size_gb
        self.vm_image = vm_image
        self.service_account = service_account
        self.network = network
        self.bootstrap_sha256 = bootstrap_sha256
        self.bundle_gcs_uri = bundle_gcs_uri
        self.bundle_generation = bundle_generation
        self.bundle_sha256 = bundle_sha256
        self.output_gcs_prefix = output_gcs_prefix
        self.sleep_policy = sleep_policy
    }
}

public struct GceApprovalRequest: Codable, Equatable, Sendable {
    public let spec: GceBuildSpec
    public let max_ttl_s: UInt64
    public let max_reservation_uusd: Int64
    public let expires_wall_s: Int64

    public init(spec: GceBuildSpec, max_ttl_s: UInt64, max_reservation_uusd: Int64, expires_wall_s: Int64) {
        self.spec = spec
        self.max_ttl_s = max_ttl_s
        self.max_reservation_uusd = max_reservation_uusd
        self.expires_wall_s = expires_wall_s
    }
}

public struct GceLeaseRequest: Codable, Equatable, Sendable {
    public let spec: GceBuildSpec
    public let ttl_s: UInt64
    public let tail_s: UInt64?
    public let approval_id: String
    public let build_id: String

    public init(spec: GceBuildSpec, ttl_s: UInt64, tail_s: UInt64?, approval_id: String, build_id: String) {
        self.spec = spec
        self.ttl_s = ttl_s
        self.tail_s = tail_s
        self.approval_id = approval_id
        self.build_id = build_id
    }
}

public struct StopGceBuildsRequest: Codable, Equatable, Sendable {
    public let lease_ids: [String]
    public let reason: String

    public init(lease_ids: [String], reason: String) {
        self.lease_ids = lease_ids
        self.reason = reason
    }
}

public struct GceApprovalSummaryView: Codable, Equatable, Sendable, Identifiable {
    public var id: String { approval_id }
    public let approval_id: String
    public let profile_id: String
    public let owner_id: String
    public let project_id: String
    public let zone: String
    public let machine_type: String
    public let bundle_sha256: String
    public let bootstrap_sha256: String
    public let max_ttl_s: UInt64
    public let max_reservation_uusd: Int64
    public let expires_wall_s: Int64
    public let consumed_by_lease_id: String?

    public init(
        approval_id: String, profile_id: String, owner_id: String, project_id: String,
        zone: String, machine_type: String, bundle_sha256: String, bootstrap_sha256: String,
        max_ttl_s: UInt64, max_reservation_uusd: Int64, expires_wall_s: Int64,
        consumed_by_lease_id: String? = nil
    ) {
        self.approval_id = approval_id
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.project_id = project_id
        self.zone = zone
        self.machine_type = machine_type
        self.bundle_sha256 = bundle_sha256
        self.bootstrap_sha256 = bootstrap_sha256
        self.max_ttl_s = max_ttl_s
        self.max_reservation_uusd = max_reservation_uusd
        self.expires_wall_s = expires_wall_s
        self.consumed_by_lease_id = consumed_by_lease_id
    }
}

public struct GceLeaseView: Codable, Equatable, Sendable, Identifiable {
    public var id: String { lease_id }
    public let lease_id: String
    public let profile_id: String
    public let owner_id: String
    public let build_id: String
    public let instance_name: String
    public let numeric_instance_id: String?
    public let project_id: String
    public let zone: String
    public let machine_type: String
    public let disk_size_gb: UInt32
    public let state: GceLeaseState
    public let sleep_policy: SleepPolicy
    public let hourly_rate_uusd: Int64
    public let reserved_uusd: Int64
    public let settled_uusd: Int64?
    public let ttl_s: UInt64
    public let tail_s: UInt64
    public let created_wall_s: Int64
    public let deadline_wall_s: Int64?
    public let stop_requested_wall_s: Int64?
    public let release_confirmed_wall_s: Int64?
    public let output_manifest_uri: String
    public let last_error: String?

    public init(
        lease_id: String, profile_id: String, owner_id: String, build_id: String,
        instance_name: String, numeric_instance_id: String? = nil, project_id: String,
        zone: String, machine_type: String, disk_size_gb: UInt32, state: GceLeaseState,
        sleep_policy: SleepPolicy, hourly_rate_uusd: Int64, reserved_uusd: Int64,
        settled_uusd: Int64? = nil, ttl_s: UInt64, tail_s: UInt64, created_wall_s: Int64,
        deadline_wall_s: Int64? = nil, stop_requested_wall_s: Int64? = nil,
        release_confirmed_wall_s: Int64? = nil, output_manifest_uri: String,
        last_error: String? = nil
    ) {
        self.lease_id = lease_id
        self.profile_id = profile_id
        self.owner_id = owner_id
        self.build_id = build_id
        self.instance_name = instance_name
        self.numeric_instance_id = numeric_instance_id
        self.project_id = project_id
        self.zone = zone
        self.machine_type = machine_type
        self.disk_size_gb = disk_size_gb
        self.state = state
        self.sleep_policy = sleep_policy
        self.hourly_rate_uusd = hourly_rate_uusd
        self.reserved_uusd = reserved_uusd
        self.settled_uusd = settled_uusd
        self.ttl_s = ttl_s
        self.tail_s = tail_s
        self.created_wall_s = created_wall_s
        self.deadline_wall_s = deadline_wall_s
        self.stop_requested_wall_s = stop_requested_wall_s
        self.release_confirmed_wall_s = release_confirmed_wall_s
        self.output_manifest_uri = output_manifest_uri
        self.last_error = last_error
    }
}

public struct GceStatusView: Codable, Equatable, Sendable {
    public let gce_leases: [GceLeaseView]
    public let pending_gce_approvals: [GceApprovalSummaryView]
    public let open_count: Int

    public init(
        gce_leases: [GceLeaseView], pending_gce_approvals: [GceApprovalSummaryView],
        open_count: Int
    ) {
        self.gce_leases = gce_leases
        self.pending_gce_approvals = pending_gce_approvals
        self.open_count = open_count
    }
}

public struct GceAdmissionDecision: Decodable, Equatable, Sendable {
    public let allowed: Bool
    public let hourly_rate_uusd: Int64
    public let reserved_uusd: Int64
    public let projected_monthly_uusd: Int64
    public let projected_hourly_uusd: Int64
}

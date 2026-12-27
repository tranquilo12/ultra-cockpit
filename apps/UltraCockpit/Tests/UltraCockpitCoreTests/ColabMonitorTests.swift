import XCTest
@testable import UltraCockpitCore

final class ColabMonitorTests: XCTestCase {
    private func fixture(issue: String? = nil, source: String = "oauth", stale: Bool = false) throws -> ColabMonitor {
        let account = String(repeating: "b", count: 64)
        let reading: [String: Any] = [
            "balance_mcu": 742500, "rate_mcu_h": 12880,
            "active_assignments": 1, "observed_wall_s": 100
        ]
        var check: [String: Any] = [
            "checked_wall_s": 100, "auth": source, "account_id": account, "stage": "usage",
            "inventory": [
                "tier": "PRO_PLUS",
                "runtimes": [["name": "runtimes/r-123", "hardware": "GPU A100 HIGHMEM"]],
                "eligible": ["TPU v6e-1"]
            ]
        ]
        if let issue { check["issue"] = issue } else { check["reading"] = reading }
        let data: [String: Any] = [
            "check": check, "history_account_id": account, "history": [reading],
            "manual": ["observed_wall_s": 10, "balance_mcu": 900000],
            "stale": stale, "storage_error": false, "max_age_s": 900,
            "local_reserved_mcu": 0, "pending_mcu": 0, "estimated_minutes": 3086
        ]
        return try JSONDecoder().decode(ColabMonitor.self, from: JSONSerialization.data(withJSONObject: data))
    }

    func testUnitsFormatsSignedValues() {
        let cases: [(Int64, String)] = [
            (0, "0.00"), (1_400_000, "1400.00"), (1_500, "1.50"),
            (5, "0.005"), (-5, "-0.005"), (-250, "-0.25"),
            (-1_500, "-1.50"), (-1_005, "-1.005"),
            (Int64.min, "-9223372036854775.808")
        ]
        for (input, expected) in cases {
            XCTAssertEqual(ColabMonitor.units(input), expected)
        }
    }

    func testAccountAndLocalValuesRemainDistinct() throws {
        let monitor = try fixture()
        XCTAssertEqual(monitor.connection(at: 101, connected: true), "Connected · OAuth")
        XCTAssertEqual(monitor.current(at: 101, connected: true)?.balanceMcu, 742500)
        XCTAssertEqual(monitor.check?.inventory.runtimes?.first?.name, "runtimes/r-123")
        XCTAssertEqual(monitor.manual?.balanceMcu, 900000)
        XCTAssertEqual(monitor.check?.inventory.tierLabel, "Colab Pro+")
        XCTAssertEqual(monitor.check?.reading?.assignmentLabel, "1 assignment")
        XCTAssertEqual(monitor.forecast(at: 101, connected: true), "51 h 26 min")
        XCTAssertEqual(ColabMonitor.units(742500), "742.50")
        XCTAssertEqual(ColabMonitor.units(12880), "12.88")
        XCTAssertEqual(ColabMonitor.units(9), "0.009")
    }

    func testOfflineStaleOrFutureReadingNeverGivesAForecast() throws {
        let monitor = try fixture()
        XCTAssertNil(monitor.forecast(at: 101, connected: false))
        XCTAssertNil(monitor.forecast(at: 99, connected: true))
        XCTAssertNil(monitor.forecast(at: 1001, connected: true))
        XCTAssertNil(try fixture(stale: true).forecast(at: 100, connected: true))
    }

    func testProviderTierNamesFitTheCompactPanel() throws {
        for (tier, label) in [
            ("SUBSCRIPTION_TIER_PRO_PLUS", "Colab Pro+"),
            ("SUBSCRIPTION_TIER_PRO", "Colab Pro"),
            ("SUBSCRIPTION_TIER_FREE", "Colab Free"),
            ("SUBSCRIPTION_TIER_UNSPECIFIED", "Tier unknown"),
            ("FUTURE_PLAN", "FUTURE PLAN")
        ] {
            let data = try JSONEncoder().encode(["tier": tier])
            XCTAssertEqual(try JSONDecoder().decode(ColabInventory.self, from: data).tierLabel, label)
        }
    }

    func testHardwareConfigurationsAndRuntimeCountsStaySeparate() throws {
        let data = Data(#"{"runtimes":[],"eligible":["CPU HIGHMEM","CPU STANDARD","GPU A100 HIGHMEM","GPU A100 STANDARD","GPU T4 STANDARD","TPU V6E1 STANDARD","GPU NEW CUSTOM"]}"#.utf8)
        let inventory = try JSONDecoder().decode(ColabInventory.self, from: data)
        XCTAssertEqual(inventory.summary, "0 runtimes listed · 7 eligible configurations")
        let options = ColabHardware(try XCTUnwrap(inventory.eligible))
        XCTAssertEqual(options.models, ["CPU", "GPU A100", "GPU T4", "TPU V6E1"])
        XCTAssertEqual(options.highMemory, ["CPU", "GPU A100"])
        XCTAssertEqual(options.other, ["GPU NEW CUSTOM"])
        XCTAssertEqual(inventory.hardwareLines, [
            "Standard · CPU, GPU A100, GPU T4, TPU V6E1",
            "High memory · CPU, GPU A100", "GPU NEW CUSTOM"
        ])
        XCTAssertEqual(try fixture().check?.inventory.summary, "1 runtime listed · 1 eligible configuration")
        let missing = try JSONDecoder().decode(ColabInventory.self, from: Data("{}".utf8))
        XCTAssertEqual(missing.summary, "Runtime list unknown · Eligibility unknown")
        XCTAssertTrue(missing.hardwareLines.isEmpty)
    }

    func testErrorsKeepHistoryAndNameCredentialSource() throws {
        XCTAssertEqual(ColabCheck.reason("service_disabled"), "Colab API disabled for this project")
        XCTAssertEqual(ColabCheck.reason("project_unavailable"), "Check the Google Cloud project")
        for (source, issue, expected) in [
            ("oauth", "credentials_missing", "OAuth · usage · Sign-in required"),
            ("adc", "rejected", "ADC · usage · Google rejected the credential"),
            ("adc", "permission", "ADC · usage · Permission denied"),
            ("oauth", "timeout", "OAuth · usage · Request timed out")
        ] {
            let monitor = try fixture(issue: issue, source: source)
            XCTAssertEqual(monitor.connection(at: 102, connected: true), expected)
            XCTAssertNil(monitor.current(at: 102, connected: true))
            XCTAssertNil(monitor.forecast(at: 102, connected: true))
            XCTAssertEqual(monitor.history.first?.observedWallS, 100)
        }
    }
}

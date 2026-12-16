"""Exercise the installed CLI code with synthetic credentials and an offline transport."""
import importlib.util
import json
from pathlib import Path
import socket
import unittest
from unittest.mock import Mock, patch

import requests
from google.auth.exceptions import RefreshError

spec = importlib.util.spec_from_file_location("observer", Path(__file__).with_name("colab_observe.py"))
observer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(observer)

GPU = {"variant": "VARIANT_GPU", "accelerator": "A100", "shape": "SHAPE_HIGHMEM"}
TPU = {"variant": "VARIANT_TPU", "accelerator": "v6e-1"}


class FakeTransport:
    def __init__(self):
        self.calls = []
        self.options = {}
        self.answers = {
            observer.IDENTITY: {"sub": "private-user", "email": "private-user@example.invalid"},
            observer.USAGE: {"currentBalance": 742.5, "consumptionRateHourly": 12.88, "assignmentsCount": 1},
            observer.PUBLIC + "subscription": {"tier": "SUBSCRIPTION_TIER_PRO_PLUS"},
            observer.PUBLIC + "runtimes": {"runtimes": [
                {"name": "runtimes/r-123", "runtimeSpec": GPU, "proxyToken": "private-token"}]},
            observer.PUBLIC + "runtimespecs": {"runtimeSpecs": [
                {"key": GPU, "eligible": False}, {"key": TPU, "eligible": True}]},
        }

    def request(self, method, url, **kwargs):
        self.calls.append((method, url))
        self.options[url] = kwargs
        value = self.answers[url]
        if callable(value):
            value = value()
        if isinstance(value, Exception):
            raise value
        response = requests.Response()
        if isinstance(value, tuple):
            response.status_code, value = value
        else:
            response.status_code = value if isinstance(value, int) else 200
        response.request = requests.Request(method, url).prepare()
        response._content = json.dumps(value).encode()
        return response


class ObservationTests(unittest.TestCase):
    def setUp(self):
        self.transport = FakeTransport()
        project = patch.dict(observer.os.environ, {"ULTRA_GCP_PROJECT": "research-lab"})
        project.start()
        self.addCleanup(project.stop)

    def test_refresh_is_bounded_and_ignores_proxy_environment(self):
        fake = Mock(valid=False)
        captured = {}
        def refresh(req):
            captured["trust_env"] = req.session.trust_env
            with patch.object(req.session, "send", return_value=Mock(status_code=200, content=b"", headers={})) as send:
                req(url="https://example.invalid", method="POST", timeout=120)
                captured["timeout"] = send.call_args.kwargs["timeout"]
        fake.refresh.side_effect = refresh
        with patch.object(observer, "read_credentials", return_value=fake), \
             patch("google.auth.transport.requests.AuthorizedSession") as authorized:
            authorized.return_value.__enter__.return_value = self.transport
            observer.main("adc")
        fake.refresh.assert_called_once()
        self.assertFalse(captured["trust_env"])
        self.assertEqual(captured["timeout"], (3, 8))

    def test_raw_values_and_timings(self):
        self.transport.answers[observer.USAGE] = {"currentBalance": 742.5019, "consumptionRateHourly": 12.8811, "assignmentsCount": 1}
        result = observer.observe(self.transport)
        self.assertEqual(result["usage_raw"], {"balance_cu": 742.5019, "rate_cu_h": 12.8811, "assignments": 1})
        self.assertTrue(result["timings_ms"])
        self.assertTrue(all(type(v) is int and v >= 0 for v in result["timings_ms"].values()))
        self.assertNotIn("private-", json.dumps(result["timings_ms"]))

    def test_invalid_raw_values(self):
        for field in ("paid_compute_units_balance", "consumption_rate_hourly", "assignments_count"):
            for value in (float("nan"), float("inf"), -1, True):
                info = Mock(paid_compute_units_balance=1, consumption_rate_hourly=1, assignments_count=1)
                setattr(info, field, value)
                with patch("colab_cli.client.Client.get_consumption_user_info", return_value=info):
                    self.assertEqual(observer.observe(self.transport).get("issue"), "invalid_reading", (field, value))
        info = Mock(paid_compute_units_balance=1, consumption_rate_hourly=1, assignments_count=1.5)
        with patch("colab_cli.client.Client.get_consumption_user_info", return_value=info):
            self.assertEqual(observer.observe(self.transport).get("issue"), "invalid_reading")

    def test_quota_project_only_on_public_inventory(self):
        observer.observe(self.transport)
        for url in self.transport.answers:
            options = self.transport.options[url]
            self.assertFalse(options["allow_redirects"])
            actual = options.get("headers", {}).get("X-Goog-User-Project")
            self.assertEqual(actual, "research-lab" if url.startswith(observer.PUBLIC) else None)
        options = self.transport.options[observer.PUBLIC + "runtimes"]
        self.assertEqual(options["params"], {"fields": "runtimes(name,runtimeSpec)"})

    def test_unknown_or_invalid_project_keeps_usage_and_skips_inventory(self):
        for project in ("", "bad\r\nInjected: value", "not a project"):
            with patch.dict(observer.os.environ, {"ULTRA_GCP_PROJECT": project}):
                transport = FakeTransport()
                report = observer.observe(transport)
                self.assertEqual(len(transport.calls), 2)
                self.assertIn("usage", report)
                self.assertEqual(report["inventory"]["eligibility_error"], "project_unavailable")

    def test_empty_google_list_is_valid_only_for_runtime_inventory(self):
        self.transport.answers[observer.PUBLIC + "runtimes"] = {}
        self.transport.answers[observer.USAGE] = {"currentBalance": 4, "consumptionRateHourly": 0}
        result = observer.observe(self.transport)
        self.assertEqual(result["inventory"].get("runtimes"), [])
        self.assertNotIn("usage", result)
        for invalid in (None, [], {"runtimes": None}, {"error": {}}, {"nextPageToken": "private-token"}):
            self.transport.answers[observer.PUBLIC + "runtimes"] = invalid
            inventory = observer.observe(self.transport)["inventory"]
            self.assertNotIn("runtimes", inventory)
            self.assertEqual(inventory["runtimes_error"], "invalid_reading")

    def test_service_disabled_is_distinct_and_redacted(self):
        url = observer.PUBLIC + "subscription"
        for detail, expected in [
            ({"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "SERVICE_DISABLED",
              "domain": "googleapis.com", "metadata": {"consumer": "projects/private-token"}}, "service_disabled"),
            ({"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "USER_PROJECT_DENIED"}, "permission"),
            ({"reason": "SERVICE_DISABLED"}, "permission"),
            ("SERVICE_DISABLED", "permission"),
        ]:
            self.transport.answers[url] = (403, {"error": {"message": "private-token", "details": [detail]}})
            result = observer.observe(self.transport)
            self.assertIn("usage", result)
            self.assertEqual(result["inventory"]["subscription_error"], expected)
            self.assertNotIn("private-", json.dumps(result))

    def test_transient_usage_timeout_retries_once_without_repeating_identity(self):
        original = self.transport.answers[observer.USAGE]
        attempt = Mock(side_effect=[requests.Timeout(), original])
        self.transport.answers[observer.USAGE] = attempt
        result = observer.observe(self.transport)
        self.assertIn("usage", result)
        self.assertEqual(attempt.call_count, 2)
        self.assertEqual(self.transport.calls.count(("GET", observer.IDENTITY)), 1)
        self.transport.answers[observer.USAGE] = 403
        observer.observe(self.transport)
        self.assertEqual(self.transport.calls.count(("GET", observer.USAGE)), 3)

    def test_cli_and_inventory_use_only_five_reads(self):
        result = observer.observe(self.transport)
        self.assertEqual(self.transport.calls, [("GET", url) for url in self.transport.answers])
        self.assertNotIn("private-", json.dumps(result))
        self.assertEqual(result["usage"], "Current balance: 742.50 compute units\nUsage rate: 12.88/hr\nActive assignments: 1")
        inventory = result["inventory"]
        self.assertEqual(inventory["tier"], "PRO_PLUS")
        self.assertEqual(inventory["eligible"], ["TPU v6e-1"])
        self.assertEqual(inventory["runtimes"], [{"name": "runtimes/r-123", "hardware": "GPU A100 HIGHMEM"}])

    def test_command_allowlist(self):
        for method, url in [("POST", observer.PUBLIC + "runtimes"), ("DELETE", observer.PUBLIC + "runtimes/r-1"),
                            ("GET", observer.PUBLIC + "runtimes/r-1:connect")]:
            with self.assertRaises(PermissionError):
                observer.ReadSession(self.transport).request(method, url)
        self.assertFalse(self.transport.calls)

    def test_progress_records_only_complete_account_data(self):
        checkpoints = []
        final = observer.observe(self.transport, checkpoints.append)
        self.assertEqual(len(checkpoints), 3)
        for record in checkpoints:
            self.assertEqual(record["account_id"], final["account_id"])
            self.assertEqual(record["usage"], final["usage"])
            self.assertNotIn("private-", json.dumps(record))
        self.assertEqual(checkpoints[0]["inventory"]["subscription_error"], "timeout")
        self.assertEqual(checkpoints[1]["inventory"]["tier"], "PRO_PLUS")
        self.assertEqual(checkpoints[2]["inventory"]["eligibility_error"], "timeout")
        self.assertNotIn("eligibility_error", final["inventory"])
        self.transport.answers[observer.USAGE] = 401
        observer.observe(self.transport, self.fail)

    def test_cached_quota_project_never_overrides_the_selected_one(self):
        data = {"client_id": "fake", "client_secret": "fake", "refresh_token": "fake",
                "type": "authorized_user", "quota_project_id": "old-project"}
        with patch.object(observer.Path, "is_file", return_value=True), \
                patch.object(observer.Path, "read_text", return_value=json.dumps(data)):
            credential = observer.read_credentials("adc")
        self.assertIsNone(credential.quota_project_id)

    def test_missing_oauth_and_rejected_adc_are_distinct(self):
        with patch.object(observer, "read_credentials", return_value=None) as load:
            self.assertEqual(observer.main("oauth")["issue"], "credentials_missing")
            load.assert_called_once_with("oauth")
        fake = Mock(valid=False)
        fake.refresh.side_effect = RefreshError("invalid_grant: private-token")
        with patch.object(observer, "read_credentials", return_value=fake) as load:
            self.assertEqual(observer.main("adc")["issue"], "rejected")
            load.assert_called_once_with("adc")

    def test_identity_failure_stops_before_usage(self):
        self.transport.answers[observer.IDENTITY] = {}
        self.assertEqual(observer.observe(self.transport)["issue"], "identity")
        self.assertEqual(len(self.transport.calls), 1)

    def test_failed_reads_do_not_invent_measurements(self):
        for fault, reason in [(403, "permission"), (401, "rejected"), (requests.Timeout(), "timeout"),
                              (requests.ConnectionError("private-token"), "network"), ({}, "invalid_reading")]:
            self.transport.answers[observer.USAGE] = fault
            result = observer.observe(self.transport)
            self.assertEqual(result["stage"], "usage")
            self.assertEqual(result["issue"], reason)
            self.assertNotIn("usage", result)
            self.assertNotIn("private-", json.dumps(result))
            self.assertIn("runtimes", result["inventory"])

    def test_partial_inventory_preserves_usage(self):
        self.transport.answers[observer.PUBLIC + "runtimes"] = 403
        self.transport.answers[observer.PUBLIC + "subscription"] = requests.Timeout()
        result = observer.observe(self.transport)
        self.assertIn("usage", result)
        self.assertEqual(result["inventory"]["runtimes_error"], "permission")
        self.assertEqual(result["inventory"]["subscription_error"], "timeout")
        self.transport.answers[observer.PUBLIC + "runtimes"] = {"runtimes": []}
        self.assertEqual(observer.observe(self.transport)["inventory"]["runtimes"], [])

    def test_isolated_keychain_slots_and_projects_per_account(self):
        import types
        calls = []

        class FakeKeyring:
            def get_password(self, service, account):
                calls.append((service, account))
                return json.dumps({
                    "client_id": "fake",
                    "client_secret": "fake",
                    "refresh_token": f"tok-{account}",
                    "type": "authorized_user",
                    "quota_project_id": "stale-project",
                })

        fake_security = Mock()
        fake_security.SecKeychainSetUserInteractionAllowed.return_value = 0
        fake_macos_mod = types.SimpleNamespace(Keyring=FakeKeyring)
        with patch.object(observer.ctypes, "CDLL", return_value=fake_security), \
                patch.dict("sys.modules", {"keyring.backends.macOS": fake_macos_mod}):
            with patch.dict(observer.os.environ, {
                "ULTRA_KEYCHAIN_SERVICE": "ultra-cockpit.colab",
                "ULTRA_KEYCHAIN_ACCOUNT": "lsc",
            }):
                cred_lsc = observer.read_credentials("oauth")
            with patch.dict(observer.os.environ, {
                "ULTRA_KEYCHAIN_SERVICE": "google-colab-cli",
                "ULTRA_KEYCHAIN_ACCOUNT": "oauth_token",
            }):
                cred_per = observer.read_credentials("oauth")
            self.assertEqual(calls, [
                ("ultra-cockpit.colab", "lsc"),
                ("google-colab-cli", "oauth_token"),
            ])
            self.assertEqual(cred_lsc.refresh_token, "tok-lsc")
            self.assertEqual(cred_per.refresh_token, "tok-oauth_token")
            self.assertIsNone(cred_lsc.quota_project_id)

            with patch.dict(observer.os.environ, {
                "ULTRA_KEYCHAIN_SERVICE": "bad/service",
                "ULTRA_KEYCHAIN_ACCOUNT": "lsc",
            }):
                with self.assertRaises(ValueError):
                    observer.read_credentials("oauth")

        for proj in ("project-personal-1", "project-lsc-2"):
            with patch.dict(observer.os.environ, {"ULTRA_GCP_PROJECT": proj}):
                t = FakeTransport()
                observer.observe(t)
                self.assertEqual(
                    t.options[observer.PUBLIC + "subscription"]["headers"]["X-Goog-User-Project"],
                    proj,
                )


if __name__ == "__main__":
    with patch.object(socket.socket, "connect", side_effect=AssertionError("offline tests only")):
        unittest.main()

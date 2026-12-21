"""Read one account with the installed CLI library. No login or credential writes."""

import ctypes
import hashlib
import importlib.metadata
import json
import logging
import math
import os
from pathlib import Path
import re
import sys
import time

IDENTITY = "https://openidconnect.googleapis.com/v1/userinfo"
PUBLIC = "https://colaboratory.googleapis.com/v1beta/"
USAGE = "https://colab.research.google.com/tun/m/ccu-info"
ALLOWED = {IDENTITY, USAGE, *(PUBLIC + name for name in ("subscription", "runtimes", "runtimespecs"))}


def reason(exc):
    # No exception text, response headers, credentials or raw payload can leave this process.
    from google.auth.exceptions import RefreshError, TransportError
    from requests.exceptions import RequestException, Timeout

    status = getattr(getattr(exc, "response", None), "status_code", None)
    if isinstance(exc, Timeout) or status in (408, 504):
        return "timeout"
    if status == 403:
        # Keep the reason only. Google error messages can contain project identifiers.
        try:
            response = exc.response
            if response.request.url.startswith(PUBLIC) and len(response.content) <= 65_536:
                details = response.json()["error"]["details"]
                if isinstance(details, list) and any(
                    isinstance(d, dict)
                    and d.get("@type") == "type.googleapis.com/google.rpc.ErrorInfo"
                    and d.get("reason") == "SERVICE_DISABLED" for d in details
                ):
                    return "service_disabled"
        except (AttributeError, ValueError, KeyError, TypeError):
            pass
        return "permission"
    if status == 401 or isinstance(exc, RefreshError):
        return "rejected"
    if status == 400 or status == 404:
        return "invalid_reading"
    if status or isinstance(exc, (TransportError, RequestException)):
        return "network"
    return "invalid_reading"


def read_credentials(mode):
    from google.oauth2.credentials import Credentials

    if mode == "oauth":
        service = os.environ.get("ULTRA_KEYCHAIN_SERVICE", "google-colab-cli")
        account = os.environ.get("ULTRA_KEYCHAIN_ACCOUNT", "oauth_token")
        if (
            not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", service)
            or not re.fullmatch(r"[A-Za-z0-9._-]{1,64}", account)
        ):
            raise ValueError()
        # This affects only the helper process. A locked Keychain must not open a dialog.
        security = ctypes.CDLL("/System/Library/Frameworks/Security.framework/Security")
        if security.SecKeychainSetUserInteractionAllowed(False) != 0:
            raise PermissionError()
        from keyring.backends.macOS import Keyring

        token = Keyring().get_password(service, account)
        if not token:
            return None
        data = json.loads(token)
    elif mode == "adc":
        path = Path(os.environ.get("GOOGLE_APPLICATION_CREDENTIALS",
                                   Path.home() / ".config/gcloud/application_default_credentials.json"))
        if not path.is_file():
            return None
        data = json.loads(path.read_text())
        if data.get("type") != "authorized_user":
            raise ValueError()
    else:
        raise ValueError()
    # Otherwise google-auth adds the cached quota project even to identity and usage.
    data.pop("quota_project_id", None)
    return Credentials.from_authorized_user_info(data)


class ReadSession:
    """The CLI and the inventory requests share one authenticated session."""

    def __init__(self, session):
        self.session = session
        self.retry_until = time.monotonic() + 8
        self.project = os.environ.get("ULTRA_GCP_PROJECT", "")
        if not re.fullmatch(r"[a-z][a-z0-9-]{4,28}[a-z0-9]", self.project):
            self.project = None

    def request(self, method, url, **kwargs):
        if method != "GET" or url not in ALLOWED:
            raise PermissionError()
        public = url.startswith(PUBLIC)
        if public:
            if not self.project:
                raise ValueError()
            kwargs["headers"] = {"X-Goog-User-Project": self.project}
            if url == PUBLIC + "runtimes":
                # The complete resource can also contain a proxy token.
                kwargs["params"] = {"fields": "runtimes(name,runtimeSpec)"}
        # Requests applies the connect timeout separately to each resolved address.
        kwargs.update(timeout=(1.5, 3), allow_redirects=False)
        try:
            response = self.session.request(method, url, **kwargs)
            response.raise_for_status()
        except Exception as exc:
            # Retry a timed-out account read once. Do not repeat an authorization failure.
            if public or reason(exc) != "timeout" or time.monotonic() >= self.retry_until:
                raise
            response = self.session.request(method, url, **kwargs)
            response.raise_for_status()
        if response.status_code != 200 or len(response.content) > 1_048_576:
            raise ValueError()
        return response

    def get(self, url):
        return self.request("GET", url).json()


def label(value):
    if not isinstance(value, str) or not re.fullmatch(r"[A-Za-z0-9_. +:-]{1,64}", value):
        raise ValueError()
    return value


def hardware(spec):
    variant = label(spec["variant"]).removeprefix("VARIANT_")
    model = label(spec["accelerator"])
    shape = label(spec.get("shape", "SHAPE_UNSPECIFIED")).removeprefix("SHAPE_")
    return " ".join(x for x in (variant, model, shape) if x not in ("NONE", "UNSPECIFIED"))


def runtime_list(data):
    # runtime objects may contain authorization material. Copy only identity and hardware.
    # ProtoJSON omits empty repeated fields. This exception applies only to this list.
    if data == {}:
        return []
    if not isinstance(data, dict) or "runtimes" not in data or "error" in data or data.get("nextPageToken"):
        raise ValueError()
    rows = data["runtimes"]
    if not isinstance(rows, list) or len(rows) > 128:
        raise ValueError()
    result = []
    for row in rows:
        name = row["name"]
        if not re.fullmatch(r"runtimes/[A-Za-z0-9._~-]{1,200}", name):
            raise ValueError()
        result.append({"name": name, "hardware": hardware(row["runtimeSpec"])})
    return result


def eligibility(data):
    rows = data["runtimeSpecs"]
    if not isinstance(rows, list) or len(rows) > 256:
        raise ValueError()
    return sorted({hardware(r["key"]) for r in rows if r.get("eligible") is True})


def bounded_refresh_request(connect_s=3, read_s=8):
    from google.auth.transport.requests import Request
    import requests

    class BoundedSession(requests.Session):
        def request(self, method, url, **kwargs):
            kwargs["timeout"] = (connect_s, read_s)
            return super().request(method, url, **kwargs)

    session = BoundedSession()
    session.trust_env = False
    return Request(session=session)


def observe(session, checkpoint=None):
    from colab_cli.client import Client, Prod
    from colab_cli.consumption import format_consumption_status

    started = time.monotonic()
    timings = {}
    reader = ReadSession(session)
    try:
        userinfo = reader.get(IDENTITY)
        sub = userinfo["sub"]
        if not isinstance(sub, str) or not sub or len(sub) > 255:
            raise ValueError()
    except Exception as exc:
        issue = reason(exc)
        return {"stage": "identity", "issue": "identity" if issue == "invalid_reading" else issue,
                "timings_ms": {"identity": int((time.monotonic() - started) * 1000)}}

    email_hash = None
    raw_email = userinfo.get("email")
    if (
        userinfo.get("email_verified") is not False
        and isinstance(raw_email, str)
    ):
        norm_email = raw_email.strip().lower()
        if (
            0 < len(norm_email) <= 320
            and not any(ch.isspace() for ch in norm_email)
            and norm_email.count("@") == 1
        ):
            local, domain = norm_email.split("@", 1)
            if local and "." in domain:
                email_hash = hashlib.sha256(norm_email.encode()).hexdigest()

    timings["identity"] = int((time.monotonic() - started) * 1000)
    usage_start = time.monotonic()
    inventory = {}
    result = {"stage": "usage", "account_id": hashlib.sha256(sub.encode()).hexdigest(),
              "inventory": inventory, "timings_ms": timings}
    if email_hash is not None:
        result["email_hash"] = email_hash
    try:
        info = Client(Prod(), reader).get_consumption_user_info()
        balance = info.paid_compute_units_balance
        rate = info.consumption_rate_hourly
        count = info.assignments_count
        if any(isinstance(v, bool) or not isinstance(v, (int, float))
               or not math.isfinite(v) or v < 0 for v in (balance, rate, count)):
            raise ValueError()
        if int(count) != count:
            raise ValueError()
        result["usage_raw"] = {"balance_cu": float(balance), "rate_cu_h": float(rate),
                               "assignments": int(count)}
        result["usage"] = format_consumption_status(info)
    except Exception as exc:
        result["issue"] = reason(exc)

    timings["usage"] = int((time.monotonic() - usage_start) * 1000)
    inventory_start = time.monotonic()
    endpoints = (
        ("subscription", "tier", "subscription_error",
         lambda data: label(data["tier"]).removeprefix("SUBSCRIPTION_TIER_")),
        ("runtimes", "runtimes", "runtimes_error", runtime_list),
        ("runtimespecs", "eligible", "eligibility_error", eligibility),
    )
    if not reader.project:
        inventory.update({error: "project_unavailable" for _, _, error, _ in endpoints})
        timings["inventory"] = int((time.monotonic() - inventory_start) * 1000)
        timings["total"] = int((time.monotonic() - started) * 1000)
        return result
    for index, (path, key, error, extract) in enumerate(endpoints):
        if checkpoint is not None and "usage" in result:
            # A slow inventory read must not discard a verified balance at the daemon deadline.
            pending = {field: "timeout" for _, _, field, _ in endpoints[index:]}
            checkpoint({**result, "inventory": {**inventory, **pending}})
        try:
            inventory[key] = extract(reader.get(PUBLIC + path))
        except Exception as exc:
            inventory[error] = reason(exc)
    timings["inventory"] = int((time.monotonic() - inventory_start) * 1000)
    timings["total"] = int((time.monotonic() - started) * 1000)
    return result


def _main(mode, checkpoint=None):
    from google.auth.transport.requests import AuthorizedSession

    started = time.monotonic()
    refresh_ms = 0

    if importlib.metadata.version("google-colab-cli") != "0.8.1":
        return {"stage": "cli", "issue": "cli_unsupported"}
    try:
        creds = read_credentials(mode)
    except Exception:
        return {"stage": "credentials", "issue": "credential_store"}
    if creds is None:
        return {"stage": "credentials", "issue": "credentials_missing"}
    if not creds.valid:
        try:
            refresh_start = time.monotonic()
            refresh_req = bounded_refresh_request()
            try:
                creds.refresh(refresh_req)
            finally:
                refresh_req.session.close()
            refresh_ms = int((time.monotonic() - refresh_start) * 1000)
        except Exception as exc:
            return {"stage": "credentials", "issue": reason(exc),
                    "timings_ms": {"refresh": int((time.monotonic() - refresh_start) * 1000)}}
    with AuthorizedSession(creds, max_refresh_attempts=0) as session:
        session.trust_env = False
        result = observe(session, checkpoint)
        if "timings_ms" in result:
            result["timings_ms"]["refresh"] = refresh_ms
            result["timings_ms"]["total"] = int((time.monotonic() - started) * 1000)
        return result


def main(mode, checkpoint=None):
    started = time.monotonic()
    def add_total(value):
        timings = dict(value.get("timings_ms", {}))
        timings["total"] = int((time.monotonic() - started) * 1000)
        return {**value, "timings_ms": timings}
    result = _main(mode, (lambda value: checkpoint(add_total(value))) if checkpoint else None)
    return add_total(result)


def emit(value):
    print(json.dumps(value, allow_nan=False), flush=True)


if __name__ == "__main__":
    logging.disable(logging.CRITICAL)
    try:
        emit(main(sys.argv[1], emit if sys.argv[2:] == ["--progress"] else None))
    except Exception:
        print('{"stage":"cli","issue":"cli_unsupported"}')

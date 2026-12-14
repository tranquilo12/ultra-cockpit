-- Migration 0002: Live read-only telemetry cache (Agy quota, BigQuery billing, local services, Colab API status)
CREATE TABLE live_telemetry_cache (
    source_key TEXT PRIMARY KEY CHECK(source_key IN (
        'agy_quota', 'gcp_billing', 'local_services', 'colab_api'
    )),
    observed_wall_s INTEGER NOT NULL CHECK(observed_wall_s >= 0),
    ok INTEGER NOT NULL CHECK(ok IN (0, 1)),
    payload_json TEXT NOT NULL
) STRICT;

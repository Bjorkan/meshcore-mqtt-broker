# Configuration reference

[Home](../README.md) · [All documentation](README.md)

Use this reference after the [local quick start](deployment.md#quick-start-with-docker-compose). For account access, see [subscriber policies](policies.md); for outbound services, see [integrations](integrations.md).

YAML is read once at startup and never modified. No live reload: restart to apply changes, losing all local RAM state. Use a private read-only file.

## Discovery and environment

MESHCORE_CONFIG, if set, selects the path directly. Otherwise the first existing file wins: config.yaml in the working directory, /run/configs/meshcore-mqtt-broker-config.yaml, then /run/configs/config.yaml.

For rows marked Yes, the variable is MESHCORE_ plus the uppercase YAML path with dots replaced by underscores, e.g. MESHCORE_MQTT_WS_PORT. Missing or whitespace-only overrides do not replace YAML. Booleans accept 1/0, true/false, yes/no and on/off case-insensitively; numbers must parse as integers. Overrides are an explicit supported set, not a generic YAML patch. Edit YAML to clear an existing value. Target credential overrides trim whitespace and remove one matching pair of surrounding quotes.

Defaults below are parser defaults rather than merely template values. Required settings may be supplied by a supported nonempty environment override.

## Listener and broker

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| mqtt.host | string, required | resolvable host; IPv4 preferred | Yes |
| mqtt.ws_port | integer, required | 0–65535; use fixed nonzero port in deployment | Yes |
| mqtt.trusted_proxies | list or CSV, [] | IPv4/IPv6 addresses or CIDRs; env CSV | Yes |
| mqtt.ws_max_payload_bytes | positive integer, 65536 | complete WebSocket message and MQTT packet; up to u32 max | Yes |
| mqtt.json_publish_max_bytes | positive integer, 8192 | JSON byte limit; neighbors floor 10240; env up to i64 max | Yes |
| broker.name | string | instance ID prefix; explicitly set a useful name; Broker if section present and key omitted | Yes |

Plain HTTP/WebSocket, not TCP MQTT or TLS. Fixed limits: 4096 concurrent frontend connections, 32 topic levels, 128 unique subscriptions per session.

## Authentication and subscribers

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| auth.expected_audience | string, required | exact audience; explicit empty YAML string disables audience check; whitespace-only YAML rejected | Yes |
| auth.token_max_age_seconds | integer, 0 | nonnegative; 0 disables additional max-age check, not expiry or future-clock check | Yes |
| subscribers.default_max_connections | positive integer, required | simultaneous connections per account | Yes |
| subscribers.policies | mapping, {} | named definitions; built-ins supplied | No |
| subscribers.users | sequence, [] | configured accounts | No |
| subscribers.users[].username | string, required | trimmed, nonempty; unique ignoring ASCII case; v1_ prefix forbidden | No |
| subscribers.users[].password | string, required | trimmed, nonempty; secret | No |
| subscribers.users[].policy | string or built-in number, default 3 | exactly one case-sensitive policy ID | No |
| subscribers.users[].role | legacy 1–3, optional | number or numeric string; mutually exclusive with policy | No |
| subscribers.users[].max_connections | positive integer, optional | overrides default; maxConnections alias | No |

Account lookup is exact. Subscriber connection limits accept numeric strings in YAML. Subscriber blocks reject unknown fields, explicit nulls for present settings, invalid policy definitions and unknown policy references. See [policies](policies.md).

## Geographic ingress

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| iata.allowlist_enabled | boolean, inferred if omitted | must be true; false fails startup | Yes |
| iata.allow_test_ingress | boolean, false | permits special lowercase test ingress | Yes |
| allowed_iata | nonempty list or mapping | required primary IATA codes; canonical source | No |
| allowed_iata.CODE.friendly_name | optional string | descriptive label validated by loader | No |
| allowed_iata.CODE.secondary_iata | list or CSV, [] | secondary codes mapped to primary; not accepted as primary ingress | No |
| allowed_regions | legacy list or mapping | fallback if allowed_iata absent | No |
| IATA_whitelist | legacy boolean | fallback flag for legacy shape | No |

Codes normalize to uppercase three-letter ASCII identifiers. Duplicates and primary/secondary overlap fail startup; secondary_region is an alias for secondary_iata. The allowlist must not be empty. Canonical allowed_iata takes precedence over allowed_regions; an explicit environment flag or iata.allowlist_enabled wins over inferred enablement. IATA geography is not MeshCore logical scope.

## Target MQTT

All rows support environment overrides.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| target_mqtt.url | string, "" | empty disables; mqtt:// or mqtts:// with host |
| target_mqtt.username | string, "" | nonempty value overrides URL username |
| target_mqtt.password | string, "" | nonempty value overrides URL password |
| target_mqtt.reject_unauthorized | boolean, true | must be true even if disabled |
| target_mqtt.reconnect_period_ms | integer, 5000 | 0–300000 when enabled; 0 disables reconnect, 1–999 normalized to 1000 |
| target_mqtt.connect_timeout_ms | integer, 30000 | 1000–300000 when enabled |

Environment integers are validated even when disabled; disabled runtime uses default timing.

## MeshCore.io

All rows support environment overrides and ranges are validated even when disabled.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| meshcore_io.enabled | boolean, false | opt-in |
| meshcore_io.api_url | string, https://map.meshcore.io/api/v1/uploader/node | HTTP(S), host, no embedded credentials; required if enabled |
| meshcore_io.dry_run | boolean, false | pipeline without real upload |
| meshcore_io.private_key | string, "" | empty generates new key at start; 64 hex seed or 128 hex valid clamped expanded key |
| meshcore_io.min_reupload_seconds | integer, 3600 | 0–86400 |
| meshcore_io.request_timeout_ms | integer, 10000 | 1000–120000 |
| meshcore_io.workers | integer, 1 | 1–32 |
| meshcore_io.max_queued_uploads | integer, 250 | 1–100000 |
| meshcore_io.attempts | integer, 3 | 1–100 |
| meshcore_io.retry_delay_ms | integer, 5000 | 0–300000 |
| meshcore_io.ingress_dedup_ms | integer, 10000 | 1000–300000 |

## Healthcheck

All rows support environment overrides.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| healthcheck.http_timeout_ms | integer, 8000 | 1000–10000 |
| healthcheck.http_port | optional integer | defaults to mqtt.ws_port for derived URL |
| healthcheck.http_url | string, "" | default http://127.0.0.1:PORT/status; HTTP(S), host, exact /status, no query/fragment |

RUST_LOG controls tracing (default info); not a YAML field. Read startup errors rather than bypassing validation. Sources: [document](../src/config/document.rs), [loader](../src/config/mod.rs), [environment](../src/config/environment.rs), [validation](../src/config/validation.rs), [example](../config.yaml).

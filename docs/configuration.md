# Configuration reference

[Home](../README.md) · [All documentation](README.md)

Use this reference after the [local quick start](deployment.md#quick-start-with-docker-compose). For account access, see [subscriber policies](policies.md); for outbound services, see [integrations](integrations.md).

Edit the supplied [config.yaml](../config.yaml) to configure your installation. Most users only need to choose an observer audience, add subscriber accounts and review the allowed geographic areas. The optional integrations are disabled by default.

The broker reads YAML when it starts. It does not modify the file or reload changes automatically. Restart to apply changes; this also clears local sessions and retained messages. Keep the configuration private because it contains passwords and may contain signing keys.

## What should I configure first?

| Task | Setting |
| --- | --- |
| Listen on a local address and port | mqtt.host, mqtt.ws_port |
| Authenticate MeshCore observers | auth.expected_audience |
| Add accounts for applications | subscribers.users |
| Decide which data accounts can receive | subscribers.policies |
| Allow observers in your area | allowed_iata |
| Trust a reverse proxy | mqtt.trusted_proxies |

The tables below list all supported settings. The Env column tells you whether a setting can also be supplied through an environment variable.

## Discovery and environment

If you set MESHCORE_CONFIG, the broker uses that file. Otherwise it searches these locations in order:

1. config.yaml in the working directory.
2. /run/configs/meshcore-mqtt-broker-config.yaml.
3. /run/configs/config.yaml.

For rows marked Yes, the variable is MESHCORE_ plus the uppercase YAML path with dots replaced by underscores, e.g. MESHCORE_MQTT_WS_PORT. Missing or whitespace-only overrides do not replace YAML. Booleans accept 1/0, true/false, yes/no and on/off case-insensitively; numbers must parse as integers. Only the documented settings support environment overrides. You cannot override an individual subscriber, policy or geographic entry this way. Edit YAML to clear an existing value. Target credential overrides trim whitespace and remove one matching pair of surrounding quotes.

Defaults below are parser defaults rather than merely template values. Required settings may be supplied by a supported nonempty environment override.

## Listener and broker

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| `mqtt.host` | string, required | resolvable host; IPv4 preferred | Yes |
| `mqtt.ws_port` | integer, required | 0–65535; use fixed nonzero port in deployment | Yes |
| `mqtt.trusted_proxies` | list or CSV, [] | IPv4/IPv6 addresses or CIDRs. A universal /0 range loads with a startup warning, because any peer could then choose the client address. Environment accepts CSV. | Yes |
| `mqtt.reject_universal_trusted_proxies` | bool, false | Opt in to failing startup on universal /0 trusted-proxy ranges and on prefixes that are not plain positive decimals (1–32 or 1–128). Recommended once explicit proxies are listed. | Yes |
| `mqtt.ws_max_payload_bytes` | positive integer, 65536 | complete WebSocket message and MQTT packet; up to u32 max | Yes |
| `mqtt.json_publish_max_bytes` | positive integer, 8192 | JSON byte limit; neighbors messages allow at least 10240 bytes; env up to i64 max | Yes |
| `broker.name` | string | instance ID prefix; Broker if section present and key omitted; empty if section absent | Yes |
| `broker.stats_log` | bool, true | Write a [STATS] line to stdout every minute by default. Set to false to disable it. When off, counters are not allocated and the reporter is never polled. See [operations](operations.md). | Yes |

Plain HTTP/WebSocket, not TCP MQTT or TLS. Fixed limits: 4096 concurrent frontend connections (plus 8 reserved for loopback, so the local healthcheck still works when they are full), 16 connections per address that are still sending their HTTP header (trusted proxies and loopback exempt), 32 topic levels, 128 unique subscriptions per session.

## Authentication and subscribers

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| `auth.expected_audience` | string, required | exact audience; explicit empty YAML string disables audience check; whitespace-only YAML rejected | Yes |
| `auth.token_max_age_seconds` | integer, 0 | nonnegative; 0 disables additional max-age check. When `max_iat_ahead_seconds` is 0, a future `iat` is also limited to this many seconds ahead, so a far-future token cannot escape the age limit. | Yes |
| `auth.require_exp` | boolean, false | Require observer JWT expiry. Omission is allowed by default. A supplied exp must always be a valid integer. Override with `MESHCORE_AUTH_REQUIRE_EXP`. | Yes |
| `auth.token_max_lifetime_seconds` | unsigned, 604800 | Maximum exp minus iat when exp is supplied. Zero disables only the duration bound. | Yes |
| `auth.max_iat_ahead_seconds` | unsigned, 0 | Maximum future skew. Zero permits fast clocks (bounded by `token_max_age_seconds` when that is set). Set 300 to preserve the previous policy. | Yes |
| `subscribers.default_max_connections` | positive integer, required | simultaneous connections per account | Yes |
| `subscribers.policies` | mapping, {} | named definitions; built-ins supplied | No |
| `subscribers.users` | sequence, [] | configured accounts | No |
| subscribers.users[].username | string, required | trimmed, nonempty; unique ignoring ASCII case; v1_ prefix forbidden | No |
| subscribers.users[].password | string, required | trimmed, nonempty; secret | No |
| subscribers.users[].policy | string or built-in number, default 3 | exactly one case-sensitive policy ID | No |
| subscribers.users[].role | legacy 1–3, optional | number or numeric string; mutually exclusive with policy | No |
| subscribers.users[].max_connections | positive integer, optional | overrides default; maxConnections alias | No |

Account lookup is exact. Subscriber connection limits accept numeric strings in YAML. A reconnect that reuses the MQTT client ID of one of the account's current connections replaces that session and is admitted even at the limit, so a client whose old connection is still half-open can reconnect. Subscriber blocks reject unknown fields, explicit nulls for present settings, invalid policy definitions and unknown policy references. See [policies](policies.md).

## Geographic ingress

An IATA code identifies the geographic area an observer publishes from. It is not a MeshCore logical radio scope. The broker requires a nonempty allowlist of primary codes. A secondary code identifies an alias in your configuration, but observers must publish using its primary code.

For example, the following configuration allows Jönköping and Stockholm as primary areas. An observer using BMA must instead use STO.

```yaml
iata:
  allow_test_ingress: false
allowed_iata:
  JKG:
    friendly_name: Jönköping
  STO:
    friendly_name: Stockholm
    secondary_iata: BMA, ARN
```

| YAML path | Type/default | Validation / meaning | Env |
| --- | --- | --- | --- |
| `iata.allowlist_enabled` | deprecated boolean, optional | omit; allowlist always required; false fails startup | Yes |
| `iata.allow_test_ingress` | boolean, false | permits special lowercase test ingress | Yes |
| allowed_iata | nonempty list or mapping | required primary IATA codes; canonical source | No |
| `allowed_iata.CODE.friendly_name` | optional string | trimmed nonempty label, at most 120 characters, no control characters | No |
| `allowed_iata.CODE.secondary_iata` | list or CSV, [] | secondary codes mapped to primary; not accepted as primary ingress | No |
| allowed_regions | legacy list or mapping | fallback if allowed_iata absent | No |
| IATA_whitelist | deprecated legacy boolean | checked only for legacy shape; false fails startup unless overridden | No |

Codes normalize to uppercase three-letter ASCII identifiers. Duplicates and primary/secondary overlap fail startup; secondary_region is an alias for secondary_iata. The allowlist must not be empty. Canonical allowed_iata takes precedence over allowed_regions; deprecated environment and YAML enable flags retain their precedence only to reject explicit disabling. IATA geography is not MeshCore logical scope.

## Target MQTT

These settings enable forwarding to a second MQTT broker. See [Target MQTT](integrations.md#target-mqtt) for setup and delivery behavior. All rows support environment overrides.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| `target_mqtt.url` | string, "" | empty disables; mqtt:// or mqtts:// with host |
| `target_mqtt.username` | string, "" | nonempty value overrides URL username |
| `target_mqtt.password` | string, "" | nonempty value overrides URL password |
| `target_mqtt.reject_unauthorized` | deprecated boolean, true | omit; false fails startup even if disabled |
| `target_mqtt.reconnect_period_ms` | integer, 5000 | 0–300000 when enabled; 0 disables reconnect, 1–999 normalized to 1000 |
| `target_mqtt.connect_timeout_ms` | integer, 30000 | 1000–300000 when enabled |

Environment integers are validated even when disabled; disabled runtime uses default timing.

## MeshCore.io

These settings control optional uploads of verified node adverts to MeshCore.io. Start with the [integration guide](integrations.md#meshcoreio). All rows support environment overrides and ranges are validated even when disabled.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| `meshcore_io.enabled` | boolean, false | opt-in |
| `meshcore_io.api_url` | string, https://map.meshcore.io/api/v1/uploader/node | HTTP(S), host, no embedded credentials; required if enabled |
| `meshcore_io.dry_run` | boolean, false | pipeline without real upload |
| `meshcore_io.private_key` | string, "" | empty generates new key at start; 64 hex seed or 128 hex valid clamped expanded key |
| `meshcore_io.min_reupload_seconds` | integer, 3600 | 0–86400 |
| `meshcore_io.request_timeout_ms` | integer, 10000 | 1000–120000 |
| `meshcore_io.workers` | integer, 1 | 1–32 |
| `meshcore_io.max_queued_uploads` | integer, 250 | 1–4096; reduce older larger values before upgrading |
| `meshcore_io.attempts` | integer, 3 | 1–100 |
| `meshcore_io.retry_delay_ms` | integer, 5000 | 0–300000; fixed delay between HTTP attempts |

Existing `meshcore_io.ingress_dedup_ms` settings and their environment override are no longer used; remove them. Deduplication is based on the verified node advert timestamp and one outstanding upload per node.

## Healthcheck

All rows support environment overrides.

| YAML path | Type/default | Validation / meaning |
| --- | --- | --- |
| `healthcheck.http_timeout_ms` | integer, 8000 | 1000–10000 |
| `healthcheck.http_port` | optional integer, 0–65535 | defaults to mqtt.ws_port for derived URL; does not open another listener |
| `healthcheck.http_url` | string, "" | default http://127.0.0.1:PORT/status; HTTP(S), host, exact /status, no query/fragment |

## When configuration fails

The broker validates the configuration before opening its listener. Read the startup error and correct the setting rather than bypassing validation. Common causes are a missing audience, invalid policy name, duplicate IATA code or disabling the required allowlist.

RUST_LOG controls logging verbosity (default info); it is not a YAML field. For implementation details, see [configuration internals](../src/config/README.md).

Sources: [document](../src/config/document.rs), [loader](../src/config/mod.rs), [environment](../src/config/environment.rs), [validation](../src/config/validation.rs), [example](../config.yaml).

### Integration security opt-ins

| YAML path | Default | Meaning |
| --- | --- | --- |
| `target_mqtt.forward_public_extensions` | false | opt in to all public extension topics; reserved roots remain excluded |
| `target_mqtt.allow_insecure_transport` | false | permit remote mqtt:// instead of mqtts:// |
| `meshcore_io.allow_insecure_transport` | false | permit remote http:// instead of https:// |

All three support environment overrides. Literal loopback IP addresses and localhost are exempt from the plaintext restriction. Existing remote plaintext deployments must migrate to TLS or explicitly opt in before upgrade.

## Ingress quotas

The optional ingress section defaults to mode `observe`. Use `off` to disable quotas or `enforce` for refusals. Observation records would-be refusals at debug level. Use MESHCORE_INGRESS_ followed by the uppercase setting name to override YAML.

`max_connections_per_ip` defaults to 100 (0 disables, maximum 4096). All WebSocket upgrades share the effective IPv4 or IPv6 /64 cap until close, including pending handshakes. Excess upgrades receive HTTP 429. The global 4096 slots still cover all HTTP and WebSocket traffic. Verify trusted proxy settings before enforcement.

Under ingress, publish_rate_per_key (50 messages/s, 0 disables) and publish_burst_per_key (1000 messages, positive) govern each public key across connections and regions. Up to 65,536 keys are tracked. An ordered refill index reclaims at most one other idle entry per successful debit. When the table is full, a new key evicts the entry closest to full instead of being refused, so filling the table cannot lock out observers.

All observers behind the same IPv4 address or IPv6 /64 share ingress.publish_rate_per_ip (50 messages/s, 0 disables) and ingress.publish_burst_per_ip (5000, positive). At most 16,384 address buckets are kept, using the same ordered refill index as key budgets. Address credit is charged before key credit even when the key is exhausted.

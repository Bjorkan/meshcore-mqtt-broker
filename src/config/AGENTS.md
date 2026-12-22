# Configuration module instructions

This directory parses the read-only YAML document, applies `MESHCORE_*`
overrides and builds the validated runtime configuration. Follow
`src/AGENTS.md` as well.

- `document.rs` owns Serde shapes, defaults and deployed legacy aliases.
  Preserve `allowed_regions`, `IATA_whitelist`, `secondary_region`,
  `maxConnections`, numeric-string compatibility and the `role` alias unless an incompatible change is explicitly approved. `policy` is canonical, both keys together fail, neither selects policy 3.
- `builtin-policies.yaml` defines immutable IDs 1/2/3. `policies.rs` compiles each policy once into shared `Arc<AccessPolicy>`; all three fields (`subscribe`, `publish`, `redact`) are required. Reject normalized ID collisions, unknown subscriber/policy fields, nulls, unknown references and altered built-ins. Preserve case-sensitive policy IDs and exact username lookup with case-insensitive duplicate detection.
- Expand `{A,B}` level sets at compile time and count expanded filters toward the bounds; never match sets at runtime. `regions` only narrows `meshcore/` topics, is refused with policy 1 and must name primary `allowed_iata` codes.
- Preserve ordinary MQTT wildcard matching, protected-root literal checks and bounds: 128 combined filters (after set expansion), 256 selectors, 16 selector segments, 256 selector bytes, 65536 traversal units, 32 topic levels. Shared filters are forbidden. Keep `redaction.rs` duplicate-key rejection and two-pass shape validation in `policies.rs`. Matched malformed/incompatible JSON must fail closed; incoming RETAIN never bypasses validation. Never project storage or integration input.
- The YAML file is the only configuration source. It is read from
  `CONFIG_PATH` unless the optional `MESHCORE_CONFIG` names another path;
  that path is the only environment input. Never read settings from the
  environment; `ignored_environment` exists only so startup can warn about
  leftover `MESHCORE_*` overrides and `RUST_LOG`.
- `Config::load` runs before logging starts, so it must not log. Return
  risky-but-accepted settings through `Config::startup_warnings`, which
  `main` logs after the subscriber is installed.
- `validation.rs` owns listener/URL/range checks and mandatory outbound TLS
  verification. Raw legacy options that are always denied belong in
  `document.rs`, not in validated runtime types.
- `iata.rs` owns primary/secondary IATA normalization and friendly-name
  validation. Do not reinterpret geographic IATA codes as MeshCore scopes. A nonempty allowlist is mandatory; old enable flags are compatibility-only and false remains an error. Target TLS verification is mandatory; reject false for the deprecated reject_unauthorized input. Keep the MeshCore.io upload cap within 1–4096; secondary codes are not primary ingress. Preserve explicit `test` opt-in.
- `types.rs` owns runtime settings and redacted `Debug`. Never expose target
  credentials, subscriber passwords or MeshCore.io private keys in errors or
  logs.
- Update config unit tests and `tests/fixtures/` together for schema changes.
  Test YAML, ignored environment variables, invalid input, policy compile/projection bounds, built-in equivalence, legacy alias conflicts and secret redaction. Do
  not write back to the mounted configuration or add dynamic reload state.

Remote plaintext integration URLs require an explicit `allow_insecure_transport` override; localhost and literal loopback are allowed for tests. Target MQTT public-extension export is opt-in.

Validate trusted proxies with IpNetwork::trusted_proxy. Strict rejection of universal and oddly spelled ranges is opt-in through mqtt.reject_universal_trusted_proxies; otherwise universal ranges load with a warning. Generic network parsing remains independent of the trust restriction.

Resolve ingress overrides and limits in ingress.rs. Keep state outside Config.

ingress.new_keys_per_ip_per_hour accepts 0 (disabled) through 65536 and defaults to 20.

Validate a nonzero hold duration when failed_logins_per_minute is enabled.

ingress.blocklist_path defaults to empty. Validate explicit files at broker startup. Only content can be reloaded.

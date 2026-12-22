# Configuration internals

[Source map](../README.md) · [Configuration reference](../../docs/configuration.md) · [Policy guide](../../docs/policies.md)

The configuration module converts untrusted deployment input into a validated immutable runtime model. The rest of the broker receives `Arc<Config>`; it does not parse YAML during message delivery, and no part of the broker reads settings from environment variables.

## Files

| File | Responsibility |
| --- | --- |
| [mod.rs](mod.rs) | `CONFIG_PATH`, `config_path`, `Config::discover`, `Config::load`, `Config::startup_warnings`, log level and assembly |
| [document.rs](document.rs) | Serde input structs, defaults, legacy aliases and strict subscriber deserializers |
| [iata.rs](iata.rs) | IATA normalization and friendly-name validation |
| [validation.rs](validation.rs) | Listener, healthcheck, integration URL/range/key validation |
| [types.rs](types.rs) | `Config`, `Subscriber`, `IpNetwork`, integration types and `ConfigError` |
| [policies.rs](policies.rs) | Compile grants and selectors; recipient payload projection |
| [redaction.rs](redaction.rs) | `UniqueJson` deserializer rejects duplicate object keys |
| [builtin-policies.yaml](builtin-policies.yaml) | Reserved numeric policy definitions |

## Loading sequence

`config_path` picks the file: `MESHCORE_CONFIG` when set and not empty, otherwise `CONFIG_PATH` (`/run/configs/meshcore-mqtt-broker-config.yaml`). No environment variable changes a setting. `Config::load` runs before logging starts and does not log; `Config::startup_warnings` returns accepted-but-risky settings (a universal trusted-proxy range) for `main` to log afterwards. `Config::load` reads text and deserializes a `Document` using yaml_serde. Serde input types intentionally differ from runtime types: optional/raw values preserve the distinction between absent and explicit empty input, aliases are resolved, and invalid combinations become `ConfigError` before startup.

The loader resolves the mandatory allowlist and listener settings; validates integrations; normalizes primary/secondary IATA sets; compiles every policy; then resolves each subscriber's policy and connection limit. `Subscriber` usernames are checked for case-insensitive duplicates but indexed by exact spelling. Secret-bearing runtime types use redacted Debug implementations. No config file is written or reloaded dynamically.

## Compiled policies

`Definition` is the YAML shape (subscribe, publish, redact). `compile_policies` begins with reserved definitions, accepts only equivalent redefinitions of built-ins and validates named IDs. `AccessPolicy` stores compiled RMQTT Topic filters and `RedactionRule` values; each `Subscriber` holds an `Arc<AccessPolicy>`, so multiple accounts share a policy without copying its lists. `{A,B}` level sets are expanded into plain filters at compile time (`expand_sets`), so matching stays ordinary MQTT matching. An account with `regions` gets its own copy of its policy from `with_regions`; `can_receive` then also requires a listed region for `meshcore/` topics, and `may_subscribe` uses a level-wise filter intersection to refuse subscriptions that overlap no grant or region.

`can_receive` checks a concrete topic and requires literal fourth-level matching for protected roots unless policy 1. `can_publish` matches the canonical concrete command topic. These methods are not substitutes for the broker's namespace, source and ownership checks.

`AccessPolicy::projection` folds MeshCore subtopics and field keys for ASCII-insensitive redaction matching. If any rule matches, `UniqueJson` parses the payload and rejects duplicate keys, then all selected paths are validated against the original shape before removal. This two-pass approach avoids order-dependent results for overlapping selectors. Missing fields are allowed; incompatible shapes or budget exhaustion return `Err(())`. `Projection::Unchanged` means no matching rule, `Projection::Filtered(None)` means matching rule without payload-byte replacement, and `Projection::Filtered(Some(bytes))` carries replacement JSON. The adapter strips selected MQTT 5 properties even for `Filtered(None)`.

Resource bounds are checked before compiling filters and during traversal; see the [policy limits](../../docs/policies.md#limits). The projection never mutates original queued messages or integration input.

Tests are in mod.rs, policies.rs and the broker wire suite. Follow [AGENTS.md](AGENTS.md) for schema and secret-handling invariants.

Integration validation requires TLS for non-loopback destinations unless the operator explicitly opts into plaintext. Target MQTT exports the original three telemetry topics by default; `forward_public_extensions` is an explicit opt-in.

Validate trusted proxies with IpNetwork::trusted_proxy. Strict rejection of universal and oddly spelled ranges is opt-in through mqtt.reject_universal_trusted_proxies; otherwise universal ranges load with a warning. Generic network parsing remains independent of the trust restriction.

Resolve ingress overrides and limits in ingress.rs. Keep state outside Config.

ingress.new_keys_per_ip_per_hour accepts 0 (disabled) through 65536 and defaults to 20.

Validate a nonzero hold duration when failed_logins_per_minute is enabled.

ingress.blocklist_path defaults to empty. Validate explicit files at broker startup. Only content can be reloaded.

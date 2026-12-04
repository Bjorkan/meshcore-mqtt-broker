# Migration and compatibility

The active broker on main is Rust/RMQTT, replacing TypeScript/Bun/Aedes. [RUST.md](../RUST.md) retains historical migration evidence. Current contracts: [configuration](configuration.md), [protocol](protocol.md), [policies](policies.md).

Existing numeric role: 1/2/3 (also quoted) still parses. Prefer policy: 1/2/3 or named policy; remove role when adding policy. Omitting both selects 3. Built-ins immutable. List-form allowed_iata, allowed_regions, IATA_whitelist, secondary_region and maxConnections remain supported where applicable; prefer canonical names. IATA allowlist cannot be disabled.

| Area | Deliberate current behavior |
| --- | --- |
| Retention | sender RETAIN preserved; no mandatory neighbors retain, topic cap or implicit 48-hour retained TTL; explicit MQTT 5 expiry |
| Target retention | original RETAIN, no generated clears; remote retains independently |
| Subscriber ACL | configurable grants and final recipient gate; broad SUBACK not authorization |
| Serial commands | canonical lowercase grant; mixed-case variants previously accepted by legacy admin may be denied |
| Session takeover | cross-username client-ID reuse discards prior state; same exact username can resume |
| Observer ownership | activates after CONNACK send, not during credential verification; exact-generation cleanup |
| TLS | outbound certificate/hostname checks mandatory |
| Resource limits | 32 topic levels, 128 unique subscriptions per session |

[Legacy wire matrix](../tests/fixtures/legacy-wire-matrix.json) and [deployment report](../tests/external/deployment-273.md) preserve specific historical evidence, not proof of all real hardware behavior. Before upgrade back up private config and pin previous image; expect local runtime state loss. See [deployment](deployment.md).

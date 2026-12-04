# MQTT authentication

This module identifies MQTT clients, verifies credentials and reserves subscriber connection slots. Observer ownership belongs to the broker's [ObserverRegistry](../broker/observer.rs), not authentication.

## Client types

### Observers

Observers use the username `v1_<64-hex-public-key>` and an Ed25519-signed
JWT-style password. Authentication verifies the key binding, issued-at time,
optional expiry, configured audience, and clock policy.

### Subscribers

Named subscribers are loaded from configuration. Passwords are compared in
constant time, compiled policies are attached to the resulting principal, and each account
has a process-local connection limit.

## Files

| File | Responsibility |
| --- | --- |
| [`mod.rs`](mod.rs) | Exposes `AuthService` and maps usernames to publisher or subscriber principals. |
| [`jwt.rs`](jwt.rs) | Parses and verifies observer tokens and claims. |
| [`subscribers.rs`](subscribers.rs) | Verifies subscriber credentials and tracks connection limits. |

Credential verification alone never transfers ownership. The broker activates ownership at ClientEstablished after successful CONNACK transmission. See the [protocol reference](../../../docs/protocol.md) for token encoding and the [broker adapter](../broker/README.md) for lifecycle.

See the parent [MQTT overview](../README.md) and
[`AGENTS.md`](AGENTS.md) for security invariants.

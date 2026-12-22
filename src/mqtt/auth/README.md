# Authentication internals

[MQTT implementation](../README.md) · [Client protocol](../../../docs/protocol.md)

Authentication answers who is connecting, not whether that connection currently owns an observer key. The broker adapter owns the latter decision through `ObserverRegistry`.

## Files and types

| File | Responsibility |
| --- | --- |
| [mod.rs](mod.rs) | `Principal` enum, `AuthService`, `principal_from_username` and token clock/audience rules |
| [jwt.rs](jwt.rs) | Header/Claims parsing and Ed25519 signature verification |
| [subscribers.rs](subscribers.rs) | `SubscriberConnections` and atomic connection admission/release |

`Principal::Subscriber` contains the exact configured username and `Arc<AccessPolicy>`. `Principal::Publisher` contains a normalized uppercase public key. `AuthService` holds `Arc<Config>` and `SubscriberConnections`.

`principal_from_username` reconstructs the principal from a known session username; it does not verify a password or reserve a connection. Use it only with an identity already authenticated by the broker. It is not a public authentication API.

## Subscriber path

`AuthService::authenticate` first looks up the exact subscriber username. `SubscriberConnections` compares the supplied password against the configured bytes using `subtle::ConstantTimeEq` after checking length. It then locks `Arc<Mutex<HashMap<String, HashMap<String, String>>>>`, mapping each exact connection-generation ID to its MQTT client ID. It checks the account limit and inserts the generation under the same lock. A handshake reusing the client ID of a reserved generation is a session takeover and is admitted at the limit; RMQTT disconnects the old generation, whose release frees its slot. Releasing a generation is idempotent and removes empty account entries.

Authentication failures must not reserve a slot or erase another generation. The adapter calls `release` on failed handshakes, disconnect and session termination, including MQTT 3.1.1 and MQTT 5.

## Observer path

The username must begin with v1_ and contain a 64-hex key. `jwt::verify_token` decodes two unpadded base64url JSON components and a hex-encoded 64-byte signature. Header alg/typ and publicKey binding are checked, and ed25519-dalek strictly verifies the literal header.claims bytes. `AuthService` then checks exact configured audience and iat policy (configurable future skew, lifetime and maximum age). JWT expiry is checked by the verifier.

A successful result only identifies a publisher. Ownership activates in `ClientEstablished` after successful CONNACK send; pending authentication cannot invalidate an established observer. See [broker lifecycle](../broker/README.md). Never log credentials, JWTs or signing keys.

Unit tests exercise credential failures, clock/audience validation and generation-specific subscriber `release`; wire tests cover actual handshake failures. Follow [AGENTS.md](AGENTS.md).

Weak Ed25519 keys and signatures are rejected.

Observer tokens are limited to 4096 bytes. Require a positive integer iat. Set auth.require_exp to true to require exp. When supplied, exp must be an integer at least as large as iat. Reject now > exp. By default exp minus iat may be at most seven days. The future clock ceiling defaults to unlimited. Set auth.max_iat_ahead_seconds to 300 to retain the previous policy. With unlimited skew, future-dated credentials may remain valid past seven days from login. By default a token without exp has no age cutoff unless auth.token_max_age_seconds is positive. The age counts from iat, so with auth.max_iat_ahead_seconds at 0 a token with a far-future iat and no exp does not age out; set a nonzero skew limit (for example 300) alongside a max age. Explicit null is always invalid. Missing exp with auth.require_exp enabled returns AUTH_INVALID_TOKEN.

Use observer_key for candidate lookups only. Successful authentication is required before committing an admission.

The broker receives an admitted-clock flag from the same verified claims. Never decode a second token or record clock skew before all admission checks pass.

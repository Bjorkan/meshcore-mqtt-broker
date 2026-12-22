# MQTT authentication instructions

This directory owns observer JWT verification, subscriber credentials and
connection limits. Established observer ownership lives in the broker
layer's single registry; authentication only verifies credentials.

- Observer usernames are `v1_<64-hex-public-key>`. JWT header is exactly
  Ed25519/JWT; use unpadded base64url header and claims, hexadecimal 64-byte signature, and verify the literal header.claims bytes. Claims bind `publicKey` and enforce integer `iat`, optional `exp` by default, exact configured audience (explicit empty disables only audience check), configurable future skew and declared lifetime and optional positive maximum age. Preserve stable `AUTH_*` errors.
- Subscriber passwords use constant-time byte comparison after checking length. Exact username lookup and `SubscriberConnections` admission must check the limit and reserve the exact generation under one lock. Only a reconnect reusing the client ID of one of the account's reserved generations may exceed the limit (session takeover). Subscriber names cannot shadow the `v1_` namespace. Failed auth must not reserve or erase a valid slot; failed post-auth handshakes, disconnect and session termination release only their own reservation.
- `principal_from_username` reconstructs a principal from an already authenticated session identity; it is not credential verification. Pending observer authentication must never activate ownership. The broker registry handles establishment, takeover and generation-aware cleanup; do not reintroduce auth-side ownership maps or restoration logic.
- Review `jwt.rs`, `subscribers.rs` and `mod.rs` together when changing auth
  flow. Require malformed-token, boundary-time, wrong-key,
  subscriber-limit and real post-auth handshake-failure tests for MQTT 3.1.1 and MQTT 5; do not log tokens or credentials.

Use Ed25519 `verify_strict` for observer JWT verification; cover weak-key rejection with a negative regression.

Observer tokens are limited to 4096 bytes. Require a positive integer iat. Set auth.require_exp to true to require exp. When supplied, exp must be an integer at least as large as iat. Reject now > exp. By default exp minus iat may be at most seven days. The future clock ceiling defaults to unlimited. Set auth.max_iat_ahead_seconds to 300 to retain the previous policy. With unlimited skew, future-dated credentials may remain valid past seven days from login. By default a token without exp has no age cutoff unless auth.token_max_age_seconds is positive. The age counts from iat, so with auth.max_iat_ahead_seconds at 0 a token with a far-future iat and no exp does not age out; set a nonzero skew limit (for example 300) alongside a max age. Explicit null is always invalid. Missing exp with auth.require_exp enabled returns AUTH_INVALID_TOKEN.

Use observer_key for candidate lookups only. Successful authentication is required before committing an admission.

The broker receives an admitted-clock flag from the same verified claims. Never decode a second token or record clock skew before all admission checks pass.

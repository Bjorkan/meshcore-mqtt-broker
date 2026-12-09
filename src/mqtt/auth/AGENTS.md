# MQTT authentication instructions

This directory owns observer JWT verification, subscriber credentials and
connection limits. Established observer ownership lives in the broker
layer's single registry; authentication only verifies credentials.

- Observer usernames are `v1_<64-hex-public-key>`. JWT header is exactly
  Ed25519/JWT; use unpadded base64url header and claims, hexadecimal 64-byte signature, and verify the literal header.claims bytes. Claims bind `publicKey` and enforce integer `iat`, optional `exp`, exact configured audience (explicit empty disables only audience check), 300-second future skew and optional positive maximum age. Preserve stable `AUTH_*` errors.
- Subscriber passwords use constant-time byte comparison after checking length. Exact username lookup and `SubscriberConnections` admission must check the limit and reserve the exact generation under one lock. Subscriber names cannot shadow the `v1_` namespace. Failed auth must not reserve or erase a valid slot; failed post-auth handshakes, disconnect and session termination release only their own reservation.
- `principal_from_username` reconstructs a principal from an already authenticated session identity; it is not credential verification. Pending observer authentication must never activate ownership. The broker registry handles establishment, takeover and generation-aware cleanup; do not reintroduce auth-side ownership maps or restoration logic.
- Review `jwt.rs`, `subscribers.rs` and `mod.rs` together when changing auth
  flow. Require malformed-token, boundary-time, wrong-key,
  subscriber-limit and real post-auth handshake-failure tests for MQTT 3.1.1 and MQTT 5; do not log tokens or credentials.

Use Ed25519 `verify_strict` for observer JWT verification; cover weak-key rejection with a negative regression.

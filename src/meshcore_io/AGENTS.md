# MeshCore.io module instructions

This directory owns validated MQTT ingress, firmware ADVERT decoding, radio
state, signing, HTTP upload classification, bounded queues, workers and their
shutdown. Follow `src/AGENTS.md` as well. The broker supplies accepted original observer publications, excludes `meshcore/test/`, and never supplies subscriber-projected copies.

- `signing.rs` and `poster.rs` preserve the exact signed JSON fields `data`,
  `signature` and `publicKey`, signing Ed25519 over SHA-256(data). Preserve seed and valid expanded-key compatibility, bounded response diagnostics and dry-run semantics. Never log configured private key material.
- Observer `status` supplies radio parameters used by later `packets` ADVERT
  ingress. Missing/late radio state is retryable; malformed bytes and invalid
  signatures are terminal.
- Keep the accepted JSON object and matching `origin_id` contract; preserve the `raw`, `packet`, `payload`, `data` aliases and supported hex forms. Do not revive standalone hex/JSON-string or topic-only identity fallbacks. Keep `UploadJob` limited to queue/signing inputs; decoded advert names/coordinates are not separately uploaded. Preserve signature, supported advert type and coordinate-length checks.
- `ingress.rs`, `advert.rs` and `radio.rs` must be reviewed together when a
  firmware format changes. Keep legacy comma-separated and labelled radio
  forms covered by tests.
- `queue.rs` and `runtime.rs` own process-local dedup, cooldown, capacity,
  retry/backoff, counters and worker lifecycle. Keep ingress and job capacities, cache eviction/expiry, per-node cooldown, and atomic job claiming. Process network work outside the state mutex. Queue admission is not upload completion; `completedUploads` includes terminal HTTP rejections, not just accepted uploads. Shutdown stops admission, cancels in-flight HTTP and joins owned tasks.
- HTTP 408/429/5xx and transport failures can retry, subject to API-code precedence and attempt limits. `NODES_INSERTED` is accepted; `ERR_ADVERT_*`, `ERR_COORDS_*`, other 2xx and other 4xx responses are terminal rejections. Dry-run signs locally without HTTP and completes without remote acceptance. Ingress retries for missing radio state or upload capacity are distinct from HTTP upload attempts. Parse and classify a response once in
  `poster.rs`; queue code must not infer outcomes from response text.
- Changes require focused parser/signing/queue tests plus the full
  `meshcore_io` unit suite. Do not add persistence, unbounded queues, detached
  tasks, speculative traits or extra worker processes.

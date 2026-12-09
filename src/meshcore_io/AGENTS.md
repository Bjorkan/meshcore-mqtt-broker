# MeshCore.io module instructions

This directory owns validated MQTT ingress, firmware ADVERT decoding, radio
state, signing, HTTP upload classification, bounded queues, workers and their
shutdown. Follow `src/AGENTS.md` as well. The broker supplies accepted original observer publications, excludes `meshcore/test/`, and never supplies subscriber-projected copies.

- `signing.rs` and `poster.rs` preserve the exact signed JSON fields `data`,
  `signature` and `publicKey`, signing Ed25519 over SHA-256(data). Preserve seed and valid expanded-key compatibility, bounded response diagnostics and dry-run semantics. Never log configured private key material.
- Observer `status` supplies radio parameters used by later `packets` ADVERT
  ingress. Missing/late radio state is retryable; malformed bytes and invalid
  signatures are terminal.
- Only the crate-internal broker adapter may offer ingress. Use the already-authorized topic identity; the ACL (not this integration) verifies any supplied packet origin_id and requires it on status. Do not repeat payload identity validation here. Ignore packet keepalives and retained clears. Extract only `raw` hex (upper/lowercase, ASCII spaces) and `radio` four-number CSV with older CSV unit normalization. Do not revive decoded aliases, hex prefixes, standalone text, labeled radio strings or direct radio fields. Keep `UploadJob` limited to queue/signing inputs; decoded advert names/coordinates are not separately uploaded. Preserve signature, supported advert type and coordinate-length checks.
- `ingress.rs`, `advert.rs` and `radio.rs` must be reviewed together when a
  firmware format changes. Keep the actual four-value CSV and its unit normalization covered by tests.
- `queue.rs` and `runtime.rs` own process-local dedup, capacity,
  fixed-delay retry, counters and worker lifecycle. Keep fixed 1024-entry/16 KiB ingress admission, exact non-test status/packets topics, configured upload capacity (at most 4096), size-bounded cache eviction, one outstanding job per node and atomic job claiming. The single ingress worker owns the removed entry until completion/retry, without a cleanup timer. Do not reintroduce synthetic row IDs, per-entry processing flags, a redundant cooldown or a separate cleanup task. Process network work outside the state mutex. Queue admission is not upload completion; `completedUploads` includes terminal HTTP rejections, not just accepted uploads. Shutdown stops admission, aborts and joins owned tasks, cancelling in-flight HTTP.
- HTTP 408/429/5xx and transport failures can retry, subject to API-code precedence and attempt limits. `NODES_INSERTED` is accepted; `ERR_ADVERT_*`, `ERR_COORDS_*`, other 2xx and other 4xx responses are terminal rejections. Dry-run signs locally without HTTP and completes without remote acceptance. Only missing radio state may retry ingress, distinct from HTTP upload attempts. Drop work at upload capacity. Parse and classify a response once in
  `poster.rs`; queue code must not infer outcomes from response text.
- Changes require focused parser/signing/queue tests plus the full
  `meshcore_io` unit suite. Do not add persistence, unbounded queues, detached
  tasks, speculative traits or extra worker processes.

Keep `completedUploads` compatible and expose accepted/rejected/dry-run separately. Use one ingress loss counter; aggregate recurring warnings with the reason. Ignore non-ADVERT traffic and do not parse unsupported formats for metrics. Do not follow HTTP redirects or accept positive API codes on unsuccessful HTTP statuses.

Scope radio state to canonical IATA, public key and exact MQTT connection generation. Only a missing sample may retry for a late same-generation status. Follow the reference uploader's per-node terminal timestamp model; do not restore a separate MQTT-payload deduplication cache or an ingress capacity-retry mechanism.

Use monotonic time for retry deadlines and the 72-hour advert watermark window. Check watermark age on admission; do not add a cleanup worker. Both caches still have size limits. Terminal rejections and dry-run advance the same timestamp history as successful uploads, but exhausted transient retries do not. Keep ingress separate from HTTP workers so endpoint latency does not block radio processing.

Use strict Ed25519 verification for ADVERTs; keep weak-key rejection covered by a regression.

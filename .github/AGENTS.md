# Automation instructions

Applies under `.github/`, in addition to root `AGENTS.md`.

- `workflows/build-image-broker.yml` calls reusable Rust CI (`ci.yml`) and the `cargo-deny` dependency-security policy (`dependency-security.yml`). Preserve both as release and PR-image dependencies.
- PR jobs **must not receive registry secrets or publish rights**. Keep tokenless Trivy scanning of the built PR image and authenticated container smoke testing.
- Release only from the trusted `main` branch under existing workflow guards. Preserve AMD64/ARM64 digest scanning, attestations/SBOM, smoke tests and safe final manifest promotion. Do not weaken vulnerability gates to silence CI.
- Pin third-party GitHub Actions by commit SHA. Rust 1.99.0 is pinned by `rust-toolchain.toml`. Keep concurrency, cancellations and job timeouts.
- Keep workflow path filters accurate, including scoped agent instructions, docs and vendor paths where appropriate. Remove references to deleted migration documents when maintaining filters. Documentation-only edits may run PR checks but must not publish a new image from `main` solely because docs changed.
- `workflows/documentation.yml` runs `scripts/check-doc-links.py` with read-only permissions on PRs and main pushes. It checks local inline Markdown links outside fences and vendor; it does not prove heading anchors, external URLs or semantic accuracy.
- `ci.yml` runs `scripts/verify-vendored-rmqtt.sh` before compilation. Keep the pinned registry archive SHA-256, patch application and full-tree comparison (documented license exception only); never loosen verification to accommodate undocumented vendor edits.
- `autofixCI.yml` may format PRs, not push on `main`.
- `scripts/host-smoke.sh` and `scripts/container-smoke.sh` must exercise real binary/container behavior. The container MQTT smoke script must complete MQTT CONNECT/SUBSCRIBE/PUBLISH over negotiated WebSocket, not only HTTP 101.
- Validate YAML, shell and Python scripts where possible. Never commit secrets or real JWTs into `fixtures/`, or print secret values in logs. Check the actual workflow results before claiming CI is green.

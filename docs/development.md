# Development and verification

[Home](../README.md) · [All documentation](README.md)

Start with [architecture](architecture.md) and the [source module map](../src/README.md) to understand the implementation.

Follow [AGENTS.md](../AGENTS.md) and the nearest scoped instructions. Use the exact compiler in [rust-toolchain.toml](../rust-toolchain.toml), locked Cargo resolution and focused PRs.

## Run from source

Clone the repository, install Rust through rustup and prepare config.yaml using the [configuration guide](configuration.md). The repository pins the compiler version. Cargo uses Cargo.lock to resolve dependencies reproducibly.

The broker reads `/run/configs/meshcore-mqtt-broker-config.yaml` by default, so point it at your file with `MESHCORE_CONFIG`:

```sh
MESHCORE_CONFIG=config.yaml cargo run --locked --release
```

All settings, including `broker.log_level`, come from that file.

## Verification before a PR

Run from the repository root:

```sh
cargo fmt --all -- --check
cargo check --all-targets --locked
cargo clippy --all-targets --locked -- -D warnings
cargo test --all-targets --locked
cargo test --doc --locked
cargo build --release --locked
docker compose -f compose.yaml.example config --quiet
bash .github/scripts/verify-vendored-rmqtt.sh
bash .github/scripts/host-smoke.sh
cargo deny check advisories licenses sources
python3 .github/scripts/check-doc-links.py
```

Use cargo-deny version pinned by [dependency-security.yml](../.github/workflows/dependency-security.yml). Host smoke expects release binary and local networking. [External checks](../tests/external/README.md) exercise Paho, outbound TLS and signed HTTP; physical firmware and real ARM64 checks are separate from synthetic tests.

## Tests

Unit tests cover config, policy filters/projection, JWT verification and integration logic. [broker_core.rs](../tests/broker_core.rs) exercises MQTT over WebSocket, both versions for generation/session-sensitive paths, RETAIN normalization, absence of retained replay, Wills, cross-account isolation and resource bounds. [target_network.rs](../tests/target_network.rs) covers outbound MQTT network behavior. Preserve negative tests and deterministic race synchronization. Final wire filtering alone does not prove pre-enqueue filtering; invalid passwords do not prove post-auth cleanup.

## Vendor maintenance and release

[THIRD_PARTY_NOTICES.md](../THIRD_PARTY_NOTICES.md) records official crate version/checksum, patch and attribution. Cargo uses local patched RMQTT. For any vendor edit verify pristine archive checksum, regenerate vendor/rmqtt.patch from intentional differences, run verification script. It compares patched upstream tree and documented license exception. Do not broaden exclusions or change checksum to fit a download.

[CI workflow](../.github/workflows/ci.yml) runs locked compiler checks, tests, vendor verification, release build, Compose and host smoke. [Image workflow](../.github/workflows/build-image-broker.yml) depends on it and dependency checks; PR images build/scan/smoke without registry secrets. Trusted main releases stage AMD64/ARM64 images, scan exact digests and promote only verified manifests. Markdown-only edits under src/ and tests/ are excluded from main image triggers; edits to the image workflow itself still trigger its normal release checks. Documentation changes still run the dedicated link workflow.

## Documentation ownership

Root README is the overview and starting point; [docs index](README.md) links authoritative references. Module READMEs explain responsibilities, AGENTS.md files prescribe invariants. Update affected references with behavior changes. The lightweight link check verifies local inline Markdown links/images outside fenced code and vendor; it does not validate anchors, external sites or semantic correctness.

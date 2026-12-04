#!/usr/bin/env bash
# Verifies that vendor/rmqtt is exactly the official crates.io rmqtt 0.24.0
# archive plus the documented local modifications in vendor/rmqtt.patch.
#
# 1. Downloads the rmqtt 0.24.0 crate from the official distribution endpoint.
# 2. Verifies its SHA-256 checksum against the pinned value below (aborts on
#    mismatch; the checksum is never derived from the download itself).
# 3. Extracts the pristine archive, applies vendor/rmqtt.patch, and diffs the
#    result against vendor/rmqtt.
#
# The only accepted tree difference is vendor/rmqtt/LICENSE: the registry
# archive omits it, and the file is the upstream repository MIT license that
# accompanies the vendored source (see THIRD_PARTY_NOTICES.md). No other
# files may be added, removed, or modified outside vendor/rmqtt.patch.
#
# Note: the upstream archive mixes LF and CRLF line endings between files.
# vendor/rmqtt.patch preserves each file's original endings byte-for-byte, so
# no line-ending normalization is applied anywhere in this script.
set -euo pipefail

EXPECTED_SHA="cfcb1b8c14ed8f7111a1a5abdf059b4fd42f11b2c3feceadb386f2aca7b27fc8"
CRATE_URL="https://crates.io/api/v1/crates/rmqtt/0.24.0/download"
PATCH="vendor/rmqtt.patch"
VENDORED="vendor/rmqtt"

if [ ! -f "${PATCH}" ]; then
  echo "verify-vendored-rmqtt: missing ${PATCH}" >&2
  exit 1
fi
if [ ! -s "${VENDORED}/LICENSE" ]; then
  echo "verify-vendored-rmqtt: missing or empty ${VENDORED}/LICENSE" >&2
  exit 1
fi

WORK="$(mktemp -d)"
cleanup() {
  rm -rf "${WORK}"
}
trap cleanup EXIT

ARCHIVE="${WORK}/rmqtt-0.24.0.crate"
echo "verify-vendored-rmqtt: downloading rmqtt 0.24.0 from crates.io"
curl --fail --silent --show-error --location --output "${ARCHIVE}" "${CRATE_URL}"

echo "verify-vendored-rmqtt: checking SHA-256 checksum"
echo "${EXPECTED_SHA}  ${ARCHIVE}" | sha256sum --check --status - \
  || { echo "verify-vendored-rmqtt: checksum mismatch" >&2; exit 1; }

echo "verify-vendored-rmqtt: extracting pristine archive"
tar -xzf "${ARCHIVE}" -C "${WORK}"
PRISTINE="${WORK}/rmqtt-0.24.0"
test -d "${PRISTINE}/src" || { echo "verify-vendored-rmqtt: unexpected archive layout" >&2; exit 1; }

echo "verify-vendored-rmqtt: applying ${PATCH} to pristine source"
patch --batch --strip=2 --directory="${PRISTINE}" < "${PATCH}"

echo "verify-vendored-rmqtt: comparing patched pristine source with ${VENDORED}"
if ! diff --recursive --exclude=LICENSE "${PRISTINE}" "${VENDORED}"; then
  echo "verify-vendored-rmqtt: MISMATCH between patched upstream and ${VENDORED}" >&2
  echo "verify-vendored-rmqtt: update ${PATCH} (and THIRD_PARTY_NOTICES.md if needed) so every intentional difference is documented" >&2
  exit 1
fi

echo "verify-vendored-rmqtt: OK (upstream 0.24.0 + patch == ${VENDORED}, LICENSE excepted)"

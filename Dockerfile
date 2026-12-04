FROM rust:1.99-bookworm@sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY vendor/rmqtt ./vendor/rmqtt
COPY src ./src
RUN set -eux; \
  cargo build --locked --release; \
  mkdir -p /runtime/usr/local/bin /runtime/etc/ssl/certs; \
  cp target/release/meshcore-mqtt-broker /runtime/usr/local/bin/; \
  cp /etc/ssl/certs/ca-certificates.crt /runtime/etc/ssl/certs/; \
  ldd target/release/meshcore-mqtt-broker \
    | awk '{ for (field = 1; field <= NF; field++) if ($field ~ /^\//) print $field }' \
    | xargs -r cp --parents --target-directory=/runtime

FROM scratch

COPY --from=builder /runtime /

ENV PATH="/usr/local/bin"
# The minimal scratch image carries no /usr/lib/ssl or hashed CA directory,
# so point OpenSSL-based native-tls explicitly at the bundled CA bundle that
# the builder stage copied in. This keeps Target `mqtts://` certificate
# validation (reject_unauthorized=true) working without a full distro rootfs.
ENV SSL_CERT_FILE="/etc/ssl/certs/ca-certificates.crt"
USER 65532:65532

EXPOSE 8883

HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 CMD ["/usr/local/bin/meshcore-mqtt-broker", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/meshcore-mqtt-broker"]

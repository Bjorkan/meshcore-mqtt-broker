# External integration checks

[Project home](../../README.md) · [Development and verification](../../docs/development.md)

The locked Rust suite remains the deterministic CI baseline. These checks add
real client, container and certificate boundaries without requiring production
credentials or services.

| Check | Boundary | Command |
| --- | --- | --- |
| Beacon/Paho | Actual Eclipse Paho Go client, firmware-style Ed25519 observer, `/mqtt`, QoS 0/1, reconnect and absence of retained replay | `tests/external/run-local-beacon-paho.sh` |
| Target MQTT TLS | Built nonroot `scratch` image, synthetic TLS MQTT server, positive CA/hostname and negative CA/hostname cases | `tests/external/run-target-tls.sh` |
| MeshCore.io | Real loopback HTTP requests, signed-body verification, 400/408/429/5xx classification, recovery and in-flight shutdown | `cargo test --locked meshcore_io` |
| Deployment WSS | Exact deployed image, isolated broker, actual Traefik TLS endpoint, synthetic Paho/observer traffic | `bash tests/external/run-deployment-wss.sh IMAGE HOSTNAME NETWORK` |
| MeshCore.io image | Exact image, MQTT advert ingress, signature-verifying HTTP server, terminal/retry/timeout/recovery/shutdown | `python3 tests/external/run-meshcore-http.py IMAGE PAHO_BINARY` |

The local Paho and Target TLS shell checks create temporary synthetic credentials/configuration and
clean up their process, image and container resources. The TLS check requires
Docker host networking (Linux), Go and OpenSSL. The Paho check requires Go and
`curl`. Public `wss://` reverse-proxy validation can use the Paho program
directly as described in the [Paho client guide](beacon-paho/README.md). See the [Target TLS guide](target-tls/README.md) for reusing an existing image or server.

These tests do not claim access to a production Beacon deployment, physical
observer hardware or the public MeshCore.io service. Hardware/service-specific
problems should be captured as separate reproducible issues; no production
secrets belong in fixtures or CI.

The deployment scripts run on a Linux Docker host. Build the Paho binary in
`beacon-paho` with `go build -o /tmp/meshcore-paho .`; set
`MESHCORE_PAHO_CLIENT=/tmp/meshcore-paho` to reuse it in the WSS and TLS scripts.
The HTTP image check also requires Python's `cryptography` package. The WSS
script creates a temporary path route on the supplied public hostname and
Docker network, verifies that it reaches the synthetic broker, then removes
its container and route. Production broker configuration and state are untouched.
Target and MeshCore.io forwarding are disabled in that WSS test.

Record results against the exact image digest or local image ID and commit when known.
Synthetic checks do not prove physical firmware behavior, production Beacon
reconnect behavior, or a real ARM64 deployment. Run those checks separately
where relevant; never inject failure tests into live integrations.

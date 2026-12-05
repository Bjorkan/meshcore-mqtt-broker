# Subscriber policies

[Home](../README.md) · [All documentation](README.md)

Use this guide to decide what an MQTT account can see or publish. For a first connection, see [connecting clients](protocol.md#connect-a-client). To configure account passwords and connection limits, see [configuration](configuration.md#authentication-and-subscribers).

Each subscriber uses exactly one policy, compiled at startup. No inheritance or per-account modification of policy contents. Observer JWT authorization is separate.

| ID | Read | Publish | Redaction |
| --- | --- | --- | --- |
| 1 (ADMIN) | #, $SYS/# including protected roots | meshcore/+/+/serial/commands | none |
| 2 (FULL_ACCESS) | meshcore/#, heartbeat/ (public only) | none | none |
| 3 (LIMITED, default) | same as 2 | none | status: stats/model/firmware_version; packets: snr/rssi/score; neighbors: neighbors[*].snr/rssi/score |

Built-ins are immutable and always present; identical definitions may be repeated (list ordering immaterial). [Canonical definitions](../src/config/builtin-policies.yaml). Legacy role 1/2/3 (also quoted) is an alias; specifying both role and policy fails startup. Omitting both selects 3.

## Example

Merge into the existing subscribers section and replace the placeholder password.

```yaml
subscribers:
  default_max_connections: 2
  policies:
    local_dashboard:
      subscribe: ["meshcore/JKG/#", "heartbeat/"]
      publish: []
      redact: {}
    packet_analyzer:
      subscribe: ["meshcore/+/+/packets"]
      publish: []
      redact:
        "meshcore/+/+/packets": [snr, rssi, score]
    regional_operator:
      subscribe: ["meshcore/JKG/+/serial/responses"]
      publish: ["meshcore/JKG/+/serial/commands"]
      redact: {}
  users:
    - username: dashboard
      password: "<replace-with-unique-secret>"
      policy: local_dashboard
```

For one observer replace the key wildcard with the full uppercase 64-hex key. Names are case-sensitive, start with an ASCII letter and contain at most 64 ASCII letters, digits, underscores or hyphens. All three definition fields are required; empty grant lists deny the operation. Empty redact means original payload. Null values, unknown fields, invalid IDs and duplicate normalized definitions are startup errors.

## Topic matching and protected routes

MQTT matching is case-sensitive: + matches exactly one level (including empty); final # matches zero or more. Leading wildcards do not match topics beginning with $. Subscribe explicitly to $SYS/# if granted. Shared and broker-specific share/queue/limit/exclusive filters are rejected. The trailing slash in heartbeat/ matters.

SUBACK is not proof of access. A subscriber with a nonempty read grant may request any ordinary valid filter, including # or an inaccessible exact topic; only concrete authorized messages arrive. A publish-only policy cannot subscribe. Public extension subtopics match public wildcard grants. For serial, internal and error roots the fourth level must be named literally by the matching grant (except policy 1). Classification is ASCII-insensitive but matching is case-sensitive. Error delivery is broker-source-only. Deprecated raw and the denied-Will sink are inaccessible to every account.

Publish grants cannot grant arbitrary telemetry: only serial commands to allowed primary IATAs, at most 4096 bytes, with matching case-sensitive grant. The built-in admin grant uses lowercase serial/commands; mixed-case variants are intentionally not authorized by it. Retained commands may execute again on reconnect. An authorized empty retained publish clears that exact topic.

## Redaction

Matching paths are unioned. A field name removes that field, a dotted path descends into objects, and [*] traverses an array (terminal [*] clears the array).

```yaml
redact:
  "meshcore/+/+/status": [stats.battery, model]
  "meshcore/+/+/neighbors": ["neighbors[*].snr"]
```

Segments contain ASCII letters, digits, underscore or hyphen, optionally ending in [*]. No arbitrary JSONPath, indices, regex or expressions. Field keys and MeshCore subtopic matching for redaction are ASCII-insensitive. Missing fields are allowed. Malformed JSON, duplicate keys, non-object JSON, incompatible path shapes or exceeded traversal budget drop that recipient copy; an authorized empty retained clear still passes.

For matching redaction rules, MQTT 5 User Properties, Response Topic and Correlation Data are also stripped even if selected fields are absent. Stored payload and original integration input remain unchanged. Other properties and payload fields remain. This is not comprehensive DLP: raw packet bytes and extension payloads can contain sensitive data. Omit entire topics when necessary.

## Limits

128 filters total across subscribe, publish and redact keys per policy; 256 selectors; 16 segments and 256 bytes per selector; 65536 traversal units per delivery (one per visited object plus one per key on each validation/removal pass). Filter length at most 65535 bytes and 32 levels; each session holds at most 128 unique filters. Updating a held filter does not consume capacity.

See [protocol](protocol.md), [configuration](configuration.md), [security](../SECURITY.md), [compiler](../src/config/policies.rs) and [delivery rules](../src/mqtt/policy/delivery.rs).

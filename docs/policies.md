# Subscriber policies

[Home](../README.md) · [All documentation](README.md)

Use this guide to decide what an MQTT account can see or publish. For a first connection, see [connecting clients](protocol.md#connect-a-client). To configure account passwords and connection limits, see [configuration](configuration.md#authentication-and-subscribers).

A policy is a reusable set of permissions. Assign the same policy to several accounts if they need identical access. Each subscriber uses exactly one policy; policies do not inherit from one another. Observer authentication and permissions are separate.

## Choose a built-in policy

Use one of these built-in policies if it meets your needs. Policy 3 is a good starting point for a read-only account that does not need detailed signal or device fields.

| ID | Read | Publish | Redaction |
| --- | --- | --- | --- |
| 1 (ADMIN) | #, $SYS/# including protected roots | meshcore/+/+/serial/commands | none |
| 2 (FULL_ACCESS) | meshcore/#, heartbeat/ (public only) | none | none |
| 3 (LIMITED, default) | same as 2 | none | status: stats/model/firmware_version; packets: snr/rssi/score; neighbors: neighbors[*].snr/rssi/score |

Built-ins are always available and cannot be modified. You can omit their definitions from your configuration, or repeat the exact definitions (list order does not matter). [Canonical definitions](../src/config/builtin-policies.yaml). Legacy role 1/2/3 (also quoted) is an alias; specifying both role and policy fails startup. Omitting both selects 3.

## Create your own policy

A named policy has three required settings:

| Setting | Meaning |
| --- | --- |
| subscribe | Which concrete topics a subscriber may receive |
| publish | Which allowed serial-command topics the subscriber may publish to |
| redact | Which JSON fields to remove from messages delivered to the subscriber |

For example, create a dashboard that reads public telemetry from Jönköping only, a packet-analysis policy that hides signal metrics, or a regional operator that can send commands. Merge these definitions into the existing subscribers section and replace the example password.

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

The dashboard account in this example uses local_dashboard. The other policies are available for assignment to additional accounts. For a single observer, replace the key wildcard in a filter with that observer's full uppercase 64-character hexadecimal public key. Names are case-sensitive, start with an ASCII letter and contain at most 64 ASCII letters, digits, underscores or hyphens. All three definition fields are required; empty grant lists deny the operation. Empty redact means original payload. Null values, unknown fields, invalid IDs and duplicate normalized definitions are startup errors.

## Topic matching and protected routes

A topic consists of levels separated by slashes. In a filter, + matches exactly one level (including an empty level), and a final # matches zero or more levels. MQTT matching is case-sensitive.

| Filter | Example scope |
| --- | --- |
| `meshcore/JKG/#` | All public telemetry in JKG |
| `meshcore/+/+/packets` | Packet messages from all allowed areas and observers |
| `meshcore/JKG/+/serial/responses` | Serial responses in JKG, explicitly granting a protected root |
| `heartbeat/` | The broker's periodic heartbeat |
| `$SYS/#` | System topics, if granted |

Leading wildcards do not match topics beginning with $. Subscribe explicitly to $SYS/# if granted. Shared and broker-specific share/queue/limit/exclusive filters are rejected. The trailing slash in heartbeat/ matters.

**A successful subscription is not proof of access.** SUBACK is the broker's acknowledgement of a subscription request. A subscriber with a nonempty read grant may request any ordinary valid filter, including # or an inaccessible exact topic; only concrete authorized messages arrive. A publish-only policy cannot subscribe. Public extension subtopics match public wildcard grants. For protected roots (serial, internal and error), the matching policy filter must explicitly name the fourth topic level, except for policy 1. For example, meshcore/JKG/# does not grant serial responses. Classification is ASCII-insensitive but matching is case-sensitive. Error delivery is broker-source-only. Deprecated raw and the denied-Will sink are inaccessible to every account.

Publish grants cannot grant arbitrary telemetry: only serial commands to allowed primary IATAs, at most 4096 bytes, with matching case-sensitive grant. The built-in admin grant uses lowercase serial/commands; mixed-case variants are intentionally not authorized by it. Retained messages are disabled, so commands are never replayed from retained storage. Empty commands follow the same validation regardless of RETAIN; ordinary MQTT session queues and retransmissions still apply.

## Redaction

Redaction removes selected fields from the copy delivered to a subscriber. It does not change the original message. If several rules match, the broker combines their field selections. A field name removes that field, a dotted path descends into objects, and [*] visits every array element (a terminal [*] clears the array).

```yaml
redact:
  "meshcore/+/+/status": [stats.battery, model]
  "meshcore/+/+/neighbors": ["neighbors[*].snr"]
```

For example, if the neighbors payload contains the following fields:

```json
{"neighbors": [{"snr": 7, "name": "Node A"}]}
```

The rule neighbors[*].snr produces the following recipient copy:

```json
{"neighbors": [{"name": "Node A"}]}
```

Segments contain ASCII letters, digits, underscore or hyphen, optionally ending in [*]. No arbitrary JSONPath, indices, regex or expressions. Field keys and MeshCore subtopic matching for redaction are ASCII-insensitive. Missing fields are allowed. Malformed JSON, duplicate keys, non-object JSON, incompatible path shapes or exceeded traversal budget drop that recipient copy. Incoming RETAIN does not change payload validation.

For matching redaction rules, MQTT 5 User Properties, Response Topic and Correlation Data are also stripped even if selected fields are absent. Stored payload and original integration input remain unchanged. Other properties and payload fields remain. This is field removal, not comprehensive data-loss prevention: raw packet bytes and extension payloads can contain sensitive data. Omit entire topics when necessary.

## Limits

| Limit | Maximum |
| --- | --- |
| Filters across subscribe, publish and redact keys per policy | 128 |
| Redaction selectors per policy | 256 |
| Selector length and depth | 256 bytes, 16 segments |
| Redaction traversal budget per delivery | 65536 units |
| MQTT filter length and depth | 65535 bytes, 32 levels |
| Unique subscriptions per session | 128 |

Traversal counts one unit per visited object plus one per key on each validation/removal pass. Updating a held subscription does not consume extra capacity.

See [protocol](protocol.md), [configuration](configuration.md), [security](../SECURITY.md), [compiler](../src/config/policies.rs) and [delivery rules](../src/mqtt/policy/delivery.rs).

Topic names and subscription filters, including configured policy filters, are limited to 256 UTF-8 bytes. Control characters are rejected before normalization. The same rules apply to Last Wills and resolved MQTT 5 aliases.

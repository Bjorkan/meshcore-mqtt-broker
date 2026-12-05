# MQTT policy instructions

This directory owns MeshCore topic parsing/canonicalization and pure PUBLISH
SUBSCRIBE and concrete delivery authorization. It must not own RMQTT sessions or async tasks.

- Preserve primary/secondary IATA normalization, observer public-key binding,
  `origin_id` checks (optional only for exact packets; reject conflicting or invalid supplied IDs), payload limits and intentionally allowed extension
  subtopics. Normalize IATA/key but preserve subtopic case. Classify protected roots ASCII-insensitively while matching ACL grants case-sensitively. Enforce depth before routing or parsing recursive filters.
- Observers may subscribe only to their own error/command routes while they own the key. A stale observer may receive its own exact broker-sourced error, not commands. Client publishes to broker-owned `/error`, `/internal` and `$SYS` stay forbidden; deprecated raw and denied-Will sink are inaccessible to all accounts. Subscriber publishing is limited to serial commands to allowed primary IATAs, at most 4096 bytes, with a matching case-sensitive policy grant.
- Apply compiled policy grants on concrete canonical topics. Except for policy 1, protected `serial`, `internal`, `error` require literal fourth-level grants; `$SYS` needs an explicit matching filter. `recipient_allows` has the full configuration/source/ownership context; earlier `delivery_allows` is not final authorization. Require explicit ownership and RETAIN inputs instead of convenience wrappers with implicit authorization assumptions. Redaction belongs to compiled policies and final broker delivery, not this pure policy module.
- Subscribe permission and eventual delivery visibility are separate checks;
  do not infer one from the other. Subscribers with a nonempty read grant may request ordinary valid wildcard filters, even inaccessible exact topics; publish-only accounts may not subscribe. Shared filters remain rejected. Preserve 32 topic levels and canonical topic checks.
- Topic/parser changes require allowed, denied, malformed and normalized tests
  plus named-policy wire tests, protected roots, system topics and retained/retransmitted delivery. Never add a default-allow path for an unknown
  topic shape.

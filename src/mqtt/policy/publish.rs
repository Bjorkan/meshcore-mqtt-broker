use super::topics::{MeshcoreTopic, normalized_topic, parse_meshcore_topic};
use super::{denied, denied_parsed};
use crate::config::{Config, MAX_TOPIC_LEVELS, topic_levels};
use crate::mqtt::auth::Principal;
use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};

pub(super) const SERIAL_MAX_BYTES: usize = 4_096;

/// Largest client payload `authorize_publish` can accept with this JSON
/// limit: neighbors raise it to the firmware buffer, and serial routes have
/// their own cap. Integrations must be able to send anything accepted.
pub fn max_accepted_payload_bytes(json_publish_max_bytes: usize) -> usize {
    json_publish_max_bytes
        .max(FIRMWARE_NEIGHBORS_JSON_BUFFER_BYTES)
        .max(SERIAL_MAX_BYTES)
}
pub(super) const FIRMWARE_NEIGHBORS_JSON_BUFFER_BYTES: usize = 10_240;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllowedPublish {
    pub topic: String,
}

/// Authorize a publication independently of the incoming MQTT RETAIN flag.
/// RETAIN is normalized by the broker adapter, not by policy.
pub fn authorize_publish(
    config: &Config,
    principal: &Principal,
    owns_observer: bool,
    topic: &str,
    payload: &[u8],
) -> Result<AllowedPublish, ObserverError> {
    // Bound recursive trie processing before any publish is routed or
    // retained. This covers ordinary publishes, Last Wills (which share this
    // decision) and topic-alias-resolved names, which reach this check after
    // the codec resolves the alias to its concrete topic.
    if !crate::config::valid_topic_text(topic) {
        return Err(ObserverError::new(
            Code::PublishBadTopicShape,
            "Topic must be 1–256 UTF-8 bytes without control characters.",
        ));
    }
    if topic_levels(topic) > MAX_TOPIC_LEVELS {
        return Err(denied(
            Code::PublishBadTopicShape,
            format!("Publish topic exceeds the maximum of {MAX_TOPIC_LEVELS} topic levels."),
            topic,
        ));
    }
    match principal {
        Principal::Subscriber { policy, .. } => {
            let allowed = authorize_command_publish(config, topic, payload)?;
            if policy.can_publish(&allowed.topic) {
                Ok(allowed)
            } else {
                Err(denied(
                    Code::PublishReservedSubtopic,
                    "Command is outside the subscriber policy.",
                    topic,
                ))
            }
        }
        Principal::Publisher { public_key } => {
            authorize_observer_publish(config, public_key, owns_observer, topic, payload)
        }
    }
}

fn authorize_command_publish(
    config: &Config,
    topic: &str,
    payload: &[u8],
) -> Result<AllowedPublish, ObserverError> {
    let parsed = parse_meshcore_topic(topic).ok_or_else(|| {
        denied(
            Code::PublishBadTopicShape,
            "serial/commands topic must be meshcore/<allowed-IATA>/<PUBKEY>/serial/commands.",
            topic,
        )
    })?;
    if !parsed.subtopic.eq_ignore_ascii_case("serial/commands")
        || parsed.iata == "test"
        || !config.allowed_iata.contains(&parsed.iata)
    {
        return Err(denied(
            Code::PublishBadTopicShape,
            "serial/commands topic must be meshcore/<allowed-IATA>/<PUBKEY>/serial/commands.",
            topic,
        ));
    }
    if payload.len() > SERIAL_MAX_BYTES {
        return Err(denied(
            Code::PublishPayloadTooLarge,
            format!(
                "serial/commands payload of {} bytes exceeds {SERIAL_MAX_BYTES} bytes.",
                payload.len()
            ),
            topic,
        ));
    }
    Ok(AllowedPublish {
        topic: normalized_topic(&parsed),
    })
}

fn authorize_observer_publish(
    config: &Config,
    public_key: &str,
    owns_observer: bool,
    topic: &str,
    payload: &[u8],
) -> Result<AllowedPublish, ObserverError> {
    if !topic.starts_with("meshcore/") {
        return Err(denied(
            Code::PublishNotMeshcoreTopic,
            "Publishers can only publish to meshcore/<IATA>/<PUBKEY>/<subtopic>.",
            topic,
        ));
    }
    let parsed = parse_meshcore_topic(topic).ok_or_else(|| {
        denied(
            Code::PublishBadTopicShape,
            "Topic must be meshcore/<IATA>/<64-hex-PUBKEY>/<subtopic> without empty segments or wildcards.",
            topic,
        )
    })?;

    validate_iata(config, &parsed)?;
    if parsed.public_key != public_key.to_ascii_uppercase() {
        return Err(denied_parsed(
            Code::PublishKeyMismatch,
            "Public key in topic must match the authenticated public key.",
            &parsed,
        )
        .close());
    }
    if !owns_observer {
        return Err(denied_parsed(
            Code::PublishStaleConnection,
            "A newer connection owns this observer public key. Reconnect to take over.",
            &parsed,
        )
        .close());
    }

    let subtopic = parsed.subtopic.to_ascii_lowercase();
    let root = subtopic.split('/').next().unwrap_or_default();
    if subtopic == "error" || subtopic.starts_with("error/") {
        return Err(denied_parsed(
            Code::PublishReservedSubtopic,
            "error is a broker-owned subtopic: subscribe to receive denial codes, do not publish.",
            &parsed,
        ));
    }
    if root == "internal" {
        return Err(denied_parsed(
            Code::PublishReservedSubtopic,
            "internal is a broker-owned subtopic.",
            &parsed,
        ));
    }
    if subtopic == "serial/commands" {
        return Err(denied_parsed(
            Code::PublishReservedSubtopic,
            "serial/commands requires an authorized subscriber policy.",
            &parsed,
        ));
    }
    if root == "serial" && subtopic != "serial/responses" {
        return Err(denied_parsed(
            Code::PublishReservedSubtopic,
            format!(
                "Publisher serial subtopic is reserved: {}.",
                parsed.subtopic
            ),
            &parsed,
        ));
    }
    if root == "raw" {
        return Err(denied_parsed(
            Code::PublishReservedSubtopic,
            "raw is deprecated and always discarded: publish raw MeshCore bytes inside /packets JSON instead.",
            &parsed,
        ));
    }
    if subtopic == "serial/responses" {
        return authorize_serial_response(&parsed, payload);
    }

    let json_limit = if subtopic == "neighbors" {
        config
            .json_publish_max_bytes
            .max(FIRMWARE_NEIGHBORS_JSON_BUFFER_BYTES)
    } else {
        config.json_publish_max_bytes
    };
    if payload.len() > json_limit {
        return Err(denied_parsed(
            Code::PublishPayloadTooLarge,
            format!(
                "JSON publish of {} bytes exceeds {json_limit} bytes for {}.",
                payload.len(),
                parsed.subtopic
            ),
            &parsed,
        ));
    }
    validate_json_origin(payload, public_key, &parsed)?;
    Ok(AllowedPublish {
        topic: normalized_topic(&parsed),
    })
}

fn validate_iata(config: &Config, parsed: &MeshcoreTopic) -> Result<(), ObserverError> {
    if parsed.iata == "XXX" {
        return Err(denied_parsed(
            Code::PublishPlaceholderIata,
            "XXX is a placeholder - configure the observer's actual three-letter IATA location code in the observer settings.",
            parsed,
        )
        .close());
    }
    if parsed.iata == "test" {
        return if config.allow_test_ingress {
            Ok(())
        } else {
            Err(denied_parsed(
                Code::PublishTestIngressDisabled,
                "Test MQTT ingress is disabled on this broker.",
                parsed,
            ))
        };
    }
    if parsed.iata.len() != 3 || !parsed.iata.bytes().all(|value| value.is_ascii_uppercase()) {
        return Err(denied_parsed(
            Code::PublishInvalidIataFormat,
            format!(
                "IATA ingress must be exactly three uppercase letters, got {:?}.",
                parsed.iata
            ),
            parsed,
        )
        .close());
    }
    if let Some(primary) = config.secondary_iata.get(&parsed.iata) {
        return Err(denied_parsed(
            Code::PublishSecondaryIata,
            format!("Use primary IATA {primary} for {}", parsed.iata),
            parsed,
        ));
    }
    if !config.allowed_iata.contains(&parsed.iata) {
        let mut allowed = config.allowed_iata.iter().cloned().collect::<Vec<_>>();
        allowed.sort();
        return Err(denied_parsed(
            Code::PublishUnknownIata,
            format!(
                "IATA {} is not allowed on this broker (allowed: {}).",
                parsed.iata,
                allowed.join(", ")
            ),
            parsed,
        ));
    }
    Ok(())
}

fn authorize_serial_response(
    parsed: &MeshcoreTopic,
    payload: &[u8],
) -> Result<AllowedPublish, ObserverError> {
    if payload.len() > SERIAL_MAX_BYTES {
        return Err(denied_parsed(
            Code::PublishPayloadTooLarge,
            format!(
                "serial/responses payload of {} bytes exceeds {SERIAL_MAX_BYTES} bytes.",
                payload.len()
            ),
            parsed,
        ));
    }
    let text = std::str::from_utf8(payload).unwrap_or_default();
    let parts = text.split('.').collect::<Vec<_>>();
    if parts.len() != 3
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'_' | b'-'))
        })
    {
        return Err(denied_parsed(
            Code::PublishSerialResponseInvalid,
            "serial/responses payload must contain three base64url JWT parts.",
            parsed,
        ));
    }
    Ok(AllowedPublish {
        topic: normalized_topic(parsed),
    })
}

fn validate_json_origin(
    payload: &[u8],
    public_key: &str,
    parsed: &MeshcoreTopic,
) -> Result<(), ObserverError> {
    let TopLevelObject(object) = serde_json::from_slice(payload).map_err(|_| {
        denied_parsed(
            Code::PublishInvalidJson,
            "Payload must be a JSON object with a single origin_id.",
            parsed,
        )
    })?;
    // OffbandMesh packet envelopes omit origin_id: the authenticated
    // topic already identifies the observer. Other message types (including
    // signed polling envelopes) keep their existing identity requirement.
    let Some(origin) = object.get("origin_id") else {
        if parsed.subtopic == "packets" {
            return Ok(());
        }
        return Err(denied_parsed(
            Code::PublishOriginMissing,
            "Message must contain origin_id matching the authenticated public key.",
            parsed,
        ));
    };
    if origin.is_null() || origin.as_str() == Some("") {
        return Err(denied_parsed(
            Code::PublishOriginMissing,
            "Message must contain origin_id matching the authenticated public key.",
            parsed,
        ));
    }
    if !origin
        .as_str()
        .is_some_and(|value| value.eq_ignore_ascii_case(public_key))
    {
        return Err(denied_parsed(
            Code::PublishOriginMismatch,
            "origin_id must be a string matching the authenticated public key.",
            parsed,
        ));
    }
    Ok(())
}

/// A top-level JSON object that rejects a repeated `origin_id`. The broker
/// forwards the original bytes, so a duplicate must not be checked with one
/// value (serde keeps the last) and read downstream with another (some
/// parsers keep the first). Other keys keep serde's usual handling.
struct TopLevelObject(serde_json::Map<String, serde_json::Value>);

impl<'de> serde::Deserialize<'de> for TopLevelObject {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> serde::de::Visitor<'de> for ObjectVisitor {
            type Value = TopLevelObject;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object with at most one origin_id")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<TopLevelObject, A::Error> {
                let mut object = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<serde_json::Value>()?;
                    if key == "origin_id" && object.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate origin_id"));
                    }
                    object.insert(key, value);
                }
                Ok(TopLevelObject(object))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

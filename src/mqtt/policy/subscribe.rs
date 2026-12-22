use super::topics::parse_meshcore_topic;
use super::{denied, denied_iata};
use crate::config::{Config, MAX_TOPIC_LEVELS, ordinary_filter, topic_levels};
use crate::mqtt::auth::Principal;
use crate::mqtt::errors::{ObserverError, ObserverErrorCode as Code};

pub fn authorize_subscribe(
    config: &Config,
    principal: &Principal,
    owns_observer: bool,
    topic: &str,
) -> Result<(), ObserverError> {
    // Bound recursive trie processing before any subscription is admitted.
    // The RMQTT listener enforces the same bound; this check keeps the
    // authorization decision independent of listener configuration.
    if !crate::config::valid_topic_text(topic) {
        return Err(ObserverError::new(
            Code::PublishReservedSubtopic,
            "Topic must be 1–256 UTF-8 bytes without control characters.",
        ));
    }
    if topic_levels(topic) > MAX_TOPIC_LEVELS {
        return Err(denied(
            Code::PublishReservedSubtopic,
            format!("Subscription exceeds the maximum of {MAX_TOPIC_LEVELS} topic levels."),
            topic,
        ));
    }
    match principal {
        Principal::Publisher { public_key } => {
            authorize_observer_subscribe(config, public_key, owns_observer, topic)
        }
        // Like the reference broker, a filter that cannot deliver anything
        // to this account (no overlapping grant or region) is refused with
        // SUBACK 0x80; the connection and other subscriptions stay.
        Principal::Subscriber { policy, .. }
            if policy.has_read_grant() && ordinary_filter(topic) && policy.may_subscribe(topic) =>
        {
            Ok(())
        }
        Principal::Subscriber { .. } => Err(denied(
            Code::PublishReservedSubtopic,
            "Subscription is not authorized.",
            topic,
        )),
    }
}

fn authorize_observer_subscribe(
    config: &Config,
    public_key: &str,
    owns_observer: bool,
    topic: &str,
) -> Result<(), ObserverError> {
    if !owns_observer {
        return Err(denied(
            Code::PublishStaleConnection,
            "Publisher is not the active observer connection. Reconnect to take over.",
            topic,
        ));
    }
    let stripped = topic
        .strip_suffix("/#")
        .or_else(|| topic.strip_suffix("/+"))
        .unwrap_or(topic);
    let parsed = parse_meshcore_topic(stripped).ok_or_else(|| {
        denied(
            Code::PublishReservedSubtopic,
            "Observers can only subscribe to their own error and serial/commands topics.",
            topic,
        )
        .close()
    })?;
    if parsed.public_key != public_key.to_ascii_uppercase() {
        return Err(denied(
            Code::PublishReservedSubtopic,
            "Observers can only subscribe to their own topics.",
            topic,
        )
        .close());
    }
    let subtopic = parsed.subtopic.to_ascii_lowercase();
    if subtopic == "error" || subtopic.starts_with("error/") {
        return Ok(());
    }
    if subtopic == "serial/commands" {
        return if parsed.iata == "test" && config.allow_test_ingress
            || config.allowed_iata.contains(&parsed.iata)
        {
            Ok(())
        } else {
            Err(denied_iata(
                Code::PublishUnknownIata,
                "serial/commands requires an allowed observer IATA; fix the observer IATA to receive commands.",
                topic,
                &parsed.iata,
            ))
        };
    }
    Err(denied(
        Code::PublishReservedSubtopic,
        "Publisher clients are publish-only; observers can only subscribe to their own error and serial/commands topics.",
        topic,
    )
    .close())
}

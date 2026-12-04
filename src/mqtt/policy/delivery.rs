use super::topics::is_protected_root;
use crate::config::{Config, MAX_TOPIC_LEVELS};
use crate::mqtt::auth::Principal;

pub fn route_allows(principal: &Principal, topic: &str) -> bool {
    delivery_allows(principal, topic, true)
}

/// Early routing can check the recipient and topic. The final session gate
/// also has the publication source and the broker's primary-IATA settings.
pub fn delivery_allows(principal: &Principal, topic: &str, is_owner: bool) -> bool {
    allows(principal, topic, is_owner, None)
}

pub(crate) fn recipient_allows(
    config: &Config,
    principal: &Principal,
    topic: &str,
    is_owner: bool,
    system: bool,
) -> bool {
    allows(principal, topic, is_owner, Some((config, system)))
}

fn allows(
    principal: &Principal,
    topic: &str,
    is_owner: bool,
    source: Option<(&Config, bool)>,
) -> bool {
    if topic.len() > usize::from(u16::MAX)
        || topic.contains(['+', '#', '\0'])
        || topic.split('/').count() > MAX_TOPIC_LEVELS
    {
        return false;
    }
    if topic == "heartbeat/" || topic == "$SYS" || topic.starts_with("$SYS/") {
        return matches!(principal, Principal::Subscriber{policy,..} if policy.can_receive(topic,None));
    }
    // Delivery only sees canonical topic names. Borrow all four parts directly
    // because this check runs for every matching recipient.
    let mut parts = topic.splitn(4, '/');
    let (Some("meshcore"), Some(iata), Some(key), Some(subtopic)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if !(iata == "test" || iata.len() == 3 && iata.bytes().all(|c| c.is_ascii_uppercase()))
        || key.len() != 64
        || !key
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase())
        || subtopic.split('/').any(|s| s.trim().is_empty())
    {
        return false;
    }
    let root = subtopic.split('/').next().unwrap_or_default();
    if root.eq_ignore_ascii_case("raw") {
        return false;
    }
    if let Some((config, system)) = source {
        let permitted = if root.eq_ignore_ascii_case("error") {
            system
        } else {
            config.allowed_iata.contains(iata) || iata == "test" && config.allow_test_ingress
        };
        if !permitted {
            return false;
        }
    }
    match principal {
        Principal::Subscriber { policy, .. } => {
            policy.can_receive(topic, is_protected_root(root).then_some(root))
        }
        Principal::Publisher { public_key } => {
            public_key.eq_ignore_ascii_case(key)
                && (subtopic.eq_ignore_ascii_case("error")
                    || is_owner && subtopic.eq_ignore_ascii_case("serial/commands"))
        }
    }
}

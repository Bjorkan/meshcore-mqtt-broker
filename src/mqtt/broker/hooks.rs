use super::notifications::DenialNotifier;
use super::router::DENIED_WILL_SINK_TOPIC;
use super::status_guard::StatusGuard;
use crate::config::{Config, Projection};
use crate::meshcore_io::MeshcoreIoRuntime;
use crate::mqtt::auth::{AuthService, ObserverOwnership, Principal, principal_from_username};
use crate::mqtt::errors::ObserverError;
use crate::mqtt::policy::{
    authorize_publish_with_retain, authorize_subscribe, parse_meshcore_topic, recipient_allows,
};
use crate::target_mqtt::TargetBridge;
use async_trait::async_trait;
use bytes::Bytes;
use rmqtt::codec::v5::SubscribeAckReason;
use rmqtt::context::ServerContext;
use rmqtt::hook::{DeliveryDecision, Handler, HookResult, Parameter, Register, ReturnType, Type};
use rmqtt::types::{AuthResult, FromType, Publish, PublishAclResult, SubscribeReturn};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct MeshcoreHandler {
    config: Arc<Config>,
    auth: AuthService,
    scx: ServerContext,
    observer_sessions: Arc<Mutex<HashMap<String, rmqtt::types::Id>>>,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    status_guard: StatusGuard,
    notifications: DenialNotifier,
}

impl MeshcoreHandler {
    pub fn new(config: Arc<Config>, scx: ServerContext, ownership: ObserverOwnership) -> Self {
        Self {
            auth: AuthService::new(config.clone(), ownership),
            config,
            scx: scx.clone(),
            observer_sessions: Arc::new(Mutex::new(HashMap::new())),
            target: None,
            meshcore_io: None,
            status_guard: StatusGuard::new(),
            notifications: DenialNotifier::new(scx.clone()),
        }
    }

    pub fn with_integrations(
        mut self,
        target: Option<TargetBridge>,
        meshcore_io: Option<MeshcoreIoRuntime>,
    ) -> Self {
        self.target = target;
        self.meshcore_io = meshcore_io;
        self
    }

    pub fn observer_count(&self) -> usize {
        self.observer_sessions
            .lock()
            .expect("observer session lock")
            .len()
    }

    pub async fn register(&self) -> Box<dyn Register> {
        let register = self.scx.extends.hook_mgr().register();
        for typ in [
            Type::ClientAuthenticate,
            Type::ClientConnected,
            Type::HandshakeFailed,
            Type::ClientSubscribeCheckAcl,
            Type::MessagePublishCheckAcl,
            Type::MessagePublish,
            Type::BeforeDelivery,
            Type::RetainAuthorize,
            Type::ClientDisconnected,
            Type::SessionTerminated,
        ] {
            register
                .add_priority(typ, u32::MAX, Box::new(self.clone()))
                .await;
        }
        register.start().await;
        register
    }

    fn principal(&self, username: &str) -> Option<Principal> {
        principal_from_username(&self.config, username)
    }

    fn transform_and_forward(
        &self,
        principal: &Principal,
        owns_observer: bool,
        publish: &Publish,
    ) -> Result<Publish, ObserverError> {
        let allowed = authorize_publish_with_retain(
            &self.config,
            principal,
            owns_observer,
            publish.topic.as_ref(),
            publish.payload.as_ref(),
            publish.retain,
        )?;
        self.validate_status(principal, publish)?;

        let mut changed = publish.clone();
        changed.topic = allowed.topic.into();
        changed.retain = allowed.retain;

        if let Principal::Publisher { public_key } = principal {
            let topic = changed.topic.as_ref();
            if let Some(target) = &self.target {
                target.offer_publish_with_retain(
                    public_key,
                    topic,
                    changed.payload.clone(),
                    changed.retain,
                );
            }
            if !topic.starts_with("meshcore/test/")
                && let Some(meshcore_io) = &self.meshcore_io
            {
                meshcore_io.offer_publish(topic, changed.payload.as_ref());
            }
        }

        Ok(changed)
    }

    /// Recipient-aware pre-enqueue check for one retained publication.
    ///
    /// Uses the exact destination session generation (`id`), not a
    /// re-resolved session, together with the concrete retained topic. The
    /// stored retained value is never redacted here; recipient-specific
    /// projection stays in the final `BeforeDelivery` gate, which re-checks
    /// every publication at send time.
    fn retain_authorize(
        &self,
        id: &rmqtt::types::Id,
        from: &rmqtt::types::From,
        publish: &Publish,
    ) -> bool {
        let Some(principal) = self.principal(id.username_ref()) else {
            return false;
        };
        let owns = match &principal {
            Principal::Publisher { public_key } => {
                self.auth.is_observer_owner(public_key, &id.to_string())
            }
            _ => true,
        };
        recipient_allows(
            &self.config,
            &principal,
            publish.topic.as_ref(),
            owns,
            matches!(from.typ(), FromType::System),
        )
    }

    fn delivery_decision(
        &self,
        id: &rmqtt::types::Id,
        from: &rmqtt::types::From,
        publish: &Publish,
    ) -> DeliveryDecision {
        let Some(principal) = self.principal(id.username_ref()) else {
            return DeliveryDecision::Drop;
        };
        let owns = match &principal {
            Principal::Publisher { public_key } => {
                self.auth.is_observer_owner(public_key, &id.to_string())
            }
            _ => true,
        };
        let topic = publish.topic.as_ref();
        if !recipient_allows(
            &self.config,
            &principal,
            topic,
            owns,
            matches!(from.typ(), FromType::System),
        ) {
            return DeliveryDecision::Drop;
        }
        let Principal::Subscriber { policy, .. } = principal else {
            return DeliveryDecision::Unchanged;
        };
        match policy.projection(
            topic,
            &publish.payload,
            publish.retained_clear || publish.retain,
        ) {
            Err(()) => DeliveryDecision::Drop,
            Ok(Projection::Unchanged) => DeliveryDecision::Unchanged,
            Ok(Projection::Filtered(payload)) => {
                let mut filtered = publish.clone();
                if let Some(payload) = payload {
                    filtered.payload = payload.into();
                }
                if let Some(props) = &mut filtered.properties {
                    props.user_properties.clear();
                    props.response_topic = None;
                    props.correlation_data = None;
                }
                DeliveryDecision::Replace(filtered)
            }
        }
    }

    fn release(&self, id: &rmqtt::types::Id) {
        let connection_id = id.to_string();
        let principal = self.principal(id.username_ref());
        self.auth.release(&connection_id, id.username_ref());
        if let Some(Principal::Publisher { public_key }) = principal {
            let mut sessions = self
                .observer_sessions
                .lock()
                .expect("observer session lock");
            if sessions.get(&public_key) == Some(id) {
                sessions.remove(&public_key);
            }
        }
    }

    /// Reconcile observer state after a handshake failed post-authentication.
    ///
    /// Ownership activates at `ClientConnected`, so a handshake that fails
    /// earlier owns nothing and its cleanup is a no-op. If the handshake
    /// reached `ClientConnected` (ownership taken) and then failed before
    /// the CONNACK could be delivered, the failed generation is released;
    /// a surviving live peer for the same key may take the vacant slot
    /// back, but only when no newer generation owns the key. A newer
    /// established owner and unrelated users are never disturbed.
    async fn restore_observer_after_failed_handshake(&self, failed: &rmqtt::types::Id) {
        let Some(Principal::Publisher { public_key }) = self.principal(failed.username_ref())
        else {
            return;
        };
        let peer = self
            .scx
            .extends
            .shared()
            .await
            .entry(failed.clone())
            .session();
        let Some(peer) = peer else { return };
        // Never resurrect the failed generation itself.
        if peer.id == *failed {
            return;
        }
        // Only the same observer key qualifies (spelling may differ in case).
        let same_key = matches!(
            self.principal(peer.id.username_ref()),
            Some(Principal::Publisher { public_key: peer_key })
                if peer_key.eq_ignore_ascii_case(&public_key)
        );
        if !same_key {
            return;
        }
        // Only a live peer takes ownership back; an offline peer reclaims
        // the key when it reconnects.
        if peer.connected().await.unwrap_or(false)
            && self
                .auth
                .restore_observer_owner(&public_key, &peer.id.to_string())
        {
            let mut sessions = self
                .observer_sessions
                .lock()
                .expect("observer session lock");
            sessions.entry(public_key).or_insert(peer.id.clone());
        }
    }

    fn validate_status(
        &self,
        principal: &Principal,
        publish: &Publish,
    ) -> Result<(), ObserverError> {
        let Principal::Publisher { public_key } = principal else {
            return Ok(());
        };
        let Some(parsed) = parse_meshcore_topic(publish.topic.as_ref()) else {
            return Ok(());
        };
        if !parsed.subtopic.eq_ignore_ascii_case("status") {
            return Ok(());
        }
        self.status_guard
            .accept_status(public_key, publish.payload.as_ref())
            .map_err(|mut error| {
                error.topic = Some(String::from_utf8_lossy(publish.topic.as_bytes()).into_owned());
                error.iata = Some(parsed.iata);
                error
            })
    }

    pub async fn stop_delayed_closes(&self) {
        self.notifications.stop().await;
    }
}

#[async_trait]
impl Handler for MeshcoreHandler {
    async fn hook(&self, param: &Parameter, acc: Option<HookResult>) -> ReturnType {
        match param {
            Parameter::ClientAuthenticate(info) => {
                let username = info.username().map(AsRef::as_ref).unwrap_or_default();
                let password = info.password().map(AsRef::as_ref).unwrap_or_default();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                match self
                    .auth
                    .authenticate(&info.id().to_string(), username, password, now)
                {
                    Ok(_) => {
                        tracing::info!(client = %info.id(), "client authenticated");
                        // Ownership and takeover activate only at
                        // ClientConnected, once the session is stored.
                        // Credential verification alone must never disturb
                        // a surviving established observer.
                        (
                            false,
                            Some(HookResult::AuthResult(AuthResult::Allow(false, None))),
                        )
                    }
                    Err(error) => {
                        tracing::warn!(client = %info.id(), code = %error.code, detail = %error.message, "authentication denied");
                        (
                            false,
                            Some(HookResult::AuthResult(AuthResult::NotAuthorized)),
                        )
                    }
                }
            }
            Parameter::ClientSubscribeCheckAcl(session, subscribe) => {
                let username = session.id.username_ref();
                let Some(principal) = self.principal(username) else {
                    return (
                        false,
                        Some(HookResult::SubscribeAclResult(
                            SubscribeReturn::new_failure(SubscribeAckReason::NotAuthorized),
                        )),
                    );
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => self
                        .auth
                        .is_observer_owner(public_key, &session.id.to_string()),
                    _ => true,
                };
                match authorize_subscribe(
                    &self.config,
                    &principal,
                    owns,
                    subscribe.topic_filter.as_ref(),
                ) {
                    Ok(()) => (
                        false,
                        Some(HookResult::SubscribeAclResult(
                            SubscribeReturn::new_success(subscribe.opts.qos(), None),
                        )),
                    ),
                    Err(error) => {
                        tracing::warn!(client = %session.id, code = %error.code, topic = %subscribe.topic_filter, "subscription denied");
                        self.notifications.notify(session, &principal, &error).await;
                        if error.close {
                            // The legacy broker closed the observer socket when
                            // it subscribed outside its own error/serial topics.
                            self.notifications.close_after_flush(session.id.clone());
                        }
                        (
                            false,
                            Some(HookResult::SubscribeAclResult(
                                SubscribeReturn::new_failure(SubscribeAckReason::NotAuthorized),
                            )),
                        )
                    }
                }
            }
            Parameter::MessagePublishCheckAcl(session, publish) => {
                let Some(principal) = self.principal(session.id.username_ref()) else {
                    return (
                        false,
                        Some(HookResult::PublishAclResult(PublishAclResult::rejected(
                            true,
                            Some("[PUBLISH_UNKNOWN_CLIENT] authenticate first".into()),
                        ))),
                    );
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => self
                        .auth
                        .is_observer_owner(public_key, &session.id.to_string()),
                    _ => true,
                };
                match authorize_publish_with_retain(
                    &self.config,
                    &principal,
                    owns,
                    publish.topic.as_ref(),
                    publish.payload.as_ref(),
                    publish.retain,
                ) {
                    Ok(_) => {
                        // The legacy broker rejects status messages whose
                        // device timestamp is older than the newest accepted
                        // one per public key, before routing or forwarding.
                        if let Err(error) = self.validate_status(&principal, publish) {
                            tracing::warn!(client = %session.id, code = %error.code, topic = %publish.topic, "publish denied");
                            self.notifications.notify(session, &principal, &error).await;
                            return (
                                false,
                                Some(HookResult::PublishAclResult(PublishAclResult::rejected(
                                    false,
                                    Some(error.reason().into()),
                                ))),
                            );
                        }
                        (
                            false,
                            Some(HookResult::PublishAclResult(PublishAclResult::allow())),
                        )
                    }
                    Err(error) => {
                        tracing::warn!(client = %session.id, code = %error.code, topic = %publish.topic, "publish denied");
                        self.notifications.notify(session, &principal, &error).await;
                        if error.close {
                            self.notifications.close_after_flush(session.id.clone());
                        }
                        (
                            false,
                            Some(HookResult::PublishAclResult(PublishAclResult::rejected(
                                false,
                                Some(error.reason().into()),
                            ))),
                        )
                    }
                }
            }
            Parameter::MessagePublish(_, from, publish)
                if matches!(from.typ(), FromType::LastWill) =>
            {
                let Some(principal) = self.principal(from.id.username_ref()) else {
                    let mut denied = (*publish).clone();
                    denied.topic = DENIED_WILL_SINK_TOPIC.into();
                    denied.payload = Bytes::new();
                    denied.retain = false;
                    return (false, Some(HookResult::Publish(denied)));
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => self
                        .auth
                        .is_observer_owner(public_key, &from.id.to_string()),
                    _ => true,
                };
                match self.transform_and_forward(&principal, owns, publish) {
                    Ok(changed) => (false, Some(HookResult::Publish(changed))),
                    Err(error) => {
                        tracing::warn!(client = %from.id, code = %error.code, topic = %publish.topic, "last will denied");
                        let mut denied = (*publish).clone();
                        denied.topic = DENIED_WILL_SINK_TOPIC.into();
                        denied.payload = Bytes::new();
                        denied.retain = false;
                        (false, Some(HookResult::Publish(denied)))
                    }
                }
            }
            Parameter::MessagePublish(Some(session), _, publish) => {
                let Some(principal) = self.principal(session.id.username_ref()) else {
                    let mut denied = (*publish).clone();
                    denied.topic = DENIED_WILL_SINK_TOPIC.into();
                    denied.payload = Bytes::new();
                    denied.retain = false;
                    return (false, Some(HookResult::Publish(denied)));
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => self
                        .auth
                        .is_observer_owner(public_key, &session.id.to_string()),
                    _ => true,
                };
                if let Ok(changed) = self.transform_and_forward(&principal, owns, publish) {
                    (false, Some(HookResult::Publish(changed)))
                } else {
                    (false, None)
                }
            }
            Parameter::BeforeDelivery(session, from, publish) => {
                let decision = self.delivery_decision(&session.id, from, publish);
                (false, Some(HookResult::Delivery(decision)))
            }
            Parameter::RetainAuthorize(id, from, publish) => {
                let allow = self.retain_authorize(id, from, publish);
                (false, Some(HookResult::RetainAuthorize(allow)))
            }
            Parameter::HandshakeFailed(id) => {
                self.release(id);
                self.restore_observer_after_failed_handshake(id).await;
                (true, acc)
            }
            Parameter::ClientConnected(session) => {
                // Ownership activates exactly once per successful
                // handshake: the session is already stored in the shared
                // map, and the CONNACK has not been sent yet, so no normal
                // traffic could have been processed. A pending handshake
                // that never reaches this point owns nothing.
                if let Some(Principal::Publisher { public_key }) =
                    self.principal(session.id.username_ref())
                {
                    let id = session.id.clone();
                    self.auth
                        .activate_observer_owner(&public_key, &id.to_string());
                    let previous = self
                        .observer_sessions
                        .lock()
                        .expect("observer session lock")
                        .insert(public_key, id.clone());
                    if let Some(previous) =
                        previous.filter(|previous| previous.client_id != id.client_id)
                    {
                        super::kick_session(&self.scx, previous).await;
                    }
                }
                (true, acc)
            }
            Parameter::ClientDisconnected(session, _)
            | Parameter::SessionTerminated(session, _) => {
                self.release(&session.id);
                (true, acc)
            }
            _ => (true, acc),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HealthcheckConfig;
    use crate::mqtt::broker::notifications::{denial_iata, extract_topic_iata};
    use std::collections::HashSet;

    async fn test_handler() -> MeshcoreHandler {
        let config = Arc::new(Config {
            listener: "127.0.0.1:0".parse().unwrap(),
            trusted_proxies: Vec::new(),
            ws_max_payload_bytes: 65_536,
            json_publish_max_bytes: 8_192,
            broker_name: "test".into(),
            expected_audience: "".into(),
            token_max_age_seconds: 0,
            subscribers: HashMap::new(),
            allowed_iata: HashSet::new(),
            secondary_iata: HashMap::new(),
            allow_test_ingress: false,
            target_mqtt: Default::default(),
            meshcore_io: Default::default(),
            healthcheck: HealthcheckConfig {
                url: "http://127.0.0.1:8883/status".into(),
                timeout_ms: 8_000,
            },
        });
        let scx = ServerContext::new().build().await;
        MeshcoreHandler::new(config, scx, ObserverOwnership::default())
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_aborts_a_scheduled_denial_close() {
        let handler = test_handler().await;
        handler
            .notifications
            .close_after_flush(rmqtt::types::Id::from(0, "client".into()));
        assert_eq!(handler.notifications.delayed_close_count(), 1);
        handler.stop_delayed_closes().await;
        assert_eq!(handler.notifications.delayed_close_count(), 0);
    }

    #[tokio::test]
    async fn retain_authorize_uses_the_exact_destination_generation() {
        use crate::config::Subscriber;
        use rmqtt::types::{From, Publish, TopicName};
        let key = "4852B69364572B52EFA1B6BB3E6D0ABED4F389A1CBFBB60A9BBA2CCE649CAF0E";
        let mut subscribers = HashMap::new();
        subscribers.insert(
            "full".into(),
            Subscriber {
                // Runtime-generated: no credential literal in test code.
                password: format!("hook-{}", uuid::Uuid::new_v4()),
                policy: crate::config::builtin("2"),
                max_connections: 2,
            },
        );
        let config = Arc::new(Config {
            listener: "127.0.0.1:0".parse().unwrap(),
            trusted_proxies: Vec::new(),
            ws_max_payload_bytes: 65_536,
            json_publish_max_bytes: 8_192,
            broker_name: "test".into(),
            expected_audience: "".into(),
            token_max_age_seconds: 0,
            subscribers,
            allowed_iata: HashSet::from(["STO".into()]),
            secondary_iata: HashMap::new(),
            allow_test_ingress: false,
            target_mqtt: Default::default(),
            meshcore_io: Default::default(),
            healthcheck: HealthcheckConfig {
                url: "http://127.0.0.1:8883/status".into(),
                timeout_ms: 8_000,
            },
        });
        let scx = ServerContext::new().build().await;
        let handler = MeshcoreHandler::new(config, scx, ObserverOwnership::default());
        let id = rmqtt::types::Id::new(0, 0, None, None, "client".into(), Some("full".into()));
        let publish = |topic: &str| {
            Publish::from(rmqtt::types::CodecPublish {
                dup: false,
                retain: true,
                qos: rmqtt::codec::types::QoS::AtMostOnce,
                topic: TopicName::from(topic.to_owned()),
                packet_id: None,
                payload: bytes::Bytes::from_static(b"{}"),
                properties: None,
            })
        };
        let system = From::from_system(id.clone());
        // Public topics pass; protected serial topics fail for policy 2 even
        // though the `#`-style filter would match them in the trie.
        assert!(handler.retain_authorize(
            &id,
            &system,
            &publish(&format!("meshcore/STO/{key}/packets"))
        ));
        assert!(!handler.retain_authorize(
            &id,
            &system,
            &publish(&format!("meshcore/STO/{key}/serial/commands"))
        ));
        // Unknown principals fail closed.
        let unknown =
            rmqtt::types::Id::new(0, 0, None, None, "client".into(), Some("ghost".into()));
        assert!(!handler.retain_authorize(
            &unknown,
            &system,
            &publish(&format!("meshcore/STO/{key}/packets"))
        ));
    }

    fn error_with(iata: Option<&str>, topic: Option<&str>) -> ObserverError {
        let mut error = ObserverError::new(
            crate::mqtt::errors::ObserverErrorCode::PublishInvalidJson,
            "x",
        );
        error.iata = iata.map(str::to_owned);
        error.topic = topic.map(str::to_owned);
        error
    }

    #[test]
    fn denial_iata_prefers_error_iata_then_topic_then_placeholder() {
        // Explicit denial IATA wins and is normalized.
        assert_eq!(
            denial_iata(&error_with(Some("sto"), Some("meshcore/STO/ABCD/packets"))),
            "STO"
        );
        // A denial without IATA recovers it from the denied topic.
        assert_eq!(
            denial_iata(&error_with(None, Some("meshcore/ARN/ABCD/packets"))),
            "ARN"
        );
        // Mixed-case topics normalize, test stays lowercase.
        assert_eq!(
            denial_iata(&error_with(None, Some("meshcore/tEsT/ABCD/packets"))),
            "test"
        );
        assert_eq!(
            denial_iata(&error_with(None, Some("meshcore/sto/ABCD/packets"))),
            "STO"
        );
        // Unusable IATA or topic falls back to the XXX placeholder.
        assert_eq!(
            denial_iata(&error_with(Some("AB"), Some("meshcore/AB/ABCD/packets"))),
            "XXX"
        );
        assert_eq!(
            denial_iata(&error_with(None, Some("meshcore/ABCD/packets"))),
            "XXX"
        );
        assert_eq!(denial_iata(&error_with(None, None)), "XXX");
        assert_eq!(denial_iata(&error_with(None, Some("other/topic"))), "XXX");
    }

    #[test]
    fn extract_topic_iata_requires_the_meshcore_shape() {
        assert_eq!(
            extract_topic_iata(Some("meshcore/STO/ABCD/packets")).as_deref(),
            Some("STO")
        );
        assert_eq!(
            extract_topic_iata(Some("meshcore/ARN/ABCD/x")).as_deref(),
            Some("ARN")
        );
        assert_eq!(
            extract_topic_iata(Some("meshcore/test/ABCD/packets")).as_deref(),
            Some("test")
        );
        assert_eq!(extract_topic_iata(Some("meshcore/STO")), None);
        assert_eq!(extract_topic_iata(Some("meshcore/ABCD")), None);
        assert_eq!(extract_topic_iata(Some("meshcore/AB/ABCD/x")), None);
        assert_eq!(extract_topic_iata(Some("meshcore/1234/ABCD/x")), None);
        assert_eq!(extract_topic_iata(None), None);
    }
}

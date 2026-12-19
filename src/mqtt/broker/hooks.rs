#[path = "revocation.rs"]
mod revocation;
use super::notifications::DenialNotifier;
use super::observer::ObserverRegistry;
use super::router::DENIED_WILL_SINK_TOPIC;
use crate::config::{Config, MAX_TOPIC_LEVELS, Projection, topic_levels};
use crate::meshcore_io::MeshcoreIoRuntime;
use crate::mqtt::auth::{AuthService, Principal, principal_from_username};
use crate::mqtt::errors::ObserverError;
use crate::mqtt::policy::{
    authorize_publish, authorize_subscribe, normalized_topic, parse_meshcore_topic,
    recipient_allows,
};
use crate::target_mqtt::TargetBridge;
use async_trait::async_trait;
use bytes::Bytes;
use rmqtt::codec::v5::SubscribeAckReason;
use rmqtt::context::ServerContext;
use rmqtt::hook::{DeliveryDecision, Handler, HookResult, Parameter, Register, ReturnType, Type};
use rmqtt::types::{AuthResult, FromType, Publish, PublishAclResult, SubscribeReturn};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone)]
pub struct MeshcoreHandler {
    ingress: crate::ingress::Ingress,
    sessions: revocation::Sessions,
    config: Arc<Config>,
    auth: AuthService,
    scx: ServerContext,
    observers: ObserverRegistry,
    target: Option<TargetBridge>,
    meshcore_io: Option<MeshcoreIoRuntime>,
    notifications: DenialNotifier,
}

impl MeshcoreHandler {
    pub fn new(config: Arc<Config>, scx: ServerContext, observers: ObserverRegistry) -> Self {
        Self {
            sessions: Default::default(),
            ingress: crate::ingress::Ingress::new(config.ingress.clone()),
            auth: AuthService::new(config.clone()),
            config,
            scx: scx.clone(),
            observers,
            target: None,
            meshcore_io: None,
            notifications: DenialNotifier::new(scx.clone()),
        }
    }

    /// Whether the per-minute [STATS] line (and what only it samples) is on.
    pub fn stats_log(&self) -> bool {
        self.config.stats_log
    }

    pub(crate) fn roles(&self) -> (usize, usize) {
        let sessions = self.sessions.lock().expect("sessions");
        let subscribers = sessions.values().filter(|s| s.subscriber).count();
        (sessions.len() - subscribers, subscribers)
    }
    /// Role of the authenticated generation behind one frontend transport,
    /// matched by its effective PROXY address. `Some(false)` when no
    /// generation matches (pre-authentication or already released), and
    /// `None` when several do, so the caller never guesses between them.
    pub(crate) fn transport_role(&self, addr: std::net::SocketAddr) -> Option<bool> {
        let sessions = self.sessions.lock().expect("sessions");
        let mut matches = sessions
            .iter()
            .filter(|(id, _)| id.remote_addr == Some(addr))
            .map(|(_, s)| s.subscriber);
        match (matches.next(), matches.next()) {
            (None, _) => Some(false),
            (Some(subscriber), None) => Some(subscriber),
            (Some(_), Some(_)) => None,
        }
    }
    pub fn ingress(&self) -> crate::ingress::Ingress {
        self.ingress.clone()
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

    /// The number of currently owned observer keys, read from the same
    /// authoritative registry as every authorization decision.
    pub fn observer_count(&self) -> usize {
        self.observers.len()
    }

    pub async fn register(&self) -> Box<dyn Register> {
        let register = self.scx.extends.hook_mgr().register();
        for typ in [
            Type::ClientAuthenticate,
            Type::ClientEstablished,
            Type::HandshakeFailed,
            Type::ConnectAbandoned,
            Type::ClientSubscribeCheckAcl,
            Type::MessagePublishCheckAcl,
            Type::MessagePublish,
            Type::BeforeDelivery,
            Type::MessageDropped,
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
        generation: &rmqtt::types::Id,
        publish: &Publish,
    ) -> Result<Publish, ObserverError> {
        let blocked = || {
            ObserverError::new(
                crate::mqtt::errors::ObserverErrorCode::PublishStaleConnection,
                "Session revoked.",
            )
        };
        if self.revoked(generation, &self.ingress.rules()) {
            return Err(blocked());
        }
        if let Principal::Publisher { public_key } = principal
            && owns_observer
        {
            let addr = generation.remote_addr.ok_or_else(|| {
                ObserverError::new(
                    crate::mqtt::errors::ObserverErrorCode::PublishInternalError,
                    "Client address unavailable.",
                )
            })?;
            if !self
                .ingress
                .spend_publish(addr.ip(), public_key, std::time::Instant::now())
            {
                return Err(ObserverError::new(
                    crate::mqtt::errors::ObserverErrorCode::PublishRateLimited,
                    "Observer publication budget exhausted.",
                ));
            }
        }
        let allowed = authorize_publish(
            &self.config,
            principal,
            owns_observer,
            publish.topic.as_ref(),
            publish.payload.as_ref(),
        )?;

        // Pin the latest revision through the synchronous commit and offers.
        let rules = self.ingress.rules();
        if self.revoked(generation, &rules) {
            return Err(blocked());
        }
        let mut changed = publish.clone();
        changed.topic = allowed.topic.into();
        // RETAIN is a protocol compatibility input only, never a delivery flag.
        changed.retain = false;
        changed.retained_clear = false;

        if let Principal::Publisher { public_key } = principal
            && !changed
                .topic
                .to_ascii_lowercase()
                .ends_with("/serial/responses")
        {
            self.ingress
                .remember_publisher(public_key, std::time::Instant::now());
        }
        self.ingress.stats().update(|e| {
            e.incoming += 1;
            e.bytes += changed.payload.len() as u64;
        });
        self.forward_accepted(principal, generation, &changed);
        Ok(changed)
    }

    fn forward_accepted(
        &self,
        principal: &Principal,
        generation: &rmqtt::types::Id,
        publish: &Publish,
    ) {
        if let Principal::Publisher { public_key } = principal {
            let topic = publish.topic.as_ref();
            if let Some(target) = &self.target {
                target.offer_publish_with_retain(
                    public_key,
                    topic,
                    publish.payload.clone(),
                    publish.retain,
                );
            }
            if !topic.starts_with("meshcore/test/")
                && let Some(meshcore_io) = &self.meshcore_io
            {
                meshcore_io.offer_publish(&generation.to_string(), topic, publish.payload.as_ref());
            }
        }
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
            Principal::Publisher { public_key } => self.observers.is_owner(public_key, id),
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
            Principal::Publisher { public_key } => self.observers.is_owner(public_key, id),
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
        match policy.projection(topic, &publish.payload) {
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
        self.forget_session(id);
        self.auth.release(&id.to_string(), id.username_ref());
        if let Some(Principal::Publisher { public_key }) = self.principal(id.username_ref()) {
            // Pinned to the exact generation: a stale disconnect can never
            // remove the current owner.
            self.observers.release(&public_key, id);
        }
    }

    pub async fn stop_delayed_closes(&self) {
        self.notifications.stop().await;
    }
}

#[async_trait]
impl Handler for MeshcoreHandler {
    async fn hook(&self, param: &Parameter, acc: Option<HookResult>) -> ReturnType {
        match param {
            Parameter::MessageDropped(Some(id), _, _, rmqtt::types::Reason::MessageQueueFull) => {
                if self.sessions.lock().expect("sessions").contains_key(id) {
                    self.ingress.stats().update(|e| e.queue_full += 1);
                }
                (true, acc)
            }
            Parameter::ConnectAbandoned(addr) => {
                self.ingress
                    .record_failure(addr.ip(), std::time::Instant::now());
                (true, acc)
            }
            Parameter::ClientAuthenticate(info) => {
                let username = info.username().map(AsRef::as_ref).unwrap_or_default();
                let deny = || {
                    (
                        false,
                        Some(HookResult::AuthResult(AuthResult::NotAuthorized)),
                    )
                };
                let Some(addr) = info.ipaddress() else {
                    return deny();
                };
                let candidate = if self.config.subscribers.contains_key(username) {
                    None
                } else {
                    crate::mqtt::auth::observer_key(username)
                };
                if self.blocked_login(addr.ip(), candidate.as_deref(), &self.ingress.rules()) {
                    return deny();
                }
                if !self.ingress.login_allowed(
                    addr.ip(),
                    candidate.as_deref(),
                    std::time::Instant::now(),
                    false,
                ) {
                    return deny();
                }
                let password = info.password().map(AsRef::as_ref).unwrap_or_default();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                match self.auth.authenticate_with_clock(
                    &info.id().to_string(),
                    username,
                    password,
                    now,
                ) {
                    Ok((Principal::Publisher { .. }, _))
                        if info
                            .last_will()
                            .and_then(|will| will.will_delay_interval())
                            .is_some_and(|delay| !delay.is_zero()) =>
                    {
                        // Delayed observer Wills cannot safely outlive ownership.
                        tracing::warn!(client = %info.id(), "observer Will Delay is unsupported");
                        (
                            false,
                            Some(HookResult::AuthResult(AuthResult::NotAuthorized)),
                        )
                    }
                    Ok((principal, ahead)) => {
                        let key = match &principal {
                            Principal::Publisher { public_key } => Some(public_key.as_str()),
                            _ => None,
                        };
                        let rules = self.ingress.rules();
                        if self.blocked_login(addr.ip(), key, &rules)
                            || !self.ingress.login_allowed(
                                addr.ip(),
                                key,
                                std::time::Instant::now(),
                                true,
                            )
                        {
                            self.auth.release(&info.id().to_string(), username);
                            return deny();
                        }
                        let mut session = revocation::Session::default();
                        session.subscriber = key.is_none();
                        self.sessions
                            .lock()
                            .expect("sessions")
                            .insert(info.id().clone(), session);
                        self.ingress.stats().update(|e| {
                            e.logins += 1;
                            e.ahead += u64::from(ahead);
                        });
                        tracing::info!(client = %info.id(), "client authenticated");
                        // Ownership and takeover activate only at
                        // ClientEstablished, after successful CONNACK transmission.
                        // Credential verification alone must never disturb
                        // a surviving established observer.
                        (
                            false,
                            Some(HookResult::AuthResult(AuthResult::Allow(false, None))),
                        )
                    }
                    Err(error) => {
                        if error.code
                            != crate::mqtt::errors::ObserverErrorCode::SubscriberConnectionLimit
                        {
                            self.ingress
                                .record_failure(addr.ip(), std::time::Instant::now());
                        }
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
                let Some(principal) = self
                    .principal(username)
                    .filter(|_| !self.revoked(&session.id, &self.ingress.rules()))
                else {
                    return (
                        false,
                        Some(HookResult::SubscribeAclResult(
                            SubscribeReturn::new_failure(SubscribeAckReason::NotAuthorized),
                        )),
                    );
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => {
                        self.observers.is_owner(public_key, &session.id)
                    }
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
                        tracing::warn!(client = %session.id, code = %error.code, topic = ?subscribe.topic_filter, "subscription denied");
                        self.notifications.notify(session, &principal, &error).await;
                        if error.close {
                            // Close the observer socket when
                            // it subscribes outside its own error/command topics.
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
                    self.ingress.stats().update(|e| e.denied += 1);
                    return (
                        false,
                        Some(HookResult::PublishAclResult(PublishAclResult::rejected(
                            true,
                            Some("[PUBLISH_UNKNOWN_CLIENT] authenticate first".into()),
                        ))),
                    );
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => {
                        self.observers.is_owner(public_key, &session.id)
                    }
                    _ => true,
                };
                match self.transform_and_forward(&principal, owns, &session.id, publish) {
                    Ok(_) => (
                        false,
                        Some(HookResult::PublishAclResult(PublishAclResult::allow())),
                    ),
                    Err(error) => {
                        self.ingress.stats().update(|e| e.denied += 1);
                        if error.code == crate::mqtt::errors::ObserverErrorCode::PublishRateLimited
                        {
                            return (
                                false,
                                Some(HookResult::PublishAclResult(PublishAclResult::rejected(
                                    true,
                                    Some(error.reason().into()),
                                ))),
                            );
                        }
                        tracing::warn!(client = %session.id, code = %error.code, topic = ?publish.topic, "publish denied");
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
                    self.ingress.stats().update(|e| e.denied += 1);
                    let mut denied = (*publish).clone();
                    denied.topic = DENIED_WILL_SINK_TOPIC.into();
                    denied.payload = Bytes::new();
                    denied.retain = false;
                    return (false, Some(HookResult::Publish(denied)));
                };
                let owns = match &principal {
                    Principal::Publisher { public_key } => {
                        self.observers.is_owner(public_key, &from.id)
                    }
                    _ => true,
                };
                let mut will = (*publish).clone();
                will.payload = self
                    .ingress
                    .stats()
                    .track(std::mem::take(&mut will.payload));
                match self.transform_and_forward(&principal, owns, &from.id, &will) {
                    Ok(changed) => (false, Some(HookResult::Publish(changed))),
                    Err(error) => {
                        tracing::warn!(client = %from.id, code = %error.code, topic = ?publish.topic, "last will denied");
                        self.ingress.stats().update(|e| e.denied += 1);
                        let mut denied = (*publish).clone();
                        denied.topic = DENIED_WILL_SINK_TOPIC.into();
                        denied.payload = Bytes::new();
                        denied.retain = false;
                        (false, Some(HookResult::Publish(denied)))
                    }
                }
            }
            Parameter::MessagePublish(Some(_), _, publish) => {
                // Normalize RETAIN before ACL and routing, including MQTT 5 RAP.
                // No ownership decision or integration side effect is allowed here.
                // Leave an unparseable topic intact for ACL to reject with its code.
                let mut changed = (*publish).clone();
                changed.payload = self
                    .ingress
                    .stats()
                    .track(std::mem::take(&mut changed.payload));
                changed.retain = false;
                changed.retained_clear = false;
                if crate::config::valid_topic_text(publish.topic.as_ref())
                    && topic_levels(publish.topic.as_ref()) <= MAX_TOPIC_LEVELS
                    && let Some(parsed) = parse_meshcore_topic(publish.topic.as_ref())
                {
                    changed.topic = normalized_topic(&parsed).into();
                }
                (false, Some(HookResult::Publish(changed)))
            }
            Parameter::BeforeDelivery(session, from, publish) => {
                let decision = if self.revoked(&session.id, &self.ingress.rules()) {
                    DeliveryDecision::Drop
                } else {
                    self.delivery_decision(&session.id, from, publish)
                };
                if matches!(
                    decision,
                    DeliveryDecision::Unchanged | DeliveryDecision::Replace(_)
                ) {
                    self.ingress.stats().update(|e| e.outgoing += 1);
                }
                (false, Some(HookResult::Delivery(decision)))
            }
            Parameter::RetainAuthorize(id, from, publish) => {
                let allow = !self.revoked(id, &self.ingress.rules())
                    && self.retain_authorize(id, from, publish);
                (false, Some(HookResult::RetainAuthorize(allow)))
            }
            Parameter::HandshakeFailed(id) => {
                // Ownership activates only at the establishment boundary,
                // so a failed handshake never owns anything: release the
                // exact generation (a no-op unless it had activated) and
                // return. No restoration pass is needed or kept.
                self.release(id);
                (true, acc)
            }
            Parameter::ClientEstablished(session) => {
                // Ownership activates exactly once per completed handshake:
                // the CONNACK has been transmitted and the session task has
                // not started normal traffic yet. The per-client entry lock
                // is held across the currency check and the registry update
                // — both synchronous, no await inside — so no other worker
                // can replace the session in between. The displaced
                // generation is disconnected only after every lock is
                // released, targeting exactly that generation.
                //
                // Generation isolation: a session that has already been
                // superseded in the shared map (or that loses the entry
                // lock to a newer handshake) must not activate.
                if let Some(Principal::Publisher { public_key }) =
                    self.principal(session.id.username_ref())
                {
                    let id = session.id.clone();
                    let displaced = {
                        let Ok(locked) = self
                            .scx
                            .extends
                            .shared()
                            .await
                            .entry(id.clone())
                            .try_lock()
                            .await
                        else {
                            return (true, acc);
                        };
                        if locked.id_same() != Some(true) {
                            return (true, acc);
                        }
                        let rules = self.ingress.rules();
                        if self.revoked(&id, &rules) {
                            return (true, acc);
                        }
                        self.observers.activate(&public_key, &id)
                    };
                    if let Some(previous) = displaced
                        && previous.client_id != id.client_id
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
    use std::collections::{HashMap, HashSet};

    async fn test_handler() -> MeshcoreHandler {
        let config = Arc::new(Config {
            listener: "127.0.0.1:0".parse().unwrap(),
            trusted_proxies: Vec::new(),
            ws_max_payload_bytes: 65_536,
            json_publish_max_bytes: 8_192,
            broker_name: "test".into(),
            stats_log: false,
            expected_audience: "".into(),
            token_max_age_seconds: 0,
            ingress: Default::default(),
            max_iat_ahead_seconds: 0,
            token_max_lifetime_seconds: 604_800,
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
        MeshcoreHandler::new(config, scx, ObserverRegistry::default())
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_aborts_a_scheduled_denial_close() {
        let handler = test_handler().await;
        let id = rmqtt::types::Id::from(0, "client".into());
        for _ in 0..10 {
            handler.notifications.close_after_flush(id.clone());
        }
        assert_eq!(handler.notifications.delayed_close_count(), 1);
        handler.stop_delayed_closes().await;
        assert_eq!(handler.notifications.delayed_close_count(), 0);
    }

    #[tokio::test]
    async fn transport_role_never_guesses_between_generations() {
        let handler = test_handler().await;
        let addr: std::net::SocketAddr = "192.0.2.1:1000".parse().unwrap();
        let id = |client: &str| {
            rmqtt::types::Id::new(0, 0, None, Some(addr), client.into(), Some(client.into()))
        };
        assert_eq!(handler.transport_role(addr), Some(false));
        let mut subscriber = revocation::Session::default();
        subscriber.subscriber = true;
        handler.sessions.lock().unwrap().insert(id("a"), subscriber);
        assert_eq!(handler.transport_role(addr), Some(true));
        handler
            .sessions
            .lock()
            .unwrap()
            .insert(id("b"), revocation::Session::default());
        assert_eq!(handler.transport_role(addr), None);
    }

    #[tokio::test]
    async fn revoked_count_tracks_flagged_generations_exactly() {
        use std::sync::atomic::Ordering;
        let handler = test_handler().await;
        let id = rmqtt::types::Id::new(
            0,
            0,
            None,
            Some("192.0.2.1:1000".parse().unwrap()),
            "client".into(),
            Some("viewer".into()),
        );
        handler
            .sessions
            .lock()
            .unwrap()
            .insert(id.clone(), revocation::Session::default());
        assert!(!handler.revoked(&id, &handler.ingress.rules()));
        assert_eq!(handler.sessions.revoked.load(Ordering::Acquire), 0);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked.txt");
        std::fs::write(&path, "192.0.2.1\n").unwrap();
        handler.reload_blocklist(&path).await.unwrap();
        assert_eq!(handler.sessions.revoked.load(Ordering::Acquire), 1);
        // A reload that no longer matches keeps the flag and the count.
        std::fs::write(&path, "").unwrap();
        handler.reload_blocklist(&path).await.unwrap();
        assert_eq!(handler.sessions.revoked.load(Ordering::Acquire), 1);
        assert!(handler.revoked(&id, &handler.ingress.rules()));
        handler.forget_session(&id);
        handler.forget_session(&id);
        assert_eq!(handler.sessions.revoked.load(Ordering::Acquire), 0);
        assert!(!handler.revoked(&id, &handler.ingress.rules()));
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
            stats_log: false,
            expected_audience: "".into(),
            token_max_age_seconds: 0,
            ingress: Default::default(),
            max_iat_ahead_seconds: 0,
            token_max_lifetime_seconds: 604_800,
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
        let handler = MeshcoreHandler::new(config, scx, ObserverRegistry::default());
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

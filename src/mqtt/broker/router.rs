use super::observer::ObserverRegistry;
use crate::config::Config;
use crate::mqtt::auth::{Principal, principal_from_username};
use crate::mqtt::policy::delivery_allows;
use async_trait::async_trait;
use rmqtt::context::ServerContext;
use rmqtt::router::{DefaultRouter, Router};
use rmqtt::types::{
    AllRelationsMap, HashMap, Id, NodeId, Route, SubRelationsMap, SubsSearchParams,
    SubsSearchResult, SubscriptionOptions, TopicName,
};
use rmqtt::utils::Counter;
use std::sync::Arc;

pub const DENIED_WILL_SINK_TOPIC: &str = "$meshcore/denied-will";

pub struct PolicyRouter {
    inner: DefaultRouter,
    config: Arc<Config>,
    ownership: ObserverRegistry,
}

impl PolicyRouter {
    pub fn new(scx: ServerContext, config: Arc<Config>, ownership: ObserverRegistry) -> Self {
        Self {
            inner: DefaultRouter::new(Some(scx)),
            config,
            ownership,
        }
    }
}

#[async_trait]
impl Router for PolicyRouter {
    async fn add(
        &self,
        topic_filter: &str,
        id: Id,
        opts: SubscriptionOptions,
    ) -> rmqtt::Result<()> {
        self.inner.add(topic_filter, id, opts).await
    }

    async fn remove(&self, topic_filter: &str, id: Id) -> rmqtt::Result<bool> {
        self.inner.remove(topic_filter, id).await
    }

    async fn matches(&self, id: Id, topic: &TopicName) -> rmqtt::Result<SubRelationsMap> {
        if &**topic == DENIED_WILL_SINK_TOPIC {
            return Ok(SubRelationsMap::default());
        }
        let mut matches = self.inner.matches(id, topic).await?;
        for relations in matches.values_mut() {
            relations.retain(|(_, id, _, _, _)| {
                let Some(principal) = principal_from_username(&self.config, id.username_ref())
                else {
                    return false;
                };
                let is_owner = match &principal {
                    Principal::Publisher { public_key } => {
                        self.ownership.is_owner(public_key, &id.to_string())
                    }
                    _ => true,
                };
                delivery_allows(&principal, topic, is_owner)
            });
        }
        matches.retain(|_, relations| !relations.is_empty());
        Ok(matches)
    }

    async fn is_online(&self, node_id: NodeId, client_id: &str) -> bool {
        self.inner.is_online(node_id, client_id).await
    }

    async fn gets(&self, limit: usize) -> Vec<Route> {
        self.inner.gets(limit).await
    }

    async fn get(&self, topic: &str) -> rmqtt::Result<Vec<Route>> {
        self.inner.get(topic).await
    }

    async fn query_subscriptions(&self, query: &SubsSearchParams) -> Vec<SubsSearchResult> {
        self.inner.query_subscriptions(query).await
    }

    async fn topics_tree(&self) -> usize {
        self.inner.topics_tree().await
    }

    fn topics(&self) -> Counter {
        self.inner.topics()
    }

    fn routes(&self) -> Counter {
        self.inner.routes()
    }

    fn merge_topics(&self, topics: &HashMap<NodeId, Counter>) -> Counter {
        self.inner.merge_topics(topics)
    }

    fn merge_routes(&self, routes: &HashMap<NodeId, Counter>) -> Counter {
        self.inner.merge_routes(routes)
    }

    async fn list_topics(&self, top: usize) -> Vec<String> {
        self.inner.list_topics(top).await
    }

    async fn list_relations(&self, top: usize) -> Vec<serde_json::Value> {
        self.inner.list_relations(top).await
    }

    fn relations(&self) -> &AllRelationsMap {
        self.inner.relations()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Projection, builtin};

    const KEY: &str = "4852B69364572B52EFA1B6BB3E6D0ABED4F389A1CBFBB60A9BBA2CCE649CAF0E";

    fn principal(policy: std::sync::Arc<crate::config::AccessPolicy>) -> Principal {
        Principal::Subscriber {
            username: "viewer".into(),
            policy,
        }
    }

    #[test]
    fn forward_visibility_matches_subscriber_policies() {
        let public = format!("meshcore/STO/{KEY}/packets");
        let internal = format!("meshcore/STO/{KEY}/internal/state");
        let serial = format!("meshcore/STO/{KEY}/serial/commands");
        let error = format!("meshcore/STO/{KEY}/error");
        for policy in [builtin("2"), builtin("3")] {
            let subscriber = principal(policy);
            assert!(delivery_allows(&subscriber, &public, true));
            assert!(!delivery_allows(&subscriber, &internal, true));
            assert!(!delivery_allows(&subscriber, &serial, true));
            assert!(!delivery_allows(&subscriber, &error, true));
            assert!(!delivery_allows(&subscriber, "$SYS/broker/health", true));
        }
        let admin = principal(builtin("1"));
        for topic in [&public, &internal, &serial, &error] {
            assert!(delivery_allows(&admin, topic, true));
        }
    }

    #[test]
    fn observer_routes_only_own_private_channels() {
        let observer = Principal::Publisher {
            public_key: KEY.into(),
        };
        assert!(delivery_allows(
            &observer,
            &format!("meshcore/STO/{KEY}/error"),
            true
        ));
        assert!(delivery_allows(
            &observer,
            &format!("meshcore/STO/{KEY}/serial/commands"),
            true
        ));
        assert!(!delivery_allows(
            &observer,
            &format!("meshcore/STO/{KEY}/packets"),
            true
        ));
        assert!(!delivery_allows(
            &observer,
            &format!("meshcore/STO/{}/error", "0".repeat(64)),
            true
        ));
    }

    #[test]
    fn stale_observer_receives_only_its_own_error_topic() {
        let observer = Principal::Publisher {
            public_key: KEY.into(),
        };
        let error = format!("meshcore/STO/{KEY}/error");
        let commands = format!("meshcore/STO/{KEY}/serial/commands");
        // A replaced connection keeps its own error channel so the
        // STALE_CONNECTION notice remains observable.
        assert!(delivery_allows(&observer, &error, false));
        // ...but must not receive serial/commands or any other topic.
        assert!(!delivery_allows(&observer, &commands, false));
        assert!(!delivery_allows(
            &observer,
            &format!("meshcore/STO/{KEY}/packets"),
            false
        ));
        assert!(!delivery_allows(
            &observer,
            &format!("meshcore/STO/{}/error", "0".repeat(64)),
            false
        ));
        // The current owner keeps error and serial/commands visibility.
        assert!(delivery_allows(&observer, &error, true));
        assert!(delivery_allows(&observer, &commands, true));
        assert!(!delivery_allows(
            &observer,
            &format!("meshcore/STO/{KEY}/packets"),
            true
        ));
    }

    #[test]
    fn limited_policy_filters_only_exact_canonical_subtopics() {
        let limited = builtin("3");
        let project =
            |topic: &str, data: &[u8]| match limited.projection(topic, data, false).unwrap() {
                Projection::Unchanged => None,
                Projection::Filtered(bytes) => bytes,
            };
        let status = project(
            &format!("meshcore/STO/{KEY}/STATUS"),
            br#"{"origin_id":"x","stats":{},"model":"m","firmware_version":"1","name":"kept"}"#,
        )
        .unwrap();
        let status: serde_json::Value = serde_json::from_slice(&status).unwrap();
        assert_eq!(status["name"], "kept");
        assert!(status.get("stats").is_none());
        assert!(status.get("model").is_none());
        assert!(status.get("firmware_version").is_none());

        let packets = project(
            &format!("meshcore/STO/{KEY}/packets"),
            br#"{"SNR":1,"rssi":2,"Score":3,"raw":"kept"}"#,
        )
        .unwrap();
        let packets: serde_json::Value = serde_json::from_slice(&packets).unwrap();
        assert_eq!(packets["raw"], "kept");
        assert_eq!(packets.as_object().unwrap().len(), 1);

        let neighbors = project(
            &format!("meshcore/STO/{KEY}/neighbors"),
            br#"{"neighbors":[{"id":"kept","snr":1,"RSSI":2,"score":3}]}"#,
        )
        .unwrap();
        let neighbors: serde_json::Value = serde_json::from_slice(&neighbors).unwrap();
        assert_eq!(neighbors["neighbors"][0]["id"], "kept");
        assert_eq!(neighbors["neighbors"][0].as_object().unwrap().len(), 1);

        assert!(
            project(
                &format!("meshcore/STO/{KEY}/vendor/neighbors"),
                br#"{"neighbors":[{"snr":1}]}"#,
            )
            .is_none()
        );
    }
}

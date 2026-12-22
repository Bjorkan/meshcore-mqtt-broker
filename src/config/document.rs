use super::policies::Definition;
use serde::{Deserialize, Deserializer, de::Error};
use std::collections::BTreeMap;
use std::collections::HashMap;

#[derive(Deserialize)]
pub(super) struct Document {
    #[serde(default)]
    pub(super) ingress: super::IngressConfig,
    pub(super) mqtt: Mqtt,
    #[serde(default)]
    pub(super) broker: Broker,
    pub(super) auth: Auth,
    #[serde(default, deserialize_with = "present")]
    pub(super) subscribers: Subscribers,
    #[serde(default)]
    pub(super) iata: Iata,
    #[serde(default)]
    pub(super) allowed_iata: Option<IataAllowlist>,
    #[serde(default)]
    pub(super) allowed_regions: Option<IataAllowlist>,
    #[serde(default, rename = "IATA_whitelist")]
    pub(super) iata_whitelist: Option<bool>,
    #[serde(default)]
    pub(super) target_mqtt: TargetMqttDocument,
    #[serde(default)]
    pub(super) meshcore_io: MeshcoreIoDocument,
    #[serde(default)]
    pub(super) healthcheck: HealthcheckDocument,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum IataAllowlist {
    /// Legacy list form: `allowed_iata: [STO, GOT]`.
    List(Vec<String>),
    /// Object form with per-code entries.
    Entries(HashMap<String, IataEntry>),
}

impl IataAllowlist {
    pub(super) fn is_empty(&self) -> bool {
        match self {
            IataAllowlist::List(list) => list.is_empty(),
            IataAllowlist::Entries(entries) => entries.is_empty(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct HealthcheckDocument {
    pub(super) http_timeout_ms: i64,
    pub(super) http_port: Option<u16>,
    pub(super) http_url: String,
}

impl Default for HealthcheckDocument {
    fn default() -> Self {
        Self {
            http_timeout_ms: 8_000,
            http_port: None,
            http_url: String::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct TargetMqttDocument {
    pub(super) forward_public_extensions: bool,
    pub(super) allow_insecure_transport: bool,
    pub(super) url: String,
    pub(super) username: String,
    pub(super) password: String,
    pub(super) reconnect_period_ms: i64,
    pub(super) connect_timeout_ms: i64,
    /// Deprecated compatibility input: false is rejected; TLS is mandatory.
    pub(super) reject_unauthorized: bool,
}

impl Default for TargetMqttDocument {
    fn default() -> Self {
        Self {
            url: String::new(),
            username: String::new(),
            password: String::new(),
            reconnect_period_ms: 5_000,
            connect_timeout_ms: 30_000,
            reject_unauthorized: true,
            forward_public_extensions: false,
            allow_insecure_transport: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct MeshcoreIoDocument {
    pub(super) allow_insecure_transport: bool,
    pub(super) enabled: bool,
    pub(super) api_url: String,
    pub(super) dry_run: bool,
    pub(super) private_key: String,
    pub(super) min_reupload_seconds: i64,
    pub(super) request_timeout_ms: i64,
    pub(super) workers: i64,
    pub(super) max_queued_uploads: i64,
    pub(super) attempts: i64,
    pub(super) retry_delay_ms: i64,
}

impl Default for MeshcoreIoDocument {
    fn default() -> Self {
        Self {
            enabled: false,
            api_url: "https://map.meshcore.io/api/v1/uploader/node".into(),
            allow_insecure_transport: false,
            dry_run: false,
            private_key: String::new(),
            min_reupload_seconds: 3_600,
            request_timeout_ms: 10_000,
            workers: 1,
            max_queued_uploads: 250,
            attempts: 3,
            retry_delay_ms: 5_000,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Mqtt {
    /// Required at resolution time.
    pub(super) ws_port: Option<u16>,
    /// Hostnames (e.g. `localhost`) are resolved like the legacy broker.
    pub(super) host: Option<String>,
    /// Only peers in these IP/CIDR ranges may supply X-Forwarded-For.
    #[serde(default, deserialize_with = "csv_or_vec")]
    pub(super) trusted_proxies: Vec<String>,
    /// Opt in to failing startup on universal (/0) or oddly spelled ranges.
    #[serde(default)]
    pub(super) reject_universal_trusted_proxies: bool,
    #[serde(default = "default_ws_max")]
    pub(super) ws_max_payload_bytes: u32,
    #[serde(default = "default_json_max")]
    pub(super) json_publish_max_bytes: usize,
}
fn default_ws_max() -> u32 {
    65_536
}
fn default_json_max() -> usize {
    8_192
}

#[derive(Deserialize)]
#[serde(default)]
pub(super) struct Broker {
    #[serde(default = "default_broker_name")]
    pub(super) name: String,
    /// Print one [STATS] line to stdout per minute by default.
    pub(super) stats_log: bool,
    /// Log verbosity: error, warn, info, debug or trace.
    pub(super) log_level: String,
}

impl Default for Broker {
    fn default() -> Self {
        Self {
            // An absent broker section keeps the legacy empty name.
            name: String::new(),
            stats_log: true,
            log_level: "info".into(),
        }
    }
}

fn default_broker_name() -> String {
    "Broker".into()
}

#[derive(Deserialize)]
pub(super) struct Auth {
    /// `Option` distinguishes a missing key (config error) from an explicit
    /// empty string (audience validation disabled), mirroring the legacy
    /// requiredAudience() contract.
    pub(super) expected_audience: Option<String>,
    #[serde(default)]
    pub(super) token_max_age_seconds: i64,
    #[serde(default)]
    pub(super) require_exp: bool,
    #[serde(default)]
    pub(super) max_iat_ahead_seconds: u64,
    #[serde(default = "week")]
    pub(super) token_max_lifetime_seconds: u64,
}
fn week() -> u64 {
    604_800
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subscribers {
    #[serde(default, deserialize_with = "connection_limit")]
    pub(super) default_max_connections: Option<usize>,
    #[serde(default, deserialize_with = "policy_definitions")]
    pub(super) policies: BTreeMap<String, Definition>,
    #[serde(default, deserialize_with = "present")]
    pub(super) users: Vec<SubscriberEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubscriberEntry {
    pub(super) username: String,
    pub(super) password: String,
    #[serde(default, deserialize_with = "legacy_role")]
    pub(super) role: Option<u8>,
    #[serde(default, deserialize_with = "policy_id")]
    pub(super) policy: Option<String>,
    #[serde(
        default,
        alias = "maxConnections",
        deserialize_with = "connection_limit"
    )]
    pub(super) max_connections: Option<usize>,
    /// Primary IATA codes this account receives `meshcore/` messages from.
    /// Absent means every region.
    #[serde(default, deserialize_with = "regions")]
    pub(super) regions: Option<Vec<String>>,
}

fn regions<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let regions = csv_or_vec(d)?;
    if regions.is_empty() {
        return Err(D::Error::custom(
            "subscriber regions must list at least one IATA code; omit it for every region",
        ));
    }
    Ok(Some(regions))
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<T, D::Error> {
    Option::<T>::deserialize(d)?.ok_or_else(|| D::Error::custom("null subscriber setting"))
}

fn policy_definitions<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, Definition>, D::Error> {
    // Mapping detects identical YAML keys before collection. Check again after
    // normalizing integer keys to their string IDs.
    let map: yaml_serde::Mapping = present(d)?;
    let mut defs = BTreeMap::new();
    for (key, value) in map {
        let id = policy_id(key)
            .map_err(D::Error::custom)?
            .ok_or_else(|| D::Error::custom("missing ID"))?;
        if contains_null(&value) {
            return Err(D::Error::custom("null policy setting"));
        }
        let def = yaml_serde::from_value(value).map_err(D::Error::custom)?;
        if defs.insert(id, def).is_some() {
            return Err(D::Error::custom("duplicate policy ID"));
        }
    }
    Ok(defs)
}

fn contains_null(value: &yaml_serde::Value) -> bool {
    use yaml_serde::Value;
    match value {
        Value::Mapping(m) => m.iter().any(|(k, v)| contains_null(k) || contains_null(v)),
        Value::Sequence(s) => s.iter().any(contains_null),
        Value::Null | Value::Tagged(_) => true,
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NumberOrString {
    Number(u64),
    Text(String),
}

fn policy_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Some(match NumberOrString::deserialize(d)? {
        NumberOrString::Number(n) => n.to_string(),
        NumberOrString::Text(s) => s,
    }))
}
fn legacy_role<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    let n = match NumberOrString::deserialize(d)? {
        NumberOrString::Number(n) => u8::try_from(n).ok(),
        NumberOrString::Text(s) => s.trim().parse().ok(),
    };
    n.filter(|n| (1..=3).contains(n))
        .map(Some)
        .ok_or_else(|| D::Error::custom("invalid legacy role"))
}

fn connection_limit<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    let n = match NumberOrString::deserialize(d)? {
        NumberOrString::Number(n) => usize::try_from(n).ok(),
        NumberOrString::Text(s) => s.trim().parse().ok(),
    };
    n.filter(|n| *n > 0)
        .map(Some)
        .ok_or_else(|| D::Error::custom("invalid subscriber connection limit"))
}

#[derive(Default, Deserialize)]
pub(super) struct Iata {
    /// Deprecated compatibility input: the allowlist is always mandatory.
    pub(super) allowlist_enabled: Option<bool>,
    #[serde(default)]
    pub(super) allow_test_ingress: bool,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IataEntry {
    pub(super) friendly_name: Option<String>,
    #[serde(default, alias = "secondary_region", deserialize_with = "csv_or_vec")]
    pub(super) secondary_iata: Vec<String>,
}

pub(super) fn csv_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    pub(super) enum Value {
        Text(String),
        List(Vec<String>),
    }
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(match value {
        None => vec![],
        Some(Value::Text(v)) => v
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::List(v)) => v,
    })
}

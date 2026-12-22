//! Subscriber policy definitions are compiled once, before the listener starts.
use super::{ConfigError, MAX_TOPIC_LEVELS, topic_levels};
use rmqtt::topic::Topic;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

const MAX_FILTERS: usize = 128;
const MAX_SELECTORS: usize = 256;
const MAX_DEPTH: usize = 16;
const MAX_VISITS: usize = 65_536;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessPolicy {
    id: String,
    subscribe: Vec<Topic>,
    /// The same read grants as level lists, for SUBACK overlap checks.
    subscribe_levels: Vec<Vec<String>>,
    publish: Vec<Topic>,
    redact: Vec<RedactionRule>,
    /// Primary IATA codes an account is limited to, from its `regions`
    /// setting. `None` means every region. Only narrows `meshcore/` topics.
    regions: Option<BTreeSet<String>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RedactionRule {
    filter: Topic,
    meshcore_filter: Topic,
    paths: Vec<Vec<Field>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Field {
    name: String,
    array: bool,
}

#[derive(Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    subscribe: Vec<String>,
    publish: Vec<String>,
    redact: BTreeMap<String, Vec<String>>,
}

fn invalid(message: &str) -> ConfigError {
    ConfigError::Invalid(format!("subscriber policy: {message}"))
}

pub fn ordinary_filter(s: &str) -> bool {
    compile_filter(s).is_ok()
}

fn compile_filter(s: &str) -> Result<Topic, ConfigError> {
    let valid = super::valid_topic_text(s)
        && topic_levels(s) <= MAX_TOPIC_LEVELS
        && !matches!(
            s.split('/').next(),
            Some("$share" | "$queue" | "$limit" | "$exclusive")
        );
    if !valid {
        return Err(invalid("invalid or shared MQTT topic filter"));
    }
    s.parse().map_err(|_| invalid("invalid MQTT topic filter"))
}

/// Expand `{A,B}` level sets (as in `meshcore/{SEA,PDX}/#`) into plain MQTT
/// filters. A set must be a whole level of nonempty values without
/// wildcards, braces, commas or whitespace; braces elsewhere are refused.
/// The expansion is bounded by `MAX_FILTERS`.
fn expand_sets(filter: &str) -> Result<Vec<String>, ConfigError> {
    let mut expanded = vec![String::new()];
    for (index, level) in filter.split('/').enumerate() {
        let values: Vec<&str> = match level.strip_prefix('{').and_then(|l| l.strip_suffix('}')) {
            Some(inner) => {
                let values: BTreeSet<&str> = inner.split(',').collect();
                if values.iter().any(|value| {
                    value.is_empty()
                        || value.contains(['+', '#', '{', '}', ','])
                        || value.chars().any(char::is_whitespace)
                }) {
                    return Err(invalid("invalid {...} level set in topic filter"));
                }
                values.into_iter().collect()
            }
            None if level.contains(['{', '}']) => {
                return Err(invalid(
                    "braces in a topic filter must enclose a whole level",
                ));
            }
            None => vec![level],
        };
        if expanded.len() * values.len() > MAX_FILTERS {
            return Err(invalid("too many filters after expanding level sets"));
        }
        expanded = expanded
            .iter()
            .flat_map(|prefix| {
                values.iter().map(move |value| {
                    if index == 0 {
                        (*value).to_owned()
                    } else {
                        format!("{prefix}/{value}")
                    }
                })
            })
            .collect();
    }
    Ok(expanded)
}

/// Level-wise intersection of two MQTT filters, or `None` when no topic can
/// match both. A `#` absorbs the rest of the other filter.
fn intersect<'a>(a: &[&'a str], b: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut merged = Vec::new();
    let mut index = 0;
    loop {
        match (a.get(index), b.get(index)) {
            (Some(&"#"), _) => {
                merged.extend_from_slice(b.get(index..).unwrap_or_default());
                return Some(merged);
            }
            (_, Some(&"#")) => {
                merged.extend_from_slice(a.get(index..).unwrap_or_default());
                return Some(merged);
            }
            (Some(x), Some(y)) if x == y || *y == "+" => merged.push(*x),
            (Some(&"+"), Some(y)) => merged.push(*y),
            (None, None) => return Some(merged),
            _ => return None,
        }
        index += 1;
    }
}

fn fold_subtopic(s: &str) -> String {
    let mut folded = s.to_owned();
    if let Some((pos, _)) = s.match_indices('/').nth(2) {
        folded[pos + 1..].make_ascii_lowercase();
    }
    folded
}

fn selector(path: &str) -> Result<Vec<Field>, ConfigError> {
    if path.len() > 256 || path.split('.').count() > MAX_DEPTH {
        return Err(invalid("selector exceeds length or depth limit"));
    }
    path.split('.')
        .map(|segment| {
            let field = segment.strip_suffix("[*]");
            let name = field.unwrap_or(segment);
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err(invalid("invalid redaction selector"));
            }
            Ok(Field {
                name: name.to_ascii_lowercase(),
                array: field.is_some(),
            })
        })
        .collect()
}

impl Definition {
    fn normalize(&mut self) {
        self.subscribe.sort();
        self.publish.sort();
        for paths in self.redact.values_mut() {
            paths.sort();
        }
    }

    fn compile(self, id: &str) -> Result<Arc<AccessPolicy>, ConfigError> {
        if self.redact.values().map(Vec::len).sum::<usize>() > MAX_SELECTORS {
            return Err(invalid("too many filters or selectors"));
        }
        let expand = |v: &[String]| -> Result<Vec<String>, ConfigError> {
            let mut out = Vec::new();
            for filter in v {
                out.extend(expand_sets(filter)?);
            }
            Ok(out)
        };
        let subscribe = expand(&self.subscribe)?;
        let publish = expand(&self.publish)?;
        let mut redact_filters = Vec::new();
        for (filter, paths) in &self.redact {
            for expanded in expand_sets(filter)? {
                redact_filters.push((expanded, paths));
            }
        }
        if subscribe.len() + publish.len() + redact_filters.len() > MAX_FILTERS {
            return Err(invalid("too many filters or selectors"));
        }
        let filters = |v: &[String]| {
            v.iter()
                .map(|s| compile_filter(s))
                .collect::<Result<Vec<_>, _>>()
        };
        let mut redact = Vec::new();
        for (filter, paths) in redact_filters {
            redact.push(RedactionRule {
                filter: compile_filter(&filter)?,
                meshcore_filter: compile_filter(&fold_subtopic(&filter))?,
                paths: paths
                    .iter()
                    .map(|path| selector(path))
                    .collect::<Result<_, _>>()?,
            });
        }
        Ok(Arc::new(AccessPolicy {
            id: id.into(),
            subscribe: filters(&subscribe)?,
            subscribe_levels: subscribe
                .iter()
                .map(|filter| filter.split('/').map(str::to_owned).collect())
                .collect(),
            publish: filters(&publish)?,
            redact,
            regions: None,
        }))
    }
}

pub(super) fn compile_policies(
    entries: BTreeMap<String, Definition>,
) -> Result<HashMap<String, Arc<AccessPolicy>>, ConfigError> {
    let mut definitions: BTreeMap<String, Definition> =
        yaml_serde::from_str(include_str!("builtin-policies.yaml"))
            .map_err(|_| invalid("invalid built-in definition"))?;
    for (id, mut def) in entries {
        if let Some(builtin) = definitions.get_mut(&id) {
            def.normalize();
            builtin.normalize();
            if &def != builtin {
                return Err(invalid("reserved built-in definition differs"));
            }
        } else {
            if id.len() > 64
                || !id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            {
                return Err(invalid("invalid policy name"));
            }
            definitions.insert(id, def);
        }
    }
    definitions
        .into_iter()
        .map(|(id, def)| Ok((id.clone(), def.compile(&id)?)))
        .collect()
}

impl AccessPolicy {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn has_read_grant(&self) -> bool {
        !self.subscribe.is_empty()
    }
    pub fn can_publish(&self, topic: &str) -> bool {
        self.publish.iter().any(|f| f.matches_str(topic))
    }
    /// This policy limited to `regions` (primary IATA codes), for one
    /// account's `regions` setting.
    pub(super) fn with_regions(&self, regions: BTreeSet<String>) -> Arc<Self> {
        Arc::new(Self {
            regions: Some(regions),
            ..self.clone()
        })
    }

    pub fn regions(&self) -> Option<&BTreeSet<String>> {
        self.regions.as_ref()
    }

    /// Whether `topic` is outside this account's regions. Only `meshcore/`
    /// topics carry a region; broker topics such as `heartbeat/` do not.
    fn outside_regions(&self, topic: &str) -> bool {
        let Some(regions) = &self.regions else {
            return false;
        };
        let mut levels = topic.split('/');
        levels.next() == Some("meshcore")
            && !levels.next().is_some_and(|iata| regions.contains(iata))
    }

    /// Whether a subscription filter could deliver anything to this account:
    /// it must overlap a read grant, and within `meshcore/` one of the
    /// account's regions. A refused filter gets SUBACK 0x80. Admission is not
    /// entitlement: final delivery still checks every concrete topic.
    pub(crate) fn may_subscribe(&self, filter: &str) -> bool {
        let filter: Vec<&str> = filter.split('/').collect();
        self.subscribe_levels.iter().any(|grant| {
            let grant: Vec<&str> = grant.iter().map(String::as_str).collect();
            let Some(both) = intersect(&grant, &filter) else {
                return false;
            };
            let Some(regions) = &self.regions else {
                return true;
            };
            // A first level other than a literal "meshcore" can also match
            // topics without a region, which regions do not narrow.
            both.first() != Some(&"meshcore")
                || regions
                    .iter()
                    .any(|iata| intersect(&both, &["meshcore", iata, "#"]).is_some())
        })
    }

    pub(crate) fn can_receive(&self, topic: &str, protected: Option<&str>) -> bool {
        if self.outside_regions(topic) {
            return false;
        }
        self.subscribe.iter().any(|filter| {
            filter.matches_str(topic)
                && (self.id == "1"
                    || protected
                        .is_none_or(|root| filter.get(3).and_then(|l| l.value()) == Some(root)))
        })
    }

    pub(crate) fn projection(&self, topic: &str, payload: &[u8]) -> Result<Projection, ()> {
        if self.redact.is_empty() {
            return Ok(Projection::Unchanged);
        }
        let folded = topic.starts_with("meshcore/").then(|| fold_subtopic(topic));
        let mut rules = self
            .redact
            .iter()
            .filter(|r| match &folded {
                Some(name) => r.meshcore_filter.matches_str(name),
                None => r.filter.matches_str(topic),
            })
            .peekable();
        if rules.peek().is_none() {
            return Ok(Projection::Unchanged);
        }
        let super::redaction::UniqueJson(mut value) =
            serde_json::from_slice(payload).map_err(|_| ())?;
        if !value.is_object() {
            return Err(());
        }
        let paths: BTreeSet<_> = rules.flat_map(|r| &r.paths).collect();
        let mut budget = MAX_VISITS;
        // Validate every shape against the original before any overlapping path removes it.
        for path in &paths {
            traverse(&mut value, path, false, &mut budget)?;
        }
        let mut changed = false;
        for path in paths {
            changed |= traverse(&mut value, path, true, &mut budget)?;
        }
        Ok(Projection::Filtered(if changed {
            Some(serde_json::to_vec(&value).map_err(|_| ())?)
        } else {
            None
        }))
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Projection {
    Unchanged,
    Filtered(Option<Vec<u8>>),
}

fn traverse(
    value: &mut serde_json::Value,
    path: &[Field],
    remove: bool,
    budget: &mut usize,
) -> Result<bool, ()> {
    let (field, rest) = path.split_first().ok_or(())?;
    let object = value.as_object_mut().ok_or(())?;
    *budget = budget.checked_sub(1 + object.len()).ok_or(())?;
    let mut changed = false;
    if rest.is_empty() && !field.array {
        if remove {
            let before = object.len();
            object.retain(|key, _| !key.eq_ignore_ascii_case(&field.name));
            changed = before != object.len();
        }
    } else {
        for (_, child) in object
            .iter_mut()
            .filter(|(k, _)| k.eq_ignore_ascii_case(&field.name))
        {
            if field.array {
                let items = child.as_array_mut().ok_or(())?;
                if rest.is_empty() {
                    if remove {
                        changed |= !items.is_empty();
                        items.clear();
                    }
                } else {
                    for item in items {
                        changed |= traverse(item, rest, remove, budget)?;
                    }
                }
            } else {
                changed |= traverse(child, rest, remove, budget)?;
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mqtt_matching_respects_level_boundaries_and_literal_dollars() {
        for (f, name, matches) in [
            ("meshcore/#", "meshcore", true),
            ("a/+", "a/", true),
            ("a/+", "a", false),
            ("+", "$SYS", false),
            ("+/#", "$SYS/x", false),
            ("#", "$SYS/x", false),
            ("$SYS/#", "$SYS", true),
            ("a/+", "a/$extension", true),
            ("heartbeat/", "heartbeat", false),
            ("a//+", "a/b/c", false),
            ("a/b", "a/B", false),
            ("a/b", "a/bc", false),
        ] {
            assert_eq!(
                compile_filter(f).unwrap().matches_str(name),
                matches,
                "{f}, {name}"
            );
        }
        for f in ["", "a#", "a/#/b", "+x", "a/\0", "$share/g/#", "$queue/#"] {
            assert!(compile_filter(f).is_err(), "{f}");
        }
        assert!(ordinary_filter(&"é".repeat(128)));
        assert!(!ordinary_filter(&format!("{}a", "é".repeat(128))));
        assert!(!ordinary_filter("meshcore/\n/#"));
        assert!(!ordinary_filter(&"a".repeat(65535)));
        assert!(!ordinary_filter(&"a".repeat(65536)));
    }

    #[test]
    fn projection_validates_union_before_removal_and_preserves_bytes() {
        let def: Definition = yaml_serde::from_str("subscribe: ['#']\npublish: []\nredact:\n  meshcore/+/+/Items: ['groups[*].items[*].snr', 'stats']\n  meshcore/ABC/#: [stats.detail]").unwrap();
        let p = def.compile("test").unwrap();
        let project = |body: &[u8]| p.projection("meshcore/ABC/K/iTeMs", body);
        let Projection::Filtered(Some(data)) = project(
            br#"{"STATS":{},"stats":{"detail":2},"GROUPS":[{"items":[{"snr":2,"SNR":1,"id":5}]}]}"#,
        )
        .unwrap() else {
            panic!("expected projection");
        };
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&data).unwrap(),
            json!({"GROUPS":[{"items":[{"id":5}]}]})
        );
        for body in [
            &b"not json"[..],
            b"[]",
            b"null",
            br#"{"stats":1}"#,
            br#"{"groups":[{"items":[{"snr":10}]}],"groups":[]}"#,
            br#"{"groups":[{"items":[3]}]}"#,
            br#"{"groups":null}"#,
            b"",
        ] {
            assert!(project(body).is_err());
        }
        assert_eq!(project(b" { } "), Ok(Projection::Filtered(None)));
        assert_eq!(
            p.projection("meshcore/abc/K/other", b"opaque"),
            Ok(Projection::Unchanged)
        );
        assert!(p.projection("meshcore/ABC/K/Items", b"").is_err());
    }

    #[test]
    fn private_delegation_requires_a_matching_literal_root() {
        let p = Definition {
            subscribe: vec!["meshcore/+/+/+/#".into(), "meshcore/STO/+/serial/#".into()],
            ..Default::default()
        }
        .compile("operator")
        .unwrap();
        for (name, root, expected) in [
            ("meshcore/STO/K/serial", "serial", true),
            ("meshcore/STO/K/serial/responses", "serial", true),
            ("meshcore/GOT/K/serial/responses", "serial", false),
            ("meshcore/STO/K/SERIAL/responses", "SERIAL", false),
            ("meshcore/STO/K/error", "error", false),
        ] {
            assert_eq!(p.can_receive(name, Some(root)), expected, "{name}");
        }
    }

    #[test]
    fn selector_and_policy_work_limits() {
        for path in [
            "", "a..b", "a[0]", "*", "a[*][*]", ".foo", "a.", "a[*]x", "a b", "a.$b",
        ] {
            assert!(selector(path).is_err(), "{path}");
        }
        for (depth, ok) in [(16, true), (17, false)] {
            assert_eq!(selector(&vec!["a"; depth].join(".")).is_ok(), ok);
        }
        for (len, ok) in [(256, true), (257, false)] {
            assert_eq!(selector(&"a".repeat(len)).is_ok(), ok);
        }
        for (n, ok) in [(MAX_FILTERS, true), (MAX_FILTERS + 1, false)] {
            assert_eq!(
                Definition {
                    subscribe: vec!["a".into(); n],
                    ..Default::default()
                }
                .compile("p")
                .is_ok(),
                ok
            );
        }
        for (n, ok) in [(MAX_SELECTORS, true), (MAX_SELECTORS + 1, false)] {
            assert_eq!(
                Definition {
                    redact: BTreeMap::from([("a".into(), vec!["x".into(); n])]),
                    ..Default::default()
                }
                .compile("p")
                .is_ok(),
                ok
            );
        }
        let p = Definition {
            redact: BTreeMap::from([("a".into(), vec!["arr[*].x".into()])]),
            ..Default::default()
        }
        .compile("p")
        .unwrap();
        for (count, ok) in [(MAX_VISITS / 2 - 2, true), (MAX_VISITS / 2 - 1, false)] {
            let bytes = serde_json::to_vec(&json!({"arr":vec![json!({});count]})).unwrap();
            assert_eq!(p.projection("a", &bytes).is_ok(), ok);
        }
    }

    #[test]
    fn level_sets_expand_into_plain_filters_and_reject_malformed_sets() {
        assert_eq!(
            expand_sets("meshcore/{SEA,PDX}/+/{packets,status}").unwrap(),
            [
                "meshcore/PDX/+/packets",
                "meshcore/PDX/+/status",
                "meshcore/SEA/+/packets",
                "meshcore/SEA/+/status",
            ]
        );
        assert_eq!(expand_sets("meshcore/{STO}/#").unwrap(), ["meshcore/STO/#"]);
        assert_eq!(expand_sets("meshcore/#").unwrap(), ["meshcore/#"]);
        for bad in [
            "meshcore/{}/#",
            "meshcore/{SEA,}/#",
            "meshcore/{SEA,+}/#",
            "meshcore/{SEA,#}/#",
            "meshcore/{SEA, PDX}/#",
            "meshcore/{SEA/#",
            "meshcore/x{SEA}/#",
            "meshcore/{{SEA}}/#",
        ] {
            assert!(expand_sets(bad).is_err(), "{bad}");
        }
        let wide = format!(
            "{{{}}}",
            (0..12)
                .map(|i| format!("a{i}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(expand_sets(&format!("{wide}/{wide}")).is_err());
        // Sets compile into ordinary grants, including protected roots.
        let def: Definition = yaml_serde::from_str(
            "subscribe: ['meshcore/{STO,GOT}/+/{packets,serial}']\npublish: []\nredact: {}",
        )
        .unwrap();
        let policy = def.compile("sets").unwrap();
        let key = "A".repeat(64);
        assert!(policy.can_receive(&format!("meshcore/GOT/{key}/packets"), None));
        assert!(policy.can_receive(&format!("meshcore/STO/{key}/serial"), Some("serial")));
        assert!(!policy.can_receive(&format!("meshcore/MMX/{key}/packets"), None));
    }

    #[test]
    fn filter_intersection_follows_mqtt_wildcards() {
        let split = |s: &'static str| s.split('/').collect::<Vec<_>>();
        let both = |a, b| intersect(&split(a), &split(b)).map(|v| v.join("/"));
        assert_eq!(
            both("#", "meshcore/STO/+").as_deref(),
            Some("meshcore/STO/+")
        );
        assert_eq!(
            both("meshcore/+/k", "meshcore/STO/#").as_deref(),
            Some("meshcore/STO/k")
        );
        assert_eq!(both("meshcore/#", "meshcore").as_deref(), Some("meshcore"));
        assert_eq!(both("meshcore", "meshcore/#").as_deref(), Some("meshcore"));
        assert_eq!(
            both("heartbeat/", "heartbeat/#").as_deref(),
            Some("heartbeat/")
        );
        assert_eq!(both("heartbeat/", "heartbeat"), None);
        assert_eq!(both("meshcore/STO/#", "meshcore/GOT/#"), None);
        assert_eq!(both("a/+", "a/b/c"), None);
    }

    #[test]
    fn regions_narrow_meshcore_delivery_and_subscription_only() {
        let policy = compile_policies(BTreeMap::new()).unwrap()["2"]
            .with_regions(["GOT".to_owned(), "MMX".to_owned()].into());
        let key = "B".repeat(64);
        assert!(policy.can_receive(&format!("meshcore/GOT/{key}/packets"), None));
        assert!(!policy.can_receive(&format!("meshcore/STO/{key}/packets"), None));
        assert!(policy.can_receive("heartbeat/", None));
        for admitted in [
            "#",
            "meshcore/#",
            "meshcore/+/+/packets",
            "meshcore/MMX/#",
            "heartbeat/",
        ] {
            assert!(policy.may_subscribe(admitted), "{admitted}");
        }
        for refused in [
            "meshcore/STO/#",
            "meshcore/STO/+/packets",
            "$SYS/#",
            "heartbeat",
        ] {
            assert!(!policy.may_subscribe(refused), "{refused}");
        }
    }
}

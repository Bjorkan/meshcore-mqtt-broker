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
    publish: Vec<Topic>,
    redact: Vec<RedactionRule>,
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
    let valid = !s.is_empty()
        && s.len() <= usize::from(u16::MAX)
        && topic_levels(s) <= MAX_TOPIC_LEVELS
        && !s.contains('\0')
        && !matches!(
            s.split('/').next(),
            Some("$share" | "$queue" | "$limit" | "$exclusive")
        );
    if !valid {
        return Err(invalid("invalid or shared MQTT topic filter"));
    }
    s.parse().map_err(|_| invalid("invalid MQTT topic filter"))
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
        if self.subscribe.len() + self.publish.len() + self.redact.len() > MAX_FILTERS
            || self.redact.values().map(Vec::len).sum::<usize>() > MAX_SELECTORS
        {
            return Err(invalid("too many filters or selectors"));
        }
        let filters = |v: Vec<String>| {
            v.iter()
                .map(|s| compile_filter(s))
                .collect::<Result<Vec<_>, _>>()
        };
        let mut redact = Vec::new();
        for (filter, paths) in self.redact {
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
            subscribe: filters(self.subscribe)?,
            publish: filters(self.publish)?,
            redact,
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
    pub(crate) fn can_receive(&self, topic: &str, protected: Option<&str>) -> bool {
        self.subscribe.iter().any(|filter| {
            filter.matches_str(topic)
                && (self.id == "1"
                    || protected
                        .is_none_or(|root| filter.get(3).and_then(|l| l.value()) == Some(root)))
        })
    }

    pub(crate) fn projection(
        &self,
        topic: &str,
        payload: &[u8],
        clear: bool,
    ) -> Result<Projection, ()> {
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
        if clear && payload.is_empty() {
            return Ok(Projection::Filtered(None));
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
        assert!(ordinary_filter(&"a".repeat(65535)));
        assert!(!ordinary_filter(&"a".repeat(65536)));
    }

    #[test]
    fn projection_validates_union_before_removal_and_preserves_bytes() {
        let def: Definition = yaml_serde::from_str("subscribe: ['#']\npublish: []\nredact:\n  meshcore/+/+/Items: ['groups[*].items[*].snr', 'stats']\n  meshcore/ABC/#: [stats.detail]").unwrap();
        let p = def.compile("test").unwrap();
        let project = |body: &[u8]| p.projection("meshcore/ABC/K/iTeMs", body, false);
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
            p.projection("meshcore/abc/K/other", b"opaque", false),
            Ok(Projection::Unchanged)
        );
        assert_eq!(
            p.projection("meshcore/ABC/K/Items", b"", true),
            Ok(Projection::Filtered(None))
        );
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
            assert_eq!(p.projection("a", &bytes, false).is_ok(), ok);
        }
    }
}

use super::Ingress;
use crate::config::IpNetwork;
use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Read},
    net::IpAddr,
    path::Path,
};
use tokio::sync::watch;
const MAX: u64 = 1024 * 1024;
#[derive(Default)]
pub(crate) struct Rules {
    pub revision: u64,
    keys: HashSet<[u8; 32]>,
    nets: BTreeMap<(bool, u8), HashSet<u128>>,
}
fn bits(ip: IpAddr) -> u128 {
    match ip {
        IpAddr::V4(v) => u128::from(u32::from(v)),
        IpAddr::V6(v) => u128::from(v),
    }
}
fn network(ip: IpAddr, len: u8) -> u128 {
    let shift = if ip.is_ipv4() { 32 } else { 128 };
    bits(ip) & u128::MAX.checked_shl(shift - u32::from(len)).unwrap_or(0)
}
impl Rules {
    pub fn ip(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.nets
            .iter()
            .any(|(&(v4, len), set)| v4 == ip.is_ipv4() && set.contains(&network(ip, len)))
    }
    pub fn has_keys(&self) -> bool {
        !self.keys.is_empty()
    }
    pub fn key(&self, key: Option<&str>) -> bool {
        if self.keys.is_empty() {
            return false;
        }
        let mut bytes = [0; 32];
        key.is_some_and(|k| {
            hex::decode_to_slice(k, &mut bytes).is_ok() && self.keys.contains(&bytes)
        })
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::other("expected regular blocklist file"));
        }
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected regular blocklist file"));
        }
        let mut data = Vec::new();
        file.take(MAX + 1).read_to_end(&mut data)?;
        Self::parse(&data)
    }
    fn parse(data: &[u8]) -> io::Result<Self> {
        if data.len() > MAX as usize {
            return Err(io::Error::other("blocklist exceeds 1 MiB"));
        }
        let mut rules = Self::default();
        let mut count = 0;
        for (i, line) in data.split(|b| *b == b'\n').enumerate() {
            let invalid = || {
                io::Error::other(format!(
                    "invalid blocklist or limit exceeded at line {}",
                    i + 1
                ))
            };
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.len() > 512 {
                return Err(invalid());
            }
            let raw = std::str::from_utf8(line)
                .map_err(|_| invalid())?
                .split('#')
                .next()
                .unwrap_or("")
                .trim();
            if raw.is_empty() {
                continue;
            }
            count += 1;
            if count > 10_000 {
                return Err(invalid());
            }
            if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
                let mut key = [0; 32];
                hex::decode_to_slice(raw, &mut key).map_err(|_| invalid())?;
                rules.keys.insert(key);
            } else {
                if raw
                    .split_once('/')
                    .is_some_and(|(_, p)| !p.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err(invalid());
                }
                let (addr, mut len) = raw.parse::<IpNetwork>().map_err(|_| invalid())?.parts();
                let ip = addr.to_canonical();
                if addr.is_ipv6() && ip.is_ipv4() {
                    len = len.checked_sub(96).ok_or_else(invalid)?;
                }
                rules
                    .nets
                    .entry((ip.is_ipv4(), len))
                    .or_default()
                    .insert(network(ip, len));
            }
        }
        tracing::info!(entries = count, "loaded blocklist");
        Ok(rules)
    }
}
impl Ingress {
    pub(crate) fn rules(&self) -> watch::Ref<'_, Rules> {
        self.0.rules.borrow()
    }
    pub(crate) fn install(&self, mut next: Rules, revoke: impl FnOnce(&Rules)) {
        self.0.rules.send_modify(|current| {
            next.revision = current.revision.saturating_add(1);
            revoke(&next);
            *current = next;
        });
    }
    pub(crate) fn changes(&self) -> watch::Receiver<Rules> {
        self.0.rules.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_deduplicate_and_bound() {
        let key = "Ab".repeat(32);
        let list = Rules::parse(
            format!(
                " # note\r\n {key} # one\n{}\n192.0.2.129/25\n192.0.2.254/25\n2001:db8::1\n",
                key.to_uppercase()
            )
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(list.keys.len(), 1);
        assert!(list.key(Some(&key)));
        assert_eq!(list.nets.len(), 2);
        let hit = |s: &str| list.ip(s.parse().unwrap());
        assert!(hit("::ffff:192.0.2.128"));
        assert!(!hit("192.0.2.127"));
        assert!(hit("2001:db8::1"));
        assert!(!hit("2001:db8::2"));
        assert!(
            Rules::parse(b"::/0")
                .unwrap()
                .ip("2001::1".parse().unwrap())
        );
        assert!(Rules::parse(&[0xff]).is_err());
        assert!(Rules::parse(&[b' '; 513]).is_err());
        assert!(Rules::parse(&b"::1\n".repeat(10001)).is_err());
        assert!(Rules::parse(&vec![b' '; MAX as usize + 1]).is_err());
        assert!(Rules::parse(b"\n10.0.0.1/33").is_err());
    }
}

use super::{
    ConfigError,
    environment::{env_int, env_string},
};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IngressMode {
    Off,
    Observe,
    Enforce,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IngressConfig {
    pub mode: IngressMode,
    pub blocklist_path: String,
    pub failed_login_block_seconds: u32,
    pub failed_logins_per_minute: u32,
    pub new_keys_per_ip_per_hour: u32,
    pub publish_rate_per_ip: u32,
    pub publish_burst_per_ip: u32,
    pub publish_rate_per_key: u32,
    pub publish_burst_per_key: u32,
    pub max_connections_per_ip: u32,
}

impl Default for IngressConfig {
    fn default() -> Self {
        Self {
            mode: IngressMode::Observe,
            blocklist_path: String::new(),
            failed_login_block_seconds: 300,
            failed_logins_per_minute: 10,
            new_keys_per_ip_per_hour: 20,
            publish_rate_per_ip: 50,
            publish_burst_per_ip: 5000,
            publish_rate_per_key: 50,
            publish_burst_per_key: 1000,
            max_connections_per_ip: 100,
        }
    }
}

fn number(name: &str, value: u32, min: u32, max: u32) -> Result<u32, ConfigError> {
    let resolved = env_int(&["ingress", name], min.into(), max.into())?.map_or(value, |n| n as u32);
    if !(min..=max).contains(&resolved) {
        return Err(ConfigError::Invalid(format!(
            "ingress.{name} must be in {min}..={max}"
        )));
    }
    Ok(resolved)
}

impl IngressConfig {
    pub(super) fn resolve(mut self) -> Result<Self, ConfigError> {
        if let Some(path) = env_string(&["ingress", "blocklist_path"]) {
            self.blocklist_path = path;
        }
        if let Some(mode) = env_string(&["ingress", "mode"]) {
            self.mode = match mode.as_str() {
                "off" => IngressMode::Off,
                "observe" => IngressMode::Observe,
                "enforce" => IngressMode::Enforce,
                _ => return Err(ConfigError::Invalid("invalid ingress.mode".into())),
            };
        }
        self.max_connections_per_ip = number(
            "max_connections_per_ip",
            self.max_connections_per_ip,
            0,
            4096,
        )?;
        self.publish_burst_per_key = number(
            "publish_burst_per_key",
            self.publish_burst_per_key,
            1,
            u32::MAX,
        )?;
        self.publish_rate_per_key = number(
            "publish_rate_per_key",
            self.publish_rate_per_key,
            0,
            u32::MAX,
        )?;
        self.publish_burst_per_ip = number(
            "publish_burst_per_ip",
            self.publish_burst_per_ip,
            1,
            u32::MAX,
        )?;
        self.publish_rate_per_ip =
            number("publish_rate_per_ip", self.publish_rate_per_ip, 0, u32::MAX)?;
        self.new_keys_per_ip_per_hour = number(
            "new_keys_per_ip_per_hour",
            self.new_keys_per_ip_per_hour,
            0,
            65_536,
        )?;
        self.failed_logins_per_minute = number(
            "failed_logins_per_minute",
            self.failed_logins_per_minute,
            0,
            u32::MAX,
        )?;
        self.failed_login_block_seconds = number(
            "failed_login_block_seconds",
            self.failed_login_block_seconds,
            0,
            u32::MAX,
        )?;
        if self.failed_logins_per_minute > 0 && self.failed_login_block_seconds == 0 {
            return Err(ConfigError::Invalid(
                "positive failed login threshold needs a positive hold".into(),
            ));
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quota_defaults_and_errors() {
        let doc: IngressConfig = yaml_serde::from_str("mode: enforce").unwrap();
        assert_eq!(doc.max_connections_per_ip, 100);
        assert_eq!(doc.mode, IngressMode::Enforce);
        assert!(yaml_serde::from_str::<IngressConfig>("mode: enabled").is_err());
        assert!(yaml_serde::from_str::<IngressConfig>("max_connections_per_ip: -1").is_err());
        assert!(yaml_serde::from_str::<IngressConfig>("max_connection_per_ip: 1").is_err());
        assert!(
            IngressConfig {
                max_connections_per_ip: 4097,
                ..Default::default()
            }
            .resolve()
            .is_err()
        );
    }
}

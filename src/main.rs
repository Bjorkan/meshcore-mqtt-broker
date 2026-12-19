use meshcore_mqtt_broker::config::{CONFIG_PATH, Config, ignored_environment};
use meshcore_mqtt_broker::frontend::{run_healthcheck, shutdown_signal};
use std::sync::Arc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The configuration file is the only source of settings, including the
    // log level, so load it before logging starts.
    let config = match Config::discover() {
        Ok(config) => Arc::new(config),
        Err(error) => {
            eprintln!("meshcore-mqtt-broker: cannot load {CONFIG_PATH}: {error}");
            return Err(error.into());
        }
    };
    tracing_subscriber::fmt()
        // Production writes to a container log stream, not a terminal. Keep
        // every line plain text so collectors can parse levels and fields
        // without first stripping terminal control sequences.
        .with_ansi(false)
        .with_env_filter(EnvFilter::new(&config.log_level))
        .init();
    for name in ignored_environment(std::env::vars_os().map(|(name, _)| name)) {
        let hint = if name == "RUST_LOG" {
            "set broker.log_level in the config file".to_owned()
        } else {
            format!("settings are read only from {CONFIG_PATH}")
        };
        tracing::warn!(variable = %name, "environment variable ignored: {hint}");
    }

    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        run_healthcheck(&config.healthcheck).await?;
        tracing::info!(url = %config.healthcheck.url, "healthcheck ok (stateless)");
        return Ok(());
    }

    meshcore_mqtt_broker::runtime::run(config, shutdown_signal()).await
}

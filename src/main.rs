use meshcore_mqtt_broker::config::Config;
use meshcore_mqtt_broker::config::{MAX_SUBSCRIPTIONS_PER_SESSION, MAX_TOPIC_LEVELS};
use meshcore_mqtt_broker::frontend::{
    PendingHeaders, StatusState, handle_admitted_connection, run_healthcheck, shutdown_signal,
};
use meshcore_mqtt_broker::meshcore_io::MeshcoreIoRuntime;
use meshcore_mqtt_broker::mqtt::broker::ObserverRegistry;
use meshcore_mqtt_broker::mqtt::broker::{
    HeartbeatPublisher, MemoryRetainStorage, MeshcoreHandler, PolicyRouter,
};
use meshcore_mqtt_broker::target_mqtt::TargetBridge;
use rmqtt::context::ServerContext;
use rmqtt::net::Builder;
use rmqtt::server::MqttServer;
use rmqtt::shared::DefaultShared;
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tracing_subscriber::EnvFilter;

const SHUTDOWN_STEP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FRONTEND_CONNECTIONS: usize = 4_096;
/// Extra slots only loopback peers may use once the main pool is full, so
/// the local Docker healthcheck still reaches `/status` under a flood.
const LOOPBACK_RESERVED_CONNECTIONS: usize = 8;
/// Pause after a failed `accept()` (for example EMFILE or ECONNABORTED)
/// before accepting again, instead of shutting the broker down.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        // Production writes to a container log stream, not a terminal. Keep
        // every line plain text so collectors can parse levels and fields
        // without first stripping terminal control sequences.
        .with_ansi(false)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Arc::new(Config::discover()?);
    if std::env::args().nth(1).as_deref() == Some("healthcheck") {
        run_healthcheck(&config.healthcheck).await?;
        tracing::info!(url = %config.healthcheck.url, "healthcheck ok (stateless)");
        return Ok(());
    }

    run_broker(config).await
}

async fn run_broker(config: Arc<Config>) -> Result<(), Box<dyn std::error::Error>> {
    let (internal_reservation, internal_addr) = reserve_loopback_address()?;
    let instance_id = format!("{}-{}", config.broker_name, uuid::Uuid::new_v4());
    let scx = ServerContext::new().build().await;
    *scx.extends.shared_mut().await =
        Box::new(DefaultShared::new(Some(scx.clone())).with_max_sessions(MAX_FRONTEND_CONNECTIONS));
    let observers = ObserverRegistry::default();
    *scx.extends.router_mut().await = Box::new(PolicyRouter::new(
        scx.clone(),
        config.clone(),
        observers.clone(),
    ));

    let retained = MemoryRetainStorage::new(scx.clone());
    retained.install().await;
    let handler = MeshcoreHandler::new(config.clone(), scx.clone(), observers);
    if !config.ingress.blocklist_path.is_empty() {
        handler
            .reload_blocklist(std::path::Path::new(&config.ingress.blocklist_path))
            .await?;
    }
    let frontend = TcpListener::bind(config.listener).await?;
    let target = TargetBridge::start(
        config.target_mqtt.clone(),
        instance_id.clone(),
        meshcore_mqtt_broker::mqtt::policy::max_accepted_payload_bytes(
            config.json_publish_max_bytes,
        ),
    )
    .map_err(std::io::Error::other)?;
    let meshcore_io = match MeshcoreIoRuntime::start(config.meshcore_io.clone()) {
        Ok(runtime) => runtime,
        Err(error) => {
            if let Some(target) = &target {
                target.stop().await;
            }
            return Err(error.into());
        }
    };
    let handler = handler.with_integrations(target.clone(), meshcore_io.clone());
    let ingress = handler.ingress();
    let _registration = handler.register().await;
    let heartbeat_task = HeartbeatPublisher::spawn(scx.clone());
    let status = StatusState::new(
        instance_id.clone(),
        handler.clone(),
        retained.clone(),
        target.clone(),
        meshcore_io.clone(),
        config.meshcore_io.enabled,
    );
    let trusted_proxies: Arc<[_]> = config.trusted_proxies.clone().into();

    let listener = Builder::new()
        .name(format!("{}/ws-internal", config.broker_name))
        .laddr(internal_addr)
        .reuseaddr(Some(true))
        .reuseport(Some(true))
        .proxy_protocol(true)
        .allow_anonymous(false)
        .max_packet_size(config.ws_max_payload_bytes)
        .max_topic_levels(MAX_TOPIC_LEVELS)
        .max_subscriptions(MAX_SUBSCRIPTIONS_PER_SESSION)
        .message_expiry_interval(Duration::ZERO)
        .session_expiry_interval(Duration::from_secs(300))
        .max_session_expiry_interval(Duration::from_secs(300))
        .bind()?
        .ws()?;
    // Both sockets use SO_REUSEPORT, so RMQTT binds while the reservation is
    // still held. Dropping it only after bind eliminates the ephemeral-port
    // close/rebind race without exposing the reservation to frontend traffic.
    drop(internal_reservation);
    let server = MqttServer::new(scx.clone()).listener(listener).build();
    let mut mqtt_task = tokio::spawn(server.run());
    let mut connections = JoinSet::new();
    let frontend_slots = Arc::new(Semaphore::new(MAX_FRONTEND_CONNECTIONS));
    let loopback_slots = Arc::new(Semaphore::new(LOOPBACK_RESERVED_CONNECTIONS));
    let pending_headers = PendingHeaders::default();
    let stats = meshcore_mqtt_broker::stats::run(&handler, &retained);
    tokio::pin!(stats);
    let maintenance = handler.maintain_blocklist();
    tokio::pin!(maintenance);
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);

    tracing::info!(
        address = %config.listener,
        instance_id,
        "RMQTT MQTT-over-WebSocket and HTTP status listener starting"
    );
    let mut run_error = None;
    let mut mqtt_task_completed = false;
    loop {
        tokio::select! {
            () = &mut stats, if config.stats_log => {
                run_error=Some(std::io::Error::other("statistics reporter stopped"));
                break;
            }
            ()=&mut maintenance=>{
                run_error=Some(std::io::Error::other("blocklist maintenance stopped"));
                break;
            }
            signal = &mut shutdown => {
                if let Err(error) = signal {
                    run_error = Some(std::io::Error::other(error));
                } else {
                    tracing::info!("shutdown signal received");
                }
                break;
            }
            result = &mut mqtt_task => {
                mqtt_task_completed = true;
                run_error = Some(match result {
                    Ok(Ok(())) => std::io::Error::other("RMQTT listener stopped unexpectedly"),
                    Ok(Err(error)) => std::io::Error::other(error),
                    Err(error) => std::io::Error::other(error),
                });
                break;
            }
            accepted = frontend.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let slot = frontend_slots.clone().try_acquire_owned().or_else(|error| {
                            if peer.ip().to_canonical().is_loopback() {
                                loopback_slots.clone().try_acquire_owned()
                            } else {
                                Err(error)
                            }
                        });
                        let Ok(slot) = slot else {
                            tracing::warn!(limit = MAX_FRONTEND_CONNECTIONS, "frontend connection limit reached");
                            drop(stream);
                            continue;
                        };
                        let Some(permit) = pending_headers.admit(peer.ip(), &trusted_proxies) else {
                            tracing::debug!("too many connections from one address awaiting an HTTP header");
                            drop(stream);
                            continue;
                        };
                        let ingress = ingress.clone();
                        let status = status.clone();
                        let ws_max_payload_bytes = config.ws_max_payload_bytes as usize;
                        let trusted_proxies = trusted_proxies.clone();
                        connections.spawn(async move {
                            let _slot = slot;
                            if let Err(error) = handle_admitted_connection(
                                stream,
                                permit,
                                internal_addr,
                                status,
                                ws_max_payload_bytes,
                                trusted_proxies,
                                ingress,
                            ).await {
                                tracing::debug!(%error, "frontend connection closed");
                            }
                        });
                    }
                    Err(error) => {
                        // Accept errors (descriptor exhaustion, a peer that
                        // aborted before accept, ENOBUFS) are transient for
                        // a bound listener: keep serving existing sessions.
                        tracing::warn!(%error, "frontend accept failed; retrying");
                        tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
                    }
                }
            }
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(error) = result {
                    tracing::debug!(%error, "frontend task ended");
                }
            }
        }
    }

    ingress.stop();
    tracing::info!("shutdown: stopping listener and MQTT sessions");
    drop(frontend);
    heartbeat_task.abort();
    if let Err(error) = heartbeat_task.await
        && !error.is_cancelled()
    {
        tracing::warn!(%error, "shutdown: heartbeat task did not join cleanly");
    }
    if !mqtt_task_completed {
        mqtt_task.abort();
        if let Err(error) = mqtt_task.await
            && !error.is_cancelled()
        {
            tracing::warn!(%error, "shutdown: MQTT task did not join cleanly");
        }
    }
    timed_shutdown(
        "MQTT sessions",
        meshcore_mqtt_broker::mqtt::broker::close_all_sessions(&scx),
    )
    .await;
    connections.shutdown().await;
    handler.stop_delayed_closes().await;
    if let Some(runtime) = &meshcore_io {
        timed_shutdown("MeshCore.io", runtime.stop()).await;
    }
    if let Some(bridge) = &target {
        // The bridge owns its drain deadline and must finish abort/join cleanup.
        bridge.stop().await;
    }
    tracing::info!("shutdown: broker stopped");

    if let Some(error) = run_error {
        Err(error.into())
    } else {
        Ok(())
    }
}

fn reserve_loopback_address() -> std::io::Result<(Socket, SocketAddr)> {
    let reservation = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    reservation.set_reuse_address(true)?;
    reservation.set_reuse_port(true)?;
    reservation.bind(&SockAddr::from(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))?;
    reservation.listen(128)?;
    let address = reservation
        .local_addr()?
        .as_socket()
        .ok_or_else(|| std::io::Error::other("loopback reservation has no socket address"))?;
    Ok((reservation, address))
}

async fn timed_shutdown(label: &str, operation: impl Future<Output = ()>) {
    if tokio::time::timeout(SHUTDOWN_STEP_TIMEOUT, operation)
        .await
        .is_err()
    {
        tracing::warn!(label, "shutdown step timed out; continuing");
    }
}

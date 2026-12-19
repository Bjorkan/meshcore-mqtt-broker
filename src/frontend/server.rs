use super::StatusState;
use super::proxy::{forwarded_source, proxy_protocol_line};
use super::websocket::{is_websocket_upgrade, proxy_websocket, read_header};
use crate::config::IpNetwork;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

pub async fn handle_frontend_connection(
    mut client: TcpStream,
    internal_mqtt: SocketAddr,
    status: StatusState,
    ws_max_payload_bytes: usize,
    trusted_proxies: Arc<[IpNetwork]>,
    ingress: crate::ingress::Ingress,
) -> io::Result<()> {
    let transport_peer = client.peer_addr()?;
    let external_local = client.local_addr()?;
    let (header, client_trailing) = read_header(&mut client).await?;
    let request = std::str::from_utf8(&header).unwrap_or_default();
    let request_line = request.lines().next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();

    if path == "/status" {
        if method != "GET" {
            return write_response(
                &mut client,
                "405 Method Not Allowed",
                b"",
                &[("Allow", "GET")],
            )
            .await;
        }
        let body = serde_json::to_vec(&status.body().await).map_err(io::Error::other)?;
        return write_response(
            &mut client,
            "200 OK",
            &body,
            &[
                ("Content-Type", "application/json; charset=utf-8"),
                ("Cache-Control", "no-store"),
            ],
        )
        .await;
    }

    if method == "GET" && is_websocket_upgrade(request) {
        let source = forwarded_source(request, transport_peer, &trusted_proxies);
        let mut rules = ingress.changes();
        if rules.borrow().ip(source.ip()) {
            ingress.stats().update(|e| e.blocked += 1);
            return write_response(&mut client, "403 Forbidden", b"", &[]).await;
        }
        let Some(_permit) = ingress.admit(source.ip()) else {
            return write_response(&mut client, "429 Too Many Requests", b"", &[]).await;
        };
        let transport = async {
            let mut upstream = TcpStream::connect(internal_mqtt).await?;
            upstream
                .write_all(proxy_protocol_line(source, external_local).as_bytes())
                .await?;
            upstream.write_all(&header).await?;
            let (response, upstream_trailing) = read_header(&mut upstream).await?;
            let upgraded = response.starts_with(b"HTTP/1.1 101 ");
            let _socket = upgraded.then(|| ingress.stats().socket());
            client.write_all(&response).await?;
            client.write_all(&upstream_trailing).await?;
            proxy_websocket(
                client,
                upstream,
                client_trailing,
                ws_max_payload_bytes,
                crate::stats::Output::new(status.handler.clone(), source),
            )
            .await
        };
        return tokio::select! {
            biased;
            _=rules.wait_for(|r|r.ip(source.ip()))=>{ingress.stats().update(|e|e.blocked+=1);Ok(())},
            result=transport=>result
        };
    }

    write_response(&mut client, "404 Not Found", b"", &[]).await
}
async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> io::Result<()> {
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        response.push_str(name);
        response.push_str(": ");
        response.push_str(value);
        response.push_str("\r\n");
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await
}

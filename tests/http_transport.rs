use std::net::SocketAddr;
use std::time::Duration;

use playdqmj1_server::{LoadedRules, ServerConfig, ServerInstance, StorageLocation};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::connect_async;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const PATIENCE: Duration = Duration::from_secs(5);
const PARTIAL: &[u8] = b"GET /api/v1/status HTTP/1.1\r\nHost: localhost\r\n";

async fn start(change: impl FnOnce(&mut ServerConfig)) -> TestResult<ServerInstance> {
    let mut config = ServerConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        admin_bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        storage: StorageLocation::InMemory,
        ..ServerConfig::default()
    };
    change(&mut config);
    Ok(ServerInstance::start(config, LoadedRules::synthetic()?).await?)
}

async fn wait_for_sockets(server: &ServerInstance, expected: usize) -> TestResult {
    timeout(PATIENCE, async {
        while server.open_sockets() != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(())
}

async fn status_line(tcp: &mut TcpStream) -> TestResult<String> {
    tcp.write_all(PARTIAL).await?;
    tcp.write_all(b"Connection: close\r\n\r\n").await?;
    let mut reply = String::new();
    timeout(PATIENCE, tcp.read_to_string(&mut reply)).await??;
    Ok(reply.lines().next().unwrap_or_default().to_string())
}

#[tokio::test]
async fn an_unfinished_request_header_expires() -> TestResult {
    let server = start(|config| config.header_timeout_secs = 1).await?;
    let mut tcp = TcpStream::connect(server.local_addr()).await?;
    tcp.write_all(PARTIAL).await?;
    let mut reply = Vec::new();
    timeout(PATIENCE, tcp.read_to_end(&mut reply)).await??;
    wait_for_sockets(&server, 0).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn shutdown_ends_with_an_unfinished_request_header_open() -> TestResult {
    let server = start(|config| config.header_timeout_secs = 60).await?;
    let mut tcp = TcpStream::connect(server.local_addr()).await?;
    tcp.write_all(PARTIAL).await?;
    wait_for_sockets(&server, 1).await?;
    timeout(PATIENCE, server.shutdown()).await??;
    let mut reply = Vec::new();
    timeout(PATIENCE, tcp.read_to_end(&mut reply)).await??;
    Ok(())
}

#[tokio::test]
async fn a_response_that_stops_progressing_is_cut() -> TestResult {
    let server = start(|config| {
        config.send_timeout_secs = 1;
        config.header_timeout_secs = 60;
    })
    .await?;
    let socket = TcpSocket::new_v4()?;
    socket.set_recv_buffer_size(4_096)?;
    let mut tcp = socket.connect(server.local_addr()).await?;
    let request = "GET /api/v1/openapi.json HTTP/1.1\r\nHost: localhost\r\n\r\n";
    tcp.write_all(request.repeat(100).as_bytes()).await?;
    wait_for_sockets(&server, 1).await?;
    wait_for_sockets(&server, 0).await?;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn oversized_request_headers_are_refused() -> TestResult {
    let server = start(|_| {}).await?;
    let mut tcp = TcpStream::connect(server.local_addr()).await?;
    tcp.write_all(PARTIAL).await?;
    tcp.write_all(format!("X-Padding: {}\r\n\r\n", "x".repeat(16 * 1024)).as_bytes())
        .await?;
    let mut reply = [0u8; 12];
    timeout(PATIENCE, tcp.read_exact(&mut reply)).await??;
    assert_eq!(&reply, b"HTTP/1.1 431");
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn websockets_hold_a_tcp_slot_until_they_close() -> TestResult {
    let server = start(|config| {
        config.max_connections = 1;
        config.max_tcp_connections = 1;
    })
    .await?;
    let addr = server.local_addr();
    let (ws, _) = connect_async(format!("ws://{addr}/ws")).await?;
    assert_eq!(server.open_sockets(), 1);
    let mut refused = TcpStream::connect(addr).await?;
    let mut byte = [0u8; 1];
    let read = timeout(PATIENCE, refused.read(&mut byte)).await?;
    assert!(matches!(read, Ok(0) | Err(_)));
    drop(ws);
    wait_for_sockets(&server, 0).await?;
    let mut tcp = TcpStream::connect(addr).await?;
    assert_eq!(status_line(&mut tcp).await?, "HTTP/1.1 200 OK");
    server.shutdown().await?;
    Ok(())
}

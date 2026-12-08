//! 桌面端托管的本地桥接服务：仅监听 127.0.0.1，逐连接握手后服务 JSON-lines RPC。

use std::io::{BufReader, BufWriter};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::Value;

use super::AgentError;
use super::wire::{
    BRIDGE_PROTOCOL_NAME, BRIDGE_PROTOCOL_VERSION, BridgeInfo, HANDSHAKE_MAX_BYTES,
    HandshakeMessage, MAX_FRAME_BYTES, RpcRequest, RpcResponse, constant_time_eq, handshake_mac,
    read_frame, write_frame,
};

/// 桥接请求处理器。GUI 侧把请求转成主线程命令并等待结果；
/// 测试侧可以直接用闭包模拟。
pub trait BridgeHandler: Send + Sync {
    fn handle(&self, method: &str, params: Value) -> Result<Value, AgentError>;
}

impl<F> BridgeHandler for F
where
    F: Fn(&str, Value) -> Result<Value, AgentError> + Send + Sync,
{
    fn handle(&self, method: &str, params: Value) -> Result<Value, AgentError> {
        self(method, params)
    }
}

pub struct BridgeServer {
    info: BridgeInfo,
    file_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    active: Arc<Mutex<Vec<TcpStream>>>,
    accept_thread: Option<JoinHandle<()>>,
}

impl BridgeServer {
    /// 启动桥接并写入发现文件。端口由系统分配（127.0.0.1:0）。
    pub fn start(
        file_path: PathBuf,
        app_version: String,
        handler: Arc<dyn BridgeHandler>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .map_err(|e| format!("bind 127.0.0.1 failed: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("listener nonblocking failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("listener address failed: {e}"))?
            .port();
        let info = BridgeInfo {
            version: BRIDGE_PROTOCOL_VERSION,
            port,
            pid: std::process::id(),
            token: random_hex(),
            app_version,
            started_at: chrono::Local::now().timestamp_millis(),
            protocol: BRIDGE_PROTOCOL_NAME.to_string(),
        };
        write_bridge_file(&file_path, &info)
            .map_err(|e| format!("write {} failed: {e}", file_path.display()))?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let active = Arc::new(Mutex::new(Vec::<TcpStream>::new()));
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_active = Arc::clone(&active);
        let token = info.token.clone();
        let app_version = info.app_version.clone();
        let accept_thread = thread::Builder::new()
            .name("mqttx-bridge-accept".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    token,
                    app_version,
                    handler,
                    thread_shutdown,
                    thread_active,
                );
            })
            .map_err(|e| format!("spawn bridge accept thread failed: {e}"))?;

        Ok(Self {
            info,
            file_path,
            shutdown,
            active,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn port(&self) -> u16 {
        self.info.port
    }

    pub fn info(&self) -> &BridgeInfo {
        &self.info
    }

    pub fn stop(&mut self) {
        if self.shutdown.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(sockets) = self.active.lock() {
            for socket in sockets.iter() {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        remove_own_bridge_file(&self.file_path, &self.info);
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(
    listener: TcpListener,
    token: String,
    app_version: String,
    handler: Arc<dyn BridgeHandler>,
    shutdown: Arc<AtomicBool>,
    active: Arc<Mutex<Vec<TcpStream>>>,
) {
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let tracked = match stream.try_clone() {
                    Ok(s) => s,
                    Err(_) => continue,
                };
                if let Ok(mut list) = active.lock() {
                    list.push(tracked);
                }
                let token = token.clone();
                let app_version = app_version.clone();
                let handler = Arc::clone(&handler);
                let shutdown = Arc::clone(&shutdown);
                let active_for_client = Arc::clone(&active);
                let peer = stream.peer_addr().ok();
                let _ = thread::Builder::new()
                    .name("mqttx-bridge-client".into())
                    .spawn(move || {
                        let _ = handle_client(
                            stream,
                            &token,
                            &app_version,
                            handler.as_ref(),
                            &shutdown,
                        );
                        // 移除本连接的跟踪副本，否则克隆句柄会让已结束的
                        // 客户端 socket 一直存活到桥接停止。
                        if let Ok(mut list) = active_for_client.lock() {
                            list.retain(|s| s.peer_addr().ok() != peer);
                        }
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) if shutdown.load(Ordering::SeqCst) => break,
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn handle_client(
    stream: TcpStream,
    token: &str,
    app_version: &str,
    handler: &dyn BridgeHandler,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = BufWriter::new(stream);

    let hello = read_frame(&mut reader, HANDSHAKE_MAX_BYTES)?;
    let Some(line) = hello else {
        return Ok(());
    };
    let hello: HandshakeMessage = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(e) => {
            let _ = write_frame(
                &mut writer,
                &HandshakeMessage::Error {
                    code: "protocol_error".into(),
                    message: format!("invalid hello: {e}"),
                },
            );
            return Ok(());
        }
    };
    let HandshakeMessage::Hello { protocol, .. } = hello else {
        let _ = write_frame(
            &mut writer,
            &HandshakeMessage::Error {
                code: "protocol_error".into(),
                message: "expected hello".into(),
            },
        );
        return Ok(());
    };
    if protocol != BRIDGE_PROTOCOL_VERSION {
        let _ = write_frame(
            &mut writer,
            &HandshakeMessage::Error {
                code: "unsupported_version".into(),
                message: format!(
                    "bridge protocol {protocol} is not supported (expected {BRIDGE_PROTOCOL_VERSION})"
                ),
            },
        );
        return Ok(());
    }

    let nonce = random_hex();
    write_frame(
        &mut writer,
        &HandshakeMessage::Challenge {
            nonce: nonce.clone(),
        },
    )?;
    let auth = read_frame(&mut reader, HANDSHAKE_MAX_BYTES)?;
    let Some(line) = auth else {
        return Ok(());
    };
    let auth: HandshakeMessage = match serde_json::from_str(&line) {
        Ok(v) => v,
        Err(_) => {
            let _ = write_frame(
                &mut writer,
                &HandshakeMessage::Error {
                    code: "protocol_error".into(),
                    message: "invalid auth".into(),
                },
            );
            return Ok(());
        }
    };
    let HandshakeMessage::Auth { mac } = auth else {
        let _ = write_frame(
            &mut writer,
            &HandshakeMessage::Error {
                code: "protocol_error".into(),
                message: "expected auth".into(),
            },
        );
        return Ok(());
    };
    if !constant_time_eq(handshake_mac(token, &nonce).as_bytes(), mac.as_bytes()) {
        let _ = write_frame(
            &mut writer,
            &HandshakeMessage::Error {
                code: "unauthorized".into(),
                message: "invalid bridge token".into(),
            },
        );
        return Ok(());
    }
    write_frame(
        &mut writer,
        &HandshakeMessage::Ready {
            protocol: BRIDGE_PROTOCOL_VERSION,
            app_version: app_version.to_string(),
        },
    )?;

    writer
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(180)))?;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let line = match read_frame(&mut reader, MAX_FRAME_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(_) => break,
        };
        let req: RpcRequest = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_frame(
                    &mut writer,
                    &RpcResponse {
                        id: 0,
                        ok: false,
                        result: None,
                        error: Some(AgentError::protocol_error(format!("invalid request: {e}"))),
                    },
                );
                break;
            }
        };
        let response = match handler.handle(&req.method, req.params) {
            Ok(result) => RpcResponse {
                id: req.id,
                ok: true,
                result: Some(result),
                error: None,
            },
            Err(error) => RpcResponse {
                id: req.id,
                ok: false,
                result: None,
                error: Some(error),
            },
        };
        if write_frame(&mut writer, &response).is_err() {
            break;
        }
    }
    Ok(())
}

fn random_hex() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn write_bridge_file(path: &Path, info: &BridgeInfo) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(info)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    if std::fs::rename(&tmp, path).is_err() {
        // Windows 上目标已存在时个别文件系统会拒绝 rename：退化为删除再改名。
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

fn remove_own_bridge_file(path: &Path, info: &BridgeInfo) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(found) = serde_json::from_str::<BridgeInfo>(&text) else {
        return;
    };
    if found.pid == info.pid && found.port == info.port && found.token == info.token {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::wire::BRIDGE_FILE_NAME;

    #[test]
    fn server_writes_and_removes_bridge_file() {
        let dir = std::env::temp_dir().join(format!("mqttx-bridge-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(BRIDGE_FILE_NAME);
        let handler: Arc<dyn BridgeHandler> = Arc::new(|method: &str, params: Value| {
            if method == "echo" {
                Ok(params)
            } else {
                Err(AgentError::not_found("unknown method"))
            }
        });
        let server = BridgeServer::start(file.clone(), "test".into(), handler).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let info: BridgeInfo = serde_json::from_str(&text).unwrap();
        assert_eq!(info.version, BRIDGE_PROTOCOL_VERSION);
        assert_eq!(info.port, server.port());
        assert!(info.token.len() >= 64);
        drop(server);
        assert!(!file.exists(), "bridge file should be removed on drop");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

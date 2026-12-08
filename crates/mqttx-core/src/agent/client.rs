//! CLI 侧桥接客户端：读取发现文件、完成 HMAC 握手、发送逐行 RPC。

use std::io::{BufReader, BufWriter};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use super::AgentError;
use super::wire::{
    BRIDGE_PROTOCOL_VERSION, BridgeInfo, HANDSHAKE_MAX_BYTES, HandshakeMessage, MAX_FRAME_BYTES,
    RpcRequest, RpcResponse, handshake_mac, read_frame, write_frame,
};

pub struct BridgeClient {
    reader: BufReader<TcpStream>,
    writer: BufWriter<TcpStream>,
    info: BridgeInfo,
    next_id: u64,
}

impl BridgeClient {
    /// 连接运行中的 GUI 桥接。失败时返回带操作提示的 `bridge_unavailable`。
    pub fn connect(file_path: &Path, timeout: Duration) -> Result<Self, AgentError> {
        let text = std::fs::read_to_string(file_path).map_err(|e| {
            AgentError::bridge_unavailable(format!(
                "bridge file {} is unavailable: {e} (enable MCP bridge in MQTTX settings)",
                file_path.display()
            ))
        })?;
        let info: BridgeInfo = serde_json::from_str(&text)
            .map_err(|e| AgentError::bridge_unavailable(format!("invalid bridge file: {e}")))?;
        if info.version != BRIDGE_PROTOCOL_VERSION {
            return Err(AgentError::unsupported_version(format!(
                "bridge file version {} is not supported (expected {BRIDGE_PROTOCOL_VERSION})",
                info.version
            )));
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| {
            AgentError::bridge_unavailable(format!(
                "connect 127.0.0.1:{} failed: {e} (is MQTTX running with the MCP bridge enabled?)",
                info.port
            ))
        })?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| AgentError::bridge_unavailable(format!("set read timeout failed: {e}")))?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| {
            AgentError::bridge_unavailable(format!("set write timeout failed: {e}"))
        })?;

        let mut reader =
            BufReader::new(stream.try_clone().map_err(|e| {
                AgentError::bridge_unavailable(format!("clone socket failed: {e}"))
            })?);
        let mut writer = BufWriter::new(stream);

        write_frame(
            &mut writer,
            &HandshakeMessage::Hello {
                protocol: BRIDGE_PROTOCOL_VERSION,
                client: "mqttx-cli".into(),
                version: env!("CARGO_PKG_VERSION").into(),
            },
        )
        .map_err(|e| AgentError::bridge_unavailable(format!("send hello failed: {e}")))?;

        let challenge = read_frame(&mut reader, HANDSHAKE_MAX_BYTES)
            .map_err(|e| AgentError::bridge_unavailable(format!("read challenge failed: {e}")))?
            .ok_or_else(|| AgentError::bridge_unavailable("bridge closed during handshake"))?;
        let nonce = match serde_json::from_str::<HandshakeMessage>(&challenge)
            .map_err(|e| AgentError::protocol_error(format!("invalid challenge: {e}")))?
        {
            HandshakeMessage::Challenge { nonce } => nonce,
            HandshakeMessage::Error { code, message } => {
                return Err(AgentError::new(code, message));
            }
            other => {
                return Err(AgentError::protocol_error(format!(
                    "unexpected handshake message: {other:?}"
                )));
            }
        };

        write_frame(
            &mut writer,
            &HandshakeMessage::Auth {
                mac: handshake_mac(&info.token, &nonce),
            },
        )
        .map_err(|e| AgentError::bridge_unavailable(format!("send auth failed: {e}")))?;

        let ready = read_frame(&mut reader, HANDSHAKE_MAX_BYTES)
            .map_err(|e| AgentError::bridge_unavailable(format!("read ready failed: {e}")))?
            .ok_or_else(|| AgentError::bridge_unavailable("bridge closed during handshake"))?;
        match serde_json::from_str::<HandshakeMessage>(&ready)
            .map_err(|e| AgentError::protocol_error(format!("invalid ready: {e}")))?
        {
            HandshakeMessage::Ready { protocol, .. } => {
                if protocol != BRIDGE_PROTOCOL_VERSION {
                    return Err(AgentError::unsupported_version(format!(
                        "bridge protocol {protocol} is not supported"
                    )));
                }
            }
            HandshakeMessage::Error { code, message } => {
                return Err(AgentError::new(code, message));
            }
            other => {
                return Err(AgentError::protocol_error(format!(
                    "unexpected handshake message: {other:?}"
                )));
            }
        }

        Ok(Self {
            reader,
            writer,
            info,
            next_id: 1,
        })
    }

    pub fn info(&self) -> &BridgeInfo {
        &self.info
    }

    /// 发送一次 RPC 并等待响应；服务端出错时原样返回错误码。
    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AgentError> {
        self.reader
            .get_ref()
            .set_read_timeout(Some(timeout))
            .map_err(|e| AgentError::internal(format!("set read timeout failed: {e}")))?;
        let id = self.next_id;
        self.next_id += 1;
        let req = RpcRequest {
            id,
            method: method.to_string(),
            params,
        };
        write_frame(&mut self.writer, &req)
            .map_err(|e| AgentError::bridge_unavailable(format!("send request failed: {e}")))?;

        let line = read_frame(&mut self.reader, MAX_FRAME_BYTES)
            .map_err(|e| {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) {
                    AgentError::timeout(format!("bridge request {method} timed out: {e}"))
                } else {
                    AgentError::bridge_unavailable(format!("read response failed: {e}"))
                }
            })?
            .ok_or_else(|| AgentError::bridge_unavailable("bridge closed the connection"))?;
        let response: RpcResponse = serde_json::from_str(&line)
            .map_err(|e| AgentError::protocol_error(format!("invalid response: {e}")))?;
        if response.id != id {
            return Err(AgentError::protocol_error(format!(
                "response id {} does not match request {id}",
                response.id
            )));
        }
        if response.ok {
            Ok(response.result.unwrap_or(Value::Null))
        } else {
            Err(response
                .error
                .unwrap_or_else(|| AgentError::internal("bridge returned ok=false without error")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::server::{BridgeHandler, BridgeServer};
    use crate::agent::wire::BRIDGE_FILE_NAME;
    use std::sync::Arc;

    fn start_test_server() -> (tempfile::TempDir, BridgeServer) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(BRIDGE_FILE_NAME);
        let handler: Arc<dyn BridgeHandler> = Arc::new(|method: &str, params: Value| {
            if method == "echo" {
                Ok(params)
            } else {
                Err(AgentError::not_found("unknown method"))
            }
        });
        let server = BridgeServer::start(file, "test".into(), handler).unwrap();
        (dir, server)
    }

    #[test]
    fn client_roundtrips_rpc_and_errors() {
        let (dir, server) = start_test_server();
        let file = dir.path().join(BRIDGE_FILE_NAME);
        let mut client = BridgeClient::connect(&file, Duration::from_secs(2)).expect("handshake");
        let result = client
            .call("echo", serde_json::json!({"v": 1}), Duration::from_secs(2))
            .expect("echo");
        assert_eq!(result["v"], 1);
        let err = client
            .call("missing", Value::Null, Duration::from_secs(2))
            .expect_err("unknown method");
        assert_eq!(err.code, "not_found");
        assert!(server.port() > 0);
    }

    #[test]
    fn client_rejects_wrong_token() {
        let (dir, _server) = start_test_server();
        let file = dir.path().join(BRIDGE_FILE_NAME);
        let text = std::fs::read_to_string(&file).unwrap();
        let mut info: BridgeInfo = serde_json::from_str(&text).unwrap();
        info.token = "00".repeat(32);
        std::fs::write(&file, serde_json::to_vec(&info).unwrap()).unwrap();
        let err = BridgeClient::connect(&file, Duration::from_secs(2))
            .err()
            .expect("bad token");
        assert_eq!(err.code, "unauthorized");
    }

    #[test]
    fn missing_file_is_bridge_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let err = BridgeClient::connect(&dir.path().join("missing.json"), Duration::from_secs(1))
            .err()
            .expect("missing file");
        assert_eq!(err.code, "bridge_unavailable");
    }
}

//! 本地桥接的线格式：帧、握手消息与 HMAC。

use std::io::{self, BufRead, Write};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;
pub const BRIDGE_PROTOCOL_NAME: &str = "mqttx-bridge/1";
pub const BRIDGE_FILE_NAME: &str = "mcp-bridge.json";
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
pub const HANDSHAKE_MAX_BYTES: usize = 4096;

type HmacSha256 = Hmac<Sha256>;

/// 握手 MAC 的输入带协议域前缀，避免 token 被复用到其他用途。
pub fn handshake_mac(token: &str, nonce: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(token.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("mqttx-bridge-v1:{nonce}").as_bytes());
    hex_lower(&mac.finalize().into_bytes())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 常数时间比较，避免按字节提前返回泄露 MAC 前缀。
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 读取一行 JSON（以 `\n` 结尾），上限 `max_bytes`；EOF 返回 `Ok(None)`。
pub fn read_frame<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let take = available
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(available.len());
        if buf.len() + take > max_bytes + 2 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge frame exceeds size limit",
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        if buf.last() == Some(&b'\n') {
            break;
        }
    }
    let s = String::from_utf8(buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bridge frame is not UTF-8"))?;
    Ok(Some(s.trim_end_matches(['\r', '\n']).to_string()))
}

/// 写一行 JSON 并 flush，供逐请求/逐响应协议使用。
pub fn write_frame<W: Write>(writer: &mut W, value: &impl Serialize) -> io::Result<()> {
    let line =
        serde_json::to_string(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if line.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge frame exceeds size limit",
        ));
    }
    writeln!(writer, "{line}")?;
    writer.flush()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HandshakeMessage {
    Hello {
        protocol: u32,
        client: String,
        version: String,
    },
    Challenge {
        nonce: String,
    },
    Auth {
        mac: String,
    },
    Ready {
        protocol: u32,
        app_version: String,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub result: Option<serde_json::Value>,
    #[serde(default)]
    pub error: Option<super::AgentError>,
}

/// GUI 启动桥接时写入的发现文件。token 是本机共享密钥，绝不可打印。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeInfo {
    pub version: u32,
    pub port: u16,
    pub pid: u32,
    pub token: String,
    pub app_version: String,
    pub started_at: i64,
    pub protocol: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_mac_is_stable_and_token_bound() {
        let a = handshake_mac("token", "nonce");
        let b = handshake_mac("token", "nonce");
        assert_eq!(a, b);
        assert_eq!(a.len(), 64);
        assert_ne!(a, handshake_mac("other", "nonce"));
        assert_ne!(a, handshake_mac("token", "other"));
    }

    #[test]
    fn constant_time_eq_matches_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn frame_roundtrip_preserves_json() {
        let req = RpcRequest {
            id: 1,
            method: "app.info".into(),
            params: serde_json::json!({"x": 1}),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        let mut reader = io::Cursor::new(buf);
        let line = read_frame(&mut reader, MAX_FRAME_BYTES).unwrap().unwrap();
        let decoded: RpcRequest = serde_json::from_str(&line).unwrap();
        assert_eq!(decoded.method, "app.info");
    }

    #[test]
    fn frame_rejects_oversized_lines() {
        let data = b"1234567890\n".to_vec();
        let mut reader = io::Cursor::new(data);
        assert!(read_frame(&mut reader, 4).is_err());
    }
}

use serde::{Deserialize, Serialize};

/// 稳定的错误码 + 面向调用方的英文说明。
///
/// 错误码用于 CLI 退出码映射与 MCP 结果；消息不参与本地化，
/// 避免 GUI 语言设置影响 CLI 输出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentError {
    pub code: String,
    pub message: String,
}

impl AgentError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn bridge_unavailable(message: impl Into<String>) -> Self {
        Self::new("bridge_unavailable", message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new("unauthorized", message)
    }

    pub fn protocol_error(message: impl Into<String>) -> Self {
        Self::new("protocol_error", message)
    }

    pub fn unsupported_version(message: impl Into<String>) -> Self {
        Self::new("unsupported_version", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new("invalid_params", message)
    }

    pub fn not_connected(message: impl Into<String>) -> Self {
        Self::new("not_connected", message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new("timeout", message)
    }

    pub fn broker_error(message: impl Into<String>) -> Self {
        Self::new("broker_error", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal", message)
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AgentError {}

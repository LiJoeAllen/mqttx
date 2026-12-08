//! CLI / MCP 与桌面应用之间的共享协议层。
//!
//! 本模块只依赖 std / serde，不依赖 GPUI：桌面端用它托管本地桥接，
//! CLI 用它作为客户端与 MCP 结果类型，双方 DTO 不会漂移。

pub mod client;
pub mod dto;
pub mod error;
pub mod server;
pub mod wire;

pub use client::BridgeClient;
pub use dto::*;
pub use error::AgentError;
pub use server::{BridgeHandler, BridgeServer};

//! GUI 桥接客户端辅助与连接选择器。

use std::time::Duration;

use mqttx_core::agent::{AgentStatus, BridgeClient};
use mqttx_core::model::ConnectionConfig;
use mqttx_core::store::Storage;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{CliError, Result};

pub fn open(storage: &Storage) -> Result<BridgeClient> {
    BridgeClient::connect(&storage.bridge_path(), Duration::from_secs(3))
        .map_err(CliError::from_agent)
}

pub fn call(
    client: &mut BridgeClient,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    client
        .call(method, params, timeout)
        .map_err(CliError::from_agent)
}

pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|e| CliError::new("protocol_error", format!("invalid bridge response: {e}")))
}

pub fn resolve_connection(storage: &Storage, selector: &str) -> Result<ConnectionConfig> {
    mqttx_core::agent::resolve_connection(&storage.load_connections(), selector)
        .map_err(CliError::from_agent)
}

pub fn status_list(value: Value) -> Result<Vec<AgentStatus>> {
    #[derive(serde::Deserialize)]
    struct Statuses {
        statuses: Vec<AgentStatus>,
    }
    let parsed: Statuses = from_value(value)?;
    Ok(parsed.statuses)
}

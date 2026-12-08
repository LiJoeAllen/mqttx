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
    let connections = storage.load_connections();
    if let Some(cfg) = connections.iter().find(|c| c.id == selector) {
        return Ok(cfg.clone());
    }
    let exact: Vec<&ConnectionConfig> = connections.iter().filter(|c| c.name == selector).collect();
    if exact.len() == 1 {
        return Ok(exact[0].clone());
    }
    if exact.len() > 1 {
        let ids: Vec<&str> = exact.iter().map(|c| c.id.as_str()).collect();
        return Err(CliError::new(
            "invalid_params",
            format!(
                "connection name {selector:?} is ambiguous; use one of the ids: {}",
                ids.join(", ")
            ),
        ));
    }
    let folded = selector.to_lowercase();
    let ci: Vec<&ConnectionConfig> = connections
        .iter()
        .filter(|c| c.name.to_lowercase() == folded)
        .collect();
    if ci.len() == 1 {
        return Ok(ci[0].clone());
    }
    if ci.len() > 1 {
        let ids: Vec<&str> = ci.iter().map(|c| c.id.as_str()).collect();
        return Err(CliError::new(
            "invalid_params",
            format!(
                "connection name {selector:?} is ambiguous; use one of the ids: {}",
                ids.join(", ")
            ),
        ));
    }
    Err(CliError::new(
        "not_found",
        format!("connection {selector:?} not found in MQTTX data directory"),
    ))
}

pub fn status_list(value: Value) -> Result<Vec<AgentStatus>> {
    #[derive(serde::Deserialize)]
    struct Statuses {
        statuses: Vec<AgentStatus>,
    }
    let parsed: Statuses = from_value(value)?;
    Ok(parsed.statuses)
}

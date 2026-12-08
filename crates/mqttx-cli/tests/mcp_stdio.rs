//! 端到端：启动真实的 `mqttx-cli mcp` 进程，走 stdio JSON-RPC。

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

#[test]
fn mcp_stdio_initialize_list_and_app_info() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_mqttx-cli"))
        .arg("mcp")
        .arg("--headless")
        .env("MQTTX_DATA_DIR", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mqttx-cli mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}
        }}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"get_app_info","arguments":{}
        }}),
    ];
    for req in &requests {
        writeln!(stdin, "{req}").unwrap();
    }
    stdin.flush().unwrap();

    let mut responses = Vec::new();
    for _ in 0..3 {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read MCP response");
        assert!(!line.is_empty(), "server closed early");
        responses.push(serde_json::from_str::<Value>(&line).expect("valid JSON"));
    }

    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "mqttx");
    let tools = responses[1]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "publish"));
    assert!(tools.iter().any(|t| t["name"] == "wait_for_message"));

    let text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let info: Value = serde_json::from_str(text).unwrap();
    assert_eq!(info["backend"], "headless");
    assert_eq!(responses[2]["result"]["isError"], false);

    drop(stdin);
    let _ = child.wait();
}

use mqttx_core::agent::AgentError;

/// CLI 统一错误：稳定错误码 + 人类可读消息 + 退出码。
#[derive(Debug, Clone)]
pub struct CliError {
    pub code: String,
    pub message: String,
    pub exit: i32,
}

impl CliError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let exit = exit_for_code(&code);
        Self {
            code,
            message: message.into(),
            exit,
        }
    }

    pub fn from_agent(err: AgentError) -> Self {
        Self::new(err.code, err.message)
    }

    pub fn report(&self, json: bool) {
        if json {
            let value = serde_json::json!({
                "error": { "code": self.code, "message": self.message }
            });
            eprintln!("{value}");
        } else {
            eprintln!("error [{}]: {}", self.code, self.message);
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

fn exit_for_code(code: &str) -> i32 {
    match code {
        "not_found" | "invalid_params" => 3,
        "bridge_unavailable" | "unauthorized" | "unsupported_version" => 4,
        "not_connected" | "timeout" | "broker_error" => 5,
        _ => 6,
    }
}

pub type Result<T> = std::result::Result<T, CliError>;

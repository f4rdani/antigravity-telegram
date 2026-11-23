use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default)]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RpcRequest<P: Serialize> {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: &'static str,
    pub params: P,
}

#[derive(Debug, Clone, Serialize)]
pub struct RpcNotification<P: Serialize> {
    pub jsonrpc: &'static str,
    pub method: &'static str,
    pub params: P,
}

#[derive(Debug, Clone, Serialize)]
pub struct RpcResponse<R: Serialize> {
    pub jsonrpc: &'static str,
    pub id: Value,
    pub result: R,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IncomingWireMessage {
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<RpcError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u32,
    pub client_capabilities: Value,
    pub client_info: ClientInfo,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default)]
pub struct PromptCapabilities {
    pub image: bool,
    pub audio: bool,
    pub embedded_context: bool,
}

impl<'de> Deserialize<'de> for PromptCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Ok(Self {
            image: v.get("image").and_then(Value::as_bool).unwrap_or(false),
            audio: v.get("audio").and_then(Value::as_bool).unwrap_or(false),
            embedded_context: v
                .get("embeddedContext")
                .or_else(|| v.get("embedded_context"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct AgentCapabilities {
    pub load_session: bool,
    pub prompt_capabilities: PromptCapabilities,
}

impl<'de> Deserialize<'de> for AgentCapabilities {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        let load_session = v
            .get("loadSession")
            .or_else(|| v.get("load_session"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let prompt_capabilities = v
            .get("promptCapabilities")
            .or_else(|| v.get("prompt_capabilities"))
            .cloned()
            .and_then(|p| serde_json::from_value(p).ok())
            .unwrap_or_default();
        Ok(Self {
            load_session,
            prompt_capabilities,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub agent_capabilities: AgentCapabilities,
    pub agent_info: AgentInfo,
    pub auth_methods: Vec<AuthMethod>,
}

impl<'de> Deserialize<'de> for InitializeResult {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        let protocol_version = v
            .get("protocolVersion")
            .or_else(|| v.get("protocol_version"))
            .and_then(Value::as_u64)
            .unwrap_or(1) as u32;
        let agent_capabilities = v
            .get("agentCapabilities")
            .or_else(|| v.get("agent_capabilities"))
            .cloned()
            .and_then(|c| serde_json::from_value(c).ok())
            .unwrap_or_default();
        let agent_info = v
            .get("agentInfo")
            .or_else(|| v.get("agent_info"))
            .cloned()
            .and_then(|i| serde_json::from_value(i).ok())
            .unwrap_or_default();
        let auth_methods = v
            .get("authMethods")
            .or_else(|| v.get("auth_methods"))
            .cloned()
            .and_then(|a| serde_json::from_value(a).ok())
            .unwrap_or_default();
        Ok(Self {
            protocol_version,
            agent_capabilities,
            agent_info,
            auth_methods,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionParams {
    pub cwd: String,
    pub mcp_servers: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub additional_directories: Vec<String>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeSessionParams {
    pub session_id: String,
    pub cwd: String,
    pub mcp_servers: Vec<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseSessionParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelInfo {
    pub model_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelsState {
    pub available_models: Vec<ModelInfo>,
    pub current_model_id: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModesState {
    pub current_mode_id: String,
    pub available_modes: Vec<ModeInfo>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigOptionChoice {
    pub value: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    #[serde(rename = "type")]
    pub option_type: String,
    pub current_value: String,
    pub options: Vec<ConfigOptionChoice>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewSessionResult {
    pub session_id: String,
    pub models: Option<ModelsState>,
    pub modes: Option<ModesState>,
    pub config_options: Vec<ConfigOption>,
}

#[derive(Debug, Clone, Default)]
pub struct SessionSummary {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
}

impl<'de> Deserialize<'de> for SessionSummary {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Ok(Self {
            session_id: get_str(&v, &["sessionId", "session_id", "id"]),
            cwd: get_str(&v, &["cwd"]),
            title: get_str(&v, &["title"]),
            updated_at: get_str(&v, &["updatedAt", "updated_at"]),
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListSessionsResult {
    pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedResource {
    pub uri: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
    Resource {
        resource: EmbeddedResource,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptResult {
    pub stop_reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetConfigOptionParams {
    pub session_id: String,
    pub config_id: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SetConfigOptionResult {
    pub config_options: Vec<ConfigOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModeParams {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    pub session_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct ToolCallPayload {
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub content: Option<Value>,
    pub locations: Vec<Value>,
}

impl<'de> Deserialize<'de> for ToolCallPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Ok(Self {
            tool_call_id: get_str(&v, &["toolCallId", "tool_call_id"]),
            title: get_str(&v, &["title"]),
            kind: get_str(&v, &["kind"]),
            status: get_str(&v, &["status"]),
            raw_input: v.get("rawInput").or_else(|| v.get("raw_input")).cloned(),
            raw_output: v.get("rawOutput").or_else(|| v.get("raw_output")).cloned(),
            content: v.get("content").cloned(),
            locations: v
                .get("locations")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanEntry {
    pub content: String,
    pub status: String,
    pub priority: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SlashCommandInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub enum SessionUpdate {
    AgentMessageChunk { text: String },
    AgentThoughtChunk { text: String },
    ToolCall(ToolCallPayload),
    ToolCallUpdate(ToolCallPayload),
    Plan { entries: Vec<PlanEntry> },
    AvailableCommandsUpdate { commands: Vec<SlashCommandInfo> },
    UsageUpdate { used: u64, size: u64 },
    CurrentModeUpdate { current_mode_id: String },
    ConfigOptionUpdate { config_options: Vec<ConfigOption> },
    SessionInfoUpdate { title: Option<String> },
    Unknown(Value),
}

impl<'de> Deserialize<'de> for SessionUpdate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        let kind = v
            .get("sessionUpdate")
            .or_else(|| v.get("session_update"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "agent_message_chunk" => {
                let text = v
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                Ok(Self::AgentMessageChunk { text })
            }
            "agent_thought_chunk" => {
                let text = v
                    .get("content")
                    .and_then(|c| c.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                Ok(Self::AgentThoughtChunk { text })
            }
            "tool_call" => {
                let payload = serde_json::from_value::<ToolCallPayload>(v).unwrap_or_default();
                Ok(Self::ToolCall(payload))
            }
            "tool_call_update" => {
                let payload = serde_json::from_value::<ToolCallPayload>(v).unwrap_or_default();
                Ok(Self::ToolCallUpdate(payload))
            }
            "plan" => {
                let entries = v
                    .get("entries")
                    .cloned()
                    .and_then(|e| serde_json::from_value::<Vec<PlanEntry>>(e).ok())
                    .unwrap_or_default();
                Ok(Self::Plan { entries })
            }
            "available_commands_update" => {
                let commands = v
                    .get("availableCommands")
                    .or_else(|| v.get("available_commands"))
                    .cloned()
                    .and_then(|c| serde_json::from_value::<Vec<SlashCommandInfo>>(c).ok())
                    .unwrap_or_default();
                Ok(Self::AvailableCommandsUpdate { commands })
            }
            "usage_update" => {
                let used = v.get("used").and_then(Value::as_u64).unwrap_or(0);
                let size = v.get("size").and_then(Value::as_u64).unwrap_or(0);
                Ok(Self::UsageUpdate { used, size })
            }
            "current_mode_update" => {
                let current_mode_id = get_str(&v, &["currentModeId", "current_mode_id"]);
                Ok(Self::CurrentModeUpdate { current_mode_id })
            }
            "config_option_update" => {
                let config_options = v
                    .get("configOptions")
                    .or_else(|| v.get("config_options"))
                    .cloned()
                    .and_then(|c| serde_json::from_value::<Vec<ConfigOption>>(c).ok())
                    .unwrap_or_default();
                Ok(Self::ConfigOptionUpdate { config_options })
            }
            "session_info_update" => {
                let title = v
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                Ok(Self::SessionInfoUpdate { title })
            }
            _ => Ok(Self::Unknown(v)),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SessionUpdateNotification {
    pub session_id: String,
    pub update: Option<SessionUpdate>,
}

impl<'de> Deserialize<'de> for SessionUpdateNotification {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        let session_id = get_str(&v, &["sessionId", "session_id"]);
        let update = v
            .get("update")
            .cloned()
            .and_then(|u| serde_json::from_value(u).ok());
        Ok(Self { session_id, update })
    }
}

#[derive(Debug, Clone, Default)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

impl<'de> Deserialize<'de> for PermissionOption {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        Ok(Self {
            option_id: get_str(&v, &["optionId", "option_id"]),
            name: get_str(&v, &["name"]),
            kind: get_str(&v, &["kind"]),
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct RequestPermissionParams {
    pub session_id: String,
    pub tool_call: ToolCallPayload,
    pub options: Vec<PermissionOption>,
}

impl<'de> Deserialize<'de> for RequestPermissionParams {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let v = Value::deserialize(deserializer)?;
        let session_id = get_str(&v, &["sessionId", "session_id"]);
        let tool_call = v
            .get("toolCall")
            .or_else(|| v.get("tool_call"))
            .cloned()
            .and_then(|t| serde_json::from_value(t).ok())
            .unwrap_or_default();
        let options = v
            .get("options")
            .cloned()
            .and_then(|o| serde_json::from_value(o).ok())
            .unwrap_or_default();
        Ok(Self {
            session_id,
            tool_call,
            options,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PermissionOutcome {
    Selected {
        #[serde(rename = "optionId")]
        option_id: String,
    },
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestPermissionResponse {
    pub outcome: PermissionOutcome,
}

fn get_str(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            return s.to_owned();
        }
    }
    String::new()
}

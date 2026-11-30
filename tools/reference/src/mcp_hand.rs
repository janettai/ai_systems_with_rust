//! Appendix B: a Model Context Protocol server by hand, and MCP tools inside tern's loop.
use crate::claude::{ToolDefinition, ToolSpec};
use crate::tools::{Tool, ToolError};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

const VERSIONS: [&str; 2] = ["2026-07-28", "2025-11-25"];

fn tools() -> Value {
    json!([{
        "name": "count_lines",
        "description": "Count the lines in a text file in the current directory.",
        "inputSchema": {"type": "object", "properties": {"path": {"type": "string"}},
                        "required": ["path"], "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    }])
}

fn count_lines(root: &Path, path: &str) -> Value {
    let p = root.join(path);
    let inside = p.canonicalize().is_ok_and(|p| p.starts_with(root) && p.is_file());
    match std::fs::read_to_string(&p) {
        Ok(text) if inside => json!({"content": [{"type": "text", "text": format!("{path}: {} lines", text.lines().count())}], "isError": false}),
        _ => json!({"content": [{"type": "text", "text": format!("No such file: {path}")}], "isError": true}),
    }
}

enum Failure {
    NotFound,
    BadParams(String),
}

fn handle(root: &Path, method: &str, params: &Value) -> Result<Value, Failure> {
    match method {
        "initialize" => {
            // The legacy handshake: agree on a version, once per session. Only versions that
            // still have a handshake can be named here, so 2026-07-28 is answered with 2025-11-25.
            let wanted = params["protocolVersion"].as_str().unwrap_or("");
            let version = if wanted == VERSIONS[1] { wanted } else { VERSIONS[1] };
            Ok(json!({"protocolVersion": version, "capabilities": {"tools": {}},
                      "serverInfo": {"name": "hand", "version": "0.1"}}))
        }
        "server/discover" => Ok(json!({
            "resultType": "complete", "supportedVersions": VERSIONS, "capabilities": {"tools": {}},
            "instructions": "Counts lines in files.",
            "ttlMs": 300_000, "cacheScope": "public", // the answer is the same for every client
            "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "hand", "version": "0.1"}}
        })),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" if params["name"] == "count_lines" => match params["arguments"]["path"].as_str() {
            Some(path) => Ok(count_lines(root, path)),
            None => Err(Failure::BadParams("count_lines needs a string `path`".into())),
        },
        _ => Err(Failure::NotFound),
    }
}

/// Under 2026-07-28, results say whether they're complete, and lists say how long to cache them.
fn finish(method: &str, params: &Value, mut result: Value) -> Value {
    let version = &params["_meta"]["io.modelcontextprotocol/protocolVersion"];
    if version == "2026-07-28" && method != "server/discover" {
        result["resultType"] = json!("complete");
        if method.ends_with("/list") {
            result["ttlMs"] = json!(60_000); // the tool list rarely changes
            result["cacheScope"] = json!("public");
        }
    }
    result
}

/// One JSON-RPC message per line in, one per line out. `wire` records both, for inspection.
pub async fn serve<R, W>(reader: R, mut writer: W, root: PathBuf, wire: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>) -> std::io::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let record = |line: String| if let Some(w) = &wire { w.lock().expect("wire lock").push(line) };
    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        record(format!("C->S {line}"));
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue; // a real server answers -32700 (parse error); this sketch skips it
        };
        let Some(id) = msg.get("id").cloned() else {
            continue; // a notification: no reply
        };
        let (method, params) = (msg["method"].as_str().unwrap_or(""), &msg["params"]);
        let reply = match handle(&root, method, params) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": finish(method, params, result)}),
            Err(Failure::NotFound) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}}),
            Err(Failure::BadParams(m)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32602, "message": format!("Invalid params: {m}")}}),
        };
        let out = reply.to_string();
        record(format!("S->C {out}"));
        writer.write_all(out.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
    }
    Ok(())
}

/// An MCP server's tool, as one of tern's tools: same policy, dispatch and audit as any other.
pub struct McpTool {
    name: &'static str,
    definition: ToolDefinition,
    read_only: bool,
    peer: rmcp::Peer<rmcp::RoleClient>,
}

impl McpTool {
    /// All of a connected server's tools, with a prefix so names can't collide with tern's own.
    pub async fn from_server(peer: &rmcp::Peer<rmcp::RoleClient>, prefix: &str) -> anyhow::Result<Vec<McpTool>> {
        let mut out = Vec::new();
        for t in peer.list_all_tools().await? {
            let name = format!("{prefix}__{}", t.name);
            out.push(McpTool {
                // tern's Tool trait names tools with &'static str, chosen for tools known at compile
                // time. These arrive once, at startup, so leaking their names is bounded.
                name: Box::leak(name.clone().into_boxed_str()),
                definition: ToolDefinition {
                    name,
                    // Untrusted text from the server (appendix B's security section): review it.
                    description: t.description.as_deref().unwrap_or("").to_string(),
                    input_schema: Value::Object((*t.input_schema).clone()),
                    strict: false, // a third-party schema may not meet strict mode's rules
                },
                // The server's claim. Policy (chapter 15) decides what it's worth.
                read_only: t.annotations.as_ref().and_then(|a| a.read_only_hint).unwrap_or(false),
                peer: peer.clone(),
            });
        }
        Ok(out)
    }

    fn remote_name(&self) -> &str {
        self.name.split_once("__").map_or(self.name, |(_, n)| n)
    }
}

impl Tool for McpTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::Custom(self.definition.clone())
    }
    fn name(&self) -> &'static str {
        self.name
    }
    fn read_only(&self) -> bool {
        self.read_only
    }
    fn call<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let args = input.as_object().cloned().ok_or_else(|| ToolError::InvalidArgs("arguments must be an object".into()))?;
            let params = rmcp::model::CallToolRequestParams::new(self.remote_name().to_string()).with_arguments(args);
            let result = self.peer.call_tool(params).await.map_err(|e| ToolError::Failed(format!("MCP server: {e}")))?;
            let text: Vec<String> = result.content.iter().filter_map(|c| c.as_text().map(|t| t.text.clone())).collect();
            if result.is_error == Some(true) {
                return Err(ToolError::Failed(text.join("\n")));
            }
            Ok(text.join("\n"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::ServiceExt;
    use std::sync::{Arc, Mutex};

    async fn connect(wire: Arc<Mutex<Vec<String>>>, mode: rmcp::service::ClientLifecycleMode) -> anyhow::Result<rmcp::service::RunningService<rmcp::RoleClient, ()>> {
        use rmcp::service::ClientServiceExt;
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let root = std::env::current_dir()?.join("src").canonicalize()?;
        tokio::spawn(serve(tokio::io::BufReader::new(sr), sw, root, Some(wire)));
        Ok(().serve_with_lifecycle(client_io, mode).await?)
    }

    #[tokio::test]
    async fn hand_server_with_official_client() -> anyhow::Result<()> {
        use rmcp::service::ClientLifecycleMode;
        let discover = Arc::new(Mutex::new(Vec::new()));
        let c = connect(discover.clone(), ClientLifecycleMode::Discover { preferred_versions: vec![rmcp::model::ProtocolVersion::LATEST] }).await?;
        let r = c.call_tool(rmcp::model::CallToolRequestParams::new("count_lines").with_arguments(json!({"path": "mcp_hand.rs"}).as_object().unwrap().clone())).await?;
        println!("discover mode: {:?}", r.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone()));
        c.cancel().await?;
        for line in discover.lock().unwrap().iter().take(3) { println!("{line}"); }
        let wire = Arc::new(Mutex::new(Vec::new()));
        let client = connect(wire.clone(), ClientLifecycleMode::Initialize).await?;
        println!("server info: {:?}", client.peer().peer_info().map(|i| (i.server_info.as_ref().map(|s| s.name.clone()), i.protocol_version.clone())));
        let tools = client.list_all_tools().await?;
        println!("tools: {:?}", tools.iter().map(|t| (t.name.to_string(), t.annotations.as_ref().and_then(|a| a.read_only_hint))).collect::<Vec<_>>());
        for path in ["mcp_hand.rs", "../../../../etc/passwd"] {
            let r = client.call_tool(rmcp::model::CallToolRequestParams::new("count_lines").with_arguments(json!({"path": path}).as_object().unwrap().clone())).await?;
            println!("call {path}: {:?} isError: {:?}", r.content.first().and_then(|c| c.as_text()).map(|t| t.text.clone()), r.is_error);
        }
        let mcp_tools = McpTool::from_server(client.peer(), "hand").await?;
        let t = &mcp_tools[0];
        println!("as a tern tool: {} read_only={} -> {:?} / {:?}", t.name(), t.read_only(), t.call(&json!({"path": "mcp_hand.rs"})).await, t.call(&json!({"path": "nope.rs"})).await);
        client.cancel().await?;
        for line in wire.lock().unwrap().iter().take(4) {
            println!("{}", line);
        }
        Ok(())
    }
}

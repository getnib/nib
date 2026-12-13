// MCP client (stdio + HTTP JSON-RPC 2.0) loaded from Agents Standard settings.
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransport,
}

#[derive(Clone, Debug, PartialEq)]
pub struct McpToolSpec {
    pub exposed_name: String,
    pub server: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
}

pub fn expand_env_vars(raw: &str, get_env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let expr = &after[..end];
            if let Some((var, default)) = expr.split_once(":-") {
                match get_env(var.trim()).filter(|v| !v.is_empty()) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&expand_env_vars(default, get_env)),
                }
            } else if let Some(v) = get_env(expr.trim()) {
                out.push_str(&v);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub fn load_mcp_servers(
    root: &Path,
    home: Option<&Path>,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, McpServerConfig> {
    let mut files = Vec::new();
    if let Some(h) = home {
        files.push(h.join(".agents").join("mcp-settings.json"));
    }
    files.push(root.join(".agents").join("mcp-settings.json"));
    files.push(root.join(".mcp.json"));

    let mut out = BTreeMap::new();
    for path in files {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let doc = match serde_json::from_str::<Value>(&raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("nib: ignoring {}: {e}", path.display());
                continue;
            }
        };
        let Some(servers) = doc.get("mcpServers").and_then(Value::as_object) else {
            continue;
        };
        for (name, spec) in servers {
            if spec.get("disabled").and_then(Value::as_bool) == Some(true) {
                out.remove(name);
                continue;
            }
            let kind = spec
                .get("type")
                .or_else(|| spec.get("transport"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let cmd = spec
                .get("command")
                .and_then(Value::as_str)
                .map(|s| expand_env_vars(s, get_env))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let url = spec
                .get("url")
                .and_then(Value::as_str)
                .map(|s| expand_env_vars(s, get_env))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();

            if (!cmd.is_empty() && kind != "http" && kind != "streamable-http" && kind != "sse") || kind == "stdio" {
                if cmd.is_empty() {
                    continue;
                }
                let args = spec
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(|s| expand_env_vars(s, get_env))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut env_map = BTreeMap::new();
                if let Some(obj) = spec.get("env").and_then(Value::as_object) {
                    for (k, v) in obj {
                        if let Some(sv) = v.as_str() {
                            env_map.insert(k.clone(), expand_env_vars(sv, get_env));
                        }
                    }
                }
                out.insert(
                    name.clone(),
                    McpServerConfig {
                        name: name.clone(),
                        transport: McpTransport::Stdio {
                            command: cmd,
                            args,
                            env: env_map,
                        },
                    },
                );
            } else if !url.is_empty() {
                let mut headers = BTreeMap::new();
                if let Some(obj) = spec.get("headers").and_then(Value::as_object) {
                    for (k, v) in obj {
                        if let Some(sv) = v.as_str() {
                            headers.insert(k.clone(), expand_env_vars(sv, get_env));
                        }
                    }
                }
                out.insert(
                    name.clone(),
                    McpServerConfig {
                        name: name.clone(),
                        transport: McpTransport::Http { url, headers },
                    },
                );
            }
        }
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    if clean.is_empty() { "tool".into() } else { clean }
}

fn unique_exposed_name(server: &str, tool: &str, existing: &[McpToolSpec]) -> String {
    let mut base = format!("mcp__{}__{}", sanitize_ident(server), sanitize_ident(tool));
    if base.len() > 64 {
        base.truncate(64);
    }
    if !existing.iter().any(|t| t.exposed_name == base) {
        return base;
    }
    for idx in 2..1000 {
        let suffix = format!("_{idx}");
        let keep = 64usize.saturating_sub(suffix.len());
        let mut cand = base.clone();
        cand.truncate(keep);
        cand.push_str(&suffix);
        if !existing.iter().any(|t| t.exposed_name == cand) {
            return cand;
        }
    }
    base
}

fn format_rpc_error(err: &Value) -> String {
    let code = err.get("code").and_then(Value::as_i64);
    let msg = err.get("message").and_then(Value::as_str).unwrap_or("unknown MCP error");
    match code {
        Some(c) => format!("MCP error {c}: {msg}"),
        None => format!("MCP error: {msg}"),
    }
}

fn extract_rpc_result(msg: Value) -> Result<Value, String> {
    if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
        return Err(format_rpc_error(err));
    }
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

struct StdioClient {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: mpsc::Receiver<Value>,
    next_id: u64,
}

impl StdioClient {
    fn spawn(
        command: &str,
        args: &[String],
        extra_env: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(extra_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        cmd.creation_flags(0x0000_0200);

        let mut child = cmd.spawn().map_err(|e| format!("cannot start {command}: {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| "missing child stdin".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "missing child stdout".to_string())?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(raw) = line else { break };
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if tx.send(val).is_err() {
                        break;
                    }
                }
            }
        });

        let mut client = Self {
            child,
            stdin: Some(stdin),
            rx,
            next_id: 1,
        };
        client.initialize(timeout)?;
        Ok(client)
    }

    fn send_line(&mut self, msg: &Value) -> Result<(), String> {
        let Some(ref mut stdin) = self.stdin else {
            return Err("stdio pipe closed".into());
        };
        let line = msg.to_string();
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("stdio write failed: {e}"))
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_line(&payload)?;
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(format!("timed out waiting for MCP {method}"));
            }
            match self.rx.recv_timeout(deadline - now) {
                Ok(msg) => {
                    if msg.get("id").and_then(Value::as_u64) == Some(id) {
                        return extract_rpc_result(msg);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(format!("timed out waiting for MCP {method}"));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(format!("MCP server closed stdout during {method}"));
                }
            }
        }
    }

    fn initialize(&mut self, timeout: Duration) -> Result<(), String> {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "nib", "version": env!("CARGO_PKG_VERSION")}
            }),
            timeout,
        )?;
        self.send_line(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(())
    }

    fn list_tools(&mut self, timeout: Duration) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match cursor {
                Some(ref c) => json!({"cursor": c}),
                None => json!({}),
            };
            let res = self.request("tools/list", params, timeout)?;
            if let Some(arr) = res.get("tools").and_then(Value::as_array) {
                all.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    fn call_tool(&mut self, tool: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
            timeout,
        )
    }
}

impl Drop for StdioClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(25);
        loop {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct HttpClient {
    url: String,
    headers: BTreeMap<String, String>,
    session_id: Option<String>,
    next_id: u64,
}

pub fn parse_mcp_sse_payload(body: &str, expected_id: Option<u64>) -> Result<Value, String> {
    let mut events = Vec::new();
    let mut data_lines = Vec::new();
    for raw in body.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                events.push(data_lines.join("\n"));
                data_lines.clear();
            }
        } else if let Some(d) = line.strip_prefix("data:") {
            data_lines.push(d.trim_start().to_string());
        }
    }
    if !data_lines.is_empty() {
        events.push(data_lines.join("\n"));
    }

    let mut fallback: Option<Value> = None;
    for chunk in events {
        let Ok(v) = serde_json::from_str::<Value>(&chunk) else {
            continue;
        };
        if let Some(id) = expected_id {
            if v.get("id").and_then(Value::as_u64) == Some(id) {
                return Ok(v);
            }
        }
        if v.get("result").is_some() || v.get("error").is_some() {
            fallback = Some(v);
        }
    }
    fallback.ok_or_else(|| "no JSON-RPC response in MCP SSE stream".into())
}

impl HttpClient {
    fn connect(
        url: String,
        headers: BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let mut client = Self {
            url,
            headers,
            session_id: None,
            next_id: 1,
        };
        client.initialize(timeout)?;
        Ok(client)
    }

    fn post_rpc(
        &mut self,
        req_id: Option<u64>,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Option<Value>, String> {
        let mut payload = json!({"jsonrpc": "2.0", "method": method});
        if let Some(id) = req_id {
            payload["id"] = json!(id);
        }
        if let Some(p) = params {
            payload["params"] = p;
        }

        let agent = ureq::AgentBuilder::new().timeout(timeout).build();
        let mut req = agent
            .post(&self.url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json, text/event-stream");
        for (k, v) in &self.headers {
            req = req.set(k, v);
        }
        if let Some(ref sid) = self.session_id {
            req = req.set("Mcp-Session-Id", sid);
        }

        let resp = match req.send_json(&payload) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                let mut err_body = String::new();
                let _ = r.into_reader().take(4096).read_to_string(&mut err_body);
                return Err(format!("HTTP {code} from {}: {}", self.url, err_body.trim()));
            }
            Err(e) => return Err(format!("HTTP error calling {}: {e}", self.url)),
        };
        if let Some(sid) = resp.header("mcp-session-id").map(str::trim).filter(|s| !s.is_empty()) {
            self.session_id = Some(sid.to_string());
        }
        let ct = resp.content_type().to_ascii_lowercase();
        let mut body = String::new();
        resp.into_reader()
            .take(4 * 1024 * 1024)
            .read_to_string(&mut body)
            .map_err(|e| format!("HTTP read failed: {e}"))?;

        if req_id.is_none() {
            return Ok(None);
        }
        let msg = if ct.contains("text/event-stream") {
            parse_mcp_sse_payload(&body, req_id)?
        } else {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                return Err("empty MCP HTTP response".into());
            }
            let parsed: Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("invalid MCP JSON response: {e}"))?;
            if let Some(arr) = parsed.as_array() {
                arr.iter()
                    .find(|item| item.get("id").and_then(Value::as_u64) == req_id)
                    .cloned()
                    .ok_or_else(|| "missing matching id in MCP JSON batch".to_string())?
            } else {
                parsed
            }
        };
        extract_rpc_result(msg).map(Some)
    }

    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        Ok(self.post_rpc(Some(id), method, Some(params), timeout)?.unwrap_or(Value::Null))
    }

    fn initialize(&mut self, timeout: Duration) -> Result<(), String> {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "nib", "version": env!("CARGO_PKG_VERSION")}
            }),
            timeout,
        )?;
        // Stateless servers may not implement notifications/initialized cleanly.
        let _ = self.post_rpc(None, "notifications/initialized", None, timeout);
        Ok(())
    }

    fn list_tools(&mut self, timeout: Duration) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match cursor {
                Some(ref c) => json!({"cursor": c}),
                None => json!({}),
            };
            let res = self.request("tools/list", params, timeout)?;
            if let Some(arr) = res.get("tools").and_then(Value::as_array) {
                all.extend(arr.iter().cloned());
            }
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(all)
    }

    fn call_tool(&mut self, tool: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({"name": tool, "arguments": arguments}),
            timeout,
        )
    }
}

enum McpClient {
    Stdio(StdioClient),
    Http(HttpClient),
}

impl McpClient {
    fn list_tools(&mut self, timeout: Duration) -> Result<Vec<Value>, String> {
        match self {
            McpClient::Stdio(c) => c.list_tools(timeout),
            McpClient::Http(c) => c.list_tools(timeout),
        }
    }

    fn call_tool(&mut self, tool: &str, arguments: Value, timeout: Duration) -> Result<Value, String> {
        match self {
            McpClient::Stdio(c) => c.call_tool(tool, arguments, timeout),
            McpClient::Http(c) => c.call_tool(tool, arguments, timeout),
        }
    }
}

#[derive(Default)]
pub struct McpManager {
    clients: BTreeMap<String, McpClient>,
    tools: Vec<McpToolSpec>,
    tool_index: HashMap<String, usize>,
}

fn format_tool_call_result(res: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(arr) = res.get("content").and_then(Value::as_array) {
        for block in arr {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        parts.push(t.to_string());
                    }
                }
                Some("image") => {
                    let mime = block.get("mimeType").and_then(Value::as_str).unwrap_or("image");
                    parts.push(format!("[image {mime}]"));
                }
                _ => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        parts.push(t.to_string());
                    } else {
                        parts.push(block.to_string());
                    }
                }
            }
        }
    }
    let body = if !parts.is_empty() {
        parts.join("\n")
    } else if !res.is_null() {
        res.to_string()
    } else {
        "(ok, no output)".to_string()
    };
    if res.get("isError").and_then(Value::as_bool) == Some(true) && !body.starts_with("error:") {
        format!("error: {body}")
    } else {
        body
    }
}

impl McpManager {
    pub fn from_env(root: &Path, home: Option<&Path>, timeout: Duration) -> Self {
        let servers = load_mcp_servers(root, home, &|k| env::var(k).ok());
        Self::connect_all(servers, timeout)
    }

    pub fn connect_all(servers: BTreeMap<String, McpServerConfig>, timeout: Duration) -> Self {
        let mut mgr = Self::default();
        for (name, cfg) in servers {
            let mut client = match cfg.transport {
                McpTransport::Stdio { command, args, env } => {
                    match StdioClient::spawn(&command, &args, &env, timeout) {
                        Ok(c) => McpClient::Stdio(c),
                        Err(e) => {
                            eprintln!("nib: mcp server {name}: {e}");
                            continue;
                        }
                    }
                }
                McpTransport::Http { url, headers } => {
                    match HttpClient::connect(url, headers, timeout) {
                        Ok(c) => McpClient::Http(c),
                        Err(e) => {
                            eprintln!("nib: mcp server {name}: {e}");
                            continue;
                        }
                    }
                }
            };
            let raw_tools = match client.list_tools(timeout) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("nib: mcp server {name} tools/list failed: {e}");
                    continue;
                }
            };
            for t in raw_tools {
                let Some(tool_name) = t.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let exposed_name = unique_exposed_name(&name, tool_name, &mgr.tools);
                let description = t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut schema = t
                    .get("inputSchema")
                    .filter(|v| v.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                if schema.get("type").is_none() {
                    schema["type"] = json!("object");
                }
                let idx = mgr.tools.len();
                mgr.tool_index.insert(exposed_name.clone(), idx);
                mgr.tools.push(McpToolSpec {
                    exposed_name,
                    server: name.clone(),
                    tool_name: tool_name.to_string(),
                    description,
                    input_schema: schema,
                });
            }
            mgr.clients.insert(name, client);
        }
        mgr
    }

    pub fn tools(&self) -> &[McpToolSpec] {
        &self.tools
    }

    pub fn has_tool(&self, exposed_name: &str) -> bool {
        self.tool_index.contains_key(exposed_name)
    }

    pub fn openai_tools(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.exposed_name,
                        "description": if t.description.is_empty() {
                            format!("MCP tool {} from server {}", t.tool_name, t.server)
                        } else {
                            t.description.clone()
                        },
                        "parameters": t.input_schema
                    }
                })
            })
            .collect()
    }

    pub fn call_tool(&mut self, exposed_name: &str, args: &Value, timeout: Duration) -> Result<String, String> {
        let Some(&idx) = self.tool_index.get(exposed_name) else {
            return Err(format!("unknown MCP tool {exposed_name}"));
        };
        let spec = &self.tools[idx];
        let Some(client) = self.clients.get_mut(&spec.server) else {
            return Err(format!("MCP server {} not connected", spec.server));
        };
        let call_args = if args.is_object() { args.clone() } else { json!({}) };
        let res = client.call_tool(&spec.tool_name, call_args, timeout)?;
        Ok(format_tool_call_result(&res))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mcp_config_merge_and_env_expansion() {
        let base = env::temp_dir().join(format!(
            "nib-mcp-cfg-test-{}-{}",
            std::process::id(),
            super::super::now_ms()
        ));
        let home = base.join("home");
        let root = base.join("project");
        fs::create_dir_all(home.join(".agents")).unwrap();
        fs::create_dir_all(root.join(".agents")).unwrap();

        fs::write(
            home.join(".agents/mcp-settings.json"),
            r#"{
                "mcpServers": {
                    "global_stdio": {
                        "command": "python3",
                        "args": ["-m", "${PY_MOD:-demo}"],
                        "env": {"TOKEN": "${SECRET_TOK}"}
                    },
                    "override_me": {"type": "http", "url": "http://127.0.0.1:1/old"},
                    "drop_me": {"command": "echo", "args": ["nope"]}
                }
            }"#,
        )
        .unwrap();

        fs::write(
            root.join(".agents/mcp-settings.json"),
            r#"{
                "mcpServers": {
                    "override_me": {
                        "type": "http",
                        "url": "https://api.example.com/${STAGE}",
                        "headers": {"Authorization": "Bearer ${API_TOK}"}
                    },
                    "drop_me": {"disabled": true}
                }
            }"#,
        )
        .unwrap();

        fs::write(
            root.join(".mcp.json"),
            r#"{
                "mcpServers": {
                    "local_tools": {"command": "node", "args": ["server.js", "${EXTRA:-fallback}"]}
                }
            }"#,
        )
        .unwrap();

        let servers = load_mcp_servers(&root, Some(&home), &|k| match k {
            "SECRET_TOK" => Some("s3cr3t".into()),
            "STAGE" => Some("v2".into()),
            "API_TOK" => Some("tok123".into()),
            _ => None,
        });

        assert!(!servers.contains_key("drop_me"));
        assert_eq!(
            servers.get("global_stdio"),
            Some(&McpServerConfig {
                name: "global_stdio".into(),
                transport: McpTransport::Stdio {
                    command: "python3".into(),
                    args: vec!["-m".into(), "demo".into()],
                    env: BTreeMap::from([("TOKEN".into(), "s3cr3t".into())]),
                }
            })
        );
        assert_eq!(
            servers.get("override_me"),
            Some(&McpServerConfig {
                name: "override_me".into(),
                transport: McpTransport::Http {
                    url: "https://api.example.com/v2".into(),
                    headers: BTreeMap::from([("Authorization".into(), "Bearer tok123".into())]),
                }
            })
        );
        assert_eq!(
            servers.get("local_tools"),
            Some(&McpServerConfig {
                name: "local_tools".into(),
                transport: McpTransport::Stdio {
                    command: "node".into(),
                    args: vec!["server.js".into(), "fallback".into()],
                    env: BTreeMap::new(),
                }
            })
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_mcp_sse_and_unique_tool_names() {
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"ok_sse\"}]}}\n\n"
        );
        let msg = parse_mcp_sse_payload(sse, Some(7)).unwrap();
        assert_eq!(extract_rpc_result(msg).unwrap()["content"][0]["text"], "ok_sse");

        let existing = vec![McpToolSpec {
            exposed_name: "mcp__srv__ping".into(),
            server: "srv".into(),
            tool_name: "ping".into(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
        }];
        assert_eq!(unique_exposed_name("srv", "ping", &existing), "mcp__srv__ping_2");
        assert!(unique_exposed_name(&"a".repeat(50), &"b".repeat(50), &[]).len() <= 64);
    }
}

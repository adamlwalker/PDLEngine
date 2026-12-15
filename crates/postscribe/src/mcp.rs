//! MCP client. The host names servers. Document content cannot open a session.

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::{io, limit, security, unsupported, usage, Result};

pub const PROTOCOL_VERSION: &str = "2025-06-18";

#[derive(Debug, Clone)]
pub struct Profile {
    pub name: String,
    pub transport: Transport,
    /// Empty denies every `tools/call`. `["*"]` allows every tool.
    pub tools: Vec<String>,
    pub allow_resources: bool,
    pub allow_prompts: bool,
    pub token: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Transport {
    Stdio { command: Vec<String>, env: Vec<(String, String)> },
    Http { url: String, headers: Vec<(String, String)> },
}

impl Transport {
    pub fn kind(&self) -> &'static str {
        match self {
            Transport::Stdio { .. } => "stdio",
            Transport::Http { .. } => "http",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Catalog {
    profiles: Vec<Profile>,
    connections: u32,
}

impl Catalog {
    pub fn from_config(text: &str) -> Result<Self> {
        Ok(Self { profiles: parse_config(text)?, connections: 0 })
    }

    pub fn connections(&self) -> u32 {
        self.connections
    }

    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    pub fn list_servers(&self) -> Vec<(String, String)> {
        self.profiles
            .iter()
            .map(|profile| (profile.name.clone(), profile.transport.kind().to_string()))
            .collect()
    }

    pub fn list_tools(&mut self, name: &str, timeout: Duration) -> Result<Vec<String>> {
        let profile = self.profile(name)?.clone();
        let mut session = self.connect(&profile, timeout)?;
        session.tools()
    }

    pub fn call_tool(
        &mut self,
        name: &str,
        tool: &str,
        arguments: Json,
        timeout: Duration,
        max_bytes: u64,
    ) -> Result<Json> {
        let profile = self.profile(name)?.clone();
        if !tool_allowed(&profile, tool) {
            return Err(security("E-mcp-tool", format!("tool `{tool}` is not allowed")));
        }
        let mut session = self.connect(&profile, timeout)?;
        let value = session.call(tool, arguments)?;
        check_size(&value, max_bytes)?;
        Ok(value)
    }

    fn profile(&self, name: &str) -> Result<&Profile> {
        self.profiles
            .iter()
            .find(|profile| profile.name == name)
            .ok_or_else(|| usage("E-mcp-server", format!("unknown MCP server `{name}`")))
    }

    fn connect(&mut self, profile: &Profile, timeout: Duration) -> Result<Session> {
        match &profile.transport {
            Transport::Http { .. } => Err(unsupported(
                "E-mcp-http",
                "streamable HTTP MCP is not connected in this build",
            )),
            Transport::Stdio { command, env } => {
                if command.is_empty() || command[0].is_empty() {
                    return Err(usage("E-mcp-command", "stdio MCP command is empty"));
                }
                self.connections += 1;
                Session::spawn(command, env, timeout, profile)
            }
        }
    }
}

pub fn parse_config(text: &str) -> Result<Vec<Profile>> {
    let mut profiles = Vec::new();
    let mut current: Option<Draft> = None;
    for (lineno, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix("[server ").and_then(|rest| rest.strip_suffix(']')) {
            if let Some(draft) = current.take() {
                profiles.push(draft.finish()?);
            }
            current = Some(Draft::new(name.trim().to_string()));
            continue;
        }
        let draft = current.as_mut().ok_or_else(|| {
            usage("E-mcp-config", format!("line {}: expected [server name]", lineno + 1))
        })?;
        let (key, value) = line.split_once('=').ok_or_else(|| {
            usage("E-mcp-config", format!("line {}: expected key = value", lineno + 1))
        })?;
        draft.set(key.trim(), unquote(value.trim()))?;
    }
    if let Some(draft) = current {
        profiles.push(draft.finish()?);
    }
    Ok(profiles)
}

struct Draft {
    name: String,
    transport: String,
    command: Vec<String>,
    env: Vec<(String, String)>,
    tools: Vec<String>,
    allow_resources: bool,
    allow_prompts: bool,
    token: Option<String>,
    url: String,
    headers: Vec<(String, String)>,
}

impl Draft {
    fn new(name: String) -> Self {
        Self {
            name,
            transport: "stdio".into(),
            command: Vec::new(),
            env: Vec::new(),
            tools: Vec::new(),
            allow_resources: false,
            allow_prompts: false,
            token: None,
            url: String::new(),
            headers: Vec::new(),
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        match key {
            "transport" => self.transport = value.to_string(),
            "command" | "arg" => self.command.push(value.to_string()),
            "tool" => self.tools.push(value.to_string()),
            "env" => {
                let (name, val) = value.split_once('=').ok_or_else(|| {
                    usage("E-mcp-config", "env entries look like NAME=VALUE")
                })?;
                self.env.push((name.to_string(), val.to_string()));
            }
            "allow-resources" => self.allow_resources = value == "true",
            "allow-prompts" => self.allow_prompts = value == "true",
            "token" => self.token = Some(value.to_string()),
            "url" => self.url = value.to_string(),
            "header" => {
                let (name, val) = value.split_once('=').ok_or_else(|| {
                    usage("E-mcp-config", "header entries look like Name=value")
                })?;
                self.headers.push((name.to_string(), val.to_string()));
            }
            other => return Err(usage("E-mcp-config", format!("unknown MCP key `{other}`"))),
        }
        Ok(())
    }

    fn finish(self) -> Result<Profile> {
        let transport = match self.transport.as_str() {
            "stdio" => Transport::Stdio { command: self.command, env: self.env },
            "http" => Transport::Http { url: self.url, headers: self.headers },
            other => return Err(usage("E-mcp-config", format!("unknown transport `{other}`"))),
        };
        Ok(Profile {
            name: self.name,
            transport,
            tools: self.tools,
            allow_resources: self.allow_resources,
            allow_prompts: self.allow_prompts,
            token: self.token,
        })
    }
}

fn tool_allowed(profile: &Profile, tool: &str) -> bool {
    profile.tools.iter().any(|name| name == "*" || name == tool)
}

fn check_size(value: &Json, max_bytes: u64) -> Result<()> {
    let bytes = value.stringify().len() as u64;
    if bytes > max_bytes {
        Err(limit("E-mcp-size", "MCP result exceeds mcp-max-bytes"))
    } else {
        Ok(())
    }
}

struct Session {
    child: Child,
    timeout: Duration,
    token: Option<String>,
    next_id: i64,
}

impl Session {
    fn spawn(command: &[String], env: &[(String, String)], timeout: Duration, profile: &Profile) -> Result<Self> {
        let mut cmd = Command::new(&command[0]);
        cmd.args(&command[1..])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in env {
            cmd.env(key, value);
        }
        if env.iter().all(|(key, _)| key != "PATH") {
            if let Some(path) = std::env::var_os("PATH") {
                cmd.env("PATH", path);
            }
        }
        let child = cmd.spawn().map_err(|err| io("E-mcp-spawn", err.to_string()))?;
        let mut session = Self {
            child,
            timeout,
            token: profile.token.clone(),
            next_id: 1,
        };
        let init = Json::object([
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::Int(session.alloc_id())),
            ("method", Json::string("initialize")),
            ("params", Json::object([
                ("protocolVersion", Json::string(PROTOCOL_VERSION)),
                ("capabilities", Json::object([])),
                ("clientInfo", Json::object([
                    ("name", Json::string("postscribe")),
                    ("version", Json::string(crate::VERSION)),
                ])),
            ])),
        ]);
        let response = session.roundtrip(&init)?;
        let version = response
            .path(&["result", "protocolVersion"])
            .and_then(Json::as_str)
            .unwrap_or("");
        if version != PROTOCOL_VERSION {
            return Err(unsupported(
                "E-mcp-version",
                format!("MCP server speaks `{version}`, postscribe speaks `{PROTOCOL_VERSION}`"),
            ));
        }
        session.notify(&Json::object([
            ("jsonrpc", Json::string("2.0")),
            ("method", Json::string("notifications/initialized")),
        ]))?;
        Ok(session)
    }

    fn tools(&mut self) -> Result<Vec<String>> {
        let request = Json::object([
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::Int(self.alloc_id())),
            ("method", Json::string("tools/list")),
        ]);
        let response = self.roundtrip(&request)?;
        let mut names = Vec::new();
        if let Some(Json::Array(tools)) = response.path(&["result", "tools"]) {
            for tool in tools {
                if let Some(name) = tool.get("name").and_then(Json::as_str) {
                    names.push(name.to_string());
                }
            }
        }
        Ok(names)
    }

    fn call(&mut self, tool: &str, arguments: Json) -> Result<Json> {
        let request = Json::object([
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::Int(self.alloc_id())),
            ("method", Json::string("tools/call")),
            ("params", Json::object([
                ("name", Json::string(tool)),
                ("arguments", arguments),
            ])),
        ]);
        self.roundtrip(&request)
    }

    fn alloc_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn notify(&mut self, value: &Json) -> Result<()> {
        self.send(value)
    }

    fn roundtrip(&mut self, value: &Json) -> Result<Json> {
        let id = value.get("id").cloned();
        self.send(value)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let frame = self.recv(deadline)?;
            let text = String::from_utf8_lossy(&frame);
            let parsed = Json::parse(&text).map_err(|err| io("E-mcp-json", err))?;
            if parsed.get("id").is_none() {
                continue;
            }
            if id.is_some() && parsed.get("id") != id.as_ref() {
                continue;
            }
            if let Some(err) = parsed.get("error") {
                return Err(io("E-mcp-rpc", redact(&err.stringify(), self.token.as_deref())));
            }
            return Ok(parsed);
        }
    }

    fn send(&mut self, value: &Json) -> Result<()> {
        let body = value.stringify().into_bytes();
        let mut header = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        header.extend_from_slice(&body);
        let stdin = self.child.stdin.as_mut().ok_or_else(|| io("E-mcp-spawn", "stdin closed"))?;
        stdin.write_all(&header).map_err(|err| io("E-mcp-io", err.to_string()))?;
        stdin.flush().map_err(|err| io("E-mcp-io", err.to_string()))?;
        Ok(())
    }

    fn recv(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        let stdout = self.child.stdout.as_mut().ok_or_else(|| io("E-mcp-spawn", "stdout closed"))?;
        read_frame(stdout, deadline)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn read_frame(reader: &mut impl Read, deadline: Instant) -> Result<Vec<u8>> {
    let mut header = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if Instant::now() > deadline {
            return Err(io("E-mcp-timeout", "MCP server timed out"));
        }
        let n = reader.read(&mut byte).map_err(|err| io("E-mcp-io", err.to_string()))?;
        if n == 0 {
            return Err(io("E-mcp-io", "MCP server closed the stream"));
        }
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") || header.ends_with(b"\n\n") {
            break;
        }
        if header.len() > 64 * 1024 {
            return Err(limit("E-mcp-size", "MCP header is too large"));
        }
    }
    let text = String::from_utf8_lossy(&header);
    let mut length = None;
    for line in text.lines() {
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length.ok_or_else(|| io("E-mcp-frame", "MCP frame has no Content-Length"))?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).map_err(|err| io("E-mcp-io", err.to_string()))?;
    Ok(body)
}

/// A JSON value used by the MCP client. Numbers that do not fit in `i64` are not represented.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    /// JSON null.
    Null,
    /// A JSON bool.
    Bool(bool),
    /// A JSON number that fits in `i64`.
    Int(i64),
    /// A JSON string.
    String(String),
    /// A JSON array.
    Array(Vec<Json>),
    /// A JSON object. Keys stay in insertion order.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// A JSON string.
    pub fn string(text: impl Into<String>) -> Self {
        Json::String(text.into())
    }

    /// A JSON object from `fields`, in that order.
    pub fn object<const N: usize>(fields: [(&str, Json); N]) -> Self {
        Json::Object(fields.into_iter().map(|(key, value)| (key.to_string(), value)).collect())
    }

    /// The value of `key` when this is an object that contains it.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    /// Walks `keys` through nested objects.
    pub fn path(&self, keys: &[&str]) -> Option<&Json> {
        let mut current = self;
        for key in keys {
            current = current.get(key)?;
        }
        Some(current)
    }

    /// The string slice when this value is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::String(text) => Some(text),
            _ => None,
        }
    }

    /// The bool when this value is a bool.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Encodes this value as JSON text.
    pub fn stringify(&self) -> String {
        let mut out = String::new();
        write_json(&mut out, self);
        out
    }

    /// Parses one JSON value.
    ///
    /// The error string is not a stable code. Trailing text after the value is an error.
    pub fn parse(text: &str) -> std::result::Result<Json, String> {
        let mut parser = JsonParser { text, i: 0 };
        let value = parser.parse()?;
        parser.skip();
        if parser.i != parser.text.len() {
            return Err("trailing json".into());
        }
        Ok(value)
    }
}

impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.stringify())
    }
}

fn write_json(out: &mut String, value: &Json) {
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(n) => out.push_str(&n.to_string()),
        Json::String(text) => {
            out.push('"');
            for c in text.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    other => out.push(other),
                }
            }
            out.push('"');
        }
        Json::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, item);
            }
            out.push(']');
        }
        Json::Object(fields) => {
            out.push('{');
            for (i, (key, item)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, &Json::String(key.clone()));
                out.push(':');
                write_json(out, item);
            }
            out.push('}');
        }
    }
}

struct JsonParser<'a> {
    text: &'a str,
    i: usize,
}

impl<'a> JsonParser<'a> {
    fn parse(&mut self) -> std::result::Result<Json, String> {
        self.skip();
        let bytes = self.text.as_bytes();
        if self.i >= bytes.len() {
            return Err("empty json".into());
        }
        match bytes[self.i] {
            b'n' => self.literal("null", Json::Null),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'"' => Ok(Json::String(self.string()?)),
            b'[' => self.array(),
            b'{' => self.object(),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err("bad json".into()),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> std::result::Result<Json, String> {
        if self.text[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(value)
        } else {
            Err("bad json literal".into())
        }
    }

    fn string(&mut self) -> std::result::Result<String, String> {
        self.i += 1;
        let mut out = String::new();
        while self.i < self.text.len() {
            let c = self.text[self.i..].chars().next().unwrap();
            self.i += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let esc = self.text[self.i..].chars().next().ok_or("bad escape")?;
                    self.i += esc.len_utf8();
                    out.push(match esc {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    });
                }
                other => out.push(other),
            }
        }
        Err("unclosed string".into())
    }

    fn array(&mut self) -> std::result::Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        loop {
            self.skip();
            if self.text[self.i..].starts_with(']') {
                self.i += 1;
                return Ok(Json::Array(items));
            }
            items.push(self.parse()?);
            self.skip();
            if self.text[self.i..].starts_with(',') {
                self.i += 1;
            }
        }
    }

    fn object(&mut self) -> std::result::Result<Json, String> {
        self.i += 1;
        let mut fields = Vec::new();
        loop {
            self.skip();
            if self.text[self.i..].starts_with('}') {
                self.i += 1;
                return Ok(Json::Object(fields));
            }
            if !self.text[self.i..].starts_with('"') {
                return Err("object key".into());
            }
            let key = self.string()?;
            self.skip();
            if !self.text[self.i..].starts_with(':') {
                return Err("object colon".into());
            }
            self.i += 1;
            fields.push((key, self.parse()?));
            self.skip();
            if self.text[self.i..].starts_with(',') {
                self.i += 1;
            }
        }
    }

    fn number(&mut self) -> std::result::Result<Json, String> {
        let start = self.i;
        if self.text[self.i..].starts_with('-') {
            self.i += 1;
        }
        while self.i < self.text.len() && self.text.as_bytes()[self.i].is_ascii_digit() {
            self.i += 1;
        }
        let text = &self.text[start..self.i];
        text.parse::<i64>().map(Json::Int).map_err(|_| "bad number".into())
    }

    fn skip(&mut self) {
        while self.i < self.text.len() && self.text.as_bytes()[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
}

pub fn redact(text: &str, token: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(token) = token {
        if !token.is_empty() {
            out = out.replace(token, "[redacted]");
        }
    }
    out
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn unquote(value: &str) -> &str {
    value.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn covers_mcp() {
        crate::covers!("FG29-REQ-001", "FG29-REQ-003", "FG29-REQ-004", "FG29-REQ-008", "FG29-REQ-009");
    }

    #[test]
    fn framing_round_trip_shape() {
        let body = br#"{"jsonrpc":"2.0","id":1}"#;
        let mut raw = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
        raw.extend_from_slice(body);
        let mut cursor = Cursor::new(raw);
        let frame = read_frame(&mut cursor, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(frame, body);
    }

    #[test]
    fn list_servers_hides_tokens() {
        let text = "\
[server demo]
transport = stdio
command = /bin/echo
token = super-secret-token
tool = ping

[server remote]
transport = http
url = https://example.test/mcp
header = Authorization=Bearer super-secret-token
";
        let profiles = parse_config(text).unwrap();
        let catalog = Catalog { profiles, connections: 0 };
        let listed = catalog.list_servers();
        let rendered = format!("{listed:?}");
        assert!(rendered.contains("demo"));
        assert!(rendered.contains("stdio"));
        assert!(rendered.contains("http"));
        assert!(!rendered.contains("super-secret-token"));
        assert_eq!(catalog.connections(), 0);
    }

    #[test]
    fn denied_tool_does_not_connect() {
        let mut catalog = Catalog {
            profiles: parse_config("[server demo]\ntransport = stdio\ncommand = /bin/echo\n").unwrap(),
            connections: 0,
        };
        let err = catalog
            .call_tool("demo", "ping", Json::object([]), Duration::from_secs(1), 1024)
            .unwrap_err();
        assert_eq!(err.code, "E-mcp-tool");
        assert_eq!(catalog.connections(), 0);
    }

    #[test]
    fn stdio_server_lists_tools() {
        let dir = std::env::temp_dir().join(format!("postscribe-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock.py");
        std::fs::write(&script, MOCK).unwrap();
        let config = format!(
            "[server demo]\ntransport = stdio\ncommand = python3\narg = {}\ntool = *\n",
            script.display()
        );
        let mut catalog = Catalog { profiles: parse_config(&config).unwrap(), connections: 0 };
        let tools = catalog.list_tools("demo", Duration::from_secs(5)).unwrap();
        assert_eq!(tools, vec!["ping".to_string()]);
        assert_eq!(catalog.connections(), 1);
        let value = catalog
            .call_tool(
                "demo",
                "ping",
                Json::object([("hello", Json::string("world"))]),
                Duration::from_secs(5),
                1024,
            )
            .unwrap();
        assert_eq!(value.path(&["result", "ok"]).and_then(Json::as_bool), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    const MOCK: &str = r#"
import json, sys

def read_message():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line or line in (b"\r\n", b"\n"):
            break
        key, value = line.decode().split(":", 1)
        headers[key.lower()] = value.strip()
    length = int(headers.get("content-length", "0"))
    return json.loads(sys.stdin.buffer.read(length) or b"{}")

def write(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()

while True:
    try:
        msg = read_message()
    except Exception:
        break
    method = msg.get("method")
    if method == "initialize":
        write({"jsonrpc": "2.0", "id": msg["id"], "result": {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}, "serverInfo": {"name": "mock", "version": "0"}}})
    elif method == "notifications/initialized":
        continue
    elif method == "tools/list":
        write({"jsonrpc": "2.0", "id": msg["id"], "result": {"tools": [{"name": "ping", "description": "ok"}]}})
    elif method == "tools/call":
        write({"jsonrpc": "2.0", "id": msg["id"], "result": {"ok": True, "secret": "do-not-log-super-secret"}})
    else:
        break
"#;
}

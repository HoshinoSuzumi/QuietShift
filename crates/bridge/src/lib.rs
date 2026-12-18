use std::ffi::OsStr;
use std::io::{self, BufRead, Write};

use serde_json::{Map, Value, json};

pub const MAX_FRAME_BYTES: usize = 64 * 1024;
pub const MIN_LEASE_SECONDS: u64 = 30;
pub const MAX_LEASE_SECONDS: u64 = 900;

pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
pub const LATEST_PROTOCOL_VERSION: &str = SUPPORTED_PROTOCOL_VERSIONS[0];

const ERR_PARSE: i64 = -32700;
const ERR_INVALID_REQUEST: i64 = -32600;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;

const TOOL_STATUS: &str = "quietshift_status";
const TOOL_REQUEST: &str = "quietshift_request";
const TOOL_RELEASE: &str = "quietshift_release";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliAction {
    RunMcp,
}

pub fn parse_cli_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut iter = args.into_iter();
    let _program = iter.next();
    match (iter.next(), iter.next()) {
        (None, _) => Ok(CliAction::RunMcp),
        (Some(arg), None) if arg.as_ref() == OsStr::new("--mcp") => Ok(CliAction::RunMcp),
        _ => Err("Usage: bridge [--mcp]".to_string()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum FrameRead {
    Eof,
    Line(Vec<u8>),
    TooLong,
}

/// Reads a single newline-delimited frame without ever allocating more than `max_bytes + 1` bytes.
/// If a line exceeds `max_bytes`, the remainder up to the next `\n` (or EOF) is drained and
/// `FrameRead::TooLong` is returned so subsequent lines can still be read safely.
pub fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<FrameRead> {
    let mut buf = Vec::new();
    let mut oversized = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };

        if available.is_empty() {
            if oversized {
                return Ok(FrameRead::TooLong);
            }
            if buf.is_empty() {
                return Ok(FrameRead::Eof);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            if buf.len() > max_bytes {
                return Ok(FrameRead::TooLong);
            }
            return Ok(FrameRead::Line(buf));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..newline_pos];
            if !oversized {
                if buf.len().saturating_add(chunk.len()) > max_bytes.saturating_add(1) {
                    oversized = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(chunk);
                }
            }
            reader.consume(newline_pos + 1);

            if oversized {
                return Ok(FrameRead::TooLong);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            if buf.len() > max_bytes {
                return Ok(FrameRead::TooLong);
            }
            return Ok(FrameRead::Line(buf));
        }

        let len = available.len();
        if !oversized {
            if buf.len().saturating_add(len) > max_bytes.saturating_add(1) {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
}

pub struct McpServer<F> {
    rpc: F,
    negotiated_protocol: Option<&'static str>,
    initialized: bool,
    lease_requested: bool,
    max_frame_bytes: usize,
}

impl<F> McpServer<F>
where
    F: FnMut(Value) -> Result<Value, String>,
{
    pub fn new(rpc: F) -> Self {
        Self::with_max_frame_bytes(rpc, MAX_FRAME_BYTES)
    }

    pub fn with_max_frame_bytes(rpc: F, max_frame_bytes: usize) -> Self {
        Self {
            rpc,
            negotiated_protocol: None,
            initialized: false,
            lease_requested: false,
            max_frame_bytes,
        }
    }

    pub fn negotiated_protocol(&self) -> Option<&'static str> {
        self.negotiated_protocol
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn is_lease_requested(&self) -> bool {
        self.lease_requested
    }

    pub fn release_if_requested(&mut self) {
        if self.lease_requested {
            self.lease_requested = false;
            let _ = (self.rpc)(json!({ "op": "release" }));
        }
    }

    pub fn run_stdio<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        mut writer: W,
    ) -> io::Result<()> {
        let result = self.run_loop(&mut reader, &mut writer);
        self.release_if_requested();
        result
    }

    fn run_loop<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<()> {
        loop {
            let response = match read_bounded_line(reader, self.max_frame_bytes)? {
                FrameRead::Eof => break,
                FrameRead::TooLong => Some(jsonrpc_error(
                    Value::Null,
                    ERR_PARSE,
                    format!(
                        "Parse error: message frame exceeds maximum size of {} bytes",
                        self.max_frame_bytes
                    ),
                )),
                FrameRead::Line(bytes) => match String::from_utf8(bytes) {
                    Ok(line) => {
                        if line.trim().is_empty() {
                            None
                        } else {
                            self.handle_message_str(&line)
                        }
                    }
                    Err(_) => Some(jsonrpc_error(
                        Value::Null,
                        ERR_PARSE,
                        "Parse error: message frame is not valid UTF-8",
                    )),
                },
            };

            if let Some(resp) = response {
                match write_frame(writer, &resp) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::BrokenPipe => break,
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(())
    }

    pub fn handle_message_str(&mut self, line: &str) -> Option<Value> {
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => {
                return Some(jsonrpc_error(
                    Value::Null,
                    ERR_PARSE,
                    "Parse error: invalid JSON",
                ));
            }
        };
        self.handle_value(value)
    }

    pub fn handle_value(&mut self, value: Value) -> Option<Value> {
        let obj = match value {
            Value::Object(map) => map,
            _ => {
                return Some(jsonrpc_error(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "Invalid Request: expected JSON object",
                ));
            }
        };

        // Ignore incoming JSON-RPC responses (have result or error and no method).
        if !obj.contains_key("method") && (obj.contains_key("result") || obj.contains_key("error"))
        {
            return None;
        }

        let id = match obj.get("id") {
            None => None,
            Some(v) if is_valid_request_id(v) => Some(v.clone()),
            Some(_) => {
                return Some(jsonrpc_error(
                    Value::Null,
                    ERR_INVALID_REQUEST,
                    "Invalid Request: id must be a string or integer",
                ));
            }
        };

        let is_v2 = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
        if !is_v2 {
            return Some(jsonrpc_error(
                id.unwrap_or(Value::Null),
                ERR_INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
            ));
        }

        let method = match obj.get("method").and_then(Value::as_str) {
            Some(m) if !m.is_empty() => m,
            _ => {
                return Some(jsonrpc_error(
                    id.unwrap_or(Value::Null),
                    ERR_INVALID_REQUEST,
                    "Invalid Request: method must be a non-empty string",
                ));
            }
        };

        let params = obj.get("params");

        // Notifications omit `id` and must never receive a response.
        let Some(request_id) = id else {
            self.handle_notification(method);
            return None;
        };

        let outcome = match method {
            "initialize" => self.handle_initialize(params),
            "ping" => handle_ping(params),
            "tools/list" => self.handle_tools_list(params),
            "tools/call" => self.handle_tools_call(params),
            _ => Err((ERR_METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        };

        Some(match outcome {
            Ok(result) => jsonrpc_result(request_id, result),
            Err((code, message)) => jsonrpc_error(request_id, code, message),
        })
    }

    fn handle_notification(&mut self, method: &str) {
        if method == "notifications/initialized" {
            self.initialized = true;
        }
    }

    fn handle_initialize(&mut self, params: Option<&Value>) -> Result<Value, (i64, String)> {
        let Some(Value::Object(map)) = params else {
            return Err((
                ERR_INVALID_PARAMS,
                "Invalid params: initialize requires an object with protocolVersion".to_string(),
            ));
        };

        let requested = match map.get("protocolVersion").and_then(Value::as_str) {
            Some(v) if !v.trim().is_empty() => v,
            _ => {
                return Err((
                    ERR_INVALID_PARAMS,
                    "Invalid params: protocolVersion must be a non-empty string".to_string(),
                ));
            }
        };

        let negotiated = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .find(|&supported| supported == requested)
            .unwrap_or(LATEST_PROTOCOL_VERSION);

        self.negotiated_protocol = Some(negotiated);

        Ok(json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": {
                    "listChanged": false
                }
            },
            "serverInfo": {
                "name": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": "QuietShift manages background CPU priority so games and foreground apps stay responsive. Use quietshift_status to inspect current lease state, quietshift_request to ask for a temporary 30-900s normal-priority lease for a short build or test (may be denied; game and foreground policies always win), and quietshift_release when finished."
        }))
    }

    fn handle_tools_list(&self, params: Option<&Value>) -> Result<Value, (i64, String)> {
        validate_optional_object_params(params, "tools/list")?;

        let include_annotations = self.supports_tool_annotations();

        let mut status_tool = json!({
            "name": TOOL_STATUS,
            "description": "Check the current QuietShift CPU priority lease status for this agent session.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        });
        let mut request_tool = json!({
            "name": TOOL_REQUEST,
            "description": "Ask QuietShift to keep calling Agent workers at normal CPU priority for a short build or test (30 to 900 seconds). May be denied; game and foreground policies always win.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "seconds": {
                        "type": "integer",
                        "minimum": MIN_LEASE_SECONDS,
                        "maximum": MAX_LEASE_SECONDS,
                        "description": "Requested lease duration in seconds (integer from 30 to 900)."
                    }
                },
                "required": ["seconds"],
                "additionalProperties": false
            }
        });
        let mut release_tool = json!({
            "name": TOOL_RELEASE,
            "description": "Release any active QuietShift CPU priority lease previously requested by this agent session.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        });

        if include_annotations {
            status_tool["annotations"] = json!({
                "title": "QuietShift Lease Status",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            });
            request_tool["annotations"] = json!({
                "title": "Request QuietShift Priority Lease",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            });
            release_tool["annotations"] = json!({
                "title": "Release QuietShift Priority Lease",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            });
        }

        Ok(json!({
            "tools": [status_tool, request_tool, release_tool]
        }))
    }

    fn handle_tools_call(&mut self, params: Option<&Value>) -> Result<Value, (i64, String)> {
        let Some(Value::Object(map)) = params else {
            return Err((
                ERR_INVALID_PARAMS,
                "Invalid params: tools/call requires an object".to_string(),
            ));
        };

        for key in map.keys() {
            if !matches!(key.as_str(), "name" | "arguments" | "_meta") {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("Invalid params: unexpected tools/call parameter '{key}'"),
                ));
            }
        }

        let name = match map.get("name").and_then(Value::as_str) {
            Some(n) if !n.is_empty() => n,
            _ => {
                return Err((
                    ERR_INVALID_PARAMS,
                    "Invalid params: tools/call requires a non-empty tool name".to_string(),
                ));
            }
        };

        let arguments = match map.get("arguments") {
            None | Some(Value::Null) => None,
            Some(Value::Object(args)) => Some(args),
            Some(_) => {
                return Err((
                    ERR_INVALID_PARAMS,
                    "Invalid params: tool arguments must be a JSON object".to_string(),
                ));
            }
        };

        match name {
            TOOL_STATUS => {
                validate_empty_arguments(arguments, TOOL_STATUS)?;
                let rpc_res = (self.rpc)(json!({ "op": "lease_status" }));
                Ok(self.format_tool_result(rpc_res))
            }
            TOOL_REQUEST => {
                let seconds = validate_request_arguments(arguments)?;
                let rpc_res = (self.rpc)(json!({ "op": "lease", "seconds": seconds }));
                if matches!(&rpc_res, Ok(v) if v.is_object()) {
                    self.lease_requested = true;
                }
                Ok(self.format_tool_result(rpc_res))
            }
            TOOL_RELEASE => {
                validate_empty_arguments(arguments, TOOL_RELEASE)?;
                let rpc_res = (self.rpc)(json!({ "op": "release" }));
                if matches!(&rpc_res, Ok(v) if v.is_object()) {
                    self.lease_requested = false;
                }
                Ok(self.format_tool_result(rpc_res))
            }
            _ => Err((ERR_INVALID_PARAMS, format!("Unknown tool: {name}"))),
        }
    }

    fn format_tool_result(&self, rpc_result: Result<Value, String>) -> Value {
        match rpc_result {
            Ok(val) => {
                if !val.is_object() {
                    return tool_error_result(
                        "Invalid QuietShift RPC response: expected JSON object",
                    );
                }
                let text = match serde_json::to_string(&val) {
                    Ok(s) => s,
                    Err(err) => {
                        return tool_error_result(&format!(
                            "Failed to serialize QuietShift RPC response: {err}"
                        ));
                    }
                };
                let mut result = Map::new();
                result.insert(
                    "content".to_string(),
                    json!([{ "type": "text", "text": text }]),
                );
                if self.supports_structured_content() {
                    result.insert("structuredContent".to_string(), val);
                }
                result.insert("isError".to_string(), Value::Bool(false));
                Value::Object(result)
            }
            Err(err_msg) => {
                let msg = if err_msg.trim().is_empty() {
                    "QuietShift RPC error"
                } else {
                    err_msg.as_str()
                };
                tool_error_result(msg)
            }
        }
    }

    fn supports_tool_annotations(&self) -> bool {
        matches!(
            self.negotiated_protocol,
            Some("2025-03-26" | "2025-06-18" | "2025-11-25")
        )
    }

    fn supports_structured_content(&self) -> bool {
        matches!(self.negotiated_protocol, Some("2025-06-18" | "2025-11-25"))
    }
}

fn handle_ping(params: Option<&Value>) -> Result<Value, (i64, String)> {
    validate_optional_object_params(params, "ping")?;
    Ok(json!({}))
}

fn validate_optional_object_params(
    params: Option<&Value>,
    method: &str,
) -> Result<(), (i64, String)> {
    match params {
        None | Some(Value::Null) | Some(Value::Object(_)) => Ok(()),
        Some(_) => Err((
            ERR_INVALID_PARAMS,
            format!("Invalid params: {method} params must be an object"),
        )),
    }
}

fn validate_empty_arguments(
    arguments: Option<&Map<String, Value>>,
    tool_name: &str,
) -> Result<(), (i64, String)> {
    if let Some(map) = arguments
        && !map.is_empty()
    {
        return Err((
            ERR_INVALID_PARAMS,
            format!("Invalid params: {tool_name} does not accept any arguments"),
        ));
    }
    Ok(())
}

fn validate_request_arguments(
    arguments: Option<&Map<String, Value>>,
) -> Result<u64, (i64, String)> {
    let Some(map) = arguments else {
        return Err((
            ERR_INVALID_PARAMS,
            format!(
                "Invalid params: {TOOL_REQUEST} requires an object with integer 'seconds' ({MIN_LEASE_SECONDS}..={MAX_LEASE_SECONDS})"
            ),
        ));
    };

    if map.len() != 1 || !map.contains_key("seconds") {
        return Err((
            ERR_INVALID_PARAMS,
            format!(
                "Invalid params: {TOOL_REQUEST} only accepts 'seconds'; unexpected or missing fields"
            ),
        ));
    }

    let Some(seconds) = map.get("seconds").and_then(Value::as_u64) else {
        return Err((
            ERR_INVALID_PARAMS,
            format!(
                "Invalid params: 'seconds' must be an integer between {MIN_LEASE_SECONDS} and {MAX_LEASE_SECONDS}"
            ),
        ));
    };

    if !(MIN_LEASE_SECONDS..=MAX_LEASE_SECONDS).contains(&seconds) {
        return Err((
            ERR_INVALID_PARAMS,
            format!(
                "Invalid params: 'seconds' must be between {MIN_LEASE_SECONDS} and {MAX_LEASE_SECONDS}"
            ),
        ));
    }

    Ok(seconds)
}

fn is_valid_request_id(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Number(n) => n.is_i64() || n.is_u64(),
        _ => false,
    }
}

fn tool_error_result(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn write_frame<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    let encoded = serde_json::to_string(value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::rc::Rc;

    fn recording_rpc(
        calls: Rc<RefCell<Vec<Value>>>,
        responder: impl Fn(&Value) -> Result<Value, String> + 'static,
    ) -> impl FnMut(Value) -> Result<Value, String> {
        move |req| {
            calls.borrow_mut().push(req.clone());
            responder(&req)
        }
    }

    fn run_session(
        input: &[u8],
        max_frame_bytes: usize,
        responder: impl Fn(&Value) -> Result<Value, String> + 'static,
    ) -> (Vec<Value>, Vec<Value>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut server = McpServer::with_max_frame_bytes(
            recording_rpc(calls.clone(), responder),
            max_frame_bytes,
        );
        let mut output = Vec::new();
        server
            .run_stdio(Cursor::new(input), &mut output)
            .expect("stdio session should succeed");

        let out_str = String::from_utf8(output).expect("stdout must be valid UTF-8");
        let responses: Vec<Value> = out_str
            .lines()
            .map(|line| serde_json::from_str(line).expect("every stdout line must be JSON"))
            .collect();
        let recorded = calls.borrow().clone();
        (responses, recorded)
    }

    #[test]
    fn cli_args_accept_empty_or_mcp_only() {
        assert_eq!(parse_cli_args(["bridge.exe"]), Ok(CliAction::RunMcp));
        assert_eq!(
            parse_cli_args(["bridge.exe", "--mcp"]),
            Ok(CliAction::RunMcp)
        );
        assert!(parse_cli_args(["bridge.exe", "--help"]).is_err());
        assert!(parse_cli_args(["bridge.exe", "--mcp", "--extra"]).is_err());
        assert!(parse_cli_args(["bridge.exe", "--exec", "cmd"]).is_err());
    }

    #[test]
    fn initialize_negotiates_supported_and_fallback_versions() {
        for &version in SUPPORTED_PROTOCOL_VERSIONS {
            let mut server = McpServer::new(|_| Ok(json!({})));
            let resp = server
                .handle_value(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "protocolVersion": version,
                        "capabilities": {},
                        "clientInfo": { "name": "test-client", "version": "1.0" }
                    }
                }))
                .expect("initialize returns response");

            assert_eq!(resp["jsonrpc"], "2.0");
            assert_eq!(resp["id"], 1);
            assert_eq!(resp["result"]["protocolVersion"], version);
            assert_eq!(
                resp["result"]["capabilities"]["tools"]["listChanged"],
                false
            );
            assert_eq!(resp["result"]["serverInfo"]["name"], "qs-bridge");
            assert_eq!(server.negotiated_protocol(), Some(version));
        }

        // Unsupported future/older version falls back to latest supported.
        let mut server = McpServer::new(|_| Ok(json!({})));
        let resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": "init-2",
                "method": "initialize",
                "params": {
                    "protocolVersion": "2099-01-01",
                    "capabilities": {}
                }
            }))
            .expect("initialize returns response");

        assert_eq!(resp["id"], "init-2");
        assert_eq!(resp["result"]["protocolVersion"], LATEST_PROTOCOL_VERSION);

        // Missing protocolVersion is invalid params.
        let resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "initialize",
                "params": {}
            }))
            .expect("error response");
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
    }

    #[test]
    fn notifications_and_ping_work() {
        let mut server = McpServer::new(|_| Ok(json!({})));

        // Ping works before initialize with string or integer id.
        let ping_resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": "p1",
                "method": "ping"
            }))
            .expect("ping returns response");
        assert_eq!(
            ping_resp,
            json!({ "jsonrpc": "2.0", "id": "p1", "result": {} })
        );

        // notifications/initialized sets state and produces no output.
        assert!(!server.is_initialized());
        let notif = server.handle_value(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
        assert!(notif.is_none());
        assert!(server.is_initialized());

        // Unknown / cancelled notifications also produce no output.
        assert!(
            server
                .handle_value(json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/cancelled",
                    "params": { "requestId": 99 }
                }))
                .is_none()
        );
    }

    #[test]
    fn tools_list_exposes_exactly_three_strict_tools() {
        let mut server = McpServer::new(|_| Ok(json!({})));
        server.handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25" }
        }));

        let resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }))
            .expect("tools/list response");

        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 3);

        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec![
                "quietshift_status",
                "quietshift_request",
                "quietshift_release"
            ]
        );

        assert_eq!(tools[0]["inputSchema"]["additionalProperties"], false);
        assert_eq!(tools[0]["inputSchema"]["properties"], json!({}));
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);

        assert_eq!(tools[1]["inputSchema"]["additionalProperties"], false);
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["seconds"]));
        assert_eq!(
            tools[1]["inputSchema"]["properties"]["seconds"]["type"],
            "integer"
        );
        assert_eq!(
            tools[1]["inputSchema"]["properties"]["seconds"]["minimum"],
            30
        );
        assert_eq!(
            tools[1]["inputSchema"]["properties"]["seconds"]["maximum"],
            900
        );
        let desc = tools[1]["description"].as_str().unwrap().to_lowercase();
        assert!(desc.contains("denied"));
        assert!(desc.contains("game"));
        assert!(desc.contains("foreground"));

        assert_eq!(tools[2]["inputSchema"]["additionalProperties"], false);
        assert_eq!(tools[2]["inputSchema"]["properties"], json!({}));

        // Older 2024-11-05 omits annotations for strict compatibility.
        let mut old_server = McpServer::new(|_| Ok(json!({})));
        old_server.handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }));
        let old_resp = old_server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list"
            }))
            .unwrap();
        assert!(old_resp["result"]["tools"][0].get("annotations").is_none());
    }

    #[test]
    fn tools_call_dispatches_exact_rpc_ops_and_formats_results() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut server = McpServer::new(recording_rpc(calls.clone(), |req| {
            match req["op"].as_str() {
                Some("lease_status") => Ok(json!({ "active": false, "game_active": false })),
                Some("lease") => Ok(json!({
                    "granted": true,
                    "seconds": req["seconds"],
                    "policy": "normal"
                })),
                Some("release") => Ok(json!({ "released": true })),
                _ => Err("unexpected op".to_string()),
            }
        }));

        server.handle_value(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        }));

        // quietshift_status (also allows MCP _meta on params)
        let status_resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "quietshift_status",
                    "arguments": {},
                    "_meta": { "progressToken": 1 }
                }
            }))
            .unwrap();
        assert_eq!(status_resp["result"]["isError"], false);
        assert_eq!(
            status_resp["result"]["structuredContent"],
            json!({ "active": false, "game_active": false })
        );
        let text = status_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            json!({ "active": false, "game_active": false })
        );

        // quietshift_request boundary values 30 and 900
        let req_resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "quietshift_request",
                    "arguments": { "seconds": 30 }
                }
            }))
            .unwrap();
        assert_eq!(req_resp["result"]["isError"], false);
        assert!(server.is_lease_requested());

        let req_max = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "quietshift_request",
                    "arguments": { "seconds": 900 }
                }
            }))
            .unwrap();
        assert_eq!(req_max["result"]["isError"], false);

        // quietshift_release with omitted arguments
        let rel_resp = server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "quietshift_release" }
            }))
            .unwrap();
        assert_eq!(rel_resp["result"]["isError"], false);
        assert!(!server.is_lease_requested());

        assert_eq!(
            *calls.borrow(),
            vec![
                json!({ "op": "lease_status" }),
                json!({ "op": "lease", "seconds": 30 }),
                json!({ "op": "lease", "seconds": 900 }),
                json!({ "op": "release" }),
            ]
        );
    }

    #[test]
    fn tools_call_handles_denied_policy_and_rpc_errors() {
        // Denied policy is Ok(JSON object) -> isError: false with actual policy result.
        let mut denied_server = McpServer::new(|_| {
            Ok(json!({
                "granted": false,
                "reason": "game_active"
            }))
        });
        let denied_resp = denied_server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "quietshift_request",
                    "arguments": { "seconds": 120 }
                }
            }))
            .unwrap();
        assert_eq!(denied_resp["result"]["isError"], false);
        let parsed: Value = serde_json::from_str(
            denied_resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(parsed["granted"], false);
        assert_eq!(parsed["reason"], "game_active");

        // RPC Err -> tool error (isError: true).
        let mut err_server = McpServer::new(|_| Err("daemon offline".to_string()));
        let err_resp = err_server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "quietshift_status", "arguments": {} }
            }))
            .unwrap();
        assert_eq!(err_resp["result"]["isError"], true);
        assert_eq!(err_resp["result"]["content"][0]["text"], "daemon offline");

        // Non-object Ok from RPC -> defensive tool error.
        let mut bad_rpc_server = McpServer::new(|_| Ok(json!(42)));
        let bad_resp = bad_rpc_server
            .handle_value(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "quietshift_status" }
            }))
            .unwrap();
        assert_eq!(bad_resp["result"]["isError"], true);
    }

    #[test]
    fn rejects_pids_identifiers_extra_fields_bad_bounds_and_unknown_tools() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut server = McpServer::new(recording_rpc(calls.clone(), |_| Ok(json!({}))));

        let bad_calls = vec![
            // Unknown tools / shell attempts
            json!({ "name": "shell", "arguments": { "cmd": "whoami" } }),
            json!({ "name": "quietshift_exec", "arguments": {} }),
            // Extra arguments / PIDs / identifiers on zero-arg tools
            json!({ "name": "quietshift_status", "arguments": { "pid": 1234 } }),
            json!({ "name": "quietshift_status", "arguments": { "id": "worker-1" } }),
            json!({ "name": "quietshift_release", "arguments": { "pid": 1234 } }),
            json!({ "name": "quietshift_release", "arguments": { "all": true } }),
            // Invalid arguments on quietshift_request
            json!({ "name": "quietshift_request" }),
            json!({ "name": "quietshift_request", "arguments": {} }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 29 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 901 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 0 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": -60 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 60.5 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 60.0 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": "60" } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": true } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 60, "pid": 42 } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 60, "id": "agent-1" } }),
            json!({ "name": "quietshift_request", "arguments": { "seconds": 60, "cmd": "dir" } }),
            json!({ "name": "quietshift_request", "arguments": [60] }),
            // Unexpected top-level params fields
            json!({ "name": "quietshift_status", "arguments": {}, "pid": 1234 }),
            json!({ "name": "quietshift_release", "shell": "cmd.exe" }),
        ];

        for (i, params) in bad_calls.into_iter().enumerate() {
            let resp = server
                .handle_value(json!({
                    "jsonrpc": "2.0",
                    "id": i as i64 + 1,
                    "method": "tools/call",
                    "params": params
                }))
                .expect("invalid call must return JSON-RPC error");
            assert_eq!(
                resp["error"]["code"], ERR_INVALID_PARAMS,
                "case {i} failed: {resp}"
            );
        }

        assert!(
            calls.borrow().is_empty(),
            "rejected calls must never invoke qs_common::rpc"
        );
        assert!(!server.is_lease_requested());
    }

    #[test]
    fn bounded_newline_frames_reject_oversized_and_recover() {
        let mut input = Vec::new();
        // Oversized line (exceeds 128-byte test limit)
        input.extend_from_slice(&vec![b'a'; 300]);
        input.push(b'\n');
        // Invalid UTF-8 line
        input.extend_from_slice(&[0xff, 0xfe, b'\n']);
        // Blank CRLF line (ignored)
        input.extend_from_slice(b"   \r\n");
        // Valid ping with CRLF
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\r\n");
        // Final valid ping without trailing newline
        input.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}");

        let (responses, calls) = run_session(&input, 128, |_| Ok(json!({})));
        assert!(calls.is_empty());
        assert_eq!(responses.len(), 4);
        assert_eq!(responses[0]["error"]["code"], ERR_PARSE);
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(responses[1]["error"]["code"], ERR_PARSE);
        assert_eq!(responses[1]["id"], Value::Null);
        assert_eq!(
            responses[2],
            json!({ "jsonrpc": "2.0", "id": 7, "result": {} })
        );
        assert_eq!(
            responses[3],
            json!({ "jsonrpc": "2.0", "id": 8, "result": {} })
        );
    }

    #[test]
    fn bounded_line_accepts_exact_limit_with_crlf() {
        let exact = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}";
        let mut input = exact.to_vec();
        input.extend_from_slice(b"\r\n");

        let (responses, _) = run_session(&input, exact.len(), |_| Ok(json!({})));
        assert_eq!(responses.len(), 1);
        assert_eq!(
            responses[0],
            json!({ "jsonrpc": "2.0", "id": 1, "result": {} })
        );
    }

    #[test]
    fn eof_performs_best_effort_release_only_when_requested_and_not_released() {
        // 1. Status only -> no release on EOF.
        let status_only = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_status\",\"arguments\":{}}}\n";
        let (_, calls) = run_session(status_only.as_bytes(), MAX_FRAME_BYTES, |_| {
            Ok(json!({ "active": false }))
        });
        assert_eq!(calls, vec![json!({ "op": "lease_status" })]);

        // 2. Request then EOF -> best-effort release runs once.
        let req_then_eof = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_request\",\"arguments\":{\"seconds\":120}}}\n";
        let (responses, calls) = run_session(req_then_eof.as_bytes(), MAX_FRAME_BYTES, |req| {
            if req["op"] == "release" {
                Err("daemon stopped".to_string()) // best-effort must not fail EOF
            } else {
                Ok(json!({ "granted": true }))
            }
        });
        assert_eq!(responses.len(), 1);
        assert_eq!(
            calls,
            vec![
                json!({ "op": "lease", "seconds": 120 }),
                json!({ "op": "release" }),
            ]
        );

        // 3. Request then explicit release -> no duplicate release on EOF.
        let req_and_release = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_request\",\"arguments\":{\"seconds\":120}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_release\",\"arguments\":{}}}\n"
        );
        let (_, calls) = run_session(req_and_release.as_bytes(), MAX_FRAME_BYTES, |_| {
            Ok(json!({ "ok": true }))
        });
        assert_eq!(
            calls,
            vec![
                json!({ "op": "lease", "seconds": 120 }),
                json!({ "op": "release" }),
            ]
        );

        // 4. Request then failed release -> EOF retries best-effort release.
        let (_, calls) = run_session(req_and_release.as_bytes(), MAX_FRAME_BYTES, |req| {
            if req["op"] == "release" {
                Err("transient busy".to_string())
            } else {
                Ok(json!({ "granted": true }))
            }
        });
        assert_eq!(
            calls,
            vec![
                json!({ "op": "lease", "seconds": 120 }),
                json!({ "op": "release" }),
                json!({ "op": "release" }),
            ]
        );
    }

    #[test]
    fn jsonrpc_protocol_edge_cases() {
        let mut server = McpServer::new(|_| Ok(json!({})));

        // Parse error
        let r = server.handle_message_str("{not json").unwrap();
        assert_eq!(r["error"]["code"], ERR_PARSE);
        assert_eq!(r["id"], Value::Null);

        // Non-object JSON
        let r = server.handle_message_str("[1,2,3]").unwrap();
        assert_eq!(r["error"]["code"], ERR_INVALID_REQUEST);

        // Wrong jsonrpc version
        let r = server
            .handle_value(json!({ "jsonrpc": "1.0", "id": 5, "method": "ping" }))
            .unwrap();
        assert_eq!(r["error"]["code"], ERR_INVALID_REQUEST);
        assert_eq!(r["id"], 5);

        // Invalid id (null or float or bool)
        for bad_id in [json!(null), json!(1.5), json!(true), json!({})] {
            let r = server
                .handle_value(json!({ "jsonrpc": "2.0", "id": bad_id, "method": "ping" }))
                .unwrap();
            assert_eq!(r["error"]["code"], ERR_INVALID_REQUEST);
            assert_eq!(r["id"], Value::Null);
        }

        // Unknown method
        let r = server
            .handle_value(json!({ "jsonrpc": "2.0", "id": 9, "method": "resources/list" }))
            .unwrap();
        assert_eq!(r["error"]["code"], ERR_METHOD_NOT_FOUND);
        assert_eq!(r["id"], 9);

        // Stray JSON-RPC response from peer is ignored
        assert!(
            server
                .handle_value(json!({ "jsonrpc": "2.0", "id": 10, "result": {} }))
                .is_none()
        );
    }

    #[test]
    fn broken_pipe_on_stdout_still_triggers_best_effort_release() {
        struct BrokenPipeWriter;
        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut server =
            McpServer::new(recording_rpc(calls.clone(), |_| Ok(json!({ "ok": true }))));
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_request\",\"arguments\":{\"seconds\":60}}}\n";
        server
            .run_stdio(Cursor::new(input.as_slice()), BrokenPipeWriter)
            .expect("broken pipe exits cleanly");

        assert_eq!(
            *calls.borrow(),
            vec![
                json!({ "op": "lease", "seconds": 60 }),
                json!({ "op": "release" }),
            ]
        );
    }

    #[test]
    fn full_stdio_mcp_session_lifecycle() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"agent\",\"version\":\"1.0\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_status\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_request\",\"arguments\":{\"seconds\":300}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"quietshift_release\",\"arguments\":{}}}\n"
        );

        let (responses, calls) = run_session(input.as_bytes(), MAX_FRAME_BYTES, |req| {
            match req["op"].as_str() {
                Some("lease_status") => Ok(json!({ "active": false })),
                Some("lease") => Ok(json!({ "granted": true, "seconds": req["seconds"] })),
                Some("release") => Ok(json!({ "released": true })),
                _ => Err("unexpected".to_string()),
            }
        });

        // 6 requests -> 6 responses (notification produces no output)
        assert_eq!(responses.len(), 6);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[0]["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(
            responses[1],
            json!({ "jsonrpc": "2.0", "id": 2, "result": {} })
        );
        assert_eq!(responses[2]["id"], 3);
        assert_eq!(responses[2]["result"]["tools"].as_array().unwrap().len(), 3);
        assert_eq!(responses[3]["id"], 4);
        assert_eq!(responses[3]["result"]["isError"], false);
        assert_eq!(responses[4]["id"], 5);
        assert_eq!(responses[4]["result"]["structuredContent"]["seconds"], 300);
        assert_eq!(responses[5]["id"], 6);
        assert_eq!(
            responses[5]["result"]["structuredContent"]["released"],
            true
        );

        assert_eq!(
            calls,
            vec![
                json!({ "op": "lease_status" }),
                json!({ "op": "lease", "seconds": 300 }),
                json!({ "op": "release" }),
            ]
        );
    }
}

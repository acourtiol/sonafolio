//! Bounded newline-delimited JSON-RPC transport for the read-only MCP tool surface.

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const MAX_ACTIVE_CALLS: usize = 8;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const MAX_TOOL_ERROR_CHARS: usize = 512;
const LEGACY_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
const MODERN_VERSION: &str = "2026-07-28";
const ALL_VERSIONS: &[&str] = &[
    MODERN_VERSION,
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];
const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";

/// Application implementation for MCP tools. Calls run concurrently so the transport can
/// continue reading cancellation notifications while a tool is executing.
pub trait ToolProvider: Sync {
    fn tools(&self) -> Vec<Value>;

    fn call(&self, name: &str, arguments: Value, cancelled: &AtomicBool) -> Result<Value, String>;
}

/// Serve MCP requests until EOF. Lines, concurrent calls, and responses are bounded; tools are
/// read-only at the protocol boundary and notifications never invoke the provider.
pub fn serve(
    input: impl BufRead,
    output: impl Write + Send,
    tools: &impl ToolProvider,
) -> io::Result<()> {
    let output = Arc::new(Mutex::new(output));
    let active: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));

    thread::scope(|scope| {
        let mut input = input;
        let mut mode = ConnectionMode::Uninitialized;
        loop {
            let Some((line, oversized)) = read_line(&mut input)? else {
                // Give short requests a chance to flush, then cancel local inference so a
                // closing client does not leave a model process running.
                let until = Instant::now() + SHUTDOWN_GRACE;
                loop {
                    let calls = active
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if calls.is_empty() || Instant::now() >= until {
                        for flag in calls.values() {
                            flag.store(true, Ordering::Release);
                        }
                        break;
                    }
                    drop(calls);
                    thread::sleep(Duration::from_millis(10));
                }
                return Ok(());
            };
            if oversized {
                write_message(&output, &rpc_error(Value::Null, -32700, "Parse error"))?;
                continue;
            }
            let message: Value = match serde_json::from_slice(&line) {
                Ok(message) => message,
                Err(_) => {
                    write_message(&output, &rpc_error(Value::Null, -32700, "Parse error"))?;
                    continue;
                }
            };
            let Some(object) = message.as_object() else {
                write_message(&output, &rpc_error(Value::Null, -32600, "Invalid Request"))?;
                continue;
            };
            let id = object.get("id").cloned();
            let method = object.get("method").and_then(Value::as_str);

            // JSON-RPC notifications do not have an ID and never receive a response.
            if id.is_none() {
                if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || method.is_none()
                {
                    write_message(&output, &rpc_error(Value::Null, -32600, "Invalid Request"))?;
                } else {
                    match method {
                        Some("notifications/initialized") => {
                            if matches!(mode, ConnectionMode::Legacy { .. }) {
                                mode = match mode {
                                    ConnectionMode::Legacy { version, .. } => {
                                        ConnectionMode::Legacy {
                                            version,
                                            initialized: true,
                                        }
                                    }
                                    _ => unreachable!(),
                                };
                            }
                        }
                        Some("notifications/cancelled") => {
                            if let Some(request_id) = object
                                .get("params")
                                .and_then(|params| params.get("requestId"))
                                .filter(|value| valid_id(value))
                                && let Some(flag) = active
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .get(&id_key(request_id))
                            {
                                flag.store(true, Ordering::Release);
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }

            let id = id.expect("checked as present");
            if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
                || !valid_id(&id)
                || method.is_none()
            {
                write_message(&output, &rpc_error(id, -32600, "Invalid Request"))?;
                continue;
            }
            let method = method.expect("checked as present").to_owned();
            if active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&id_key(&id))
            {
                write_message(
                    &output,
                    &rpc_error(id, -32600, "Request ID is already active"),
                )?;
                continue;
            }

            if method == "ping" {
                let modern = is_modern_request(&message);
                if modern {
                    if let Err((code, error_message)) = modern_metadata(&message) {
                        write_message(&output, &rpc_error(id, code, error_message))?;
                        continue;
                    }
                } else if let Some(version) = request_version(&message)
                    && version != MODERN_VERSION
                {
                    write_message(&output, &unsupported_version(id, version))?;
                    continue;
                }
                let result = if modern {
                    json!({"resultType":"complete"})
                } else {
                    json!({})
                };
                write_message(&output, &rpc_result(id, add_server_meta(result, modern)))?;
                continue;
            }

            if method == "initialize" {
                if !matches!(mode, ConnectionMode::Uninitialized) {
                    write_message(
                        &output,
                        &rpc_error(id, -32600, "Connection is already initialized"),
                    )?;
                    continue;
                }
                let Some(params) = message.get("params").and_then(Value::as_object) else {
                    write_message(
                        &output,
                        &rpc_error(id, -32602, "Invalid initialize parameters"),
                    )?;
                    continue;
                };
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                if requested == Some(MODERN_VERSION) {
                    write_message(
                        &output,
                        &rpc_error(
                            id,
                            -32600,
                            "Use server/discover for the current protocol version",
                        ),
                    )?;
                    continue;
                }
                let version = requested
                    .filter(|version| LEGACY_VERSIONS.contains(version))
                    .unwrap_or("2025-11-25")
                    .to_owned();
                mode = ConnectionMode::Legacy {
                    version: version.clone(),
                    initialized: false,
                };
                let result = json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": server_info(),
                    "instructions": "LocalScribe exposes only the tools enabled by the user's MCP consent settings."
                });
                write_message(&output, &rpc_result(id, result))?;
                continue;
            }

            let modern = match protocol_mode(&message, &mode, &method) {
                Ok(modern) => modern,
                Err((code, error_message)) => {
                    let error = if code == -32022 {
                        unsupported_version(id, request_version(&message).unwrap_or_default())
                    } else {
                        rpc_error(id, code, error_message)
                    };
                    write_message(&output, &error)?;
                    continue;
                }
            };

            match method.as_str() {
                "server/discover" => {
                    if !modern {
                        write_message(&output, &rpc_error(id, -32601, "Method not found"))?;
                        continue;
                    }
                    let result = json!({
                        "resultType": "complete",
                        "supportedVersions": ALL_VERSIONS,
                        "capabilities": {"tools": {}},
                        "_meta": {SERVER_INFO_KEY: server_info()},
                        "instructions": "LocalScribe exposes only the tools enabled by the user's MCP consent settings.",
                        "ttlMs": 60000,
                        "cacheScope": "public"
                    });
                    write_message(&output, &rpc_result(id, result))?;
                }
                "tools/list" => {
                    if message.get("params").is_some() && optional_params(&message).is_none() {
                        write_message(
                            &output,
                            &rpc_error(id, -32602, "Invalid tools/list parameters"),
                        )?;
                        continue;
                    }
                    if optional_params(&message)
                        .is_some_and(|params| params.get("cursor").is_some())
                    {
                        write_message(
                            &output,
                            &rpc_error(id, -32602, "Tool list pagination is not supported"),
                        )?;
                        continue;
                    }
                    let mut result = json!({"tools": tools.tools()});
                    if modern {
                        result["resultType"] = json!("complete");
                        result["_meta"] = json!({SERVER_INFO_KEY: server_info()});
                    }
                    write_message(&output, &rpc_result(id, result))?;
                }
                "tools/call" => {
                    let Some(params) = optional_params(&message) else {
                        write_message(
                            &output,
                            &rpc_error(id, -32602, "Invalid tools/call parameters"),
                        )?;
                        continue;
                    };
                    let Some(name) = params
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                    else {
                        write_message(&output, &rpc_error(id, -32602, "Tool name is required"))?;
                        continue;
                    };
                    let arguments = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    if !arguments.is_object() {
                        write_message(
                            &output,
                            &rpc_error(id, -32602, "Tool arguments must be an object"),
                        )?;
                        continue;
                    }
                    let request_key = id_key(&id);
                    let token = Arc::new(AtomicBool::new(false));
                    {
                        let mut calls = active
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if calls.len() >= MAX_ACTIVE_CALLS {
                            write_message(
                                &output,
                                &rpc_error(id, -32603, "Too many active tool calls"),
                            )?;
                            continue;
                        }
                        calls.insert(request_key.clone(), Arc::clone(&token));
                    }
                    let active = Arc::clone(&active);
                    let output = Arc::clone(&output);
                    scope.spawn(move || {
                        let result = if token.load(Ordering::Acquire) {
                            None
                        } else {
                            Some(tools.call(&name, arguments, &token))
                        };
                        let mut calls = active
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        calls.remove(&request_key);
                        drop(calls);
                        if token.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(result) = result else {
                            return;
                        };
                        let response = rpc_result(id.clone(), tool_result(result, modern));
                        let response = match serde_json::to_vec(&response) {
                            Ok(bytes) if bytes.len() <= MAX_RESPONSE_BYTES => response,
                            _ => rpc_result(
                                id,
                                tool_result(
                                    Err("Tool result exceeded the response size limit.".to_owned()),
                                    modern,
                                ),
                            ),
                        };
                        let _ = write_message(&output, &response);
                    });
                }
                _ => write_message(&output, &rpc_error(id, -32601, "Method not found"))?,
            }
        }
    })
}

#[derive(Clone)]
enum ConnectionMode {
    Uninitialized,
    Legacy { version: String, initialized: bool },
}

fn protocol_mode(
    message: &Value,
    mode: &ConnectionMode,
    method: &str,
) -> Result<bool, (i64, &'static str)> {
    if request_version(message).is_some() {
        modern_metadata(message)?;
        return Ok(true);
    }
    if method == "server/discover" {
        return Err((-32602, "Current protocol metadata is required"));
    }
    match mode {
        ConnectionMode::Legacy {
            version,
            initialized,
        } if *initialized => {
            let _negotiated_version = version;
            Ok(false)
        }
        _ => Err((-32600, "Initialize the MCP connection before using tools")),
    }
}

fn is_modern_request(message: &Value) -> bool {
    request_version(message) == Some(MODERN_VERSION)
}

fn request_version(message: &Value) -> Option<&str> {
    message
        .get("params")
        .and_then(Value::as_object)
        .and_then(|params| params.get("_meta"))
        .and_then(Value::as_object)
        .and_then(|metadata| metadata.get(PROTOCOL_VERSION_KEY))
        .and_then(Value::as_str)
}

fn modern_metadata(message: &Value) -> Result<(), (i64, &'static str)> {
    let metadata = message
        .get("params")
        .and_then(Value::as_object)
        .and_then(|params| params.get("_meta"))
        .and_then(Value::as_object)
        .ok_or((-32602, "Current protocol metadata is required"))?;
    if metadata.get(PROTOCOL_VERSION_KEY).and_then(Value::as_str) != Some(MODERN_VERSION) {
        return Err((-32022, "Unsupported protocol version"));
    }
    if !metadata
        .get(CLIENT_CAPABILITIES_KEY)
        .is_some_and(Value::is_object)
    {
        return Err((-32602, "Client capabilities metadata is required"));
    }
    Ok(())
}

fn optional_params(message: &Value) -> Option<&serde_json::Map<String, Value>> {
    match message.get("params") {
        None => None,
        Some(Value::Object(params)) => Some(params),
        _ => None,
    }
}

fn tool_result(result: Result<Value, String>, modern: bool) -> Value {
    let (value, failed) = match result {
        Ok(value) => (value, false),
        Err(message) => (Value::String(safe_tool_error(&message)), true),
    };
    let text = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
    let mut result = json!({
        "content": [{"type":"text", "text": text}],
        "isError": failed
    });
    if modern {
        result["resultType"] = json!("complete");
        if !failed {
            result["structuredContent"] = value;
        }
        result["_meta"] = json!({SERVER_INFO_KEY: server_info()});
    }
    result
}

fn safe_tool_error(message: &str) -> String {
    let safe: String = message
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .take(MAX_TOOL_ERROR_CHARS)
        .collect();
    if safe.trim().is_empty() {
        "The tool could not complete the request.".to_owned()
    } else {
        safe
    }
}

fn add_server_meta(mut result: Value, modern: bool) -> Value {
    if modern {
        result["_meta"] = json!({SERVER_INFO_KEY: server_info()});
    }
    result
}

fn server_info() -> Value {
    json!({"name":"LocalScribe", "version": env!("CARGO_PKG_VERSION")})
}

fn valid_id(id: &Value) -> bool {
    id.as_str().is_some() || id.as_i64().is_some() || id.as_u64().is_some()
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "result":result})
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

fn unsupported_version(id: Value, requested: &str) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "error": {
            "code": -32022, "message": "Unsupported protocol version",
            "data": {"supported": ALL_VERSIONS, "requested": requested}
        }
    })
}

fn write_message(output: &Arc<Mutex<impl Write + Send>>, message: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(message).map_err(io::Error::other)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The MCP response exceeded its size limit.",
        ));
    }
    let mut output = output
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    output.write_all(&bytes)?;
    output.write_all(b"\n")?;
    output.flush()
}

/// Read a complete line without allowing an unbounded allocation. Oversized lines are drained
/// through their newline and reported as a parse error by the caller.
fn read_line(input: &mut impl BufRead) -> io::Result<Option<(Vec<u8>, bool)>> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            if line.is_empty() && !oversized {
                return Ok(None);
            }
            break;
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        let content_count = count - usize::from(available[count - 1] == b'\n');
        if !oversized {
            if line.len().saturating_add(content_count) > MAX_LINE_BYTES {
                oversized = true;
                line.clear();
            } else {
                line.extend_from_slice(&available[..content_count]);
            }
        }
        let ended = available[count - 1] == b'\n';
        input.consume(count);
        if ended {
            break;
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Ok(Some((line, oversized)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, sync::atomic::AtomicUsize, time::Duration};

    struct FakeTools {
        calls: AtomicUsize,
    }

    impl ToolProvider for FakeTools {
        fn tools(&self) -> Vec<Value> {
            vec![
                json!({"name":"lookup", "description":"Read only", "inputSchema":{"type":"object"}}),
            ]
        }

        fn call(
            &self,
            name: &str,
            arguments: Value,
            cancelled: &AtomicBool,
        ) -> Result<Value, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if name == "wait" {
                while !cancelled.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
                return Ok(json!({"shouldNotBeReturned":true}));
            }
            if name == "fail" {
                return Err("safe failure".to_owned());
            }
            Ok(json!({"called":name, "arguments":arguments}))
        }
    }

    fn json_lines(output: &[u8]) -> Vec<Value> {
        output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    #[test]
    fn supports_all_legacy_handshake_versions_and_tool_json_text() {
        for version in LEGACY_VERSIONS {
            let request = format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"{version}\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"test\",\"version\":\"1\"}}}}}}\n{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{{\"name\":\"lookup\",\"arguments\":{{\"q\":\"hi\"}}}}}}\n"
            );
            let tools = FakeTools {
                calls: AtomicUsize::new(0),
            };
            let mut output = Vec::new();
            serve(Cursor::new(request), &mut output, &tools).unwrap();
            let messages = json_lines(&output);
            assert_eq!(messages[0]["result"]["protocolVersion"], *version);
            assert_eq!(messages[1]["result"]["tools"][0]["name"], "lookup");
            let content = messages[2]["result"]["content"][0]["text"]
                .as_str()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(content).unwrap(),
                json!({"arguments": {"q": "hi"}, "called": "lookup"})
            );
            assert_eq!(tools.calls.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn modern_discovery_metadata_structured_result_and_safe_tool_errors() {
        let request = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":\"d\",\"method\":\"server/discover\",\"params\":{\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"lookup\",\"arguments\":{},\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"fail\",\"arguments\":{},\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}\n"
        );
        let tools = FakeTools {
            calls: AtomicUsize::new(0),
        };
        let mut output = Vec::new();
        serve(Cursor::new(request), &mut output, &tools).unwrap();
        let messages = json_lines(&output);
        assert_eq!(
            messages[0]["result"]["supportedVersions"][0],
            MODERN_VERSION
        );
        let success = messages.iter().find(|message| message["id"] == 2).unwrap();
        let failure = messages.iter().find(|message| message["id"] == 3).unwrap();
        assert_eq!(success["result"]["structuredContent"]["called"], "lookup");
        assert_eq!(failure["result"]["isError"], true);
        assert_eq!(failure["result"]["content"][0]["text"], "\"safe failure\"");
    }

    #[test]
    fn cancelled_notification_never_calls_tool_for_notifications_or_returns_cancelled_result() {
        let request = concat!(
            "{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":{\"name\":\"lookup\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":\"job\",\"method\":\"tools/call\",\"params\":{\"name\":\"wait\",\"arguments\":{},\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{}}}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":\"job\"}}\n"
        );
        let tools = FakeTools {
            calls: AtomicUsize::new(0),
        };
        let mut output = Vec::new();
        serve(Cursor::new(request), &mut output, &tools).unwrap();
        assert!(json_lines(&output).is_empty());
        assert!(tools.calls.load(Ordering::Relaxed) <= 1);
    }

    #[test]
    fn line_reader_caps_and_drains_oversized_input() {
        let oversized = format!("{}\n{{}}\n", "x".repeat(MAX_LINE_BYTES + 1));
        let mut input = Cursor::new(oversized.into_bytes());
        let (first, exceeded) = read_line(&mut input).unwrap().unwrap();
        assert!(first.is_empty());
        assert!(exceeded);
        let (second, exceeded) = read_line(&mut input).unwrap().unwrap();
        assert_eq!(second, b"{}");
        assert!(!exceeded);
    }
}

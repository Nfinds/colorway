//! `--mcp`: an MCP server over standard input and output, one JSON-RPC 2.0 message per
//! line. It only talks to the running tray over the pipe: it reads no files and has no
//! way to reach a monitor by itself.

use std::io::{BufRead, Write};

use serde_json::{json, Map, Value};

use crate::actions::{tool_request, Kind, Request, Snapshot, Tool, TOOLS};
use crate::autoswitch::JELLYFIN_REASON;
use crate::{ipc, jellyfin};

/// Protocol revisions answered as asked for; otherwise the last one.
const VERSIONS: [&str; 3] = ["2024-11-05", "2025-06-18", "2025-11-25"];

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const UNKNOWN_METHOD: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Answers until `input` ends. `tray` sends one pipe command, see `ipc::request`.
pub fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    mut tray: impl FnMut(&str) -> Result<String, String>,
) -> std::io::Result<()> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = std::io::Read::take(input.by_ref(), (MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if line.len() > MAX_LINE_BYTES && !line.ends_with(b"\n") {
            // Drain remainder of oversized line so the next message stays aligned.
            let mut sink = Vec::new();
            loop {
                sink.clear();
                let r = std::io::Read::take(input.by_ref(), 65_536).read_until(b'\n', &mut sink)?;
                if r == 0 || sink.ends_with(b"\n") {
                    break;
                }
            }
            let reply = error(Value::Null, INVALID_REQUEST, "message too large");
            writeln!(output, "{reply}")?;
            output.flush()?;
            continue;
        }
        let message = line.trim_ascii();
        if message.is_empty() {
            continue;
        }
        if let Some(reply) = answer(message, &mut tray) {
            writeln!(output, "{reply}")?;
            output.flush()?;
        }
    }
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// `None` for a message that gets no reply.
fn answer(message: &[u8], tray: &mut impl FnMut(&str) -> Result<String, String>) -> Option<Value> {
    let Ok(message) = serde_json::from_slice::<Value>(message) else {
        return Some(error(Value::Null, PARSE_ERROR, "Parse error"));
    };
    let invalid = || Some(error(Value::Null, INVALID_REQUEST, "Invalid request"));
    let Some(message) = message.as_object() else {
        return invalid();
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // A response; this server sends no requests.
        let response = message.contains_key("result") || message.contains_key("error");
        return if response { None } else { invalid() };
    };
    // A notification gets no reply, and nothing is done for it.
    let id = message.get("id")?.clone();
    if !(id.is_string() || id.is_number()) || message.get("jsonrpc") != Some(&json!("2.0")) {
        return invalid();
    }
    let params = message.get("params");
    let result = match method {
        "initialize" => Ok(initialize(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": TOOLS.iter().map(describe).collect::<Vec<_>>()})),
        "tools/call" => call(params, tray),
        _ => Err((UNKNOWN_METHOD, format!("Unknown method: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, text)) => error(id, code, &text),
    })
}

fn initialize(params: Option<&Value>) -> Value {
    let asked = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    let version = VERSIONS
        .iter()
        .find(|v| Some(**v) == asked)
        .unwrap_or(&VERSIONS[VERSIONS.len() - 1]);
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "colorway", "version": env!("CARGO_PKG_VERSION")},
    })
}

fn describe(tool: &Tool) -> Value {
    let properties: Map<String, Value> = tool
        .params
        .iter()
        .map(|p| {
            let kind = match p.kind {
                Kind::Text => "string",
                Kind::Flag => "boolean",
                Kind::Integer => "integer",
            };
            let schema = json!({"type": kind, "description": p.about});
            (p.name.to_string(), schema)
        })
        .collect();
    let required: Vec<&str> = tool.params.iter().map(|p| p.name).collect();
    json!({
        "name": tool.name,
        "description": tool.about,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {"readOnlyHint": tool.read_only},
    })
}

fn call(
    params: Option<&Value>,
    tray: &mut impl FnMut(&str) -> Result<String, String>,
) -> Result<Value, (i32, String)> {
    let name = params
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .ok_or((INVALID_PARAMS, "The tool name is missing".to_string()))?;
    let tool = TOOLS
        .iter()
        .find(|t| t.name == name)
        .ok_or_else(|| (INVALID_PARAMS, format!("Unknown tool: {name}")))?;
    let outcome = match params.and_then(|p| p.get("arguments")) {
        None => run(tool, &Map::new(), tray),
        Some(Value::Object(args)) => run(tool, args, tray),
        Some(_) => Err("The arguments must be an object.".to_string()),
    };
    // What goes wrong inside a tool is for the assistant to read, not a protocol error.
    Ok(match outcome {
        Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
        Err(text) => json!({"content": [{"type": "text", "text": text}], "isError": true}),
    })
}

fn run(
    tool: &Tool,
    args: &Map<String, Value>,
    tray: &mut impl FnMut(&str) -> Result<String, String>,
) -> Result<String, String> {
    match tool_request(tool, args)? {
        Request::Status => {
            let snap = snapshot(tray)?;
            let displays = tray(ipc::STATUS_NEUTRAL)?;
            Ok(format!("{}\n\n{displays}", json!(snap)))
        }
        Request::DisplayInfo => tray("display-info"),
        Request::Profiles => {
            let snap = snapshot(tray)?;
            let list = json!({"active_profile": snap.active_profile, "profiles": snap.profiles});
            Ok(list.to_string())
        }
        Request::Do(action) => tray(&action.command()),
    }
}

/// Window titles, program paths and the titles of what is playing stay on this computer.
fn snapshot(tray: &mut impl FnMut(&str) -> Result<String, String>) -> Result<Snapshot, String> {
    let reply = tray(ipc::SNAPSHOT)?;
    let mut snap: Snapshot = serde_json::from_str(&reply)
        .map_err(|e| format!("The tray app sent an unreadable answer: {e}"))?;
    if let Some(app) = &mut snap.live.last_app {
        app.path.clear();
        app.title.clear();
    }
    if let Some(switch) = &mut snap.live.last_switch {
        if switch.reason.starts_with(JELLYFIN_REASON) {
            switch.reason = jellyfin::PLAYBACK.into();
        }
    }
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{snapshot as make_snapshot, Action, LastApp, LastSwitch, Live};
    use crate::autoswitch::SwitchReason;
    use crate::config::{AppConfig, PROFILE_VIVID};

    /// Runs the loop over `input` against a tray that records what it is asked.
    fn session(
        input: &str,
        reply: impl Fn(&str) -> Result<String, String>,
    ) -> (Vec<Value>, Vec<String>) {
        let mut sent = Vec::new();
        let mut output = Vec::new();
        serve(input.as_bytes(), &mut output, |cmd| {
            sent.push(cmd.to_string());
            reply(cmd)
        })
        .unwrap();
        let replies = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        (replies, sent)
    }

    fn request(id: u32, method: &str, params: Value) -> String {
        format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
    }

    fn call_tool(name: &str, args: Value) -> String {
        request(1, "tools/call", json!({"name": name, "arguments": args}))
    }

    fn ok(_: &str) -> Result<String, String> {
        Ok("Done.".into())
    }

    #[test]
    fn a_client_can_initialize_ping_and_list_the_tools() {
        let input = [
            request(1, "initialize", json!({"protocolVersion": "2025-06-18"})),
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\r\n".into(),
            "\n".into(),
            request(2, "ping", json!({})),
            request(3, "tools/list", json!({})),
            request(4, "initialize", json!({"protocolVersion": "1999-01-01"})),
        ]
        .concat();
        let (replies, sent) = session(&input, ok);
        assert!(sent.is_empty());
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(replies[0]["result"]["serverInfo"]["name"], "colorway");
        assert!(replies[0]["result"]["capabilities"]["tools"].is_object());
        assert_eq!(replies[1], json!({"jsonrpc": "2.0", "id": 2, "result": {}}));
        let tools = replies[2]["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "get_status",
                "get_display_info",
                "list_profiles",
                "apply_profile",
                "set_auto_switch",
                "pause_auto",
                "assign_app",
                "remove_assignment"
            ]
        );
        for tool in tools {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
        assert_eq!(
            tools[5]["inputSchema"]["properties"]["minutes"]["type"],
            "integer"
        );
        assert_eq!(
            tools[6]["inputSchema"]["required"],
            json!(["app", "profile"])
        );
        assert_eq!(replies[3]["result"]["protocolVersion"], "2025-11-25");
    }

    #[test]
    fn broken_and_unknown_messages_get_protocol_errors() {
        let input = [
            "not json\n".to_string(),
            "[]\n".into(),
            "{\"id\":7}\n".into(),
            "{\"jsonrpc\":\"1.0\",\"id\":7,\"method\":\"ping\"}\n".into(),
            "{\"jsonrpc\":\"2.0\",\"id\":{},\"method\":\"ping\"}\n".into(),
            request(8, "resources/list", json!({})),
            call_tool("write_vcp", json!({"code": 16})),
            request(9, "tools/call", json!({})),
            // A response to nothing.
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n".into(),
        ]
        .concat();
        let (replies, sent) = session(&input, ok);
        assert!(sent.is_empty());
        let codes: Vec<i64> = replies
            .iter()
            .map(|r| r["error"]["code"].as_i64().unwrap())
            .collect();
        assert_eq!(
            codes,
            [-32700, -32600, -32600, -32600, -32600, -32601, -32602, -32602]
        );
    }

    #[test]
    fn a_tool_call_without_an_id_does_nothing() {
        let input = "{\"jsonrpc\":\"2.0\",\"method\":\"tools/call\",\"params\":\
                     {\"name\":\"set_auto_switch\",\"arguments\":{\"enabled\":false}}}\n";
        let (replies, sent) = session(input, ok);
        assert!(replies.is_empty() && sent.is_empty());
    }

    #[test]
    fn changes_go_to_the_tray_as_actions() {
        let (replies, sent) = session(&call_tool("apply_profile", json!({"profile": "P"})), ok);
        assert_eq!(
            Action::from_command(&sent[0]),
            Some(Ok(Action::Apply {
                profile: "P".into()
            }))
        );
        assert_eq!(replies[0]["result"]["content"][0]["text"], "Done.");
        assert_eq!(replies[0]["result"]["isError"], Value::Null);

        let (replies, sent) = session(&call_tool("pause_auto", json!({"minutes": 30})), ok);
        assert_eq!(
            Action::from_command(&sent[0]),
            Some(Ok(Action::PauseAuto { minutes: 30 }))
        );
        assert_eq!(replies[0]["result"]["isError"], Value::Null);

        let (replies, sent) = session(&call_tool("pause_auto", json!({"minutes": 481})), ok);
        assert!(sent.is_empty());
        assert_eq!(replies[0]["result"]["isError"], true);

        let (replies, sent) = session(&call_tool("get_display_info", json!({})), |cmd| {
            Ok(format!("[{{\"cmd\":\"{cmd}\"}}]"))
        });
        assert_eq!(sent, ["display-info"]);
        assert!(replies[0]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("display-info"));
    }

    #[test]
    fn bad_arguments_and_a_missing_tray_are_tool_errors() {
        let (replies, sent) = session(&call_tool("apply_profile", json!({})), ok);
        assert!(sent.is_empty());
        assert_eq!(replies[0]["result"]["isError"], true);
        let (replies, sent) = session(&call_tool("apply_profile", json!("P")), ok);
        assert!(sent.is_empty());
        assert_eq!(replies[0]["result"]["isError"], true);

        let down = |_: &str| Err(ipc::NOT_RUNNING.to_string());
        for name in ["get_status", "list_profiles"] {
            let (replies, _) = session(&call_tool(name, json!({})), down);
            assert_eq!(replies[0]["result"]["isError"], true);
            assert_eq!(replies[0]["result"]["content"][0]["text"], ipc::NOT_RUNNING);
        }
    }

    #[test]
    fn status_and_profiles_come_from_the_tray_without_titles_and_paths() {
        let cfg = AppConfig::default_with_monitors(Vec::new());
        let live = Live {
            last_app: Some(LastApp {
                exe: "game.exe".into(),
                path: "secret-path".into(),
                title: "secret-title".into(),
            }),
            last_switch: Some(LastSwitch {
                profile: PROFILE_VIVID.into(),
                at: chrono::Local::now(),
                reason: SwitchReason::Jellyfin {
                    title: "secret-film".into(),
                    range: "SDR".into(),
                }
                .to_string(),
            }),
            ..Default::default()
        };
        let wire = json!(make_snapshot(&cfg, None, true, live)).to_string();
        let tray = move |cmd: &str| {
            Ok(if cmd == ipc::STATUS_NEUTRAL {
                "Display A".to_string()
            } else {
                wire.clone()
            })
        };
        let input = [
            call_tool("get_status", json!({})),
            request(2, "tools/call", json!({"name": "list_profiles"})),
        ]
        .concat();
        let (replies, sent) = session(&input, tray);
        assert_eq!(sent, [ipc::SNAPSHOT, ipc::STATUS_NEUTRAL, ipc::SNAPSHOT]);
        let status = replies[0]["result"]["content"][0]["text"].as_str().unwrap();
        assert!(status.contains("game.exe") && status.contains("Display A"));
        assert!(!status.contains("secret"));
        assert!(status.contains("\"reason\":\"Jellyfin playback\""));
        let list = replies[1]["result"]["content"][0]["text"].as_str().unwrap();
        let list: Value = serde_json::from_str(list).unwrap();
        assert!(list["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == PROFILE_VIVID));
    }
}

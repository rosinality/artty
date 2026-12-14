"""A stand-in Agent Client Protocol adapter for the tests (`artty acp`):
JSON-RPC a line at a time on stdin and stdout, as the real ones. It speaks
v1, or v2 when asked for it (`initialize`).

What a prompt does, by its text:
  edit PATH  asks permission to edit PATH; allowed, writes it ("edited"),
             else "not allowed"
  slow       says "." every 0.2s until cancelled (stopReason cancelled)
  bg         answers "started", and a second later goes on by itself
             ("background done"), as after a background task
  bgslow     answers "started", then goes on by itself until cancelled
  busy       runs a tool ("cargo test --workspace") until cancelled
  hook       runs the agent's hooks as Claude Code would (artty status
             --hook: under artty acp, they keep quiet), answers "echo: hook"
  which      answers "session: ID", the conversation it was given
  extras     (v2) a thought, a notice, a compaction, usage, and work in
             the background (a tool call, listed); answers "extras said"
  long...    (v2) everything at its longest (a thought, a plan, a command and
             its output, an edit, a notice, a subagent, markdown): for looks
  quiet      (v2) its background work done: answers "quiet now"
  deep       (v2) a subagent with its own notice, compaction, usage and
             subagent; a tool call that touched files: answers "went deep"
  childask   (v2) a subagent asks to run a command: "child allowed"/"denied"
  maxed      (v2) a turn stopped at its length limit (max_tokens)
  signedout  (v2) refused: not signed in (-32000)
  key?       answers "key: yes" if the last message had an idempotencyKey
  files?     (v2) answers what came with it: "got: image MIME Nb, link NAME
             True" (each image's base64 length; whether a link's a file URI)
A working directory holding `slow-start`: initializing waits while it's
there (for looking at a conversation starting).
A working directory holding `needs-login` (v2): no session until signed in,
by "Fake login" (the agent's own) or "Terminal login" (`--login`, run in a
terminal, removes the file).
  mode?      (v2) answers "mode: MODE, fast: FAST", its settings
  /review X  (v2) a command it offers: answers "reviewing: X"
  pid        answers "pid: PID", its process's
  later      answers "echo: later", two seconds after "echo: "
  run        (v2) runs a command ("make all") in a terminal of its own,
             its output shown, answers "ran"
  runlong    (v2) as run, till its terminal's stopped (terminal/cancel)
  ask        (v2) asks a question (a form: "Which color?"), answers
             "answered: CONTENT" or "no answer: ACTION"
  delegate   (v2) starts a subagent ("Helper": its task, a tool call, its
             own words), whose own session goes idle mid-turn, then
             answers "delegated"
  delegatelong  (v2) as delegate, its subagent at work till it's stopped
             alone (its own session/cancel): "delegation stopped"
  else       answers "echo: TEXT"
A loaded (v1) or resumed (v2) conversation is replayed first, as the real
ones do; a forked one (session/fork) isn't: it's a new conversation,
"fork-of-ID".

v2 as awkwardly as it may be: a turn's `running` comes before the prompt's
answer, its `idle` is said twice, and a resume's current state follows its
replay.
"""

import base64
import json
import os
import subprocess
import sys
import threading
import time

lock = threading.Lock()
answers = {}
cancelled = threading.Event()
# Stopped alone: terminals (terminal/cancel), tool calls (tool_call/cancel).
stopped = set()
next_id = [1000]
v2 = [False]
SESSION = "fake-acp-session"
# Its settings (v2 config options), as it offers them.
config = {"mode": "default", "model": "sonnet", "fast": False}


def offered():
    """Its settings and commands, as a setup answer carries them."""
    return {
        "configOptions": [
            {"configId": "mode", "name": "Mode", "category": "mode", "type": "select",
             "currentValue": config["mode"],
             "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan",
                                                                   "description": "Plans first"}]},
            {"configId": "model", "name": "Model", "category": "model", "type": "select",
             "currentValue": config["model"],
             "options": [{"groupId": "r", "name": "Recommended", "options": [
                 {"value": "sonnet", "name": "Sonnet"}, {"value": "opus", "name": "Opus"}]}]},
            {"configId": "fast", "name": "Fast", "category": "speed", "type": "boolean",
             "currentValue": config["fast"]},
        ],
        "availableCommands": [{"type": "command", "name": "review", "description": "Review the code",
                               "input": {"type": "text", "hint": "what to review"}}],
    }


def send(msg):
    with lock:
        sys.stdout.write(json.dumps(msg) + "\n")
        sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def say(session, text, message):
    update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}, "messageId": message})


# Signed in (by the agent's own way); the last message's blocks.
signed_in = [False]
# Signed out, as it found itself first (as a real one: a sign-in in a
# terminal isn't seen until it's started again).
found_signed_out = [None]


def signed_out(cwd):
    if found_signed_out[0] is None:
        found_signed_out[0] = os.path.exists(os.path.join(cwd, "needs-login"))
    return found_signed_out[0]

last_prompt = [[]]
last_key = [None]
# Sessions closed (v2: `session/close`, as its pane closes).
closed = []
deleted = []
# The folder its session was started in.
started_in = [""]
# Messages received during a turn (`steer: X`), for the turn at work to take.
steered = []

# A terminal's way to sign in: run as `fake_acp.py --login`, in a pane.
if "--login" in sys.argv:
    marker = os.path.join(os.getcwd(), "needs-login")
    if os.environ.get("FAKE_LOGIN") == "1" and os.path.exists(marker):
        os.remove(marker)
    print("Signed in.", flush=True)
    sys.exit(0)

# Its work apart from the turn, once it's said any (on every state update
# after, as ACP asks).
background = [None]


def state(session, now, stop=None):
    body = {"sessionUpdate": "state_update", "state": now}
    if stop is not None:
        body["stopReason"] = stop
    if background[0] is not None:
        body["background"] = background[0]
    update(session, body)


def tool(session, call):
    """A tool call: created (v1 `tool_call`; v2's first `tool_call_update`)."""
    update(session, dict(call, sessionUpdate="tool_call_update" if v2[0] else "tool_call"))


def ask(method, params):
    """A request to the client; its answer (None: withdrawn)."""
    with lock:
        next_id[0] += 1
        rid = next_id[0]
        answers[rid] = [threading.Event(), None]
    send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
    answers[rid][0].wait()
    return answers.pop(rid)[1]


def withdraw_all():
    """v2: what the turn asked of the client, withdrawn ($/cancel_request)."""
    with lock:
        waiting = list(answers.items())
    for rid, (done, _) in waiting:
        send({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": rid}})
        done.set()


def end(rid, session, reason):
    """A turn's end: v1, the prompt's answer; v2, its state (said twice)."""
    if v2[0]:
        state(session, "idle", reason)
        state(session, "idle", reason)
    else:
        send({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": reason}})


def own_turn(session, work):
    """A turn of the agent's own (after a background task)."""
    if v2[0]:
        state(session, "running")
    work()


def prompt(rid, session, text):
    cancelled.clear()
    if text == "signedout" and v2[0]:
        # Refused before it went in: not signed in.
        send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "Sign in to go on"}})
        return
    if v2[0]:
        # Running before the answer, which says only that it went in.
        state(session, "running")
        update(session, {"sessionUpdate": "user_message", "messageId": "u-" + str(rid),
                         "content": [{"type": "text", "text": text}]})
        # (Where it can be forked: before this message; told before the
        # answer that names it, as it may be.)
        update(session, {"sessionUpdate": "cursor_update", "cursorId": f"before:u-{rid}",
                         "capabilities": {"fork": {}},
                         "anchor": {"type": "user_message", "messageId": f"u-{rid}", "position": "before"}})
        send({"jsonrpc": "2.0", "id": rid, "result": {"messageId": "u-" + str(rid)}})
    if text.startswith("steer: ") and v2[0]:
        # Taken by the turn at work (see `slow`): no turn of its own.
        steered.append(text[len("steer: "):])
        return
    if text.startswith("edit "):
        path = text[5:].strip()
        call = {"toolCallId": "call-1", "title": f"Edit {os.path.basename(path)}", "kind": "edit",
                "rawInput": {"file_path": path, "old_string": "", "new_string": "edited\n"},
                "_meta": {"claudeCode": {"toolName": "Edit"}}}
        tool(session, dict(call, status="pending"))
        options = [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                   {"optionId": "always", "name": "Always", "kind": "allow_always"},
                   {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]
        if v2[0]:
            state(session, "requires_action")
            params = {"sessionId": session, "title": f"Edit {os.path.basename(path)}?",
                      "subject": {"type": "tool_call", "toolCall": call}, "options": options}
        else:
            params = {"sessionId": session, "toolCall": call, "options": options}
        answer = ask("session/request_permission", params)
        outcome = (answer or {}).get("result", {}).get("outcome", {})
        if answer is None or outcome.get("outcome") == "cancelled" or cancelled.is_set():
            end(rid, session, "cancelled")
            return
        if v2[0]:
            state(session, "running")
        if outcome.get("optionId") in ("allow", "always"):
            open(path, "w").write("edited\n")
            done = {"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"}
            if v2[0]:
                done["content"] = [{"type": "diff", "changes": [{"operation": "add", "path": path}],
                                    "patch": {"format": "git_patch", "text":
                                              f"diff --git {path} {path}\n--- /dev/null\n+++ {path}\n@@ -0,0 +1 @@\n+edited\n"}}]
            update(session, done)
            say(session, "edited", "m-edit")
        else:
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed"})
            say(session, "not allowed", "m-edit")
    elif text == "slow":
        while not cancelled.wait(0.2):
            say(session, f" [steered by: {steered.pop(0)}] " if steered else ".", "m-slow")
        end(rid, session, "cancelled")
        return
    elif text == "busy":
        call = {"toolCallId": "call-2", "_meta": {"claudeCode": {"toolName": "Bash"}}}
        tool(session, dict(call, title="Terminal", kind="execute", status="pending"))
        update(session, dict(call, sessionUpdate="tool_call_update", title="cargo test --workspace",
                             rawInput={"command": "cargo test --workspace"}))
        cancelled.wait()
        update(session, dict(call, sessionUpdate="tool_call_update", status="failed"))
        end(rid, session, "cancelled")
        return
    elif text == "bgslow":
        say(session, "started", "m-bg")

        def on():
            time.sleep(0.5)

            def work():
                while not cancelled.wait(0.2):
                    say(session, ".", "m-bgslow")
                if v2[0]:
                    state(session, "idle", "cancelled")
            own_turn(session, work)
        if not v2[0]:
            update(session, {"sessionUpdate": "usage_update", "used": 1, "size": 2, "cost": {"amount": 0, "currency": "USD"}})
        end(rid, session, "end_turn")
        cancelled.clear()
        threading.Thread(target=on, daemon=True).start()
        return
    elif text == "hook":
        event = json.dumps({"hook_event_name": "Stop", "last_assistant_message": "from the hook"})
        subprocess.run([os.environ["ARTTY_BIN"], "status", "done", "--hook", "--agent", "claude"],
                       input=event, text=True)
        say(session, "echo: hook", "m-hook")
    elif text == "extras" and v2[0]:
        update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th-{rid}",
                         "content": {"type": "text", "text": "Weighing "}})
        update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th-{rid}",
                         "content": {"type": "text", "text": "the options"}})
        update(session, {"sessionUpdate": "notice", "severity": "warning", "title": "MCP server unavailable",
                         "description": "Continuing without it."})
        update(session, {"sessionUpdate": "compaction_update", "compactionId": f"cmp-{rid}", "status": "in_progress"})
        update(session, {"sessionUpdate": "compaction_summary_chunk", "compactionId": f"cmp-{rid}",
                         "content": {"type": "text", "text": "Kept: the plan"}})
        update(session, {"sessionUpdate": "compaction_update", "compactionId": f"cmp-{rid}", "status": "completed"})
        update(session, {"sessionUpdate": "usage_update", "used": 53000, "size": 200000,
                         "cost": {"amount": 0.045, "currency": "USD"}})
        tool(session, {"toolCallId": f"watch-{rid}", "title": "Watch the build", "kind": "other",
                       "status": "in_progress"})
        background[0] = [{"type": "tool_call", "toolCallId": f"watch-{rid}"}]
        state(session, "running")
        say(session, "extras said", f"m-{rid}")
    elif text == "quiet" and v2[0]:
        background[0] = []
        say(session, "quiet now", f"m-{rid}")
    elif text.startswith("files?"):
        got = []
        for block in last_prompt[0]:
            if block.get("type") == "image":
                got.append(f"image {block.get('mimeType')} {len(block.get('data', ''))}b")
            elif block.get("type") == "resource_link":
                got.append(f"link {block.get('name')} {block.get('uri', '').startswith('file:///')}")
        say(session, "got: " + ", ".join(got), f"m-{rid}")
    elif text == "mode?":
        say(session, "mode: " + config["mode"] + ", fast: " + str(config["fast"]).lower(), "m-mode")
    elif text.startswith("/review"):
        say(session, "reviewing:" + text[len("/review"):], "m-review")
    elif text == "cwd?":
        say(session, "cwd: " + started_in[0], "m-cwd")
    elif text == "gone?":
        say(session, f"closed: {','.join(closed)}; deleted: {','.join(deleted)}", "m-gone")
    elif text == "which":
        say(session, "session: " + session, "m-which")
    elif text == "pid":
        say(session, "pid: " + str(os.getpid()), "m-pid")
    elif text == "later":
        # A turn that outlasts a server handing over to a new build.
        say(session, "echo: ", "m-later")
        time.sleep(2)
        say(session, "later", "m-later")
    elif text in ("run", "runlong") and v2[0]:
        # A command, its output in a terminal of the agent's.
        term = f"term-{rid}"
        call = {"toolCallId": f"call-run-{rid}", "_meta": {"claudeCode": {"toolName": "Bash"}}}
        tool(session, dict(call, title="make", kind="execute", status="in_progress",
                           rawInput={"command": "make all"},
                           content=[{"type": "terminal", "terminalId": term}]))
        update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "command": "make all",
                         "capabilities": {"cancel": {}}})
        chunk = lambda b: update(session, {"sessionUpdate": "terminal_output_chunk", "terminalId": term,
                                           "data": base64.b64encode(b).decode()})
        chunk(b"\x1b[32mbuilding\x1b[0m\r\n")
        chunk("한글 ".encode()[:4])
        chunk("한글 ".encode()[4:] + b"ok\r\n")
        if text == "runlong":
            while term not in stopped and not cancelled.wait(0.1):
                pass
            exit_status = {"signal": "SIGTERM"}
            status = "failed"
        else:
            exit_status = {"exitCode": 0}
            status = "completed"
        update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "exitStatus": exit_status})
        update(session, dict(call, sessionUpdate="tool_call_update", status=status))
        say(session, "ran", "m-run")
    elif text.startswith(("prose ", "flood ")) and v2[0]:
        # Real text (artty's own docs), for measuring links (not tested):
        # `prose N` streams N words as a reply, a chunk every 30 ms;
        # `flood N` prints N lines as a command's output, at once.
        doc = os.path.join(os.path.dirname(__file__), "..", "..", "..", "docs", "conversations.md")
        lines = [l for l in open(doc, encoding="utf-8").read().splitlines() if l.strip()]
        count = int(text.split()[1])
        if text.startswith("prose"):
            words = " ".join(lines).split()
            for i in range(count):
                say(session, words[i % len(words)] + " ", f"m-{rid}")
                time.sleep(0.03)
        else:
            term = f"term-flood-{rid}"
            call = {"toolCallId": f"call-flood-{rid}", "_meta": {"claudeCode": {"toolName": "Bash"}}}
            tool(session, dict(call, title="cat docs", kind="execute", status="in_progress",
                               rawInput={"command": "cat docs"},
                               content=[{"type": "terminal", "terminalId": term}]))
            update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "command": "cat docs"})
            for i in range(0, count, 20):
                block = "".join(f"{j:6} {lines[j % len(lines)]}\r\n" for j in range(i, min(i + 20, count)))
                update(session, {"sessionUpdate": "terminal_output_chunk", "terminalId": term,
                                 "data": base64.b64encode(block.encode()).decode()})
            update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "exitStatus": {"exitCode": 0}})
            update(session, dict(call, sessionUpdate="tool_call_update", status="completed"))
            say(session, "flooded", f"m-{rid}")
    elif text.startswith("stream ") and v2[0]:
        # A reply as a model writes it: chunks, every 30 ms (for how it's shown, not tested).
        for i in range(int(text.split()[1])):
            say(session, f"word{i} " + ("\n\n" if i % 40 == 39 else ""), f"m-{rid}")
            time.sleep(0.03)
    elif text.startswith("huge") and v2[0]:
        # A long session's worth, at once: for how it's shown at scale, not tested.
        rounds = int(text.split()[1]) if len(text.split()) > 1 else 100
        for i in range(rounds):
            update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th-{rid}-{i}",
                             "content": {"type": "text", "text": f"Thinking about step {i}. " * 20}})
            term = f"term-huge-{rid}-{i}"
            call = {"toolCallId": f"call-huge-{rid}-{i}", "_meta": {"claudeCode": {"toolName": "Bash"}}}
            tool(session, dict(call, title=f"cargo test step_{i}", kind="execute", status="in_progress",
                               rawInput={"command": f"cargo test step_{i}"},
                               content=[{"type": "terminal", "terminalId": term}]))
            update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "command": f"cargo test step_{i}"})
            out = "".join(f"test module_{i}::case_{j} ... ok\r\n" for j in range(300))
            update(session, {"sessionUpdate": "terminal_output_chunk", "terminalId": term,
                             "data": base64.b64encode(out.encode()).decode()})
            update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "exitStatus": {"exitCode": 0}})
            update(session, dict(call, sessionUpdate="tool_call_update", status="completed"))
            path = f"/src/module_{i}.rs"
            patch = f"diff --git a{path} b{path}\n--- a{path}\n+++ b{path}\n@@ -1,60 +1,60 @@\n" + "".join(
                f"-    let old_{j} = {j};\n+    let new_{j} = compute({j});\n" for j in range(60))
            tool(session, {"toolCallId": f"call-edit-huge-{rid}-{i}", "title": "Edit " + path, "kind": "edit",
                           "status": "completed", "rawInput": {"file_path": path},
                           "content": [{"type": "diff", "changes": [{"operation": "modify", "path": path}],
                                        "patch": {"format": "git_patch", "text": patch}}]})
            md = (f"## Step {i}\n\nI changed `module_{i}` so the tests pass. " + "More words here. " * 30 +
                  "\n\n```rust\n" + "".join(f"fn f_{j}() -> u32 {{ {j} }}\n" for j in range(15)) + "```\n\n"
                  "- one\n- two\n- three\n")
            update(session, {"sessionUpdate": "agent_message", "messageId": f"m-{rid}-{i}",
                             "content": [{"type": "text", "text": md}]})
        say(session, "done with all of it", f"m-{rid}")
    elif text == "tools" and v2[0]:
        # Calls one after another, as an agent looks around before an edit:
        # for how they're shown (one row), not tested.
        def done(n, title, kind, raw, output=None):
            call = {"toolCallId": f"call-{n}-{rid}", "title": title, "kind": kind, "status": "completed",
                    "rawInput": raw}
            if output is not None:
                term = f"term-{n}-{rid}"
                call["content"] = [{"type": "terminal", "terminalId": term}]
                tool(session, dict(call, status="in_progress"))
                update(session, {"sessionUpdate": "terminal_update", "terminalId": term,
                                 "command": raw["command"]})
                update(session, {"sessionUpdate": "terminal_output_chunk", "terminalId": term,
                                 "data": base64.b64encode(output.encode()).decode()})
                update(session, {"sessionUpdate": "terminal_update", "terminalId": term,
                                 "exitStatus": {"exitCode": 0 if "error" not in output else 1}})
                update(session, dict(call, sessionUpdate="tool_call_update"))
            else:
                tool(session, call)
        update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th1-{rid}",
                         "content": {"type": "text", "text": "Looking at how the parser is laid out."}})
        done(1, "Read src/parser.rs", "read", {"file_path": "src/parser.rs"})
        done(2, "Read src/lexer.rs", "read", {"file_path": "src/lexer.rs"})
        done(3, "grep -n \"fn parse_\" src", "search", {"pattern": "fn parse_"})
        done(4, "cargo test -p parser", "execute", {"command": "cargo test -p parser"},
             "running 12 tests\r\ntest result: ok. 12 passed\r\n")
        update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th2-{rid}",
                         "content": {"type": "text", "text": "The tests pass; now the failing case."}})
        done(5, "cargo run -- bad.txt", "execute", {"command": "cargo run -- bad.txt"},
             "error: unexpected token at 3:14\r\n")
        done(6, "Read src/ast.rs", "read", {"file_path": "src/ast.rs"})
        say(session, "The parser stops at a nested bracket; fixing it.", f"m1-{rid}")
        body = "".join(f"+    step_{i}(&mut tokens)?;\n" for i in range(36))
        patch = ("diff --git a/src/parser.rs b/src/parser.rs\n--- a/src/parser.rs\n+++ b/src/parser.rs\n"
                 "@@ -10,4 +10,40 @@ fn parse_block(tokens: &mut Tokens) -> Result<Block> {\n"
                 "     let mut block = Block::new();\n-    todo!()\n" + body + "     Ok(block)\n }\n")
        tool(session, {"toolCallId": f"call-edit-{rid}", "title": "Edit src/parser.rs", "kind": "edit",
                       "status": "completed", "rawInput": {"file_path": "src/parser.rs"},
                       "content": [{"type": "diff", "changes": [{"operation": "modify", "path": "src/parser.rs"}],
                                    "patch": {"format": "git_patch", "text": patch}}]})
        done(7, "cargo test -p parser", "execute", {"command": "cargo test -p parser"},
             "test result: ok. 13 passed\r\n")
        say(session, "Fixed: nested brackets parse, and a test covers it.", f"m2-{rid}")
    elif text.startswith("long") and v2[0]:
        # Everything at its longest: for how it's shown, not tested.
        para = ("The quick brown fox jumps over the lazy dog while the build keeps running in the "
                "background and the agent keeps writing a sentence that goes on well past any pane's width. ") * 3
        path = "/Users/someone/Documents/github/a-very-long-repository-name/crates/deeply/nested/module/" \
               "with/a_file_name_that_is_itself_rather_long_for_a_path.rs"
        unbroken = "x" * 260
        update(session, {"sessionUpdate": "agent_thought_chunk", "messageId": f"th-{rid}",
                         "content": {"type": "text", "text": "Thinking at length. " + para}})
        update(session, {"sessionUpdate": "plan_update", "plan": {"type": "items", "planId": f"plan-{rid}", "entries": [
            {"content": "Read " + path + " and every caller of it across the workspace", "status": "completed"},
            {"content": para[:180], "status": "in_progress"},
            {"content": "Write the tests", "status": "pending"}]}})
        call = {"toolCallId": f"call-long-{rid}", "_meta": {"claudeCode": {"toolName": "Bash"}}}
        cmd = "cargo nextest run --workspace --no-fail-fast -E 'test(a_rather_long_test_filter) | test(another_one)' " \
              "2>&1 | grep -E 'FAIL|PASS|Summary' | sort -u | head -100"
        term = f"term-long-{rid}"
        tool(session, dict(call, title=cmd, kind="execute", status="in_progress", rawInput={"command": cmd},
                           content=[{"type": "terminal", "terminalId": term}]))
        update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "command": cmd})
        out = ("warning: " + path + ":120:5: unused variable `a_long_variable_name_here` " + unbroken + "\r\n"
               "     Summary [  29.714s] 722 tests run: 722 passed, 5 skipped\r\n")
        update(session, {"sessionUpdate": "terminal_output_chunk", "terminalId": term,
                         "data": base64.b64encode(out.encode()).decode()})
        update(session, {"sessionUpdate": "terminal_update", "terminalId": term, "exitStatus": {"exitCode": 0}})
        update(session, dict(call, sessionUpdate="tool_call_update", status="completed"))
        edit = {"toolCallId": f"call-edit-{rid}", "title": "Edit " + path, "kind": "edit", "status": "completed",
                "rawInput": {"file_path": path},
                "content": [{"type": "diff", "changes": [{"operation": "modify", "path": path}],
                             "patch": {"format": "git_patch", "text":
                                       f"diff --git a{path} b{path}\n--- a{path}\n+++ b{path}\n@@ -1,2 +1,2 @@\n"
                                       "-    let short = 1;\n+    let a_much_longer_name_for_the_same_thing = "
                                       "compute_the_value_from(&the_first_argument, &the_second_argument, " + unbroken[:80] + ");\n"
                                       " fn unchanged() {}\n"}}]}
        tool(session, edit)
        update(session, {"sessionUpdate": "notice", "severity": "warning",
                         "title": "A long notice title that keeps going: " + para[:120],
                         "description": "Its description, long too: " + para[:200]})
        child = f"child-long-{rid}"
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child, "title": "Investigator of long things",
                         "description": para[:220], "state": {"state": "idle", "stopReason": "end_turn"}})
        update(child, {"sessionUpdate": "agent_message", "messageId": f"cl-{rid}",
                       "content": [{"type": "text", "text": "The child's report: " + para + " " + unbroken}]})
        md = ("## A heading that is itself quite long and should wrap rather than run off the side of the pane\n\n"
              + para + "\n\n"
              "A URL with no spaces: https://example.com/" + "segment/" * 30 + "end and inline code "
              "`" + "inline_code_without_spaces_" * 6 + "` in a sentence.\n\n"
              "- A list item " + para[:160] + "\n  - nested " + path + "\n\n"
              "```rust\nfn main() { let x = \"" + unbroken + "\"; println!(\"{x}\"); }\n```\n\n"
              "| Column | A wide column |\n|---|---|\n| " + path + " | " + para[:150] + " |\n\n"
              "Unbroken: " + unbroken)
        if " md" in text:
            update(session, {"sessionUpdate": "agent_message", "messageId": f"m-{rid}",
                             "content": [{"type": "text", "text": md}]})
        else:
            say(session, "Short reply.", f"m-{rid}")
    elif text == "ask" and v2[0]:
        # A question, as Claude Code's AskUserQuestion asks one.
        state(session, "requires_action")
        schema = {"type": "object", "properties": {
            "question_0": {"type": "string", "title": "Color", "oneOf": [
                {"const": "red", "title": "red"}, {"const": "blue", "title": "blue"}]},
            "question_0_custom": {"type": "string", "title": "Other"}}}
        answer = ask("elicitation/create", {"sessionId": session, "mode": "form",
                                            "message": "Which color?", "requestedSchema": schema})
        result = (answer or {}).get("result") or {}
        state(session, "running")
        if result.get("action") == "accept":
            say(session, "answered: " + json.dumps(result.get("content"), sort_keys=True), "m-ask")
        else:
            say(session, "no answer: " + str(result.get("action")), "m-ask")
    elif text in ("delegate", "delegatelong"):
        child = f"child-{rid}-of-{session}"
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child, "title": "Helper",
                         "description": "Looks into it", "state": {"state": "running"},
                         "capabilities": {"cancel": {}}})
        update(child, {"sessionUpdate": "session_message", "messageId": "task", "senderSessionId": session,
                       "recipientSessionId": child, "content": [{"type": "text", "text": "Look into it"}]})
        update(child, {"sessionUpdate": "tool_call_update", "toolCallId": "child-tool", "title": "Read notes",
                       "kind": "read", "status": "completed"})
        update(child, {"sessionUpdate": "agent_message_chunk", "messageId": "c1",
                       "content": {"type": "text", "text": "the child's own words"}})
        if text == "delegatelong":
            while child not in stopped and not cancelled.wait(0.1):
                pass
            stop = "cancelled"
        else:
            stop = "end_turn"
        # The child's idle: not this turn's.
        state(child, "idle", stop)
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child,
                         "state": {"state": "idle", "stopReason": stop}})
        time.sleep(0.3)
        say(session, "delegated" if stop == "end_turn" else "delegation stopped", "m-delegate")
    elif text == "deep" and v2[0]:
        child = f"child-{rid}-of-{session}"
        grandchild = f"grand-{rid}-of-{child}"
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child, "title": "Helper",
                         "description": "Looks deeper", "state": {"state": "running"}})
        update(child, {"sessionUpdate": "notice", "severity": "warning", "title": "Child notice"})
        update(child, {"sessionUpdate": "compaction_update", "compactionId": "k1", "status": "completed",
                       "summary": [{"type": "text", "text": "child kept"}]})
        update(child, {"sessionUpdate": "usage_update", "used": 7000, "size": 100000})
        update(child, {"sessionUpdate": "subagent_update", "sessionId": grandchild, "title": "Deeper",
                       "description": "Looks deeper still", "state": {"state": "running"}})
        update(grandchild, {"sessionUpdate": "agent_message", "messageId": f"g-{rid}",
                            "content": [{"type": "text", "text": "the grandchild's words"}]})
        update(child, {"sessionUpdate": "subagent_update", "sessionId": grandchild,
                       "state": {"state": "idle", "stopReason": "end_turn"}})
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child,
                         "state": {"state": "idle", "stopReason": "end_turn"}})
        tool(session, {"toolCallId": f"read-{rid}", "title": "Read files", "kind": "read", "status": "completed",
                       "locations": [{"path": "/src/a.rs", "line": 12}, {"path": "/src/b.rs"}]})
        say(session, "went deep", f"m-{rid}")
    elif text == "childask" and v2[0]:
        child = f"child-{rid}-of-{session}"
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child, "title": "Helper",
                         "description": "Runs a command", "state": {"state": "running"}})
        options = [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                   {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]
        answer = ask("session/request_permission", {
            "sessionId": child, "title": "Run make?",
            "subject": {"type": "command", "command": "make all", "cwd": "/src"}, "options": options})
        chosen = ((answer or {}).get("result", {}).get("outcome", {}) or {}).get("optionId")
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child,
                         "state": {"state": "idle", "stopReason": "end_turn"}})
        say(session, "child " + ("allowed" if chosen == "allow" else "denied"), f"m-{rid}")
    elif text == "maxed" and v2[0]:
        say(session, "too long", f"m-{rid}")
        end(rid, session, "max_tokens")
        return
    elif text == "key?":
        say(session, "key: " + ("yes" if last_key[0] else "no"), f"m-{rid}")
    elif text == "bg":
        say(session, "started", "m-bg")

        def later():
            time.sleep(1)

            def work():
                say(session, "background ", "m-bg2")
                say(session, "done", "m-bg2")
                if v2[0]:
                    state(session, "idle", "end_turn")
                else:
                    update(session, {"sessionUpdate": "usage_update", "used": 1, "size": 2,
                                     "cost": {"amount": 0, "currency": "USD"}})
            own_turn(session, work)
        threading.Thread(target=later, daemon=True).start()
    else:
        say(session, "echo: ", "m-" + str(rid))
        say(session, text, "m-" + str(rid))
        if v2[0]:
            # (Where it can be forked: after its reply too.)
            update(session, {"sessionUpdate": "cursor_update", "cursorId": f"after:m-{rid}",
                             "capabilities": {"fork": {}},
                             "anchor": {"type": "agent_message", "messageId": f"m-{rid}", "position": "after"}})
    if not v2[0]:
        update(session, {"sessionUpdate": "usage_update", "used": 1, "size": 2, "cost": {"amount": 0, "currency": "USD"}})
    end(rid, session, "end_turn")


def replay(session):
    """The conversation so far, as resuming it replays it."""
    if v2[0]:
        update(session, {"sessionUpdate": "user_message", "messageId": "u-old",
                         "content": [{"type": "text", "text": "an old message"}]})
        update(session, {"sessionUpdate": "agent_thought", "messageId": "th-old",
                         "content": [{"type": "text", "text": "an old thought"}]})
        update(session, {"sessionUpdate": "usage_update", "used": 1000, "size": 200000})
    else:
        update(session, {"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "an old message"}})
    say(session, "an old reply", "m-old")


for line in sys.stdin:
    msg = json.loads(line)
    method, rid, params = msg.get("method"), msg.get("id"), msg.get("params", {})
    if method is None:
        with lock:
            if rid in answers:
                answers[rid][1] = msg
                answers[rid][0].set()
        continue
    if method == "initialize" and os.path.exists("slow-start") and not os.environ.get("FAKE_STARTED"):
        # (For looks: a slow start, held while the file is there.)
        while os.path.exists("slow-start"):
            time.sleep(0.2)
    if method == "initialize":
        if params.get("protocolVersion", 1) >= 2:
            v2[0] = True
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": 2, "info": {"name": "fake", "version": "0"},
                "capabilities": {"session": {"title": {}, "delete": {}, "prompt": {"image": {}}},
                                 "auth": {"status": {}}, "quota": {}},
                "authMethods": [
                    {"methodId": "fake-login", "name": "Fake login", "type": "agent"},
                    {"methodId": "term-login", "name": "Terminal login", "type": "terminal",
                     "args": ["--login"], "env": [{"name": "FAKE_LOGIN", "value": "1"}]},
                ],
                # (As Codex says it: a message during a turn steers it.)
                **({"_meta": {"steering": {"supported": True}}} if os.environ.get("FAKE_STEERS") else {}),
            }})
        else:
            send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
        # (As the real one: the account's status, not for showing.)
        send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {"state": "authenticated"}})
    elif method == "session/new" and v2[0] and not signed_in[0] and signed_out(params.get("cwd", "")):
        send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32000, "message": "Authentication required"}})
    elif method == "session/delete" and v2[0]:
        deleted.append(params.get("sessionId"))
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/close" and v2[0]:
        closed.append(params.get("sessionId"))
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "auth/status" and v2[0]:
        send({"jsonrpc": "2.0", "id": rid, "result": {"state": "authenticated",
                                                      "accounts": [{"label": "Fake Pro", "active": True}]}})
    elif method == "quota/status" and v2[0]:
        send({"jsonrpc": "2.0", "id": rid, "result": {"pools": [{"poolId": "p", "label": "Fake", "meters": [
            {"meterId": "5h", "window": "PT5H", "usedPercent": 42, "status": "ok"},
            {"meterId": "week", "window": "P7D", "usedPercent": 85, "status": "warning"}]}]}})
    elif method == "auth/logout" and v2[0]:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
        send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {"state": "unauthenticated", "accounts": []}})
    elif method == "auth/login" and v2[0]:
        signed_in[0] = params.get("methodId") == "fake-login"
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/set_title" and v2[0]:
        title = params["title"].strip()
        update(params["sessionId"], {"sessionUpdate": "session_info_update", "title": title})
        send({"jsonrpc": "2.0", "id": rid, "result": {"title": title}})
    elif method == "session/new":
        started_in[0] = params.get("cwd", "")
        result = {"sessionId": SESSION}
        if v2[0]:
            result.update(offered())
        send({"jsonrpc": "2.0", "id": rid, "result": result})
    elif method == "session/set_config_option" and v2[0]:
        if params.get("configId") not in config:
            send({"jsonrpc": "2.0", "id": rid, "error": {"code": -32602, "message": "unknown option"}})
        else:
            config[params["configId"]] = params["value"]
            send({"jsonrpc": "2.0", "id": rid, "result": {"configOptions": offered()["configOptions"]}})
    elif method == "session/fork":
        at = params.get("cursorId")
        forked = "fork-of-" + params["sessionId"] + (f"-at-{at.replace(':', '-')}" if at else "")
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": forked}})
    elif method == "session/load" and not v2[0]:
        replay(params["sessionId"])
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/resume" and v2[0]:
        session = params["sessionId"]
        if params.get("replayFrom"):
            replay(session)
            update(session, {"sessionUpdate": "replay_complete"})
        # Its state now, after the replay.
        state(session, "idle")
        send({"jsonrpc": "2.0", "id": rid, "result": offered()})
    elif method == "session/prompt":
        text = "".join(p.get("text", "") for p in params.get("prompt", []))
        last_prompt[0] = params.get("prompt", [])
        last_key[0] = params.get("idempotencyKey")
        threading.Thread(target=prompt, args=(rid, params["sessionId"], text), daemon=True).start()
    elif method == "terminal/cancel":
        stopped.add(params.get("terminalId"))
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "tool_call/cancel":
        stopped.add(params.get("toolCallId"))
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/cancel" and params.get("sessionId", "").startswith("child-"):
        # A subagent alone.
        stopped.add(params["sessionId"])
    elif method == "session/cancel":
        cancelled.set()
        if v2[0]:
            withdraw_all()
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})

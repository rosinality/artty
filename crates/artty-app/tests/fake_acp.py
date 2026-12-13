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
  pid        answers "pid: PID", its process's
  later      answers "echo: later", two seconds after "echo: "
  ask        (v2) asks a question (a form: "Which color?"), answers
             "answered: CONTENT" or "no answer: ACTION"
  delegate   (v2) starts a subagent, whose own session goes idle mid-turn,
             then answers "delegated"
  else       answers "echo: TEXT"
A loaded (v1) or resumed (v2) conversation is replayed first, as the real
ones do; a forked one (session/fork) isn't: it's a new conversation,
"fork-of-ID".

v2 as awkwardly as it may be: a turn's `running` comes before the prompt's
answer, its `idle` is said twice, and a resume's current state follows its
replay.
"""

import json
import os
import subprocess
import sys
import threading
import time

lock = threading.Lock()
answers = {}
cancelled = threading.Event()
next_id = [1000]
v2 = [False]
SESSION = "fake-acp-session"


def send(msg):
    with lock:
        sys.stdout.write(json.dumps(msg) + "\n")
        sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def say(session, text, message):
    update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}, "messageId": message})


def state(session, now, stop=None):
    body = {"sessionUpdate": "state_update", "state": now}
    if stop is not None:
        body["stopReason"] = stop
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
    if v2[0]:
        # Running before the answer, which says only that it went in.
        state(session, "running")
        update(session, {"sessionUpdate": "user_message", "messageId": "u-" + str(rid),
                         "content": [{"type": "text", "text": text}]})
        send({"jsonrpc": "2.0", "id": rid, "result": {"messageId": "u-" + str(rid)}})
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
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed"})
            say(session, "edited", "m-edit")
        else:
            update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "failed"})
            say(session, "not allowed", "m-edit")
    elif text == "slow":
        while not cancelled.wait(0.2):
            say(session, ".", "m-slow")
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
    elif text == "which":
        say(session, "session: " + session, "m-which")
    elif text == "pid":
        say(session, "pid: " + str(os.getpid()), "m-pid")
    elif text == "later":
        # A turn that outlasts a server handing over to a new build.
        say(session, "echo: ", "m-later")
        time.sleep(2)
        say(session, "later", "m-later")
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
    elif text == "delegate":
        child = "child-of-" + session
        update(session, {"sessionUpdate": "subagent_update", "sessionId": child, "title": "Helper"})
        update(child, {"sessionUpdate": "agent_message_chunk", "messageId": "c1",
                       "content": {"type": "text", "text": "the child's own words"}})
        # The child's idle: not this turn's.
        state(child, "idle", "end_turn")
        time.sleep(0.3)
        say(session, "delegated", "m-delegate")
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
    if not v2[0]:
        update(session, {"sessionUpdate": "usage_update", "used": 1, "size": 2, "cost": {"amount": 0, "currency": "USD"}})
    end(rid, session, "end_turn")


def replay(session):
    """The conversation so far, as resuming it replays it."""
    if v2[0]:
        update(session, {"sessionUpdate": "user_message", "messageId": "u-old",
                         "content": [{"type": "text", "text": "an old message"}]})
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
    if method == "initialize":
        if params.get("protocolVersion", 1) >= 2:
            v2[0] = True
            send({"jsonrpc": "2.0", "id": rid, "result": {
                "protocolVersion": 2, "info": {"name": "fake", "version": "0"},
                "capabilities": {"session": {}}}})
        else:
            send({"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
        # (As the real one: the account's status, not for showing.)
        send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {"state": "authenticated"}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": SESSION}})
    elif method == "session/fork":
        send({"jsonrpc": "2.0", "id": rid, "result": {"sessionId": "fork-of-" + params["sessionId"]}})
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
        send({"jsonrpc": "2.0", "id": rid, "result": {}})
    elif method == "session/prompt":
        text = "".join(p.get("text", "") for p in params.get("prompt", []))
        threading.Thread(target=prompt, args=(rid, params["sessionId"], text), daemon=True).start()
    elif method == "session/cancel":
        cancelled.set()
        if v2[0]:
            withdraw_all()
    elif rid is not None:
        send({"jsonrpc": "2.0", "id": rid, "result": {}})

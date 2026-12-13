# artty-code

Agents' conversations shown as conversations: what each agent was asked
and said, its tools' use as cards, its edits as diffs, its permission
requests as buttons. A second app of the artty server, beside artty's
own. Agents run in their own harness (Claude Code, Codex, Gemini CLI),
through their Agent Client Protocol adapters; artty-code runs no model and
no harness of its own.

Status: a design and a skeleton (`crates/artty-code`, and the shapes in
`artty_core::conversation`). Nothing works yet.

## What's there already

Most of the hard part exists, as `artty acp` (`crates/artty-app/src/acp_host.rs`):

- It runs an agent through its ACP adapter (configured under `[acp]`), in
  a tab of its own, and draws the conversation as text in that tab.
- It tells the server what the agent's hooks would (`Request::Status`),
  so Needs you, threads, asks and notifications work as for any agent. Its
  permission requests go to the server (`Request::Approve`) and are
  answered from Needs you.
- `--resume` and `--fork` carry on a conversation, and ^T hands it to the
  agent's terminal UI (`claude --resume`) in the same tab and back: one of
  the two at a time, never both.
- `artty new --agent claude-acp` starts one, and a restored or woken tab
  runs it again on the same conversation.

What's missing is everything an app needs to show it as more than text:
the conversation as data, kept by the server and sent to apps; input from
an app; and a window that shows it.

## Principles

1. **The agent's harness, as it is.** Its tools, settings, CLAUDE.md,
   skills, hooks, subagents and workflows stay the agent's. artty-code
   shows what the adapter reports and asks only what the adapter takes.
2. **No workflow of artty's.** No worktree per task, no branch or PR flow,
   no task board to fill in, no permission mode set for you. A
   conversation runs in the directory you start it in. A worktree is
   there if you ask for one (`artty new --worktree`), as now.
3. **Nothing emulated.** Settings (model, mode, effort, ultracode) are the
   ones the agent offers (`configOptions`), shown as it offers them. A
   permission mode the agent doesn't enforce isn't shown. A feature the
   adapter doesn't report isn't faked from output; it's left out, and the
   terminal UI (^T) is one key away.
4. **A conversation is a pane.** It lives in the server like a terminal,
   outlives windows, sleeps, wakes, restores after a reboot, runs on
   another machine over ssh, and is found by search and Sessions like any
   tab. artty-code is a way of looking at it, not a place it lives.
5. **One writer.** The adapter or the terminal UI, never both on one
   conversation.

From the apps this follows, and leaves behind:

| | Take | Leave |
|---|---|---|
| T3 Code | Server owns the agents; apps are views. Capabilities decide the UI ("never emulate missing permission modes"). A turn ending apart from its effects settling. | Full access by default. One-button commit, push and PR. |
| Orca | State shown on each row; a Needs you board; restart in place. | A worktree per task as the unit. Autonomy flags by default. |

## Shape

```
 artty-code (GPUI)          artty (GPUI)        phone, artty attach
        │  conversation.1         │  frames            │  frames
        └──────────────┬──────────┴────────────────────┘
                 artty-server
     keeps each pane's Updates (seq), passes Input on
                       │ control socket
      artty acp, in the agent's pane (a PTY, as now)
     ACP client: turns session/update into Updates,
         Input into session/prompt, cancel, …
                       │ JSON-RPC over stdio
     an adapter: claude-agent-acp (others later)
                       │
          the agent's own harness and transcripts
```

The ACP client stays where it is: `artty acp`, a program in a pane. That
pane keeps drawing the conversation as text, so artty's windows, the phone
and `artty attach` show it as today with nothing new. Beside that it
sends the server the conversation as data, which artty-code reads.

Why not move the ACP client into the server? Because everything that makes
a pane durable (restore, sleep and wake, a new build taking over the
server, other machines over ssh) already works for a program in a pane,
and would all need doing again for an adapter process the server owns. It
remains possible later, behind the same `conversation.1` messages; nothing
the apps see would change.

### Up: the conversation as data

- **Host to server.** A new control request, `Request::Conversation { tab,
  updates }`, beside `Status`, sent the way `Status` is now (`reporter()`:
  one request per send, off the host's main loop). One request per
  adapter message would be too many while text streams, so the reporter
  sends what gathered since its last send, chunks to one item joined. The
  host numbers nothing; the server gives each update its `seq`.
- **Server.** Per pane, the updates in order, in memory, capped like
  threads are. Not written to disk: after a restart the host resumes the
  conversation and the adapter replays it (`session/resume` with
  `replayFrom`, ending in `Replayed`), which rebuilds it.
- **A replay starts over.** When the host (re)starts a conversation, the
  server drops that pane's updates and starts a new run of `seq`s (an
  epoch beside them); an app holding a `seq` of an older epoch asks again
  from the start. A sleeping pane keeps its updates and is shown as it
  was, read-only, until woken.
- **Server to apps.** A protocol extension kind, `conversation.1`
  (`ServerExtension`, frozen once released): an app that lists it gets a
  pane's updates after a `seq` it names, then the rest as they come.
  Builds that don't list it see nothing new.

The shapes are in `artty_core::conversation`: `Update { seq, session,
change }`, with items (user, agent, thought, tool, plan, permission,
notice) put by id and replaced by id, chunks added to them, and the
conversation's state (`Running`, `NeedsYou`, `Idle { stop }`, `Unknown`).
Subagents are conversations of their own (`Started { parent }`), and a
tool call names the child it started.

### Down: input from an app

`ClientMessage::Extension` of `conversation.1` carries an `Input` for a
pane: `Send`, `Cancel`, `Decide`, `SetOption`, `HandOff`. The server passes
it to the pane's host (how is to be settled: a socket the host listens
on, or an answer to a request the host keeps open). Until that's there, `Send` can be a paste and
`Cancel` an Esc into the pane, which the host already takes.

Permission requests keep the path they have: `Request::Approve` into
Needs you, decided there, in artty or artty-code alike.

### ACP v1 to v2

`artty acp` speaks v1 (`protocolVersion: 1`, `session/load`). For v2:

- `initialize` asks for 2 and takes 1 if that's what comes back; Gemini
  may stay on v1 for a while.
- `session/resume` with `replayFrom` instead of `session/load`.
- `state_update` (`running`, `requires_action`, `idle` with `stopReason`)
  for State, instead of inferring it from the prompt's answer.
- `subagent_update`, `session_message` for subagents' conversations.
- `plan_update`, `git_patch` diffs, the `background` list, `tool_call/cancel`.
- `idempotencyKey` on `session/prompt`, so a message resent after a
  dropped connection isn't sent twice.
- `configOptions` for model and mode (`set_mode` is gone).

JSON-RPC stays hand-written over `serde_json`, as now: the host is threads
and blocking reads, and the server has no async runtime. The
`agent-client-protocol-schema` types can replace the hand-read JSON where
that helps.

The adapter is pinned already (`acp` in `artty-core`'s config defaults:
`claude-agent-acp@0.109.0`, Claude only; the server runs `artty acp` for
`claude` alone). Keep pinning, since v2 is a preview and the adapters
follow the CLIs closely; adding Codex or Gemini is an entry there and a
test.

### What the adapters don't tell

From `claude-agent-acp` (read at `c0afbf7`, 2026-12-12):

- **Workflows** come as one tool card with a progress snapshot (phases,
  each agent's state, tokens, last tool), not as conversations. Shown as
  that card; ^T for more.
- **Messages from other sessions** (Claude Code's peer messages) start a
  turn of the agent's own whose cause isn't shown, live or replayed. The
  server can name it from the transcript (`~/.claude/projects`, which
  artty reads already: those messages are kept there with their origin).
  Messages artty itself carries (`artty ask`) are shown with who sent them.
- **Steering** a turn under way isn't settled in v2: `Send` while running
  is held for the turn's end unless the agent says otherwise.

## The app

One window, three parts:

- **Conversations**, from every connected server, by what they're doing:
  needs you, working, done, idle. Each with its directory and agent.
- **A conversation**: messages as markdown, tools as cards that open,
  edits as diffs per turn, permission requests and questions answered in
  place, subagents as conversations of their own under their parent, a
  box to write in (Enter sends, Esc stops), the agent's settings as it
  offers them.
- **Its terminal**: the same pane in artty, a key away, for ^T and
  anything the conversation doesn't show.

Starting one: a directory and an agent, nothing else asked. Its panes
are artty's (`artty new --agent claude-acp`), so artty shows them too.

## Order

1. Conversation updates from host to server to app, read-only: Claude
   over v1 as `artty acp` speaks it now, shown as a list of messages and
   tool titles in artty-code. Tests: the host's translation from recorded
   adapter output; the server's keeping and replay by `seq`. The
   extension kind stays unreleased (a build-local name) until step 3 has
   mapped v2 onto it: once released, `conversation.1` is frozen.
2. Input: `Send`, `Cancel`, `HandOff`, and permission requests answered in
   the conversation.
3. ACP v2 in `artty acp`: resume with replay, `state_update`, subagents.
4. The conversation done properly: markdown, tool cards, diffs per turn,
   plans, settings.
5. Conversations from every server, Needs you, notifications.
6. Codex and Gemini adapters, as they speak v2.

UI pieces artty-code would share with artty (markdown, colors, the
terminal view, the server connection, `app_state`'s attach) are modules of
artty's binary now. They move to a library crate when artty-code first
needs each, not before.

## Open

- **Its own app, or a pane kind in artty?** As designed, artty-code is a
  separate app. The same conversation view could instead be a way artty
  shows an `artty acp` pane (a toggle, like the thread panel), with no
  second app at all. That would reuse every window, tab and setting
  artty has. Worth deciding before step 4.
- **Where the ACP client lives**, above: in the pane (as designed), or in
  the server.

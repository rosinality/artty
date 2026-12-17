# Conversation panes

Agents' conversations shown as conversations: what each agent was asked
and said, its tools' use as cards, its edits as diffs, its permission
requests as buttons. Shown by artty itself, in a conversation pane (see
"Decided: a view in artty"). Agents run in their own harness (Claude Code,
Codex, Gemini CLI), through their Agent Client Protocol adapters; artty
runs no model and no harness of its own.

Status: conversation panes run by the server (`artty-server`'s
`conversations`), the ACP client in `crates/artty-acp`, the shapes in
`artty_core::conversation`, and the view in
`crates/artty-app/src/conversation_view/`. This began as the design of a
second app, artty-code; that app was built as far as a window of
conversations, then removed once artty's own view did more (see the end).
The sections up to Order are the design as first written.

## What's there already

`artty acp` runs an agent through its ACP adapter, in a tab of its own,
and draws the conversation as text in that tab. It tells the server
what the agent's hooks would, so Needs you, threads, asks and
notifications work as for any agent; its permission requests are answered
from Needs you; `--resume` and `--fork` carry on a conversation; and ^T
hands it to the agent's terminal UI (`claude --resume`) in the same tab and
back, one of the two at a time.

Its protocol half is `artty-acp` now, apart from the tab:

- `Adapter`: the adapter's process, JSON-RPC lines in and out.
- `Conversation`: what the messages mean. It does no I/O: its owner hands
  it what the adapter sent and what the user did, and takes back what to
  send the adapter and what happened (`Event`s: a prompt sent, a chunk of
  the reply, a tool done, a permission request, the turn's end, …). The
  tab (`crates/artty-app/src/acp_host.rs`) is one owner; the server is to
  be the other.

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
   conversation; the server decides which.

From the apps this follows, and leaves behind:

| | Take | Leave |
|---|---|---|
| T3 Code | Server owns the agents; apps are views. Capabilities decide the UI ("never emulate missing permission modes"). A turn ending apart from its effects settling. | Full access by default. One-button commit, push and PR. |
| Orca | State shown on each row; a Needs you board; restart in place. | A worktree per task as the unit. Autonomy flags by default. |

## Shape

```
 artty-code (GPUI)        artty (GPUI)          phone, artty attach
      │ conversation.1        │ frames                 │ frames
      └───────────────┬───────┴────────────────────────┘
                 artty-server
   a conversation pane: an artty_acp::Conversation, its updates
   kept by seq, and a terminal drawn from them (for frames)
                      │ JSON-RPC over the adapter's stdio
       an adapter: claude-agent-acp (others later)
                      │
          the agent's own harness and transcripts
```

The server owns the adapter as it owns a shell: a conversation pane is a
pane whose program is an adapter, not a PTY. (This section is where it's
going; what's there so far is under Order, step 2: the tab still reports
to the server on its socket, as `artty acp` does.) Updates go from the adapter
into the pane's log in one step; permission requests reach Needs you
without a round trip; the server alone decides whether the adapter or the
agent's terminal UI has the conversation.

### A conversation pane in the server

- **Its loop.** The server's loop is one thread fed by readers. An
  adapter's reader is one more (`Adapter::start` delivers each message from
  a thread of its own). The pane's `Conversation` takes the message; the
  server writes what it returns to the adapter and keeps its events. No
  async runtime.
- **Its log.** Per pane, the conversation's updates in order
  (`artty_core::conversation::Update`, each given a `seq`), in memory,
  capped like threads are. Not written to disk: on a start the adapter
  replays the conversation (`session/resume` with `replayFrom` in v2,
  ending in `Replayed`), which rebuilds it.
- **A replay starts over.** When the adapter (re)starts, the server drops
  the pane's updates and starts a new run of `seq`s (an epoch beside them);
  an app holding a `seq` of an older epoch asks again from the start.
- **Its terminal.** Apps that show frames (artty's windows, the phone,
  `artty attach`) need something to show. The server draws the
  conversation as text into an artty-vt terminal of the pane's, as `artty
  acp` draws it into its tab now, and sends that terminal's frames as for
  any pane. Typing in it works as `artty acp`'s keys do now (Enter sends,
  Esc interrupts, y / n answers).
- **Status, threads, asks.** What `artty acp` tells the server
  (`Request::Status` with hook events, `Request::Approve`) the server tells
  itself, from the same `Event`s.
- **Its adapter's limits.** It's a Node process, now the server's child: a
  line too long is to be dropped (`Adapter` has no cap yet), and an adapter that stops answering is
  stopped and started again on the conversation, rather than holding up
  the loop.

### Durable, as panes are

- **Restore after a reboot or crash.** The pane's saved state names its
  agent and conversation; the server starts the adapter on it again
  (resume). A crash ends adapters as it ends shells today, and both come
  back the same way.
- **Sleep and wake.** Asleep: the adapter is stopped, the log and terminal
  kept and shown read-only. Woken: started again on the conversation.
- **A new build taking over.** The server `exec`s the new build, and
  descriptors survive it (`handover.rs`). The adapter's stdin and stdout
  are kept across it as PTYs are, its reader stopped at a line's end. The
  handover header gets a kind of pane beside `HandedPane`: the adapter's
  pid and descriptors, and the `Conversation`'s state (session id, the
  next request id and what each request waiting for an answer was, the
  permission request waiting, the queue). The header version goes up.
- **Other machines.** The server there runs the adapter there.

### ^T, the terminal UI

The server swaps what has the pane: it stops the adapter and runs the
agent's terminal UI (`claude --resume <id>`) in a PTY in the same pane;
when that ends, it starts the adapter again on the conversation. One at a
time, decided in one place.

### To apps, and back

- **Down.** A protocol extension kind, `conversation.1`
  (`ServerExtension`, frozen once released): an app that lists it gets a
  pane's updates after a `seq` (and epoch) it names, then the rest as they
  come. Builds that don't list it see the pane's terminal, nothing else.
- **Up.** `ClientMessage::Extension` of `conversation.1` carries an
  `Input` for the pane: `Send`, `Cancel`, `Decide`, `Answer`,
  `SetOption`, `HandOff`. The server hands it to the pane's
  `Conversation`.
- The shapes are in `artty_core::conversation`: `Update { seq, session,
  change }`, with items (user, agent, thought, tool, plan, permission,
  question, notice) put and replaced by id, chunks added to them, and the
  conversation's state (`Running`, `NeedsYou`, `Idle { stop }`,
  `Unknown`). Subagents are conversations of their own (`Started {
  parent }`), and a tool call names the child it started. `Conversation`'s
  `Event`s are the source; they grow to carry what these need.

### ACP v1 to v2

`Conversation` speaks v1 (`protocolVersion: 1`, `session/load`). For v2:

- `initialize` asks for 2 and takes 1 if that's what comes back; Gemini
  may stay on v1 for a while.
- `session/resume` with `replayFrom` instead of `session/load`.
- `state_update` (`running`, `requires_action`, `idle` with `stopReason`)
  for State, instead of inferring it from the prompt's answer.
- `subagent_update`, `session_message` for subagents' conversations.
- `plan_update`, `git_patch` diffs, the `background` list, `tool_call/cancel`.
- `idempotencyKey` on `session/prompt`, so a message resent after a
  dropped connection or a handover isn't sent twice.
- `configOptions` for model and mode (`set_mode` is gone).

JSON-RPC stays hand-written over `serde_json`: the server has no async
runtime, and `Conversation` is easier to hand over as plain state. The
`agent-client-protocol-schema` types can replace the hand-read JSON where
that helps.

The adapter is pinned (`acp` in `artty-core`'s config defaults:
`claude-agent-acp@0.109.0`, Claude only). Keep pinning, since v2 is a
preview and the adapters follow the CLIs closely; adding Codex or Gemini
is an entry there and a test.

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

1. ~~The ACP client apart from the tab (`artty-acp`), `artty acp` on it.~~
2. ~~A conversation pane in the server, behind `acp-in-server`.~~ What's
   there:
   - `artty-acp::tab` is the tab, for any terminal: `artty acp` runs it
     on its own terminal, the server on a pane's (`Session::remote`, no
     PTY), in a thread of its own (`artty-server/src/conversations.rs`).
   - Any `artty acp …` command a pane would run is run that way: `artty
     new --agent claude-acp`, `--fork`, a task (`headless-tasks`), and
     the agent's resume command on restore and wake.
   - It still tells the server what happens on the server's socket, as
     `artty acp` does (`Request::Status`, `Request::Approve`): the
     handlers are unchanged. Telling it in-process comes with step 4.
   - ^T runs the terminal UI on a PTY of its own, bridged to the pane.
   - Sleep stops the adapter (`Session::on_end`); waking resumes it.
   - The adapter runs in a process group of its own (only here: `artty
     acp`'s stays in its terminal's group, which ends with it). Stopped,
     its stdin is closed, then what's left of the group killed; its pane
     ending signals the group at once (the server may exit right after,
     its last pane closed). ^T's terminal UI is hung up with its pane.
   - The adapter gets the pane's environment, `artty` first on its PATH,
     and what a terminal would give it (TERM, the locale).
   - `tests/acp.rs` and `tests/acp_in_server.rs` run the same cases
     (`tests/acp/cases.rs`) on both.
3. Its life as a pane:
   - ~~Carried across a new build taking over.~~ The tab stops where it
     can be carried on from (`Input::Freeze`: the adapter's reader at a
     line's end, everything it had read done, its reports to the server
     written), and the header carries its `tab::State` (the
     `Conversation`, serialized; the adapter's pid and descriptors, kept
     open; what was read past the last line) and its terminal's snapshot,
     as `conversations`, which older builds pass over. The new build
     adopts the adapter and carries on: a turn under way finishes, a
     permission request waiting is put to it again. One that can't be
     stopped (in ^T, its adapter failed) is resumed instead, its adapter's
     group ended first (`ended`). A hand-over called off thaws them.
   - ~~A crash.~~ The adapter's group is led by `artty acp-guard`, which
     runs the adapter and, when the adapter ends or the server goes (it's
     handed to another parent: a takeover keeps the server's pid), ends
     the rest of the group, as a PTY hanging up ends a terminal's.
   - ~~`acp-in-server` on by default.~~ Smoke-tested first with the real
     `claude-agent-acp` (0.109.0): a conversation started, answered, carried
     across a takeover (the same adapter processes after it, the
     conversation remembered), and nothing left once the server stopped.
   - `artty acp` stays, for `acp-in-server = false`.
4. ~~The conversation down to apps, read-only, and artty-code showing
   it.~~ What's there:
   - The tab tells its conversation as changes
     (`artty_core::conversation::Change`: items put by id, chunks, state,
     title, its end), to the server's inbox, in-process.
   - The server keeps each conversation pane's as it stands
     (`conversation::Shown`, chunks folded in: no log grows), carried
     across a takeover with the pane.
   - The extension is a draft, `conversations.draft`: an app asks for it
     by name (it's not in `ServerExtension::KINDS`, so artty isn't sent
     it), says `Watch`, and is sent each conversation whole, then its
     changes (`Changed`). It becomes `conversation.1`, frozen, once step
     5 has mapped v2 onto it.
   - artty-code connects to this Mac's server (or `ARTTY_SOCKET`'s),
     and shows the conversations by what they're doing and the chosen
     one's messages, tool calls, permission requests and notices.
   - Not yet: status and permission requests still go to the server by
     its socket (as `artty acp`'s do); a conversation resumed shows from
     where it was resumed (its replay isn't kept: v2's is, step 5);
     permission requests' options aren't sent.
5. ~~ACP v2 in `Conversation`.~~ Beside v1, as `acp-version` asks (2
   by default; 1 if v2, a preview, misbehaves); an adapter answering v1,
   or refusing v2, gets v1. The tab's banner says which it speaks.
   What's there:
   - A turn's end is its state going `idle` (a repeat ends nothing; its
     `stopReason`: `end_turn`, `cancelled`, `error`), and the agent's own
     turns are its state going `running`: v1's guesses (speaking while
     idle; its cost) only on v1. The prompt's answer says it went in.
   - Resuming is `session/resume` from the start: the replay (and v1's
     `session/load`'s) is told as data (`Event::Replay`), not drawn or
     reported again, so apps get a resumed conversation's history. Each
     start tells the conversation again from nothing (`Started` clears
     it). The state that follows a replay says whether it's mid-turn.
   - Permission requests in v2's shape (`title`, `subject`), several at
     once, and withdrawn by the agent (`$/cancel_request`): on cancel the
     agent withdraws what it no longer needs.
   - The mode and model as config options (`type: "id"`).
   - Plans (`plan`, `plan_update`), and subagents (`subagent_update`) as
     items; a subagent's own session is kept apart (its updates don't
     touch this conversation's turn). Its conversation isn't shown yet.
   - Items are keyed by the agent's ids where it has them; a tool call's
     updates are merged (what one leaves out stays).
   - The fake adapter speaks both, awkwardly (`running` before the
     answer, `idle` twice, a child's `idle` mid-turn, the state after a
     replay): `tests/acp.rs` runs v1, `tests/acp_in_server.rs` v2.
   - The real `claude-agent-acp`, pinned to 0.117.1, on v2: a turn, a
     restart (its history replayed to artty-code), a takeover (the same
     adapter after it, the conversation remembered).
   - Not done: idempotency keys (nothing resends a prompt); a real
     permission request on v2 (the account's settings allowed every tool
     asked for); subagents' own conversations.
6. Input from apps; the conversation done properly; conversations from
   every server, Needs you, notifications. In rounds:
   - ~~Input, and markdown.~~ An app sends `ToServer::Input` for a pane
     (`Send`, `Cancel`, `Decide` by an option's id, `SetOption`); the
     server hands it to the pane's tab, which does it as if typed there
     (so its thread, asks and Needs you follow as for any turn; a request
     answered in the app dismisses its card in artty). Permission
     requests carry their options (`Choice`). The markdown view and its
     code colors moved to `artty-ui`, which artty and artty-code share.
     artty-code: a box to write in (Enter sends, Shift-Enter a new line,
     Esc or Stop stops the turn; input methods through GPUI's input
     handler, as artty's own box), permission requests answered with
     their options' buttons, agents' messages as markdown.
   - Next: tool cards that open (their input, output, diffs), settings
     (model, mode) as the agent offers them, questions; conversations from
     every server artty reaches; Needs you and notifications in
     artty-code; subagents' conversations.
7. Codex and Gemini adapters, as they speak v2. (New sessions, below,
   offer Codex as a conversation, its adapter's start checked; Antigravity
   in its terminal UI till its adapter's been tried.)

UI pieces artty-code would share with artty (markdown, colors, the
terminal view, the server connection, `app_state`'s attach) are modules of
artty's binary now. They move to a library crate when artty-code first
needs each, not before.

## Decided: a view in artty

A conversation pane shows its conversation in artty itself, in place of
its terminal (`crates/artty-app/src/conversation_view/`): in tabs,
splits and workspaces beside terminals, on any server artty reaches, with
artty's sidebar, Needs you and notifications. ⇧⌘V (or the pane header's
button) shows its terminal instead, and back. artty asks each server for
conversations (`extension::CONVERSATIONS`) and keeps them by pane
(`Shared::conversations`, ids tagged by server); what's typed in the pane
goes to the window's input handler, then to its draft; what's sent goes to
its server (`app_state::conversation_input`).

### Questions

The agent's questions (v2 `elicitation/create`: Claude Code's
AskUserQuestion, MCP servers' forms and pages) are shown and answered in
the conversation view. The server route says it shows forms and pages (the
adapter leaves AskUserQuestion out otherwise); `artty acp` in a terminal
doesn't. A form is read into fields (`conversation::Field`: text, a choice
of one or several with their descriptions, a number, yes or no; titles,
descriptions, defaults, required), in the order the agent wrote them; one
that can't be shown is refused (`-32602`), not answered for the user.
Answered with Submit (its fields' values), Decline or Dismiss; a page is
opened (its host shown first) on consent, and its `elicitation/complete`
noted. A question the agent withdraws (`$/cancel_request`) is dismissed.
The pane's terminal shows the question and points to the view, and the
pane waits in Needs you ("Asks: …").

### Tool calls

A tool call is a row (its title; what it was given, in short: its command,
its file; its edits' size, `+a −b`; its command's exit; Stop, if it can
be stopped alone) that opens to its content: its edits as diffs (v2's
`git_patch`, or v1's text before and after; git's headers left out), what
it said, and its command's output as the agent's terminal showed it
(escape sequences left out, a carriage return's progress bar at its last
state, the last lines kept). An edit starts open, as Claude Code's own UI
shows it, its diff's first 12 lines shown and the rest a click away; a
command at work shows its last line. Calls one after another that ended
and say little alone (reads, searches, commands, fetches; not edits,
subagents, or one at work) are one row, as Claude Code shows them: "Read
3 files, searched for 1 pattern, ran 2 shell commands", how many failed
(or exited other than 0) beside it; it opens to the calls, the agent's
reasoning between them included. Their rows are kept in the list (a
closed run's drawn as nothing), so opening one measures them again. The data: a tool call's
`content` (v1 and v2 shapes, and `tool_call_content_chunk`), the agent's
terminals (`terminal_update`, `terminal_output_chunk`, base64, a character
split between chunks put together), linked to the tool call that shows
them (either may come first), their output sent to apps as it's added
(`Change::Output`) and kept to its last 64 KB. Stop sends
`tool_call/cancel` or `terminal/cancel`, for what said it can be stopped
(`capabilities.cancel`).

### Subagents

A subagent is a row (its title, what it was asked to do, its state; Stop,
if it can be stopped alone) that opens to its own conversation, shown as
its parent's is (indented, under a line), its tool calls opening as
theirs do; at work and closed, its last line. The data: `subagent_update`
(title, description, its state, `capabilities.cancel`: what it leaves out
stays as it was), and the updates of a known subagent's own session (its
messages, tool calls and their terminals, plans, its own state, and
`session_message`: the task it was given, its report), as
`Event::Child`, told through that child's own `Told`, as
`Change::Child`, kept within its parent's conversation
(`Shown::children`, carried across a takeover with it). A session not
known as a subagent's isn't this conversation's. A resume's replay knows
the resumed session's id before the adapter says it, so a subagent's
replayed updates go to it. Stop sends the subagent's own `session/cancel`;
Stop on a tool call in its conversation, `tool_call/cancel` or
`terminal/cancel` in its session. A subagent's permission requests and
questions are shown in its parent's conversation, where they're answered.

### Settings and commands

The agent's settings (its config options: model, mode, effort, fast, …)
are a row of controls above the message box, shown as the agent offers
them and never invented: a select's value opens its list (grouped as the
agent groups it), a boolean is a toggle; the model's first, then its
settings, effort, mode, speed, the rest. Each setup answer, change answer
and `config_option_update` replaces the whole list (`Change::Options`,
kept in `Shown::options`, so a takeover and a resume carry it). A change
is sent as `session/set_config_option` with the option's own `type`
(`id` or `boolean`); one the agent doesn't offer isn't sent. Options of a
kind not known are left out (the agent keeps using them as they are).

The commands it takes (`availableCommands`, `available_commands_update`:
`Change::Commands`, `Shown::commands`) are offered as `/` is typed at the
message's start: those whose names start so, with what each does and its
input's hint; Tab or a click completes one. A command is sent as a
message (`/name input`), as ACP says.

### What the agent says beside its messages

- **Thoughts** (`agent_thought`, `agent_thought_chunk`): a Thinking row,
  its first line beside it, that opens to the whole. Replayed with the
  conversation; a subagent's, in its own.
- **Notices** (`notice`): a line, marked by its severity (a warning, an
  error, else a note), its description under it. Live only: not replayed.
- **Compactions** (`compaction_update`, `compaction_summary_chunk`): a row
  (compacting, compacted, failed) that opens to what was kept; status and
  summary patched as ACP says (a summary given whole replaces the streamed
  one).
- **Usage** (`usage_update`): on the settings row's right, the context
  used of its size and the cost; each field a patch (left out: kept;
  null: cleared). v1's `usage_update` still only ends the agent's own turn.
- **Background work** (`state_update`'s `background`): a chip, "N in the
  background", that opens to what each is (a tool call's title, a
  terminal's command, a subagent's title). Told when the list changes; a
  state update without it makes it not known (no chip), as ACP says.

### Titles, files, signing in

- **Titles.** A conversation pane renamed in artty (`artty rename`, or the
  tab's own rename) renames the agent's session too, by
  `session/set_title`, if the agent says it can be (`session.title`); the
  title it keeps comes back as the conversation's.
- **Files.** Files dropped on a conversation pane, or an image pasted into
  it, go with the next message (chips above the box, each to take off). On
  another machine, they're sent there first, as a drop on a terminal pane
  is. Each goes as an image (if the agent takes images, `prompt.image`; up
  to 5 MB) or as a `resource_link` to its file, which every ACP agent
  takes. A message is shown with its files' names after it.
- **Signing in.** A session refused for want of signing in (`-32000`,
  with `authMethods` offered) is a card of the ways offered, the pane
  waiting for you. The agent's own way (`agent`) is `auth/login`, then the
  session opened again. A terminal's (`terminal`, as Claude's are) runs the
  adapter with its arguments in a pane below, for you to sign in there
  (what it's run with shown on the card first; the agent's variables that
  would change how programs are found, loaded or trusted, as `PATH`,
  `LD_*`, `NODE_OPTIONS` or a proxy, not set); then "start again" starts
  the adapter again and opens the session, as ACP asks (the adapter running
  may not see the new sign-in). Ways of a kind not known are left out.
- **Plans withdrawn** (`plan_removed`): the plan's row becomes "(plan
  withdrawn)"; one not known, nothing.

Not yet: a subagent's own notices, compactions and usage (its thoughts are
shown); `idempotencyKey` on `session/prompt`; `session/list`, `delete`,
`close`; `auth/logout`, `auth/status`, quotas; `cursor_update`; a pasted
image's file is left in the temporary directory.

### Polish: long things, and where things are

- **Long lines.** Messages, thoughts, plans, notices, diffs and output wrap
  (an unbroken token too); a row's one line ends in "…". (GPUI kept a
  row's text measured before its width was known, so it was clipped
  mid-letter: patched in `vendor/gpui`, see its `ARTTY.md`.)
- **Rows say each thing once.** A tool call's title with a path in it,
  shortened from home; what it was given beside it only if the title
  doesn't say it; a diff's file only if the row doesn't name it; a long
  command opened as `$ …`, its output under it.
- **Plans** are a card: "Plan · N of M done", each entry by its state.
- **The composer.** Files attached sit in the box; lists open over it (the
  commands matching, a setting's values); under it, the agent's settings
  at the left, its work in the background and what the conversation uses
  at the right. A long draft scrolls.
- **Following.** At its end, a conversation follows what comes; scrolled up
  to read, it stays, till it's scrolled back to its end (or a message is
  sent).
- `fake_acp.py`'s `long` (and `long md`) fill a conversation with
  everything at its longest, for looking at it; `ARTTY_OPEN_INACTIVE=1`
  opens artty without taking the keyboard, for a scripted look.

### Polish: states, keys, light

- **Starting, and ready.** Before anything's said, the conversation says
  what's going on, centered: "Starting claude…" while its adapter sets up
  (the pane told to artty at once as the agent's, "starting…", at work so
  asks wait), then "claude is ready" with how it's used (⏎, ⇧⏎, `/` and
  how many commands, dropping files, ⇧⌘V). Ended, it's its terminal (what
  went wrong, kept there to read).
- **Keys** (the box keeps its own): ⌘↑ and ⌘↓ go to your message before or
  after (past the last, to the end, following it again), as ⌘↑ goes to the
  prompt before in a terminal; Page Up and Page Down a page; ↑ in an empty
  box brings back your last message.
- **Light themes.** Every color the view uses is one `chrome::ui` turns
  over for a light theme (its lists' panels, a diff's `@@`).
- Cards in "Needs you" show a reply's words, not its markdown.
- `ARTTY_OPEN_INACTIVE=1` (for a scripted look): artty an accessory app
  (GPUI patched, see `vendor/gpui/ARTTY.md`), never the active one, its
  window over the others, clicks passing through it.

### Account, quota, subagents deeper

- **Account and quota** (`auth/status`, `auth/status_update`;
  `quota/status`, `quota/status_update`, if advertised): the account's
  label (only its label: it goes to every app) and each quota meter's used
  share at the toolbar's right, a meter near its limit amber. The account
  opens to "Sign out" (`auth/logout`), which says it signs out every
  conversation of that agent's on its machine.
- **Signed out mid-conversation**: a message refused with `-32000` (or a
  turn ended so) is the sign-in card, as a session refused is.
- **`idempotencyKey`** on every v2 message (no path here sends one again
  yet: it's for when one does).
- **Stop reasons** in words (its length limit, its turn's limit of steps,
  it declined).
- **Subagents**: their notices, compactions and usage in their own
  conversations; their own subagents within them (however deep); their
  permission requests and questions said whose.
- A permission request for a command (`subject: command`) shows it; a tool
  call's files (`locations`) are listed, each opened by a click.

### Fork from a message

The agent announces cursors (draft: `cursor_update`): Claude's, before
each of the user's messages but the first, and after its last reply. Each
of those with `fork` is "⑂ Fork here" on its message, seen while it's
pointed at: a new conversation, in a new tab, with what was said up to
there (`session/fork` with `cursorId`; `artty new` takes it as
`--fork SESSION@CURSOR`). A live message's cursor names it by the id its
answer gives (`messageId`), so cursors told before that wait for it.

In the pane too: ⧉ Copy under a reply (its markdown) and on a message,
seen while it's pointed at; ⇧Tab cycles the agent's mode (its `mode`
setting), as in Claude Code; images pasted a day ago or more are cleared
from the temporary folder as artty starts.

A pane closing closes its session first (`session/close`, a baseline v2
method; waited for up to 2 s): the agent stops its work, its background
work and its subagents. A fork is resumed as it's made (v2), so its tab
shows what it has. ⇧Tab never goes on to `bypassPermissions` (picked from
the list only).

### At scale

A conversation's items are a list drawn only where it's in view
(GPUI's `list`): with 200 rounds of tool output, diffs and replies, the
app took about 715 MB and most of a frame building items no one saw;
now about 125 MB, and a reply streaming in costs 10–15% of a core (a
release build). Each pane's list keeps its rows' heights; the app notes
which items each change touched (`app_state::Touched`), and only those
are measured again (what's in view is each frame anyway). It follows its
end unless it's scrolled up (and stays put while what's in view
changes), and starts at its top when short.
`Shared::conversations` holds each conversation behind an `Rc`, so a
frame doesn't copy it. A reply's Copy and Fork here float over its top
right as it's pointed at, rather than keeping a row under every reply,
and are hidden (not only clear) otherwise, so nothing unseen takes a
click.

The state at the list's end has the last turn's times beside it. While
the agent works, it counts up once a second ("working… · 1m 05s"). Once
the turn ends, it shows how long the turn took and when it ended ("done ·
2m 13s · 14:32"), with the day too if that wasn't today. The server
stamps them by its own clock (`Change::Turn`, `Shown::turn`): a turn
starts when the conversation goes to work, and ends when it's between
turns again; a resume's replay starts none. They go only to apps that ask
for `conversation-turns.draft`, so an older app never gets a change it
can't read. `conversation-padding` (Settings › Agents, 14 points by
default) sets the space left and right of the messages and the box.
`conversation-font-family` (empty for the system's) and
`conversation-font-size` (13.5 by default, 9 to 24) set the panel's text.
Its other sizes (rows, labels, output) scale in proportion. Code,
commands and output are in `conversation-mono-font-family` (empty for the
terminal's `font-family`). A change measures every row
again. A
change re-measures the rows, as a new width would.

A thin scrollbar sits over the list's right edge. It is drawn from the
list's measured rows, so it's an estimate in a long conversation until
the rows beyond the 1500 px overdraw are measured. It can be dragged, or
pressed in its track to put the thumb there. A drag leaves the list
following its end only if it ends there. Text in your messages and the
agent's (plans written as markdown included) can be selected: drag
within a message, double-click for a word, triple-click for all of it.
⌘C copies a reply as it was written (its markdown). A press elsewhere in
the pane clears the selection. The box's caret, like the question
fields' and the Agents view's, is a bar drawn over the text where its
layout puts it, not a character in it.

### The box's keys

The box edits as macOS text fields do (`text_edit.rs`, shared with the
question fields).
- **Selecting:** ⇧ with any move selects, ⌘A selects all. Typing or
  pasting replaces what's selected, and ⌘X, ⌘C and ⌘V cut, copy and paste
  it.
- **Moving:** ⌥←/⌥→ by words, ⌘←/⌘→ (or Home/End, ^A/^E) to the line's
  ends, ↑/↓ between lines (keeping the column), ⇧⌘↑/⇧⌘↓ selecting to the
  start or end.
- **Deleting:** ⌥⌫ and ⌥⌦ delete a word, ⌘⌫ to the line's start, ^K to its
  end (at its end, the line break).
- **Undo:** ⌘Z undoes and ⇧⌘Z redoes, a run of typing at a time.

↑ on the first line goes back through the messages you sent in this
conversation (the session's own, newest first). ↓ on the last line comes
forward again, and past the newest it restores what you were writing. With
nothing written and a message waiting for the turn's end, ↑ takes that
message back first. ⌘↑ and ⌘↓ (without ⇧) still move through the
conversation, between your messages.

### Messages waiting for the turn's end

A message written during a turn waits for its end (artty holds it, as
before), but now as itself: over the box, "After this turn" and its
first line, with Edit (back into the box, its files attached again) and
✕ (not sent). With the box empty, ↑ takes the last one back first, as
Claude Code does; with none waiting, ↑ is your last message again. Each
has an id (`artty_core::conversation::Queued`; `Change::Queue` says all
of them each time one comes, goes or is taken back; `Input::Unqueue`
takes one back). The "(after this turn)" notice they left in the
conversation is gone: what's sent shows as your message when it is.
(`artty ask` to a busy agent still waits in the server's own queue, for
its quiet, not here.)

### New sessions

⌥⌘T (Shell ▸ New Session…, or the sidebar's agent button beside New
Tab) opens the palette on what a new tab can start, on the focused pane's
machine: a terminal, then each agent artty knows (`artty_core::launch`:
Claude Code, Codex, Antigravity). The server says what it has
(`Request::Startable`: each agent's terminal UI found on the login
shell's PATH, plus `~/.local/bin`, where Claude Code's and Antigravity's
installers put them; its conversation, if it has an adapter (`acp`) and
the adapter's program is there). An agent starts as a conversation when it
can (`NewTab` with `AGENT-acp`, which the server turns into `artty acp
AGENT` as `artty new` does), else in its terminal UI (`NewTabRunning`: a
shell tab running it at its first prompt, so with the user's own
environment, and the shell left when it ends); ⌥↩ picks the terminal UI.
One not installed there offers its install (Claude Code's and
Antigravity's scripts, Codex's npm or Homebrew; Node.js by Homebrew when
an adapter's `npx` is all that's missing): a new tab shows the command
and runs it only once asked (`[y/N]`). The palette selects the agent
last started.

Claude Code and Codex have adapters by default (Codex's,
`@agentclientprotocol/codex-acp@2.12.1`, comes with Codex itself, so it
needs only Node.js). Asked to start, it agreed to ACP v2 and offers
titles, images, forks, deleting sessions, its settings and its sign-in's
state; its ways to sign in are its own (`auth/login`: ChatGPT, ChatGPT
by a one-time code, an API key from `OPENAI_API_KEY`). Its adapter runs
the Codex installed on the machine, if one is (`CODEX_PATH`, unless it's
set already; `launch::Kind::adapter_uses`), else the copy it brings: that
copy (0.172) refused the model a user's config named ("not supported
with a ChatGPT account"), which their own Codex (0.177.4) answered with,
in a real turn (2026-12-13: replied, usage told, ended `end_turn`; no
fork points sent). Antigravity's (`agy acp`, said to speak ACP v1) hasn't been tried
at all; `[acp] agy = "agy acp"` makes it a conversation for anyone who
wants to. Adapters set in the config add to the built-in ones.

### Slow links

Measured with an app (`artty-client`'s example `convbench`) behind a link
shaper, the server remote (the task's runs are in the shared notes,
`tasks/artty/conversation-slow-link`). At 300 ms round trip and
256 kbit/s; before, without a window attached; now, with one (as the app
has), the median of three runs (and their range):

| | before | now |
|---|---|---|
| your message, behind a 20,000-line output flood | 3.9 s | 0.67 s (0.53–1.05) |
| that flood seen ended (bytes on the link) | 4.2 s (124 KB) | 1.0 s (21 KB) |
| reconnecting (a long conversation, four panes) | 1.1 s (14.8 KB) | 0.38 s (120 B) |
| a streamed reply's bytes | 4.9 KB (11.1 KB with a window) | 7.3 KB |

Your message echoing, and a reply's first words, stay at about a round
trip. A reply costs more than before without a window (numbered changes,
and a `Sync` per batch), less than before with one (no screens).

- **Paced.** Conversations' changes go with an app's screen updates, in
  their window of what may be on the link before the app acknowledges it
  (`flow`); while it's full they wait per app, merged
  (`conversation::merge_into`: text appended joined, the latest state,
  usage, settings and queue only, a command's output and a tool's to its
  last 24 KB, more than the app shows).
- **Resumed.** With `conversations-resume.draft`, changes come numbered
  (the server's run, and each pane's count); the server keeps each pane's
  last 2,000 batches, and an app back from a lost connection keeps its
  conversations and asks for what came after (`WatchSince`), else (another
  run, too far back) gets them whole; one ended meanwhile, ended. Older apps
  and servers do as before.
- **No screens for conversations.** An app says which panes it shows as
  conversations (`ShownAsConversations`, again when one's shown as its
  terminal, ⇧⌘V); their screens (the conversation drawn as text) aren't
  sent it.
- **Messages kept till had.** A message from the box is sent with a key
  (`SendKeyed`) and shown as being sent ("Sent when connected" while
  there's no connection; only once it's waited 300 ms, so a near server's
  doesn't flash) till the server says it has it (`Received`); one not said
  to be had is sent again on the next connection (a lost connection keeps
  the server's conversations here, to resume), and the server runs a key
  it already had only once (it keeps each conversation's last 64).

Open: the window counts uncompressed bytes; the first message behind a
flood varies (0.5–1.05 s; about 0.6 s with numbering off, unexplained);
a reply's chunks aren't joined while nothing waits; no comparison with a
terminal agent over the same link yet. The app's resuming and resending
are tested through the client library, not through the app itself.

### New sessions as tabs

⌥⌘T (Shell ▸ New Session…, the sidebar's agent button beside New Tab)
opens a new session's tab on the focused pane's machine, where its server
makes them (`conversation-drafts.draft`; else the palette's list, as
before). The tab is the server's (`ClientMessage::NewDraftTab`): a pane
whose program (`true`) ends at once and is kept (`Server::drafts`), shown
as a conversation in `State::Draft`, so it's a tab like any (the sidebar,
other windows, other apps). Above its box: **Agent** (what that machine has,
`Request::Startable`, the last one started chosen), **Project** (its
folders lately worked in, `Request::RecentFolders`: the pane it was
opened beside first, then the panes open, then conversations had; "Choose
a folder…" on this Mac, a typed path for another machine), and **In the
folder / In a new worktree** (in a git folder: a branch, generated and
editable). The first message sent starts it in place
(`Input::Begin`, keyed as messages are: sent again, it starts once and the
message goes once): the worktree made first (`worktrees::make`, off the
server's loop: a big checkout doesn't hold it), then the agent's
conversation in the same pane (`spawn_pane_as` into it, as waking does),
its message held till the agent's ready; an agent with no adapter there
opens in its terminal UI instead (no message); one not installed offers
its install. The choices go with it: what the pane header shows. If it
can't start (no such folder, not a git folder, a bad branch, no adapter),
the tab stays a draft, says why, and the message is back in the box.
Started, the tab is said to be starting in the same batch as its message's
being had (so an app never takes it for one that failed). Closed, nothing
ran; a worktree it made is removed as `artty new --worktree`'s are. A
restart or a new build reopens it as a draft (`SavedPane::draft`), in the
folder it was opened in. Its Project's first choice is that folder (the
pane focused when it was opened), then the panes used last. The choices
made in it are the app's (not other windows', not across its restart).
Not built: Tab between its controls, Esc closing an empty one.

### Messages during a turn (steering)

ACP v2 lets a message go in at any time: the agent steers the turn with it,
or holds it and takes it after, as it does. An agent that steers
is sent a message written during a turn at once: one that says so
(`_meta.steering.supported` in its `initialize` answer, as Codex's adapter
does), and Claude Code's, which doesn't say but does (`STEERS_UNSAID`, by
its adapter's name). Tried with both, real (2026-12-13): Codex took it
within 1.3 s, mid-turn; Claude at its next tool call (after 1 of 8 file
reads, 1.5 s), or at its reply's end in a turn with no tool call, as
Claude Code does. The others have it held here, as before, over the box
("After this turn"), with "Send now" beside Edit and ✕ (`Input::SendNow`):
sent during the turn, for the agent to take as it works or after. ACP v1 takes one message at a time: there, "Send now"
says it can't. Two messages may then be on their way at once; the tab
names them by the agent's ids in the order they were sent (a refused one
dropped), so fork points stay on the right message. 

### Editing an earlier message

"✎ Edit" on one of your messages (shown with Copy as it's pointed at,
where the agent names a fork point before it) puts it in the box, marked,
with "Editing an earlier message: sending it replaces it and everything
after it · Esc leaves it as it was". Sending it (`Input::EditFrom`) makes
the conversation go on from before that message, in the same pane: the
conversation is forked there (`session/fork` at the cursor), the copy is
resumed in its place (what's shown is told again from its start), the
edited message is sent on it, and the conversation it left is closed and
deleted (if the agent deletes), its title kept. A turn at work is stopped
first. If the copy can't be made, the conversation is opened again as it
was and the edit isn't sent. artty then knows the pane's conversation by
the copy's id (to resume it after a restart). Files aren't restored.

This is the agents' rewind as ACP v2 allows today: their own
(`_session/rewind`, which keeps the conversation's id) is offered only on
ACP v1 and to JetBrains Air (see the `session/rewind` RFD). When an agent
offers the RFD's `session/rewind` on v2 (a fork point with `rewind`),
`Conversation::edit_from` is where it changes: rewind at the cursor, then
send; the box, the link and `Input::EditFrom` stay as they are. Codex names
no fork points on v2, so it offers no Edit yet.

Not done (listed): `session/list` (artty lists past conversations from
their transcripts), `session/delete`, `session/options`, `session/status`, `providers`,
`session/archive`, prompt suggestions (Claude's sent none); a message sent
during a turn is held here unless the agent says it steers ("Send now"
sends one during the turn); a sign-in by the agent's own way
(`auth/login`) mid-conversation reopens the session over what's shown
(Claude's ways are terminal ones).

The code: `conversation_view/` (`mod.rs`: state and input; `items.rs`;
`question.rs`; `composer.rs`; `words.rs`).

The artty-code app is gone: artty's view does all it did, on every
server, and its one view of its own (every conversation, by what it's
doing) is artty's Agents panel and Needs you. What's next is polish, in rounds, in artty: layout and type, tool calls
that open, streaming (pinned to the end unless scrolled up), the box,
permission requests' detail, selection and copy, themes; and the agent's
settings, questions, and subagents.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/readme/icon-dark.png">
    <img src="assets/readme/icon-light.png" width="128" height="128" alt="artty's icon: a terminal prompt painted in ink, with the seal 아띠">
  </picture>
</p>

<h1 align="center">artty</h1>

<p align="center">
  A GPU-accelerated macOS terminal for working with AI coding agents,<br>
  written in Rust with <a href="https://gpui.rs">GPUI</a>.
</p>

![artty with agents in its tabs: one waiting for permission under Needs you, three at work with what they're doing beside their titles, a shell, lazygit, and two tabs asleep](assets/readme/screenshot.png)

artty is a terminal built around the coding agents that run in it — Claude
Code, Codex, Gemini CLI, Antigravity CLI. It shows what each one is doing,
brings you to the one that needs you, lets them work with each other, and
keeps them running when the window closes.

## Features

**See every agent at once.** The sidebar shows what each tab is doing: an
agent working (and on what), waiting for you, or done; a command and how
long it has run; a failed exit code; progress. What needs you — a
permission request, a question — gathers under **Needs you**, and you're
notified when you're elsewhere (⌘J jumps there). Exact status comes from
the agents' own hooks: `artty hooks install`.

**Sessions that outlive the window.** Tabs live in a background server, as
in tmux: closing a window or quitting the app leaves them running. After a
reboot or a crash they come back — directories, recent output, and agents
resumed in the same conversation. A new build takes over the running
server in place: shells and agents carry on.

**Sleep and wake.** An idle tab whose agent (or program) can be brought
back can be put to sleep: its programs end and free their memory, its
screen stays, and a key brings it back as it was. Programs can say how to
resume them with the [Program Resume Protocol](https://www.superlogical.com/rex/docs/build/program-resume)
(OSC 7577); artty resumes the agents it knows by their conversation.

**Sessions view.** ⇧⌘S lists what can be come back to: what runs, what's
asleep, and past conversations to read and carry on — each agent with its
thread (what it was asked, what it said, its permission requests, the
files it changed), where you can write to it, too.

![Sessions: agents running, two tabs asleep with one chosen (it wakes as claude --resume), and past conversations](assets/readme/sessions.png)

**Agents working together.** Every pane has the `artty` command, so an
agent (or a script) can list the others, ask one something and get its
answer, run a command in another tab, or start a new agent with a task —
in a git worktree of its own, if you like. Permission requests can be
answered from artty, and a queue keeps what needs you.

```sh
artty agents                                   # every agent, and what it's doing
artty ask --tab 4 "Review the diff in api/"    # its answer, once its turn ends
artty new --agent claude --worktree fix-login --task "Fix the login redirect"
artty run --tab 3 -- cargo test                # output, and its exit code
```

**Other machines.** Servers on other machines (by ssh) show beside this
Mac's in the same window, with everything working as it does here; a
dropped connection loses nothing, and what you type shows at once.

**And the terminal itself.** Splits, workspaces and groups of tabs;
translucent windows and themes (import Ghostty's, kitty's, iTerm2's, …);
search across every pane's output and every agent's conversation (⇧⌘F);
Activity (⇧⌘A) for every process's CPU and memory; a files drawer; images
(kitty, iTerm2, sixel); a status line; and it keeps up with kitty at
throughput.

## Build and run

```sh
./scripts/bundle.sh --install      # build artty.app and link /Applications/artty.app to it
./scripts/bundle.sh                # later builds update the installed app
artty hooks install                # let the agents report their status

cargo run -p artty                 # or run from the tree
cargo nextest run --workspace      # the tests
```

A running artty notices a new build and offers to restart; your tabs keep
running.

## Learn more

- [The guide](docs/guide.md): every feature in detail — keys, configuration,
  agents, the server and sleep, other machines, images, performance.
- `artty help`: every command.
- [`config.example.toml`](config.example.toml): every setting (⌘, opens
  Settings for the common ones).

## Layout

| Crate | |
|---|---|
| `crates/artty-vt` | Terminal emulation: a fork of `alacritty_terminal` plus vte's escape-code layer, extended with shell-integration, notification, working-directory, progress, status and resume escape codes. See [`UPSTREAM.md`](crates/artty-vt/UPSTREAM.md). |
| `crates/artty-core` | Sessions (PTY, process inspection, command tracking, search, links), config, the control protocol, and render snapshots. |
| `crates/artty-server` | The server that owns sessions, windows' tabs and layouts, saving and restoring them. |
| `crates/artty-app` | The GPUI app (a client of the server) and the `artty` command. |

## License

artty is licensed under the [Apache License 2.0](LICENSE). It builds on:

- [alacritty_terminal](https://github.com/alacritty/alacritty) and
  [vte](https://github.com/alacritty/vte) (Apache-2.0, The Alacritty
  Project): forked as `crates/artty-vt`; the changes are listed in its
  [UPSTREAM.md](crates/artty-vt/UPSTREAM.md).
- [GPUI](https://github.com/zed-industries/zed) 0.2.2 (Apache-2.0, Zed
  Industries): vendored in `vendor/gpui` with one change, described in its
  [ARTTY.md](vendor/gpui/ARTTY.md).

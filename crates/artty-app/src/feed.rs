//! `artty feed`: what agents say on this machine's server and every other
//! one in the config, in one stream (see `artty_core::feed`); the agents
//! there by name; and messages to them by `@name`.
//!
//! This machine's server is asked through its socket, as the other
//! commands ask it (so a feed isn't taken for an app: its notifications
//! still show). The others are reached as the app reaches them (ssh running
//! `artty server --stdio`, sharing its connection), without prompts: one
//! that needs a password is left out until the app has logged in.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use artty_client::{Client, Link, StartError};
use artty_core::SessionId;
use artty_core::control::{
    AgentInfo, Post, Request, Response, SourceInfo, ThreadEvent, ThreadItem,
};
use artty_core::feed::{self, FeedAgent, FeedItem};
use artty_core::{Config, ServerConfig};

use crate::cli::{CLOSED, send, thread_entry};

mod tui;

const HELP: &str = "\
artty feed — what agents say, on every server, in one stream

  artty feed [--since DURATION] [--server NAME]... [--plain | --json]
                       what agents on this machine and the config's other
                       servers say (asks, replies, permission requests,
                       messages to each other), each with the agent's @name.
                       In a terminal: newest at the bottom, the last day's
                       to begin with, and a line to write to them on
                       (@name, Tab completes it; Enter sends; with nothing
                       written, ↑ picks a message: Enter shows it all, r
                       answers, o opens its tab). Else, or --plain: a line
                       each as they come; --json: an object a line.
                       --since: from that long ago (30m, 2h, 1d); --server:
                       only those (\"local\" for this machine's)
  artty feed --once --since DURATION [...]
                       what they said since then, and exit
  artty feed agents [--server NAME]... [--json]
                       the agents there, by @name
  artty feed send TEXT | -
                       give the agents TEXT starts with (@name ...) the rest
                       of it, as artty ask --no-wait does (- reads it from
                       stdin); prints each one's ask. To another machine's
                       agent it comes as the user's (the agent sending it
                       isn't known there)
  artty feed post [--source NAME] [--needs-you] [--to AGENT] [--about AGENT]
                  [--] TEXT | -
                       put TEXT in the feed (this machine's server's), from
                       NAME (a monitor, a script: gpu, ci), else from the
                       agent in this tab. --needs-you: the user should see
                       to it (a notification, and a card in the app's Needs
                       you: from a tab, that tab's, till it's looked at).
                       While a program listens for NAME, only it posts as
                       NAME: with --token (or ARTTY_FEED_TOKEN), its token.
                       --to AGENT (@name, or a tab's number, on this machine):
                       handed to that agent as a route would (said to be
                       NAME's, not the user's; no route takes it then).
                       --about AGENT: it's that agent's business (a job it
                       started, finished): in its thread, and its tab in
                       Needs you with --needs-you
  artty feed route [--source NAME]... [--needs-you] [--note TEXT] --to AGENT
                       hand those sources' posts (none named: every
                       source's; --needs-you: only those that need the user)
                       to the agent AGENT (@name, or a tab's number) on this
                       machine, as they come: once it's between turns, those
                       that came meanwhile in one message, said to be their
                       senders' words, not the user's. --note: told it with
                       each (what to do with them). Prints the route's id
  artty feed routes [--json]
                       the routes set; artty feed route --cancel ID ends one
  artty feed listen --source NAME
                       listen for messages to @NAME (feed send \"@NAME ...\",
                       or written in the feed): a JSON object a line, first
                       {\"source\",\"token\"} (again with a new token, if it's
                       had to listen anew), then each message {\"id\",
                       \"at_ms\", \"text\", \"from\"}. \"from\": the tab it was sent
                       from, if one of this machine's artty's (an agent's,
                       or the feed's in a tab); none: not known (outside
                       artty, or another machine). Not proof of who sent it:
                       have the user approve what's sent on for them. While
                       it listens, NAME is its own

An agent's @name is its tab's name if the tab was named (artty rename), else
its program's and its pane's (claude-5); other machines' end with their
server's (claude-5@devpod), which can be left out when only one has the name.
A source's posts show by its name the same way (gpu, gpu@devpod); a source
isn't an agent, to send to.
";

/// How long the server holds on to an `Events` with nothing new (the
/// answer is waited for 10 s longer).
const POLL_SECS: u64 = 25;
/// Agents asked again this often (their tabs' names change).
const AGENTS_EVERY: Duration = Duration::from_secs(30);
/// How long to wait for every server's first answer before showing what
/// they said lately (one that doesn't answer is shown when it does).
const FIRST_WAIT: Duration = Duration::from_secs(15);
/// How long a listener's `Listen` waits for a message (the server holds
/// it a few seconds at most).
const LISTEN_SECS: u64 = 5;
/// How long `feed listen` waits for a source another listener has (one
/// killed is free in about 10 s).
const TAKEN_WAIT: Duration = Duration::from_secs(20);

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut action = None;
    let (mut json, mut once, mut plain) = (false, false, false);
    let mut since = None;
    let (mut sources, mut needs_you) = (Vec::new(), false);
    let (mut to, mut note, mut cancel, mut about) = (None, None, None, None);
    let mut token = std::env::var("ARTTY_FEED_TOKEN").ok().filter(|t| !t.is_empty());
    let mut only = Vec::new();
    let mut words = Vec::new();
    let mut rest = args.iter();
    // After `--`: words, even ones starting with `-` (a post's text).
    let mut words_only = false;
    while let Some(arg) = rest.next() {
        if words_only {
            words.push(arg.clone());
            continue;
        }
        let mut value = || rest.next().cloned().ok_or(format!("feed: {arg} needs a value"));
        match arg.as_str() {
            "--json" => json = true,
            "--once" => once = true,
            "--plain" => plain = true,
            "--since" => {
                let text = value()?;
                let duration = artty_core::parse_duration(&text)
                    .ok_or(format!("feed: --since: not a duration: {text} (30m, 2h, 1d)"))?;
                since = Some(duration);
            },
            "--server" => only.push(value()?),
            "--source" => sources.push(value()?),
            "--to" => to = Some(value()?),
            "--note" => note = Some(value()?),
            "--about" => about = Some(value()?),
            "--cancel" => cancel = Some(value()?),
            "--needs-you" => needs_you = true,
            "--token" => token = Some(value()?),
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(0);
            },
            "-" => words.push(arg.clone()),
            "--" => words_only = true,
            flag if flag.starts_with('-') && words.is_empty() => {
                return Err(format!("feed: unknown option {flag}"));
            },
            word if action.is_none()
                && words.is_empty()
                && matches!(word, "agents" | "send" | "post" | "listen" | "route" | "routes") =>
            {
                action = Some(word.to_owned());
            },
            _ => words.push(arg.clone()),
        }
    }
    let posting = matches!(action.as_deref(), Some("post" | "listen" | "route"));
    if !posting && (!sources.is_empty() || needs_you) {
        return Err("feed: --source and --needs-you are for feed post".into());
    }
    if action.as_deref() != Some("route") && (note.is_some() || cancel.is_some()) {
        return Err("feed: --note and --cancel are for feed route".into());
    }
    if !matches!(action.as_deref(), Some("route" | "post")) && to.is_some() {
        return Err("feed: --to is for feed post and feed route".into());
    }
    if action.as_deref() != Some("post") && about.is_some() {
        return Err("feed: --about is for feed post".into());
    }
    if matches!(action.as_deref(), Some("route" | "routes")) {
        if !words.is_empty() || !only.is_empty() {
            return Err("feed route: on this machine's server (set it up there)".into());
        }
        return match (action.as_deref(), cancel) {
            (_, Some(id)) => {
                let id = id.parse().map_err(|_| format!("--cancel: not a route's id: {id}"))?;
                match send(&Request::RouteCancel { id }, Some(Duration::from_secs(10)))? {
                    Response::Error { message } => Err(message),
                    _ => Ok(0),
                }
            },
            (Some("routes"), None) => routes(json),
            _ => route(sources, needs_you, to, note, json),
        };
    }
    if sources.len() > 1 {
        return Err("feed: one --source (more for feed route)".into());
    }
    let source = sources.pop();
    if action.as_deref() == Some("listen") {
        let Some(source) = source else {
            return Err("feed listen: for which source? (--source NAME)".into());
        };
        if !words.is_empty() || needs_you || !only.is_empty() {
            return Err("feed listen: just --source NAME (on this machine's server)".into());
        }
        return listen_for(&source);
    }
    let text = || -> Result<String, String> {
        match words.as_slice() {
            [dash] if dash == "-" => {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                    .map_err(|err| err.to_string())?;
                Ok(text)
            },
            _ => Ok(words.join(" ")),
        }
    };
    if action.as_deref() == Some("post") {
        if !only.is_empty() {
            return Err("feed post: to this machine's server only (post there, on it)".into());
        }
        let to = to.as_deref().map(|to| local_agent(to, "--to")).transpose()?;
        let about = about.as_deref().map(|a| local_agent(a, "--about")).transpose()?;
        return post(Posting { source, needs_you, token, to, about }, &text()?);
    }
    let servers = servers(&only)?;
    match action.as_deref() {
        Some("agents") => agents(&servers, json),
        Some("send") => send_to(&servers, &text()?),
        _ if !words.is_empty() => Err(format!("feed: unexpected {}", words[0])),
        _ if once && since.is_none() => Err("feed: --once needs --since DURATION".into()),
        _ if !json && !once && !plain && tui::interactive() => {
            tui::run(servers, since.unwrap_or(tui::SINCE))
        },
        _ => follow(servers, since, once, json),
    }
}

/// A server to hear from: this machine's (no config), or another.
#[derive(Clone)]
struct Server {
    name: String,
    config: Option<ServerConfig>,
}

fn servers(only: &[String]) -> Result<Vec<Server>, String> {
    let mut servers = vec![Server { name: String::new(), config: None }];
    servers.extend(
        Config::load()
            .0
            .servers
            .into_iter()
            .filter(|s| s.connect_command().is_some())
            .map(|config| Server { name: config.name.clone(), config: Some(config) }),
    );
    let matches = |o: &str, s: &Server| match s.config {
        None => o.is_empty() || o == "local",
        Some(_) => o.eq_ignore_ascii_case(&s.name) || feed::slug(o) == feed::slug(&s.name),
    };
    if let Some(o) = only.iter().find(|o| !servers.iter().any(|s| matches(o, s))) {
        return Err(format!("feed: no server named {o} (see `artty remote list`)"));
    }
    if only.is_empty() {
        return Ok(servers);
    }
    Ok(servers.into_iter().filter(|s| only.iter().any(|o| matches(o, s))).collect())
}

/// A connection to a server, to ask it things.
enum Conn {
    Local,
    Remote { client: Client, closed: Arc<AtomicBool> },
}

impl Conn {
    fn open(server: &Server) -> Result<Conn, String> {
        let Some(config) = &server.config else {
            // There, or the CLI's own error (not running, say).
            send(&Request::ServerStatus, Some(Duration::from_secs(5)))?;
            return Ok(Conn::Local);
        };
        let command = config.connect_command().ok_or("no ssh or command")?;
        Self::client(Link::command(&command)?)
    }

    fn client(link: Link) -> Result<Conn, String> {
        let (client, events) =
            Client::start_with(link, env!("CARGO_PKG_VERSION"), &[]).map_err(|err| match err {
                StartError::AnotherBuild { server_version } => format!(
                    "it runs another artty build ({server_version}); the app brings it up to \
                     date when it connects"
                ),
                StartError::Failed(reason) => reason,
            })?;
        // What it sends besides answers (nothing much: no window is
        // attached), read so it doesn't pile up; till it closes.
        let closed = Arc::new(AtomicBool::new(false));
        {
            let closed = closed.clone();
            std::thread::spawn(move || {
                for event in events {
                    if matches!(event, artty_client::Event::Closed(_)) {
                        break;
                    }
                }
                closed.store(true, Ordering::Relaxed);
            });
        }
        Ok(Conn::Remote { client, closed })
    }

    fn ask(&self, request: &Request, wait: Duration) -> Result<Response, String> {
        let response = match self {
            Conn::Local => send(request, Some(wait))?,
            Conn::Remote { client, closed } => {
                if closed.load(Ordering::Relaxed) {
                    return Err("the connection closed".into());
                }
                client.control_within(request, wait)?
            },
        };
        match response {
            Response::Error { message } => Err(message),
            response => Ok(response),
        }
    }

    fn agents(&self) -> Result<Vec<AgentInfo>, String> {
        match self.ask(&Request::Agents, Duration::from_secs(10))? {
            Response::Agents { agents, .. } => Ok(agents),
            _ => Err("unexpected answer".into()),
        }
    }

    /// The sources listened for there (none from a server before them).
    fn listening(&self) -> Vec<SourceInfo> {
        match self.ask(&Request::Sources, Duration::from_secs(10)) {
            Ok(Response::Sources { sources }) => {
                sources.into_iter().filter(|s| s.listening).collect()
            },
            _ => Vec::new(),
        }
    }
}

/// Whom a message is to: an agent (in its pane), or a source's listener.
#[derive(Clone, Debug, PartialEq)]
enum To {
    Agent(SessionId),
    Source(String),
}

/// Which of `targets` (server, whom, name) `name` is: an agent's, else a
/// source's (an agent named like a source is the one).
fn resolve(name: &str, targets: &[(usize, To, String)]) -> Option<usize> {
    let among = |sources: bool| {
        let at: Vec<usize> = (0..targets.len())
            .filter(|&i| matches!(targets[i].1, To::Source(_)) == sources)
            .collect();
        let names: Vec<String> = at.iter().map(|&i| targets[i].2.clone()).collect();
        feed::find(name, &names).map(|found| at[found])
    };
    among(false).or_else(|| among(true))
}

/// Give `message` to whom it's to there: what came of it ("ask 12",
/// "sent").
fn deliver_to(server: &Server, to: &To, message: &str) -> Result<String, String> {
    match to {
        To::Agent(pane) => deliver(server, *pane, message).map(|ask| format!("ask {ask}")),
        To::Source(source) => {
            let request = Request::SourceSend { source: source.clone(), text: message.to_owned() };
            match Conn::open(server)?.ask(&request, Duration::from_secs(10))? {
                Response::SourceSent { .. } => Ok("sent".into()),
                _ => Err("unexpected answer".into()),
            }
        },
    }
}

/// What a server's thread tells the one printing.
enum Heard {
    /// Its agents, and the sources listened for there.
    Agents(usize, Vec<AgentInfo>, Vec<SourceInfo>),
    /// Entries; `first`: what was said lately, the first answer.
    Events {
        server: usize,
        events: Vec<ThreadEvent>,
        posts: Vec<Post>,
        first: bool,
    },
    /// It can't be reached (why), or can again.
    Down(usize, String),
    Up(usize),
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Hear from `server` (number `index`) on and on: reconnecting when its
/// connection goes, going on after the last entry heard.
fn listen(
    index: usize,
    server: Server,
    since_ms: Option<u64>,
    once: bool,
    tx: mpsc::Sender<Heard>,
) {
    let mut after: Option<u64> = None;
    let mut down = false;
    // Tries failed in a row: one (a hand-over's moment) isn't said, once
    // it's been reached.
    let mut failed = 0;
    let mut retry = Duration::from_secs(2);
    loop {
        let conn = match Conn::open(&server) {
            Ok(conn) => conn,
            Err(why) => {
                failed += 1;
                if !down && (after.is_none() || failed > 1) {
                    if tx.send(Heard::Down(index, why)).is_err() {
                        return;
                    }
                    down = true;
                }
                if once && after.is_none() {
                    // Nothing to show of it, then.
                    let nothing = Heard::Events {
                        server: index,
                        events: Vec::new(),
                        posts: Vec::new(),
                        first: true,
                    };
                    let _ = tx.send(nothing);
                    return;
                }
                std::thread::sleep(match failed {
                    1 if after.is_some() => Duration::from_millis(500),
                    _ => retry,
                });
                if failed > 1 {
                    retry = (retry * 2).min(Duration::from_secs(60));
                }
                continue;
            },
        };
        failed = 0;
        if std::mem::take(&mut down) && tx.send(Heard::Up(index)).is_err() {
            return;
        }
        retry = Duration::from_secs(2);
        let wait = Duration::from_secs(POLL_SECS + 10);
        let mut agents_at = Instant::now();
        let mut known: std::collections::HashSet<SessionId> = match conn.agents() {
            Ok(agents) => {
                let known = agents.iter().map(|a| a.pane).collect();
                if tx.send(Heard::Agents(index, agents, conn.listening())).is_err() {
                    return;
                }
                known
            },
            Err(_) => {
                std::thread::sleep(retry);
                continue;
            },
        };
        // Where it's up to: from there (or, the first time, what was said
        // since `since_ms`). A server begun anew (not handed over) counts
        // from 0 again: from where it is.
        let since_ms = if after.is_none() { since_ms } else { None };
        let newest =
            Request::Events { after: None, tab: None, timeout_secs: None, since_ms, posts: true };
        match conn.ask(&newest, Duration::from_secs(20)) {
            Ok(Response::Events { events, last, posts }) => match after {
                None => {
                    after = Some(last);
                    let heard = Heard::Events { server: index, events, posts, first: true };
                    if tx.send(heard).is_err() {
                        return;
                    }
                    if once {
                        return;
                    }
                },
                Some(at) if last < at => after = Some(last),
                Some(_) => {},
            },
            _ => {
                std::thread::sleep(retry);
                continue;
            },
        }
        loop {
            let request = Request::Events {
                after,
                tab: None,
                timeout_secs: Some(POLL_SECS),
                since_ms: None,
                posts: true,
            };
            let (events, last, posts) = match conn.ask(&request, wait) {
                Ok(Response::Events { events, last, posts }) => (events, last, posts),
                Ok(_) => break,
                Err(err) => {
                    // A hand-over (this machine's): back in a moment.
                    if err.starts_with(CLOSED) {
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    break;
                },
            };
            let new_pane = events.iter().map(|e| e.pane).chain(posts.iter().filter_map(|p| p.pane));
            let new_pane = new_pane.into_iter().any(|pane| !known.contains(&pane));
            if new_pane || agents_at.elapsed() >= AGENTS_EVERY {
                agents_at = Instant::now();
                if let Ok(agents) = conn.agents() {
                    known = agents.iter().map(|a| a.pane).collect();
                    if tx.send(Heard::Agents(index, agents, conn.listening())).is_err() {
                        return;
                    }
                }
            }
            after = Some(last.max(after.unwrap_or(0)));
            if (!events.is_empty() || !posts.is_empty())
                && tx.send(Heard::Events { server: index, events, posts, first: false }).is_err()
            {
                return;
            }
        }
    }
}

/// Every server's agents as they last were; and the names agents had,
/// for entries of those since gone.
struct Known {
    servers: Vec<Server>,
    agents: Vec<Vec<AgentInfo>>,
    /// The sources listened for, on each.
    sources: Vec<Vec<SourceInfo>>,
    names: HashMap<(usize, SessionId), String>,
}

impl Known {
    fn new(servers: Vec<Server>) -> Known {
        let agents = vec![Vec::new(); servers.len()];
        let sources = vec![Vec::new(); servers.len()];
        Known { servers, agents, sources, names: HashMap::new() }
    }

    fn set(&mut self, server: usize, agents: Vec<AgentInfo>, sources: Vec<SourceInfo>) {
        self.agents[server] = agents;
        self.sources[server] = sources;
        let all: Vec<(usize, String, AgentInfo)> = self
            .agents
            .iter()
            .enumerate()
            .flat_map(|(s, list)| list.iter().map(move |a| (s, a.clone())))
            .map(|(s, a)| (s, self.servers[s].name.clone(), a))
            .collect();
        let named: Vec<(String, AgentInfo)> =
            all.iter().map(|(_, server, a)| (server.clone(), a.clone())).collect();
        for ((server, _, agent), name) in all.iter().zip(feed::names(&named)) {
            self.names.insert((*server, agent.pane), name);
        }
    }

    fn item(&self, server: usize, event: ThreadEvent) -> FeedItem {
        let info = self.agents[server].iter().find(|a| a.pane == event.pane);
        let server_name = &self.servers[server].name;
        let name = self.names.get(&(server, event.pane)).cloned().unwrap_or_else(|| {
            let tab = event.pane;
            match server_name.is_empty() {
                true => format!("tab-{tab}"),
                false => format!("tab-{tab}@{}", feed::slug(server_name)),
            }
        });
        FeedItem {
            server: server_name.clone(),
            tab: Some(event.pane),
            name,
            agent: info.map(|a| a.agent.clone()),
            title: info.map(|a| a.title.clone()),
            workspace: info.map(|a| a.workspace.clone()).filter(|w| !w.is_empty()),
            entry: event.entry,
        }
    }

    /// A post as an item: a source's by its name, an agent's by its.
    fn post(&self, server: usize, post: Post) -> FeedItem {
        let server_name = &self.servers[server].name;
        // With the tab it's about, or was handed to, or came from.
        let place = post.place();
        let info = place.and_then(|pane| self.agents[server].iter().find(|a| a.pane == pane));
        let name = match &post.source {
            Some(source) => feed::source_name(source, server_name),
            None => post
                .pane
                .and_then(|pane| self.names.get(&(server, pane)).cloned())
                .unwrap_or_else(|| {
                    let tab = post.tab.as_deref().map(feed::slug).unwrap_or_default();
                    let tab = if tab.is_empty() { "agent".to_owned() } else { tab };
                    match server_name.is_empty() {
                        true => tab,
                        false => format!("{tab}@{}", feed::slug(server_name)),
                    }
                }),
        };
        // (The tab it came from, if it's no other's.)
        let own = (post.about.is_none() && post.to.is_none()).then_some(post.tab.clone());
        FeedItem {
            server: server_name.clone(),
            tab: place,
            name,
            agent: info.map(|a| a.agent.clone()).or(post.agent.clone()),
            title: info.map(|a| a.title.clone()).or(own.flatten()),
            workspace: info.map(|a| a.workspace.clone()).filter(|w| !w.is_empty()),
            entry: post.entry(),
        }
    }

    /// What a server said, as items, in time order.
    fn items(&self, server: usize, events: Vec<ThreadEvent>, posts: Vec<Post>) -> Vec<FeedItem> {
        let mut items: Vec<FeedItem> = events.into_iter().map(|e| self.item(server, e)).collect();
        if posts.is_empty() {
            return items;
        }
        items.extend(posts.into_iter().map(|p| self.post(server, p)));
        items.sort_by_key(|i| i.entry.seq);
        items
    }
}

fn follow(
    servers: Vec<Server>,
    since: Option<Duration>,
    once: bool,
    json: bool,
) -> Result<i32, String> {
    let since_ms = since.map(|d| now_ms().saturating_sub(d.as_millis() as u64));
    let (tx, rx) = mpsc::channel();
    let count = servers.len();
    for (index, server) in servers.iter().cloned().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || listen(index, server, since_ms, once, tx));
    }
    drop(tx);
    let mut known = Known::new(servers);
    let mut out = std::io::stdout().lock();
    let mut print = |item: &FeedItem| -> bool {
        let line = match json {
            true => serde_json::to_string(item).unwrap_or_default(),
            false => text(item),
        };
        // A reader gone (a pipe closed): done.
        writeln!(out, "{}", line.trim_end()).and_then(|()| out.flush()).is_ok()
    };
    let say = |message: String| {
        let _ = writeln!(std::io::stderr(), "artty: {message}");
    };
    let name = |known: &Known, server: usize| match known.servers[server].name.as_str() {
        "" => "this machine's server".to_owned(),
        name => name.to_owned(),
    };

    // First what was said lately, every server's, in time order.
    let mut first: Vec<FeedItem> = Vec::new();
    let mut waiting: std::collections::HashSet<usize> = (0..count).collect();
    let mut later = Vec::new();
    let deadline = Instant::now() + FIRST_WAIT;
    while !waiting.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(heard) = rx.recv_timeout(left) else { break };
        match heard {
            Heard::Agents(server, agents, sources) => known.set(server, agents, sources),
            Heard::Events { server, events, posts, first: true } => {
                waiting.remove(&server);
                first.extend(known.items(server, events, posts));
            },
            Heard::Down(server, why) => {
                // (What it said shows when it's back.)
                say(format!("couldn't reach {}: {why}", name(&known, server)));
                waiting.remove(&server);
            },
            other => later.push(other),
        }
    }
    first.sort_by_key(|item| item.entry.at_ms);
    for item in &first {
        if !print(item) {
            return Ok(0);
        }
    }
    if once {
        return Ok(0);
    }
    let mut handle = |heard: Heard, known: &mut Known| -> bool {
        match heard {
            Heard::Agents(server, agents, sources) => known.set(server, agents, sources),
            Heard::Events { server, events, posts, .. } => {
                for item in known.items(server, events, posts) {
                    if !print(&item) {
                        return false;
                    }
                }
            },
            Heard::Down(server, why) => {
                say(format!("lost {}: {why} (trying again)", name(known, server)))
            },
            Heard::Up(server) => say(format!("{} is back", name(known, server))),
        }
        true
    };
    for heard in later {
        if !handle(heard, &mut known) {
            return Ok(0);
        }
    }
    for heard in rx {
        if !handle(heard, &mut known) {
            return Ok(0);
        }
    }
    Ok(0)
}

/// An item as a line (or more): its time, who (an other machine's agent's
/// name says where), and what.
fn text(item: &FeedItem) -> String {
    let agent = item.agent.as_deref().unwrap_or("agent");
    let entry = thread_entry(&item.entry, agent);
    // After its time ("HH:MM").
    let (clock, rest) = entry.split_at(entry.find("  ").unwrap_or(0));
    // A source's post: the agent it's about or was handed to, or the tab
    // it came from.
    let via = match (&item.entry.item, &item.title) {
        (ThreadItem::Posted { source: Some(_), about, to, .. }, Some(title)) => match (about, to) {
            (Some(_), _) => format!(" (about {title})"),
            (_, Some(_)) => format!(" (to {title})"),
            _ => format!(" (via {title})"),
        },
        _ => String::new(),
    };
    format!("{clock}  @{}{via}{rest}", item.name)
}

/// Post `text` to this machine's server's feed: from `source`, else the
/// agent in this tab.
/// How `feed post` posts: from whom, to and about which agents (panes).
struct Posting {
    source: Option<String>,
    needs_you: bool,
    token: Option<String>,
    to: Option<SessionId>,
    about: Option<SessionId>,
}

fn post(posting: Posting, text: &str) -> Result<i32, String> {
    if text.trim().is_empty() {
        return Err("feed post: what to post? (TEXT, or - to read it from stdin)".into());
    }
    let Posting { source, needs_you, token, to, about } = posting;
    let request = Request::Post { source, text: text.to_owned(), needs_you, token, to, about };
    match send(&request, Some(Duration::from_secs(10)))? {
        // (A server from before --to and --about takes the post without
        // them: said, not passed for done.)
        Response::Posted { post } if post.to != to || post.about != about => {
            Err("feed post: posted, but this machine's artty server is older: it doesn't hand \
             posts on (--to) or keep them with an agent (--about); restart it on this build"
                .into())
        },
        Response::Posted { .. } => Ok(0),
        Response::Error { message } => Err(message),
        _ => Err("feed post: unexpected answer (is the server an older build?)".into()),
    }
}

/// The pane of the agent `name` is on this machine (`@name`, or a tab's
/// number as it is).
fn local_agent(name: &str, what: &str) -> Result<SessionId, String> {
    if let Ok(pane) = name.parse::<SessionId>() {
        return Ok(pane);
    }
    let agents = match send(&Request::Agents, Some(Duration::from_secs(10)))? {
        Response::Agents { agents, .. } => agents,
        Response::Error { message } => return Err(message),
        _ => return Err(format!("{what}: unexpected answer")),
    };
    let named: Vec<(String, AgentInfo)> =
        agents.iter().map(|a| (String::new(), a.clone())).collect();
    let names = feed::names(&named);
    let at = feed::find(name, &names).ok_or_else(|| {
        let known: Vec<String> = names.iter().map(|n| format!("@{n}")).collect();
        match known.is_empty() {
            true => format!("{what}: no agent {name} here (none are running)"),
            false => format!("{what}: no agent {name} here (there are {})", known.join(", ")),
        }
    })?;
    Ok(agents[at].pane)
}

/// `artty feed route`: `sources`' posts handed to the agent `to` (`@name`
/// or a tab's number) on this machine's server.
fn route(
    sources: Vec<String>,
    needs_you: bool,
    to: Option<String>,
    note: Option<String>,
    json: bool,
) -> Result<i32, String> {
    let to = to.ok_or("feed route: to which agent? (--to @name or a tab's number)")?;
    let pane = local_agent(&to, "feed route: --to")?;
    let request = Request::Route { sources, to: pane, needs_you, note };
    match send(&request, Some(Duration::from_secs(10)))? {
        Response::Routes { routes } if json => {
            println!("{}", serde_json::to_string_pretty(&routes).unwrap_or_default());
            Ok(0)
        },
        Response::Routes { routes } => {
            for route in routes {
                println!("{}", route.id);
            }
            Ok(0)
        },
        Response::Error { message } => Err(message),
        _ => Err("feed route: unexpected answer (is the server an older build?)".into()),
    }
}

/// `artty feed routes`: the routes set on this machine's server.
fn routes(json: bool) -> Result<i32, String> {
    let routes = match send(&Request::Routes, Some(Duration::from_secs(10)))? {
        Response::Routes { routes } => routes,
        Response::Error { message } => return Err(message),
        _ => return Err("feed routes: unexpected answer (is the server an older build?)".into()),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&routes).unwrap_or_default());
        return Ok(0);
    }
    if routes.is_empty() {
        println!("No routes.");
    }
    for route in routes {
        let from = match route.sources.as_slice() {
            _ if route.direct => "posts handed to it (--to)".to_owned(),
            [] => "every source".to_owned(),
            sources => sources.iter().map(|s| format!("@{s}")).collect::<Vec<_>>().join(" "),
        };
        let only = if route.needs_you { " (needing you)" } else { "" };
        let waiting = match route.pending {
            0 => String::new(),
            n => format!(", {n} waiting"),
        };
        let by = route.by.map(|tab| format!(" (set in {tab})")).unwrap_or_default();
        println!("{:>14}  {from}{only} → tab {}{waiting}{by}", route.id, route.to);
        if let Some(why) = route.stalled {
            println!("{:>14}  held up: {why}", "");
        }
        if let Some(note) = route.note {
            println!("{:>14}  {note}", "");
        }
    }
    Ok(0)
}

/// `artty feed listen`: messages to `source` as they come, a JSON line
/// each, on and on (till what reads them goes); its token first, and again
/// whenever it's had to listen anew (the server restarted, say).
fn listen_for(source: &str) -> Result<i32, String> {
    let mut out = std::io::stdout().lock();
    let mut say = |value: serde_json::Value| -> bool {
        writeln!(out, "{value}").and_then(|()| out.flush()).is_ok()
    };
    let mut token: Option<String> = None;
    let mut after = 0;
    // Tries failed in a row (a hand-over's moment: one is let go).
    let mut failed = 0;
    // Another listening (or one just gone, not yet known to be): waited
    // out a while.
    let mut taken_since: Option<Instant> = None;
    loop {
        let request = Request::Listen {
            source: source.to_owned(),
            token: token.clone(),
            after: token.as_ref().map(|_| after),
            timeout_secs: Some(LISTEN_SECS),
        };
        match send(&request, Some(Duration::from_secs(LISTEN_SECS + 10))) {
            Ok(Response::Heard { token: given, messages, last }) => {
                failed = 0;
                if token.as_ref() != Some(&given) {
                    if !say(serde_json::json!({ "source": source, "token": given })) {
                        return Ok(0);
                    }
                    token = Some(given);
                }
                for message in messages {
                    if !say(serde_json::to_value(&message).unwrap_or_default()) {
                        return Ok(0);
                    }
                }
                after = last.max(after);
            },
            Ok(Response::Error { message })
                if token.is_none() && message.contains("another program listens") =>
            {
                let since = *taken_since.get_or_insert_with(|| {
                    eprintln!("artty: {message}: waiting a moment, in case it's gone");
                    Instant::now()
                });
                if since.elapsed() > TAKEN_WAIT {
                    return Err(format!("feed listen: {message}"));
                }
                std::thread::sleep(Duration::from_secs(1));
            },
            Ok(Response::Error { message }) if token.is_none() => {
                return Err(format!("feed listen: {message}"));
            },
            // Its token gone (the server restarted, or it was away too
            // long): listen anew.
            Ok(Response::Error { .. }) => {
                token = None;
                after = 0;
            },
            Ok(_) => return Err("feed listen: unexpected answer (an older server?)".into()),
            Err(why) => {
                failed += 1;
                if failed > 30 {
                    return Err(format!("feed listen: {why}"));
                }
                std::thread::sleep(Duration::from_secs(1));
            },
        }
    }
}

/// Every server's agents (asked at once), by name.
fn every_agent(servers: &[Server]) -> Vec<(usize, AgentInfo, String)> {
    let (tx, rx) = mpsc::channel();
    for (index, server) in servers.iter().cloned().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let found = Conn::open(&server).and_then(|conn| Ok((conn.agents()?, conn)));
            let _ = tx.send((index, found));
        });
    }
    drop(tx);
    let mut found: Vec<(usize, Vec<AgentInfo>)> = Vec::new();
    for (index, result) in rx {
        match result {
            Ok((agents, _conn)) => found.push((index, agents)),
            Err(why) => {
                let name = match servers[index].name.as_str() {
                    "" => "this machine's server",
                    name => name,
                };
                eprintln!("artty: couldn't reach {name}: {why}");
            },
        }
    }
    found.sort_by_key(|(index, _)| *index);
    let all: Vec<(usize, AgentInfo)> =
        found.into_iter().flat_map(|(s, list)| list.into_iter().map(move |a| (s, a))).collect();
    let names = feed::names(
        &all.iter().map(|(s, a)| (servers[*s].name.clone(), a.clone())).collect::<Vec<_>>(),
    );
    all.into_iter().zip(names).map(|((s, a), n)| (s, a, n)).collect()
}

fn agents(servers: &[Server], json: bool) -> Result<i32, String> {
    let found = every_agent(servers);
    if json {
        let list: Vec<FeedAgent> = found
            .into_iter()
            .map(|(s, info, name)| FeedAgent { name, server: servers[s].name.clone(), info })
            .collect();
        println!("{}", serde_json::to_string_pretty(&list).unwrap_or_default());
        return Ok(0);
    }
    if found.is_empty() {
        println!("No agents.");
    }
    let width = found.iter().map(|(_, _, n)| n.chars().count() + 1).max().unwrap_or(0);
    for (s, info, name) in &found {
        let state = serde_json::to_value(info.state).unwrap_or_default();
        let place = match servers[*s].name.as_str() {
            "" => info.workspace.clone(),
            server => format!("{server} · {}", info.workspace),
        };
        println!(
            "{:width$}  {:<8} {:<8} {}  ({place}, tab {})",
            format!("@{name}"),
            info.agent,
            state.as_str().unwrap_or_default(),
            info.title,
            info.pane,
        );
    }
    Ok(0)
}

/// Every server's agents and the sources listened for (asked at once), by
/// name: (server, whom, name).
fn every_target(servers: &[Server]) -> Vec<(usize, To, String)> {
    let mut targets: Vec<(usize, To, String)> =
        every_agent(servers).into_iter().map(|(s, a, n)| (s, To::Agent(a.pane), n)).collect();
    let (tx, rx) = mpsc::channel();
    for (index, server) in servers.iter().cloned().enumerate() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let listening = Conn::open(&server).map(|c| c.listening()).unwrap_or_default();
            let _ = tx.send((index, listening));
        });
    }
    drop(tx);
    let mut sources: Vec<(usize, Vec<SourceInfo>)> = rx.into_iter().collect();
    sources.sort_by_key(|(index, _)| *index);
    for (index, list) in sources {
        for source in list {
            let name = feed::source_name(&source.name, &servers[index].name);
            targets.push((index, To::Source(source.name), name));
        }
    }
    targets
}

fn send_to(servers: &[Server], text: &str) -> Result<i32, String> {
    let (to, message) = feed::addressed(text);
    if to.is_empty() {
        return Err(
            "feed send: start with whom it's to (@name; artty feed agents lists them)".into()
        );
    }
    if message.trim().is_empty() {
        return Err("feed send: nothing to send after the names".into());
    }
    let found = every_target(servers);
    let mut chosen = Vec::new();
    for name in &to {
        let at = resolve(name, &found).ok_or_else(|| {
            let known: Vec<String> = found.iter().map(|(_, _, n)| format!("@{n}")).collect();
            match known.is_empty() {
                true => format!("feed send: no agent @{name} (none are running)"),
                false => format!(
                    "feed send: no agent @{name}, nor a source listened for (there are {})",
                    known.join(", ")
                ),
            }
        })?;
        if !chosen.contains(&at) {
            chosen.push(at);
        }
    }
    let mut failed = false;
    for at in chosen {
        let (server, to, name) = &found[at];
        match deliver_to(&servers[*server], to, message) {
            Ok(went) => println!("@{name}: {went}"),
            Err(why) => {
                failed = true;
                eprintln!("artty: @{name}: {why}");
            },
        }
    }
    Ok(if failed { 1 } else { 0 })
}

/// Give the agent in `pane` there `message`, as `artty ask --no-wait`
/// does: the ask's id. (Run in one of this machine's panes, the server
/// names that pane as the sender; elsewhere, it's the user's.)
fn deliver(server: &Server, pane: SessionId, message: &str) -> Result<u64, String> {
    let request = Request::Ask {
        tab: pane,
        text: message.to_owned(),
        raw: false,
        wait: false,
        timeout_secs: None,
        thread: None,
        back: false,
        auto: false,
    };
    match Conn::open(server)?.ask(&request, Duration::from_secs(10))? {
        Response::Ask { ask } => Ok(ask.id),
        _ => Err("unexpected answer".into()),
    }
}

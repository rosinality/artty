//! The server's state: windows of workspaces of tabs of panes, the apps
//! attached to them, and everything that happens to the sessions.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime};

use artty_core::control::{
    AgentInfo, AgentState, AskInfo, AskState, Decision, PaneProcesses, ProcessRow, ReadSource,
    Request, Response, SESSION_ENV, SOCKET_ENV, ServerInfo, ServerUsage, SourceInfo,
    SplitDirection, TabInfo, ThreadItem, WorkspaceInfo,
};
use artty_core::layout::{Axis, Node, PaneId};
use artty_core::pane::{Asleep, Pane, Status};
use artty_core::protocol::{
    AppCommand, ClientMessage, DirEntry, Existing, FileChunk, Listing, OutputHit, PaneSpec,
    PaneState, Query, QueueItem, QueueKind, QueueUpdate, Reply, SelectionOp, ServerExtension,
    ServerMessage, StatusLine, StatusUpdate, TabLayout, UploadError, UploadTo, Uploaded,
    WORKSPACE_COLORS, WindowId, WindowLayout, WindowSummary, WorkspaceId, WorkspaceLayout,
    extension,
};
use artty_core::resume::{Record, Records};
use artty_core::vt::ansi::Progress;
use artty_core::vt::event::Event;
use artty_core::vt::index::Side;
use artty_core::vt::program_status::ProgramState;
use artty_core::vt::selection::SelectionType;
use artty_core::vt::term::TermMode;
use artty_core::{
    Config, Frame, Notice, SavedLayout, SavedPane, SavedState, SavedTab, SavedWindow,
    SavedWindowState, SavedWorkspace, Session, SessionOptions, ShellPhase, TerminalSize, Theme,
    process_tree, processes,
};

use crate::handover::{self, HandedPane};
use crate::inbox::{Inbox, PaneEvents};
use crate::{ClientId, Input, Peer};

/// Each visible pane gets at most one screen update per frame at 120 Hz.
const FRAME_INTERVAL: Duration = Duration::from_millis(8);
/// Typed into within this long, a pane's screen updates go to that app even
/// when its others wait for its link (see [`crate::flow`]): what was typed
/// comes back first.
const TYPED: Duration = Duration::from_secs(1);
/// Used within this long, an app is the one its user is at: notifications go to it alone.
const IN_USE: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SAVE_INTERVAL: Duration = Duration::from_secs(5);
/// An app silent this long (it pings every 5 s) is taken as gone.
const CLIENT_SILENCE: Duration = Duration::from_secs(60);
/// How often the socket is marked as used, for /tmp cleaners (which leave
/// what's newer than days).
const TOUCH_INTERVAL: Duration = Duration::from_secs(3600);
/// A server with no sessions and no app exits after this long.
const IDLE_EXIT: Duration = Duration::from_secs(20);
/// How often a route whose agent isn't there is tried again.
const ROUTE_RETRY: Duration = Duration::from_secs(5);
/// How much CPU and memory history each pane keeps, one sample a second.
const HISTORY: usize = 60;
/// Background commands running at least this long notify when they finish.
const LONG_COMMAND: Duration = Duration::from_secs(10);
/// Shown under a restored pane's old output.
const RESTORED_BANNER: &str = "\r\n\x1b[2m── restored ──\x1b[0m\r\n";
const WOKEN_BANNER: &str = "\r\n\x1b[2m── woken ──\x1b[0m\r\n";

/// How long a pane put to sleep has for its programs to end on a hangup,
/// before they're killed.
const SLEEP_GRACE: Duration = Duration::from_secs(3);
/// Closed tabs kept for reopening.
const CLOSED_TABS: usize = 10;
const DEFAULT_SIZE: TerminalSize =
    TerminalSize { columns: 100, lines: 30, cell_width: 8, cell_height: 18 };

struct Tab {
    title: Option<String>,
    root: Node,
    focused: PaneId,
    zoomed: bool,
    /// Typing goes to every pane.
    broadcast: bool,
}

impl Tab {
    fn new(pane: PaneId) -> Self {
        Self { title: None, root: Node::Pane(pane), focused: pane, zoomed: false, broadcast: false }
    }

    fn visible(&self) -> Vec<PaneId> {
        if self.zoomed { vec![self.focused] } else { self.root.panes() }
    }
}

/// What a workspace gives the panes started in it.
#[derive(Clone, Debug, Default)]
struct Defaults {
    /// New tabs start here, unless the pane they're opened from is inside it.
    root: Option<PathBuf>,
    env: BTreeMap<String, String>,
}

/// A named group of tabs; never empty (it closes with its last tab).
struct Workspace {
    name: Option<String>,
    tabs: Vec<Tab>,
    active: usize,
    collapsed: bool,
    defaults: Defaults,
    color: Option<String>,
    /// Its name when it has none: its git repository or directory.
    title: String,
    /// CPU percent and memory of its panes, as of the last sample.
    usage: (f32, u64),
}

impl Workspace {
    fn new(name: Option<String>, tabs: Vec<Tab>, active: usize) -> Self {
        let active = active.min(tabs.len().saturating_sub(1));
        Self {
            name: name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()),
            tabs,
            active,
            collapsed: false,
            defaults: Defaults::default(),
            color: None,
            title: String::new(),
            usage: (0., 0),
        }
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn layout(&self, id: WorkspaceId) -> WorkspaceLayout {
        WorkspaceLayout {
            id,
            name: self.name.clone(),
            title: self.title.clone(),
            color: self.color.clone(),
            root: self.defaults.root.clone(),
            tabs: self
                .tabs
                .iter()
                .map(|tab| TabLayout {
                    title: tab.title.clone(),
                    root: tab.root.clone(),
                    focused: tab.focused,
                    zoomed: tab.zoomed,
                    broadcast: tab.broadcast,
                })
                .collect(),
            active: self.active,
            collapsed: self.collapsed,
            cpu_percent: self.usage.0,
            memory_bytes: self.usage.1,
        }
    }
}

struct Window {
    /// Its workspaces, in sidebar order; never empty.
    workspaces: Vec<WorkspaceId>,
    /// The workspace whose active tab the window shows.
    active: usize,
    bounds: Option<SavedWindow>,
    /// The apps showing this window (a Mac's, a phone's), the one that last
    /// used it last: its panes take that one's sizes.
    clients: Vec<ClientId>,
    /// The apps it has focus in.
    focused: Vec<ClientId>,
    /// When it last had focus, to find the frontmost window.
    last_focus: Instant,
}

impl Window {
    fn active_workspace(&self) -> Option<WorkspaceId> {
        self.workspaces.get(self.active).copied()
    }

    fn shown(&self) -> bool {
        !self.clients.is_empty()
    }

    /// The app that last used it, whose sizes its panes take (and which
    /// gets what's for the user: a bell, the clipboard, being brought
    /// forward).
    fn driver(&self) -> Option<ClientId> {
        self.clients.last().copied()
    }

    fn focused(&self) -> bool {
        !self.focused.is_empty()
    }

    /// `client` lets it go.
    fn remove_client(&mut self, client: ClientId) {
        self.clients.retain(|&c| c != client);
        self.focused.retain(|&c| c != client);
    }
}

/// A conversation pane's latest changes, numbered (its last
/// [`CONVERSATION_LOG_KEPT`] batches).
#[derive(Default)]
struct ConversationLog {
    /// The last change's number.
    seq: u64,
    changes: VecDeque<(u64, Vec<artty_core::conversation::Change>)>,
}

const CONVERSATION_LOG_KEPT: usize = 2000;

impl ConversationLog {
    /// `changes` kept as the next: their number.
    fn add(&mut self, changes: Vec<artty_core::conversation::Change>) -> u64 {
        self.seq += 1;
        self.changes.push_back((self.seq, changes));
        if self.changes.len() > CONVERSATION_LOG_KEPT {
            self.changes.pop_front();
        }
        self.seq
    }

    /// The changes after number `seq`, if they're all kept (none: too far
    /// back, or a number this log never gave).
    fn after(&self, seq: u64) -> Option<Vec<artty_core::conversation::Change>> {
        let first = self.changes.front().map_or(self.seq + 1, |(first, _)| *first);
        if seq > self.seq || seq + 1 < first {
            return None;
        }
        Some(
            self.changes
                .iter()
                .filter(|(at, _)| *at > seq)
                .flat_map(|(_, changes)| changes.iter().cloned())
                .collect(),
        )
    }
}

struct Client {
    tx: Sender<ServerMessage>,
    /// Its process at the other end of the socket (for `artty attach`, or
    /// `artty server --stdio` relaying a remote app), if the system says.
    pid: Option<i32>,
    /// The queue as last sent (apps taking the `queue` extension).
    queue_sent: Option<QueueUpdate>,
    sources_sent: Option<artty_core::protocol::SourcesUpdate>,
    /// Last screen sent per visible pane, for sending only changes.
    sent: HashMap<PaneId, (Frame, Instant)>,
    dirty: HashSet<PaneId>,
    panes_sent: Vec<PaneState>,
    /// Its windows' layouts as last sent, so a layout goes only when it
    /// changes (this runs after every batch of events: under a flood of
    /// output, thousands a second, which filled a slow link).
    layouts_sent: HashMap<WindowId, WindowLayout>,
    /// Its windows' status lines as last sent (none: empty).
    status_sent: HashMap<WindowId, StatusLine>,
    /// Images it has (by id), so each is sent once.
    images_sent: HashSet<u64>,
    /// Batches of screen updates sent; and how many more may go before it
    /// acknowledges those (more wait, and it gets the newest screens).
    batches_sent: u64,
    flow: crate::flow::Flow,
    /// The pane it last typed into, and when.
    typed: Option<(PaneId, Instant)>,
    /// When it last said anything; and whether it pings (apps do, every
    /// few seconds), so its silence means it's gone.
    last_heard: Instant,
    pings: bool,
    /// When its user last typed, scrolled or brought a window of it forward.
    last_used: Option<Instant>,
    /// The extension kinds it reads (its `Hello`'s).
    extensions: Vec<String>,
    /// A pane whose screens it wants though no window of it shows it
    /// (`peek`).
    peek: Option<PaneId>,
    /// Conversation changes not sent to it yet (it watches them), by pane:
    /// they go with its screen updates, as its link takes them, merged
    /// while they wait (`conversation::merge_into`), so a flood of output
    /// in one waits as its end, not as all of it, ahead of everything else.
    /// With the number of the last change in each.
    conversations_waiting: Vec<(PaneId, Vec<artty_core::conversation::Change>, u64)>,
    /// Panes it shows as their conversations: their screens aren't sent
    /// (`ToServer::ShownAsConversations`).
    shown_as_conversations: HashSet<PaneId>,
}

impl Client {
    /// It reads extension `kind`: only then is it sent (or worked out).
    fn takes(&self, kind: &str) -> bool {
        self.extensions.iter().any(|k| k == kind)
    }

    /// Whether `pane`'s next screen update may go now: its link isn't full,
    /// or it was just typed into there.
    fn may_send(&self, pane: PaneId, now: Instant) -> bool {
        self.flow.open()
            || (self.flow.open_for_typed()
                && self
                    .typed
                    .is_some_and(|(typed, at)| typed == pane && now.duration_since(at) < TYPED))
    }
}

/// About how many bytes `message` takes on the wire, for the window of
/// screen updates (see [`crate::flow`]); not encoding it twice.
fn approx_size(message: &ServerMessage) -> usize {
    match message {
        ServerMessage::Frame { update, .. } => {
            64 + update
                .lines
                .iter()
                .map(|(_, line)| {
                    let runs: usize = line.runs.iter().map(|run| 12 + run.text.len()).sum();
                    let rects = line.backgrounds.len() + line.selection.len() + line.matches.len();
                    8 + runs + 8 * rects + 12 * (line.images.len() + line.underlines.len())
                })
                .sum::<usize>()
        },
        ServerMessage::Image(image) => 64 + image.data.len(),
        ServerMessage::Extension { data, .. } => 32 + data.len(),
        _ => 64,
    }
}

/// Who's waiting for `artty run` to finish.
enum Waiter {
    Command(Sender<Response>),
    App(ClientId, u64),
}

struct PendingRun {
    pane: PaneId,
    waiter: Waiter,
    deadline: Option<Instant>,
}

/// Who's waiting for an ask to be over; at `deadline`, they're told how
/// far it got (it carries on).
/// Someone waiting for asks to be over: `asks[0]` (`artty ask --result`),
/// or the first of `asks` (`all`: every one) for `artty wait`.
struct AskWaiter {
    asks: Vec<u64>,
    all: bool,
    /// Answer with every ask's state (`artty wait`), not one's.
    many: bool,
    waiter: Waiter,
    deadline: Option<Instant>,
}

impl AskWaiter {
    fn one(ask: u64, waiter: Waiter, deadline: Option<Instant>) -> Self {
        AskWaiter { asks: vec![ask], all: false, many: false, waiter, deadline }
    }

    fn over(&self, asks: &crate::asks::Asks) -> bool {
        match self.all {
            true => self.asks.iter().all(|&id| asks.finished(id)),
            false => self.asks.iter().any(|&id| asks.finished(id)),
        }
    }
}

/// The prompts a Claude Code conversation still has, once its transcript's
/// read (see `Server::check_rewinds`).
type KeptPrompts = std::sync::mpsc::Receiver<Option<HashSet<String>>>;

/// Someone waiting for thread entries after `after` (`artty events`).
/// How a post is to be made (`Request::Post`, but its text).
struct Posted {
    source: Option<String>,
    needs_you: bool,
    token: Option<String>,
    to: Option<PaneId>,
    about: Option<PaneId>,
}

/// A source's listener waiting for messages to it.
struct ListenWaiter {
    source: String,
    token: String,
    after: u64,
    waiter: Waiter,
    deadline: Option<Instant>,
}

struct EventWaiter {
    after: u64,
    tab: Option<PaneId>,
    /// Posts too.
    posts: bool,
    waiter: Waiter,
    deadline: Option<Instant>,
}

pub(crate) struct Server {
    socket: PathBuf,
    sink: Arc<dyn Fn(PaneId, Event) + Send + Sync>,
    started: Instant,
    config: Config,
    /// The cursor panes get unless a program picks one: the config's, or the
    /// app's (see `appearance`).
    cursor: artty_core::CursorStyle,
    /// An app sent its colors and cursor: they win over the config file's.
    appearance: bool,
    config_modified: Option<SystemTime>,
    theme: Arc<Theme>,
    agents: Arc<[String]>,
    cli_dir: Option<PathBuf>,
    integration_dir: Option<PathBuf>,
    panes: HashMap<PaneId, Pane>,
    windows: BTreeMap<WindowId, Window>,
    workspaces: BTreeMap<WorkspaceId, Workspace>,
    clients: HashMap<ClientId, Client>,
    runs: Vec<PendingRun>,
    /// `artty ask`s, and who waits for them.
    asks: crate::asks::Asks,
    ask_waiters: Vec<AskWaiter>,
    event_waiters: Vec<EventWaiter>,
    listen_waiters: Vec<ListenWaiter>,
    listeners: crate::listeners::Listeners,
    /// Agents' permission requests, and their hooks waiting for answers.
    approvals: crate::approvals::Approvals,
    approval_waiters: HashMap<crate::approvals::Conn, Waiter>,
    /// Agents' replies not yet read, for the queue.
    replies: crate::queue::Replies,
    posts: crate::posts::Posts,
    /// Since when each pane's agent has waited (Unix ms), for the queue.
    waiting_since: HashMap<PaneId, u64>,
    /// Each agent's thread.
    threads: crate::threads::Threads,
    /// Files agents change: each turn's, and who changed which lately.
    edits: crate::edits::Edits,
    /// Claude Code conversations being read for what was rewound (see
    /// `check_rewinds`): pane, the turn's prompt, and the prompts kept.
    rewinds: Vec<(PaneId, String, KeptPrompts)>,
    /// The pane each agent was started from by another (`artty new
    /// --task` from inside a pane).
    parents: HashMap<PaneId, PaneId>,
    /// The pane whose agent's conversation each copy started from outside
    /// a pane copies (listed under it; not started by it, so not counted
    /// in how deep agents start agents).
    copied_from: HashMap<PaneId, PaneId>,
    /// Tabs put under another's in the sidebar, or under none (`artty
    /// nest`), by pane: over `parents` and `copied_from`.
    nests: HashMap<PaneId, Option<PaneId>>,
    last_kept_nests: Option<String>,
    /// Commands' finishing handed to agents (`artty when`), and the next's id.
    whens: Vec<crate::when::When>,
    routes: Vec<crate::routes::Route>,
    last_kept_routes: Option<String>,
    next_when: u64,
    last_kept_whens: Option<String>,
    /// The worktrees tabs were opened in (`artty new --worktree`), removed
    /// with them if they have no changes.
    worktrees: HashMap<PaneId, crate::worktrees::Worktree>,
    next_pane: PaneId,
    next_window: WindowId,
    next_workspace: WorkspaceId,
    had_panes: bool,
    idle_since: Instant,
    stopping: bool,
    /// Stopping, but save the sessions for the next server to reopen.
    restarting: bool,
    last_poll: Instant,
    last_save: Instant,
    /// When the socket was last marked as used ([`touch`]).
    last_touch: Option<Instant>,
    last_saved: Option<String>,
    /// The asks, and the unread replies, as last kept on disk (see `keep`).
    last_kept: Option<String>,
    last_kept_replies: Option<String>,
    last_kept_parents: Option<String>,
    /// Previous CPU samples (pid → time used, when), for CPU percentages.
    cpu_samples: HashMap<i32, (u64, Instant)>,
    /// Every pane's processes as of the last sample, with history.
    usage: Vec<PaneProcesses>,
    history: HashMap<PaneId, VecDeque<(f32, u64)>>,
    /// The TCP ports each pane's programs listen on, as of the last sample.
    ports: HashMap<PaneId, Vec<u16>>,
    /// Folders apps' files drawers show.
    watches: crate::watch::Watches,
    /// Files being sent by apps, by app and upload.
    uploads: HashMap<(ClientId, u64), Upload>,
    server_usage: Option<ServerUsage>,
    /// The listening socket's descriptor, kept open across a hand-over.
    listener_fd: i32,
    /// Asked to hand over to this build, after answering.
    handover_to: Option<PathBuf>,
    /// Panes taken over from a previous build, until `restored`.
    adopted: Vec<PaneId>,
    /// Taking over from a previous build (see `adopt`).
    taking_over: bool,
    /// The main loop's inbox, for threads of its own (conversation panes').
    inbox: Arc<Inbox>,
    /// Conversation panes' conversations as they stand (see
    /// `artty_core::conversation`), for apps.
    shown: HashMap<PaneId, artty_core::conversation::Shown>,
    /// This run's mark on conversations' change numbers: an app's from
    /// another run (a restart) gets them whole again.
    conversation_epoch: u64,
    /// New sessions' tabs not started (`ClientMessage::NewDraftTab`): a pane
    /// whose program (`true`) has ended, shown as a conversation in
    /// `State::Draft` till `Input::Begin` starts it in its place.
    drafts: HashSet<PaneId>,
    /// The folder each draft was opened in (beside the pane focused then):
    /// its project, as first offered.
    draft_dirs: HashMap<PaneId, PathBuf>,
    /// Drafts starting (their worktree being made): the key of the message
    /// starting each, so it starts once.
    drafts_starting: HashMap<PaneId, String>,
    /// Notices drafts have shown, counted (their items' ids).
    draft_notices: u64,
    /// Each conversation pane's latest changes, numbered, for apps coming
    /// back from a lost connection (`extension::CONVERSATIONS_RESUME`).
    conversation_log: HashMap<PaneId, ConversationLog>,
    /// The keys of the messages apps sent each conversation lately (its last
    /// `RECEIVED_KEPT`), so one sent again isn't sent twice.
    received_keys: HashMap<PaneId, VecDeque<String>>,
    /// Apps sent conversations (`extension::CONVERSATIONS`).
    watching: HashSet<ClientId>,
    /// Conversation panes' handles (see `conversations`), to hand them over.
    conversations: HashMap<PaneId, crate::conversations::Handle>,
    /// Conversation panes a previous build handed over, until placed.
    handed_conversations:
        HashMap<PaneId, (handover::HandedConversation, Option<artty_core::vt::term::TermSnapshot>)>,
    /// Panes a previous build handed over, until their layout places them.
    handed: HashMap<PaneId, (HandedPane, Option<artty_core::vt::term::TermSnapshot>)>,
    /// Panes whose session sends its events under another id (woken
    /// ones'): that id, and the pane.
    events_of: HashMap<u64, PaneId>,
    /// Tabs closed lately, newest last, for reopening.
    closed: Vec<ClosedTab>,
    /// Each app's size for each pane it shows (see [`Window::driver`]).
    sizes: HashMap<(ClientId, PaneId), TerminalSize>,
    /// Windows' status lines, and what goes into them.
    status: crate::status::Status,
}

/// A closed tab as saved, and where it was.
struct ClosedTab {
    workspace: WorkspaceId,
    index: usize,
    tab: SavedTab,
    defaults: Defaults,
}

fn config_modified() -> Option<SystemTime> {
    std::fs::metadata(Config::path()?).ok()?.modified().ok()
}

/// Put an `artty` command on the PATH of shells: a directory holding only a
/// link to this executable.
fn cli_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let link = |dir: &Path| {
        let link = dir.join("artty");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&exe, &link)
    };
    // Panes started by servers from before have /tmp/artty-bin on their
    // PATH (on Linux): keep it leading to this build, if it's ours.
    let legacy = std::env::temp_dir().join("artty-bin");
    if !cfg!(target_os = "macos") && owned(&legacy) {
        let _ = link(&legacy);
    }
    let dir = artty_core::control::private_dir().join("artty-bin");
    std::fs::create_dir_all(&dir).ok()?;
    link(&dir).ok()?;
    Some(dir)
}

/// Whether `path` is this user's (and not a link to something).
fn owned(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid can't fail.
    let uid = unsafe { libc::getuid() };
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == uid)
}

/// Mark `path` as used now, so cleaners of old files in /tmp leave it.
fn touch(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return };
    // SAFETY: a valid C string; null times mean now.
    unsafe { libc::utimes(path.as_ptr(), std::ptr::null()) };
}

/// A workspace's automatic name for a directory: its git repository's, else
/// its own (`~` for home).
fn directory_title(dir: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let repository = dir
        .ancestors()
        .take_while(|d| Some(*d) != home.as_deref())
        .find(|d| d.join(".git").exists());
    match repository.or(Some(dir)) {
        Some(d) if Some(d) == home.as_deref() => "~".to_owned(),
        Some(d) => d
            .file_name()
            .map_or_else(|| d.display().to_string(), |n| n.to_string_lossy().into_owned()),
        None => String::new(),
    }
}

/// A color name artty knows, or `none`/empty for none.
fn workspace_color(color: &str) -> Result<Option<String>, String> {
    let color = color.trim().to_lowercase();
    match color.as_str() {
        "" | "none" => Ok(None),
        c if WORKSPACE_COLORS.contains(&c) => Ok(Some(color)),
        c => Err(format!("unknown color {c} (one of {}, or none)", WORKSPACE_COLORS.join(", "))),
    }
}

fn osascript_notify(title: &str, body: &str) {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let script =
        format!("display notification \"{}\" with title \"{}\"", quote(body), quote(title));
    let _ = std::process::Command::new("osascript")
        .args(["-e", &script])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// A file an app is sending: arriving at `part`, for `dir` as `name`.
struct Upload {
    part: PathBuf,
    dir: PathBuf,
    name: std::ffi::OsString,
    file: std::fs::File,
    place: Place,
}

/// Where a file sent takes its place once whole.
enum Place {
    /// Its name, else `name (1)`... beside a file of it.
    Beside,
    /// Its name, replacing a file of it (if, given, that's unchanged since
    /// this modification time).
    Instead(Option<u64>),
}

/// A file's modification time, in nanoseconds since the epoch (to tell
/// changes apart within a second).
fn modified_time(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(modified.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos() as u64)
}

/// `name` in `dir`, or, if that's taken, `name (1)`, `name (2)`... (before
/// its extension).
fn free_name(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let path = dir.join(name);
    if !path.exists() {
        return path;
    }
    let name = Path::new(name);
    let stem = name.file_stem().unwrap_or(name.as_os_str()).to_string_lossy();
    let extension = name.extension().map(|e| format!(".{}", e.to_string_lossy()));
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){}", extension.as_deref().unwrap_or(""))))
        .find(|path| !path.exists())
        .expect("some number is free")
}

/// The most entries a folder's listing has.
const MAX_LISTED: usize = 5000;

/// The largest part of a file read at once ([`Query::ReadFile`]).
const FILE_CHUNK: usize = 256 * 1024;

/// Uploads are kept for a week.
const UPLOADS_KEPT: Duration = Duration::from_secs(7 * 24 * 3600);

/// Where files apps send go (in a folder of their own each).
fn uploads_dir() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let base = match std::env::var_os("XDG_CACHE_HOME") {
        Some(cache) => PathBuf::from(cache),
        None if cfg!(target_os = "macos") => home.join("Library/Caches"),
        None => home.join(".cache"),
    };
    Some(base.join("artty").join("uploads"))
}

/// Forget uploads older than [`UPLOADS_KEPT`].
fn prune_uploads(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > UPLOADS_KEPT));
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Part of a file, from `offset`, with its length and modification time.
fn read_file(path: &Path, offset: u64) -> Result<FileChunk, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).map_err(|err| err.to_string())?;
    let metadata = file.metadata().map_err(|err| err.to_string())?;
    if !metadata.is_file() {
        return Err("not a file".into());
    }
    file.seek(SeekFrom::Start(offset)).map_err(|err| err.to_string())?;
    let mut data = Vec::with_capacity(FILE_CHUNK);
    file.take(FILE_CHUNK as u64).read_to_end(&mut data).map_err(|err| err.to_string())?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    Ok(FileChunk { data, length: metadata.len(), modified })
}

fn pbcopy(text: &str) {
    use std::io::Write;
    if let Ok(mut child) =
        std::process::Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn()
    {
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

fn pbpaste() -> String {
    std::process::Command::new("pbpaste")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

/// The server's own copy of the build at `executable` (see `server_copy`),
/// once it has said it can take over and reads what this build writes:
/// once `exec`ed there's no way back.
fn handover_copy(executable: &Path) -> std::io::Result<PathBuf> {
    let copy = crate::server_copy(executable)?;
    let out = std::process::Command::new(&copy).args(["server", "--handover-check"]).output()?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if said == crate::handover_check() {
        return Ok(copy);
    }
    let why = match out.status.code() {
        _ if !said.is_empty() => format!("it said {said:?}"),
        Some(code) => format!("it exited with {code}"),
        // Killed at launch, as macOS does with a broken code signature.
        None => format!("it was killed ({})", out.status),
    };
    Err(std::io::Error::other(format!("that build can't take over ({why})")))
}

impl Server {
    pub(crate) fn new(socket: PathBuf, inbox: Arc<Inbox>, listener_fd: i32) -> Self {
        let conversation_inbox = inbox.clone();
        let (config, error) = Config::load();
        if let Some(error) = error {
            log::error!("config: {error}");
        }
        let watches = crate::watch::Watches::new(inbox.clone());
        let status = {
            let inbox = inbox.clone();
            crate::status::Status::new(
                &config.status,
                Arc::new(move |job, result| {
                    let _ = inbox.send(Input::Status(job, result));
                }),
            )
        };
        let sink: Arc<dyn Fn(PaneId, Event) + Send + Sync> =
            Arc::new(move |id, event| inbox.pane_event(id, event));
        let now = Instant::now();
        Self {
            socket,
            sink,
            started: now,
            theme: Arc::new(config.theme()),
            cursor: config.cursor_style,
            appearance: false,
            agents: config.agents.clone().into(),
            config,
            config_modified: config_modified(),
            cli_dir: cli_dir(),
            integration_dir: artty_core::integration::install().ok(),
            panes: HashMap::new(),
            windows: BTreeMap::new(),
            workspaces: BTreeMap::new(),
            clients: HashMap::new(),
            runs: Vec::new(),
            asks: crate::asks::Asks::new(),
            ask_waiters: Vec::new(),
            event_waiters: Vec::new(),
            listen_waiters: Vec::new(),
            listeners: crate::listeners::Listeners::default(),
            approvals: crate::approvals::Approvals::new(),
            approval_waiters: HashMap::new(),
            replies: crate::queue::Replies::new(),
            posts: crate::posts::Posts::default(),
            waiting_since: HashMap::new(),
            threads: crate::threads::Threads::new(crate::store::Store::open()),
            edits: crate::edits::Edits::default(),
            parents: HashMap::new(),
            copied_from: HashMap::new(),
            nests: HashMap::new(),
            last_kept_nests: None,
            whens: Vec::new(),
            routes: Vec::new(),
            last_kept_routes: None,
            next_when: 1,
            last_kept_whens: None,
            rewinds: Vec::new(),
            worktrees: HashMap::new(),
            next_pane: 1,
            next_window: 1,
            sizes: HashMap::new(),
            next_workspace: 1,
            had_panes: false,
            idle_since: now,
            stopping: false,
            restarting: false,
            last_poll: now,
            last_save: now,
            last_touch: None,
            last_saved: None,
            last_kept: None,
            last_kept_replies: None,
            last_kept_parents: None,
            cpu_samples: HashMap::new(),
            usage: Vec::new(),
            history: HashMap::new(),
            uploads: HashMap::new(),
            ports: HashMap::new(),
            watches,
            server_usage: None,
            listener_fd,
            handover_to: None,
            taking_over: false,
            inbox: conversation_inbox,
            shown: HashMap::new(),
            conversation_epoch: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
                ^ (u64::from(std::process::id()) << 32),
            conversation_log: HashMap::new(),
            drafts: HashSet::new(),
            drafts_starting: HashMap::new(),
            draft_dirs: HashMap::new(),
            draft_notices: 0,
            received_keys: HashMap::new(),
            watching: HashSet::new(),
            conversations: HashMap::new(),
            handed_conversations: HashMap::new(),
            handed: HashMap::new(),
            events_of: HashMap::new(),
            adopted: Vec::new(),
            closed: Vec::new(),
            status,
        }
    }

    /// Reopen saved windows (detached until the app attaches).
    pub(crate) fn start(&mut self) {
        if !self.config.restore_sessions {
            return;
        }
        let Some(mut state) = SavedState::load() else { return };
        let hidden = std::mem::take(&mut state.hidden);
        for saved in state.into_windows() {
            let workspaces: Vec<Workspace> =
                saved.workspaces.into_iter().filter_map(|w| self.restore_workspace(w)).collect();
            if !workspaces.is_empty() {
                self.add_window(workspaces, saved.active, saved.window);
            }
        }
        for saved in hidden {
            if let Some(workspace) = self.restore_workspace(saved) {
                self.add_workspace(workspace);
            }
        }
    }

    fn restore_workspace(&mut self, saved: SavedWorkspace) -> Option<Workspace> {
        let defaults = Defaults { root: saved.root, env: saved.env };
        let mut tabs = Vec::new();
        for tab in saved.tabs {
            let Some(root) = self.restore_layout(tab.layout, &defaults) else { continue };
            let panes = root.panes();
            let focused = panes[tab.focused.min(panes.len() - 1)];
            tabs.push(Tab {
                title: tab.title,
                root,
                focused,
                zoomed: tab.zoomed && panes.len() > 1,
                broadcast: false,
            });
        }
        if tabs.is_empty() {
            return None;
        }
        let mut workspace = Workspace::new(saved.name, tabs, saved.active);
        workspace.collapsed = saved.collapsed;
        workspace.color = saved.color.and_then(|c| workspace_color(&c).ok().flatten());
        workspace.defaults = defaults;
        Some(workspace)
    }

    fn add_workspace(&mut self, workspace: Workspace) -> WorkspaceId {
        let id = self.next_workspace;
        self.next_workspace += 1;
        self.workspaces.insert(id, workspace);
        id
    }

    fn add_window(
        &mut self,
        workspaces: Vec<Workspace>,
        active: usize,
        bounds: Option<SavedWindow>,
    ) -> WindowId {
        let workspaces: Vec<WorkspaceId> =
            workspaces.into_iter().map(|w| self.add_workspace(w)).collect();
        self.insert_window(workspaces, active, bounds)
    }

    /// A window of existing workspaces, detached until an app shows it.
    fn insert_window(
        &mut self,
        workspaces: Vec<WorkspaceId>,
        active: usize,
        bounds: Option<SavedWindow>,
    ) -> WindowId {
        let active = active.min(workspaces.len().saturating_sub(1));
        let id = self.next_window;
        self.next_window += 1;
        self.windows.insert(
            id,
            Window {
                workspaces,
                active,
                bounds,
                clients: Vec::new(),
                focused: Vec::new(),
                last_focus: Instant::now(),
            },
        );
        id
    }

    /// A window with one workspace of one tab.
    fn add_window_with(&mut self, pane: PaneId, bounds: Option<SavedWindow>) -> WindowId {
        let workspace = Workspace::new(None, vec![Tab::new(pane)], 0);
        self.add_window(vec![workspace], 0, bounds)
    }

    fn restore_layout(&mut self, layout: SavedLayout, defaults: &Defaults) -> Option<Node> {
        match layout {
            SavedLayout::Pane(saved) => {
                let thread = saved.thread;
                let take_thread = |server: &mut Self, id: PaneId| {
                    if let Some(key) = thread {
                        server.threads.adopt(id, key);
                    }
                    id
                };
                if let Some((handed, snapshot)) =
                    saved.pane.and_then(|id| self.handed_conversations.remove(&id))
                {
                    let id = self.adopt_conversation(handed, snapshot, saved)?;
                    self.adopted.push(id);
                    return Some(Node::Pane(take_thread(self, id)));
                }
                if let Some((handed, snapshot)) = saved.pane.and_then(|id| self.handed.remove(&id))
                {
                    let id = self.adopt_pane(handed, snapshot, saved)?;
                    self.adopted.push(id);
                    return Some(Node::Pane(take_thread(self, id)));
                }
                let id = self.reopen_pane(saved, defaults, None)?;
                Some(Node::Pane(take_thread(self, id)))
            },
            SavedLayout::Split { vertical, ratio, first, second } => {
                match (
                    self.restore_layout(*first, defaults),
                    self.restore_layout(*second, defaults),
                ) {
                    (Some(first), Some(second)) => Some(Node::Split {
                        axis: if vertical { Axis::Vertical } else { Axis::Horizontal },
                        ratio,
                        first: Box::new(first),
                        second: Box::new(second),
                    }),
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            },
        }
    }

    /// Bring a pane back as saved (a restart's, a closed tab's), or a
    /// sleeping one (`into`, its id kept): in its directory, with its
    /// output, running what said how to resume it (OSC 7577), else
    /// resuming its agent. One saved asleep reopens asleep.
    fn reopen_pane(
        &mut self,
        saved: SavedPane,
        defaults: &Defaults,
        into: Option<PaneId>,
    ) -> Option<PaneId> {
        let banner = if into.is_some() { WOKEN_BANNER } else { RESTORED_BANNER };
        let initial_output = (!saved.scrollback.is_empty())
            .then(|| format!("{}{banner}", saved.scrollback).into_bytes());
        if saved.asleep && into.is_none() {
            return self.reopen_asleep(saved, initial_output);
        }
        // A new session's tab: one again (its `true` run anew).
        if saved.draft && into.is_none() {
            let spec = PaneSpec {
                command: Some(vec!["true".to_owned()]),
                cwd: saved.cwd.clone(),
                title: Some("New session".to_owned()),
            };
            let id = self.spawn_pane(spec, None, None, defaults).ok()?;
            self.made_draft(id, saved.cwd.clone());
            return Some(id);
        }
        let program = saved.resume.clone().filter(|_| self.config.resume_programs);
        let agent = saved.agent.clone().filter(|_| self.config.resume_agents && program.is_none());
        let resume = agent.and_then(|agent| {
            self.config.resume.get(&agent.name)?.command(agent.session.as_deref())
        });
        // A conversation the server runs (`acp-in-server`) is resumed as
        // it starts, not typed into a shell.
        let conversation = resume.as_deref().map(crate::conversations::words).filter(|argv| {
            self.config.acp_in_server && crate::conversations::acp_args(argv).is_some()
        });
        let resume = resume.filter(|_| conversation.is_none());
        let spec = PaneSpec {
            command: conversation.or(saved.command.clone()),
            cwd: saved.cwd.clone(),
            title: saved.title.clone(),
        };
        // One a previous build couldn't hand over (a conversation pane, run
        // in that build): started again, as the id it had.
        let keep = into
            .or_else(|| saved.pane.filter(|id| self.taking_over && !self.panes.contains_key(id)));
        let id = self
            .spawn_pane_as(keep, spec, into, initial_output, defaults, program.clone())
            .inspect_err(|err| log::error!("reopening: {err}"))
            .ok()?;
        if let (Some(resume), Some(pane)) = (resume, self.panes.get_mut(&id)) {
            pane.type_when_ready(resume);
        }
        Some(id)
    }

    /// A pane saved asleep, reopened asleep: its output on a terminal whose
    /// program (`true`) ends at once, till it's woken.
    fn reopen_asleep(
        &mut self,
        saved: SavedPane,
        initial_output: Option<Vec<u8>>,
    ) -> Option<PaneId> {
        // (Handed over: as the id it had.)
        let id = match saved.pane.filter(|id| !self.panes.contains_key(id)) {
            Some(id) => id,
            None => {
                self.next_pane += 1;
                self.next_pane - 1
            },
        };
        let options = SessionOptions {
            command: Some(("true".to_owned(), Vec::new())),
            working_directory: saved.cwd.clone().filter(|dir| dir.is_dir()),
            scrollback: Some(self.config.scrollback),
            initial_output,
            cursor_shape: self.cursor.shape(),
            ..Default::default()
        };
        let session =
            Session::spawn(id, options, DEFAULT_SIZE, self.theme.clone(), self.sink.clone())
                .inspect_err(|err| log::error!("reopening asleep: {err}"))
                .ok()?;
        let mut pane =
            Pane::new(session, saved.title.clone(), saved.command.clone(), self.agents.clone());
        // (Asleep since when it was put to sleep, not since this start.)
        let since = saved
            .slept_at
            .and_then(|at| {
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .ok()?
                    .checked_sub(Duration::from_secs(at))
            })
            .and_then(|ago| Instant::now().checked_sub(ago))
            .unwrap_or_else(Instant::now);
        pane.asleep = Some(Asleep { saved, exited: false, wake: false, since });
        pane.refresh();
        self.panes.insert(id, pane);
        self.had_panes = true;
        Some(id)
    }

    /// Put a pane to sleep: its programs end (hung up, as a terminal
    /// closing does), its screen stays, and waking it brings it back as a
    /// restart would. Only one that can be brought back (a program said
    /// how, OSC 7577, or its agent's conversation is known), and that's
    /// idle: no agent at work or waiting, no command running, no ask.
    fn sleep_pane(&mut self, id: PaneId) -> Result<(), String> {
        let busy = !self.asks.pending_ids(Some(id)).is_empty()
            || self.asks.owes_done(id)
            || self.runs.iter().any(|r| r.pane == id);
        let pane = self.panes.get(&id).ok_or("the pane closed")?;
        if pane.asleep.is_some() {
            return Ok(());
        }
        if pane.session.shell_pid().is_none() && !pane.session.runs_here() {
            return Err("its programs run on another machine".into());
        }
        match &pane.status {
            Status::Agent { name, state: AgentState::Working } => {
                return Err(format!("{name} is at work: it sleeps once it's idle"));
            },
            Status::Agent { name, state: AgentState::Waiting } => {
                return Err(format!("{name} is waiting for you"));
            },
            Status::Running { command, interactive: false, .. } => {
                let what = command.as_deref().unwrap_or("a command");
                return Err(format!("{what} is running"));
            },
            _ if busy => return Err("an ask or a run is under way in it".into()),
            _ => {},
        }
        let mut saved = SavedPane {
            thread: self.threads.key_of(id),
            ..pane.saved(self.config.restore_scrollback.max(1000))
        };
        saved.resume = saved.resume.filter(|_| self.config.resume_programs);
        let agent = saved.agent.as_ref().filter(|_| self.config.resume_agents);
        let agent_resumes = agent.is_some_and(|agent| {
            agent.session.is_some()
                && self.config.resume.get(&agent.name).is_some_and(|r| r.session.is_some())
        });
        if saved.resume.is_none() && !agent_resumes {
            return Err(match &saved.agent {
                Some(agent) if agent.session.is_none() => format!(
                    "{}'s conversation isn't known (its hooks haven't reported it)",
                    agent.name
                ),
                Some(agent) => format!("artty doesn't know how to resume {}", agent.name),
                None => "nothing in it said how to bring it back (OSC 7577)".into(),
            });
        }
        saved.asleep = true;
        saved.slept_at =
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).ok().map(|d| d.as_secs());
        let pane = self.panes.get_mut(&id).unwrap();
        pane.asleep = Some(Asleep { saved, exited: false, wake: false, since: Instant::now() });
        pane.refresh();
        pane.session.end_programs(false);
        log::info!("pane {id}: put to sleep");
        self.mark_dirty(id);
        self.save();
        Ok(())
    }

    /// How a pane would be brought back, if it can be (without asking
    /// whether it's idle): the command a program said (OSC 7577), else its
    /// agent's conversation.
    fn bring_back(&self, pane: &Pane) -> Option<Option<String>> {
        if let Some(record) = pane.resume.as_ref().and_then(|r| r.best())
            && self.config.resume_programs
        {
            return Some(Some(artty_core::resume::shown(&record.argv)));
        }
        let Status::Agent { name, .. } = &pane.status else { return None };
        let resumes = self.config.resume.get(name).is_some_and(|r| r.session.is_some());
        (self.config.resume_agents && resumes && pane.agent_session().is_some()).then_some(None)
    }

    /// The panes that can be put to sleep, and those asleep.
    fn resumable(&self) -> Vec<artty_core::control::ResumableInfo> {
        let mut tabs: Vec<_> = self
            .panes
            .iter()
            .filter_map(|(&id, pane)| {
                let (agent, command) = match &pane.asleep {
                    Some(asleep) => (
                        asleep.saved.agent.as_ref().map(|a| a.name.clone()),
                        asleep.saved.resume.as_ref().map(|r| artty_core::resume::shown(&r.argv)),
                    ),
                    None => {
                        let command = self.bring_back(pane)?;
                        let agent = match &pane.status {
                            Status::Agent { name, .. } => Some(name.clone()),
                            _ => None,
                        };
                        (agent, command)
                    },
                };
                let program = agent
                    .clone()
                    .or_else(|| pane.asleep_program())
                    .or_else(|| pane.process.foreground.clone())
                    .unwrap_or_default();
                let workspace = self
                    .place_of(id)
                    .and_then(|(w, _)| self.workspaces.get(&w))
                    .map(|w| w.name.clone().unwrap_or_else(|| w.title.clone()))
                    .unwrap_or_default();
                let title = self
                    .place_of(id)
                    .and_then(|(w, t)| self.workspaces.get(&w)?.tabs.get(t)?.title.clone())
                    .unwrap_or_else(|| pane.title());
                Some(artty_core::control::ResumableInfo {
                    pane: id,
                    title,
                    workspace,
                    program,
                    agent,
                    cwd: match &pane.asleep {
                        Some(asleep) => asleep.saved.cwd.clone(),
                        None => pane.session.cwd(),
                    },
                    command,
                    asleep: pane.asleep.is_some(),
                    idle_secs: pane.idle().as_secs(),
                })
            })
            .collect();
        tabs.sort_by_key(|t| t.pane);
        tabs
    }

    /// Put to sleep what's been quiet `idle` or longer and can be, but
    /// none on screen. The panes put to sleep.
    fn sleep_idle(&mut self, idle: Duration) -> Vec<PaneId> {
        let mut quiet: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.asleep.is_none() && pane.idle() >= idle)
            .filter(|(_, pane)| self.bring_back(pane).is_some())
            .map(|(&id, _)| id)
            .filter(|&id| !self.visible(id))
            .collect();
        quiet.sort_unstable();
        quiet.into_iter().filter(|&id| self.sleep_pane(id).is_ok()).collect()
    }

    /// Wake a sleeping pane: brought back as a restart would, in place
    /// (once its programs have ended).
    fn wake_pane(&mut self, id: PaneId) -> Result<(), String> {
        let pane = self.panes.get_mut(&id).ok_or("the pane closed")?;
        let Some(asleep) = &mut pane.asleep else { return Err("it isn't asleep".into()) };
        if !asleep.exited {
            asleep.wake = true;
            return Ok(());
        }
        let saved = SavedPane { asleep: false, ..asleep.saved.clone() };
        let defaults = self
            .place_of(id)
            .and_then(|(workspace, _)| Some(self.workspaces.get(&workspace)?.defaults.clone()))
            .unwrap_or_default();
        log::info!("pane {id}: woken");
        // Its agent starts anew: how its last turn went is no matter.
        self.asks.woke(id);
        self.reopen_pane(saved, &defaults, Some(id)).ok_or("it couldn't be started again")?;
        self.mark_dirty(id);
        self.save();
        Ok(())
    }

    /// A sleeping pane's programs have ended: say so on its screen, and
    /// wake it if that was asked meanwhile.
    fn fell_asleep(&mut self, id: PaneId) {
        let Some(pane) = self.panes.get_mut(&id) else { return };
        let what = pane.asleep_program();
        // (Its end can be told twice: the child's exit, the PTY closing.)
        let Some(asleep) = pane.asleep.as_mut().filter(|a| !a.exited) else { return };
        asleep.exited = true;
        let wake = asleep.wake;
        let what = what.map_or(String::new(), |what| format!("{what} "));
        // (Out of a full-screen program's screen, if it left without; no
        // cursor, as nothing's typed there.)
        let note = format!(
            "\x1b[?1049l\x1b[0m\r\n\x1b[2m── {what}asleep · a key wakes it ──\x1b[0m\x1b[?25l"
        );
        pane.session.show(note.as_bytes());
        pane.session.let_go();
        self.mark_dirty(id);
        if wake && let Err(err) = self.wake_pane(id) {
            log::error!("pane {id}: waking: {err}");
        }
    }

    /// Text for a pane asleep, for what's typed into it (an ask wakes it):
    /// what to do instead.
    fn asleep_error(&self, id: PaneId) -> Option<String> {
        self.panes.get(&id)?.asleep.as_ref()?;
        Some(format!("tab {id} is asleep: wake it first (artty wake {id})"))
    }

    // Panes, tabs, windows.

    /// Start a session for a new pane (not yet placed in a tab), with its
    /// workspace's defaults. It starts in `spec.cwd`, else in `near`'s
    /// directory if that's inside the workspace's root, else in the root.
    fn spawn_pane(
        &mut self,
        spec: PaneSpec,
        near: Option<PaneId>,
        initial_output: Option<Vec<u8>>,
        defaults: &Defaults,
    ) -> Result<PaneId, String> {
        self.spawn_pane_as(None, spec, near, initial_output, defaults, None)
    }

    /// [`Self::spawn_pane`], as pane `into` (a woken one: it replaces it),
    /// running `program` (a resume record) once its shell has started (or
    /// as the first process, if it was that, or its shell can't).
    fn spawn_pane_as(
        &mut self,
        into: Option<PaneId>,
        spec: PaneSpec,
        near: Option<PaneId>,
        initial_output: Option<Vec<u8>>,
        defaults: &Defaults,
        program: Option<Record>,
    ) -> Result<PaneId, String> {
        let id = into.unwrap_or_else(|| {
            self.next_pane += 1;
            self.next_pane - 1
        });
        // In place of an earlier session: its events under an id of their
        // own, so the earlier one's last (its end) aren't taken for its.
        let events = into.map(|id| {
            let events = self.next_pane;
            self.next_pane += 1;
            self.events_of.retain(|_, p| *p != id);
            self.events_of.insert(events, id);
            events
        });
        let explicit = spec.command.clone().filter(|c| !c.is_empty());
        // `artty acp …`, run by the server itself (see `conversations`).
        let conversation = explicit
            .as_deref()
            .filter(|_| self.config.acp_in_server)
            .and_then(crate::conversations::acp_args)
            .map(<[String]>::to_vec);
        let mut command =
            explicit.clone().or_else(|| Some(self.config.shell.clone())).filter(|c| !c.is_empty());
        let near_cwd = near.and_then(|near| self.panes.get(&near)?.session.cwd());
        let cwd = spec.cwd.or(match (&defaults.root, near_cwd) {
            (Some(root), Some(dir)) if dir.starts_with(root) => Some(dir),
            (Some(root), _) => Some(root.clone()),
            (None, dir) => dir,
        });

        let mut env: HashMap<String, String> =
            defaults.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        // A program resumed: in its directory (gone, it isn't), at its
        // shell's first prompt, else as the first process.
        let program = program.filter(|p| p.cwd.as_ref().is_none_or(|dir| dir.is_dir()));
        let cwd = program.as_ref().and_then(|p| p.cwd.clone()).or(cwd);
        if let Some(program) = &program {
            let integrated = self.config.shell_integration && self.integration_dir.is_some();
            let in_shell = (!program.first)
                .then(|| artty_core::integration::write_args(&resume_dir(), &program.argv).ok())
                .flatten()
                .and_then(|file| {
                    let shell = artty_core::integration::resume_in_shell(
                        command.as_deref(),
                        integrated,
                        &file,
                    );
                    if shell.is_none() {
                        let _ = std::fs::remove_file(&file);
                    }
                    shell
                });
            match in_shell {
                Some(injection) => {
                    env.extend(injection.env);
                    command = injection.command.or(command);
                },
                None => command = Some(program.argv.clone()),
            }
        }
        // Its own resume token (none as root: a program could have it run
        // something as root later).
        // SAFETY: geteuid can't fail.
        let token = (self.config.resume_programs && unsafe { libc::geteuid() } != 0)
            .then(artty_core::resume::new_token)
            .and_then(Result::ok);
        if let Some(token) = &token {
            env.insert(artty_core::resume::TOKEN_ENV.to_owned(), token.clone());
        }
        if self.config.shell_integration
            && conversation.is_none()
            && let Some(dir) = &self.integration_dir
            && let Some(injection) = artty_core::integration::inject(dir, command.as_deref())
        {
            env.extend(injection.env);
            command = injection.command.or(command);
        }
        env.insert(SESSION_ENV.to_owned(), id.to_string());
        env.insert(SOCKET_ENV.to_owned(), self.socket.display().to_string());
        if let Some(dir) = &self.cli_dir {
            let path = std::env::var("PATH").unwrap_or_default();
            env.insert("PATH".to_owned(), format!("{}:{path}", dir.display()));
            // Off a Mac, web pages programs open (logins, docs) open on the
            // app's machine, unless a browser is set.
            // (Programs split it into words.)
            let artty = dir.join("artty").display().to_string();
            if !cfg!(target_os = "macos")
                && std::env::var_os("BROWSER").is_none()
                && !artty.contains(char::is_whitespace)
            {
                env.insert("BROWSER".to_owned(), format!("{artty} open"));
            }
        }
        let size =
            near.and_then(|p| self.panes.get(&p)).map_or(DEFAULT_SIZE, |pane| pane.session.size());
        let pane_env: Vec<(String, String)> =
            env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let conversation_cwd = cwd.clone();
        let options = SessionOptions {
            command: command.map(|mut c| (c.remove(0), c)),
            working_directory: cwd.filter(|dir| dir.is_dir()),
            env,
            scrollback: Some(self.config.scrollback),
            initial_output,
            cursor_shape: self.cursor.shape(),
            events,
            snapshot: None,
        };
        let session = match &conversation {
            Some(args) => {
                let start = crate::conversations::Start {
                    id,
                    args,
                    cwd: conversation_cwd,
                    env: pane_env,
                    adapters: &self.config.acp,
                    socket: &self.socket,
                    cli_dir: self.cli_dir.as_deref(),
                    updates: self.conversation_updates(id),
                    version: self.config.acp_version,
                };
                let (session, handle) = crate::conversations::start(
                    start,
                    options,
                    size,
                    self.theme.clone(),
                    self.sink.clone(),
                )?;
                self.conversations.insert(id, handle);
                session
            },
            None => Session::spawn(id, options, size, self.theme.clone(), self.sink.clone())
                .map_err(|err| format!("failed to start: {err}"))?,
        };
        let mut pane = Pane::new(session, spec.title, explicit, self.agents.clone());
        pane.resume = token.map(Records::new);
        if let (Some(records), Some(program)) = (&mut pane.resume, program) {
            records.carry(program);
        }
        self.panes.insert(id, pane);
        self.had_panes = true;
        Ok(id)
    }

    /// A conversation pane's conversation changed: kept, and sent to the
    /// apps that asked for conversations.
    fn conversation_changed(
        &mut self,
        pane: PaneId,
        changes: Vec<artty_core::conversation::Change>,
    ) {
        use artty_core::conversation::Change;
        let ended = changes.iter().any(|c| matches!(c, Change::Ended));
        let changes = self.turn_times(pane, changes);
        let shown = self.shown.entry(pane).or_default();
        for change in &changes {
            shown.apply(change);
        }
        let log = self.conversation_log.entry(pane).or_default();
        let seq = log.add(changes.clone());
        if ended {
            self.shown.remove(&pane);
            self.conversation_log.remove(&pane);
            self.received_keys.remove(&pane);
        }
        // (Sent with the next updates: see `push_updates`.)
        for client in &self.watching {
            let Some(client) = self.clients.get_mut(client) else { continue };
            let at = match client.conversations_waiting.iter().position(|(p, ..)| *p == pane) {
                Some(at) => at,
                None => {
                    client.conversations_waiting.push((pane, Vec::new(), seq));
                    client.conversations_waiting.len() - 1
                },
            };
            let (_, waiting, last) = &mut client.conversations_waiting[at];
            *last = seq;
            for change in &changes {
                artty_core::conversation::merge_into(waiting, change.clone());
            }
        }
    }

    /// `changes` with the turn's times after each change of state that
    /// starts or ends one (`Change::Turn`), as this server saw them.
    fn turn_times(
        &self,
        pane: PaneId,
        changes: Vec<artty_core::conversation::Change>,
    ) -> Vec<artty_core::conversation::Change> {
        use artty_core::conversation::{Change, Turn};
        let shown = self.shown.get(&pane);
        let mut state = shown.and_then(|s| s.state.clone());
        let mut turn = shown.and_then(|s| s.turn);
        let mut out = Vec::with_capacity(changes.len() + 1);
        for change in changes {
            match &change {
                Change::Started { .. } => (state, turn) = (None, None),
                Change::State(new) => {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as u64);
                    let changed = Turn::after(turn, state.as_ref(), new, now);
                    state = Some(new.clone());
                    if let Some(changed) = changed {
                        turn = Some(changed);
                        out.push(change);
                        out.push(Change::Turn(changed));
                        continue;
                    }
                },
                _ => {},
            }
            out.push(change);
        }
        out
    }

    /// A new session's tab in `window` (`workspace`, else its active one):
    /// not started, shown as a draft conversation (its agent and folder to
    /// be chosen in it), its pane's program (`true`) over at once.
    fn new_draft_tab(
        &mut self,
        window: WindowId,
        workspace: Option<WorkspaceId>,
    ) -> Result<PaneId, String> {
        let spec = PaneSpec {
            command: Some(vec!["true".to_owned()]),
            cwd: None,
            title: Some("New session".to_owned()),
        };
        let near = workspace
            .and_then(|w| self.workspaces.get(&w)?.active_tab().map(|t| t.focused))
            .or_else(|| self.window_focused_pane(window));
        let dir = near.and_then(|near| self.panes.get(&near)?.session.cwd());
        let id = self.open_tab_running(window, workspace, spec, true, None)?;
        self.made_draft(id, dir);
        Ok(id)
    }

    /// Pane `id` (its program `true`) made a new session's tab, opened in
    /// `dir`.
    fn made_draft(&mut self, id: PaneId, dir: Option<PathBuf>) {
        use artty_core::conversation::{Change, State};
        self.drafts.insert(id);
        if let Some(dir) = dir {
            self.draft_dirs.insert(id, dir);
        }
        let started = Change::Started {
            agent: String::new(),
            parent: None,
            title: Some("New session".into()),
        };
        self.conversation_changed(id, vec![started, Change::State(State::Draft)]);
    }

    /// Message `key` an app sent to `pane`'s conversation: said to be had
    /// (again, if it was already: the app missed that), and the message to
    /// send it, only the first time.
    fn keyed_message(
        &mut self,
        pane: PaneId,
        key: String,
        text: String,
        files: Vec<String>,
    ) -> Option<artty_core::conversation::Input> {
        use artty_core::conversation::{Change, Input};
        if !self.conversations.contains_key(&pane) {
            return None;
        }
        let keys = self.received_keys.entry(pane).or_default();
        let had = keys.contains(&key);
        if !had {
            keys.push_back(key.clone());
            if keys.len() > artty_core::conversation::RECEIVED_KEPT {
                keys.pop_front();
            }
        }
        self.conversation_changed(pane, vec![Change::Received(key)]);
        (!had).then_some(Input::Send { text, files })
    }

    /// `Input::Begin`: a new session's tab started, in place (its worktree
    /// made first, off the loop); sent again once it has, its message (kept
    /// once by its key).
    fn begin(&mut self, pane: PaneId, begin: artty_core::conversation::Input) {
        use artty_core::conversation::Input;
        let Input::Begin { agent, cwd, worktree, terminal, key, text, files } = begin else {
            return;
        };
        if !self.drafts.contains(&pane) {
            // Started already: the message, if it's one, as any keyed one.
            if !terminal
                && let Some(input) = self.keyed_message(pane, key, text, files)
                && let Some(handle) = self.conversations.get(&pane)
            {
                handle.input(input);
            }
            return;
        }
        if self.drafts_starting.contains_key(&pane) {
            return;
        }
        let folder = PathBuf::from(&cwd);
        if !folder.is_dir() {
            return self.draft_failed(pane, &key, format!("{cwd} isn't a folder on this machine"));
        }
        let Some(branch) = worktree else {
            return self.start_draft(pane, agent, folder, None, terminal, key, text, files);
        };
        if let Err(why) = crate::worktrees::check_name(&branch) {
            return self.draft_failed(pane, &key, why.replace("--worktree ", "the branch "));
        }
        self.drafts_starting.insert(pane, key.clone());
        let inbox = self.inbox.clone();
        let begin =
            Input::Begin { agent, cwd, worktree: Some(branch.clone()), terminal, key, text, files };
        let _ = std::thread::Builder::new().name("artty-worktree".into()).spawn(move || {
            let made = crate::worktrees::repo_of(&folder)
                .map_err(|why| why.replace("--worktree: ", ""))
                .and_then(|repo| {
                    let dir = crate::worktrees::dir_for(&repo, &branch);
                    crate::worktrees::make(&repo, &dir, &branch)?;
                    Ok(crate::worktrees::Worktree { repo, dir })
                });
            let _ = inbox.send(crate::Input::DraftWorktree(pane, made, begin));
        });
    }

    /// A new session's worktree made (or not): it starts there (or stays a
    /// draft, saying why).
    fn worktree_made(
        &mut self,
        pane: PaneId,
        made: Result<crate::worktrees::Worktree, String>,
        begin: artty_core::conversation::Input,
    ) {
        use artty_core::conversation::Input;
        let Input::Begin { agent, cwd, terminal, key, text, files, .. } = begin else { return };
        match made {
            Ok(tree) => self.start_draft(
                pane,
                agent,
                PathBuf::from(cwd),
                Some(tree),
                terminal,
                key,
                text,
                files,
            ),
            Err(why) => self.draft_failed(pane, &key, why),
        }
    }

    /// A new session's tab started in place: `agent` in `cwd` (or the
    /// worktree), as a conversation with its first message, or in its
    /// terminal UI.
    #[allow(clippy::too_many_arguments)]
    fn start_draft(
        &mut self,
        pane: PaneId,
        agent: String,
        cwd: PathBuf,
        tree: Option<crate::worktrees::Worktree>,
        terminal: bool,
        key: String,
        text: String,
        files: Vec<String>,
    ) {
        use artty_core::conversation::Change;
        self.drafts_starting.remove(&pane);
        // (Closed meanwhile: nothing to start; its worktree let go.)
        if !self.drafts.contains(&pane) || !self.panes.contains_key(&pane) {
            if let Some(tree) = tree {
                crate::worktrees::remove(tree);
            }
            return;
        }
        let dir = tree.as_ref().map_or_else(|| cwd.clone(), |tree| tree.dir.clone());
        let defaults = self
            .place_of(pane)
            .and_then(|(workspace, _)| Some(self.workspaces.get(&workspace)?.defaults.clone()))
            .unwrap_or_default();
        let (spec, program) = if terminal {
            let program = artty_core::launch::KINDS
                .iter()
                .find(|kind| kind.id == agent)
                .map_or_else(|| agent.clone(), |kind| kind.program.to_owned());
            let spec = PaneSpec { command: None, cwd: Some(dir), title: None };
            (spec, Some(Record { argv: vec![program], cwd: None, first: false }))
        } else {
            if !self.config.acp_in_server {
                let why = "conversations run in terminals here (acp-in-server is off): \
                           start it with artty new --agent";
                return self.draft_failed(pane, &key, why.to_owned());
            }
            let mut command = vec![format!("{agent}-acp")];
            self.acp_command(&mut command, false);
            if command.len() == 1 {
                let why = format!("{agent} has no adapter here (the acp.{agent} setting)");
                return self.draft_failed(pane, &key, why);
            }
            (PaneSpec { command: Some(command), cwd: Some(dir), title: None }, None)
        };
        self.drafts.remove(&pane);
        self.draft_dirs.remove(&pane);
        if let Err(why) = self.spawn_pane_as(Some(pane), spec, None, None, &defaults, program) {
            self.drafts.insert(pane);
            if let Some(tree) = tree {
                crate::worktrees::remove(tree);
            }
            return self.draft_failed(pane, &key, why);
        }
        if let Some(tree) = tree {
            self.worktrees.insert(pane, tree);
        }
        self.mark_dirty(pane);
        if terminal {
            // No conversation: the draft's is over (the message, had).
            self.conversation_changed(pane, vec![Change::Received(key), Change::Ended]);
        } else if let Some(input) = {
            // Started (said with its message's being had, so the app never
            // takes that for a draft that didn't start).
            let starting = Change::State(artty_core::conversation::State::Starting);
            self.conversation_changed(pane, vec![starting]);
            self.keyed_message(pane, key, text, files)
        } && let Some(handle) = self.conversations.get(&pane)
        {
            // (Held till the agent's ready, as any message then.)
            handle.input(input);
        }
        self.save();
    }

    /// A new session's tab that couldn't start: still a draft, saying why;
    /// its message had (the app puts it back in the box).
    fn draft_failed(&mut self, pane: PaneId, key: &str, why: String) {
        use artty_core::conversation::{Change, Item};
        self.drafts_starting.remove(&pane);
        self.draft_notices += 1;
        let id = format!("draft-{}", self.draft_notices);
        let item =
            Item::Notice { text: format!("Couldn't start: {why}"), severity: Some("error".into()) };
        self.conversation_changed(
            pane,
            vec![Change::Item { id, item }, Change::Received(key.to_owned())],
        );
    }

    /// A conversation's change sent to `client`: numbered if it reads
    /// them so (`extension::CONVERSATIONS_RESUME`).
    fn conversation_message(
        &self,
        client: ClientId,
        mut changed: artty_core::conversation::Changed,
        seq: u64,
    ) -> ServerMessage {
        use artty_core::protocol::extension;
        let takes = |kind| self.clients.get(&client).is_some_and(|c| c.takes(kind));
        // (Turns' times only to an app that reads them.)
        if !takes(extension::CONVERSATION_TURNS) {
            changed.changes.retain(|c| !c.is_turn());
        }
        let numbered = takes(extension::CONVERSATIONS_RESUME);
        match numbered {
            true => ServerExtension::ConversationAt(artty_core::conversation::ChangedAt {
                changed,
                epoch: self.conversation_epoch,
                seq,
            })
            .message(),
            false => ServerExtension::Conversation(changed).message(),
        }
    }

    /// Where a conversation pane's thread tells its conversation's changes.
    fn conversation_updates(&self, pane: PaneId) -> artty_acp::tab::Updates {
        let inbox = self.inbox.clone();
        Arc::new(move |changes| {
            let _ = inbox.send(Input::Conversation(pane, changes));
        })
    }

    /// The workspace and tab holding a pane.
    fn place_of(&self, pane: PaneId) -> Option<(WorkspaceId, usize)> {
        self.workspaces.iter().find_map(|(&id, workspace)| {
            workspace.tabs.iter().position(|tab| tab.root.contains(pane)).map(|tab| (id, tab))
        })
    }

    /// The window showing a workspace, and the workspace's place in it.
    fn window_of_workspace(&self, workspace: WorkspaceId) -> Option<(WindowId, usize)> {
        self.windows.iter().find_map(|(&id, window)| {
            window.workspaces.iter().position(|&w| w == workspace).map(|i| (id, i))
        })
    }

    fn window_of(&self, pane: PaneId) -> Option<WindowId> {
        self.window_of_workspace(self.place_of(pane)?.0).map(|(window, _)| window)
    }

    fn active_tab(&self, window: WindowId) -> Option<&Tab> {
        self.workspaces.get(&self.windows.get(&window)?.active_workspace()?)?.active_tab()
    }

    fn active_tab_mut(&mut self, window: WindowId) -> Option<&mut Tab> {
        let workspace = self.workspaces.get_mut(&self.windows.get(&window)?.active_workspace()?)?;
        workspace.tabs.get_mut(workspace.active)
    }

    fn window_visible(&self, window: WindowId) -> Vec<PaneId> {
        self.active_tab(window).map(Tab::visible).unwrap_or_default()
    }

    fn window_focused_pane(&self, window: WindowId) -> Option<PaneId> {
        self.active_tab(window).map(|tab| tab.focused)
    }

    fn window_layout(&self, window: &Window) -> WindowLayout {
        WindowLayout {
            workspaces: window
                .workspaces
                .iter()
                .filter_map(|&id| Some(self.workspaces.get(&id)?.layout(id)))
                .collect(),
            active: window.active,
            hidden: self.workspaces.keys().filter(|&&id| !self.on_screen(id)).count(),
        }
    }

    /// Whether a workspace is in a window the app shows.
    fn on_screen(&self, workspace: WorkspaceId) -> bool {
        self.window_of_workspace(workspace).is_some_and(|(window, _)| self.windows[&window].shown())
    }

    /// The window the user last used.
    fn frontmost(&self) -> Option<WindowId> {
        let attached = self.windows.iter().filter(|(_, w)| w.shown());
        attached
            .max_by_key(|(_, w)| w.last_focus)
            .or_else(|| self.windows.iter().max_by_key(|(_, w)| w.last_focus))
            .map(|(&id, _)| id)
    }

    fn focused_pane(&self) -> Option<PaneId> {
        self.window_focused_pane(self.frontmost()?)
    }

    /// Windows the user is looking at.
    fn seen_windows(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.windows.iter().filter(|(_, w)| w.focused()).map(|(&id, _)| id)
    }

    /// Whether the user can see a pane right now.
    fn visible(&self, pane: PaneId) -> bool {
        self.seen_windows().any(|w| self.window_visible(w).contains(&pane))
    }

    /// Show a workspace's tab in its window.
    fn select_tab(&mut self, workspace: WorkspaceId, tab: usize) {
        let Some(state) = self.workspaces.get_mut(&workspace).filter(|w| tab < w.tabs.len()) else {
            return;
        };
        state.active = tab;
        if let Some((window, index)) = self.window_of_workspace(workspace) {
            self.windows.get_mut(&window).unwrap().active = index;
        }
    }

    /// Open a tab at the end of `workspace`, or of the window's active one.
    fn open_tab(
        &mut self,
        window: WindowId,
        workspace: Option<WorkspaceId>,
        spec: PaneSpec,
        focus: bool,
    ) -> Result<PaneId, String> {
        self.open_tab_running(window, workspace, spec, focus, None)
    }

    /// [`Self::open_tab`], its shell running `program` at its first prompt.
    fn open_tab_running(
        &mut self,
        window: WindowId,
        workspace: Option<WorkspaceId>,
        spec: PaneSpec,
        focus: bool,
        program: Option<Record>,
    ) -> Result<PaneId, String> {
        let workspace = match workspace {
            Some(workspace) => workspace,
            None => self
                .windows
                .get(&window)
                .and_then(Window::active_workspace)
                .ok_or("no such window")?,
        };
        if !self.workspaces.contains_key(&workspace) {
            return Err("no such workspace".into());
        }
        let near = self.workspaces[&workspace]
            .active_tab()
            .map(|t| t.focused)
            .or_else(|| self.window_focused_pane(window));
        let defaults = self.workspaces[&workspace].defaults.clone();
        let id = self.spawn_pane_as(None, spec, near, None, &defaults, program)?;
        let state = self.workspaces.get_mut(&workspace).unwrap();
        state.tabs.push(Tab::new(id));
        let tab = state.tabs.len() - 1;
        if focus {
            self.select_tab(workspace, tab);
        }
        Ok(id)
    }

    /// A workspace with one tab, after the window's others.
    fn new_workspace(
        &mut self,
        window: WindowId,
        name: Option<String>,
        spec: PaneSpec,
        focus: bool,
    ) -> Result<(WorkspaceId, PaneId), String> {
        if !self.windows.contains_key(&window) {
            return Err("no such window".into());
        }
        let (workspace, pane) = self.create_workspace(name, spec)?;
        let state = self.windows.get_mut(&window).unwrap();
        state.workspaces.push(workspace);
        if focus {
            state.active = state.workspaces.len() - 1;
        }
        Ok((workspace, pane))
    }

    /// A workspace (in no window yet) with one tab. A directory given for
    /// it becomes its root; otherwise it starts in your home directory.
    fn create_workspace(
        &mut self,
        name: Option<String>,
        spec: PaneSpec,
    ) -> Result<(WorkspaceId, PaneId), String> {
        let defaults =
            Defaults { root: spec.cwd.clone().filter(|dir| dir.is_dir()), env: BTreeMap::new() };
        let spec = PaneSpec {
            cwd: spec.cwd.or_else(|| std::env::var_os("HOME").map(PathBuf::from)),
            ..spec
        };
        let pane = self.spawn_pane(spec, None, None, &defaults)?;
        let mut workspace = Workspace::new(name, vec![Tab::new(pane)], 0);
        workspace.defaults = defaults;
        let id = self.add_workspace(workspace);
        self.refresh_title(id);
        Ok((id, pane))
    }

    /// Work out a workspace's automatic name from its root, or from the
    /// directory its active tab is in.
    fn refresh_title(&mut self, id: WorkspaceId) {
        let Some(workspace) = self.workspaces.get(&id) else { return };
        let dir = workspace.defaults.root.clone().or_else(|| {
            let pane = workspace.active_tab()?.focused;
            self.panes.get(&pane)?.session.cwd()
        });
        let title = dir.map(|dir| directory_title(&dir)).unwrap_or_default();
        self.workspaces.get_mut(&id).unwrap().title = title;
    }

    fn split(
        &mut self,
        target: PaneId,
        axis: Axis,
        spec: PaneSpec,
        focus: bool,
    ) -> Result<PaneId, String> {
        let (workspace, tab) = self.place_of(target).ok_or_else(|| format!("no pane {target}"))?;
        let defaults = self.workspaces[&workspace].defaults.clone();
        let id = self.spawn_pane(spec, Some(target), None, &defaults)?;
        let tab_state = &mut self.workspaces.get_mut(&workspace).unwrap().tabs[tab];
        tab_state.root.split(target, id, axis);
        tab_state.zoomed = false;
        if focus {
            tab_state.focused = id;
            self.select_tab(workspace, tab);
        }
        Ok(id)
    }

    fn focus_pane(&mut self, pane: PaneId) {
        let Some((workspace, tab)) = self.place_of(pane) else { return };
        let before = self.focused_pane();
        self.select_tab(workspace, tab);
        let tab = &mut self.workspaces.get_mut(&workspace).unwrap().tabs[tab];
        if tab.zoomed && tab.focused != pane {
            tab.zoomed = false;
        }
        tab.focused = pane;
        self.report_focus_change(before);
    }

    /// Tell programs that track focus (vim, etc.) that it moved.
    fn report_focus_change(&self, before: Option<PaneId>) {
        let after = self.focused_pane();
        let window_focused =
            self.frontmost().and_then(|w| self.windows.get(&w)).is_some_and(Window::focused);
        if before != after && window_focused {
            self.report_focus(before, false);
            self.report_focus(after, true);
        }
    }

    fn report_focus(&self, pane: Option<PaneId>, focused: bool) {
        if let Some(pane) = pane.and_then(|id| self.panes.get(&id))
            && pane.session.mode().contains(TermMode::FOCUS_IN_OUT)
        {
            pane.session.write(if focused { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
        }
    }

    /// Close a pane; its tab closes with its last pane, its workspace with
    /// its last tab, and its window with its last workspace.
    fn close_pane(&mut self, pane: PaneId) {
        self.panes.remove(&pane);
        self.events_of.retain(|_, p| *p != pane);
        self.fail_runs(pane, "the pane closed");
        let Some((workspace, tab)) = self.place_of(pane) else { return };
        let tab_state = &mut self.workspaces.get_mut(&workspace).unwrap().tabs[tab];
        let order = tab_state.root.panes();
        let root = std::mem::replace(&mut tab_state.root, Node::Pane(pane));
        match root.without(pane) {
            Some(root) => {
                let remaining = root.panes();
                if tab_state.focused == pane {
                    let position = order.iter().position(|&p| p == pane).unwrap_or(0);
                    tab_state.focused = remaining[position.min(remaining.len() - 1)];
                }
                if remaining.len() == 1 {
                    tab_state.zoomed = false;
                }
                tab_state.root = root;
            },
            None => {
                self.take_tab(workspace, tab);
            },
        }
    }

    fn end_panes(&mut self, panes: Vec<PaneId>) {
        for pane in panes {
            self.panes.remove(&pane);
            self.events_of.retain(|_, p| *p != pane);
            self.fail_runs(pane, "the pane closed");
        }
    }

    fn close_tab(&mut self, workspace: WorkspaceId, tab: usize) {
        if let Some(tab) = self.take_tab(workspace, tab) {
            self.end_panes(tab.root.panes());
        }
    }

    /// Keep a tab about to close, to reopen: its layout, directories,
    /// recent output and agents, as a restart would bring them back.
    fn remember_closed(&mut self, workspace: WorkspaceId, index: usize) {
        let Some(state) = self.workspaces.get(&workspace) else { return };
        let Some(tab) = state.tabs.get(index) else { return };
        let saved = SavedTab {
            title: tab.title.clone(),
            layout: self.saved_layout(&tab.root, false),
            focused: tab.root.panes().iter().position(|&id| id == tab.focused).unwrap_or(0),
            zoomed: tab.zoomed,
        };
        let defaults = state.defaults.clone();
        if self.closed.len() == CLOSED_TABS {
            self.closed.remove(0);
        }
        self.closed.push(ClosedTab { workspace, index, tab: saved, defaults });
    }

    /// Bring back the tab closed last, where it was (or in the window's
    /// active workspace if that one is gone), and show it.
    fn reopen_closed_tab(&mut self, window: WindowId) {
        let Some(closed) = self.closed.pop() else { return };
        let workspace = match self.workspaces.contains_key(&closed.workspace) {
            true => closed.workspace,
            false => match self.windows.get(&window).and_then(Window::active_workspace) {
                Some(workspace) => workspace,
                None => return,
            },
        };
        let Some(root) = self.restore_layout(closed.tab.layout, &closed.defaults) else { return };
        let panes = root.panes();
        let tab = Tab {
            title: closed.tab.title,
            focused: panes[closed.tab.focused.min(panes.len() - 1)],
            zoomed: closed.tab.zoomed && panes.len() > 1,
            root,
            broadcast: false,
        };
        let state = self.workspaces.get_mut(&workspace).unwrap();
        let index = closed.index.min(state.tabs.len());
        state.tabs.insert(index, tab);
        let before = self.focused_pane();
        self.select_tab(workspace, index);
        self.report_focus_change(before);
    }

    /// Take a pane out of its tab (not the tab's only one). Its tab stays.
    fn detach_pane(&mut self, pane: PaneId) -> Option<(WorkspaceId, usize)> {
        let (workspace, index) = self.place_of(pane)?;
        let tab = &mut self.workspaces.get_mut(&workspace).unwrap().tabs[index];
        let order = tab.root.panes();
        let root = tab.root.clone().without(pane)?;
        let remaining = root.panes();
        if tab.focused == pane {
            let position = order.iter().position(|&p| p == pane).unwrap_or(0);
            tab.focused = remaining[position.min(remaining.len() - 1)];
        }
        if remaining.len() == 1 {
            tab.zoomed = false;
            tab.broadcast = false;
        }
        tab.root = root;
        Some((workspace, index))
    }

    /// A pane into a tab of its own, right after the one it leaves.
    fn pane_to_new_tab(&mut self, pane: PaneId) {
        let Some((workspace, index)) = self.detach_pane(pane) else { return };
        let state = self.workspaces.get_mut(&workspace).unwrap();
        state.tabs.insert(index + 1, Tab::new(pane));
        let before = self.focused_pane();
        self.select_tab(workspace, index + 1);
        self.report_focus_change(before);
    }

    /// A pane into another tab, to the right of that tab's focused pane.
    /// Its own tab closes if it was the only pane there.
    fn move_pane(&mut self, pane: PaneId, workspace: WorkspaceId, tab: usize) {
        let Some(from) = self.place_of(pane) else { return };
        if from == (workspace, tab)
            || self.workspaces.get(&workspace).is_none_or(|w| tab >= w.tabs.len())
        {
            return;
        }
        let mut target = tab;
        if self.detach_pane(pane).is_none() {
            // Its tab's only pane: the tab goes, and later tabs move up.
            self.take_tab(from.0, from.1);
            if from.0 == workspace && from.1 < tab {
                target -= 1;
            }
            if !self.workspaces.contains_key(&workspace) {
                return;
            }
        }
        let state = self.workspaces.get_mut(&workspace).unwrap();
        let Some(tab_state) = state.tabs.get_mut(target) else { return };
        tab_state.root.split(tab_state.focused, pane, Axis::Horizontal);
        tab_state.focused = pane;
        tab_state.zoomed = false;
        let before = self.focused_pane();
        self.select_tab(workspace, target);
        self.report_focus_change(before);
    }

    fn close_workspace(&mut self, workspace: WorkspaceId) {
        let Some(state) = self.workspaces.get(&workspace) else { return };
        let panes = state.tabs.iter().flat_map(|t| t.root.panes()).collect();
        self.end_panes(panes);
        self.remove_workspace(workspace);
    }

    /// Remove a tab from its workspace (its panes keep running), closing the
    /// workspace if it was the last.
    fn take_tab(&mut self, workspace: WorkspaceId, tab: usize) -> Option<Tab> {
        let state = self.workspaces.get_mut(&workspace).filter(|w| tab < w.tabs.len())?;
        let removed = state.tabs.remove(tab);
        if state.tabs.is_empty() {
            self.remove_workspace(workspace);
        } else if tab < state.active || state.active >= state.tabs.len() {
            state.active = state.active.saturating_sub(1);
        }
        Some(removed)
    }

    /// Forget a workspace, closing its window if it was the last there.
    fn remove_workspace(&mut self, workspace: WorkspaceId) {
        self.workspaces.remove(&workspace);
        self.unlink_workspace(workspace);
    }

    /// Take a workspace out of its window (closing the window if it was the
    /// last there); the workspace itself stays. Returns where it was.
    fn unlink_workspace(&mut self, workspace: WorkspaceId) -> Option<(WindowId, usize)> {
        let (window_id, index) = self.window_of_workspace(workspace)?;
        let window = self.windows.get_mut(&window_id).unwrap();
        window.workspaces.remove(index);
        if window.workspaces.is_empty() {
            let clients = std::mem::take(&mut window.clients);
            self.windows.remove(&window_id);
            for client in clients {
                self.send(client, ServerMessage::WindowClosed { window: window_id });
            }
        } else if index < window.active || window.active >= window.workspaces.len() {
            window.active = window.active.saturating_sub(1);
        }
        Some((window_id, index))
    }

    /// Move a tab within its workspace or into another one, and show it.
    fn move_tab(
        &mut self,
        workspace: WorkspaceId,
        from: usize,
        to_workspace: WorkspaceId,
        to: usize,
    ) {
        if !self.workspaces.contains_key(&to_workspace) {
            return;
        }
        if workspace == to_workspace {
            let Some(state) = self
                .workspaces
                .get_mut(&workspace)
                .filter(|w| from < w.tabs.len() && to < w.tabs.len())
            else {
                return;
            };
            let active = state.tabs[state.active].focused;
            let tab = state.tabs.remove(from);
            state.tabs.insert(to, tab);
            state.active = state.tabs.iter().position(|t| t.focused == active).unwrap_or(0);
            return;
        }
        let before = self.focused_pane();
        let group = self.group_below(workspace, from);
        let Some(tab) = self.take_tab(workspace, from) else { return };
        // The source may have closed (and with it, a window), but not the target.
        let target = self.workspaces.get_mut(&to_workspace).unwrap();
        let to = to.min(target.tabs.len());
        target.tabs.insert(to, tab);
        // Those under it go with it, after it.
        self.bring_group(&group, workspace, to_workspace, to + 1);
        self.select_tab(to_workspace, to);
        self.report_focus_change(before);
    }

    /// The tabs under the tab at `tab` in `workspace` in the sidebar (its
    /// group, and theirs, in order), each by its first pane.
    fn group_below(&self, workspace: WorkspaceId, tab: usize) -> Vec<PaneId> {
        let Some(state) = self.workspaces.get(&workspace) else { return Vec::new() };
        let panes: Vec<Vec<PaneId>> = state.tabs.iter().map(|t| t.root.panes()).collect();
        let tab_of = |pane: PaneId| panes.iter().position(|ps| ps.contains(&pane));
        // Each tab's: the first of its panes under another tab's.
        let parent: Vec<Option<usize>> = panes
            .iter()
            .enumerate()
            .map(|(i, ps)| ps.iter().filter_map(|&p| tab_of(self.under(p)?)).find(|&t| t != i))
            .collect();
        let mut group = Vec::new();
        let mut seen = HashSet::from([tab]);
        let mut next = vec![tab];
        while let Some(at) = next.pop() {
            for (i, p) in parent.iter().enumerate() {
                if *p == Some(at) && seen.insert(i) {
                    group.push(i);
                    next.push(i);
                }
            }
        }
        group.sort_unstable();
        group.into_iter().filter_map(|i| panes[i].first().copied()).collect()
    }

    /// Move the tabs `group` names (by a pane) from `from` into `to`, at
    /// `at` on, in order.
    fn bring_group(&mut self, group: &[PaneId], from: WorkspaceId, to: WorkspaceId, at: usize) {
        for (k, &pane) in group.iter().enumerate() {
            let Some(index) = self
                .workspaces
                .get(&from)
                .and_then(|w| w.tabs.iter().position(|t| t.root.contains(pane)))
            else {
                continue;
            };
            let Some(tab) = self.take_tab(from, index) else { continue };
            let Some(target) = self.workspaces.get_mut(&to) else { return };
            let at = (at + k).min(target.tabs.len());
            target.tabs.insert(at, tab);
        }
    }

    /// Move a workspace to index `to` among `window`'s, closing the window it
    /// leaves if that was its last.
    fn move_workspace(&mut self, workspace: WorkspaceId, window: WindowId, to: usize) {
        if !self.workspaces.contains_key(&workspace) || !self.windows.contains_key(&window) {
            return;
        }
        let before = self.focused_pane();
        if let Some((from_window, index)) = self.window_of_workspace(workspace)
            && from_window == window
        {
            let state = self.windows.get_mut(&window).unwrap();
            let active = state.active_workspace();
            state.workspaces.remove(index);
            state.workspaces.insert(to.min(state.workspaces.len()), workspace);
            state.active = state.workspaces.iter().position(|&w| Some(w) == active).unwrap_or(0);
            return;
        }
        // Moving its window's last workspace closes that window.
        self.unlink_workspace(workspace);
        let Some(state) = self.windows.get_mut(&window) else { return };
        let to = to.min(state.workspaces.len());
        state.workspaces.insert(to, workspace);
        state.active = to;
        self.report_focus_change(before);
    }

    /// Move a tab into a new, unnamed workspace right after its own. A
    /// workspace's only tab stays put: that would change nothing.
    fn tab_to_new_workspace(&mut self, workspace: WorkspaceId, tab: usize) {
        let Some((window, index)) = self.window_of_workspace(workspace) else { return };
        if self.workspaces.get(&workspace).is_none_or(|w| w.tabs.len() < 2 || tab >= w.tabs.len()) {
            return;
        }
        let before = self.focused_pane();
        let group = self.group_below(workspace, tab);
        // (Not the whole workspace: that would change nothing.)
        if group.len() + 1 >= self.workspaces[&workspace].tabs.len() {
            return;
        }
        let Some(moved) = self.take_tab(workspace, tab) else { return };
        let new = self.add_workspace(Workspace::new(None, vec![moved], 0));
        // Those under it go with it.
        self.bring_group(&group, workspace, new, 1);
        let state = self.windows.get_mut(&window).unwrap();
        state.workspaces.insert(index + 1, new);
        state.active = index + 1;
        self.report_focus_change(before);
    }

    /// Show a workspace in `window`; if another window on screen shows it,
    /// bring that one forward instead.
    fn show_workspace(&mut self, workspace: WorkspaceId, window: WindowId) {
        let before = self.focused_pane();
        match self.window_of_workspace(workspace) {
            Some((current, index)) if current == window || self.windows[&current].shown() => {
                self.windows.get_mut(&current).unwrap().active = index;
                if current != window
                    && let Some(client) = self.windows[&current].driver()
                {
                    self.send(client, ServerMessage::App(AppCommand::Activate { window: current }));
                }
            },
            _ => {
                let to = self.windows.get(&window).map_or(0, |w| w.workspaces.len());
                self.move_workspace(workspace, window, to);
            },
        }
        self.report_focus_change(before);
    }

    /// Move a workspace into a window of its own, and have `client` show it.
    fn workspace_to_new_window(&mut self, workspace: WorkspaceId, client: ClientId) {
        // Already alone in its window: nothing would change.
        if self
            .window_of_workspace(workspace)
            .is_some_and(|(w, _)| self.windows[&w].workspaces.len() < 2)
        {
            return;
        }
        if !self.workspaces.contains_key(&workspace) {
            return;
        }
        self.unlink_workspace(workspace);
        let window = self.insert_window(vec![workspace], 0, None);
        self.send(client, ServerMessage::App(AppCommand::OpenWindow { window }));
    }

    /// A workspace named by its id or its name.
    fn resolve_workspace(&self, name: &str) -> Result<WorkspaceId, String> {
        if let Ok(id) = name.parse::<WorkspaceId>()
            && self.workspaces.contains_key(&id)
        {
            return Ok(id);
        }
        self.workspace_named(name).ok_or_else(|| format!("no workspace {name}"))
    }

    /// Where to show something new: the frontmost window on screen, or any.
    fn target_window(&self) -> Option<WindowId> {
        self.frontmost()
    }

    /// Workspaces as shown, window by window, then hidden ones.
    fn workspace_order(&self) -> Vec<(WorkspaceId, Option<(WindowId, usize)>)> {
        let mut order: Vec<_> = self
            .windows
            .iter()
            .enumerate()
            .flat_map(|(number, (&window, w))| {
                w.workspaces.iter().map(move |&id| (id, Some((window, number + 1))))
            })
            .collect();
        order.extend(
            self.workspaces
                .keys()
                .filter(|id| self.window_of_workspace(**id).is_none())
                .map(|&id| (id, None)),
        );
        order
    }

    fn workspace_infos(&self) -> Vec<WorkspaceInfo> {
        const ORDER: [&str; 6] = ["waiting", "working", "running", "failed", "done", "idle"];
        self.workspace_order()
            .into_iter()
            .filter_map(|(id, place)| {
                let workspace = self.workspaces.get(&id)?;
                let panes: Vec<&Pane> = workspace
                    .tabs
                    .iter()
                    .flat_map(|t| t.root.panes())
                    .filter_map(|p| self.panes.get(&p))
                    .collect();
                let status = panes
                    .iter()
                    .map(|p| p.status.label())
                    .min_by_key(|label| {
                        ORDER.iter().position(|o| o == label).unwrap_or(ORDER.len())
                    })
                    .unwrap_or("idle");
                let title = workspace
                    .name
                    .clone()
                    .or_else(|| Some(workspace.title.clone()).filter(|t| !t.is_empty()))
                    .unwrap_or_else(|| {
                        workspace
                            .active_tab()
                            .and_then(|t| {
                                t.title
                                    .clone()
                                    .or_else(|| Some(self.panes.get(&t.focused)?.title()))
                            })
                            .unwrap_or_default()
                    });
                Some(WorkspaceInfo {
                    id,
                    name: workspace.name.clone(),
                    title,
                    root: workspace.defaults.root.clone(),
                    color: workspace.color.clone(),
                    env: workspace.defaults.env.clone(),
                    window: place.map(|(window, _)| window),
                    window_number: place.map_or(0, |(_, number)| number),
                    attached: self.on_screen(id),
                    tabs: workspace.tabs.len(),
                    panes: panes.len(),
                    status: status.to_owned(),
                    needs_attention: panes.iter().any(|p| p.attention),
                })
            })
            .collect()
    }

    /// The workspace named `name`, preferring the frontmost window's; failing
    /// that, an unnamed one going by that automatic name.
    fn workspace_named(&self, name: &str) -> Option<WorkspaceId> {
        let front = self.frontmost().and_then(|w| self.windows.get(&w));
        let find = |matches: &dyn Fn(&Workspace) -> bool| {
            let found = |id: &WorkspaceId| self.workspaces.get(id).is_some_and(matches);
            front
                .and_then(|w| w.workspaces.iter().copied().find(found))
                .or_else(|| self.workspaces.keys().copied().find(found))
        };
        find(&|w| w.name.as_deref() == Some(name))
            .or_else(|| find(&|w| w.name.is_none() && w.title == name))
    }

    fn fail_runs(&mut self, pane: PaneId, message: &str) {
        // A new session's tab closed: its draft gone (no conversation of its
        // own to say so).
        if self.drafts.remove(&pane) {
            self.drafts_starting.remove(&pane);
            self.draft_dirs.remove(&pane);
            self.conversation_changed(pane, vec![artty_core::conversation::Change::Ended]);
        }
        for run in self.runs.extract_if(.., |run| run.pane == pane) {
            Self::answer(&self.clients, run.waiter, Response::error(message));
        }
        self.asks.fail_pane(pane, message, Instant::now());
        self.replies.pane_closed(pane);
        self.posts.pane_closed(pane);
        self.threads.pane_closed(pane);
        self.edits.pane_closed(pane);
        self.parents.remove(&pane);
        self.copied_from.remove(&pane);
        self.nests.remove(&pane);
        // (What watched it goes; one handled by its agent is kept: said
        // when it fires.)
        self.whens.retain(|w| w.pane != pane);
        self.routes.retain(|r| r.to != pane);
        if let Some(tree) = self.worktrees.remove(&pane) {
            crate::worktrees::remove(tree);
        }
        for release in self.approvals.pane_closed(pane, Instant::now()) {
            self.release_approval(release);
        }
    }

    /// A way to answer `waiter` from another thread.
    fn reply_later(&self, waiter: Waiter) -> Box<dyn FnOnce(Response) + Send> {
        match waiter {
            Waiter::Command(reply) => Box::new(move |response| {
                let _ = reply.send(response);
            }),
            Waiter::App(client, id) => {
                let tx = self.clients.get(&client).map(|c| c.tx.clone());
                Box::new(move |response| {
                    let json = serde_json::to_string(&response).unwrap_or_default();
                    if let Some(tx) = tx {
                        let _ = tx.send(ServerMessage::Control { id, response: json });
                    }
                })
            },
        }
    }

    fn answer(clients: &HashMap<ClientId, Client>, waiter: Waiter, response: Response) {
        match waiter {
            Waiter::Command(reply) => {
                let _ = reply.send(response);
            },
            Waiter::App(client, id) => {
                if let Some(client) = clients.get(&client) {
                    let json = serde_json::to_string(&response).unwrap_or_default();
                    let _ = client.tx.send(ServerMessage::Control { id, response: json });
                }
            },
        }
    }

    fn send(&self, client: ClientId, message: ServerMessage) {
        if let Some(client) = self.clients.get(&client) {
            let _ = client.tx.send(message);
        }
    }

    fn mark_dirty(&mut self, pane: PaneId) {
        for client in self.clients.values_mut() {
            client.dirty.insert(pane);
        }
    }

    /// Tell the user about a pane that needs them, unless they're looking at it.
    fn notify_user(&self, pane: PaneId, title: Option<&str>, body: &str) {
        if !self.config.notifications || self.visible(pane) {
            return;
        }
        let Some(pane_state) = self.panes.get(&pane) else { return };
        let pane_title = pane_state.title();
        let title = title.map_or_else(|| pane_title.clone(), |t| format!("{t} — {pane_title}"));
        let body =
            if body.is_empty() { "Needs your attention".to_owned() } else { body.to_owned() };
        // Attached apps post native notifications; otherwise use osascript.
        if self.clients.is_empty() {
            return osascript_notify(&title, &body);
        }
        let window = self.window_of(pane);
        for client in self.told_of(Instant::now()) {
            self.send(
                client,
                ServerMessage::Notify {
                    title: title.clone(),
                    body: body.clone(),
                    window,
                    pane: Some(pane),
                },
            );
        }
    }

    /// The apps to tell: the one used just now, so a phone in a pocket stays quiet while
    /// its user is at the Mac (and the other way round); every one, when none is in use.
    fn told_of(&self, now: Instant) -> Vec<ClientId> {
        let in_use = self
            .clients
            .iter()
            .filter_map(|(&id, c)| Some((id, c.last_used?)))
            .filter(|&(_, at)| now.duration_since(at) < IN_USE)
            .max_by_key(|&(_, at)| at);
        match in_use {
            Some((id, _)) => vec![id],
            None => self.clients.keys().copied().collect(),
        }
    }

    // Inputs.

    pub(crate) fn handle(&mut self, input: Input) {
        match input {
            Input::Control(peer, request, reply) => {
                self.control(*request, Waiter::Command(reply), Some(peer))
            },
            Input::ControlClosed(conn) => self.control_closed(conn),
            Input::Connected(id, pid, tx, extensions) => {
                let build = std::env::current_exe()
                    .map(|exe| artty_core::protocol::build_id(&exe))
                    .unwrap_or_default();
                let _ = tx.send(ServerMessage::Welcome {
                    version: artty_core::protocol::protocol_version(),
                    server_version: build,
                });
                let mut kinds: Vec<String> = ServerExtension::KINDS
                    .iter()
                    .chain(artty_core::protocol::CLIENT_KINDS)
                    .chain(&[
                        artty_core::protocol::extension::CONVERSATIONS,
                        artty_core::protocol::extension::CONVERSATIONS_RESUME,
                        artty_core::protocol::extension::CONVERSATION_DRAFTS,
                        artty_core::protocol::extension::CONVERSATION_TURNS,
                    ])
                    .map(|&k| k.to_owned())
                    .collect();
                // Compressed from here on, the best way it asked for (its
                // writer switches after sending this: see `send_to_app`).
                if let Some(compression) = artty_core::protocol::Compression::choose(&extensions) {
                    kinds.push(compression.kind().to_owned());
                }
                let _ = tx.send(ServerMessage::Extensions { kinds });
                self.clients.insert(
                    id,
                    Client {
                        tx,
                        pid,
                        queue_sent: None,
                        sources_sent: None,
                        sent: HashMap::new(),
                        dirty: HashSet::new(),
                        panes_sent: Vec::new(),
                        layouts_sent: HashMap::new(),
                        status_sent: HashMap::new(),
                        images_sent: HashSet::new(),
                        batches_sent: 0,
                        flow: crate::flow::Flow::default(),
                        typed: None,
                        last_heard: Instant::now(),
                        last_used: None,
                        pings: false,
                        extensions,
                        peek: None,
                        conversations_waiting: Vec::new(),
                        shown_as_conversations: HashSet::new(),
                    },
                );
            },
            Input::Client(id, message) => self.handle_client(id, message),
            Input::DirsChanged(dirs) => {
                for (client, pane) in self.watches.changed(&dirs) {
                    self.send(client, ServerMessage::DirChanged { pane });
                }
            },
            // (Sent with the next updates, if it changed a line.)
            Input::Status(job, result) => {
                self.status.finished(job, result);
            },
            Input::Conversation(pane, changes) => self.conversation_changed(pane, changes),
            Input::DraftWorktree(pane, made, begin) => self.worktree_made(pane, made, begin),
            Input::Disconnected(id) => {
                self.clients.remove(&id);
                self.watching.remove(&id);
                self.watches.forget(id);
                // What it was sending is cut short: no half files.
                for (_, receiving) in self.uploads.extract_if(|(client, _), _| *client == id) {
                    let _ = std::fs::remove_file(receiving.part);
                }
                // Its windows keep running, detached (or shown by the
                // others, now in their sizes).
                let driven: Vec<WindowId> = self
                    .windows
                    .iter()
                    .filter(|(_, w)| w.driver() == Some(id))
                    .map(|(&window, _)| window)
                    .collect();
                for window in self.windows.values_mut() {
                    window.remove_client(id);
                }
                self.sizes.retain(|&(client, _), _| client != id);
                for window in driven {
                    self.apply_sizes(window);
                }
                for run in self.runs.extract_if(
                    ..,
                    |run| matches!(run.waiter, Waiter::App(client, _) if client == id),
                ) {
                    drop(run);
                }
                // (Their asks carry on.)
                self.ask_waiters
                    .retain(|w| !matches!(w.waiter, Waiter::App(client, _) if client == id));
                self.event_waiters
                    .retain(|w| !matches!(w.waiter, Waiter::App(client, _) if client == id));
                self.listen_waiters
                    .retain(|w| !matches!(w.waiter, Waiter::App(client, _) if client == id));
            },
        }
    }

    /// A pane's events, merged while they waited.
    pub(crate) fn handle_pane(&mut self, id: u64, events: PaneEvents) {
        let pane = self.events_of.get(&id).copied().unwrap_or(id);
        if events.dropped > 0 {
            log::warn!("pane {pane}: dropped {} events sent faster than handled", events.dropped);
        }
        for event in events.into_events() {
            // A session since replaced (a woken pane's earlier one, telling
            // of its end, maybe woken by the first of these): not the
            // pane's any more.
            if self.panes.get(&pane).is_some_and(|p| p.session.events() != id) {
                return;
            }
            self.handle_event(pane, event);
        }
    }

    fn handle_event(&mut self, id: PaneId, event: Event) {
        let visible = self.visible(id);
        let draft = self.drafts.contains(&id);
        let Some(pane) = self.panes.get_mut(&id) else { return };
        pane.active = Instant::now();
        let Some(notice) = pane.session.handle(event) else { return };
        // Output alone changes no status (and the status reads the terminal,
        // so waiting for its reader on every piece of output): poll() also
        // refreshes it every second.
        let refresh = !matches!(notice, Notice::Redraw);
        match notice {
            Notice::Redraw => {},
            Notice::Title(title) => pane.set_title(Some(title)),
            Notice::ResetTitle => pane.set_title(None),
            Notice::Bell => {
                if visible {
                    let client = self
                        .seen_windows()
                        .find(|&w| self.window_visible(w).contains(&id))
                        .and_then(|w| self.windows[&w].driver());
                    if let Some(client) = client {
                        self.send(client, ServerMessage::Bell { pane: id });
                    }
                } else {
                    pane.alert(None);
                    self.notify_user(id, None, "Bell");
                }
            },
            Notice::Notification { title, body } => {
                pane.alert(Some(body.clone()).filter(|b| !b.is_empty()).or(title.clone()));
                self.notify_user(id, title.as_deref(), &body);
            },
            Notice::Progress(progress) => {
                pane.progress = (progress != Progress::Remove).then_some(progress)
            },
            Notice::ProgramStatus(report) => pane.program_status(report),
            Notice::ProgramResume(body) => {
                if pane.asleep.is_none() && pane.resume_report(&body) {
                    self.save();
                }
            },
            Notice::CommandStarted(command) => pane.command_started(command),
            Notice::CommandFinished(record) => {
                pane.command_finished(record.exit);
                let long = record.finished.is_some_and(|end| end - record.started >= LONG_COMMAND);
                let agent = pane.agent_name().is_some();
                let response = Response::Command {
                    command: record.command.clone(),
                    output: record.output.clone(),
                    exit: record.exit,
                    truncated: record.truncated,
                };
                for run in self.runs.extract_if(.., |run| run.pane == id) {
                    Self::answer(&self.clients, run.waiter, response.clone());
                }
                if long && !visible && !agent {
                    let what = record.command.clone().unwrap_or_else(|| "Command".to_owned());
                    let result = match record.exit {
                        Some(0) | None => "finished".to_owned(),
                        Some(code) => format!("failed (exit {code})"),
                    };
                    let message = format!("{what} {result}");
                    if let Some(pane) = self.panes.get_mut(&id) {
                        pane.alert(Some(message.clone()));
                    }
                    self.notify_user(id, None, &message);
                }
                self.fire_whens(id, &record);
            },
            Notice::ClipboardStore(_, text) => {
                // To the clipboard of the app showing it (this machine's
                // may be a server's, with no clipboard).
                let client = self
                    .window_of(id)
                    .and_then(|w| self.windows.get(&w)?.driver())
                    .or_else(|| self.app_client());
                match client {
                    Some(client) => self.send(client, ServerMessage::Clipboard { text }),
                    None if cfg!(target_os = "macos") => pbcopy(&text),
                    None => log::info!("pane {id} copied, with no app to take it"),
                }
            },
            Notice::ClipboardLoad(_, format) => pane.session.reply_clipboard(&format, &pbpaste()),
            // A new session's tab: kept till it's started (its `true` done).
            Notice::Exited if draft => {
                pane.session.let_go();
                return;
            },
            Notice::Exited if pane.asleep.is_some() => {
                self.fell_asleep(id);
                return;
            },
            Notice::Exited => {
                self.close_pane(id);
                return;
            },
        }
        if refresh && let Some(pane) = self.panes.get_mut(&id) {
            pane.refresh();
        }
        self.mark_dirty(id);
    }

    fn handle_client(&mut self, client: ClientId, message: ClientMessage) {
        if let Some(c) = self.clients.get_mut(&client) {
            c.last_heard = Instant::now();
            c.pings |= matches!(message, ClientMessage::Ping { .. });
            c.flow.heard(matches!(message, ClientMessage::Ping { .. }), c.last_heard);
        }
        match message {
            ClientMessage::AttachWindow { window, spec, bounds, share } => {
                let window = match window
                    .filter(|w| self.windows.get(w).is_some_and(|w| share || !w.shown()))
                {
                    Some(window) => window,
                    None => {
                        let near = self.focused_pane();
                        match self.spawn_pane(spec, near, None, &Defaults::default()) {
                            Ok(pane) => self.add_window_with(pane, bounds),
                            Err(err) => {
                                log::error!("{err}");
                                return;
                            },
                        }
                    },
                };
                let state = self.windows.get_mut(&window).unwrap();
                // Shown here too: in the sizes of the app that uses it, until
                // this one does.
                if !state.clients.contains(&client) {
                    state.clients.insert(0, client);
                }
                state.last_focus = Instant::now();
                let bounds = state.bounds;
                self.send(client, ServerMessage::Attached { window, bounds });
                if let Some(c) = self.clients.get_mut(&client) {
                    c.panes_sent.clear();
                    c.layouts_sent.remove(&window);
                }
            },
            ClientMessage::DetachWindow { window } => {
                if let Some(state) = self.windows.get_mut(&window) {
                    let driving = state.driver() == Some(client);
                    state.remove_client(client);
                    if driving {
                        self.apply_sizes(window);
                    }
                }
            },
            ClientMessage::WindowBounds { window, bounds } => {
                if let Some(state) = self.windows.get_mut(&window) {
                    state.bounds = Some(bounds);
                }
            },
            ClientMessage::WindowFocused { window, focused } => {
                let before = self.focused_pane();
                if let Some(state) = self.windows.get_mut(&window) {
                    state.focused.retain(|&c| c != client);
                    if focused {
                        state.focused.push(client);
                        state.last_focus = Instant::now();
                    }
                }
                if focused {
                    // Its user is at it.
                    self.drive(client, window);
                    self.report_focus_change(before);
                    self.report_focus(self.focused_pane(), true);
                } else {
                    self.report_focus(self.window_focused_pane(window), false);
                }
            },
            ClientMessage::NewTab { window, workspace, mut spec } => {
                let before = self.focused_pane();
                // (`AGENT-acp`: its conversation, as `artty new` starts it.)
                if let Some(command) = spec.command.as_mut() {
                    self.acp_command(command, false);
                }
                if let Err(err) = self.open_tab(window, workspace, spec, true) {
                    log::error!("{err}");
                }
                self.report_focus_change(before);
            },
            ClientMessage::NewDraftTab { window, workspace } => {
                let before = self.focused_pane();
                if let Err(err) = self.new_draft_tab(window, workspace) {
                    log::error!("{err}");
                }
                self.report_focus_change(before);
            },
            ClientMessage::NewTabRunning { window, workspace, argv } => {
                let before = self.focused_pane();
                let program = Record { argv, cwd: None, first: false };
                if let Err(err) = self.open_tab_running(
                    window,
                    workspace,
                    PaneSpec::default(),
                    true,
                    Some(program),
                ) {
                    log::error!("{err}");
                }
                self.report_focus_change(before);
            },
            ClientMessage::NewWorkspace { window, name, spec } => {
                let before = self.focused_pane();
                if let Err(err) = self.new_workspace(window, name, spec, true) {
                    log::error!("{err}");
                }
                self.report_focus_change(before);
            },
            ClientMessage::RenameWorkspace { workspace, name } => {
                if let Some(state) = self.workspaces.get_mut(&workspace) {
                    state.name = name.map(|n| n.trim().to_owned()).filter(|n| !n.is_empty());
                }
            },
            ClientMessage::CloseWorkspace { workspace } => self.close_workspace(workspace),
            ClientMessage::SetCollapsed { workspace, collapsed } => {
                if let Some(state) = self.workspaces.get_mut(&workspace) {
                    state.collapsed = collapsed;
                }
            },
            ClientMessage::MoveWorkspace { workspace, window, to } => {
                self.move_workspace(workspace, window, to)
            },
            ClientMessage::TabToNewWorkspace { workspace, tab } => {
                self.tab_to_new_workspace(workspace, tab)
            },
            ClientMessage::ForgetImages { ids } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    for id in ids {
                        c.images_sent.remove(&id);
                    }
                }
            },
            ClientMessage::OpenWorkspace { workspace, window } => {
                if self.workspaces.contains_key(&workspace) && self.windows.contains_key(&window) {
                    self.show_workspace(workspace, window);
                }
            },
            ClientMessage::HideWorkspace { workspace } => {
                let before = self.focused_pane();
                self.unlink_workspace(workspace);
                self.report_focus_change(before);
            },
            ClientMessage::WorkspaceToNewWindow { workspace } => {
                self.workspace_to_new_window(workspace, client)
            },
            ClientMessage::SetWorkspaceColor { workspace, color } => {
                if let (Some(state), Ok(color)) = (
                    self.workspaces.get_mut(&workspace),
                    workspace_color(color.as_deref().unwrap_or_default()),
                ) {
                    state.color = color;
                }
            },
            ClientMessage::SetWorkspaceRoot { workspace, root } => {
                if let Some(state) = self.workspaces.get_mut(&workspace) {
                    state.defaults.root = root.filter(|dir| dir.is_dir());
                }
                self.refresh_title(workspace);
            },
            ClientMessage::Split { pane, axis, spec } => {
                if let Err(err) = self.split(pane, axis, spec, true) {
                    log::error!("{err}");
                }
            },
            ClientMessage::ClosePane { pane } => {
                // Closing a tab's last pane closes the tab: keep it to reopen.
                if let Some((workspace, tab)) = self.place_of(pane)
                    && self.workspaces[&workspace].tabs[tab].root == Node::Pane(pane)
                {
                    self.remember_closed(workspace, tab);
                }
                self.close_pane(pane)
            },
            ClientMessage::CloseTab { workspace, tab } => {
                self.remember_closed(workspace, tab);
                self.close_tab(workspace, tab)
            },
            ClientMessage::SelectTab { workspace, tab } => {
                let before = self.focused_pane();
                self.select_tab(workspace, tab);
                self.report_focus_change(before);
            },
            ClientMessage::FocusPane { pane } => self.focus_pane(pane),
            ClientMessage::MoveTab { workspace, from, to_workspace, to } => {
                self.move_tab(workspace, from, to_workspace, to)
            },
            ClientMessage::RenameTab { workspace, tab, title } => {
                if let Some(tab) =
                    self.workspaces.get_mut(&workspace).and_then(|w| w.tabs.get_mut(tab))
                {
                    tab.title = title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
                    // A conversation's: the agent told too (if it can be).
                    if let Some(title) = tab.title.clone() {
                        for pane in tab.root.panes() {
                            if let Some(handle) = self.conversations.get(&pane) {
                                let title = title.clone();
                                handle.input(artty_core::conversation::Input::SetTitle { title });
                            }
                        }
                    }
                }
            },
            ClientMessage::ToggleZoom { window } => {
                if let Some(tab) = self.active_tab_mut(window)
                    && matches!(tab.root, Node::Split { .. })
                {
                    tab.zoomed = !tab.zoomed;
                }
            },
            ClientMessage::SetRatio { window, path, ratio } => {
                if let Some(tab) = self.active_tab_mut(window) {
                    tab.root.set_ratio(&path, ratio);
                }
            },
            ClientMessage::Input { pane, bytes } => {
                // Typed here: this app's user is at it.
                self.drive_pane(client, pane);
                if let Some(c) = self.clients.get_mut(&client) {
                    c.typed = Some((pane, Instant::now()));
                }
                // A broadcasting tab gets it in every pane.
                let targets = self
                    .place_of(pane)
                    .map(|(workspace, tab)| &self.workspaces[&workspace].tabs[tab])
                    .filter(|tab| tab.broadcast)
                    .map_or_else(|| vec![pane], |tab| tab.root.panes());
                let now = Instant::now();
                for target in targets {
                    // A key wakes a sleeping pane (and goes no further).
                    if self.panes.get(&target).is_some_and(|p| p.asleep.is_some()) {
                        if let Err(err) = self.wake_pane(target) {
                            log::error!("pane {target}: waking: {err}");
                        }
                        continue;
                    }
                    if let Some(pane) = self.panes.get_mut(&target) {
                        pane.session.write(bytes.clone());
                        pane.active = now;
                        self.asks.typed(target, now);
                    }
                }
            },
            ClientMessage::Resize { pane, size } => {
                // Its size here; the pane takes it if this app is the one
                // using its window (or the only one).
                self.sizes.insert((client, pane), size);
                let driver = self.window_of(pane).and_then(|w| self.windows[&w].driver());
                if driver.is_none_or(|driver| driver == client)
                    && let Some(pane) = self.panes.get_mut(&pane)
                {
                    pane.session.resize(size);
                }
                self.mark_dirty(pane);
            },
            ClientMessage::Scroll { pane, lines } => {
                self.drive_pane(client, pane);
                if let Some(pane) = self.panes.get(&pane) {
                    pane.session.scroll(lines);
                }
                self.mark_dirty(pane);
            },
            ClientMessage::Selection { pane, op } => {
                if matches!(op, SelectionOp::Start { .. }) {
                    self.drive_pane(client, pane);
                }
                if let Some(state) = self.panes.get(&pane) {
                    let side = |right: bool| if right { Side::Right } else { Side::Left };
                    match op {
                        SelectionOp::Start { kind, line, column, right } => {
                            let kind = match kind {
                                0 => SelectionType::Simple,
                                1 => SelectionType::Semantic,
                                _ => SelectionType::Lines,
                            };
                            state.session.start_selection(kind, line, column, side(right));
                        },
                        SelectionOp::Update { line, column, right } => {
                            state.session.update_selection(line, column, side(right))
                        },
                        SelectionOp::Clear => state.session.clear_selection(),
                    }
                }
                self.mark_dirty(pane);
            },
            ClientMessage::Search { id, pane, query, older, restart } => {
                let result = match self.panes.get_mut(&pane) {
                    Some(state) => {
                        if restart {
                            state.session.clear_selection();
                        }
                        if query.is_empty() {
                            Ok(artty_core::protocol::SearchFound {
                                found: false,
                                index: 0,
                                total: 0,
                                more: false,
                                history: true,
                            })
                        } else {
                            state.session.search_counted(&query, older)
                        }
                    },
                    None => Err("no such pane".into()),
                };
                self.send(client, ServerMessage::Reply { id, reply: Reply::Search(result) });
                self.mark_dirty(pane);
            },
            ClientMessage::EndSearch { pane } => {
                if let Some(state) = self.panes.get_mut(&pane) {
                    state.session.end_search();
                }
                self.mark_dirty(pane);
            },
            ClientMessage::JumpToPrompt { pane, older } => {
                if let Some(state) = self.panes.get(&pane) {
                    state.session.jump_to_prompt(older);
                }
                self.mark_dirty(pane);
            },
            ClientMessage::CopyMode { pane, op } => {
                if let Some(state) = self.panes.get(&pane) {
                    state.session.copy_mode(op);
                }
                self.mark_dirty(pane);
            },
            ClientMessage::EqualizePanes { window } => {
                if let Some(tab) = self.active_tab_mut(window) {
                    tab.root.equalize();
                }
            },
            ClientMessage::SwapPanes { a, b } => {
                if let (Some(place), Some(other)) = (self.place_of(a), self.place_of(b))
                    && place == other
                {
                    let (workspace, tab) = place;
                    self.workspaces.get_mut(&workspace).unwrap().tabs[tab].root.swap(a, b);
                }
            },
            ClientMessage::PaneToNewTab { pane } => self.pane_to_new_tab(pane),
            ClientMessage::MovePane { pane, workspace, tab } => {
                self.move_pane(pane, workspace, tab)
            },
            ClientMessage::ToggleBroadcast { window } => {
                if let Some(tab) = self.active_tab_mut(window) {
                    tab.broadcast = !tab.broadcast && matches!(tab.root, Node::Split { .. });
                }
            },
            ClientMessage::ReopenClosedTab { window } => self.reopen_closed_tab(window),
            ClientMessage::Ack { seq } => {
                if let Some(client) = self.clients.get_mut(&client) {
                    client.flow.acked(seq, Instant::now());
                }
            },
            ClientMessage::Ping { id } => self.send(client, ServerMessage::Pong { id }),
            ClientMessage::Extension { kind, data } => match kind.as_str() {
                artty_core::protocol::extension::CONVERSATIONS => {
                    use artty_core::conversation::ToServer;
                    let (watch, since) = match ToServer::decode(&data) {
                        Some(ToServer::Watch(watch)) => (watch, None),
                        Some(ToServer::WatchSince(since)) => (true, Some(since)),
                        Some(ToServer::ShownAsConversations(panes)) => {
                            if let Some(c) = self.clients.get_mut(&client) {
                                c.shown_as_conversations = panes.into_iter().collect();
                            }
                            return;
                        },
                        Some(ToServer::Input { pane, input }) => {
                            use artty_core::conversation::Input;
                            let input = match input {
                                Input::SendKeyed { key, text, files } => {
                                    match self.keyed_message(pane, key, text, files) {
                                        Some(input) => input,
                                        None => return,
                                    }
                                },
                                begin @ Input::Begin { .. } => return self.begin(pane, begin),
                                input => input,
                            };
                            if let Some(handle) = self.conversations.get(&pane) {
                                handle.input(input);
                            }
                            return;
                        },
                        None => return,
                    };
                    // (What waited is in what's sent whole now, or unwanted.)
                    if let Some(c) = self.clients.get_mut(&client) {
                        c.conversations_waiting.clear();
                    }
                    if !watch {
                        self.watching.remove(&client);
                        return;
                    }
                    self.watching.insert(client);
                    // Each as it stands (outputs as their ends), or what
                    // the app missed of it; then its changes as they come.
                    let epoch = self.conversation_epoch;
                    let had = |pane: PaneId| {
                        since.iter().flatten().find(|s| s.pane == pane && s.epoch == epoch)
                    };
                    let mut messages = Vec::new();
                    for (&pane, shown) in &self.shown {
                        let log = self.conversation_log.get(&pane);
                        let seq = log.map_or(0, |log| log.seq);
                        let missed =
                            had(pane).and_then(|had| log.and_then(|log| log.after(had.seq)));
                        let (whole, missed) = match missed {
                            Some(missed) => (false, missed),
                            None => (true, shown.replay()),
                        };
                        let mut changes = Vec::new();
                        for change in missed {
                            artty_core::conversation::merge_into(&mut changes, change);
                        }
                        if whole || !changes.is_empty() {
                            let changed =
                                artty_core::conversation::Changed { pane, whole, changes };
                            messages.push(self.conversation_message(client, changed, seq));
                        }
                    }
                    // Gone while it was away.
                    for gone in since.iter().flatten().filter(|s| !self.shown.contains_key(&s.pane))
                    {
                        let changes = vec![artty_core::conversation::Change::Ended];
                        let changed = artty_core::conversation::Changed {
                            pane: gone.pane,
                            whole: false,
                            changes,
                        };
                        messages.push(self.conversation_message(client, changed, 0));
                    }
                    for message in messages {
                        self.send(client, message);
                    }
                },
                artty_core::protocol::extension::PEEK => {
                    let peek = artty_core::protocol::Peek::decode(&data);
                    if let (Some(peek), Some(client)) = (peek, self.clients.get_mut(&client)) {
                        client.peek = peek.pane;
                        if let Some(pane) = peek.pane {
                            client.dirty.insert(pane);
                        }
                    }
                },
                _ => log::debug!("skipped an extension of unknown kind {kind:?}"),
            },
            ClientMessage::Unwatch { pane } => self.watches.unwatch(client, pane),
            ClientMessage::Reveal { pane, line, column, length } => {
                if let Some(state) = self.panes.get_mut(&pane) {
                    state.session.reveal(line, column, length);
                }
                self.focus_pane(pane);
                self.mark_dirty(pane);
            },
            ClientMessage::ResumeSession { window, agent, session, cwd } => {
                let command =
                    self.config.resume.get(&agent).and_then(|r| r.command(Some(&session)));
                let Some(command) = command else {
                    return log::warn!("no way to resume {agent} configured");
                };
                let before = self.focused_pane();
                let spec = PaneSpec { command: None, cwd: cwd.filter(|c| c.is_dir()), title: None };
                match self.open_tab(window, None, spec, true) {
                    Ok(pane) => {
                        if let Some(pane) = self.panes.get_mut(&pane) {
                            pane.type_when_ready(command);
                        }
                    },
                    Err(err) => log::error!("{err}"),
                }
                self.report_focus_change(before);
            },
            ClientMessage::Appearance { theme, cursor } => {
                self.appearance = true;
                if *self.theme != theme || self.cursor != cursor {
                    self.theme = Arc::new(theme);
                    self.cursor = cursor;
                    for pane in self.panes.values_mut() {
                        pane.session.set_theme(self.theme.clone());
                        pane.session.set_cursor_shape(cursor.shape());
                    }
                    let all: Vec<PaneId> = self.panes.keys().copied().collect();
                    for pane in all {
                        self.mark_dirty(pane);
                    }
                }
            },
            ClientMessage::ClearBuffer { pane } => {
                if let Some(state) = self.panes.get(&pane) {
                    state.session.clear_buffer();
                }
                self.mark_dirty(pane);
            },
            // Reading agents' transcripts takes a while: off the main loop.
            ClientMessage::Query { id, query: Query::SearchSessions { text } } => {
                let Some(tx) = self.clients.get(&client).map(|c| c.tx.clone()) else { return };
                let _ =
                    std::thread::Builder::new().name("artty-sessions".into()).spawn(move || {
                        let reply = Reply::Sessions(crate::sessions::search(&text));
                        let _ = tx.send(ServerMessage::Reply { id, reply });
                    });
            },
            ClientMessage::Query { id, query } => {
                let reply = match query {
                    Query::DetachedWindows => Reply::Windows(
                        self.windows
                            .iter()
                            .filter(|(_, w)| !w.shown())
                            .map(|(&window, w)| self.window_summary(window, w))
                            .collect(),
                    ),
                    Query::AllWindows => Reply::Windows(
                        self.windows
                            .iter()
                            .map(|(&window, w)| self.window_summary(window, w))
                            .collect(),
                    ),
                    Query::LinkSpan { pane, line, column } => Reply::Link(
                        self.panes
                            .get(&pane)
                            .and_then(|p| p.session.link_span(line, column))
                            .map(|(url, span)| (url, span.start, span.end)),
                    ),
                    Query::SelectionText { pane } => {
                        Reply::Text(self.panes.get(&pane).and_then(|p| p.session.selection_text()))
                    },
                    Query::Cwd { pane } => {
                        Reply::Path(self.panes.get(&pane).and_then(|p| p.session.cwd()))
                    },
                    Query::CommandOutput { pane } => Reply::Output(
                        self.panes.get(&pane).and_then(|p| p.session.command_output()),
                    ),
                    Query::Upload { pane: _, upload, name, data, last, to } => {
                        Reply::Upload(self.upload(client, upload, &name, &data, last, to))
                    },
                    Query::SearchOutput { text } => Reply::Found(self.search_output(&text)),
                    Query::SearchSessions { .. } => unreachable!("handled before"),
                    Query::ListDir { pane, path, known, watch } => {
                        let follows = path.is_none();
                        let mut listing = self.list_dir(pane, path, known);
                        if let (true, Ok(listing)) = (watch, listing.as_mut()) {
                            let cwd = self.panes.get(&pane).and_then(|p| p.session.cwd());
                            listing.watched =
                                self.watches.watch(client, pane, &listing.path, follows, cwd);
                        }
                        Reply::Dir(listing)
                    },
                    Query::ReadFile { pane: _, path, offset } => {
                        Reply::File(read_file(&path, offset))
                    },
                };
                self.send(client, ServerMessage::Reply { id, reply });
            },
            ClientMessage::Control { id, request } => {
                let request = match serde_json::from_str::<Request>(&request) {
                    Ok(request) => request,
                    Err(err) => {
                        let response = Response::error(format!("bad request: {err}"));
                        self.send(
                            client,
                            ServerMessage::Control {
                                id,
                                response: serde_json::to_string(&response).unwrap_or_default(),
                            },
                        );
                        return;
                    },
                };
                // Apps are programs on the socket too: one started in a pane
                // (`artty attach`, a relay) is held to what the pane's are.
                let pid = self.clients.get(&client).and_then(|c| c.pid);
                let peer = Peer { conn: client, pid };
                self.control(request, Waiter::App(client, id), Some(peer));
            },
        }
    }

    // Control requests (the `artty` command and agent hooks).

    /// A control request, answered now or (`artty run`, `ask`, `approve`)
    /// once what it waits for happens. `peer`: from the `artty` command
    /// (else from an app).
    fn control(&mut self, request: Request, waiter: Waiter, peer: Option<Peer>) {
        let request = match self.acp_agents(request) {
            Ok(request) => request,
            Err(message) => return Self::answer(&self.clients, waiter, Response::error(message)),
        };
        let deadline = |secs: Option<u64>| secs.map(|s| Instant::now() + Duration::from_secs(s));
        match request {
            Request::Approve { tab, agent, tool_name, tool_input, suggestions } => {
                let Some(peer) = peer.filter(|_| matches!(waiter, Waiter::Command(_))) else {
                    let error = Response::error("permission requests come from agents' hooks");
                    return Self::answer(&self.clients, waiter, error);
                };
                match self.open_approval(tab, peer, agent, tool_name, tool_input, suggestions) {
                    Ok(()) => {
                        self.approval_waiters.insert(peer.conn, waiter);
                    },
                    Err(message) => Self::answer(&self.clients, waiter, Response::error(message)),
                }
            },
            // Reading agents' transcripts takes a while: off the main loop.
            Request::Sessions { text, limit } => {
                let limit = limit.unwrap_or(30).min(200);
                let live: HashSet<String> = self
                    .panes
                    .values()
                    .filter_map(|p| p.agent_session().map(str::to_owned))
                    .collect();
                let reply = self.reply_later(waiter);
                let _ =
                    std::thread::Builder::new().name("artty-sessions".into()).spawn(move || {
                        let sessions = match text.as_deref().map(str::trim) {
                            Some(text) if !text.is_empty() => crate::sessions::search_past(text)
                                .into_iter()
                                .filter(|past| !live.contains(&past.hit.session))
                                .take(limit)
                                .collect(),
                            _ => crate::sessions::recent(limit, &live),
                        };
                        reply(Response::Sessions { sessions });
                    });
            },
            // (Conversations had: read from their transcripts, off the loop.)
            Request::RecentFolders { near } => {
                let mut folders: Vec<PathBuf> = Vec::new();
                let near = near.and_then(|n| {
                    self.draft_dirs.get(&n).cloned().or_else(|| self.panes.get(&n)?.session.cwd())
                });
                folders.extend(near);
                // (The panes used last first.)
                let mut panes: Vec<&Pane> = self.panes.values().collect();
                panes.sort_by_key(|p| std::cmp::Reverse(p.active));
                folders.extend(panes.iter().filter_map(|p| p.session.cwd()));
                let live: HashSet<String> = self
                    .panes
                    .values()
                    .filter_map(|p| p.agent_session().map(str::to_owned))
                    .collect();
                let reply = self.reply_later(waiter);
                let _ = std::thread::Builder::new().name("artty-folders".into()).spawn(move || {
                    let had = crate::sessions::recent(60, &live);
                    folders.extend(had.into_iter().filter_map(|past| past.hit.cwd));
                    let mut seen = HashSet::new();
                    let folders = folders
                        .into_iter()
                        .filter(|path| path.is_dir() && seen.insert(path.clone()))
                        .take(20)
                        .map(|path| {
                            let git = path.ancestors().any(|dir| dir.join(".git").exists());
                            artty_core::control::RecentFolder { path, git }
                        })
                        .collect();
                    reply(Response::Folders { folders });
                });
            },
            // (The login shell's PATH may take its start to learn.)
            Request::Startable => {
                let adapters = self.config.acp.clone();
                let reply = self.reply_later(waiter);
                let _ =
                    std::thread::Builder::new().name("artty-startable".into()).spawn(move || {
                        let found = |program: &str| artty_core::find_program(program).is_some();
                        reply(Response::Startable {
                            agents: artty_core::launch::offers(&adapters, found),
                        });
                    });
            },
            Request::Conversation { session, limit } => {
                let reply = self.reply_later(waiter);
                let _ =
                    std::thread::Builder::new().name("artty-sessions".into()).spawn(move || {
                        reply(match crate::sessions::conversation(&session, limit.unwrap_or(60)) {
                            Some(messages) => Response::Conversation { messages },
                            None => Response::error(format!(
                                "no conversation {session} (only Claude Code's are read)"
                            )),
                        })
                    });
            },
            Request::ThreadClear { tab } => {
                let response = if self.in_a_pane(peer) {
                    Response::error(
                        "a thread is the user's to clear, not from inside artty's panes",
                    )
                } else if !self.panes.contains_key(&tab) {
                    Response::error(format!("no pane {tab}"))
                } else {
                    self.threads.clear(tab);
                    self.replies.read_pane(tab);
                    self.keep(Instant::now());
                    Response::Ok
                };
                Self::answer(&self.clients, waiter, response);
            },
            Request::Decide { id, allow, message, always } => {
                let decision = Decision { allow, message, permissions: Vec::new() };
                let response = self.decide(id, decision, always, peer);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            // Not keys from a program in a pane (an agent answering its own
            // prompt) while asking permission.
            Request::Send { tab, .. } if self.in_a_pane(peer) && self.asking_permission(tab) => {
                let error = Response::error(
                    "the pane's agent is asking for permission, which can't be answered from \
                     inside artty's panes: answer it in the pane, or in the artty app",
                );
                Self::answer(&self.clients, waiter, error);
            },
            Request::Run { tab, command, timeout_secs } => match self.start_run(tab, &command) {
                Ok(pane) => {
                    self.runs.push(PendingRun { pane, waiter, deadline: deadline(timeout_secs) })
                },
                Err(message) => Self::answer(&self.clients, waiter, Response::error(message)),
            },
            request @ (Request::New { task: Some(_), .. } | Request::New { fork: Some(_), .. }) => {
                let response = self.start_with_task(request, peer).unwrap_or_else(Response::error);
                Self::answer(&self.clients, waiter, response);
                self.pump_asks(Instant::now());
            },
            Request::Ask { tab, text, raw, wait, timeout_secs, thread, back, auto } => {
                let from = self.pane_of_peer(peer);
                let agent = from.is_some_and(|p| self.runs_agent(p));
                // `artty ask`'s default: an agent hands the work on, its
                // answer to come back once done; anyone else waits.
                let back = back || (auto && agent);
                if back && from.is_some() && !agent {
                    let error = Response::error(
                        "--back: the answer comes back as a message to the agent asking, and no \
                         agent runs in this pane (wait for it instead)",
                    );
                    Self::answer(&self.clients, waiter, error);
                    return;
                }
                // An agent's `--back`: its answer comes to it as a message,
                // so nothing waits for it (it'd come twice).
                if back && wait && from.is_some() {
                    let error = Response::error("--back doesn't wait: the answer comes to you");
                    Self::answer(&self.clients, waiter, error);
                    return;
                }
                if back && from.is_none() && thread.is_none() {
                    let error = Response::error(
                        "--back: the answer comes back to the agent asking, from its own pane \
                         (this isn't one of artty's panes)",
                    );
                    Self::answer(&self.clients, waiter, error);
                    return;
                }
                let added = self.add_ask(tab, text, raw, from);
                if let Ok(ask) = added {
                    // Written from an agent's thread (or by that agent):
                    // a card there follows it.
                    let here = from.or(thread).filter(|&p| p != tab);
                    if let Some(here) = here.filter(|p| self.panes.contains_key(p)) {
                        self.start_handoff(ask, here, from.is_some(), back, from.is_some());
                    }
                }
                match added {
                    Ok(ask) if wait => {
                        self.ask_waiters.push(AskWaiter::one(ask, waiter, deadline(timeout_secs)))
                    },
                    Ok(ask) => {
                        let info = self.asks.info(ask).expect("just added");
                        Self::answer(&self.clients, waiter, Response::Ask { ask: info });
                    },
                    Err(message) => Self::answer(&self.clients, waiter, Response::error(message)),
                }
                self.pump_asks(Instant::now());
            },
            Request::AskDone { id, text, failed } => {
                let response = self.ask_done(id, &text, failed, peer);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            Request::AskBack { id } => {
                let response = self.ask_back(id, peer);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            Request::Post { source, text, needs_you, token, to, about } => {
                let posted = Posted { source, needs_you, token, to, about };
                let response = self.post(posted, &text, peer);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            Request::Listen { source, token, after, timeout_secs } => {
                let now = Instant::now();
                let source = match crate::posts::source_name(&source) {
                    Ok(source) => source,
                    Err(why) => return Self::answer(&self.clients, waiter, Response::error(why)),
                };
                let waiting = self.listen_waiters.iter().any(|w| w.source == source);
                let by = self.pane_of_peer(peer).and_then(|pane| self.ask_from(pane));
                let listened = self.listeners.listen(&source, token.as_deref(), by, now, waiting);
                let given = match listened {
                    Ok(given) => given,
                    Err(why) => return Self::answer(&self.clients, waiter, Response::error(why)),
                };
                // Just taken, or nowhere to go on from: from what the last
                // listener had (what it didn't comes next). Asking after a
                // message says it had it.
                if let Some(after) = after.filter(|_| token.is_some()) {
                    self.listeners.given(&source, after);
                }
                let Some(after) = after.filter(|_| token.is_some()) else {
                    let last = self.listeners.delivered(&source);
                    let heard = Response::Heard { token: given, messages: Vec::new(), last };
                    return Self::answer(&self.clients, waiter, heard);
                };
                let waiting = ListenWaiter {
                    source,
                    token: given,
                    after,
                    waiter,
                    // (A few seconds at most: one gone while it waits
                    // isn't seen till then.)
                    deadline: Some(
                        now + timeout_secs
                            .map_or(crate::listeners::POLL, Duration::from_secs)
                            .min(crate::listeners::POLL),
                    ),
                };
                if timeout_secs == Some(0)
                    || !self.listeners.since(&waiting.source, after).is_empty()
                {
                    self.answer_listen(waiting);
                } else {
                    self.listen_waiters.push(waiting);
                }
            },
            Request::Route { sources, to, needs_you, note } => {
                let by =
                    self.pane_of_peer(peer).and_then(|p| self.panes.get(&p)).map(|p| p.title());
                let response = self.add_route(sources, to, needs_you, note, by);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            Request::SourceSend { source, text } => {
                let response = self.source_send(&source, &text, peer);
                Self::answer(&self.clients, waiter, response.unwrap_or_else(Response::error));
            },
            Request::AskResult { id, wait, timeout_secs } => match self.asks.info(id) {
                None => Self::answer(
                    &self.clients,
                    waiter,
                    Response::error(format!("no ask {id} (asks are kept an hour once over)")),
                ),
                Some(info) if !wait || info.state.finished() => {
                    Self::answer(&self.clients, waiter, Response::Ask { ask: info })
                },
                Some(_) => {
                    self.ask_waiters.push(AskWaiter::one(id, waiter, deadline(timeout_secs)))
                },
            },
            Request::AskWait { ids, all, timeout_secs } => {
                if ids.is_empty() {
                    return Self::answer(&self.clients, waiter, Response::error("which asks?"));
                }
                if let Some(id) = ids.iter().find(|&&id| self.asks.info(id).is_none()) {
                    let message = format!("no ask {id} (asks are kept an hour once over)");
                    return Self::answer(&self.clients, waiter, Response::error(message));
                }
                let waiting = AskWaiter {
                    asks: ids,
                    all,
                    many: true,
                    waiter,
                    deadline: deadline(timeout_secs),
                };
                match waiting.over(&self.asks) || timeout_secs == Some(0) {
                    true => self.answer_asks(waiting),
                    false => self.ask_waiters.push(waiting),
                }
            },
            Request::Events { after, tab, timeout_secs, since_ms, posts } => {
                let posts = posts && tab.is_none();
                let Some(after) = after else {
                    let mut last = self.threads.newest();
                    if posts {
                        last = last.max(self.posts.newest());
                    }
                    let (events, posts) = match since_ms {
                        Some(since) => (
                            self.threads
                                .since(0, tab)
                                .into_iter()
                                .filter(|(_, entry)| entry.at_ms >= since)
                                .map(|(pane, entry)| artty_core::control::ThreadEvent {
                                    pane,
                                    entry,
                                })
                                .collect(),
                            if posts { self.posts.since_ms(since) } else { Vec::new() },
                        ),
                        None => (Vec::new(), Vec::new()),
                    };
                    let response = Response::Events { events, last, posts };
                    return Self::answer(&self.clients, waiter, response);
                };
                let waiting =
                    EventWaiter { after, tab, posts, waiter, deadline: deadline(timeout_secs) };
                if timeout_secs == Some(0) || self.events_after(&waiting) {
                    self.answer_events(waiting);
                } else {
                    self.event_waiters.push(waiting);
                }
            },
            request => {
                let response = self.respond(request).unwrap_or_else(Response::error);
                Self::answer(&self.clients, waiter, response);
            },
        }
    }

    /// A request from a program running in one of artty's panes (or one
    /// that can't be told apart from one). Apps' requests aren't.
    /// What a hook event says of files: an edit tool used (kept for the
    /// turn; another agent having changed the file lately is told in both
    /// threads), or a turn begun or over (the last one's files go in its
    /// thread, before its reply).
    fn follow_edits(&mut self, pane: PaneId, hook: &artty_core::control::HookEvent, now: Instant) {
        if let (Some(tool), Some(input)) = (&hook.tool_name, &hook.tool_input) {
            for (other, file) in self.edits.tool_used(pane, tool, input, now) {
                let (Some(this), Some(that)) = (self.ask_from(pane), self.ask_from(other)) else {
                    continue;
                };
                let (this_title, that_title) = (this.title.clone(), that.title.clone());
                self.threads.add(pane, ThreadItem::Overlap { file: file.clone(), other: that });
                self.threads.add(other, ThreadItem::Overlap { file: file.clone(), other: this });
                let name = std::path::Path::new(&file)
                    .file_name()
                    .map_or(file.clone(), |n| n.to_string_lossy().into_owned());
                self.notify_user(
                    pane,
                    Some("Two agents, one file"),
                    &format!("{this_title} and {that_title} both changed {name}"),
                );
            }
        }
        if hook.turn().is_some() || hook.session_boundary() {
            let files = self.edits.take_turn(pane);
            if !files.is_empty() {
                self.threads.add(pane, ThreadItem::Edited { files });
            }
        }
    }

    /// How many agents up `pane` was started from (by `artty new --task`
    /// from inside a pane): 0 for one the user started.
    fn depth(&self, pane: PaneId) -> usize {
        let mut depth = 0;
        let mut at = pane;
        while let Some(&parent) = self.parents.get(&at) {
            depth += 1;
            at = parent;
            // (A loop can't be made, but just in case.)
            if depth > self.panes.len() {
                break;
            }
        }
        depth
    }

    /// An agent named `AGENT-acp` (`artty new --agent claude-acp`, `/new
    /// claude-acp`) is run by `artty acp AGENT`, if it has an adapter; so is
    /// one started with a task (`headless-tasks`).
    fn acp_agents(&self, mut request: Request) -> Result<Request, String> {
        let exe = || {
            std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "artty".to_owned())
        };
        if let Request::New { command, fork: Some(source), cwd, .. } = &mut request {
            let agent = match command.as_slice() {
                [name] => name.strip_suffix("-acp").unwrap_or(name),
                _ => {
                    return Err("--fork: a copy of an agent's conversation (--agent claude)".into());
                },
            };
            if agent != "claude" || !self.config.acp.contains_key(agent) {
                return Err(format!(
                    "--fork: only Claude Code's conversations are copied (through its Agent \
                     Client Protocol adapter), not {agent}'s"
                ));
            }
            // (`SESSION@CURSOR`: up to a point in it.)
            let (session, at) = match source.split_once('@') {
                Some((session, at)) => (session.to_owned(), Some(at.to_owned())),
                None => (source.clone(), None),
            };
            if session.is_empty() || !session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                return Err(format!("--fork: {session} isn't a conversation's id"));
            }
            if at.as_ref().is_some_and(|at| {
                at.is_empty()
                    || !at
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
            }) {
                return Err(format!("--fork: {source} isn't a point in a conversation"));
            }
            if cwd.is_none() {
                *cwd = crate::sessions::claude_cwd(&session).filter(|dir| dir.is_dir());
            }
            *command = vec![exe(), "acp".into(), agent.to_owned(), "--fork".into(), session];
            if let Some(at) = at {
                command.extend(["--at".to_owned(), at]);
            }
            return Ok(request);
        }
        if let Request::New { command, task, .. } = &mut request {
            self.acp_command(command, task.is_some());
        }
        Ok(request)
    }

    /// `AGENT-acp` (or, with a task and `headless-tasks`, `AGENT`) as
    /// `artty acp AGENT`, if the agent has an adapter.
    fn acp_command(&self, command: &mut Vec<String>, task: bool) {
        if let [name] = command.as_slice()
            && let Some(agent) = name
                .strip_suffix("-acp")
                .or(Some(name.as_str()).filter(|_| task && self.config.headless_tasks))
            && self.config.acp.contains_key(agent)
        {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "artty".to_owned());
            *command = vec![exe, "acp".to_owned(), agent.to_owned()];
        }
    }

    /// Open a tab with its first message: the tab as asked, then the task
    /// as an ask of its agent, from the agent asking (if one is: its
    /// thread gets a card), so many agents deep at most.
    fn start_with_task(
        &mut self,
        request: Request,
        peer: Option<Peer>,
    ) -> Result<Response, String> {
        let Request::New {
            cwd,
            command,
            title,
            focus,
            split,
            target,
            workspace,
            worktree,
            task,
            thread,
            back,
            fork,
        } = request
        else {
            unreachable!("only a tab")
        };
        if let Some(task) = &task
            && (task.trim().is_empty() || crate::asks::commandlike(task))
        {
            return Err("--task: a message for the agent (not a /, ! or # command)".into());
        }
        let asker = self.pane_of_peer(peer);
        let most = self.config.max_agent_depth;
        if let Some(asker) = asker
            && most > 0
            && self.depth(asker) >= most
        {
            return Err(format!(
                "agents started by agents go {most} deep at most (the user's max-agent-depth \
                 setting)"
            ));
        }
        let open = Request::New {
            cwd,
            command,
            title,
            focus,
            split,
            target,
            workspace,
            worktree,
            task: None,
            thread: None,
            back: false,
            fork: None,
        };
        let Response::Tab { id } = self.respond(open)? else {
            return Err("the tab didn't open".into());
        };
        // Under the agent that started it, else (a copy) under the one whose
        // conversation it's a copy of, if that's running here.
        let source = fork.as_deref().and_then(|session| {
            self.panes
                .iter()
                .find(|&(&p, pane)| p != id && pane.agent_session() == Some(session))
                .map(|(&p, _)| p)
        });
        match (asker, source) {
            (Some(asker), _) => _ = self.parents.insert(id, asker),
            (None, Some(source)) => _ = self.copied_from.insert(id, source),
            (None, None) => {},
        }
        let Some(task) = task else { return Ok(Response::Tab { id }) };
        let ask = self.add_ask(id, task, false, asker)?;
        let here = asker.or(thread).filter(|&p| p != id && self.panes.contains_key(&p));
        if let Some(here) = here {
            // Started by an agent: its answer comes back to it once done.
            let agent = asker.is_some_and(|p| self.runs_agent(p));
            let back = if asker.is_some() { agent } else { back };
            self.start_handoff(ask, here, asker.is_some(), back, agent);
        }
        Ok(Response::Started { id, ask })
    }

    /// A command in `pane` finished: the whens it sets off, handed to their
    /// agents (asked, or started with it); once-only ones gone.
    fn fire_whens(&mut self, pane: PaneId, record: &artty_core::CommandRecord) {
        use crate::when::{Finished, Handler, message};
        let fired: Vec<crate::when::When> =
            self.whens.iter().filter(|w| w.pane == pane && w.fires(record.exit)).cloned().collect();
        if fired.is_empty() {
            return;
        }
        self.whens.retain(|w| w.pane != pane || !w.fires(record.exit) || w.every);
        let workspace = self
            .place_of(pane)
            .and_then(|(w, _)| self.workspaces.get(&w))
            .map(|w| w.name.clone().unwrap_or_else(|| w.title.clone()));
        let title = self.panes.get(&pane).map(|p| p.title()).unwrap_or_default();
        let place = match &workspace {
            Some(workspace) => format!("{workspace} · {title}"),
            None => title,
        };
        let cwd = self.panes.get(&pane).and_then(|p| p.session.cwd());
        let took = record.finished.map(|end| end.saturating_duration_since(record.started));
        for when in fired {
            let text = message(&Finished {
                pane,
                place: &place,
                command: record.command.as_deref(),
                exit: record.exit,
                took,
                output: &record.output,
                note: when.note.as_deref(),
            });
            let handed = match &when.handler {
                Handler::Ask(agent) => self.add_ask(*agent, text, false, None).map(|_| ()),
                Handler::New(agent) => {
                    let start = Request::New {
                        cwd: cwd.clone(),
                        command: vec![agent.clone()],
                        title: None,
                        focus: false,
                        split: None,
                        target: None,
                        workspace: workspace.clone(),
                        worktree: None,
                        task: Some(text),
                        thread: None,
                        back: false,
                        fork: None,
                    };
                    self.acp_agents(start)
                        .and_then(|start| self.start_with_task(start, None))
                        .map(|_| ())
                },
            };
            if let Err(err) = handed {
                log::warn!("when {} (pane {pane}): {err}", when.id);
                self.notify_user(pane, Some("artty when"), &format!("Couldn't hand it on: {err}"));
            }
        }
        self.pump_asks(Instant::now());
        self.keep(Instant::now());
    }

    /// The route posts handed to the agent in `to` go by (`--to`), made
    /// when first needed.
    fn direct_route(&mut self, to: PaneId) -> &mut crate::routes::Route {
        let at = match self.routes.iter().position(|r| r.direct && r.to == to) {
            Some(at) => at,
            None => {
                self.routes.push(crate::routes::Route::direct(crate::queue::next_id(), to));
                self.routes.len() - 1
            },
        };
        &mut self.routes[at]
    }

    /// A new route (set from the tab titled `by`, if one of artty's).
    fn add_route(
        &mut self,
        sources: Vec<String>,
        to: PaneId,
        needs_you: bool,
        note: Option<String>,
        by: Option<String>,
    ) -> Result<Response, String> {
        if !self.panes.contains_key(&to) {
            return Err(format!("no pane {to}"));
        }
        let sources =
            sources.iter().map(|s| crate::posts::source_name(s)).collect::<Result<Vec<_>, _>>()?;
        let route = crate::routes::Route {
            id: crate::queue::next_id(),
            sources,
            needs_you,
            to,
            note: note.filter(|n| !n.trim().is_empty()),
            pending: Vec::new(),
            ask: None,
            in_flight: Vec::new(),
            stalled: None,
            retry_at: None,
            by,
            direct: false,
        };
        let info = route.info();
        self.routes.push(route);
        self.keep(Instant::now());
        Ok(Response::Routes { routes: vec![info] })
    }

    /// Hand routes' waiting posts to their agents: a batch each, once the
    /// last is over (till then they wait, to go together: a turn a batch).
    /// A batch not taken (its ask failed) goes again; an agent not there
    /// holds its route up (said once, tried again every so often).
    fn pump_routes(&mut self) {
        use artty_core::control::AskState;
        let now = Instant::now();
        let mut changed = false;
        for at in 0..self.routes.len() {
            let route = &self.routes[at];
            let last = route.ask.and_then(|ask| self.asks.info(ask)).map(|ask| ask.state);
            if last.is_some_and(|state| !state.finished()) {
                // Waiting for an agent there (none running): said, once.
                let agent = self.panes.get(&route.to).is_some_and(|p| {
                    matches!(p.status, Status::Agent { .. }) || p.process.foreground.is_none()
                });
                let why = (last == Some(AskState::Queued) && !agent)
                    .then(|| format!("no agent is running in tab {}: waiting for one", route.to));
                if route.stalled != why {
                    let (to, count) = (route.to, route.in_flight.len() + route.pending.len());
                    self.routes[at].stalled = why.clone();
                    if let Some(why) = why {
                        let body = format!("{count} post(s) waiting: {why}");
                        self.notify_user(to, Some("artty feed route"), &body);
                    }
                }
                continue;
            }
            if route.ask.is_some() {
                // Over (or forgotten, an hour on): not taken, back in line.
                let route = &mut self.routes[at];
                let back = std::mem::take(&mut route.in_flight);
                if matches!(last, Some(AskState::Failed | AskState::Cancelled)) {
                    route.pending.splice(0..0, back);
                }
                route.ask = None;
                changed = true;
            }
            let route = &self.routes[at];
            if route.pending.is_empty() || route.retry_at.is_some_and(|at| now < at) {
                continue;
            }
            let posts: Vec<artty_core::control::Post> = self
                .posts
                .since(0)
                .into_iter()
                .filter(|p| route.pending.contains(&p.seq))
                .collect();
            if posts.is_empty() {
                // (No longer kept, all of them.)
                self.routes[at].pending.clear();
                changed = true;
                continue;
            }
            let (text, left) = crate::routes::message(route, &posts, crate::routes::clock);
            let (to, id) = (route.to, route.id);
            let handed: Vec<u64> = posts[..posts.len() - left].iter().map(|p| p.seq).collect();
            match self.add_ask(to, text, false, None) {
                Ok(ask) => {
                    let route = &mut self.routes[at];
                    // (Those no longer kept: gone too.)
                    route
                        .pending
                        .retain(|seq| !handed.contains(seq) && posts.iter().any(|p| p.seq == *seq));
                    route.ask = Some(ask);
                    route.in_flight = handed;
                    route.stalled = None;
                    route.retry_at = None;
                    changed = true;
                },
                Err(err) => {
                    let route = &mut self.routes[at];
                    route.retry_at = Some(now + ROUTE_RETRY);
                    if route.stalled.as_ref() != Some(&err) {
                        log::warn!("route {id} (pane {to}): {err}");
                        route.stalled = Some(err.clone());
                        let body = format!("{} post(s) waiting for it: {err}", route.pending.len());
                        self.notify_user(to, Some("artty feed route"), &body);
                    }
                },
            }
        }
        // Hand-off routes (`--to`) with nothing left: gone.
        let before = self.routes.len();
        self.routes.retain(|r| {
            !(r.direct && r.pending.is_empty() && r.ask.is_none() && r.in_flight.is_empty())
        });
        changed |= self.routes.len() != before;
        if changed {
            self.pump_asks(now);
            self.keep(now);
        }
    }

    /// The agent in `pane`, as an ask names it.
    fn ask_from(&self, pane: PaneId) -> Option<artty_core::control::AskFrom> {
        let p = self.panes.get(&pane)?;
        let agent = match &p.status {
            Status::Agent { name, .. } => Some(name.clone()),
            _ => p.agent_name(),
        };
        Some(artty_core::control::AskFrom { pane, title: p.title(), agent })
    }

    /// Ask `ask` was written in `here`'s thread (by its agent, `by_agent`):
    /// a card there follows it; `back`: its answer goes there too, once
    /// its agent says it's done if `until_done` (told how, at the end of
    /// the message), else once its turn ends.
    fn start_handoff(
        &mut self,
        ask: u64,
        here: PaneId,
        by_agent: bool,
        back: bool,
        until_done: bool,
    ) {
        let Some(info) = self.asks.info(ask) else { return };
        let Some(to) = self.ask_from(info.pane) else { return };
        let text = self.asks.text_of(ask).unwrap_or_default().to_owned();
        self.asks.set_handoff(ask, here, back, until_done);
        let card = ThreadItem::Handoff {
            ask,
            to,
            text,
            by_agent,
            state: info.state,
            reply: None,
            error: None,
            forwarded: None,
            back,
            not_done: false,
        };
        self.threads.add(here, card);
        if back && until_done {
            let asker = self.agent_name(here);
            self.asks.append(ask, &done_note(ask, &asker));
        }
        self.keep(Instant::now());
    }

    /// The pane `pane`'s tab is under in the sidebar, if one: where it was
    /// put (`artty nest`), else the agent that started it, or whose
    /// conversation it's a copy of.
    fn under(&self, pane: PaneId) -> Option<PaneId> {
        let auto = || self.parents.get(&pane).or(self.copied_from.get(&pane)).copied();
        let under = match self.nests.get(&pane) {
            Some(put) => *put,
            None => auto(),
        };
        under.filter(|p| self.panes.contains_key(p))
    }

    /// Put `tab`'s tab (all its panes) under `under`'s, or under none.
    fn nest(&mut self, tab: PaneId, under: Option<PaneId>) -> Result<(), String> {
        let (workspace, index) = self.place_of(tab).ok_or(format!("no pane {tab}"))?;
        let panes = self.workspaces[&workspace].tabs[index].root.panes();
        if let Some(under) = under {
            let (theirs, _) = self.place_of(under).ok_or(format!("no pane {under}"))?;
            if panes.contains(&under) {
                return Err("nest: a tab can't go under itself".into());
            }
            if theirs != workspace {
                return Err(format!(
                    "nest: pane {under} is in another workspace (a tab goes under one in its own)"
                ));
            }
            // Not under one of its own (a loop).
            let mut at = Some(under);
            let mut seen = HashSet::new();
            while let Some(pane) = at.filter(|&p| seen.insert(p)) {
                let tab_panes =
                    self.place_of(pane).map(|(w, t)| self.workspaces[&w].tabs[t].root.panes());
                if tab_panes.as_ref().is_some_and(|ps| ps.iter().any(|p| panes.contains(p))) {
                    return Err(format!(
                        "nest: pane {under}'s tab is under this one: take it out first"
                    ));
                }
                let tab_panes = tab_panes.unwrap_or_default();
                at = tab_panes
                    .iter()
                    .find_map(|&p| self.under(p).filter(|u| !tab_panes.contains(u)));
            }
        }
        for pane in panes {
            self.nests.insert(pane, under);
        }
        self.keep(Instant::now());
        Ok(())
    }

    /// Whether an agent runs in `pane` (one its asks' answers can be given).
    fn runs_agent(&self, pane: PaneId) -> bool {
        self.panes.get(&pane).is_some_and(|p| matches!(p.status, Status::Agent { .. }))
    }

    /// An agent as named in messages: its tab's title, and which agent.
    fn agent_name(&self, pane: PaneId) -> String {
        match self.ask_from(pane) {
            Some(to) => match &to.agent {
                Some(agent) => format!("{} ({agent})", to.title),
                None => to.title.clone(),
            },
            None => format!("pane {pane}"),
        }
    }

    /// Ask `id`'s message as quoted back to the asker (without the note on
    /// saying it's done).
    fn asked(&self, id: u64) -> String {
        let text = self.asks.text_of(id).unwrap_or_default();
        let text = text.split(DONE_NOTE).next().unwrap_or_default();
        text.lines().map(|line| format!("> {line}\n")).collect()
    }

    /// Bring handoffs' cards up to date with their asks; give the answers
    /// asked for back.
    fn follow_handoffs(&mut self, now: Instant) {
        for id in self.asks.handoffs_due() {
            let (Some(info), Some(handoff)) = (self.asks.info(id), self.asks.handoff(id)) else {
                continue;
            };
            if !handoff.synced {
                self.threads.handoff(id, info.state, info.reply.clone(), info.error.clone(), None);
            }
            if handoff.owed() {
                self.follow_owed(id, &info, handoff, now);
                continue;
            }
            if handoff.synced || !info.state.finished() {
                continue;
            }
            let mut forwarded = None;
            // An agent's own ask comes back failed too: it went on without
            // waiting for the answer.
            let own = info.from.as_ref().is_some_and(|f| f.pane == handoff.pane);
            let failed = own && info.state == AskState::Failed;
            if handoff.back && (info.state == AskState::Answered || failed) {
                match self.forward(id) {
                    Ok(ask) => forwarded = Some(ask),
                    Err(message) => {
                        let error = format!("not brought back: {message}");
                        self.threads.handoff(id, info.state, info.reply, Some(error), None);
                    },
                }
            }
            self.asks.handoff_synced(id, forwarded);
            self.keep(now);
        }
    }

    /// An ask whose answer goes back once its agent says it's done: told
    /// to the asker when it does, or if it can't any more (failed, its tab
    /// closed, its agent quit). A turn ended without saying so gets its
    /// agent one reminder; a second, the asker told it's not done yet.
    fn follow_owed(&mut self, id: u64, info: &AskInfo, h: crate::asks::Handoff, now: Instant) {
        use artty_core::control::ANSWER_BACK as BACK;
        // Nobody to tell any more.
        if !self.panes.contains_key(&h.pane) {
            self.asks.update_handoff(id, |h| (h.settled, h.synced) = (true, true));
            self.threads.handoff_not_done(id, false);
            self.keep(now);
            return;
        }
        let name = self.agent_name(info.pane);
        let asked = self.asked(id);
        if let Some((failed, text)) = self.asks.done_of(id) {
            let message = match failed {
                true => format!("{BACK}{id} failed: {name}] What you asked it:\n{asked}\n{text}"),
                false => format!("{BACK}{id} done by {name}] What you asked it:\n{asked}\n{text}"),
            };
            let (reply, error) = if failed { (None, Some(text)) } else { (Some(text), None) };
            self.settle(id, message, info.state, reply, error);
            return;
        }
        let gone = |why: &str| {
            format!("{BACK}{id} failed: {name}] {why} before it said it was done:\n{asked}")
        };
        match info.state {
            AskState::Answered => {},
            AskState::Failed => {
                let why = info.error.clone().unwrap_or_else(|| "it failed".into());
                let message = format!(
                    "{BACK}{id} failed: {name}] What you asked it wasn't answered: {why}\n{asked}"
                );
                self.settle(id, message, info.state, None, info.error.clone());
                return;
            },
            AskState::Cancelled => {
                self.asks.update_handoff(id, |h| (h.settled, h.synced) = (true, true));
                self.threads.handoff_not_done(id, false);
                self.keep(now);
                return;
            },
            // With its agent still.
            _ => return,
        }
        if !self.panes.contains_key(&info.pane) {
            let message = gone("Its tab closed");
            self.settle(id, message, info.state, None, Some("its tab closed".into()));
            return;
        }
        if self.asks.ended(info.pane) {
            let message = gone("Its agent quit");
            self.settle(id, message, info.state, None, Some("its agent quit".into()));
            return;
        }
        self.threads.handoff_not_done(id, true);
        match h.reminder {
            None => {
                let asker = self.agent_name(h.pane);
                let text = format!(
                    "{}{id}, from {asker}] You ended a turn without saying it's done. \
                     If it's finished, run `artty done \"what you did or found\"` now \
                     (`--failed \"why\"` if it can't be done; `artty done {id} ...` if it asks \
                     which). If you're still at it (a background task, waiting on something), \
                     say what's left and carry on; run it once it's finished.",
                    artty_core::control::DONE_REMINDER
                );
                match self.add_ask(info.pane, text, false, Some(h.pane)) {
                    Ok(reminder) => self.asks.update_handoff(id, |h| h.reminder = Some(reminder)),
                    // (It can't be reminded: the asker's told it's not done.)
                    Err(_) => self.asks.update_handoff(id, |h| h.reminder = Some(0)),
                }
                self.asks.update_handoff(id, |h| h.synced = true);
                self.keep(now);
            },
            Some(reminder) if !h.told_not_done && self.asks.finished(reminder) => {
                let last = self.asks.info(reminder).and_then(|r| r.reply).or(info.reply.clone());
                let last = last.unwrap_or_else(|| "(nothing)".into());
                let message = format!(
                    "{BACK}{id} not done: {name}] It ended two turns without saying it's done \
                     (artty done). What you asked it:\n{asked}\nIts last reply:\n{last}\n\n(If it \
                     says it's done later, that comes to you too.)"
                );
                let forwarded = self.add_ask(h.pane, message, false, Some(info.pane)).ok();
                self.asks.update_handoff(id, |h| {
                    h.told_not_done = true;
                    h.forwarded = forwarded.or(h.forwarded);
                });
                self.threads.handoff(id, info.state, info.reply.clone(), None, forwarded);
                self.keep(now);
            },
            Some(_) => {},
        }
    }

    /// Give ask `id`'s asker `message`, and expect nothing more of it.
    fn settle(
        &mut self,
        id: u64,
        message: String,
        state: AskState,
        reply: Option<String>,
        error: Option<String>,
    ) {
        let Some(h) = self.asks.handoff(id) else { return };
        self.threads.handoff_not_done(id, false);
        let asked = self.asks.info(id).map(|i| i.pane);
        let forwarded = match self.add_ask(h.pane, message, false, asked) {
            Ok(ask) => Some(ask),
            Err(why) => {
                let error = Some(format!("not brought back: {why}"));
                self.threads.handoff(id, state, reply.clone(), error, None);
                None
            },
        };
        self.asks.update_handoff(id, |h| {
            (h.settled, h.synced) = (true, true);
            h.forwarded = forwarded.or(h.forwarded);
        });
        if forwarded.is_some() {
            self.threads.handoff(id, state, reply, error, forwarded);
        }
        self.keep(Instant::now());
    }

    /// The agent asked says it's done with ask `id` (`artty done`): told
    /// to the asker at once.
    fn ask_done(
        &mut self,
        id: Option<u64>,
        text: &str,
        failed: bool,
        peer: Option<Peer>,
    ) -> Result<Response, String> {
        let here = self.pane_of_peer(peer);
        // What's open here, to choose from, listed.
        let open = |this: &Self| -> String {
            let Some(pane) = here else { return String::new() };
            let lines: Vec<String> = this
                .asks
                .awaiting_done(pane)
                .into_iter()
                .filter_map(|id| this.asks.info(id))
                .map(|info| {
                    let from = info.from.map_or("someone".into(), |f| f.title);
                    let asked = this.asked(info.id);
                    let first = asked.lines().next().unwrap_or_default().trim_start_matches("> ");
                    format!("\n  artty done {} ...   (from {from}: {first})", info.id)
                })
                .collect();
            match lines.is_empty() {
                true => " Nothing handed to this pane is waiting for it.".into(),
                false => format!(" Waiting for it here:{}", lines.concat()),
            }
        };
        let id = match (id, here) {
            (Some(id), _) => id,
            (None, Some(pane)) => match self.asks.awaiting_done(pane).as_slice() {
                [one] => *one,
                [] => return Err("done: nothing handed to this pane is waiting for it".into()),
                _ => return Err(format!("done: several asks are; say which.{}", open(self))),
            },
            (None, None) => return Err("done: which ask? (artty done ID TEXT)".into()),
        };
        let Some(info) = self.asks.info(id) else {
            return Err(format!("done: no ask {id}.{}", open(self)));
        };
        if let Some(pane) = here.filter(|&p| p != info.pane) {
            return Err(format!(
                "ask {id} was asked of pane {}, not this one (pane {pane}): only its agent says \
                 it's done.{}",
                info.pane,
                open(self)
            ));
        }
        let text = text.trim();
        if text.is_empty() {
            return Err("done: say what was done or found (or, with --failed, why not)".into());
        }
        if let Err(why) = self.asks.done(id, failed, text.to_owned()) {
            return Err(format!("{why}.{}", open(self)));
        }
        let now = Instant::now();
        self.follow_handoffs(now);
        self.pump_asks(now);
        self.keep(now);
        Ok(Response::Ask { ask: self.asks.info(id).ok_or("the ask is gone")? })
    }

    /// The agent that asked `id` stopped waiting for it (`--wait` ran out
    /// of time): its answer, its turn's reply, comes to it as a message.
    fn ask_back(&mut self, id: u64, peer: Option<Peer>) -> Result<Response, String> {
        let from = self.pane_of_peer(peer);
        let from = from.filter(|&p| self.runs_agent(p));
        let from = from.ok_or("ask back: only an agent in artty's panes is given answers")?;
        let info = self.asks.info(id).ok_or(format!("no ask {id}"))?;
        if info.from.as_ref().map(|f| f.pane) != Some(from) {
            return Err(format!("ask {id} isn't this pane's"));
        }
        if self.asks.handoff(id).is_none() {
            self.asks.set_handoff(id, from, true, false);
        }
        self.asks.bring_back(id)?;
        let now = Instant::now();
        self.follow_handoffs(now);
        self.pump_asks(now);
        self.keep(now);
        Ok(Response::Ask { ask: self.asks.info(id).ok_or("the ask is gone")? })
    }

    /// Give answered ask `id`'s answer to the agent whose thread it was
    /// written in: an ask of its own, from the agent that answered.
    fn forward(&mut self, id: u64) -> Result<u64, String> {
        use artty_core::control::ANSWER_BACK as BACK;
        let handoff = self.asks.handoff(id).ok_or("that ask wasn't written in another thread")?;
        if let Some(already) = handoff.forwarded {
            return Err(format!("already brought back (ask {already})"));
        }
        let info = self.asks.info(id).ok_or(format!("no ask {id}"))?;
        // Asked by the agent it goes back to, not written by the user in
        // its thread.
        let own = info.from.as_ref().is_some_and(|f| f.pane == handoff.pane);
        let failed = own && info.state == AskState::Failed;
        let reply = info.reply.clone().filter(|_| info.state == AskState::Answered);
        let reply = match reply {
            Some(reply) => reply,
            None if failed => info.error.clone().unwrap_or_else(|| "it failed".into()),
            None => return Err("it isn't answered (yet)".into()),
        };
        let name = self.agent_name(info.pane);
        let asked = self.asked(id);
        let text = if failed {
            format!(
                "{BACK}{id} failed: {name}] What you asked it wasn't answered: {reply}\n{asked}"
            )
        } else if own {
            format!("{BACK}{id} answered by {name}] What you asked it:\n{asked}\n{reply}")
        } else {
            format!(
                "Answer from {name}, to a message the user sent it from your thread (in artty):\n\
                 {asked}\n{reply}"
            )
        };
        let ask = self.add_ask(handoff.pane, text, false, Some(info.pane))?;
        self.asks.handoff_synced(id, Some(ask));
        let (reply, error) = if failed { (None, info.error) } else { (Some(reply), None) };
        self.threads.handoff(id, info.state, reply, error, Some(ask));
        self.keep(Instant::now());
        Ok(ask)
    }

    /// A post (`artty feed post`): from `source`, or the agent in the pane
    /// it's from (which it's from is kept either way, so a source posted
    /// as from an agent's pane says so).
    fn post(&mut self, posted: Posted, text: &str, peer: Option<Peer>) -> Result<Response, String> {
        let Posted { source, needs_you, token, to, about } = posted;
        let source = source.as_deref().map(crate::posts::source_name).transpose()?;
        if let Some(source) = &source {
            let waiting = self.listen_waiters.iter().any(|w| w.source == *source);
            self.listeners.may_post(source, token.as_deref(), Instant::now(), waiting)?;
        }
        for (flag, pane) in [("--to", to), ("--about", about)] {
            if let Some(pane) = pane.filter(|p| !self.panes.contains_key(p)) {
                return Err(format!("feed post: {flag}: no tab {pane} here"));
            }
        }
        let text = crate::posts::clean(text);
        if text.trim().is_empty() {
            return Err("feed post: nothing to post".into());
        }
        let pane = self.pane_of_peer(peer);
        if to.is_some() {
            // (A hand-off is a source's: an agent asks with `artty ask`,
            // which names it as the sender.)
            if source.is_none() {
                return Err("feed post: --to needs --source NAME (whose post it is)".into());
            }
            if pane.is_some_and(|p| matches!(self.panes[&p].status, Status::Agent { .. })) {
                return Err("feed post: --to isn't for agents: to give another agent something, \
                            artty ask (it names you)"
                    .into());
            }
        }
        if source.is_none() && pane.is_none() {
            return Err(
                "feed post: from outside artty's panes, say whose it is (--source NAME)".into()
            );
        }
        let from = pane.and_then(|pane| self.ask_from(pane));
        let post = self.posts.add(source.clone(), from, text, needs_you, to, about);
        match to {
            // Handed to its agent, as a route would (no route takes it).
            Some(to) => self.direct_route(to).wait_for(post.seq),
            None => {
                for route in self.routes.iter_mut().filter(|r| r.takes(&post)) {
                    route.wait_for(post.seq);
                }
            },
        }
        self.pump_routes();
        if needs_you {
            let first = post.text.lines().next().unwrap_or_default().to_owned();
            match (post.place(), &source) {
                (Some(pane), _) => {
                    if let Some(state) = self.panes.get_mut(&pane) {
                        state.alert(Some(first.clone()));
                    }
                    self.notify_user(pane, source.as_deref(), &first);
                },
                (None, Some(source)) => self.notify_anyone(source, &first),
                (None, None) => unreachable!("refused above"),
            }
        }
        self.keep(Instant::now());
        self.follow_events(Instant::now());
        Ok(Response::Posted { post })
    }

    /// A message to the program listening for `source`, from the pane it's
    /// sent from (if one of artty's), else the user.
    fn source_send(
        &mut self,
        source: &str,
        text: &str,
        peer: Option<Peer>,
    ) -> Result<Response, String> {
        let source = crate::posts::source_name(source)?;
        let text = crate::posts::clean(text);
        if text.trim().is_empty() {
            return Err("nothing to send".into());
        }
        let from = self.pane_of_peer(peer).and_then(|pane| self.ask_from(pane));
        let now = Instant::now();
        let waiting = self.listen_waiters.iter().any(|w| w.source == source);
        let id = self.listeners.send(&source, text, from, now, waiting)?;
        self.follow_listens(now);
        Ok(Response::SourceSent { id })
    }

    fn answer_listen(&mut self, waiter: ListenWaiter) {
        let messages = self.listeners.since(&waiter.source, waiter.after);
        let last = messages.last().map_or(waiter.after, |m| m.id);
        let heard = Response::Heard { token: waiter.token, messages, last };
        Self::answer(&self.clients, waiter.waiter, heard);
    }

    /// Answer listeners with messages for them (or that waited long
    /// enough).
    fn follow_listens(&mut self, now: Instant) {
        if self.listen_waiters.is_empty() {
            return;
        }
        let all = std::mem::take(&mut self.listen_waiters);
        let (ready, waiting): (Vec<ListenWaiter>, Vec<ListenWaiter>) =
            all.into_iter().partition(|w| {
                w.deadline.is_some_and(|d| d <= now)
                    || !self.listeners.since(&w.source, w.after).is_empty()
            });
        self.listen_waiters = waiting;
        for waiter in ready {
            self.answer_listen(waiter);
        }
    }

    /// Tell the user something that's no pane's (a source's post).
    fn notify_anyone(&self, title: &str, body: &str) {
        if !self.config.notifications {
            return;
        }
        if self.clients.is_empty() {
            return osascript_notify(title, body);
        }
        for client in self.told_of(Instant::now()) {
            self.send(
                client,
                ServerMessage::Notify {
                    title: title.to_owned(),
                    body: body.to_owned(),
                    window: None,
                    pane: None,
                },
            );
        }
    }

    /// The pane `peer` runs in (a program started in it, or under one).
    fn pane_of_peer(&self, peer: Option<Peer>) -> Option<PaneId> {
        let pid = peer?.pid?;
        self.panes.iter().find_map(|(&id, pane)| {
            let shell = pane.session.shell_pid()?;
            artty_core::descends_from(pid, &HashSet::from([shell])).then_some(id)
        })
    }

    fn in_a_pane(&self, peer: Option<Peer>) -> bool {
        let Some(peer) = peer else { return false };
        let Some(pid) = peer.pid else { return true };
        let panes: HashSet<i32> =
            self.panes.values().filter_map(|p| p.session.shell_pid()).collect();
        artty_core::descends_from(pid, &panes)
    }

    fn asking_permission(&self, tab: Option<PaneId>) -> bool {
        self.resolve(tab).is_ok_and(|pane| self.approvals.pending_in(pane))
    }

    fn open_approval(
        &mut self,
        tab: Option<PaneId>,
        peer: Peer,
        agent: Option<String>,
        tool_name: String,
        tool_input: serde_json::Value,
        suggestions: Vec<serde_json::Value>,
    ) -> Result<(), String> {
        let pane_id = tab.ok_or("which pane? (permission requests come from agents in artty)")?;
        let pane = self.panes.get_mut(&pane_id).ok_or(format!("no pane {pane_id}"))?;
        let now = Instant::now();
        let id = self.approvals.open(
            pane_id,
            peer.conn,
            agent.clone(),
            tool_name,
            tool_input,
            suggestions,
            now,
        );
        let info = self.approvals.info(id, now).expect("just opened");
        let message = format!("Allow {}?", info.summary);
        self.threads.add(
            pane_id,
            ThreadItem::Permission {
                id,
                tool_name: info.tool_name.clone(),
                summary: info.summary.clone(),
                state: info.state,
                input: info.tool_input.clone(),
            },
        );
        pane.process = pane.session.process();
        pane.report(AgentState::Waiting, Some(message.clone()), None, agent);
        self.notify_user(pane_id, Some("Needs permission"), &message);
        Ok(())
    }

    /// Answer a permission request: from an app, or the `artty` command
    /// run outside artty's panes (not by an agent, nor what it started).
    fn decide(
        &mut self,
        id: u64,
        decision: Decision,
        always: Option<usize>,
        peer: Option<Peer>,
    ) -> Result<Response, String> {
        if self.in_a_pane(peer) {
            return Err("permission requests can't be answered from inside artty's panes (an \
                        agent mustn't approve its own): answer in the artty app, or from a \
                        terminal outside artty"
                .into());
        }
        let release = self.approvals.decide(id, decision, always, Instant::now())?;
        self.release_approval(release);
        Ok(Response::Approvals {
            approvals: self.approvals.info(id, Instant::now()).into_iter().collect(),
        })
    }

    fn release_approval(&mut self, release: crate::approvals::Release) {
        if let Some(waiter) = self.approval_waiters.remove(&release.conn) {
            let response = Response::Decision { decision: release.decision };
            Self::answer(&self.clients, waiter, response);
        }
    }

    /// A control connection closed while waiting: a permission hook ended
    /// by its agent (its prompt dismissed, the turn stopped).
    fn control_closed(&mut self, conn: ClientId) {
        self.approval_waiters.remove(&conn);
        let now = Instant::now();
        if let Some(pane) = self.approvals.hangup(conn, now) {
            let why = "the agent's turn was interrupted at a permission prompt (check the pane)";
            self.asks.interrupted(pane, why, now);
            let reason = "a permission prompt was turned down".to_owned();
            self.threads.add(pane, ThreadItem::Interrupted { reason });
            if let Some(pane) = self.panes.get_mut(&pane) {
                let message = Some("Permission prompt dismissed".to_owned());
                pane.report(AgentState::Done, message, None, None);
            }
        }
    }

    /// `from`: the pane asking, if it's one of ours (an agent asking
    /// another).
    fn add_ask(
        &mut self,
        tab: PaneId,
        text: String,
        raw: bool,
        from: Option<PaneId>,
    ) -> Result<u64, String> {
        if from == Some(tab) {
            return Err(format!(
                "pane {tab} is your own: an agent can't ask itself (the ask would wait for the \
                 turn you're in to end). `artty agents` lists the others"
            ));
        }
        let from = from.and_then(|id| self.panes.get(&id)).zip(from).map(|(pane, id)| {
            let agent = match &pane.status {
                Status::Agent { name, .. } => Some(name.clone()),
                _ => pane.agent_name(),
            };
            artty_core::control::AskFrom { pane: id, title: pane.title(), agent }
        });
        let pane = self.panes.get(&tab).ok_or(format!("no pane {tab}"))?;
        let text = text.trim_end_matches(['\r', '\n']).to_owned();
        if text.trim().is_empty() {
            return Err("nothing to ask".into());
        }
        if !raw && crate::asks::commandlike(&text) {
            return Err(
                "the agent would take this as a command (/, ! or #); pass --raw to send it anyway"
                    .into(),
            );
        }
        // An agent, or a pane just opened (its program not yet seen: maybe
        // one starting). Nothing's typed until it's an agent.
        let starting = pane.process.foreground.is_none();
        // Asleep: woken for it (its agent starts again; the ask waits).
        let asleep = pane.asleep.is_some();
        if !matches!(pane.status, Status::Agent { .. }) && !starting && !asleep {
            return Err(format!("no agent is running in pane {tab}"));
        }
        if asleep {
            self.wake_pane(tab)?;
        }
        let now = Instant::now();
        let id = self.asks.add_from(tab, text, from, now);
        self.keep(now);
        Ok(id)
    }

    /// Type asks into panes ready for them; tell whoever waits for asks now
    /// over, or waited long enough.
    fn pump_asks(&mut self, now: Instant) {
        let panes = &self.panes;
        // Asked just before typing: the status may be a second old, from
        // before the agent exited.
        let view = |id: PaneId| {
            let pane = panes.get(&id)?;
            let state = match &pane.status {
                Status::Agent { state, .. } => Some(*state),
                _ => None,
            };
            let now = pane.session.process();
            // (A program run in the server has no process to be seen: it
            // runs till its pane's terminal ends.)
            let still = pane.session.runs_here()
                || pane.process.foreground_group.is_some()
                    && now.foreground_group == pane.process.foreground_group;
            Some(crate::asks::PaneView {
                agent: state.is_some() && still,
                shell: now.foreground.as_deref().is_some_and(artty_core::pane::is_shell),
                hooks: pane.hooks_reported(),
                state,
                bracketed: pane.session.mode().contains(TermMode::BRACKETED_PASTE),
            })
        };
        let writes = self.asks.pump(now, view);
        // On disk before anything's typed: after a crash, an ask being typed
        // in fails rather than going in again.
        if !writes.is_empty() {
            self.keep(now);
        }
        for write in writes {
            if let Some(pane) = self.panes.get(&write.pane) {
                pane.session.write(write.bytes);
            }
        }
        let asks = &self.asks;
        let over = |w: &mut AskWaiter| w.over(asks) || w.deadline.is_some_and(|d| d <= now);
        let done: Vec<AskWaiter> = self.ask_waiters.extract_if(.., over).collect();
        for waiter in done {
            self.answer_asks(waiter);
        }
    }

    /// Tell someone waiting for asks how they are.
    fn answer_asks(&self, waiter: AskWaiter) {
        let response = match waiter.many {
            true => Response::Asks {
                asks: waiter.asks.iter().filter_map(|&id| self.asks.info(id)).collect(),
            },
            false => match self.asks.info(waiter.asks[0]) {
                Some(ask) => Response::Ask { ask },
                None => Response::error(format!("ask {} is gone", waiter.asks[0])),
            },
        };
        Self::answer(&self.clients, waiter.waiter, response);
    }

    /// Tell someone waiting for thread entries what came (perhaps nothing,
    /// at its deadline).
    fn answer_events(&self, waiter: EventWaiter) {
        let found = self.threads.since(waiter.after, waiter.tab);
        let posts = match waiter.posts {
            true => self.posts.since(waiter.after),
            false => Vec::new(),
        };
        let mut last = found.last().map_or(waiter.after.max(self.threads.newest()), |(_, e)| e.seq);
        if let Some(post) = posts.last() {
            last = last.max(post.seq);
        }
        let events = found
            .into_iter()
            .map(|(pane, entry)| artty_core::control::ThreadEvent { pane, entry })
            .collect();
        Self::answer(&self.clients, waiter.waiter, Response::Events { events, last, posts });
    }

    /// There's something after where `waiter` is up to.
    fn events_after(&self, waiter: &EventWaiter) -> bool {
        (self.threads.newest() > waiter.after
            && !self.threads.since(waiter.after, waiter.tab).is_empty())
            || (waiter.posts && self.posts.newest() > waiter.after)
    }

    /// Answer those waiting for thread entries, once there are some (or
    /// they've waited long enough).
    fn follow_events(&mut self, now: Instant) {
        if self.event_waiters.is_empty() {
            return;
        }
        let ready: Vec<EventWaiter> = std::mem::take(&mut self.event_waiters);
        let (ready, waiting): (Vec<EventWaiter>, Vec<EventWaiter>) = ready
            .into_iter()
            .partition(|w| w.deadline.is_some_and(|d| d <= now) || self.events_after(w));
        self.event_waiters = waiting;
        for waiter in ready {
            self.answer_events(waiter);
        }
    }

    fn resolve(&self, pane: Option<PaneId>) -> Result<PaneId, String> {
        match pane {
            Some(id) if self.panes.contains_key(&id) => Ok(id),
            Some(id) => Err(format!("no pane {id}")),
            None => self.focused_pane().ok_or_else(|| "no panes".to_owned()),
        }
    }

    fn start_run(&mut self, pane: Option<PaneId>, command: &str) -> Result<PaneId, String> {
        let id = self.resolve(pane)?;
        if let Some(asleep) = self.asleep_error(id) {
            return Err(asleep);
        }
        let session = &self.panes[&id].session;
        if !session.shell_integration() {
            return Err("this pane's shell doesn't report commands (no shell integration)".into());
        }
        if session.shell_phase() != ShellPhase::Prompt || self.runs.iter().any(|run| run.pane == id)
        {
            return Err("the pane is busy".into());
        }
        session.write(format!("{command}\r").into_bytes());
        Ok(id)
    }

    /// Every pane, window by window, workspace by workspace. Workspaces are
    /// numbered in that order.
    fn pane_infos(&self) -> Vec<TabInfo> {
        let front = self.frontmost();
        let mut infos = Vec::new();
        for (workspace_id, place) in self.workspace_order() {
            let Some(workspace) = self.workspaces.get(&workspace_id) else { continue };
            // Shown: the window's active workspace in the frontmost window.
            let shown = place.is_some_and(|(window, _)| {
                Some(window) == front
                    && self.windows[&window].active_workspace() == Some(workspace_id)
            });
            for (index, tab) in workspace.tabs.iter().enumerate() {
                for id in tab.root.panes() {
                    let focused = tab.focused == id;
                    let active = shown && index == workspace.active && focused;
                    if let Some(pane) = self.panes.get(&id) {
                        let mut info = pane.info(
                            place.map_or(0, |(_, number)| number),
                            index + 1,
                            active,
                            focused,
                        );
                        info.workspace = workspace_id as usize;
                        info.workspace_name = workspace.name.clone();
                        infos.push(info);
                    }
                }
            }
        }
        infos
    }

    /// `client`'s user is at `window`: it's the one whose sizes its panes
    /// take now.
    fn drive(&mut self, client: ClientId, window: WindowId) {
        if let Some(state) = self.clients.get_mut(&client) {
            state.last_used = Some(Instant::now());
        }
        let Some(state) = self.windows.get_mut(&window) else { return };
        if state.driver() == Some(client) || !state.clients.contains(&client) {
            return;
        }
        state.clients.retain(|&c| c != client);
        state.clients.push(client);
        self.apply_sizes(window);
    }

    fn drive_pane(&mut self, client: ClientId, pane: PaneId) {
        if let Some(window) = self.window_of(pane) {
            self.drive(client, window);
        }
    }

    /// `window`'s panes in the sizes of the app using it.
    fn apply_sizes(&mut self, window: WindowId) {
        let Some(state) = self.windows.get(&window) else { return };
        let Some(driver) = state.driver() else { return };
        let panes: Vec<PaneId> = state
            .workspaces
            .iter()
            .filter_map(|id| self.workspaces.get(id))
            .flat_map(|ws| ws.tabs.iter().flat_map(|tab| tab.root.panes()))
            .collect();
        for id in panes {
            if let Some(&size) = self.sizes.get(&(driver, id))
                && let Some(pane) = self.panes.get_mut(&id)
                && pane.session.size() != size
            {
                pane.session.resize(size);
                self.mark_dirty(id);
            }
        }
    }

    fn window_summary(&self, window: WindowId, state: &Window) -> WindowSummary {
        let tabs: Vec<&Tab> = state
            .workspaces
            .iter()
            .filter_map(|id| self.workspaces.get(id))
            .flat_map(|ws| ws.tabs.iter())
            .collect();
        WindowSummary {
            window,
            tabs: tabs.len(),
            bounds: state.bounds,
            apps: state.clients.len(),
            titles: tabs
                .iter()
                .map(|tab| {
                    tab.title.clone().unwrap_or_else(|| {
                        self.panes.get(&tab.focused).map(|p| p.title()).unwrap_or_default()
                    })
                })
                .collect(),
        }
    }

    fn app_client(&self) -> Option<ClientId> {
        self.frontmost()
            .and_then(|w| self.windows.get(&w)?.driver())
            .or_else(|| self.clients.keys().next().copied())
    }

    /// Part of a file an app sends: on the end of the file it started.
    /// Part of a file an app sends: on the end of the file it started. It
    /// arrives as a hidden `.part` file, and takes its place once whole
    /// (see [`UploadTo`]).
    #[allow(clippy::too_many_arguments)]
    fn upload(
        &mut self,
        client: ClientId,
        upload: u64,
        name: &str,
        data: &[u8],
        last: bool,
        to: UploadTo,
    ) -> Result<Option<Uploaded>, UploadError> {
        use std::io::Write;
        let failed = |err: std::io::Error| UploadError::Failed(err.to_string());
        let key = (client, upload);
        if let std::collections::hash_map::Entry::Vacant(vacant) = self.uploads.entry(key) {
            // In place of a file: its name, whatever the file sent was called.
            let name = match &to {
                UploadTo::File { path, .. } => path.as_path(),
                _ => Path::new(name),
            };
            let name = name
                .file_name()
                .ok_or_else(|| UploadError::Failed("no file name".into()))?
                .to_owned();
            let (dir, place) = match to {
                UploadTo::Cache => {
                    let cache = uploads_dir()
                        .ok_or_else(|| UploadError::Failed("no home directory".into()))?;
                    prune_uploads(&cache);
                    let stamp = SystemTime::now()
                        .duration_since(SystemTime::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs());
                    let dir = cache.join(format!("{stamp}-{client}-{upload}"));
                    std::fs::create_dir_all(&dir).map_err(failed)?;
                    (dir, Place::Beside)
                },
                UploadTo::Folder { dir, existing } => {
                    if !dir.is_dir() {
                        return Err(UploadError::Failed(format!(
                            "{} isn't a folder",
                            dir.display()
                        )));
                    }
                    let taken = dir.join(&name).exists();
                    let place = match existing {
                        Existing::Refuse if taken => return Err(UploadError::Exists),
                        Existing::Rename => Place::Beside,
                        Existing::Refuse | Existing::Replace => Place::Instead(None),
                    };
                    (dir, place)
                },
                UploadTo::File { path, modified } => {
                    if modified.is_some() && modified != modified_time(&path) {
                        return Err(UploadError::Changed);
                    }
                    let dir = path
                        .parent()
                        .ok_or_else(|| UploadError::Failed("no folder".into()))?
                        .to_owned();
                    (dir, Place::Instead(modified))
                },
            };
            let part = dir.join(format!(".{}.{client}-{upload}.part", name.to_string_lossy()));
            let file = std::fs::File::create(&part).map_err(failed)?;
            vacant.insert(Upload { part, dir, name, file, place });
        }
        let receiving = self.uploads.get_mut(&key).expect("just made");
        if let Err(err) = receiving.file.write_all(data) {
            let receiving = self.uploads.remove(&key).expect("there");
            let _ = std::fs::remove_file(receiving.part);
            return Err(failed(err));
        }
        if !last {
            return Ok(None);
        }
        let receiving = self.uploads.remove(&key).expect("there");
        let path = match receiving.place {
            Place::Beside => free_name(&receiving.dir, &receiving.name),
            Place::Instead(expected) => {
                let path = receiving.dir.join(&receiving.name);
                // Changed meanwhile, after all?
                if expected.is_some() && expected != modified_time(&path) {
                    let _ = std::fs::remove_file(&receiving.part);
                    return Err(UploadError::Changed);
                }
                // As the file it replaces was (a script stays runnable).
                if let Ok(metadata) = std::fs::metadata(&path) {
                    let _ = std::fs::set_permissions(&receiving.part, metadata.permissions());
                }
                path
            },
        };
        drop(receiving.file);
        std::fs::rename(&receiving.part, &path).map_err(|err| {
            let _ = std::fs::remove_file(&receiving.part);
            failed(err)
        })?;
        let modified = modified_time(&path).unwrap_or_default();
        Ok(Some(Uploaded { path, modified }))
    }

    /// Lines with `text` in every pane's output, newest first in each, a few
    /// per pane and so many in all.
    fn search_output(&self, text: &str) -> Vec<OutputHit> {
        const PER_PANE: usize = 20;
        const ALL: usize = 300;
        if text.trim().is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for (&pane, state) in &self.panes {
            let left = ALL.saturating_sub(hits.len()).min(PER_PANE);
            for (line, column, length, text) in state.session.find_lines(text, left) {
                hits.push(OutputHit { pane, line, column, length, text });
            }
        }
        hits
    }

    /// What's in `path` (else the pane's current directory): folders
    /// first, then by name.
    fn list_dir(
        &self,
        pane: PaneId,
        path: Option<PathBuf>,
        known: Option<u64>,
    ) -> Result<Listing, String> {
        let path = match path {
            Some(path) => path,
            None => self
                .panes
                .get(&pane)
                .and_then(|p| p.session.cwd())
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .ok_or("no directory")?,
        };
        let path = path.canonicalize().map_err(|err| format!("{}: {err}", path.display()))?;
        let mut entries: Vec<DirEntry> = std::fs::read_dir(&path)
            .map_err(|err| format!("{}: {err}", path.display()))?
            .flatten()
            .take(MAX_LISTED)
            .filter_map(|entry| {
                let link = entry.file_type().ok()?.is_symlink();
                // A link: what it leads to (a folder to go into, say).
                let metadata =
                    std::fs::metadata(entry.path()).or_else(|_| entry.metadata()).ok()?;
                Some(DirEntry {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    dir: metadata.is_dir(),
                    link,
                    size: metadata.len(),
                    modified: metadata
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs()),
                })
            })
            .collect();
        entries.sort_by(|a, b| {
            b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        // Unchanged since the app's last look: no need to send it again.
        let fingerprint = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            path.hash(&mut hasher);
            for entry in &entries {
                (&entry.name, entry.dir, entry.link, entry.size, entry.modified).hash(&mut hasher);
            }
            hasher.finish()
        };
        let entries = (known != Some(fingerprint)).then_some(entries);
        Ok(Listing { path, fingerprint, entries, watched: false })
    }

    fn respond(&mut self, request: Request) -> Result<Response, String> {
        Ok(match request {
            Request::List => Response::Tabs { tabs: self.pane_infos() },
            Request::Read { tab, source } => {
                let session = &self.panes[&self.resolve(tab)?].session;
                let text = match source {
                    ReadSource::Screen => session.screen_text(),
                    ReadSource::Scrollback { lines } => session.scrollback_text(lines),
                    ReadSource::LastCommand => {
                        if !session.shell_integration() {
                            return Err(
                                "this pane's shell doesn't report commands (no shell integration)"
                                    .into(),
                            );
                        }
                        let last = session.last_command().ok_or("no command has finished yet")?;
                        return Ok(Response::Command {
                            command: last.command.clone(),
                            output: last.output.clone(),
                            exit: last.exit,
                            truncated: last.truncated,
                        });
                    },
                };
                Response::Text { text }
            },
            Request::Send { tab, text, enter, keys } => {
                let id = self.resolve(tab)?;
                if let Some(asleep) = self.asleep_error(id) {
                    return Err(asleep);
                }
                let session = &self.panes[&id].session;
                let mode = session.mode();
                if !keys.is_empty() {
                    let mut bytes = Vec::new();
                    for name in &keys {
                        bytes.extend(artty_core::keys::named(name, mode).ok_or_else(|| {
                            format!("no key {name:?} (as enter, esc, ctrl-c, up, f5)")
                        })?);
                    }
                    self.asks.typed(id, Instant::now());
                    session.write(bytes);
                    return Ok(Response::Ok);
                }
                self.asks.typed(id, Instant::now());
                // (A line piped in ends in a newline: it's sent once.)
                let text = text.strip_suffix('\n').unwrap_or(&text);
                let text = text.strip_suffix('\r').unwrap_or(text);
                let bracketed = mode.contains(artty_core::vt::term::TermMode::BRACKETED_PASTE);
                if text.contains(['\n', '\r']) && bracketed {
                    // Lines into a shell or an agent: pasted whole, so they
                    // don't run (or go in) one by one; the Enter a moment
                    // after, as for an ask.
                    session.write(artty_core::keys::paste(text, true));
                    if enter {
                        session.write_after(b"\r", Duration::from_millis(150));
                    }
                } else {
                    // One line typed, as by hand (a pasted `dd` in vim would
                    // be text, not a command).
                    let mut bytes = artty_core::keys::paste(text, false);
                    if enter {
                        bytes.push(b'\r');
                    }
                    session.write(bytes);
                }
                Response::Ok
            },
            Request::New {
                cwd, command, title, focus, split, target, workspace, worktree, ..
            } => {
                // In a worktree: the tab makes it, then runs the command there.
                let (command, cwd, title, worktree) = match worktree {
                    None => (command, cwd, title, None),
                    Some(name) => {
                        crate::worktrees::check_name(&name)?;
                        if command.is_empty() {
                            return Err("--worktree: what to run in it (--agent NAME)".into());
                        }
                        let folder = cwd.ok_or("--worktree: a folder in the repository (--cwd)")?;
                        let repo = crate::worktrees::repo_of(&folder)?;
                        let dir = crate::worktrees::dir_for(&repo, &name);
                        let tree = crate::worktrees::Worktree { repo: repo.clone(), dir };
                        let command = crate::worktrees::command(&tree, &name, command);
                        (command, Some(repo), title.or(Some(name)), Some(tree))
                    },
                };
                let command = (!command.is_empty()).then_some(command);
                let spec = PaneSpec { command, cwd, title };
                let named =
                    workspace.map(|name| name.trim().to_owned()).filter(|name| !name.is_empty());
                let id = match split {
                    Some(direction) => {
                        let target = self.resolve(target)?;
                        let axis = match direction {
                            SplitDirection::Right => Axis::Horizontal,
                            SplitDirection::Down => Axis::Vertical,
                        };
                        self.split(target, axis, spec, focus)?
                    },
                    None => match (self.frontmost(), named) {
                        (Some(window), Some(name)) => match self.workspace_named(&name) {
                            Some(workspace) => {
                                if focus && !self.on_screen(workspace) {
                                    self.show_workspace(workspace, window);
                                }
                                let window =
                                    self.window_of_workspace(workspace).map_or(window, |(w, _)| w);
                                self.open_tab(window, Some(workspace), spec, focus)?
                            },
                            None => self.new_workspace(window, Some(name), spec, focus)?.1,
                        },
                        (Some(window), None) => self.open_tab(window, None, spec, focus)?,
                        // No windows: a detached one, shown when the app attaches.
                        (None, name) => {
                            let (workspace, pane) = self.create_workspace(name, spec)?;
                            self.insert_window(vec![workspace], 0, None);
                            pane
                        },
                    },
                };
                if focus {
                    self.focus_pane(id);
                }
                if let Some(tree) = worktree {
                    self.worktrees.insert(id, tree);
                }
                Response::Tab { id }
            },
            Request::Focus { tab } => {
                let id = self.resolve(Some(tab))?;
                // A pane out of sight comes into the frontmost window.
                if let Some((workspace, _)) = self.place_of(id)
                    && !self.on_screen(workspace)
                    && let Some(window) = self.target_window()
                {
                    self.show_workspace(workspace, window);
                }
                self.focus_pane(id);
                if let Some(window) = self.window_of(id)
                    && let Some(client) = self.windows[&window].driver()
                {
                    self.send(client, ServerMessage::App(AppCommand::Activate { window }));
                }
                Response::Ok
            },
            Request::Close { tab } => {
                let id = self.resolve(Some(tab))?;
                self.close_pane(id);
                Response::Ok
            },
            Request::Resumable => Response::Resumable { tabs: self.resumable() },
            Request::SleepIdle { secs } => {
                Response::Slept { panes: self.sleep_idle(Duration::from_secs(secs)) }
            },
            Request::Sleep { tab } => {
                let id = self.resolve(tab)?;
                self.sleep_pane(id)?;
                Response::Ok
            },
            Request::Wake { tab } => {
                let id = self.resolve(tab)?;
                self.wake_pane(id)?;
                Response::Ok
            },
            Request::Rename { tab, title } => {
                let id = self.resolve(tab)?;
                let (workspace, tab) = self.place_of(id).ok_or("the pane closed")?;
                let title = title.trim();
                self.workspaces.get_mut(&workspace).unwrap().tabs[tab].title =
                    (!title.is_empty()).then(|| title.to_owned());
                // A conversation's: the agent told too (if it can be).
                if let Some(handle) = self.conversations.get(&id) {
                    let title = title.to_owned();
                    handle.input(artty_core::conversation::Input::SetTitle { title });
                }
                Response::Ok
            },
            Request::Run { .. }
            | Request::Ask { .. }
            | Request::AskDone { .. }
            | Request::AskBack { .. }
            | Request::AskResult { .. }
            | Request::Approve { .. }
            | Request::AskWait { .. }
            | Request::Events { .. }
            | Request::Post { .. }
            | Request::Listen { .. }
            | Request::Route { .. }
            | Request::SourceSend { .. }
            | Request::Decide { .. }
            | Request::ThreadClear { .. }
            | Request::Sessions { .. }
            | Request::Startable
            | Request::RecentFolders { .. }
            | Request::Conversation { .. } => unreachable!("handled before"),
            Request::Nest { tab, under } => {
                let tab = self.resolve(tab)?;
                self.nest(tab, under)?;
                Response::Ok
            },
            Request::AskForward { id } => {
                let ask = self.forward(id)?;
                self.pump_asks(Instant::now());
                Response::Ask { ask: self.asks.info(ask).ok_or("the ask is gone")? }
            },
            Request::Sources => {
                let now = Instant::now();
                let waiting = |s: &str| self.listen_waiters.iter().any(|w| w.source == s);
                let listening = self.listeners.listening(now, waiting);
                let by = |name: &str| listening.iter().find(|(n, _)| n == name).map(|(_, by)| by);
                let mut sources: Vec<SourceInfo> = self
                    .posts
                    .sources()
                    .into_iter()
                    .map(|(name, last)| SourceInfo {
                        listening: by(&name).is_some(),
                        via: by(&name).cloned().flatten().map(|f| f.title),
                        name,
                        last_ms: Some(last),
                    })
                    .collect();
                for (name, by) in &listening {
                    if !sources.iter().any(|s| s.name == *name) {
                        sources.push(SourceInfo {
                            name: name.clone(),
                            listening: true,
                            last_ms: None,
                            via: by.as_ref().map(|f| f.title.clone()),
                        });
                    }
                }
                Response::Sources { sources }
            },
            Request::Queue => {
                Response::Queue { items: self.queue_items(), sources: self.posts.cards() }
            },
            Request::Agents => {
                let mut agents: Vec<AgentInfo> = self
                    .panes
                    .iter()
                    .filter_map(|(&id, pane)| {
                        let Status::Agent { name, state } = &pane.status else { return None };
                        let workspace = self
                            .place_of(id)
                            .and_then(|(w, _)| self.workspaces.get(&w))
                            .map(|w| w.name.clone().unwrap_or_else(|| w.title.clone()))
                            .unwrap_or_default();
                        Some(AgentInfo {
                            pane: id,
                            agent: name.clone(),
                            title: pane.title(),
                            workspace,
                            state: *state,
                            message: pane.message.clone(),
                            cwd: pane.session.cwd(),
                            last_ms: self.threads.last_ms(id),
                            pending: self.approvals.pending_count(id),
                            unread: self.replies.unread_in(id),
                            ask: self.asks.running_in(id),
                            session: pane.agent_session().map(str::to_owned),
                            parent: self.under(id),
                            owes: self.asks.owes_done(id),
                            named: self
                                .place_of(id)
                                .and_then(|(w, t)| self.workspaces.get(&w)?.tabs.get(t))
                                .and_then(|tab| tab.title.clone()),
                        })
                    })
                    .collect();
                agents.sort_by_key(|a| a.pane);
                let mut under: Vec<(PaneId, PaneId)> =
                    self.panes.keys().filter_map(|&p| Some((p, self.under(p)?))).collect();
                under.sort_unstable();
                Response::Agents { agents, under }
            },
            Request::When { tab, failed, every, ask, agent, note } => {
                use crate::when::{Handler, When};
                if !self.panes.contains_key(&tab) {
                    return Err(format!("no pane {tab}"));
                }
                let handler = match (ask, agent) {
                    (Some(ask), _) if !self.panes.contains_key(&ask) => {
                        return Err(format!("no pane {ask} to ask"));
                    },
                    (Some(ask), _) => Handler::Ask(ask),
                    (None, Some(agent)) => Handler::New(agent),
                    (None, None) => {
                        return Err("who handles it: an agent to ask (--ask TAB), or a new one \
                                    (--new)"
                            .into());
                    },
                };
                let id = self.next_when;
                self.next_when += 1;
                let note = note.filter(|n| !n.trim().is_empty());
                let when = When { id, pane: tab, failed, every, handler, note };
                let info = when.info();
                self.whens.push(when);
                self.keep(Instant::now());
                Response::Whens { whens: vec![info] }
            },
            Request::Routes => {
                Response::Routes { routes: self.routes.iter().map(|r| r.info()).collect() }
            },
            Request::RouteCancel { id } => {
                let before = self.routes.len();
                self.routes.retain(|r| r.id != id);
                if self.routes.len() == before {
                    return Err(format!("no route {id}"));
                }
                self.keep(Instant::now());
                Response::Ok
            },
            Request::Whens { tab } => Response::Whens {
                whens: self
                    .whens
                    .iter()
                    .filter(|w| tab.is_none_or(|t| w.pane == t))
                    .map(|w| w.info())
                    .collect(),
            },
            Request::WhenCancel { id } => {
                let before = self.whens.len();
                self.whens.retain(|w| w.id != id);
                if self.whens.len() == before {
                    return Err(format!("no when {id}"));
                }
                self.keep(Instant::now());
                Response::Ok
            },
            Request::ThreadSearch { text, tab } => {
                let hits = self
                    .threads
                    .search(&text, tab, 50)
                    .into_iter()
                    .map(|(pane, entry, kind, snippet)| {
                        let shown = self.panes.get(&pane);
                        let agent = shown.and_then(|p| match &p.status {
                            Status::Agent { name, .. } => Some(name.clone()),
                            _ => p.agent_name(),
                        });
                        artty_core::control::ThreadHit {
                            pane,
                            title: shown.map(|p| p.title()).unwrap_or_default(),
                            agent,
                            seq: entry.seq,
                            at_ms: entry.at_ms,
                            kind: kind.to_owned(),
                            snippet,
                        }
                    })
                    .collect();
                Response::ThreadHits { hits }
            },
            Request::Thread { tab, after, limit, posts } => {
                let pane = self.panes.get(&tab).ok_or(format!("no pane {tab}"))?;
                let agent = match &pane.status {
                    Status::Agent { name, .. } => Some(name.clone()),
                    _ => pane.agent_name(),
                };
                // Permission requests as they are now (answered since, say).
                self.sync_permissions(Instant::now());
                let mut posts = match posts {
                    true => self.posts.about(tab, after.unwrap_or(0), limit.unwrap_or(usize::MAX)),
                    false => Vec::new(),
                };
                let mut entries = self.threads.entries(tab, after, limit);
                // The newest `limit` of both together.
                if let Some(most) = limit {
                    let mut seqs: Vec<u64> =
                        entries.iter().map(|e| e.seq).chain(posts.iter().map(|p| p.seq)).collect();
                    seqs.sort_unstable();
                    if seqs.len() > most {
                        let from = seqs[seqs.len() - most];
                        entries.retain(|e| e.seq >= from);
                        posts.retain(|p| p.seq >= from);
                    }
                }
                Response::Thread { pane: tab, agent, entries, posts }
            },
            Request::QueueDismiss { id } => {
                if !self.replies.dismiss(id) && !self.posts.dismiss(id) {
                    return Err(format!("no unread reply or source's card {id}"));
                }
                self.keep(Instant::now());
                Response::Ok
            },
            Request::Approvals { tab } => {
                Response::Approvals { approvals: self.approvals.list(tab, Instant::now()) }
            },
            Request::AskList { tab } => {
                // Those not over, and those whose agent is yet to say done.
                let mut ids = self.asks.pending_ids(tab);
                ids.extend(self.asks.owed_ids(tab));
                ids.sort_unstable();
                Response::Asks {
                    asks: ids.into_iter().filter_map(|id| self.asks.info(id)).collect(),
                }
            },
            Request::AskCancelQueued { tab } => {
                let now = Instant::now();
                let mut cancelled = Vec::new();
                for id in self.asks.pending_ids(tab) {
                    if self.asks.cancel(id, false, now).is_ok() {
                        cancelled.extend(self.asks.info(id));
                    }
                }
                Response::Asks { asks: cancelled }
            },
            Request::AskCancel { id, abandon } => {
                self.asks.cancel(id, abandon, Instant::now())?;
                self.threads.handoff_not_done(id, false);
                Response::Ask { ask: self.asks.info(id).ok_or("no such ask")? }
            },
            Request::Notify { tab, title, body } => {
                let id = self.resolve(tab)?;
                if let Some(pane) = self.panes.get_mut(&id) {
                    pane.alert(Some(body.clone()));
                }
                self.notify_user(id, title.as_deref(), &body);
                Response::Ok
            },
            Request::Status { tab, state, message, agent_session, agent, hook } => {
                let reporter = agent.clone();
                let id = self.resolve(tab)?;
                let pane = self.panes.get_mut(&id).ok_or("the pane closed")?;
                let was_waiting =
                    matches!(pane.status, Status::Agent { state: AgentState::Waiting, .. });
                // The agent's in the foreground now, though the last sample
                // (once a second) may be from before it started: without
                // it, its first report would be taken for an agent gone.
                pane.process = pane.session.process();
                pane.report(state, message.clone(), agent_session, agent);
                Self::title_session(pane);
                if hook.is_some() {
                    Self::retitle_agy(pane);
                }
                // A turn cut short (`artty acp`: the agent said it was
                // cancelled): no answer for its ask.
                if let Some(hook) = hook.as_ref().filter(|h| h.event == "Interrupt") {
                    let now = Instant::now();
                    let how = hook.reply.clone().unwrap_or_else(|| "interrupted".to_owned());
                    self.cut_short(id, &how, now);
                    self.keep(now);
                    return Ok(Response::Ok);
                }
                if let Some(hook) = &hook {
                    let now = Instant::now();
                    self.asks.hook(id, hook, now);
                    self.follow_edits(id, hook, now);
                    // (After the asks: a turn that took one says so.)
                    let ask = (hook.turn() == Some(true))
                        .then(|| self.asks.running_in(id))
                        .flatten()
                        .map(|ask| (ask, self.asks.asker_of(ask)));
                    self.threads.hook(id, hook, message.as_deref(), ask);
                    for release in self.approvals.hook(id, hook, now) {
                        self.release_approval(release);
                    }
                    // A Claude Code turn over: anything rewound since?
                    let claude = self.panes.get(&id).is_some_and(
                        |p| matches!(&p.status, Status::Agent { name, .. } if name == "claude"),
                    );
                    if claude
                        && hook.event == "Stop"
                        && let Some(prompt) = hook.prompt_id.clone()
                    {
                        self.check_rewinds(id, prompt);
                    }
                    match (hook.turn(), hook.event.as_str()) {
                        (Some(true), _) => {
                            // As the thread shows it: a notice by its summary.
                            let prompt = hook.prompt.as_deref().map(crate::asks::unwrap_pastes);
                            let shown =
                                prompt.as_deref().map(|p| match crate::threads::notice(p) {
                                    Some((_, summary)) => summary,
                                    None => p.to_owned(),
                                });
                            self.replies.prompted(id, shown.as_deref());
                        },
                        (Some(false), "Stop" | "AfterAgent") => {
                            let agent = reporter
                                .or_else(|| self.panes.get(&id).and_then(|p| p.agent_name()));
                            self.replies.replied(id, agent, hook.reply.as_deref().unwrap_or(""));
                        },
                        _ => {},
                    }
                    self.keep(now);
                }
                match state {
                    AgentState::Waiting if !was_waiting => {
                        self.notify_user(id, Some("Needs input"), message.as_deref().unwrap_or(""));
                    },
                    AgentState::Done => {
                        self.notify_user(id, Some("Done"), message.as_deref().unwrap_or(""))
                    },
                    _ => {},
                }
                Response::Ok
            },
            Request::Activity => {
                let window = self
                    .frontmost()
                    .filter(|w| self.windows[w].shown())
                    .ok_or("the artty app isn't running")?;
                let client = self.windows[&window].driver().unwrap();
                self.send(client, ServerMessage::App(AppCommand::ShowActivity { window }));
                Response::Ok
            },
            Request::OpenUrl { url } => match self.app_client() {
                Some(client) => {
                    self.send(client, ServerMessage::App(AppCommand::OpenUrl { url }));
                    Response::Ok
                },
                None if cfg!(target_os = "macos") => {
                    std::process::Command::new("open")
                        .arg(&url)
                        .spawn()
                        .map_err(|err| err.to_string())?;
                    Response::Ok
                },
                None => return Err("no artty app is attached to open it".into()),
            },
            Request::Settings => {
                let client = self.app_client().ok_or("the artty app isn't running")?;
                self.send(client, ServerMessage::App(AppCommand::OpenSettings));
                Response::Ok
            },
            Request::Restart => {
                let client = self.app_client().ok_or("the artty app isn't running")?;
                self.send(client, ServerMessage::App(AppCommand::Restart));
                Response::Ok
            },
            Request::ServerStatus => Response::Server {
                info: ServerInfo {
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    pid: std::process::id(),
                    uptime_secs: self.started.elapsed().as_secs(),
                    windows: self.windows.len(),
                    attached_windows: self.windows.values().filter(|w| w.shown()).count(),
                    workspaces: self.workspaces.len(),
                    panes: self.panes.len(),
                    clients: self.clients.len(),
                },
            },
            Request::StopServer => {
                self.stopping = true;
                Response::Ok
            },
            Request::RestartServer => {
                self.stopping = true;
                self.restarting = true;
                Response::Ok
            },
            Request::Processes { tab } => {
                if self.usage.is_empty() {
                    self.sample_usage();
                }
                let panes: Vec<PaneProcesses> = self
                    .usage
                    .iter()
                    .filter(|p| tab.is_none_or(|id| id == p.id))
                    .cloned()
                    .collect();
                if tab.is_some() && panes.is_empty() {
                    return Err("no such pane".into());
                }
                Response::Processes { panes, server: self.server_usage.clone() }
            },
            Request::Workspaces => Response::Workspaces { workspaces: self.workspace_infos() },
            Request::HandOver { executable } => {
                if !executable.is_file() {
                    return Err(format!("{} isn't a file", executable.display()));
                }
                // Checked now, so a build that can't take over is the answer.
                let copy = handover_copy(&executable).map_err(|err| {
                    log::error!("hand-over called off: {err}");
                    format!("can't hand over to {}: {err}", executable.display())
                })?;
                // After this answer goes out.
                self.handover_to = Some(copy);
                Response::Ok
            },
            Request::Signal { pid, signal } => {
                // Only what runs in a pane: never the server, the app, or
                // anything else of yours.
                let samples = processes();
                let ours = self
                    .panes
                    .values()
                    .filter_map(|pane| pane.session.shell_pid())
                    .any(|shell| process_tree(&samples, shell).iter().any(|p| p.pid == pid));
                if !ours {
                    return Err(format!("process {pid} isn't running in an artty pane"));
                }
                // SAFETY: plain syscall.
                if unsafe { libc::kill(pid, signal.unwrap_or(libc::SIGTERM)) } != 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                Response::Ok
            },
            Request::NewWorkspace { name, cwd, command } => {
                let command = (!command.is_empty()).then_some(command);
                let spec = PaneSpec { command, cwd, title: None };
                let id = match self.target_window() {
                    Some(window) => self.new_workspace(window, name, spec, true)?.0,
                    None => {
                        let (workspace, _) = self.create_workspace(name, spec)?;
                        self.insert_window(vec![workspace], 0, None);
                        workspace
                    },
                };
                Response::Workspace { id }
            },
            Request::RenameWorkspace { workspace, name } => {
                let id = self.resolve_workspace(&workspace)?;
                let name = name.trim();
                self.workspaces.get_mut(&id).unwrap().name =
                    (!name.is_empty()).then(|| name.to_owned());
                Response::Ok
            },
            Request::CloseWorkspace { workspace } => {
                let id = self.resolve_workspace(&workspace)?;
                self.close_workspace(id);
                Response::Ok
            },
            Request::OpenWorkspace { workspace } => {
                let id = self.resolve_workspace(&workspace)?;
                match self.target_window() {
                    Some(window) => self.show_workspace(id, window),
                    // No windows: one of its own, shown when the app attaches.
                    None => {
                        self.insert_window(vec![id], 0, None);
                    },
                }
                Response::Ok
            },
            Request::ConfigureWorkspace { workspace, root, clear_root, color, env, unset_env } => {
                let id = self.resolve_workspace(&workspace)?;
                let root = match root {
                    Some(root) if !root.is_dir() => {
                        return Err(format!("{} isn't a directory", root.display()));
                    },
                    root => root,
                };
                let color = color.map(|c| workspace_color(&c)).transpose()?;
                let state = self.workspaces.get_mut(&id).unwrap();
                if clear_root {
                    state.defaults.root = None;
                }
                if let Some(root) = root {
                    state.defaults.root = Some(root);
                }
                if let Some(color) = color {
                    state.color = color;
                }
                for key in unset_env {
                    state.defaults.env.remove(&key);
                }
                state.defaults.env.extend(env);
                self.refresh_title(id);
                Response::Ok
            },
            Request::HideWorkspace { workspace } => {
                let id = self.resolve_workspace(&workspace)?;
                let before = self.focused_pane();
                self.unlink_workspace(id);
                self.report_focus_change(before);
                Response::Ok
            },
            Request::Kill { tab, signal, pane } => {
                let id = self.resolve(Some(tab))?;
                if pane {
                    self.close_pane(id);
                } else {
                    let group =
                        self.panes[&id].process.foreground_group.ok_or("no foreground process")?;
                    // A pane opened with a program has no shell to protect.
                    if self.panes[&id].process.at_shell && self.panes[&id].command.is_none() {
                        return Err(
                            "only the shell is running; use --pane to close the pane".into()
                        );
                    }
                    // SAFETY: plain syscall.
                    if unsafe { libc::killpg(group, signal.unwrap_or(libc::SIGTERM)) } != 0 {
                        return Err(std::io::Error::last_os_error().to_string());
                    }
                }
                Response::Ok
            },
        })
    }

    /// Sample every pane's processes, with CPU and memory use, and add to
    /// their history (once a second, whether or not anyone looks).
    fn sample_usage(&mut self) {
        let samples = processes();
        let now = Instant::now();
        let unix_now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0., |d| d.as_secs_f64());
        let cpu =
            |previous: &HashMap<i32, (u64, Instant)>, sample: &artty_core::ProcessSample| -> f32 {
                match previous.get(&sample.pid) {
                    // Since the last look, if recent; else the lifetime average.
                    Some(&(used, at))
                        if now.duration_since(at) <= Duration::from_secs(10)
                            && sample.cpu_ns >= used =>
                    {
                        let wall = now.duration_since(at).as_nanos().max(1) as f64;
                        ((sample.cpu_ns - used) as f64 / wall * 100.) as f32
                    },
                    _ => {
                        let alive = (unix_now - sample.started).max(0.05) * 1e9;
                        (sample.cpu_ns as f64 / alive * 100.) as f32
                    },
                }
            };
        let mut usage = Vec::new();
        let infos = self.pane_infos();
        let trees: HashMap<PaneId, Vec<&artty_core::ProcessSample>> = infos
            .iter()
            .filter_map(|info| {
                let shell = self.panes.get(&info.id)?.session.shell_pid()?;
                Some((info.id, process_tree(&samples, shell)))
            })
            .collect();
        let pids: Vec<i32> = trees.values().flatten().map(|p| p.pid).collect();
        let mut ports = artty_core::listening_ports(&pids);
        // (Not an agent's own: Claude Code listens for itself, for its IDE
        // and helpers. What it starts, a dev server, is offered.)
        let agents = self.agents.clone();
        self.ports = trees
            .iter()
            .map(|(&pane, tree)| {
                let mut theirs: Vec<u16> = tree
                    .iter()
                    .filter(|p| !agents.contains(&p.name))
                    .filter_map(|p| ports.get(&p.pid))
                    .flatten()
                    .copied()
                    .collect();
                theirs.sort_unstable();
                theirs.dedup();
                (pane, theirs)
            })
            .filter(|(_, theirs)| !theirs.is_empty())
            .collect();
        for info in infos {
            let (Some(pane), Some(tree)) = (self.panes.get(&info.id), trees.get(&info.id)) else {
                continue;
            };
            let foreground = pane.process.foreground_group;
            let rows: Vec<ProcessRow> = tree
                .iter()
                .map(|p| ProcessRow {
                    pid: p.pid,
                    ppid: p.ppid,
                    name: p.name.clone(),
                    cpu_percent: cpu(&self.cpu_samples, p),
                    memory_bytes: p.memory,
                    foreground: Some(p.pgid) == foreground,
                    elapsed_secs: (unix_now - p.started).max(0.) as u64,
                    ports: ports.remove(&p.pid).unwrap_or_default(),
                })
                .collect();
            let cpu_percent = rows.iter().map(|r| r.cpu_percent).fold(0., |a, b| a + b);
            let memory_bytes = rows.iter().map(|r| r.memory_bytes).sum();
            let attached = self.window_of(info.id).is_some_and(|w| self.windows[&w].shown());
            let history = self.history.entry(info.id).or_default();
            if history.len() == HISTORY {
                history.pop_front();
            }
            history.push_back((cpu_percent, memory_bytes));
            usage.push(PaneProcesses {
                id: info.id,
                window: info.window,
                workspace: info.workspace,
                workspace_name: info.workspace_name,
                tab: info.tab,
                title: info.title,
                status: info.status,
                attached,
                cwd: info.cwd,
                cpu_percent,
                memory_bytes,
                processes: rows,
                history: history.iter().copied().collect(),
            });
        }
        self.history.retain(|id, _| self.panes.contains_key(id));
        for workspace in self.workspaces.values_mut() {
            let panes: HashSet<PaneId> =
                workspace.tabs.iter().flat_map(|t| t.root.panes()).collect();
            let mine = usage.iter().filter(|p| panes.contains(&p.id));
            // Rounded, so layouts don't change for noise.
            let (cpu, memory) =
                mine.fold((0f32, 0u64), |(c, m), p| (c + p.cpu_percent, m + p.memory_bytes));
            workspace.usage = ((cpu * 10.).round() / 10., memory >> 20 << 20);
        }
        let pid = std::process::id();
        self.server_usage = samples.iter().find(|s| s.pid == pid as i32).map(|s| ServerUsage {
            pid,
            cpu_percent: cpu(&self.cpu_samples, s),
            memory_bytes: s.memory,
        });
        self.cpu_samples = samples.iter().map(|s| (s.pid, (s.cpu_ns, now))).collect();
        self.usage = usage;
    }

    // Per-batch work.

    /// When the main loop must wake up next.
    pub(crate) fn next_deadline(&self) -> Instant {
        let mut deadline = (self.last_poll + POLL_INTERVAL).min(self.last_save + SAVE_INTERVAL);
        let now = Instant::now();
        let asks = self.asks.next_due(now).into_iter();
        let waiters = self.ask_waiters.iter().filter_map(|w| w.deadline);
        let waiters = waiters.chain(self.event_waiters.iter().filter_map(|w| w.deadline));
        let waiters = waiters.chain(self.listen_waiters.iter().filter_map(|w| w.deadline));
        if let Some(due) = asks.chain(waiters).min() {
            deadline = deadline.min(due);
        }
        // (One that's behind wakes the loop when its acknowledgment comes.)
        for client in self.clients.values() {
            for pane in client.dirty.iter().filter(|&&pane| client.may_send(pane, now)) {
                if let Some((_, sent)) = client.sent.get(pane) {
                    deadline = deadline.min(*sent + FRAME_INTERVAL);
                }
            }
        }
        deadline
    }

    pub(crate) fn after_batch(&mut self) {
        let now = Instant::now();
        if now.duration_since(self.last_poll) >= POLL_INTERVAL {
            self.last_poll = now;
            self.poll();
        }
        if self.asks.pending() || !self.ask_waiters.is_empty() {
            self.pump_asks(now);
        }
        self.follow_handoffs(now);
        self.follow_rewinds();
        self.follow_events(now);
        self.follow_listens(now);
        // (A batch over: the posts that came meanwhile, on.)
        if self.routes.iter().any(|r| !r.pending.is_empty() || r.ask.is_some()) {
            self.pump_routes();
        }
        self.clear_seen();
        self.push_updates(now);
        if now.duration_since(self.last_save) >= SAVE_INTERVAL {
            self.last_save = now;
            self.keep(now);
            self.save();
        }
        if !self.panes.is_empty() || !self.clients.is_empty() {
            self.idle_since = now;
        }
    }

    /// Once a second: processes, statuses, `artty run` timeouts, config.
    /// A Claude Code or Antigravity CLI conversation (resumed, or carried
    /// over from an earlier build): its title, till its agent titles the
    /// terminal (Claude Code does once given a message; Antigravity CLI
    /// only with `/title on`). Looked up once a conversation.
    fn title_session(pane: &mut Pane) {
        let lookup = match &pane.status {
            Status::Agent { name, .. } if name == "claude" => crate::sessions::claude_title,
            Status::Agent { name, .. } if name == "agy" => crate::sessions::agy_title,
            _ => return,
        };
        if let Some(session) = pane.untitled_session().map(str::to_owned) {
            pane.set_session_title(&session, lookup(&session));
        }
    }

    /// An Antigravity CLI conversation's title, looked up again as its hooks
    /// report: it's made up after the conversation starts, and renamed.
    fn retitle_agy(pane: &mut Pane) {
        if !matches!(&pane.status, Status::Agent { name, .. } if name == "agy") {
            return;
        }
        if let Some(session) = pane.agent_session().map(str::to_owned)
            && let Some(title) = crate::sessions::agy_title(&session)
        {
            pane.set_session_title(&session, Some(title));
        }
    }

    /// Claude Code turns cut short with no hook to say so (Esc fires no
    /// `Stop`): at work by its hooks, for a while, and now idle — as it
    /// says (OSC 7501: `idle`, not `done`), else as its title shows (`✳`,
    /// no spinner) — for a while, not asking permission meanwhile.
    fn turns_cut_short(&mut self, now: Instant) {
        const SETTLED: Duration = Duration::from_secs(3);
        // (What it says settles at once; a title is watched a while.)
        const SAID: Duration = Duration::from_secs(1);
        let at_rest = |pane: &Pane| match pane.program() {
            // (Idle since this turn began: an idle from before it says
            // nothing of it.)
            Some(_) => pane.said_after_hooks(ProgramState::Idle).is_some_and(|d| d >= SAID),
            None => {
                pane.title.as_deref().is_some_and(|t| t.starts_with('✳'))
                    && pane.title_since().is_none_or(|at| now.duration_since(at) >= SETTLED)
            },
        };
        let cut: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(_, pane)| {
                matches!(
                    &pane.status,
                    Status::Agent { name, state: AgentState::Working } if name == "claude"
                )
            })
            .filter(|(_, pane)| at_rest(pane))
            // (Not known since when: one from before this build took over.)
            .filter(|&(&id, _)| {
                self.asks.turn_open_since(id).is_none_or(|at| now.duration_since(at) >= SETTLED)
            })
            .filter(|&(&id, _)| !self.approvals.pending_in(id))
            .map(|(&id, _)| id)
            .collect();
        for pane in cut {
            self.cut_short(pane, "interrupted in its terminal", now);
            if let Some(pane) = self.panes.get_mut(&pane) {
                pane.report(AgentState::Idle, None, None, None);
            }
        }
    }

    /// `pane`'s agent's turn ended without an answer (interrupted: `how`):
    /// its ask fails, the queued ones go on, the thread says so.
    fn cut_short(&mut self, pane: PaneId, how: &str, now: Instant) {
        self.asks.turn_cut_short(pane, &format!("the agent's turn was {how} (no answer)"), now);
        let files = self.edits.take_turn(pane);
        if !files.is_empty() {
            self.threads.add(pane, ThreadItem::Edited { files });
        }
        self.threads.add(pane, ThreadItem::Interrupted { reason: how.to_owned() });
        if let Some(prompt) = self.threads.last_prompt_id(pane) {
            self.check_rewinds(pane, prompt);
        }
        for release in self.approvals.hook(
            pane,
            &artty_core::control::HookEvent { event: "Stop".into(), ..Default::default() },
            now,
        ) {
            self.release_approval(release);
        }
    }

    /// A Claude Code turn ended (`prompt`: its prompt's id): read its
    /// transcript (off this loop) for what was rewound since, to mark it.
    fn check_rewinds(&mut self, pane: PaneId, prompt: String) {
        let Some(session) = self.panes.get(&pane).and_then(|p| p.agent_session()) else { return };
        let session = session.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let wanted = prompt.clone();
        let started = std::thread::Builder::new().name("artty-rewinds".into()).spawn(move || {
            let _ = tx.send(crate::sessions::claude_prompts_kept(&session, &wanted));
        });
        if started.is_ok() {
            self.rewinds.push((pane, prompt, rx));
        }
    }

    /// What reading transcripts for rewinds found: marked in the threads.
    fn follow_rewinds(&mut self) {
        let mut done = Vec::new();
        self.rewinds.retain(|(pane, prompt, rx)| match rx.try_recv() {
            Ok(kept) => {
                done.extend(kept.map(|kept| (*pane, prompt.clone(), kept)));
                false
            },
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        for (pane, prompt, kept) in done {
            self.threads.mark_rewound(pane, &kept, &prompt);
        }
    }

    fn poll(&mut self) {
        // Conversations whose agent hasn't reported since (one running when
        // this build took over): their titles too.
        for pane in self.panes.values_mut() {
            Self::title_session(pane);
        }
        self.turns_cut_short(Instant::now());
        // Files drawers following a pane's directory: it moved.
        let panes = &self.panes;
        let moved = self.watches.moved(|pane| panes.get(&pane)?.session.cwd());
        for (client, pane) in moved {
            self.send(client, ServerMessage::DirChanged { pane });
        }
        // An app that went quiet (a Mac asleep, a network gone) can take a
        // long while to be noticed as disconnected: let its windows go, for
        // another app to show. (It reconnects when it's back.)
        let silent: Vec<ClientId> = self
            .clients
            .iter()
            .filter(|(_, c)| c.pings && c.last_heard.elapsed() >= CLIENT_SILENCE)
            .map(|(&id, _)| id)
            .collect();
        for id in silent {
            log::info!("app {id} silent for {}s: disconnecting it", CLIENT_SILENCE.as_secs());
            self.handle(Input::Disconnected(id));
        }
        if self.last_touch.is_none_or(|t| t.elapsed() >= TOUCH_INTERVAL) {
            self.last_touch = Some(Instant::now());
            touch(&self.socket);
            if let Some(dir) = self.socket.parent().filter(|_| !cfg!(target_os = "macos")) {
                touch(dir);
            }
        }
        for pane in self.panes.values_mut() {
            pane.process = pane.session.process();
            pane.refresh();
            pane.flush_pending_input();
            pane.check_resume_owners();
            // Put to sleep, and its programs didn't take the hangup.
            if let Some(asleep) = &pane.asleep
                && !asleep.exited
                && asleep.since.elapsed() >= SLEEP_GRACE
            {
                pane.session.end_programs(true);
            }
        }
        let workspaces: Vec<WorkspaceId> = self.workspaces.keys().copied().collect();
        for workspace in workspaces {
            self.refresh_title(workspace);
        }
        self.sample_usage();
        for release in self.approvals.expire(Instant::now()) {
            self.release_approval(release);
        }
        let windows = &self.windows;
        self.status.retain(|window| windows.contains_key(&window));
        let now = Instant::now();
        for run in self.runs.extract_if(.., |run| run.deadline.is_some_and(|d| d <= now)) {
            Self::answer(&self.clients, run.waiter, Response::error("timed out"));
        }
        let modified = config_modified();
        if modified != self.config_modified {
            self.config_modified = modified;
            let (config, error) = Config::load();
            if let Some(error) = error {
                log::error!("config: {error}");
            } else {
                if !self.appearance {
                    self.theme = Arc::new(config.theme());
                    self.cursor = config.cursor_style;
                }
                self.agents = config.agents.clone().into();
                self.status.configure(&config.status);
                for pane in self.panes.values_mut() {
                    pane.session.set_theme(self.theme.clone());
                    pane.session.set_cursor_shape(self.cursor.shape());
                    pane.set_agents(self.agents.clone());
                }
                self.config = config;
                let all: Vec<PaneId> = self.panes.keys().copied().collect();
                for pane in all {
                    self.mark_dirty(pane);
                }
            }
        }
    }

    /// Panes the user is looking at have been seen.
    fn clear_seen(&mut self) {
        let seen: Vec<PaneId> = self.seen_windows().flat_map(|w| self.window_visible(w)).collect();
        // Replies are read only by someone there: an app used lately.
        let now = Instant::now();
        let someone =
            self.clients.values().any(|c| c.last_used.is_some_and(|at| now - at < IN_USE));
        for &pane in seen.iter().filter(|_| someone) {
            self.replies.read_pane(pane);
            self.posts.read_pane(pane);
        }
        for pane in seen {
            if let Some(pane) = self.panes.get_mut(&pane) {
                pane.seen();
            }
        }
    }

    /// What `window`'s status line shows of its focused pane, and of its panes.
    fn status_facts(&self, window: WindowId) -> Option<crate::status::Facts> {
        let id = self.window_focused_pane(window)?;
        let pane = self.panes.get(&id)?;
        let state = self.windows.get(&window)?;
        let panes: Vec<PaneId> = state
            .workspaces
            .iter()
            .filter_map(|w| self.workspaces.get(w))
            .flat_map(|w| w.tabs.iter().flat_map(|t| t.root.panes()))
            .collect();
        let waiting = panes
            .iter()
            .filter_map(|p| self.panes.get(p))
            .filter(|p| matches!(p.status, Status::Agent { state: AgentState::Waiting, .. }))
            .count();
        let mut ports: Vec<u16> =
            panes.iter().filter_map(|p| self.ports.get(p)).flatten().copied().collect();
        ports.sort_unstable();
        ports.dedup();
        let (command, agent) = match &pane.status {
            Status::Running { command, .. } => (command.clone(), None),
            Status::Agent { name, .. } => (None, Some(format!("{name} {}", pane.status.label()))),
            _ => (None, None),
        };
        let last = pane.session.last_command();
        let progress = match pane.progress {
            Some(Progress::Normal(p) | Progress::Paused(Some(p)) | Progress::Error(Some(p))) => {
                Some(p)
            },
            _ => None,
        };
        Some(crate::status::Facts {
            pane: id,
            cwd: pane.session.cwd(),
            command,
            exit: pane.last_exit(),
            duration: last.and_then(|c| Some(c.finished? - c.started)),
            agent,
            waiting,
            progress,
            ports,
        })
    }

    fn pane_state(&self, pane: &Pane, info: TabInfo) -> PaneState {
        let icon = match &pane.status {
            Status::Asleep => "asleep",
            status if status.busy() => "busy",
            Status::Agent { state: AgentState::Waiting, .. } => "waiting",
            // Marked until the user has looked.
            Status::Agent { state: AgentState::Done, .. } if !pane.done_seen => "done",
            Status::Failed { .. } => "failed",
            _ if pane.attention => "attention",
            _ => "",
        };
        let progress = match pane.progress {
            Some(Progress::Normal(p) | Progress::Paused(Some(p)) | Progress::Error(Some(p))) => {
                Some(p)
            },
            _ => None,
        };
        let ports = self.ports.get(&info.id).cloned().unwrap_or_default();
        // An agent as its status has it (one run through `artty acp`, or
        // known by what it reports), else by its process's name.
        let agent = match &pane.status {
            Status::Agent { name, .. } => Some(name.clone()),
            Status::Asleep => {
                pane.asleep.as_ref().and_then(|a| Some(a.saved.agent.as_ref()?.name.clone()))
            },
            _ => pane.agent_name(),
        };
        PaneState { info, icon: icon.to_owned(), progress, agent, ports }
    }

    /// Send each app its windows' layouts, pane states and screen updates.
    fn push_updates(&mut self, now: Instant) {
        let infos = self.pane_infos();
        // The status line of each window shown to an app taking them,
        // worked out once.
        let mut lines: HashMap<WindowId, StatusLine> = HashMap::new();
        let takes_status =
            |c: &ClientId| self.clients.get(c).is_some_and(|c| c.takes(extension::STATUS));
        let shown: Vec<WindowId> = match self.status.is_empty() {
            true => Vec::new(),
            false => self
                .windows
                .iter()
                .filter(|(_, w)| w.clients.iter().any(takes_status))
                .map(|(&id, _)| id)
                .collect(),
        };
        for window in shown {
            let facts = self.status_facts(window);
            lines.insert(window, self.status.line(window, facts.as_ref(), &self.theme));
        }
        // The queue, worked out once, for apps taking it.
        let queue = self
            .clients
            .values()
            .any(|c| c.takes(extension::QUEUE))
            .then(|| QueueUpdate { items: self.queue_items() });
        let sources = self
            .clients
            .values()
            .any(|c| c.takes(extension::SOURCES))
            .then(|| artty_core::protocol::SourcesUpdate { cards: self.posts.cards() });
        let client_ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for client_id in client_ids {
            let windows: Vec<(WindowId, WindowLayout, Vec<PaneId>)> = self
                .windows
                .iter()
                .filter(|(_, w)| w.clients.contains(&client_id))
                .map(|(&id, w)| (id, self.window_layout(w), self.window_visible(id)))
                .collect();
            let window_panes: HashSet<PaneId> = windows
                .iter()
                .flat_map(|(_, layout, _)| layout.tabs().flat_map(|(_, _, tab)| tab.root.panes()))
                .collect();
            let states: Vec<PaneState> = infos
                .iter()
                .filter(|info| window_panes.contains(&info.id))
                .filter_map(|info| Some(self.pane_state(self.panes.get(&info.id)?, info.clone())))
                .collect();
            let mut visible: Vec<PaneId> =
                windows.iter().flat_map(|(_, _, v)| v.iter().copied()).collect();
            // (Shown as their conversations: their screens unneeded.)
            if let Some(client) = self.clients.get(&client_id) {
                visible.retain(|pane| !client.shown_as_conversations.contains(pane));
            }
            // And the one it peeks at.
            let peek = self.clients.get(&client_id).and_then(|c| c.peek);
            if let Some(pane) = peek.filter(|p| self.panes.contains_key(p) && !visible.contains(p))
            {
                visible.push(pane);
            }

            let mut frames = Vec::new();
            {
                let client = self.clients.get_mut(&client_id).unwrap();
                // Forget panes no longer shown, so they get a full update if
                // they come back.
                client.sent.retain(|pane, _| visible.contains(pane));
                for &pane in visible.iter().filter(|&&pane| client.may_send(pane, now)) {
                    let due = match client.sent.get(&pane) {
                        None => true,
                        Some((_, at)) => {
                            client.dirty.contains(&pane)
                                && now.duration_since(*at) >= FRAME_INTERVAL
                        },
                    };
                    if due {
                        frames.push(pane);
                    }
                }
                // What was typed comes back first.
                if let Some((typed, _)) = client.typed {
                    frames.sort_by_key(|&pane| pane != typed);
                }
            }
            let mine: Vec<WindowId> = windows.iter().map(|(id, ..)| *id).collect();
            let mut messages: Vec<ServerMessage> = Vec::new();
            {
                let client = self.clients.get_mut(&client_id).unwrap();
                client.layouts_sent.retain(|window, _| mine.contains(window));
                for (window, layout, _) in windows {
                    if client.layouts_sent.get(&window) != Some(&layout) {
                        client.layouts_sent.insert(window, layout.clone());
                        messages.push(ServerMessage::Layout { window, layout });
                    }
                }
            }
            for pane in frames {
                let Some(state) = self.panes.get_mut(&pane) else { continue };
                let frame = state.session.frame();
                let mode = state.session.mode().bits();
                let client = self.clients.get_mut(&client_id).unwrap();
                // Images first, each once.
                for image in &frame.images {
                    if client.images_sent.insert(image.id) {
                        messages.push(ServerMessage::Image(artty_core::protocol::ImageData {
                            id: image.id,
                            format: image.format,
                            data: image.data.to_vec(),
                            width: image.width,
                            height: image.height,
                            columns: image.columns,
                            rows: image.rows,
                        }));
                    }
                }
                let previous = client.sent.get(&pane).map(|(f, _)| f);
                let update = artty_core::protocol::FrameUpdate::diff(previous, &frame, mode);
                client.dirty.remove(&pane);
                client.sent.insert(pane, (frame, now));
                messages.push(ServerMessage::Frame { pane, update });
            }
            let client = self.clients.get_mut(&client_id).unwrap();
            // Conversations' changes, as its link takes them (one batch may
            // always be on its way).
            let conversations = !client.conversations_waiting.is_empty() && client.flow.open();
            if conversations {
                let waiting = std::mem::take(&mut client.conversations_waiting);
                for (pane, changes, seq) in waiting {
                    let changed = artty_core::conversation::Changed { pane, whole: false, changes };
                    messages.push(self.conversation_message(client_id, changed, seq));
                }
            }
            let client = self.clients.get_mut(&client_id).unwrap();
            if conversations || messages.iter().any(|m| matches!(m, ServerMessage::Frame { .. })) {
                client.batches_sent += 1;
                let bytes = messages.iter().map(approx_size).sum();
                client.flow.sent(client.batches_sent, bytes, now);
                messages.push(ServerMessage::Sync { seq: client.batches_sent });
            }
            if client.panes_sent != states {
                client.panes_sent = states.clone();
                messages.push(ServerMessage::Panes { panes: states });
            }
            client.status_sent.retain(|window, _| mine.contains(window));
            let mine = if client.takes(extension::STATUS) { mine } else { Vec::new() };
            for window in mine {
                let line = lines.get(&window).cloned().unwrap_or_default();
                let sent = client.status_sent.get(&window);
                if sent.unwrap_or(&StatusLine::default()) != &line {
                    client.status_sent.insert(window, line.clone());
                    let update = StatusUpdate { window, line };
                    messages.push(ServerExtension::Status(update).message());
                }
            }
            if client.takes(extension::QUEUE)
                && let Some(queue) = &queue
                && client.queue_sent.as_ref() != Some(queue)
            {
                client.queue_sent = Some(queue.clone());
                messages.push(ServerExtension::Queue(queue.clone()).message());
            }
            if client.takes(extension::SOURCES)
                && let Some(sources) = &sources
                && client.sources_sent.as_ref() != Some(sources)
            {
                client.sources_sent = Some(sources.clone());
                messages.push(ServerExtension::Sources(sources.clone()).message());
            }
            for message in messages {
                let _ = client.tx.send(message);
            }
        }
    }

    /// What needs the user now: permission requests (oldest first), agents
    /// waiting otherwise, then unread replies (newest first).
    fn queue_items(&mut self) -> Vec<QueueItem> {
        use crate::queue::start_of;
        let waiting: Vec<PaneId> = self
            .panes
            .iter()
            .filter(|(_, p)| matches!(p.status, Status::Agent { state: AgentState::Waiting, .. }))
            .map(|(&id, _)| id)
            .filter(|&id| !self.approvals.pending_in(id))
            .collect();
        self.waiting_since.retain(|pane, _| waiting.contains(pane));
        for &pane in &waiting {
            self.waiting_since.entry(pane).or_insert_with(crate::queue::now_ms);
        }
        let now = Instant::now();
        let place = |pane: PaneId| -> (String, String) {
            let title = self.panes.get(&pane).map(|p| p.title()).unwrap_or_default();
            let workspace = self
                .place_of(pane)
                .and_then(|(w, _)| self.workspaces.get(&w))
                .map(|w| w.name.clone().unwrap_or_else(|| w.title.clone()))
                .unwrap_or_default();
            (title, workspace)
        };
        let mut items = Vec::new();
        for (approval, since_ms) in self.approvals.pending(now) {
            let (title, workspace) = place(approval.pane);
            // A question: waiting for the user, who answers it in its tab
            // (its choices with it; Allow there would only show it).
            let asked = crate::approvals::questions(&approval.tool_name, &approval.tool_input);
            if let Some(asked) = asked {
                let text: Vec<&str> = asked.iter().map(|(q, _)| q.as_str()).collect();
                let options = match &asked[..] {
                    [(_, labels)] => labels.clone(),
                    _ => Vec::new(),
                };
                items.push(QueueItem {
                    kind: QueueKind::Waiting,
                    id: approval.id,
                    pane: approval.pane,
                    agent: approval.agent,
                    title,
                    workspace,
                    text: start_of(&text.join("\n"), 4000),
                    context: String::new(),
                    options,
                    since_ms,
                });
                continue;
            }
            items.push(QueueItem {
                kind: QueueKind::Approval,
                id: approval.id,
                pane: approval.pane,
                agent: approval.agent,
                title,
                workspace,
                text: approval.summary,
                context: start_of(&approval.tool_input.to_string(), 4000),
                options: approval.options,
                since_ms,
            });
        }
        for &pane in &waiting {
            let since_ms = self.waiting_since[&pane];
            let state = &self.panes[&pane];
            let (title, workspace) = place(pane);
            items.push(QueueItem {
                kind: QueueKind::Waiting,
                id: pane,
                pane,
                agent: state.agent_name(),
                title,
                workspace,
                text: state.message.clone().unwrap_or_else(|| "Waiting for you".to_owned()),
                context: String::new(),
                options: Vec::new(),
                since_ms,
            });
        }
        // Posts with tabs that need the user: as those tabs waiting (one
        // card each, the newest post's; not again for one waiting anyway).
        let mut posted: Vec<&artty_core::control::Post> = Vec::new();
        for post in self.posts.open() {
            let Some(pane) = post.place() else { continue };
            if waiting.contains(&pane) || !self.panes.contains_key(&pane) {
                continue;
            }
            posted.retain(|p| p.place() != Some(pane));
            posted.push(post);
        }
        for post in posted {
            let Some(pane) = post.place() else { continue };
            let (title, workspace) = place(pane);
            items.push(QueueItem {
                kind: QueueKind::Waiting,
                id: pane,
                pane,
                agent: post.agent.clone(),
                title,
                workspace,
                text: start_of(&post.text, 4000),
                context: post.source.clone().unwrap_or_default(),
                options: Vec::new(),
                since_ms: post.at_ms,
            });
        }
        for reply in self.replies.unread() {
            let (title, workspace) = place(reply.pane);
            items.push(QueueItem {
                kind: QueueKind::Reply,
                id: reply.id,
                pane: reply.pane,
                agent: reply.agent.clone(),
                title,
                workspace,
                text: start_of(&reply.text, 4000),
                context: start_of(&reply.prompt, 1000),
                options: Vec::new(),
                since_ms: reply.at_ms,
            });
        }
        items
    }

    /// A tab's layout as saved; for a hand-over, each pane names its running
    /// self instead of carrying its output.
    fn saved_layout(&self, node: &Node, handover: bool) -> SavedLayout {
        match node {
            Node::Pane(id) => SavedLayout::Pane(
                self.panes
                    .get(id)
                    .map(|p| match handover {
                        // Sleeping: reopened asleep, as after a restart.
                        true if p.asleep.is_some() => SavedPane {
                            pane: Some(*id),
                            thread: self.threads.key_of(*id),
                            ..p.saved(0)
                        },
                        // (A new session's tab: one again, its `true` anew.)
                        _ if self.drafts.contains(id) => SavedPane {
                            title: Some("New session".to_owned()),
                            cwd: self.draft_dirs.get(id).cloned(),
                            draft: true,
                            ..SavedPane::default()
                        },
                        true => SavedPane {
                            pane: Some(*id),
                            command: p.command.clone(),
                            thread: self.threads.key_of(*id),
                            ..p.saved(0)
                        },
                        false => SavedPane {
                            thread: self.threads.key_of(*id),
                            ..p.saved(self.config.restore_scrollback)
                        },
                    })
                    .unwrap_or_default(),
            ),
            Node::Split { axis, ratio, first, second } => SavedLayout::Split {
                vertical: *axis == Axis::Vertical,
                ratio: *ratio,
                first: Box::new(self.saved_layout(first, handover)),
                second: Box::new(self.saved_layout(second, handover)),
            },
        }
    }

    /// Keep the asks on disk (threads are kept as they change), for after a
    /// restart or a hand-over.
    fn keep(&mut self, now: Instant) {
        self.sync_permissions(now);
        let saved = self.asks.saved(now, |pane, finished| match finished {
            // (Not given a key: its pane may be gone.)
            true => self.threads.key_of(pane).unwrap_or(0),
            false => self.threads.key(pane),
        });
        let Ok(json) = serde_json::to_string(&saved) else { return };
        if self.last_kept.as_ref() != Some(&json) {
            self.threads.store().set_record("asks", &json);
            self.last_kept = Some(json);
        }
        let replies = self.replies.saved(|pane| self.threads.key(pane));
        let Ok(json) = serde_json::to_string(&replies) else { return };
        if self.last_kept_replies.as_ref() != Some(&json) {
            self.threads.store().set_record("replies", &json);
            self.last_kept_replies = Some(json);
        }
        let threads = &mut self.threads;
        if let Some(posts) = self.posts.saved(|pane| Some(threads.key(pane)))
            && let Ok(json) = serde_json::to_string(&posts)
        {
            self.threads.store().set_record("posts", &json);
        }
        // Which agent started which, by their threads' keys (panes' ids
        // change in a restart).
        // (`true`: a copy, listed under the agent it copies.)
        // Tabs put under others (or under none), likewise.
        let mut nests: Vec<(u64, Option<u64>)> = self
            .nests
            .iter()
            .filter(|(pane, _)| self.panes.contains_key(pane))
            .map(|(&pane, under)| {
                let under = under.filter(|u| self.panes.contains_key(u));
                (self.threads.key(pane), under.map(|u| self.threads.key(u)))
            })
            .collect();
        nests.sort_unstable();
        if let Ok(json) = serde_json::to_string(&nests)
            && self.last_kept_nests.as_ref() != Some(&json)
        {
            self.threads.store().set_record("nests", &json);
            self.last_kept_nests = Some(json);
        }
        let mut parents: Vec<(PaneId, PaneId, bool)> = self
            .parents
            .iter()
            .map(|(&child, &parent)| (child, parent, false))
            .chain(self.copied_from.iter().map(|(&child, &source)| (child, source, true)))
            .filter(|(child, parent, _)| {
                self.panes.contains_key(child) && self.panes.contains_key(parent)
            })
            .collect();
        parents.sort();
        let parents: Vec<(u64, u64, bool)> = parents
            .into_iter()
            .map(|(child, parent, copy)| (self.threads.key(child), self.threads.key(parent), copy))
            .collect();
        let Ok(json) = serde_json::to_string(&parents) else { return };
        if self.last_kept_parents.as_ref() != Some(&json) {
            self.threads.store().set_record("parents", &json);
            self.last_kept_parents = Some(json);
        }
        let whens: Vec<crate::when::Kept> = self
            .whens
            .clone()
            .into_iter()
            .map(|w| {
                let (ask, agent) = match w.handler {
                    crate::when::Handler::Ask(p) => (Some(self.threads.key(p)), None),
                    crate::when::Handler::New(agent) => (None, Some(agent)),
                };
                crate::when::Kept {
                    pane: self.threads.key(w.pane),
                    failed: w.failed,
                    every: w.every,
                    ask,
                    agent,
                    note: w.note,
                }
            })
            .collect();
        let Ok(json) = serde_json::to_string(&whens) else { return };
        if self.last_kept_whens.as_ref() != Some(&json) {
            self.threads.store().set_record("whens", &json);
            self.last_kept_whens = Some(json);
        }
        let keys: Vec<u64> = self.routes.iter().map(|r| r.to).collect();
        let keys: Vec<u64> = keys.into_iter().map(|pane| self.threads.key(pane)).collect();
        let routes: Vec<crate::routes::Kept> =
            self.routes.iter().zip(keys).map(|(r, key)| r.kept(key)).collect();
        if let Ok(json) = serde_json::to_string(&routes)
            && self.last_kept_routes.as_ref() != Some(&json)
        {
            self.threads.store().set_record("routes", &json);
            self.last_kept_routes = Some(json);
        }
    }

    /// Threads' permission requests brought up to date (answered since).
    fn sync_permissions(&mut self, now: Instant) {
        for id in self.threads.pending_permissions() {
            if let Some(info) = self.approvals.info(id, now) {
                self.threads.permission(id, info.state);
            }
        }
    }

    /// Started (from saved windows, or a hand-over): take back the asks kept
    /// on disk, and forget the threads of panes that didn't come back.
    pub(crate) fn restored(&mut self) {
        let now = Instant::now();
        let saved: Vec<crate::asks::SavedAsk> = self
            .threads
            .store()
            .record("asks")
            .and_then(|json| {
                serde_json::from_str(&json)
                    .inspect_err(|err| log::warn!("kept asks unreadable: {err}"))
                    .ok()
            })
            .unwrap_or_default();
        let back = |key: u64| {
            let pane = self.threads.pane_of(key)?;
            Some(match self.adopted.contains(&pane) {
                true => crate::asks::Back::Running(pane),
                false => crate::asks::Back::Reopened(pane),
            })
        };
        self.asks.restore(saved, now, back);
        let replies: crate::queue::SavedReplies = self
            .threads
            .store()
            .record("replies")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        self.replies.restore(replies, |key| self.threads.pane_of(key));
        let posts: crate::posts::SavedPosts = self
            .threads
            .store()
            .record("posts")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        self.posts.restore(posts, |key| self.threads.pane_of(key));
        let parents: Vec<(u64, u64, bool)> = self
            .threads
            .store()
            .record("parents")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let nests: Vec<(u64, Option<u64>)> = self
            .threads
            .store()
            .record("nests")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        for (pane, under) in nests {
            let Some(pane) = self.threads.pane_of(pane) else { continue };
            match under {
                None => _ = self.nests.insert(pane, None),
                Some(under) => {
                    if let Some(under) = self.threads.pane_of(under) {
                        self.nests.insert(pane, Some(under));
                    }
                },
            }
        }
        let kept: Vec<crate::when::Kept> = self
            .threads
            .store()
            .record("whens")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        for kept in kept {
            let handler = match (kept.ask, kept.agent) {
                (Some(key), _) => self.threads.pane_of(key).map(crate::when::Handler::Ask),
                (None, Some(agent)) => Some(crate::when::Handler::New(agent)),
                (None, None) => None,
            };
            if let (Some(pane), Some(handler)) = (self.threads.pane_of(kept.pane), handler) {
                let id = self.next_when;
                self.next_when += 1;
                self.whens.push(crate::when::When {
                    id,
                    pane,
                    failed: kept.failed,
                    every: kept.every,
                    handler,
                    note: kept.note,
                });
            }
        }
        let kept: Vec<crate::routes::Kept> = self
            .threads
            .store()
            .record("routes")
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        for kept in kept {
            crate::queue::seen_id(kept.id);
            if let Some(to) = self.threads.pane_of(kept.to) {
                self.routes.push(crate::routes::Route {
                    id: kept.id,
                    sources: kept.sources,
                    needs_you: kept.needs_you,
                    to,
                    note: kept.note,
                    pending: kept.pending,
                    ask: None,
                    in_flight: Vec::new(),
                    stalled: None,
                    retry_at: None,
                    by: kept.by,
                    direct: kept.direct,
                });
            }
        }
        for (child, parent, copy) in parents {
            if let (Some(child), Some(parent)) =
                (self.threads.pane_of(child), self.threads.pane_of(parent))
            {
                match copy {
                    false => self.parents.insert(child, parent),
                    true => self.copied_from.insert(child, parent),
                };
            }
        }
        self.adopted.clear();
        self.threads.forget_others();
        self.keep(now);
    }

    /// Save every window for the next start (after a reboot or crash).
    fn save(&mut self) {
        if !self.config.restore_sessions {
            return;
        }
        let state = self.saved_state(false);
        let Ok(json) = serde_json::to_string(&state) else { return };
        if self.last_saved.as_ref() == Some(&json) {
            return;
        }
        match state.save() {
            Ok(()) => self.last_saved = Some(json),
            Err(err) => log::error!("saving: {err}"),
        }
    }

    fn saved_state(&self, handover: bool) -> SavedState {
        let saved_workspace = |workspace: &Workspace| SavedWorkspace {
            name: workspace.name.clone(),
            active: workspace.active,
            collapsed: workspace.collapsed,
            root: workspace.defaults.root.clone(),
            color: workspace.color.clone(),
            env: workspace.defaults.env.clone(),
            tabs: workspace
                .tabs
                .iter()
                .map(|tab| SavedTab {
                    title: tab.title.clone(),
                    layout: self.saved_layout(&tab.root, handover),
                    focused: tab.root.panes().iter().position(|&id| id == tab.focused).unwrap_or(0),
                    zoomed: tab.zoomed,
                })
                .collect(),
        };
        let windows = self
            .windows
            .values()
            .map(|window| {
                let workspaces = window
                    .workspaces
                    .iter()
                    .filter_map(|id| self.workspaces.get(id))
                    .map(saved_workspace)
                    .collect();
                SavedWindowState::new(window.bounds, window.active, workspaces)
            })
            .collect();
        let hidden = self
            .workspaces
            .iter()
            .filter(|(id, _)| self.window_of_workspace(**id).is_none())
            .map(|(_, workspace)| saved_workspace(workspace))
            .collect();
        SavedState::new(windows, hidden)
    }

    // Handing over to a new build (see `handover`).

    pub(crate) fn take_handover(&mut self) -> Option<PathBuf> {
        self.handover_to.take()
    }

    /// Hand every session to `copy` (from `handover_copy`) by becoming it.
    /// Returns only if that failed, with everything running as before.
    pub(crate) fn hand_over(&mut self, copy: &Path) -> std::io::Error {
        // Apps reconnect, to the new build.
        for client in self.clients.values() {
            let _ = client.tx.send(ServerMessage::Stopping { restart: true });
        }
        std::thread::sleep(Duration::from_millis(150));
        // Conversation panes first (they write to their terminals): each
        // stopped where it can be carried on from, else its adapter ended
        // by the new build (see `handover`).
        let mut frozen = Vec::new();
        let mut ended = Vec::new();
        self.conversations.retain(|id, _| self.panes.contains_key(id));
        for (&id, handle) in &self.conversations {
            let Some(pane) = self.panes.get(&id) else { continue };
            if pane.asleep.is_some() || !pane.session.runs_here() {
                continue;
            }
            match handle.freeze() {
                Some(state) => frozen.push((id, state)),
                None if handle.group() > 0 => ended.push(handle.group()),
                None => {},
            }
        }
        if !frozen.is_empty() {
            // (What they last wrote, read by their terminals.)
            std::thread::sleep(Duration::from_millis(50));
        }
        let thaw: Vec<crate::conversations::Handle> =
            frozen.iter().filter_map(|(id, _)| self.conversations.get(id).cloned()).collect();
        // Every reader stops with what it read parsed; output waits in the PTY.
        // (Not sleeping ones': their readers have ended.)
        let resumes: Vec<_> = self
            .panes
            .values()
            .filter(|pane| pane.asleep.is_none())
            .map(|pane| pane.session.freeze())
            .collect();
        let resume = |err: std::io::Error| {
            for resume in &resumes {
                let _ = resume.send(());
            }
            for handle in &thaw {
                handle.thaw();
            }
            log::error!("hand-over failed, carrying on: {err}");
            err
        };
        let mut panes = Vec::new();
        let mut snapshots = Vec::new();
        for (&id, pane) in &self.panes {
            if pane.asleep.is_some() {
                continue;
            }
            if let Some((session, snapshot)) = pane.session.handover() {
                panes.push(HandedPane { session, meta: pane.meta() });
                snapshots.push((id, snapshot));
            }
        }
        let mut handed_conversations = Vec::new();
        for (id, state) in frozen {
            let (Some(pane), Some(handle)) = (self.panes.get(&id), self.conversations.get(&id))
            else {
                continue;
            };
            snapshots.push((id, pane.session.snapshot()));
            handed_conversations.push(handover::HandedConversation {
                pane: id,
                state,
                meta: pane.meta(),
                size: pane.session.size(),
                cwd: handle.cwd.clone(),
                shown: self.shown.get(&id).cloned().unwrap_or_default(),
            });
        }
        let header = handover::Header {
            version: 0,
            listener_fd: self.listener_fd,
            next_pane: self.next_pane,
            state: self.saved_state(true),
            panes,
            conversations: handed_conversations,
            ended,
        };
        self.keep(Instant::now());
        let path = match handover::write(header, &snapshots) {
            Ok(path) => path,
            Err(err) => return resume(err),
        };
        // SAFETY: plain syscall; the socket must survive `exec`.
        unsafe { libc::fcntl(self.listener_fd, libc::F_SETFD, 0) };
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(copy).arg("server").arg("--resume").arg(&path).exec();
        // Still here: `exec` failed.
        unsafe { libc::fcntl(self.listener_fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        resume(err)
    }

    /// Start from what a previous build handed over (instead of `start`).
    pub(crate) fn adopt(
        &mut self,
        header: handover::Header,
        mut snapshots: HashMap<PaneId, artty_core::vt::term::TermSnapshot>,
    ) {
        self.next_pane = self.next_pane.max(header.next_pane);
        self.taking_over = true;
        // Adapters of conversations not handed over: ended before those are
        // resumed (one conversation, one adapter).
        for group in header.ended {
            // SAFETY: plain syscall, on a group the previous build started.
            unsafe { libc::killpg(group, libc::SIGKILL) };
        }
        for pane in header.panes {
            let id = pane.session.id;
            self.handed.insert(id, (pane, snapshots.remove(&id)));
        }
        for conversation in header.conversations {
            let id = conversation.pane;
            self.handed_conversations.insert(id, (conversation, snapshots.remove(&id)));
        }
        let mut state = header.state;
        let hidden = std::mem::take(&mut state.hidden);
        for saved in state.into_windows() {
            let workspaces: Vec<Workspace> =
                saved.workspaces.into_iter().filter_map(|w| self.restore_workspace(w)).collect();
            if !workspaces.is_empty() {
                self.add_window(workspaces, saved.active, saved.window);
            }
        }
        for saved in hidden {
            if let Some(workspace) = self.restore_workspace(saved) {
                self.add_workspace(workspace);
            }
        }
        // Anything the layout didn't place still runs: keep it reachable.
        let left: Vec<PaneId> = self.handed.keys().copied().collect();
        let mut tabs = Vec::new();
        let conversations: Vec<PaneId> = self.handed_conversations.keys().copied().collect();
        for id in conversations {
            let (handed, snapshot) = self.handed_conversations.remove(&id).unwrap();
            if let Some(pane) = self.adopt_conversation(handed, snapshot, SavedPane::default()) {
                tabs.push(Tab::new(pane));
            }
        }
        for id in left {
            let (handed, snapshot) = self.handed.remove(&id).unwrap();
            if let Some(pane) = self.adopt_pane(handed, snapshot, SavedPane::default()) {
                tabs.push(Tab::new(pane));
            }
        }
        if !tabs.is_empty() {
            self.add_workspace(Workspace::new(Some("Recovered".into()), tabs, 0));
        }
        self.taking_over = false;
        log::warn!("took over {} panes from the previous server", self.panes.len());
    }

    /// A conversation pane the previous build handed over: carried on.
    fn adopt_conversation(
        &mut self,
        handed: handover::HandedConversation,
        snapshot: Option<artty_core::vt::term::TermSnapshot>,
        saved: SavedPane,
    ) -> Option<PaneId> {
        let id = handed.pane;
        let options = SessionOptions {
            scrollback: Some(self.config.scrollback),
            cursor_shape: self.cursor.shape(),
            snapshot,
            ..Default::default()
        };
        let adopt = crate::conversations::Adopt {
            id,
            state: handed.state,
            cwd: handed.cwd,
            socket: &self.socket,
            updates: self.conversation_updates(id),
        };
        self.shown.insert(id, handed.shown);
        let (session, handle) = crate::conversations::adopt(
            adopt,
            options,
            handed.size,
            self.theme.clone(),
            self.sink.clone(),
        )
        .inspect_err(|err| log::error!("taking over conversation pane {id}: {err}"))
        .ok()?;
        let mut pane = Pane::new(session, saved.title, saved.command, self.agents.clone());
        pane.restore_meta(handed.meta);
        self.panes.insert(id, pane);
        self.conversations.insert(id, handle);
        self.next_pane = self.next_pane.max(id + 1);
        self.had_panes = true;
        Some(id)
    }

    fn adopt_pane(
        &mut self,
        handed: HandedPane,
        snapshot: Option<artty_core::vt::term::TermSnapshot>,
        saved: SavedPane,
    ) -> Option<PaneId> {
        let id = handed.session.id;
        let options = SessionOptions {
            scrollback: Some(self.config.scrollback),
            cursor_shape: self.cursor.shape(),
            ..Default::default()
        };
        let session = Session::adopt(
            handed.session,
            snapshot,
            options,
            self.theme.clone(),
            self.sink.clone(),
        )
        .inspect_err(|err| log::error!("taking over pane {id}: {err}"))
        .ok()?;
        let mut pane = Pane::new(session, saved.title, saved.command, self.agents.clone());
        pane.restore_meta(handed.meta);
        self.panes.insert(id, pane);
        self.next_pane = self.next_pane.max(id + 1);
        self.had_panes = true;
        Some(id)
    }

    pub(crate) fn should_exit(&self) -> bool {
        self.stopping
            || (self.panes.is_empty() && self.had_panes)
            || (self.panes.is_empty()
                && self.clients.is_empty()
                // (A source's listener keeps it: messages come for it.)
                && self.listen_waiters.is_empty()
                && self.idle_since.elapsed() >= IDLE_EXIT)
    }

    pub(crate) fn shutdown(&mut self) {
        if self.stopping && !self.restarting {
            // Ended on purpose: nothing to reopen.
            self.panes.clear();
            self.windows.clear();
            self.workspaces.clear();
        }
        self.keep(Instant::now());
        self.save();
        // Dropping sessions hangs up their shells.
        self.panes.clear();
        // Tell apps whether to reconnect; dropping the senders lets the
        // writers finish.
        for client in std::mem::take(&mut self.clients).into_values() {
            let _ = client.tx.send(ServerMessage::Stopping { restart: self.restarting });
        }
    }
}

/// Where resumed programs' arguments wait for their shells (each read once).
fn resume_dir() -> PathBuf {
    artty_core::control::private_dir().join("artty-resume")
}

/// How the note on saying it's done starts, at the end of a message handed
/// to an agent (see [`done_note`]).
const DONE_NOTE: &str = "\n\n[artty: ask ";

/// The note at the end of ask `id`'s message, from `asker`: how to say
/// it's done (its answer goes back then, not when a turn ends).
fn done_note(id: u64, asker: &str) -> String {
    format!(
        "{DONE_NOTE}{id}, from {asker}. When it's finished, in this turn or a later one, run \
         `artty done \"what you did or found\"` (`--failed \"why\"` if it can't be done; \
         `artty done {id} ...` if it asks which): that's what tells {asker}. Ending your turn \
         doesn't.]"
    )
}

#[cfg(test)]
mod conversation_log_tests {
    use super::{CONVERSATION_LOG_KEPT, ConversationLog};
    use artty_core::conversation::Change;

    #[test]
    fn what_came_after_while_it_is_kept() {
        let mut log = ConversationLog::default();
        let title = |n: usize| vec![Change::Title(n.to_string())];
        for n in 1..=3 {
            assert_eq!(log.add(title(n)), n as u64);
        }
        assert_eq!(log.after(1), Some([title(2), title(3)].concat()));
        // Had it all: nothing missed.
        assert_eq!(log.after(3), Some(Vec::new()));
        // A number it never gave: not this log's.
        assert_eq!(log.after(4), None);
        // Too far back once the oldest are let go.
        for n in 4..=CONVERSATION_LOG_KEPT + 10 {
            log.add(title(n));
        }
        assert_eq!(log.after(5), None);
        let last = log.seq;
        assert_eq!(log.after(last - 1), Some(title(last as usize)));
    }
}

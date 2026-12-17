//! A new session's tab before it starts (`State::Draft`): its agent and its
//! project (a folder of the tab's machine, or a new git worktree of it)
//! chosen above the box; the first message sent starts it, in place
//! (`Input::Begin`). What its machine has comes from its server: the agents
//! (`Request::Startable`) and the folders lately worked in
//! (`Request::RecentFolders`).

use artty_core::control::{RecentFolder, Request, Response};
use artty_core::conversation::Input;
use artty_core::launch::Offer;

use super::super::*;
use super::fs;
use super::question::Form;
use super::words::short_home;

/// The form a draft's typed fields are kept in (`Conversations::forms`, by
/// pane and this "request").
pub(super) const DRAFT_FORM: u64 = u64::MAX;

/// What a draft has been set to, and what its machine offers.
#[derive(Default)]
pub(super) struct Setup {
    /// The agents there (none yet: being asked).
    offers: Option<Vec<Offer>>,
    folders: Option<Vec<RecentFolder>>,
    /// Asked of its server already.
    asked: bool,
    agent: Option<String>,
    folder: Option<String>,
    /// In a new git worktree of the folder (its branch: the form's
    /// `branch`).
    worktree: bool,
}

impl Setup {
    fn agent(&self) -> Option<&Offer> {
        let offers = self.offers.as_ref()?;
        match &self.agent {
            Some(id) => offers.iter().find(|o| o.id == *id),
            None => offers.iter().find(|o| o.conversation == Some(true)).or(offers.first()),
        }
    }

    fn folder(&self) -> Option<&str> {
        self.folder.as_deref().or_else(|| self.folders.as_ref()?.first()?.path.to_str())
    }

    /// Whether its folder is in a git repository (`local`: the tab's on
    /// this Mac, so a folder typed or chosen can be looked at here; on
    /// another machine its server says when it starts).
    fn git(&self, local: bool) -> bool {
        let Some(folder) = self.folder() else { return false };
        match self.folders.as_ref().and_then(|f| f.iter().find(|f| f.path.to_str() == Some(folder)))
        {
            Some(found) => found.git,
            // (One typed or chosen: as far as can be told here.)
            None if local => {
                std::path::Path::new(folder).ancestors().any(|d| d.join(".git").exists())
            },
            None => true,
        }
    }
}

/// A folder as a draft shows it: its name, and where it is (home as `~`,
/// the middle left out if long).
fn folder_words(path: &str) -> (String, String) {
    let path = std::path::Path::new(path);
    let name = path
        .file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let parent = path.parent().map(|p| short_home(&p.display().to_string())).unwrap_or_default();
    let chars: Vec<char> = parent.chars().collect();
    let parent = if chars.len() > 36 {
        let head: String = chars[..12].iter().collect();
        let tail: String = chars[chars.len() - 22..].iter().collect();
        format!("{head}…{tail}")
    } else {
        parent
    };
    (name, parent)
}

/// A branch name for a new worktree, till one's typed: `session-` and a
/// short stamp.
fn new_branch() -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("session-{:x}", stamp & 0xfffff)
}

impl WindowView {
    /// A new session: a draft tab on the focused pane's machine (its server
    /// makes them), else the palette's choices (an older server).
    pub(crate) fn open_draft(&mut self, cx: &mut Context<Self>) -> bool {
        let server = self.focused_id().map_or(LOCAL, ids::server_of);
        let drafts = app_state::server_takes(
            server,
            artty_core::protocol::extension::CONVERSATION_DRAFTS,
            cx,
        );
        let Some(window) = self.window_on(server).filter(|_| drafts) else { return false };
        self.send(ClientMessage::NewDraftTab { window, workspace: None }, cx);
        true
    }

    /// The draft in `pane`, its machine asked what it has (once).
    pub(super) fn draft_setup(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let setup = self.conversations.setups.entry(pane).or_default();
        if setup.asked {
            return;
        }
        setup.asked = true;
        let last = self.last_started.clone();
        if let Some(setup) = self.conversations.setups.get_mut(&pane)
            && setup.agent.is_none()
        {
            setup.agent = last;
        }
        self.conversations.forms.entry((pane, DRAFT_FORM)).or_insert_with(|| {
            let mut form = Form::default();
            let mut branch = super::Draft::default();
            branch.insert(&new_branch());
            form.texts.insert("branch".into(), branch);
            form
        });
        let server = ids::server_of(pane);
        let offers = app_state::control_on(server, Request::Startable, cx);
        let near = Some(ids::local_id(pane));
        let folders = app_state::control_on(server, Request::RecentFolders { near }, cx);
        cx.spawn(async move |this, cx| {
            let offers = match offers.await {
                Ok(Response::Startable { agents }) => agents,
                _ => Vec::new(),
            };
            let folders = match folders.await {
                Ok(Response::Folders { folders }) => folders,
                _ => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                    setup.offers = Some(offers);
                    setup.folders = Some(folders);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The draft started with `text` (and `files`) as its first message:
    /// `false` if it can't be yet (its agent or folder not known; an agent
    /// that isn't installed).
    pub(super) fn begin_draft(
        &mut self,
        pane: PaneId,
        text: String,
        files: Vec<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(setup) = self.conversations.setups.get(&pane) else { return false };
        let (Some(offer), Some(folder)) = (setup.agent(), setup.folder()) else { return false };
        let terminal = offer.conversation != Some(true);
        if terminal && !offer.terminal {
            return false;
        }
        let worktree = (setup.worktree && setup.git(ids::server_of(pane) == LOCAL)).then(|| {
            self.conversations
                .forms
                .get(&(pane, DRAFT_FORM))
                .and_then(|form| form.texts.get("branch"))
                .map(|draft| draft.text.trim().to_owned())
                .unwrap_or_default()
        });
        let input = Input::Begin {
            agent: offer.id.clone(),
            cwd: folder.to_owned(),
            worktree,
            terminal,
            key: String::new(),
            text: if terminal { String::new() } else { text },
            files: if terminal { Vec::new() } else { files },
        };
        self.last_started = Some(offer.id.clone());
        self.conversations.typing_into.remove(&pane);
        app_state::conversation_input(pane, input, cx);
        true
    }

    /// A draft's choices: its agent, its project (and whether in a new
    /// worktree), what it says, and what failed last.
    pub(super) fn draft_view(
        &self,
        pane: PaneId,
        shown: &artty_core::conversation::Shown,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let setup = self.conversations.setups.get(&pane);
        let open = self.conversations.menu.get(&pane).cloned();
        let chip = |id: String, label: &'static str, value: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap(px(6.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(7.))
                .border_1()
                .border_color(ui(if on { 0x8fb4ff99 } else { 0xffffff1f }))
                .bg(ui(0xffffff08))
                .hover(|d| d.bg(ui(0xffffff12)))
                .cursor_pointer()
                .child(div().text_color(ui(0xffffff70)).child(label))
                .child(div().text_color(ui(0xffffffe0)).child(value))
                .child(div().text_color(ui(0xffffff50)).child(if on { "⌃" } else { "⌄" }))
        };
        let toggle = |key: &'static str| {
            cx.listener(move |this: &mut WindowView, _: &gpui::ClickEvent, _, cx| {
                if this.conversations.menu.get(&pane).map(String::as_str) == Some(key) {
                    this.conversations.menu.remove(&pane);
                } else {
                    this.conversations.menu.insert(pane, key.to_owned());
                }
                cx.notify();
                cx.stop_propagation();
            })
        };
        let list = || {
            div()
                .mt(px(4.))
                .p(px(4.))
                .rounded(px(7.))
                .bg(ui(0x1e2430f8))
                .border_1()
                .border_color(ui(0xffffff1a))
                .flex()
                .flex_col()
                .text_size(fs(12.5))
                .max_w(px(520.))
        };
        let entry = |id: String, current: bool, name: String, detail: String| {
            div()
                .id(SharedString::from(id))
                .flex()
                .gap(px(8.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(4.))
                .hover(|d| d.bg(ui(0xffffff14)))
                .cursor_pointer()
                .child(div().flex_none().w(px(10.)).text_color(ui(0x8fb4ffff)).child(if current {
                    "●"
                } else {
                    ""
                }))
                .child(div().flex_none().text_color(ui(0xffffffd8)).child(name))
                .child(div().min_w(px(0.)).truncate().text_color(ui(0xffffff60)).child(detail))
        };
        let offer = setup.and_then(Setup::agent);
        let folder = setup.and_then(Setup::folder).map(str::to_owned);
        let loading = setup.is_none_or(|s| s.offers.is_none());
        // Agent.
        let agent_open = open.as_deref() == Some("\u{0}draft-agent");
        let agent_name = offer.map_or_else(
            || if loading { "…".to_owned() } else { "none here".to_owned() },
            |o| o.name.clone(),
        );
        let mut agents = div().flex().flex_col().child(
            chip(format!("draft-agent-{pane}"), "Agent", agent_name, agent_open).on_click(
                cx.listener(move |this, _, _, cx| {
                    let key = "\u{0}draft-agent";
                    if this.conversations.menu.get(&pane).map(String::as_str) == Some(key) {
                        this.conversations.menu.remove(&pane);
                    } else {
                        this.conversations.menu.insert(pane, key.to_owned());
                        // (Asked again: one installed meanwhile shows.)
                        if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                            setup.asked = false;
                        }
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            ),
        );
        if agent_open && let Some(offers) = setup.and_then(|s| s.offers.as_ref()) {
            let mut menu = list();
            for each in offers {
                let how = match (each.conversation, each.terminal, &each.install) {
                    (Some(true), ..) => "a conversation".to_owned(),
                    (_, true, _) => "in its terminal UI".to_owned(),
                    (_, false, Some(_)) => "not installed: choose it to install".to_owned(),
                    (_, false, None) => "not installed here".to_owned(),
                };
                let (id, current) = (each.id.clone(), offer.is_some_and(|o| o.id == each.id));
                menu = menu.child(
                    entry(format!("draft-agent-{pane}-{id}"), current, each.name.clone(), how)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.conversations.menu.remove(&pane);
                            if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                                setup.agent = Some(id.clone());
                            }
                            cx.notify();
                            cx.stop_propagation();
                        })),
                );
            }
            agents = agents.child(menu);
        }
        // Project.
        let folder_open = open.as_deref() == Some("\u{0}draft-folder");
        let (folder_name, where_it_is) =
            folder.as_deref().map_or_else(|| ("…".to_owned(), String::new()), folder_words);
        let mut project = div().flex().flex_col().child(
            chip(format!("draft-folder-{pane}"), "Project", folder_name, folder_open)
                .child(div().text_size(fs(11.5)).text_color(ui(0xffffff50)).child(where_it_is))
                .on_click(toggle("\u{0}draft-folder")),
        );
        if folder_open {
            let mut menu = list();
            for each in setup.and_then(|s| s.folders.as_ref()).into_iter().flatten() {
                let path = each.path.display().to_string();
                let current = folder.as_deref() == Some(path.as_str());
                let (name, parent) = folder_words(&path);
                let detail = if each.git { format!("{parent} · git") } else { parent };
                let picked = path.clone();
                menu = menu.child(
                    entry(format!("draft-folder-{pane}-{path}"), current, name, detail).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.conversations.menu.remove(&pane);
                            if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                                setup.folder = Some(picked.clone());
                            }
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    ),
                );
            }
            // Another: the Mac's folder picker here; a path typed for
            // another machine.
            let local = ids::server_of(pane) == LOCAL;
            let label = if local { "Choose a folder…" } else { "Type a folder's path…" };
            menu = menu.child(
                entry(format!("draft-folder-{pane}-other"), false, label.to_owned(), String::new())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.conversations.menu.remove(&pane);
                        if local {
                            this.choose_draft_folder(pane, cx);
                        } else {
                            this.conversations
                                .typing_into
                                .insert(pane, (DRAFT_FORM, "folder".into()));
                            this.focus_pane(pane, cx);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
            project = project.child(menu);
        }
        // Where: the folder itself, or a new worktree of it (a branch).
        let worktree = setup.is_some_and(|s| s.worktree);
        let git = setup.is_some_and(|s| s.git(ids::server_of(pane) == LOCAL));
        let branch = self
            .conversations
            .forms
            .get(&(pane, DRAFT_FORM))
            .and_then(|f| f.texts.get("branch"))
            .map(|d| d.text.clone())
            .unwrap_or_default();
        let typing = self.conversations.typing_into.get(&pane).map(|(_, key)| key.as_str());
        let field = |key: &'static str, text: String, hint: &'static str| {
            let active = typing == Some(key);
            div()
                .id(SharedString::from(format!("draft-{key}-{pane}")))
                .min_w(px(160.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .bg(ui(0xffffff10))
                .border_1()
                .border_color(ui(if active { 0x8fb4ff99 } else { 0xffffff1a }))
                .cursor_text()
                .text_color(ui(if text.is_empty() { 0xffffff50 } else { 0xffffffe0 }))
                .child(match (text.is_empty(), active) {
                    (true, true) => "▏".to_owned(),
                    (true, false) => hint.to_owned(),
                    (false, true) => format!("{text}▏"),
                    (false, false) => text,
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.conversations.typing_into.insert(pane, (DRAFT_FORM, key.into()));
                    this.focus_pane(pane, cx);
                    cx.notify();
                    cx.stop_propagation();
                }))
        };
        let place = |id: &'static str, label: &'static str, on: bool, worktree: bool| {
            div()
                .id(SharedString::from(format!("draft-{id}-{pane}")))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(7.))
                .border_1()
                .border_color(ui(if on { 0x8fb4ff99 } else { 0xffffff1f }))
                .bg(ui(if on { 0x8fb4ff1f } else { 0xffffff08 }))
                .text_color(ui(if on { 0xffffffe8 } else { 0xffffff90 }))
                .cursor_pointer()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                        setup.worktree = worktree;
                    }
                    cx.notify();
                    cx.stop_propagation();
                }))
        };
        let mut wheres = div().flex().items_center().gap(px(6.)).child(place(
            "here",
            "In the folder",
            !worktree,
            false,
        ));
        if git {
            wheres = wheres.child(place("tree", "In a new worktree", worktree, true));
            if worktree {
                wheres = wheres
                    .child(div().text_color(ui(0xffffff60)).child("branch"))
                    .child(field("branch", branch, "its branch"));
            }
        }
        // A path being typed (another machine's).
        let typed_folder = (typing == Some("folder")).then(|| {
            let text = self
                .conversations
                .forms
                .get(&(pane, DRAFT_FORM))
                .and_then(|f| f.texts.get("folder"))
                .map(|d| d.text.clone())
                .unwrap_or_default();
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().text_color(ui(0xffffff60)).child("Folder"))
                .child(field("folder", text, "/path/on/that/machine  (⏎ sets it)"))
        });
        // What it'll do; or why it can't yet.
        let note = match offer {
            _ if loading => "Asking its machine what it has…".to_owned(),
            None => "No agent is installed on this machine.".to_owned(),
            Some(o) if o.conversation == Some(true) => {
                format!("Write the first message below: ⏎ starts {} with it.", o.name)
            },
            Some(o) if o.terminal => {
                format!("{} opens in its terminal UI here: ⏎ opens it.", o.name)
            },
            Some(o) => format!("{} isn't installed here.", o.name),
        };
        let install = offer.filter(|o| o.conversation != Some(true) && !o.terminal).and_then(|o| {
            let command = o.install.clone()?;
            let name = o.name.clone();
            Some(
                div()
                    .id(SharedString::from(format!("draft-install-{pane}")))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(ui(0x8fb4ff66))
                    .text_color(ui(0x8fb4ffff))
                    .cursor_pointer()
                    .child(format!("Install {name}…"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.install_agent(pane, &name, &command, cx);
                        cx.stop_propagation();
                    })),
            )
        });
        let failures: Vec<String> = shown
            .items
            .iter()
            .filter_map(|(_, item)| match item {
                artty_core::conversation::Item::Notice { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .justify_center()
            .px(px(28.))
            .gap(px(12.))
            .child(div().text_size(fs(18.)).text_color(ui(0xffffffe0)).child("New session"))
            .child(div().flex().flex_wrap().items_start().gap(px(8.)).child(agents).child(project))
            .child(wheres)
            .children(typed_folder)
            .child(div().text_size(fs(12.5)).text_color(ui(0xffffff80)).child(note))
            .children(install)
            .children(failures.last().map(|text| {
                div().text_size(fs(12.5)).text_color(ui(0xf7768eff)).child(text.clone())
            }))
            .into_any_element()
    }

    /// The Mac's folder picker, for a draft on this machine.
    fn choose_draft_folder(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Start here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                if let Some(setup) = this.conversations.setups.get_mut(&pane) {
                    setup.folder = Some(path.display().to_string());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// A path typed for a draft's folder: set (Enter in its field).
    pub(super) fn set_typed_folder(&mut self, pane: PaneId) {
        let typed = self
            .conversations
            .forms
            .get_mut(&(pane, DRAFT_FORM))
            .and_then(|f| f.texts.remove("folder"))
            .map(|d| d.text.trim().to_owned())
            .filter(|t| !t.is_empty());
        if let (Some(typed), Some(setup)) = (typed, self.conversations.setups.get_mut(&pane)) {
            setup.folder = Some(typed);
        }
    }

    /// The agent installed, in a tab of its own (as the palette does): the
    /// command shown, run once asked.
    fn install_agent(&mut self, pane: PaneId, name: &str, command: &str, cx: &mut Context<Self>) {
        let Some(window) = self.window_on(ids::server_of(pane)) else { return };
        let argv = super::super::palette::install_argv(name, command);
        self.send(ClientMessage::NewTabRunning { window, workspace: None, argv }, cx);
        let _ = pane;
    }
}

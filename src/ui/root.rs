//! The root view: a full-height sidebar of machines, a page area with its own
//! toolbar and history, and an activity drawer that slides over from the right.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClickEvent, Context, DragMoveEvent, Entity, FocusHandle, Focusable, FontWeight, KeyBinding, Menu,
    MenuItem, MouseButton, ScrollHandle, SharedString, Subscription, SystemMenuType, Task, Window, actions, div, prelude::*,
};

use crate::ui::zoom::{points, px};
use super::dialogs::{AddDisplayDialog, MonitorPasswordDialog, PowerDialog, AddMachineDialog, ConfirmDialog, DialogEvent, InstallDialog, NewSessionDialog, NewWorkspaceDialog, RenameDialog, RenameTarget};
use super::terminal::TerminalView;
use super::format;
use super::input::{InputEvent, TextInput};
use super::kit::{self, Button, ButtonStyle, icon, spinner};
use super::settings::SettingsPage;
use super::theme::{ActiveTheme, Appearance, mono_font, Theme, ui_font};
use super::workspaces::WorkspaceUi;
use super::activity::{ActivityFilter, ActivityItem};
use crate::fleet::workspaces::{CreateWorkspace, WorkspaceIsolation};
use crate::fleet::Engine;
use crate::fleet::sessions::StartSession;
use crate::fleet::model::{Action, Machine, Runner, Snapshot};
use crate::ops::RunnerAction;

actions!(
    muxen,
    [
        CheckNow,
        SyncGitHub,
        ShowOverview,
        ShowJobs,
        ShowWorkspaces,
        ShowBoxes,
        ShowGithub,
        ShowUsage,
        ShowRun,
        ShowSchedules,
        GoToMachine1,
        GoToMachine2,
        GoToMachine3,
        GoToMachine4,
        GoToMachine5,
        GoToMachine6,
        GoToMachine7,
        GoToMachine8,
        GoToMachine9,
        OpenSettings,
        FocusFilter,
        GoBack,
        GoForward,
        ToggleActivity,
        ToggleSidebar,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        AddMachine,
        JoinShare,
        NewSession,
        SplitRight,
        SplitDown,
        NextPane,
        PreviousPane,
        ClosePane,
        ZoomPane,
        NextSession,
        PreviousSession,
        NextAgent,
        PreviousAgent,
        NextDesktop,
        PreviousDesktop,
        GoToSession1,
        GoToSession2,
        GoToSession3,
        GoToSession4,
        GoToSession5,
        GoToSession6,
        GoToSession7,
        GoToSession8,
        GoToSession9,
        RenameShown,
        EndSession,
        QuickOpen,
        CommandPalette,
        ShowAbout,
        SignInGitHub,
        GrantGitHubAccess,
        Dismiss,
        Quit,
        CheckForUpdates,
        ShowMainWindow,
        HideApp,
        HideOthers,
        ShowAll,
        Minimize,
        Zoom,
        OpenDocs,
        ShowShortcuts,
        ShowReleaseNotes,
        ReportProblem,
        AskQuestion,
        OpenGitHub
    ]
);

const WORKSPACE: &str = "Root";
pub(super) const SIDEBAR_DEFAULT: f32 = 256.;
/// Sessions listed under a machine before the rest fold behind "N more".
pub(super) const SIDEBAR_SESSIONS: usize = 5;
const SIDEBAR_MIN: f32 = 220.;
const SIDEBAR_MAX: f32 = 420.;
/// A window lower than this has no room for the sidebar's lists beside the rest of it.
const SIDEBAR_SHORT: f32 = 760.;
/// Utilization samples kept for the overview's pulse chart.
const PULSE_SAMPLES: usize = 64;
const PULSE_EVERY: Duration = Duration::from_secs(5);

/// The app's shortcuts, as the user has them (see shortcuts.rs), and the
/// few that don't change.
pub fn key_bindings(a: &Appearance) -> Vec<KeyBinding> {
    let mut keys = super::shortcuts::bindings(a);
    keys.extend(super::palette::key_bindings());
    // The Mac's own: hide and minimize (macOS adds Enter Full Screen itself).
    if cfg!(target_os = "macos") {
        keys.extend([
            KeyBinding::new("cmd-h", HideApp, None),
            KeyBinding::new("alt-cmd-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
        ]);
    }
    keys.extend([
        KeyBinding::new("secondary-q", Quit, None),
        KeyBinding::new("escape", Dismiss, Some(WORKSPACE)),
        // Not while typing in a text field (see input.rs), where "/" is a slash.
        KeyBinding::new("/", FocusFilter, Some("Root && !TextInput")),
    ]);
    keys
}

pub fn menus() -> Vec<Menu> {
    use super::input;
    let mut window_items = vec![MenuItem::action("Minimize", Minimize), MenuItem::action("Zoom", Zoom)];
    // A closed window comes back from the Dock, but not while an app's window
    // of ours still shows: the Dock has nothing to do then.
    if cfg!(target_os = "macos") {
        window_items.extend([MenuItem::separator(), MenuItem::action("Show Muxin", ShowMainWindow)]);
    }
    vec![
        Menu {
            name: "Muxin".into(),
            items: vec![
                MenuItem::action("About Muxin", ShowAbout),
                MenuItem::action("Check for Updates…", CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Muxin", HideApp),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action("Quit Muxin", Quit),
            ],
        },
        // Text fields' editing; a terminal copies and pastes by itself.
        Menu {
            name: "Edit".into(),
            items: vec![
                MenuItem::action("Cut", input::Cut),
                MenuItem::action("Copy", input::Copy),
                MenuItem::action("Paste", input::Paste),
                MenuItem::separator(),
                MenuItem::action("Select All", input::SelectAll),
            ],
        },
        Menu {
            name: "Machines".into(),
            items: vec![
                MenuItem::action("Check Machines", CheckNow),
                MenuItem::action("Sync GitHub", SyncGitHub),
                MenuItem::separator(),
                MenuItem::action("Add Machine…", AddMachine),
                MenuItem::action("New Session…", NewSession),
                MenuItem::separator(),
                MenuItem::action("Next Session", NextSession),
                MenuItem::action("Previous Session", PreviousSession),
                MenuItem::action("Next Agent", NextAgent),
                MenuItem::action("Previous Agent", PreviousAgent),
                MenuItem::action("Next Desktop", NextDesktop),
                MenuItem::action("Previous Desktop", PreviousDesktop),
                MenuItem::separator(),
                MenuItem::action("Zoom Pane", ZoomPane),
                MenuItem::action("Close Pane", ClosePane),
                MenuItem::separator(),
                MenuItem::action("Rename…", RenameShown),
                MenuItem::action("End Session…", EndSession),
                MenuItem::separator(),
                MenuItem::action("Join a Share…", JoinShare),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Go to…", QuickOpen),
                MenuItem::action("Command Palette…", CommandPalette),
                MenuItem::separator(),
                MenuItem::action("Overview", ShowOverview),
                MenuItem::action("Jobs", ShowJobs),
                MenuItem::action("Boxes", ShowBoxes),
                MenuItem::action("Workspaces", ShowWorkspaces),
                MenuItem::action("GitHub", ShowGithub),
                MenuItem::action("Usage", ShowUsage),
                MenuItem::action("Run on Machines", ShowRun),
                MenuItem::action("Schedules", ShowSchedules),
                MenuItem::action("Activity", ToggleActivity),
                MenuItem::separator(),
                MenuItem::action("Back", GoBack),
                MenuItem::action("Forward", GoForward),
                MenuItem::separator(),
                MenuItem::action("Show or Hide Sidebar", ToggleSidebar),
                MenuItem::separator(),
                MenuItem::action("Bigger Interface", ZoomIn),
                MenuItem::action("Smaller Interface", ZoomOut),
                MenuItem::action("Usual Size", ZoomReset),
            ],
        },
        Menu { name: "Window".into(), items: window_items },
        Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Muxin Docs", OpenDocs),
                MenuItem::action("Keyboard Shortcuts", ShowShortcuts),
                MenuItem::separator(),
                MenuItem::action("What’s New", ShowReleaseNotes),
                MenuItem::action("Report a Problem…", ReportProblem),
                MenuItem::action("Ask a Question…", AskQuestion),
                MenuItem::separator(),
                MenuItem::action("Muxin on GitHub", OpenGitHub),
            ],
        },
    ]
}

/// The menu's app-wide actions: they work in any of Muxin's windows.
pub fn bind_app_actions(cx: &mut App) {
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    cx.on_action(|_: &ShowMainWindow, cx| super::show_main_window(cx));
    fn on_window(cx: &mut App, f: impl FnOnce(&mut Window)) {
        if let Some(handle) = cx.active_window() {
            let _ = handle.update(cx, |_, window, _| f(window));
        }
    }
    cx.on_action(|_: &Minimize, cx| on_window(cx, |w| w.minimize_window()));
    cx.on_action(|_: &ZoomIn, cx| super::theme::step_zoom(cx, true));
    cx.on_action(|_: &ZoomOut, cx| super::theme::step_zoom(cx, false));
    cx.on_action(|_: &ZoomReset, cx| super::theme::set_zoom(cx, super::zoom::DEFAULT));
    cx.on_action(|_: &Zoom, cx| on_window(cx, |w| w.zoom_window()));
    const REPO: &str = "https://github.com/LumaryLabsLLC/muxin";
    cx.on_action(|_: &OpenDocs, cx| cx.open_url("https://muxin.dev/docs"));
    cx.on_action(|_: &ShowReleaseNotes, cx| cx.open_url(&format!("{REPO}/releases")));
    cx.on_action(|_: &ReportProblem, cx| cx.open_url(&format!("{REPO}/issues/new/choose")));
    cx.on_action(|_: &AskQuestion, cx| cx.open_url(&format!("{REPO}/discussions")));
    cx.on_action(|_: &OpenGitHub, cx| cx.open_url(REPO));
}

/// What a window that really closed (on Linux, see `ui::run`) comes back to.
/// Its terminals reattach, and splits come back on their own.
pub(super) struct Left {
    route: Route,
    back: Vec<Route>,
    forward: Vec<Route>,
    collapsed: HashSet<String>,
    pub(super) bounds: Option<gpui::WindowBounds>,
}

impl Left {
    /// For a new process (see `ui::start_afresh`): the page, if it's one that
    /// can be named, and the window's size.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn as_view(&self) -> Vec<String> {
        let page = match &self.route {
            Route::Session(id) => format!("session:{id}"),
            Route::Machine(id) => format!("machine:{id}"),
            _ => String::new(),
        };
        let size = self.bounds.map(|b| b.get_bounds().size).map(|s| format!("size:{}x{}", f32::from(s.width) as u32, f32::from(s.height) as u32));
        std::iter::once(page).chain(size).collect()
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Route {
    Overview,
    Jobs,
    Workspaces,
    Workspace(String),
    /// Tasks agents work on in containers of their own.
    Boxes,
    /// What needs you on GitHub.
    Github,
    GithubRepo(String),
    GithubItem(String, u64),
    /// What the agents used, and what it'd cost.
    Usage,
    /// One command on several machines.
    Run,
    /// Commands and agent sessions that run on machines at set times.
    Schedules,
    Activity,
    Machine(String),
    Runner(String),
    /// An agent session: "<machine-id>/<name>".
    Session(String),
    /// A machine's desktop, live.
    Desktop(String),
    /// A machine's logs, live.
    Logs(String),
    /// A machine's services and containers.
    Services(String),
    /// A session someone shared with you, joined here.
    Shared(String),
    Settings,
    About,
}

/// Drag payload for the sidebar's resize handle; renders nothing.
struct DraggedSidebar;

/// Drag payload for the divider between a terminal and a desktop.
pub(super) struct DraggedSplit;

impl Render for DraggedSplit {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Drag payload for a machine in the sidebar, dropped on another at its
/// level to take its place (fleet::order::Move::Onto).
#[derive(Clone)]
pub(super) struct DraggedMachine {
    id: String,
    /// The machine it's under: it moves only among the ones there.
    host: Option<String>,
    name: String,
}

impl Render for DraggedMachine {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(10.))
            .py(px(6.))
            .rounded(kit::corner(7.))
            .bg(theme.elevated)
            .border_1()
            .border_color(theme.border)
            .opacity(0.92)
            .text_size(px(12.5))
            .text_color(theme.text)
            .child(self.name.clone())
    }
}

impl Render for DraggedSidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

pub enum Modal {
    AddMachine(Entity<AddMachineDialog>),
    Install(Entity<InstallDialog>),
    Confirm(Entity<ConfirmDialog>),
    NewWorkspace(Entity<NewWorkspaceDialog>),
    NewSession(Entity<NewSessionDialog>),
    Licenses(Entity<super::about::LicensesDialog>),
    Copy(Entity<super::files::CopyDialog>),
    Cloud(Entity<super::cloud_dialog::CloudDialog>),
    Vm(Entity<super::vm_dialog::VmDialog>),
    Schedule(Entity<super::schedule_dialog::ScheduleDialog>),
    NewBox(Entity<super::box_dialog::BoxDialog>),
    Move(Entity<super::move_dialog::MoveDialog>),
    Rename(Entity<RenameDialog>),
    AddDisplay(Entity<AddDisplayDialog>),
    MonitorPassword(Entity<MonitorPasswordDialog>),
    Power(Entity<PowerDialog>),
    Share(Entity<super::share::ShareDialog>),
    Join(Entity<super::share::JoinDialog>),
    Snippet(Entity<super::snippets::SnippetDialog>),
    #[cfg(feature = "recipes")]
    Recipe(Entity<super::saved_recipes::RecipeDialog>),
}

pub struct Notice {
    pub text: SharedString,
    pub error: bool,
    pub at: Instant,
}

/// One point on the pulse chart.
#[derive(Clone, Copy)]
pub struct PulseSample {
    pub working: usize,
    pub online: usize,
}

/// This computer's clipboard as the shared clipboard last saw it.
#[derive(Default)]
struct ClipboardSeen {
    /// Its change number (see pasteboard_state; 0 on Linux).
    count: i64,
    /// Its text.
    text: String,
    /// Text from the machines written there last, until a copy made here
    /// goes out. Wayland takes it a moment later, which isn't a new copy.
    written: Option<String>,
}

pub struct Root {
    pub(super) engine: Arc<Engine>,
    pub(super) snapshot: Arc<Snapshot>,
    pub(super) focus: FocusHandle,
    pub(super) route: Route,
    back: Vec<Route>,
    forward: Vec<Route>,
    pub(super) filter: Entity<TextInput>,
    pub(super) collapsed: HashSet<String>,
    /// Machines whose runners the sidebar lists one by one (their line clicked).
    pub(super) runners_open: HashSet<String>,
    /// The Schedules page: every machine's schedules, the one open, and its runs.
    pub(super) schedules: super::github::Load<Vec<crate::fleet::schedules::MachineSchedules>>,
    pub(super) schedules_loading: bool,
    pub(super) schedule_open: Option<(String, String)>,
    pub(super) schedule_logs: HashMap<(String, String), super::github::Load<crate::fleet::schedules::ScheduleLog>>,
    pub(super) activity_filter: ActivityFilter,
    pub(super) activity_selected: Option<ActivityItem>,
    pub(super) activity_scroll: ScrollHandle,
    pub(super) activity_seen_len: usize,
    pub(super) modal: Option<Modal>,
    pub(super) settings: Option<Entity<SettingsPage>>,
    pub(super) notice: Option<Notice>,
    pub(super) page_scroll: ScrollHandle,
    /// The sidebar's machine list, to know whether more of it is below.
    machine_list_scroll: ScrollHandle,
    pub(super) pulse: VecDeque<PulseSample>,
    /// The overview lists every notice, not just the first few.
    pub(super) heads_up_open: bool,
    last_pulse: Option<Instant>,
    /// Width of the page area, for layouts that change with the window size.
    pub(super) content_width: f32,
    pub(super) sidebar_width: f32,
    /// How far the sidebar row being built is indented (a machine that runs
    /// on another sits under it), so its text fits.
    pub(super) sidebar_indent: std::cell::Cell<f32>,
    sidebar_resizing: bool,
    /// A machine dragged over another it can be dropped on (the dragged one,
    /// then that one): the sidebar draws a line where it will land.
    machine_drop: Option<(String, String)>,
    /// The sidebar is tucked away (the toolbar's button, ⌘B).
    pub(super) sidebar_hidden: bool,
    /// ⌘ is held down: shortcuts show next to what they do. `keys_soon` shows
    /// them after a moment, so a quick ⌘C doesn't flash them.
    pub(super) show_keys: bool,
    keys_soon: Option<Task<()>>,
    /// Terminals attached to agent sessions, kept while the app runs so
    /// switching pages doesn't drop them.
    pub(super) terminals: HashMap<String, Entity<TerminalView>>,
    /// Terminals not on screen, and how much output they had had when they
    /// went out of sight (see `pace_terminals`).
    pub(super) hidden_output: HashMap<String, u64>,
    /// Another session peeked at over the one shown (⌘-click its id there).
    pub(super) peek: Option<super::sessions::Peek>,
    /// Terminals whose connection dropped, being re-attached: tries so far,
    /// and whether one is on its way.
    pub(super) resuming: HashMap<String, (u32, bool)>,
    /// Machines whose sessions a page asked for before discovery finished.
    pub(super) sessions_requested: HashSet<String>,
    /// The GitHub page's data and selection.
    pub(super) gh: super::github::GithubUi,
    /// Open desktop views by machine id: the Desktop page's, or the one next to
    /// a session's terminal. Only what's on screen streams.
    desktops: std::collections::HashMap<String, Entity<super::desktop::DesktopView>>,
    /// Desktops in windows of their own, by machine: each is still listed
    /// under its machine in the sidebar, to bring its window forward (it's
    /// easily lost behind others, or on another screen).
    desktop_windows: Vec<(String, gpui::WindowHandle<super::desktop::DesktopWindow>)>,
    /// Sessions showing their machine's desktop beside the terminal.
    pub(super) split: HashSet<String>,
    /// Log viewers open, by machine (each an item in the sidebar while open).
    pub(super) logs: HashMap<String, Entity<super::logs::LogsView>>,
    /// Services pages open, by machine (each an item in the sidebar while open).
    pub(super) service_pages: HashMap<String, Entity<super::services::ServicesView>>,
    /// Terminals split into panes (see panes.rs); a session page shows the layout it's in.
    pub(super) panes: Vec<super::panes::Panes>,
    /// The pane of a split shown alone (⌘⇧↵), while it's the one on screen.
    pub(super) zoomed: Option<String>,
    /// The terminal's share of a split page, and whether its divider is being dragged.
    pub(super) split_ratio: f32,
    pub(super) split_resizing: bool,
    /// How git is set up on each machine (the machine page's Git card), and fixes in flight.
    pub(super) machine_git: std::collections::HashMap<String, super::github::Load<crate::api::GitSetupOut>>,
    pub(super) git_fixing: std::collections::HashSet<String>,
    /// The machine page's Components card (recipes.rs).
    #[cfg(feature = "recipes")]
    pub(super) recipes: super::recipes::Recipes,
    /// How each machine is reached (the machine page's Connection card), and changes in flight.
    pub(super) machine_conn: std::collections::HashMap<String, super::github::Load<crate::fleet::connection::Connection>>,
    pub(super) conn_changing: std::collections::HashSet<String>,
    /// What's listening on each machine (the machine page's Servers), the
    /// machines whose other ports are shown, and the field to open one by number.
    pub(super) machine_ports: std::collections::HashMap<String, super::github::Load<Vec<crate::fleet::ports::ListeningPort>>>,
    /// The Usage page: its period (days) and each machine's use, as last read.
    pub(super) usage_days: u32,
    pub(super) usage_data: Option<super::github::Load<super::usage::UsageData>>,
    pub(super) usage_at: Option<Instant>,
    /// The Run page: the command field, the machines picked (None: all
    /// online), the last command run and the ones before it.
    pub(super) run_input: Entity<TextInput>,
    pub(super) run_picked: Option<std::collections::HashSet<String>>,
    pub(super) run_last: Option<super::run::RunBatch>,
    pub(super) run_history: Vec<String>,
    /// The machine whose output is shown bigger.
    pub(super) run_expanded: Option<String>,
    pub(super) ports_more: std::collections::HashSet<String>,
    /// Machines whose page lists all their sessions (not just the first few).
    pub(super) sessions_more: std::collections::HashSet<String>,
    /// The Overview lists every agent session (not just the first few).
    pub(super) overview_agents_more: bool,
    /// Lists of workspaces shown in full (not just the first few): a
    /// machine's id for its page, "" for the Boxes page.
    pub(super) workspaces_more: std::collections::HashSet<String>,
    /// Machines whose page lists their hidden sessions too; and whose sidebar
    /// rows list all their sessions.
    pub(super) hidden_open: std::collections::HashSet<String>,
    pub(super) sidebar_more: std::collections::HashSet<String>,
    /// Each machine's GPUs (its page's GPU card), as last read.
    pub(super) machine_gpus: std::collections::HashMap<String, Vec<crate::fleet::procs::Gpu>>,
    /// Forwarded ports seen listening there (so one that stops can be closed here).
    pub(super) forward_seen: std::collections::HashSet<(String, u16)>,
    pub(super) port_input: Entity<TextInput>,
    /// Machines whose "can't reach it" card shows what ssh said.
    pub(super) offline_details: std::collections::HashSet<String>,
    /// The open right-click menu.
    pub(super) context_menu: Option<super::menu::ContextMenu>,
    /// Apps' windows on machines, for the Apps menu: None while they're being
    /// looked up, else the list or why there isn't one.
    pub(super) app_windows: std::collections::HashMap<String, Option<Result<Vec<crate::fleet::desktop::AppWindowInfo>, String>>>,
    /// ⌘P / ⇧⌘P, while it's open.
    pub(super) palette: Option<super::palette::Palette>,
    /// Focus the root on the next render (the focused terminal went away).
    refocus: bool,
    /// What had the keyboard before the palette or a dialog took it.
    focus_before: Option<FocusHandle>,
    /// The newest session notice already announced (None until the first snapshot).
    last_notice: Option<u64>,
    window_active: bool,
    pub(super) ws_ui: WorkspaceUi,
    pub(super) box_ui: super::boxes::BoxUi,
    /// Sessions being handed to another agent.
    pub(super) handing_off: std::collections::HashSet<String>,
    /// The demo's badge by the name (`badge:off` hides it, for screenshots).
    demo_badge: bool,
    /// This computer's clipboard as last seen (see watch_clipboard).
    clipboard_seen: ClipboardSeen,
    /// Sessions this app shares, and the guests already announced.
    pub(super) shares: Vec<crate::share::host::ShareView>,
    pub(super) knocks_seen: HashSet<(String, u64)>,
    /// Sessions others shared with you, joined here.
    pub(super) joined: Vec<super::share::JoinedShare>,
    pub(super) joined_count: u32,
    /// A share link opened with Muxin, for the Join dialog on the next render.
    pub(super) pending_join: Option<String>,
    /// The window's place and size, as last moved (see `Left`).
    bounds: Option<gpui::WindowBounds>,
    _tasks: Vec<Task<()>>,
    pub(super) _subscriptions: Vec<Subscription>,
}

impl Root {
    pub fn new(engine: Arc<Engine>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| TextInput::new(cx, "Search"));
        let mut subscriptions = vec![cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Changed => cx.notify(),
            InputEvent::Cancel => {
                this.filter.update(cx, |f, cx| f.set_text("", cx));
                window.focus(&this.focus);
            }
            InputEvent::Submit => {
                // Enter opens the first match.
                if let Some(target) = this.first_filter_match(cx) {
                    this.navigate(target, window, cx);
                }
            }
        })];
        subscriptions.push(cx.observe_window_appearance(window, |_, window, cx| {
            super::theme::apply(window, cx);
            cx.notify();
        }));

        // Snapshots arrive from the engine's tokio runtime over a watch channel.
        let mut rx = engine.subscribe();
        let snapshot = rx.borrow_and_update().clone();
        let updates = cx.spawn(async move |this, cx| {
            while rx.changed().await.is_ok() {
                let next = rx.borrow_and_update().clone();
                if this.update(cx, |this, cx| this.apply_snapshot(next, cx)).is_err() {
                    break;
                }
            }
        });
        // Relative times ("2m ago", running job timers) tick once a second.
        // The shared clipboard: what's copied here goes to the machines, what's
        // copied there lands here (see fleet::clipboard).
        let clipboard_out = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(400)).await;
                if this.update(cx, |this, cx| this.watch_clipboard(cx)).is_err() {
                    break;
                }
            }
        });
        let mut copied_there = crate::fleet::clipboard::subscribe();
        let clipboard_in = cx.spawn(async move |this, cx| {
            loop {
                match copied_there.recv().await {
                    Ok(text) => {
                        if this.update(cx, |this, cx| this.paste_copied_there(text, cx)).is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
        });
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.notice.as_ref().is_some_and(|n| n.at.elapsed() > Duration::from_secs(6)) {
                        this.notice = None;
                    }
                    this.record_pulse();
                    cx.notify()
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        // The window really closing, on Linux: what it comes back to, and shares
        // end (nobody could let a guest in).
        subscriptions.push(cx.observe_window_bounds(window, |this, window, _| this.bounds = Some(window.window_bounds())));
        subscriptions.push(cx.on_release(|this: &mut Root, _| {
            crate::share::host::stop_all();
            let left = Left { route: this.route.clone(), back: std::mem::take(&mut this.back), forward: std::mem::take(&mut this.forward), collapsed: std::mem::take(&mut this.collapsed), bounds: this.bounds };
            *super::left_as_it_was().lock().unwrap() = Some(left);
        }));

        // The machine page's "Open a port": a number, then Return.
        let port_input = cx.new(|cx| TextInput::new(cx, "Port, e.g. 3000"));
        subscriptions.push(cx.subscribe_in(&port_input, window, |this, input, e: &InputEvent, _, cx| {
            if *e != InputEvent::Submit {
                return;
            }
            let text = input.read(cx).text().trim().trim_start_matches(':').to_string();
            let Route::Machine(machine) = this.route.clone() else { return };
            match text.parse::<u16>() {
                Ok(port) if port > 0 => {
                    input.update(cx, |i, cx| i.set_text("", cx));
                    this.open_port(&machine, port, None, true, cx);
                }
                _ => this.notify_user(format!("\"{text}\" isn't a port number."), true, cx),
            }
        }));
        // The editors' own icons, for the menu of editors (made once, off the main thread).
        std::thread::spawn(crate::fleet::editor::warm_icons);
        // The Run page's command: Return runs it.
        let run_input = cx.new(|cx| TextInput::new(cx, "A command, e.g. df -h /").mono());
        subscriptions.push(cx.subscribe_in(&run_input, window, |this, _, e: &InputEvent, _, cx| {
            if *e == InputEvent::Submit {
                this.start_run(cx);
            }
        }));
        // Recent commands, from before a restart (not in the demo).
        let run_history = if engine.is_demo() { Vec::new() } else { crate::config::read_recent(&engine.paths().recent_commands) };
        let mut ws = Root {
            engine,
            snapshot,
            focus: cx.focus_handle(),
            route: Route::Overview,
            back: Vec::new(),
            forward: Vec::new(),
            filter,
            collapsed: cx.global::<super::theme::Appearance>().folded_machines.iter().cloned().collect(),
            runners_open: HashSet::new(),
            schedules: super::github::Load::Loading,
            schedules_loading: false,
            schedule_open: None,
            schedule_logs: HashMap::new(),
            activity_filter: ActivityFilter::default(),
            activity_selected: None,
            activity_scroll: ScrollHandle::new(),
            activity_seen_len: 0,
            modal: None,
            settings: None,
            notice: None,
            page_scroll: ScrollHandle::new(),
            machine_list_scroll: ScrollHandle::new(),
            pulse: VecDeque::with_capacity(PULSE_SAMPLES),
            heads_up_open: false,
            last_pulse: None,
            content_width: 1000.,
            sidebar_width: cx.global::<super::theme::Appearance>().sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX),
            sidebar_indent: std::cell::Cell::new(0.),
            sidebar_resizing: false,
            machine_drop: None,
            sidebar_hidden: cx.global::<super::theme::Appearance>().sidebar_hidden,
            show_keys: false,
            keys_soon: None,
            terminals: HashMap::new(),
            hidden_output: HashMap::new(),
            peek: None,
            resuming: HashMap::new(),
            sessions_requested: HashSet::new(),
            gh: Default::default(),
            desktops: Default::default(),
            desktop_windows: Vec::new(),
            split: Default::default(),
            logs: HashMap::new(),
            service_pages: HashMap::new(),
            panes: cx.global::<super::theme::Appearance>().panes.iter().filter_map(|t| super::panes::Panes::decode(t)).filter(|p| p.ids().len() > 1).collect(),
            zoomed: None,
            split_ratio: cx.global::<super::theme::Appearance>().split_ratio.clamp(0.2, 0.8),
            split_resizing: false,
            machine_git: Default::default(),
            git_fixing: Default::default(),
            #[cfg(feature = "recipes")]
            recipes: Default::default(),
            machine_conn: Default::default(),
            conn_changing: Default::default(),
            machine_ports: Default::default(),
            usage_days: 7,
            usage_data: None,
            usage_at: None,
            ports_more: Default::default(),
            sessions_more: Default::default(),
            overview_agents_more: false,
            workspaces_more: Default::default(),
            hidden_open: Default::default(),
            sidebar_more: Default::default(),
            machine_gpus: Default::default(),
            forward_seen: Default::default(),
            port_input,
            run_input,
            run_picked: None,
            run_last: None,
            run_history,
            run_expanded: None,
            offline_details: Default::default(),
            last_notice: None,
            refocus: false,
            focus_before: None,
            context_menu: None,
            app_windows: Default::default(),
            palette: None,
            window_active: false,
            ws_ui: WorkspaceUi::default(),
            box_ui: super::boxes::BoxUi::default(),
            handing_off: Default::default(),
            demo_badge: true,
            clipboard_seen: ClipboardSeen { count: super::pasteboard_state().map(|s| s.0).unwrap_or(0), ..Default::default() },
            shares: Vec::new(),
            knocks_seen: HashSet::new(),
            joined: Vec::new(),
            joined_count: 0,
            pending_join: None,
            bounds: None,
            _tasks: vec![updates, ticker, clipboard_out, clipboard_in],
            _subscriptions: subscriptions,
        };
        ws.record_pulse();
        ws.restore_forwards(cx);
        // Servers starting and stopping: forwards whose server stopped close,
        // and the machine page shown keeps its Servers current.
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(8)).await;
                if this.update(cx, |this, cx| this.watch_servers(cx)).is_err() {
                    break;
                }
            }
        });
        ws._tasks.push(watch);
        // Shares: guests knocking, coming and going.
        let mut shares = crate::share::host::subscribe();
        let sharing = cx.spawn(async move |this, cx| {
            while shares.changed().await.is_ok() {
                if this.update(cx, |this, cx| this.shares_changed(cx)).is_err() {
                    break;
                }
            }
        });
        ws._tasks.push(sharing);
        ws
    }

    /// The window comes back after really closing (see `ui::run`).
    pub(super) fn go_back_to(&mut self, left: Left, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(left.route, window, cx);
        (self.back, self.forward, self.collapsed) = (left.back, left.forward, left.collapsed);
    }

    /// The window closed but stays alive (on a Mac, or on Windows with the tray;
    /// see `ui::hide_main_window`). Machine checks, links and forwards go on, and
    /// sessions stay attached.
    pub(super) fn window_hidden(&mut self, cx: &mut Context<Self>) {
        // Rendering has stopped, so this wouldn't be noticed: notices for the
        // session that was showing stay unread now.
        self.window_active = false;
        (self.show_keys, self.keys_soon) = (false, None);
        // Nobody can see these, and a machine would go on capturing its screen.
        for view in self.all_desktops() {
            view.update(cx, |view, _| view.pause());
        }
        // Nobody could let a guest in or see who's there.
        crate::share::host::stop_all();
    }

    /// The window is back (see `ui::show_main_window`).
    pub(super) fn window_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for view in self.all_desktops() {
            view.update(cx, |view, cx| view.resume(window, cx));
        }
        cx.notify();
    }

    /// The desktops of this window: machines', and ones shared with you.
    fn all_desktops(&self) -> Vec<Entity<super::desktop::DesktopView>> {
        self.desktops.values().chain(self.joined.iter().filter_map(|j| j.desktop.as_ref())).cloned().collect()
    }

    fn apply_snapshot(&mut self, snapshot: Arc<Snapshot>, cx: &mut Context<Self>) {
        // Keep the activity log pinned to the bottom while output streams in.
        let selected = self.selected_operation_id_in(&snapshot);
        let len = selected.and_then(|id| snapshot.operations.iter().find(|o| o.id == id)).map(|o| o.log.len()).unwrap_or(0);
        if len != self.activity_seen_len {
            self.activity_seen_len = len;
            self.activity_scroll.scroll_to_bottom();
        }
        self.announce_notices(&snapshot);
        // Terminals of sessions that ended go away (one without the agent stops with its terminal).
        self.terminals.retain(|id, _| snapshot.sessions.iter().any(|s| &s.id == id));
        // A session that ended may have changed git or the GitHub CLI there (the
        // sign-in terminal does): the machine's Git card looks again when shown.
        for s in self.snapshot.sessions.iter().filter(|s| !snapshot.sessions.iter().any(|n| n.id == s.id)) {
            self.machine_git.remove(&s.machine_id);
        }
        // Looking at a session that just closed: back to its machine (a box's: the boxes).
        if let Route::Session(id) = self.route.clone() {
            let gone = !snapshot.sessions.iter().any(|s| s.id == id) && self.snapshot.sessions.iter().any(|s| s.id == id);
            if gone {
                // In a split: the pane next to it.
                let next = self.panes.iter().find(|p| p.contains(&id)).and_then(|p| p.ids().into_iter().find(|x| *x != id && snapshot.sessions.iter().any(|s| s.id == *x)).map(str::to_string));
                let of_box = self.snapshot.sessions.iter().find(|s| s.id == id).and_then(|s| s.box_id.clone());
                match (next, of_box) {
                    (Some(next), _) => self.route = Route::Session(next),
                    (None, Some(b)) => match snapshot.boxes.iter().find(|x| x.id == b) {
                        // A shell in a box that's still running: back to its agent.
                        Some(b) if b.state != "paused" && b.session_id.as_ref().is_some_and(|s| *s != id) => self.route = Route::Session(b.session_id.clone().unwrap_or_default()),
                        // It paused (quiet, or its agent quit).
                        Some(b) if b.state == "paused" => {
                            let name = b.name.clone();
                            self.show(Route::Boxes, cx);
                            self.notify_user(format!("{name} paused. Resume it to pick up where it left off."), false, cx);
                        }
                        _ => self.show(Route::Boxes, cx),
                    },
                    (None, None) => self.show(Route::Machine(id.split('/').next().unwrap_or_default().to_string()), cx),
                }
                self.refocus = true;
            }
        }
        self.prune_panes(&snapshot, cx);
        // Favorites of machines that are gone (removed, destroyed) go too. Not
        // while the list is empty: that's before config.toml has been read.
        let favorites = &cx.global::<super::theme::Appearance>().favorite_machines;
        if !snapshot.machines.is_empty() && favorites.iter().any(|f| !snapshot.machines.iter().any(|m| &m.id == f)) {
            let ids: Vec<String> = snapshot.machines.iter().map(|m| m.id.clone()).collect();
            super::theme::remember(cx, |a| a.favorite_machines.retain(|f| ids.contains(f)));
        }
        self.snapshot = snapshot;
        cx.notify();
    }

    /// Session notices show as colored dots in the sidebar until the session is
    /// opened; one for the session you're looking at counts as read right away.
    fn announce_notices(&mut self, snapshot: &Snapshot) {
        let newest = snapshot.notifications.first().map(|n| n.id).unwrap_or(0);
        let seen = self.last_notice.unwrap_or(newest);
        for n in snapshot.notifications.iter().filter(|n| n.id > seen) {
            if self.window_active && self.route == Route::Session(n.session_id.clone()) {
                self.engine.ack_session(&n.session_id);
            }
        }
        self.last_notice = Some(newest.max(seen));
    }

    fn record_pulse(&mut self) {
        if self.last_pulse.is_some_and(|t| t.elapsed() < PULSE_EVERY) {
            return;
        }
        self.last_pulse = Some(Instant::now());
        let c = &self.snapshot.counts;
        if self.pulse.len() == PULSE_SAMPLES {
            self.pulse.pop_front();
        }
        self.pulse.push_back(PulseSample { working: c.working, online: c.working + c.idle });
    }

    // -----------------------------------------------------------------------
    // Navigation

    pub(super) fn navigate(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        self.show(route, cx);
        self.on_route_changed(window, cx);
    }

    /// Navigation that doesn't need the window (the settings page is created on first render).
    pub(super) fn show(&mut self, route: Route, cx: &mut Context<Self>) {
        if route == self.route {
            return;
        }
        // A session in a desktop app (Claude's) opens there.
        if let Route::Session(id) = &route
            && let Some(s) = self.snapshot.sessions.iter().find(|s| &s.id == id && s.app.is_some()).cloned()
        {
            self.open_in_app(&s, cx);
            return;
        }
        let previous = std::mem::replace(&mut self.route, route);
        self.back.push(previous);
        self.forward.clear();
        self.page_scroll = ScrollHandle::new();
        cx.notify();
    }

    /// Opens a session that runs in a desktop app in that app: here, or on its
    /// machine (then its desktop shows here, with the app in front).
    pub(super) fn open_in_app(&mut self, s: &crate::fleet::sessions::SessionInfo, cx: &mut Context<Self>) {
        let Some(link) = s.app_link() else { return };
        self.engine.ack_session(&s.id);
        let Some(m) = self.snapshot.machines.iter().find(|m| m.id == s.machine_id).cloned() else { return };
        if m.local {
            cx.open_url(&link);
            return;
        }
        let command = if m.platform.starts_with("windows") { format!("Start-Process '{link}'") } else if m.platform.starts_with("darwin") { format!("open '{link}'") } else { format!("xdg-open '{link}'") };
        if let Err(e) = self.engine.run_command(&m.id, &command, std::time::Duration::from_secs(20)) {
            self.notify_user(e, true, cx);
            return;
        }
        if super::format::has_desktop(&m) {
            self.show(Route::Desktop(m.id.clone()), cx);
        } else {
            self.notify_user(format!("Opened it in Claude on {}.", m.name), false, cx);
        }
    }

    /// Shows an operation's live output on the Activity page.
    pub(super) fn show_operation(&mut self, op: u64, cx: &mut Context<Self>) {
        self.activity_filter = ActivityFilter::All;
        self.activity_selected = Some(ActivityItem::Op(op));
        self.activity_seen_len = usize::MAX;
        self.show(Route::Activity, cx);
    }

    pub(super) fn on_route_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route == Route::Settings && self.settings.is_none() {
            let engine = self.engine.clone();
            self.settings = Some(cx.new(|cx| SettingsPage::new(engine, window, cx)));
        }
        // Leaving Settings while it waits for a shortcut's keys: stop waiting.
        if self.route != Route::Settings {
            if let Some(page) = &self.settings {
                page.update(cx, |p, cx| p.stop_recording(cx));
            }
        }
        // A machine's page: what's listening there, fresh (keeping what was shown meanwhile).
        if let Route::Machine(id) = self.route.clone()
            && self.machine_ports.contains_key(&id)
        {
            self.load_machine_ports(&id, cx);
        }
        // And its GPUs, each visit.
        if let Route::Machine(id) = self.route.clone() {
            self.load_machine_gpus(&id, cx);
        }
        // A desktop streams only while it's shown: its page, or beside a session.
        let showing = match &self.route {
            Route::Desktop(id) => Some(id.clone()),
            Route::Session(sid) if self.page_split(sid).is_some() => sid.split('/').next().map(str::to_string),
            _ => None,
        };
        // Desktops in the sidebar keep streaming, so going back is instant.
        if let Route::Desktop(id) = self.route.clone() {
            self.pin_desktop(&id, cx);
        }
        let pinned = cx.global::<super::theme::Appearance>().desktops.clone();
        self.desktops.retain(|id, _| Some(id) == showing.as_ref() || pinned.contains(id));
        if let (Some(id), Route::Session(_)) = (&showing, &self.route) {
            if !self.desktops.contains_key(id) {
                let (engine, mid) = (self.engine.clone(), id.clone());
                let view = cx.new(|cx| super::desktop::DesktopView::new(engine, mid, window, cx));
                self.desktops.insert(id.clone(), view);
            }
        }
        // The ones not on this page send no pictures meanwhile. (A desktop in
        // a window of its own is another view, and goes on.)
        for (id, view) in &self.desktops {
            let hidden = Some(id) != showing.as_ref();
            view.update(cx, |view, _| view.set_hidden(hidden));
        }
        // A session page types into its terminal, a desktop into the machine;
        // other pages take keys at the root.
        match self.route.clone() {
            Route::Session(id) => self.open_terminal(&id, window, cx),
            Route::Desktop(id) => {
                let engine = self.engine.clone();
                let view = self.desktops.entry(id.clone()).or_insert_with(|| cx.new(|cx| super::desktop::DesktopView::new(engine, id, window, cx))).clone();
                window.focus(&view.focus_handle(cx));
            }
            Route::Logs(id) => {
                let view = self.logs_view(&id, window, cx);
                window.focus(&view.focus_handle(cx));
            }
            Route::Services(id) => {
                if !self.service_pages.contains_key(&id) {
                    let engine = self.engine.clone();
                    let view = cx.new(|cx| super::services::ServicesView::new(engine, id.clone(), window, cx));
                    // Its Logs buttons: that log in the machine's log viewer.
                    let machine = id.clone();
                    let sub = cx.subscribe_in(&view, window, move |this, _, e: &super::services::ServicesEvent, window, cx| match e {
                        super::services::ServicesEvent::Editor(path, at) => this.pick_editor(&machine, path, *at, cx),
                        // A Compose service's port: open here, in the browser.
                        super::services::ServicesEvent::Port(port) => this.open_port(&machine, *port, None, true, cx),
                        super::services::ServicesEvent::Logs(source) => {
                            let logs = this.logs_view(&machine, window, cx);
                            logs.update(cx, |v, cx| v.show_source(source.clone(), window, cx));
                            this.navigate(Route::Logs(machine.clone()), window, cx);
                        }
                        // A container's shell, an editor on a compose file: a terminal session.
                        super::services::ServicesEvent::Terminal { cwd, command, title } => {
                            let req = crate::fleet::sessions::StartSession {
                                machine_id: machine.clone(),
                                agent: "shell".into(),
                                cwd: cwd.clone(),
                                title: Some(title.clone()),
                                command: Some(command.clone()),
                                ..Default::default()
                            };
                            this.start_session(req, window, cx);
                        }
                    });
                    self._subscriptions.push(sub);
                    self.service_pages.insert(id.clone(), view);
                }
                window.focus(&self.service_pages[&id].focus_handle(cx));
            }
            Route::Run => window.focus(&self.run_input.read(cx).focus_handle(cx)),
            // Fresh each time it's opened.
            Route::Schedules => {
                self.load_schedules(cx);
                window.focus(&self.focus)
            }
            _ => window.focus(&self.focus),
        }
        self.page_scroll = ScrollHandle::new();
        cx.notify();
    }

    /// Opens a view by name; see `--view` in main.rs.
    pub fn open_view(&mut self, view: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (kind, arg) = view.split_once(':').unwrap_or((view, ""));
        match kind {
            "jobs" => self.navigate(Route::Jobs, window, cx),
            "usage" => self.navigate(Route::Usage, window, cx),
            // "schedules", or "schedules:<machine>/<id>" with that one's runs open.
            "schedules" => {
                self.navigate(Route::Schedules, window, cx);
                if let Some((m, id)) = arg.split_once('/') {
                    self.schedule_open = Some((m.to_string(), id.to_string()));
                    self.open_schedule_log(m, id, cx);
                }
            }
            // "schedule" or "schedule:<machine>": the New schedule dialog.
            "schedule" => self.show_schedule_dialog((!arg.is_empty()).then(|| arg.to_string()), window, cx),
            "run-big" => self.run_expanded = Some(arg.to_string()),
            // The menu of editors, for "<machine>@<folder>".
            "editors" => {
                let (machine, path) = arg.split_once('@').unwrap_or((arg, "~"));
                self.open_menu(super::menu::MenuTarget::Editors { machine: machine.into(), path: path.into() }, gpui::point(px(700.), px(150.)), cx);
            }
            "run" => {
                self.navigate(Route::Run, window, cx);
                if !arg.is_empty() {
                    let text = arg.to_string();
                    self.run_input.update(cx, |i, cx| i.set_text(text, cx));
                    // The demo runs it too (made-up output), once its machines are checked.
                    if self.engine.demo_world().is_some() {
                        let task = cx.spawn(async move |this, cx| {
                            for _ in 0..100 {
                                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                                let ready = this.update(cx, |this, _| this.snapshot.machines.iter().all(|m| m.is_down() || m.probe.is_some())).unwrap_or(true);
                                if ready {
                                    break;
                                }
                            }
                            let _ = this.update(cx, |this, cx| this.start_run(cx));
                        });
                        self.track(task);
                    }
                }
            }
            "workspaces" => self.navigate(Route::Workspaces, window, cx),
            "boxes" => self.navigate(Route::Boxes, window, cx),
            "new-box" => self.show_box_dialog(Default::default(), window, cx),
            "workspace" => self.navigate(Route::Workspace(arg.into()), window, cx),
            "new-workspace" => {
                self.show_new_workspace(None, window, cx);
                if arg == "docker" {
                    if let Some(Modal::NewWorkspace(d)) = &self.modal {
                        d.update(cx, |d, cx| d.set_docker(true, cx));
                    }
                }
            }
            "confirm-remove" => {
                if let Some(r) = self.snapshot.runners.iter().find(|r| r.id == arg).cloned() {
                    self.confirm_remove_runner(&r, window, cx);
                }
            }
            "size" | "display" | "tray" => {}
            "session" => self.navigate(Route::Session(arg.into()), window, cx),
            // "new-session:<machine>", or "new-session:<machine>@<folder>".
            "new-session" => match arg.split_once('@') {
                Some((m, folder)) => self.show_new_session_prefilled(Some(m.to_string()), Some(folder.to_string()), Default::default(), window, cx),
                None => self.show_new_session(Some(arg.to_string()).filter(|a| !a.is_empty()), window, cx),
            },
            // An issue or pull request handed to an agent: "fix:owner/name#12", in a new
            // workspace "fix-ws:...", or an issue in a box "fix-box:...".
            "fix" | "fix-ws" | "fix-box" => {
                if let Some((repo, n)) = arg.split_once('#') {
                    let how = match kind {
                        "fix-ws" => super::github::Handoff::Workspace,
                        "fix-box" => super::github::Handoff::Box,
                        _ => super::github::Handoff::Session,
                    };
                    self.gh_item_to_agent(repo.to_string(), n.parse().unwrap_or(0), how, window, cx);
                }
            }
            "sidebar" if arg == "hidden" => {
                self.sidebar_hidden = true;
                cx.notify();
            }
            "sidebar" => {
                if let Ok(w) = arg.parse::<f32>() {
                    self.sidebar_width = w.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                    cx.notify();
                }
            }
            "activity-filter" => {
                self.activity_filter = match arg {
                    "failed" => ActivityFilter::Failed,
                    "operations" => ActivityFilter::Operations,
                    "agents" => ActivityFilter::Agents,
                    _ => ActivityFilter::All,
                };
                self.show(Route::Activity, cx);
            }
            // "settings:<tab>", and "settings:icons" (Appearance, scrolled to the icon styles).
            // A session action's prompt being changed: "edit-prompt:review" (for screenshots).
            "edit-prompt" => {
                self.open_settings_tab(super::settings::SettingsTab::Prompts, window, cx);
                if let Some(p) = self.settings.clone() {
                    p.update(cx, |p, cx| p.edit_prompt_id(arg, window, cx));
                }
            }
            "settings" => {
                use super::settings::SettingsTab;
                let tab = match arg {
                    "appearance" | "icons" => SettingsTab::Appearance,
                    "terminal" => SettingsTab::Terminal,
                    "github" => SettingsTab::GitHub,
                    "cloud" => SettingsTab::Cloud,
                    "prompts" => SettingsTab::Prompts,
                    "keyboard" => SettingsTab::Keyboard,
                    _ => SettingsTab::General,
                };
                self.open_settings_tab(tab, window, cx);
                if arg == "icons" {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(400)).await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some(p) = &this.settings {
                                p.read(cx).scroll.scroll_to_bottom();
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
            }
            // Shortcuts shown, as while ⌘ is held (for screenshots).
            "keys" => {
                self.show_keys = true;
                cx.notify();
            }
            "machine" => self.navigate(Route::Machine(arg.into()), window, cx),
            "runner" => self.navigate(Route::Runner(arg.into()), window, cx),
            "install" => {
                self.navigate(Route::Machine(arg.into()), window, cx);
                self.show_install_dialog(arg, window, cx);
            }
            "add-machine" => self.show_add_machine(window, cx),
            "add-display" => self.show_add_display(arg.into(), window, cx),
            // "rename:<machine-id>", and "rename-session:<session-id>" (the first session without one).
            "rename" => self.show_rename(RenameTarget::Machine(arg.into()), window, cx),
            "rename-session" => {
                let id = if arg.is_empty() { self.snapshot.sessions.first().map(|x| x.id.clone()) } else { Some(arg.to_string()) };
                if let Some(id) = id {
                    self.show_rename(RenameTarget::Session(id), window, cx)
                }
            }
            "menu" => self.open_menu(super::menu::MenuTarget::Machine(arg.into()), gpui::point(px(260.), px(160.)), cx),
            // A session's Actions menu, under its header's button (for screenshots).
            "session-actions" => self.open_menu(super::menu::MenuTarget::SessionActions(arg.into()), gpui::point(px(1080.), px(120.)), cx),
            // Without the demo's badge (for screenshots).
            "badge" if arg == "off" => self.demo_badge = false,
            // A session's Hand off menu, under its button; "move:<session>@<machine>" the Move dialog (for screenshots).
            "handoff" => self.open_menu(super::menu::MenuTarget::Handoff(arg.into()), gpui::point(px(1190.), px(120.)), cx),
            "move" => {
                if let Some((session, machine)) = arg.split_once('@') {
                    self.show_move_dialog(session, machine.to_string(), window, cx);
                }
            }
            "runner-menu" => self.open_menu(super::menu::MenuTarget::Runner(arg.into()), gpui::point(px(200.), px(560.)), cx),
            "favorite" => self.set_favorite_machine(arg, true, cx),
            // The palette with this text typed: "palette:" (places), "palette:>set" (commands).
            "palette" => self.open_palette_with(arg, window, cx),
            // A saved recipe: "save-recipe:Agent CLIs=claude+codex".
            #[cfg(feature = "recipes")]
            "save-recipe" => self.save_recipe_view(arg, cx),
            "themes" => {
                self.open_palette(true, window, cx);
                self.choose_theme(cx);
            }
            "cloud" => self.show_cloud_dialog(window, cx),
            // "vm" or "vm:<host>": the New VM dialog.
            "vm" => self.show_vm_dialog((!arg.is_empty()).then(|| arg.to_string()), window, cx),
            // An icon style ("icons:tiles"), for screenshots.
            "icons" => super::theme::update_appearance(window, cx, |a, _| a.icon_style = arg.into()),
            // The first queued job's menu.
            "job-menu" => {
                if let Some(id) = self.snapshot.jobs.queued.first().map(|j| j.id) {
                    self.open_menu(super::menu::MenuTarget::Job(id), gpui::point(px(900.), px(150.)), cx)
                }
            }
            // "copy:<from>", or "copy:<from>[@<folder>]><to>:<file>+<file>" with files picked (for screenshots).
            "copy" => match arg.split_once('>') {
                Some((from, rest)) => {
                    let (from, from_dir) = from.split_once('@').unwrap_or((from, "~"));
                    let (to, files) = rest.split_once(':').unwrap_or((rest, ""));
                    let selected = files.split('+').filter(|f| !f.is_empty()).map(String::from).collect();
                    let start = super::files::CopyStart { from: from.into(), from_dir: from_dir.into(), selected, to: to.into(), to_dir: "~".into() };
                    self.show_copy_files(None, Some(start), window, cx)
                }
                None => self.show_copy_files(Some(arg.to_string()).filter(|a| !a.is_empty()), None, window, cx),
            },
            "logs" => {
                self.navigate(Route::Runner(arg.into()), window, cx);
                // Give the first machine check a moment, so the runner's folder is known.
                let runner = arg.to_string();
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_secs(3)).await;
                    let _ = this.update(cx, |this, cx| this.runner_action(&runner, RunnerAction::Logs, cx));
                });
                self._tasks.push(task);
            }
            "activity" => self.show(Route::Activity, cx),
            "about" => self.navigate(Route::About, window, cx),
            // A share link, in the Join dialog.
            "join" => {
                self.show_join((!arg.is_empty()).then(|| arg.to_string()), window, cx);
            }
            // A share link, joined right away (for screenshots).
            "join-go" => {
                let dialog = self.show_join(Some(arg.to_string()), window, cx);
                dialog.update(cx, |d, cx| d.join(cx));
            }
            // The Share dialog for a session.
            "share" => self.show_share(arg, window, cx),
            // "mouse:18000:down:left:700:480": a mouse event for this window, that
            // many milliseconds from now (ui/mouse_hook.rs). For checking what the
            // desktop view sends a machine without a hand on the mouse:
            // scripts/check-desktop-buttons.sh.
            #[cfg(target_os = "macos")]
            "mouse" => match super::mouse_hook::Step::parse(arg) {
                Some(step) => cx
                    .spawn(async move |_, cx| {
                        cx.background_executor().timer(step.after).await;
                        step.post();
                    })
                    .detach(),
                None => tracing::warn!("mouse: {arg:?} isn't <ms>:<down|up|move|drag>:<left|ctrl>:<x>:<y>"),
            },
            // "desktop:<machine>", or "desktop:<machine>@<display>" for one of its
            // displays ("…@<display>@<ms>": that many milliseconds from now, to
            // go from one to another as its picker does).
            "desktop" => match arg.split_once('@') {
                Some((machine, rest)) => match rest.split_once('@') {
                    Some((display, ms)) => {
                        let (machine, display, wait) = (machine.to_string(), display.to_string(), Duration::from_millis(ms.parse().unwrap_or(0)));
                        let task = cx.spawn_in(window, async move |this, cx| {
                            cx.background_executor().timer(wait).await;
                            let _ = this.update_in(cx, |this, window, cx| this.show_display(machine, Some(display), window, cx));
                        });
                        self._tasks.push(task);
                    }
                    None => self.show_display(machine.into(), Some(rest.into()), window, cx),
                },
                None => self.navigate(Route::Desktop(arg.into()), window, cx),
            },
            // "desktop-fit:<machine>@<ms>": Fit on that machine's open desktop,
            // that many milliseconds from now, as its toolbar's Fit does (for
            // checking it without a click).
            "desktop-fit" => {
                let (machine, ms) = arg.split_once('@').unwrap_or((arg, "0"));
                let (machine, wait) = (machine.to_string(), Duration::from_millis(ms.parse().unwrap_or(0)));
                let task = cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        if let Some(view) = this.desktops.get(&machine).cloned() {
                            view.update(cx, |v, cx| v.toggle_fit(window, cx));
                        }
                    });
                });
                self._tasks.push(task);
            }
            // "desktop-menu:<machine>@<ms>": the monitor's menu (resolution and
            // scale) on that machine's open desktop, that many milliseconds
            // from now, as its toolbar's button opens it (for screenshots).
            "desktop-menu" => {
                let (machine, ms) = arg.split_once('@').unwrap_or((arg, "0"));
                let (machine, wait) = (machine.to_string(), Duration::from_millis(ms.parse().unwrap_or(0)));
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(view) = this.desktops.get(&machine).cloned() {
                            view.update(cx, |v, cx| v.toggle_monitor_menu(gpui::point(px(700.), px(70.)), cx));
                        }
                    });
                });
                self._tasks.push(task);
            }
            "desktop-window" => self.open_desktop_window(arg, None, window, cx),
            // Sessions split into panes: "panes:r(<id>+d(<id>+<id>))" (`+` for
            // the layout's commas, which separate views).
            "panes" => {
                if let Some(layout) = super::panes::Panes::decode(&arg.replace('+', ",")).filter(|p| p.ids().len() > 1) {
                    let first = layout.ids()[0].to_string();
                    self.panes.retain(|p| !layout.ids().iter().any(|id| p.contains(id)));
                    self.panes.push(layout);
                    let saved: Vec<String> = self.panes.iter().map(super::panes::Panes::encode).collect();
                    super::theme::remember(cx, |a| a.panes = saved);
                    self.navigate(Route::Session(first), window, cx);
                }
            }
            // "machine-logs:<machine>", or "machine-logs:<machine>@compose/<project>" for that log.
            "machine-logs" => {
                let (machine, what) = arg.split_once('@').unwrap_or((arg, ""));
                self.navigate(Route::Logs(machine.into()), window, cx);
                if let Some(project) = what.strip_prefix("compose/") {
                    let source = crate::fleet::logs::LogSource { kind: "compose".into(), target: project.into(), name: project.into(), project: Some(project.into()), ..Default::default() };
                    let view = self.logs_view(machine, window, cx);
                    view.update(cx, |v, cx| v.show_source(source, window, cx));
                }
            }
            // "machine-services:<machine>" or "machine-services:<machine>@<tab>".
            "machine-services" => {
                let (machine, tab) = arg.split_once('@').unwrap_or((arg, ""));
                self.navigate(Route::Services(machine.into()), window, cx);
                if let Some(view) = self.service_pages.get(machine).cloned() {
                    view.update(cx, |v, cx| v.show_tab(tab, window, cx));
                }
            }
            // The session shown, split: a new shell beside it or below it.
            // (once the session is known: sessions are found over the network).
            "split-right" | "split-down" => {
                let down = kind == "split-down";
                let task = cx.spawn_in(window, async move |this, cx| {
                    for _ in 0..100 {
                        let known = this
                            .update(cx, |this, _| matches!(&this.route, Route::Session(id) if this.snapshot.sessions.iter().any(|s| &s.id == id)))
                            .unwrap_or(false);
                        if known {
                            let _ = this.update_in(cx, |this, window, cx| this.split_session(down, window, cx));
                            return;
                        }
                        cx.background_executor().timer(std::time::Duration::from_millis(200)).await;
                    }
                });
                self.track(task);
            }
            // A session with its machine's desktop beside the terminal.
            "split" => {
                self.split.insert(arg.to_string());
                self.navigate(Route::Session(arg.into()), window, cx);
            }
            "github" => match arg.split_once('#') {
                Some((repo, n)) => self.navigate(Route::GithubItem(repo.into(), n.parse().unwrap_or(0)), window, cx),
                None if !arg.is_empty() => self.navigate(Route::GithubRepo(arg.into()), window, cx),
                None => self.navigate(Route::Github, window, cx),
            },
            "bottom" => {
                self.page_scroll.scroll_to_bottom();
                if let (Route::Settings, Some(page)) = (&self.route, &self.settings) {
                    page.read(cx).scroll.scroll_to_bottom();
                }
            }
            // "forward:<machine>:<port>": that port of the machine open here (no browser).
            "forward" => {
                if let Some((machine, port)) = arg.rsplit_once(':')
                    && let Ok(port) = port.parse::<u16>()
                {
                    self.open_port(machine, port, None, false, cx);
                }
            }
            "zoom" => super::theme::set_zoom(cx, arg.parse().unwrap_or(super::zoom::DEFAULT)),
            "theme" => {
                let id = arg.to_string();
                if let Some(p) = super::themes::find(&id) {
                    let dark = p.dark;
                    super::theme::update_appearance(window, cx, |a, _| {
                        if dark { a.dark = id.clone() } else { a.light = id.clone() }
                        a.mode = if dark { super::theme::Mode::Dark } else { super::theme::Mode::Light };
                    });
                }
            }
            _ => tracing::warn!("unknown view {view:?}"),
        }
    }

    /// Lets a background UI task finish on its own. They only hold a weak handle
    /// to this view, so a closed window just makes them no-ops.
    pub(super) fn track(&mut self, task: Task<()>) {
        task.detach();
    }

    pub(super) fn notify_user(&mut self, text: impl Into<SharedString>, error: bool, cx: &mut Context<Self>) {
        self.notice = Some(Notice { text: text.into(), error, at: Instant::now() });
        cx.notify();
    }

    /// Runs a `gh auth ...` fix (from a hint) where the login in use lives.
    fn run_gh_fix(&mut self, args: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !args.starts_with("auth ") || args.chars().any(|c| ";&|`$<>\n'\"\\".contains(c)) {
            return;
        }
        match self.gh_login_machine() {
            Some(id) => self.gh_cli_run(&id, args, "GitHub access", window, cx),
            None => self.notify_user(format!("Run `gh {args}` in a terminal."), true, cx),
        }
    }

    /// Settings, with the field to watch an organization ready to type in.
    fn open_github_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_tab(super::settings::SettingsTab::GitHub, window, cx);
        if let Some(s) = &self.settings {
            s.read(cx).focus_add(window, cx);
        }
    }

    /// Settings, on one of its tabs.
    pub(super) fn open_settings_tab(&mut self, tab: super::settings::SettingsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Route::Settings, window, cx);
        if let Some(s) = &self.settings {
            s.update(cx, |s, cx| s.show_tab(tab, cx));
        }
    }

    pub(super) fn run_attention_action(&mut self, action: &Action, window: &mut Window, cx: &mut Context<Self>) {
        match action.kind.as_str() {
            "settings" if action.target.as_deref() == Some("github") => self.open_github_settings(window, cx),
            "settings" => self.navigate(Route::Settings, window, cx),
            "gh-sign-in" => window.dispatch_action(Box::new(SignInGitHub), cx),
            "gh-command" => {
                if let Some(args) = action.target.clone() {
                    self.run_gh_fix(&args, window, cx)
                }
            }
            "check" => self.engine.trigger_check(action.target.clone()),
            "machine" => {
                if let Some(t) = &action.target {
                    self.navigate(Route::Machine(t.clone()), window, cx)
                }
            }
            "runner" => {
                if let Some(t) = &action.target {
                    self.navigate(Route::Runner(t.clone()), window, cx)
                }
            }
            "queue" => self.navigate(Route::Jobs, window, cx),
            "link" => {
                if let Some(t) = &action.target {
                    cx.open_url(t)
                }
            }
            "direct" => {
                if let Some(t) = action.target.clone() {
                    self.set_machine_direct(&t, true, cx)
                }
            }
            _ => {}
        }
    }

    /// Keeps a machine on ssh: no more suggestions to connect to it directly.
    pub(super) fn keep_ssh(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        if let Err(e) = self.engine.keep_ssh(machine_id) {
            self.notify_user(e, true, cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Commands shared by pages

    pub(super) fn show_install_dialog(&mut self, machine_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_install_dialog_with(machine_id, &[], window, cx);
    }

    /// The Install dialog with extra labels filled in (for a job that needs them).
    pub(super) fn show_install_dialog_with(&mut self, machine_id: &str, labels: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let snapshot = self.snapshot.clone();
        let machine_id = machine_id.to_string();
        let labels = labels.join(", ");
        let dialog = cx.new(|cx| {
            let d = InstallDialog::new(engine, snapshot, machine_id, window, cx);
            if !labels.is_empty() {
                d.set_labels(labels, cx);
            }
            d
        });
        self.show_modal(Modal::Install(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// The Copy files dialog. Without a start: from this computer to `machine`
    /// (or the other way round when `machine` is this computer).
    pub(super) fn show_copy_files(&mut self, machine: Option<String>, start: Option<super::files::CopyStart>, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.snapshot;
        let local = s.machines.iter().find(|m| m.local).map(|m| m.id.clone());
        let start = start.or_else(|| {
            let target = machine.clone().or_else(|| s.machines.iter().find(|m| !m.local && !m.host.is_empty()).map(|m| m.id.clone()))?;
            let (from, to) = match &local {
                Some(l) if *l == target => (l.clone(), s.machines.iter().find(|m| !m.local && !m.host.is_empty()).map(|m| m.id.clone()).unwrap_or_else(|| l.clone())),
                Some(l) => (l.clone(), target),
                None => (target.clone(), target),
            };
            Some(super::files::CopyStart { from, from_dir: "~".into(), selected: Vec::new(), to, to_dir: "~".into() })
        });
        let Some(start) = start else {
            self.notify_user("Add a machine first.", true, cx);
            return;
        };
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| super::files::CopyDialog::new(engine, start, window, cx));
        self.show_modal(Modal::Copy(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Files dropped from the Finder on a machine: copy them there.
    pub(super) fn copy_dropped(&mut self, machine_id: &str, paths: &[std::path::PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let Some(local) = self.snapshot.machines.iter().find(|m| m.local).map(|m| m.id.clone()) else {
            self.notify_user("Add this computer to Muxin (host \"local\") to copy files from it.", true, cx);
            return;
        };
        let Some(dir) = paths.first().and_then(|p| p.parent()).map(|p| p.display().to_string()) else { return };
        // Things from one folder at a time (the Finder drops them that way).
        let selected: Vec<String> = paths
            .iter()
            .filter(|p| p.parent().map(|d| d.display().to_string()) == Some(dir.clone()))
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        let start = super::files::CopyStart { from: local, from_dir: dir, selected, to: machine_id.to_string(), to_dir: "~".into() };
        self.show_copy_files(None, Some(start), window, cx);
    }

    /// Offers what was just copied on this computer to the machines sharing
    /// the clipboard (not a password manager's copies). Whether something
    /// new was copied here since the last look, text or not.
    fn watch_clipboard(&mut self, cx: &mut Context<Self>) -> bool {
        if self.engine.is_demo() || !self.engine.settings().share_clipboard {
            return false;
        }
        // Wayland says what's on the clipboard only to the program with the
        // keyboard: with no Muxin window focused, GPUI reads an old copy.
        if cx.compositor_name() == "Wayland" && cx.active_window().is_none() {
            return false;
        }
        // Without a change counter (Linux), the text is compared; a password
        // manager's copies can't be told apart there (see pasteboard_state).
        let state = super::pasteboard_state();
        if let Some((count, private)) = state {
            if count == self.clipboard_seen.count {
                return false;
            }
            // A copy made here: a write from the machines is counted as soon
            // as it's made (see paste_copied_there).
            self.clipboard_seen.count = count;
            self.clipboard_seen.written = None;
            if private {
                return true;
            }
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return state.is_some() };
        // Copied again while reading: that copy is looked at next time.
        if let Some((count, _)) = state
            && super::pasteboard_state().map(|s| s.0) != Some(count)
        {
            return true;
        }
        let seen = &mut self.clipboard_seen;
        if text == seen.text {
            return false;
        }
        // What was written from the machines, set a moment later (Wayland).
        if seen.written.as_ref() == Some(&text) {
            seen.text = text;
            seen.written = None;
            return false;
        }
        crate::fleet::clipboard::local_changed(&text);
        seen.text = text;
        seen.written = None;
        true
    }

    /// Puts text copied on a machine on this computer's clipboard: not when
    /// a newer copy was made here (that one goes to the machines instead),
    /// nor when it's there already. Then notes what the clipboard really
    /// holds, which isn't always the text: Wayland ignores the write while no
    /// Muxin window has focus, and the old text still there isn't a new copy
    /// to offer the machines (#20).
    fn paste_copied_there(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.engine.settings().share_clipboard || self.watch_clipboard(cx) {
            return;
        }
        let holds = |cx: &Context<Self>| cx.read_from_clipboard().and_then(|item| item.text());
        if holds(cx).as_ref() != Some(&text) {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
        }
        self.clipboard_seen = ClipboardSeen { count: super::pasteboard_state().map(|s| s.0).unwrap_or(0), text: holds(cx).unwrap_or_default(), written: Some(text) };
    }

    /// Powers a cloud machine on or off.
    /// Wakes a machine: one that's asleep through its agent, else with the
    /// Wake on LAN signal (from here and its network's machines).
    pub(super) fn wake_machine(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        let (engine, id) = (self.engine.clone(), machine_id.to_string());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.wake(&id).await }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| match result {
                Ok(woke) => this.notify_user(woke.message, false, cx),
                Err(e) => this.notify_user(e, true, cx),
            });
        });
        self.track(task);
    }

    /// A machine's GPUs, for its page (none: no GPU card).
    pub(super) fn load_machine_gpus(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        let Some(m) = self.snapshot.machines.iter().find(|m| m.id == machine_id) else { return };
        if m.is_down() || m.host.is_empty() {
            return;
        }
        let (engine, id) = (self.engine.clone(), machine_id.to_string());
        let job = engine.runtime().spawn({
            let (engine, id) = (engine.clone(), id.clone());
            async move { engine.gpus(&id).await }
        });
        let task = cx.spawn(async move |this, cx| {
            if let Ok(Ok(gpus)) = job.await {
                let _ = this.update(cx, |this, cx| {
                    this.machine_gpus.insert(id, gpus);
                    cx.notify();
                });
            }
        });
        self.track(task);
    }

    /// Opens a machine's folder in the editor chosen in Settings (over ssh).
    /// Opens a machine's folder in an editor here (by id; "" for the one chosen in Settings).
    pub(super) fn open_in_editor(&mut self, machine_id: &str, path: &str, editor: &str, cx: &mut Context<Self>) {
        let (engine, machine, path, editor) = (self.engine.clone(), machine_id.to_string(), path.to_string(), editor.to_string());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.open_in_editor(&machine, &path, &editor).await }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| match result {
                Ok(name) => this.notify_user(format!("Opening it in {name}…"), false, cx),
                Err(e) => this.notify_user(e, true, cx),
            });
        });
        self.track(task);
    }

    /// Opens a machine's own remote desktop (RDP, VNC) in this computer's app for it.
    pub(super) fn open_remote_desktop(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        let (engine, machine) = (self.engine.clone(), machine_id.to_string());
        let name = self.snapshot.machines.iter().find(|m| m.id == machine).map(|m| m.name.clone()).unwrap_or_else(|| machine.clone());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.open_remote_desktop(&machine, None).await }
        });
        let task = cx.spawn(async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| match result {
                Ok(r) => this.notify_user(r.summary(&name), false, cx),
                Err(e) => this.notify_user(e, true, cx),
            });
        });
        self.track(task);
    }

    /// Connects to a machine again, or disconnects from it (its sessions go on there).
    pub(super) fn set_machine_connected(&mut self, machine_id: &str, connected: bool, cx: &mut Context<Self>) {
        if let Err(e) = self.engine.set_connected(machine_id, connected) {
            self.notify_user(e, true, cx);
        }
    }

    pub(super) fn cloud_power(&mut self, machine_id: &str, on: bool, cx: &mut Context<Self>) {
        match self.engine.cloud_power(machine_id, on) {
            Ok(op) => self.show_operation(op, cx),
            Err(e) => self.notify_user(e, true, cx),
        }
    }

    /// New schedule, on `machine` when given.
    pub(super) fn show_schedule_dialog(&mut self, machine: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| super::schedule_dialog::ScheduleDialog::new(engine, machine, window, cx));
        self.show_modal(Modal::Schedule(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// New VM, on `host` when given (else the best machine for it).
    pub(super) fn show_vm_dialog(&mut self, host: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| super::vm_dialog::VmDialog::new(engine, host, window, cx));
        self.show_modal(Modal::Vm(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// New cloud machine (a DigitalOcean droplet).
    pub(super) fn show_cloud_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| super::cloud_dialog::CloudDialog::new(engine, window, cx));
        self.show_modal(Modal::Cloud(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Asks for a new virtual monitor's name and size.
    pub(super) fn show_add_display(&mut self, machine: String, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| AddDisplayDialog::new(engine, machine, window, cx));
        self.show_modal(Modal::AddDisplay(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Shows one of a machine's displays (None: its default one) on the desktop page.
    pub(super) fn show_display(&mut self, machine: String, display: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.pin_desktop(&machine, cx);
        // Not open yet: open on that display from the start.
        if !self.desktops.contains_key(&machine) {
            let (engine, id, shown) = (self.engine.clone(), machine.clone(), display.clone());
            let view = cx.new(|cx| super::desktop::DesktopView::showing(engine, id, shown, window, cx));
            self.desktops.insert(machine.clone(), view);
        }
        self.navigate(Route::Desktop(machine.clone()), window, cx);
        if let Some(view) = self.desktops.get(&machine).cloned() {
            view.update(cx, |v, cx| v.set_display(display, window, cx));
        }
        cx.notify();
    }

    /// Sets a monitor's size or scale, through its desktop view when one is
    /// open (it follows the new size).
    pub(super) fn set_display(&mut self, machine: String, display: String, size: Option<(u32, u32)>, scale: Option<f64>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.desktops.get(&machine).cloned() {
            view.update(cx, |v, cx| v.change_display(display, size, scale, window, cx));
            return;
        }
        let engine = self.engine.clone();
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.set_display(&machine, &display, size, scale).await }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Err(e)) = job.await {
                let _ = this.update(cx, |this, cx| this.notify_user(e, true, cx));
            }
        });
        self.track(task);
    }

    /// Removes a virtual monitor; the desktop goes back to the default display.
    pub(super) fn remove_display(&mut self, machine: String, display: String, window: &mut Window, cx: &mut Context<Self>) {
        let (machine_for_dialog, display_for_dialog) = (machine.clone(), display.clone());
        // A fitted screen given its own size back by hand: Fit is off for it
        // (it isn't fitted again when its desktop next shows).
        let fitted = self.snapshot.machines.iter().find(|m| m.id == machine).and_then(|m| m.displays.iter().find(|d| d.id == display && d.fit)).map(|d| d.name.clone());
        if let Some(screen) = fitted {
            super::desktop::forget_fit(&machine, &screen, cx);
        }
        if let Some(view) = self.desktops.get(&machine).cloned() {
            view.update(cx, |v, cx| v.set_display(None, window, cx));
        }
        let engine = self.engine.clone();
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.remove_display(&machine, &display).await }
        });
        let task = cx.spawn_in(window, async move |this, cx| match job.await {
            // The machine asks for the password (sudo, on Linux).
            Ok(Err(crate::fleet::desktop::AddDisplayError::NeedsPassword(why))) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    let engine = this.engine.clone();
                    let dialog = cx.new(|cx| MonitorPasswordDialog::new(engine, machine_for_dialog, display_for_dialog, Some(why), window, cx));
                    this.show_modal(Modal::MonitorPassword(dialog.clone()), window, cx);
                    this._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
                });
            }
            Ok(Err(e)) => {
                let _ = this.update(cx, |this, cx| this.notify_user(e.to_string(), true, cx));
            }
            _ => {}
        });
        self.track(task);
    }

    /// A diagnostic's button (`DiagnosticAction::kind`).
    pub(super) fn run_diagnostic_action(&mut self, kind: &str, code: &str, machine: &str, runner: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        match (kind, runner) {
            ("ignore_warning", _) => self.set_warning_ignored(machine, code, true, cx),
            ("runner_update", Some(r)) => self.runner_action(r, RunnerAction::Update, cx),
            ("runner_start", Some(r)) => self.runner_action(r, RunnerAction::Start, cx),
            ("runner_restart", Some(r)) => self.runner_action(r, RunnerAction::Restart, cx),
            ("runner_logs", Some(r)) => self.runner_action(r, RunnerAction::Logs, cx),
            ("runner_install", _) => self.show_install_dialog(machine, window, cx),
            ("machine_restart", _) => self.show_os_power(machine.to_string(), crate::ops::OsPower::Restart, window, cx),
            ("open_services", _) => self.navigate(Route::Services(machine.to_string()), window, cx),
            ("open_processes", _) => {
                self.navigate(Route::Services(machine.to_string()), window, cx);
                if let Some(view) = self.service_pages.get(machine).cloned() {
                    view.update(cx, |v, cx| v.show_tab("processes", window, cx));
                }
            }
            ("open_files", _) => self.show_copy_files(Some(machine.to_string()), None, window, cx),
            ("open_settings", _) => self.open_settings_tab(super::settings::SettingsTab::GitHub, window, cx),
            _ => {}
        }
    }

    /// Gives a machine its own icon or color, or Muxin's again (see
    /// Engine::set_machine_look).
    pub(super) fn set_machine_look(&mut self, machine: &str, icon: Option<Option<&str>>, color: Option<Option<&str>>, cx: &mut Context<Self>) {
        if let Err(e) = self.engine.set_machine_look(machine, icon, color) {
            self.notify_user(e, true, cx);
        }
        cx.notify();
    }

    /// Stops showing a machine's warning (by its code), or shows it again.
    pub(super) fn set_warning_ignored(&mut self, machine: &str, code: &str, ignored: bool, cx: &mut Context<Self>) {
        match self.engine.set_warning_ignored(machine, code, ignored) {
            Ok(()) if ignored => {
                let name = self.snapshot.machines.iter().find(|m| m.id == machine).map_or(machine.to_string(), |m| m.name.clone());
                let what = crate::fleet::build::warning_name(code).to_lowercase();
                self.notify_user(format!("{name} won't warn about {what} anymore. Its page can turn it back on."), false, cx);
            }
            Ok(()) => {}
            Err(e) => self.notify_user(e, true, cx),
        }
        cx.notify();
    }

    /// Asks before a machine shuts down or restarts.
    pub(super) fn show_os_power(&mut self, machine: String, action: crate::ops::OsPower, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| PowerDialog::new(engine, machine, action, window, cx));
        self.show_modal(Modal::Power(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Asks for a machine's or a session's new name.
    pub(super) fn show_rename(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.snapshot;
        let machine_name = |id: &str| s.machines.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.to_string());
        let (current, machine) = match &target {
            RenameTarget::Machine(id) => (machine_name(id), machine_name(id)),
            RenameTarget::Session(id) => match s.sessions.iter().find(|x| &x.id == id) {
                Some(x) => (x.title.clone(), machine_name(&x.machine_id)),
                None => return,
            },
            RenameTarget::Display(machine, display) => {
                let name = s.machines.iter().find(|m| &m.id == machine).and_then(|m| m.displays.iter().find(|d| &d.id == display)).map(|d| d.name.clone());
                match name {
                    Some(n) => (n, machine_name(machine)),
                    None => return,
                }
            }
        };
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| RenameDialog::new(engine, target, current, machine, window, cx));
        self.show_modal(Modal::Rename(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    pub(super) fn show_add_machine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| AddMachineDialog::new(engine, window, cx));
        self.show_modal(Modal::AddMachine(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    pub(super) fn confirm_remove_runner(&mut self, runner: &Runner, window: &mut Window, cx: &mut Context<Self>) {
        let on_machine = runner.local.is_some();
        let detail = match (&runner.machine_id, on_machine) {
            (Some(_), true) => format!(
                "{} will be stopped, its service uninstalled, and it will be deregistered from GitHub and removed from config.toml.",
                runner.name
            ),
            _ => format!("{} will be deregistered from GitHub.", runner.name),
        };
        let runner_id = runner.id.clone();
        let dialog = cx.new(|cx| {
            ConfirmDialog::new(
                format!("Remove {}?", runner.name),
                detail,
                "Remove runner",
                on_machine.then_some("Also delete the runner folder"),
                move |delete_files, engine| engine.runner_action(&runner_id, RunnerAction::Remove { delete_files }).map(Some),
                self.engine.clone(),
                window,
                cx,
            )
        });
        self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    pub(super) fn confirm_remove_machine(&mut self, machine: &Machine, window: &mut Window, cx: &mut Context<Self>) {
        let machine_id = machine.id.clone();
        // A VM Muxin made goes with its container and disk.
        if let Some(vm) = &machine.vm {
            let host = machine.parent.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| vm.host.clone());
            let detail = format!("Its container {} and its disk on {host} are deleted, and it leaves Muxin. Copy out anything you want to keep first.", vm.container);
            let dialog = cx.new(|cx| ConfirmDialog::new(format!("Destroy {}?", machine.name), detail, "Destroy", None, move |_, engine| engine.vm_destroy(&machine_id).map(Some), self.engine.clone(), window, cx));
            self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
            self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
            return;
        }
        // A cloud machine goes with its droplet.
        if let Some(c) = &machine.cloud {
            let detail = format!(
                "Its droplet and everything on it are deleted, and it leaves Muxin. Push your work first. It has cost about ${:.2} so far.",
                c.cost_so_far
            );
            let dialog = cx.new(|cx| {
                ConfirmDialog::new(
                    format!("Destroy {}?", machine.name),
                    detail,
                    "Destroy",
                    None,
                    move |_, engine| engine.cloud_destroy(&machine_id).map(Some),
                    self.engine.clone(),
                    window,
                    cx,
                )
            });
            self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
            self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
            return;
        }
        // A paired machine's agent forgets this app (see Engine::remove_machine).
        let detail = if crate::fleet::direct::paired(&machine.id).is_some() {
            "It's taken out of config.toml and stops taking direct connections from this app. Its runners stay registered."
        } else {
            "It's taken out of config.toml. Nothing on the machine changes, and its runners stay registered."
        };
        let dialog = cx.new(|cx| {
            ConfirmDialog::new(
                format!("Remove {} from Muxin?", machine.name),
                detail.into(),
                "Remove machine",
                None,
                move |_, engine| engine.remove_machine(&machine_id).map(|_| None),
                self.engine.clone(),
                window,
                cx,
            )
        });
        self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    pub(super) fn show_new_workspace(&mut self, machine: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.engine.clone();
        let dialog = cx.new(|cx| NewWorkspaceDialog::new(engine, machine, window, cx));
        self.show_modal(Modal::NewWorkspace(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Creates a workspace in the background; opens it when ready.
    fn create_workspace(&mut self, req: CreateWorkspace, iso: WorkspaceIsolation, window: &mut Window, cx: &mut Context<Self>) {
        // Its setup shows up on the Activity page as the newest operation.
        self.activity_filter = ActivityFilter::All;
        self.activity_selected = None;
        self.show(Route::Activity, cx);
        let engine = self.engine.clone();
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.create_workspace_with(req, iso).await }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(ws) => this.navigate(Route::Workspace(ws.id), window, cx),
                Err(e) => this.notify_user(e, true, cx),
            });
        });
        self.track(task);
    }

    /// Sets up a workspace (its clone shows on the Activity page), then starts
    /// the session in its folder and opens it.
    fn start_in_workspace(&mut self, req: CreateWorkspace, session: StartSession, window: &mut Window, cx: &mut Context<Self>) {
        self.activity_filter = ActivityFilter::All;
        self.activity_selected = None;
        self.show(Route::Activity, cx);
        let machine = self.snapshot.machines.iter().find(|m| m.id == session.machine_id).map(|m| m.name.clone()).unwrap_or_default();
        self.notify_user(format!("Setting up a workspace on {machine}; the session starts when it's ready."), false, cx);
        let engine = self.engine.clone();
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.create_workspace_with(req, WorkspaceIsolation::default()).await }
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(ws) => this.start_session(StartSession { cwd: ws.path, ..session }, window, cx),
                Err(e) => this.notify_user(format!("Couldn't set up the workspace: {e}"), true, cx),
            });
        });
        self.track(task);
    }

    /// Makes a VM, then (a workspace in it and) the session there, once it's ready.
    fn start_in_new_vm(&mut self, vm: crate::ops::vm::VmCreate, workspace: Option<CreateWorkspace>, session: StartSession, window: &mut Window, cx: &mut Context<Self>) {
        let (name, host) = (vm.name.clone(), vm.host.clone().unwrap_or_default());
        let op = match self.engine.vm_create(vm) {
            Ok(op) => op,
            Err(e) => return self.notify_user(e, true, cx),
        };
        self.show_operation(op, cx);
        let host = self.snapshot.machines.iter().find(|m| m.id == host).map(|m| m.name.clone()).unwrap_or(host);
        self.notify_user(format!("Making {name} on {host}; the session starts when it's ready."), false, cx);
        let task = cx.spawn_in(window, async move |this, cx| {
            // Until the operation is done, one way or the other.
            let status = loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(s) = this.update(cx, |this, _| this.engine.current().operations.iter().find(|o| o.id == op).map(|o| (o.status.clone(), o.error.clone()))) else { return };
                match s {
                    Some((st, _)) if st == "running" => continue,
                    Some((st, e)) => break (st, e),
                    None => break ("failed".to_string(), Some("The operation went missing.".into())),
                }
            };
            let _ = this.update_in(cx, |this, window, cx| match status {
                (st, _) if st == "succeeded" => match workspace {
                    Some(ws) => this.start_in_workspace(ws, session, window, cx),
                    None => this.start_session(session, window, cx),
                },
                (_, e) => this.notify_user(format!("Couldn't make {name}: {}", e.unwrap_or_default()), true, cx),
            });
        });
        self.track(task);
    }

    pub(super) fn confirm_destroy_workspace(&mut self, id: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let wid = id.to_string();
        // Sessions working in its folder end with it.
        let sessions: Vec<String> = match self.snapshot.workspaces.iter().find(|w| w.id == id) {
            Some(w) => self
                .snapshot
                .sessions
                .iter()
                .filter(|s| s.machine_id == w.machine_id && (s.cwd == w.path || s.cwd.starts_with(&format!("{}/", w.path))))
                .map(|s| s.id.clone())
                .collect(),
            None => Vec::new(),
        };
        let mut text = match sessions.len() {
            0 => "Background commands it started are stopped and its folder is deleted from the machine.".to_string(),
            1 => "The session working in it ends, background commands it started are stopped, and its folder is deleted from the machine.".to_string(),
            n => format!("The {n} sessions working in it end, background commands it started are stopped, and its folder is deleted from the machine."),
        };
        // A worktree: its branch, and the commits on it, stay in the checkout.
        if let Some(w) = self.snapshot.workspaces.iter().find(|w| w.id == id && w.worktree_of.is_some()) {
            let branch = w.branch.clone().or_else(|| w.git.as_ref().map(|g| g.branch.clone())).unwrap_or_else(|| "its branch".into());
            text.push_str(&format!(" It's a worktree: its branch ({branch}) stays in {}, with any commits on it.", w.worktree_of.clone().unwrap_or_default()));
        }
        let dialog = cx.new(|cx| {
            ConfirmDialog::new(
                format!("Delete {name}?"),
                text,
                "Delete workspace",
                Some("Keep the files on the machine"),
                move |keep_files, engine| {
                    let engine = engine.clone();
                    let (wid, sessions) = (wid.clone(), sessions.clone());
                    // Runs as an operation; progress and errors show in Activity.
                    engine.runtime().clone().spawn(async move {
                        for s in &sessions {
                            let _ = engine.control_session(s, crate::fleet::sessions::Control::Stop).await;
                        }
                        if let Err(e) = engine.destroy_workspace(&wid, keep_files).await {
                            tracing::warn!("destroying {wid}: {e}");
                        }
                    });
                    Ok(None)
                },
                self.engine.clone(),
                window,
                cx,
            )
        });
        self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    /// Asks before cancelling a job's workflow run (GitHub cancels whole runs).
    pub(super) fn confirm_cancel_run(&mut self, job_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let s = &self.snapshot;
        let Some(job) = s.jobs.queued.iter().chain(s.jobs.running.iter()).find(|j| j.id == job_id).cloned() else { return };
        let dialog = cx.new(|cx| {
            ConfirmDialog::new(
                format!("Cancel this {} run?", job.workflow),
                format!("Every unfinished job in it stops, not just “{}”. You can re-run it on GitHub.", job.name),
                "Cancel run",
                None,
                move |_, engine| engine.cancel_run(job_id).map(Some),
                self.engine.clone(),
                window,
                cx,
            )
        });
        self.show_modal(Modal::Confirm(dialog.clone()), window, cx);
        self._subscriptions.push(cx.subscribe_in(&dialog, window, Self::on_dialog_event));
    }

    pub(super) fn runner_action(&mut self, runner_id: &str, action: RunnerAction, cx: &mut Context<Self>) {
        match self.engine.runner_action(runner_id, action) {
            Ok(op) => self.show_operation(op, cx),
            Err(e) => self.notify_user(e, true, cx),
        }
    }

    pub(super) fn show_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match &modal {
            Modal::AddMachine(d) => d.read(cx).first_focus(cx),
            Modal::Install(d) => d.read(cx).first_focus(cx),
            Modal::Confirm(d) => d.focus_handle(cx),
            Modal::NewWorkspace(d) => d.read(cx).first_focus(cx),
            Modal::NewSession(d) => d.read(cx).first_focus(cx),
            Modal::Copy(d) => d.read(cx).first_focus(cx),
            Modal::Cloud(d) => d.read(cx).first_focus(cx),
            Modal::Vm(d) => d.read(cx).first_focus(cx),
            Modal::Schedule(d) => d.read(cx).first_focus(cx),
            Modal::NewBox(d) => d.read(cx).first_focus(cx),
            Modal::Move(d) => d.read(cx).first_focus(cx),
            Modal::Rename(d) => d.read(cx).first_focus(cx),
            Modal::AddDisplay(d) => d.read(cx).first_focus(cx),
            Modal::MonitorPassword(d) => d.read(cx).first_focus(cx),
            Modal::Power(d) => d.read(cx).first_focus(cx),
            Modal::Share(d) => d.read(cx).first_focus(cx),
            Modal::Join(d) => d.read(cx).first_focus(cx),
            Modal::Snippet(d) => d.read(cx).first_focus(cx),
            #[cfg(feature = "recipes")]
            Modal::Recipe(d) => d.read(cx).first_focus(cx),
            Modal::Licenses(d) => d.focus_handle(cx),
        };
        self.lend_focus(&focus, window, cx);
        self.modal = Some(modal);
        cx.notify();
    }

    /// Gives the keyboard to the palette or a dialog that's opening;
    /// `after_closing` gives it back. Call it before the new one is set.
    pub(super) fn lend_focus(&mut self, to: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        // One opened from another (a dialog, by a command in the palette):
        // it goes back to what had it before the first.
        if self.palette.is_none() && self.modal.is_none() && self.focus_before.is_none() {
            self.focus_before = window.focused(cx);
        }
        window.focus(to);
    }

    /// The palette or a dialog closed: does what was picked in it (`run`), then
    /// gives the keyboard back to the terminal, desktop or text field that had it.
    pub(super) fn after_closing(&mut self, window: &mut Window, cx: &mut Context<Self>, run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>)) {
        let page = self.route.clone();
        window.focus(&self.focus);
        run(self, window, cx);
        // Another one opened: it has the keyboard, and gives it back.
        if self.modal.is_some() {
            return;
        }
        // A dialog opened over the palette (by a shortcut): it's still there.
        if let Some(p) = &self.palette {
            window.focus(&p.focus_handle(cx));
            return;
        }
        let before = self.focus_before.take().filter(|f| self.focus.contains(f, window));
        match focus_next(!self.focus.is_focused(window), self.route != page, before.is_some()) {
            FocusNext::Stays => {}
            FocusNext::Page => self.focus_page(window, cx),
            FocusNext::Before => {
                if let Some(f) = before {
                    window.focus(&f);
                }
            }
        }
    }

    /// A session page types into its terminal, a desktop into the machine;
    /// other pages take keys at the root.
    fn focus_page(&self, window: &mut Window, cx: &App) {
        let view = match &self.route {
            Route::Session(id) => self.terminals.get(id).map(|t| t.focus_handle(cx)),
            Route::Desktop(id) => self.desktops.get(id).map(|d| d.focus_handle(cx)),
            _ => None,
        };
        window.focus(view.as_ref().unwrap_or(&self.focus));
    }

    pub(super) fn on_dialog_event<D>(&mut self, _: &Entity<D>, event: &DialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = None;
        self.after_closing(window, cx, |this, window, cx| match event {
            DialogEvent::Dismissed => {}
            DialogEvent::OperationStarted(op) => this.show_operation(*op, cx),
            DialogEvent::MachineAdded(id) => this.navigate(Route::Machine(id.clone()), window, cx),
            DialogEvent::OpenSettings => this.open_settings_tab(super::settings::SettingsTab::GitHub, window, cx),
            DialogEvent::OpenCloudSettings => this.open_settings_tab(super::settings::SettingsTab::Cloud, window, cx),
            DialogEvent::NewCloudMachine => this.show_cloud_dialog(window, cx),
            DialogEvent::JoinShare(link) => {
                let _ = this.show_join(link.clone(), window, cx);
            }
            DialogEvent::NewVm => this.show_vm_dialog(None, window, cx),
            DialogEvent::ScheduleSaved => {
                this.notify_user("Scheduled".to_string(), false, cx);
                this.navigate(Route::Schedules, window, cx);
            }
            DialogEvent::BoxStarted(op) => {
                this.show_operation(*op, cx);
                this.navigate(Route::Boxes, window, cx);
            }
            DialogEvent::Handoff { session, agent, machine, keep } => {
                if let Some(a) = crate::fleet::sessions::agent(agent) {
                    this.handoff_session(session, a.id, machine.clone(), *keep, window, cx);
                }
            }
            DialogEvent::CreateWorkspace(req, iso) => this.create_workspace(req.clone(), iso.clone(), window, cx),
            DialogEvent::StartInWorkspace(req, session) => this.start_in_workspace(req.clone(), session.clone(), window, cx),
            DialogEvent::StartInNewVm(vm, workspace, session) => this.start_in_new_vm(vm.clone(), workspace.clone(), session.clone(), window, cx),
            DialogEvent::DisplayAdded(machine, display) => this.show_display(machine.clone(), Some(display.clone()), window, cx),
            DialogEvent::JoinedShare(handle) => this.open_joined(handle, window, cx),
            DialogEvent::StartSession(req) => this.start_session(req.clone(), window, cx),
        });
        cx.notify();
    }

    pub(super) fn filter_query(&self, cx: &App) -> String {
        self.filter.read(cx).text().trim().to_lowercase()
    }

    fn first_filter_match(&self, cx: &App) -> Option<Route> {
        let q = self.filter_query(cx);
        if q.is_empty() {
            return None;
        }
        let s = &self.snapshot;
        s.machines
            .iter()
            .find(|m| m.name.to_lowercase().contains(&q))
            .map(|m| Route::Machine(m.id.clone()))
            .or_else(|| s.runners.iter().find(|r| r.name.to_lowercase().contains(&q)).map(|r| Route::Runner(r.id.clone())))
    }

    pub(super) fn selected_operation_id_in(&self, s: &Snapshot) -> Option<u64> {
        match self.selected_activity(s) {
            Some(ActivityItem::Op(id)) => Some(id),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // Action handlers

    fn check_now(&mut self, _: &CheckNow, _: &mut Window, _: &mut Context<Self>) {
        self.engine.trigger_check(None);
    }

    fn sync_github(&mut self, _: &SyncGitHub, _: &mut Window, _: &mut Context<Self>) {
        self.engine.trigger_sync();
    }

    fn show_overview(&mut self, _: &ShowOverview, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Route::Overview, window, cx);
    }

    fn show_jobs(&mut self, _: &ShowJobs, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Route::Jobs, window, cx);
    }

    /// The machines in the sidebar's order (⌘1 is the first), each followed
    /// by the ones that run on it. See fleet::order.
    pub(super) fn machine_order<'a>(s: &'a Snapshot, cx: &App) -> Vec<&'a Machine> {
        let (entries, sorted) = Self::order_entries(s, cx);
        crate::fleet::order::arrange(&entries, sorted).into_iter().map(|i| &s.machines[i]).collect()
    }

    /// The machines as far as their order goes, and whether it's still the
    /// sorted one (favorites, then machines with runners) and not the user's.
    pub(super) fn order_entries(s: &Snapshot, cx: &App) -> (Vec<crate::fleet::order::Entry>, bool) {
        let look = cx.global::<super::theme::Appearance>();
        let entries = s
            .machines
            .iter()
            .map(|m| crate::fleet::order::Entry { id: m.id.clone(), host: Self::host_in_sidebar(s, m), favorite: look.favorite_machines.contains(&m.id), runners: m.kind == "runner" })
            .collect();
        (entries, !look.machines_ordered)
    }

    /// Moves a machine among the ones at its level (up, down, to the top, or
    /// into another's place when dropped on it). It's config.toml's order
    /// that changes, so the order sticks and everything that lists machines
    /// follows it.
    pub(super) fn move_machine(&mut self, id: &str, how: crate::fleet::order::Move, cx: &mut Context<Self>) {
        let (entries, sorted) = Self::order_entries(&self.snapshot, cx);
        let Some(ids) = crate::fleet::order::moved(&entries, sorted, id, &how) else { return };
        match self.engine.order_machines(&ids) {
            Ok(()) => {
                // From now on it's the user's order.
                if sorted {
                    super::theme::remember(cx, |a| a.machines_ordered = true);
                }
                self.apply_snapshot(self.engine.current(), cx);
            }
            Err(e) => self.notify_user(e, true, cx),
        }
    }

    /// The machine it sits under in the sidebar: the one it runs on, when that's in Muxin.
    pub(super) fn host_in_sidebar(s: &Snapshot, m: &Machine) -> Option<String> {
        m.parent.as_ref().filter(|p| p.inside() && p.machine_id != m.id && s.machines.iter().any(|x| x.id == p.machine_id)).map(|p| p.machine_id.clone())
    }

    /// The sidebar width a row's text can use, less its indent.
    pub(super) fn row_width(&self) -> f32 {
        self.sidebar_width - self.sidebar_indent.get()
    }

    pub(super) fn is_favorite(cx: &App, machine_id: &str) -> bool {
        cx.global::<super::theme::Appearance>().favorite_machines.iter().any(|f| f == machine_id)
    }

    /// Stars or unstars a machine. Once the user has ordered the machines,
    /// a star also moves it to the top (favorites come first either way).
    pub(super) fn set_favorite_machine(&mut self, machine_id: &str, favorite: bool, cx: &mut Context<Self>) {
        super::theme::remember(cx, |a| {
            a.favorite_machines.retain(|f| f != machine_id);
            if favorite {
                a.favorite_machines.push(machine_id.to_string());
            }
        });
        if favorite && cx.global::<super::theme::Appearance>().machines_ordered {
            self.move_machine(machine_id, crate::fleet::order::Move::Top, cx);
        }
        cx.notify();
    }

    /// ⌘1…⌘9: the n-th machine in the sidebar (1-based).
    fn go_to_machine(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = Self::machine_order(&self.snapshot, cx).get(n - 1).map(|m| m.id.clone()) {
            self.navigate(Route::Machine(id), window, cx);
        }
    }

    /// ⌘ or ⌃ went down or up: shortcuts show while one is held.
    fn modifiers_changed(&mut self, e: &gpui::ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        // ⌘ (the machines and most shortcuts) or ⌃ (the pages).
        let held = e.modifiers.platform || e.modifiers.control;
        if !held {
            self.keys_soon = None;
            if self.show_keys {
                self.show_keys = false;
                cx.notify();
            }
        } else if !self.show_keys && self.keys_soon.is_none() {
            self.keys_soon = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(350)).await;
                let _ = this.update(cx, |this, cx| {
                    this.keys_soon = None;
                    this.show_keys = true;
                    cx.notify();
                });
            }));
        }
    }

    fn open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Route::Settings, window, cx);
    }

    /// About, where the answer shows, and a look at GitHub now.
    fn check_for_updates(&mut self, _: &CheckForUpdates, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Route::About, window, cx);
        super::updates::check_now(self.engine.clone(), cx);
    }

    fn show_shortcuts(&mut self, _: &ShowShortcuts, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_tab(super::settings::SettingsTab::Keyboard, window, cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        // Not from under an open dialog.
        if self.modal.is_none() {
            window.focus(&self.filter.focus_handle(cx));
        }
    }

    fn go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.back.pop() {
            let current = std::mem::replace(&mut self.route, prev);
            self.forward.push(current);
            self.on_route_changed(window, cx);
        }
    }

    fn go_forward(&mut self, _: &GoForward, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.forward.pop() {
            let current = std::mem::replace(&mut self.route, next);
            self.back.push(current);
            self.on_route_changed(window, cx);
        }
    }

    fn toggle_activity(&mut self, _: &ToggleActivity, window: &mut Window, cx: &mut Context<Self>) {
        if self.route == Route::Activity {
            self.go_back(&GoBack, window, cx);
        } else {
            self.show(Route::Activity, cx);
        }
    }

    fn add_machine(&mut self, _: &AddMachine, window: &mut Window, cx: &mut Context<Self>) {
        self.show_add_machine(window, cx);
    }

    fn join_share(&mut self, _: &JoinShare, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.show_join(None, window, cx);
    }

    /// ⌘T: a new session on the machine being looked at, if any.
    fn new_session(&mut self, _: &NewSession, window: &mut Window, cx: &mut Context<Self>) {
        let machine = match &self.route {
            Route::Machine(id) => Some(id.clone()),
            Route::Session(id) => id.split('/').next().map(str::to_string),
            _ => None,
        };
        self.show_new_session(machine, window, cx);
    }

    fn dismiss(&mut self, _: &Dismiss, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
            return;
        }
        if self.context_menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.modal.take().is_some() {
            self.after_closing(window, cx, |_, _, _| {});
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Sidebar

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let s = self.snapshot.clone();
        let q = self.filter_query(cx);
        let matches_runner = |r: &Runner| q.is_empty() || r.name.to_lowercase().contains(&q);
        let selected_machine = match &self.route {
            Route::Machine(id) => Some(id.clone()),
            _ => None,
        };
        let selected_runner = match &self.route {
            Route::Runner(id) => Some(id.clone()),
            _ => None,
        };
        let selected_session = match &self.route {
            Route::Session(id) => Some(id.clone()),
            _ => None,
        };
        let running_ops = s.operations.iter().filter(|o| o.status == "running").count();
        let mac_titlebar = cfg!(target_os = "macos") && !window.is_fullscreen();

        let mut rows: Vec<AnyElement> = Vec::new();
        // All under one heading, in the user's order (see fleet::order).
        let runner_machines: Vec<&Machine> = Self::machine_order(&s, cx);
        let unassigned: Vec<&Runner> = s.runners.iter().filter(|r| r.machine_id.is_none() && matches_runner(r)).collect();

        rows.push(self.section_header("Machines", Some(runner_machines.len()), Some(SectionAdd::Machine), cx).into_any_element());
        let pinned_desktops = cx.global::<super::theme::Appearance>().desktops.clone();
        let windowed_desktops = cx.global::<super::theme::Appearance>().desktop_windows.clone();
        // Desktops only: machines and their screens, no sessions or runners
        // (a search still finds those).
        let desktops_only = cx.global::<super::theme::Appearance>().sidebar_desktops_only && q.is_empty();
        let forwards = self.engine.forwards();
        // The tree: where each machine sits (not while searching, which lists them flat).
        let tree = if q.is_empty() { sidebar_tree(&s, &runner_machines) } else { HashMap::new() };
        // Each machine listed: its depth in the tree and its row.
        let mut placed: Vec<(&str, usize, usize)> = Vec::new();
        for (n, m) in runner_machines.iter().enumerate() {
            let pos = tree.get(&m.id).cloned().unwrap_or_default();
            // Under a machine that's closed: hidden with the rest of its rows.
            if pos.ancestors.iter().any(|a| self.collapsed.contains(a)) {
                continue;
            }
            // While ⌘ is held: the shortcut that goes to it.
            let hint = if self.show_keys { super::shortcuts::machine_keys(cx, n + 1).map(|k| super::shortcuts::label(&k)) } else { None };
            let runners: Vec<&Runner> = m.runner_ids.iter().filter_map(|id| s.runners.iter().find(|r| &r.id == id)).collect();
            let machine_match = q.is_empty() || m.name.to_lowercase().contains(&q);
            let visible: Vec<&Runner> = runners.iter().copied().filter(|r| machine_match || matches_runner(r)).collect();
            let sessions: Vec<&crate::fleet::sessions::SessionInfo> = s
                .sessions
                .iter()
                // A box's agent shows under Boxes.
                .filter(|x| x.machine_id == m.id && x.box_id.is_none() && (machine_match || x.title.to_lowercase().contains(&q) || x.agent_name.to_lowercase().contains(&q)))
                // Hidden ones aren't listed, unless a search finds them.
                .filter(|x| !q.is_empty() || !self.is_hidden(x, cx))
                .collect();
            if !machine_match && visible.is_empty() && sessions.is_empty() {
                continue;
            }
            let open = !self.collapsed.contains(&m.id) || !q.is_empty();
            // Collapsed: the machine carries its sessions' most urgent mark
            // (needs you, an error, working, done).
            // (Not with desktops only: its sessions aren't listed, and a spinner
            // beside a machine with nothing under it reads as the machine loading.)
            let alert = (!open && !desktops_only).then(|| crate::fleet::sessions::rollup(sessions.iter().copied())).filter(|m| *m != crate::fleet::sessions::Mark::Idle);
            let has_desktop = pinned_desktops.contains(&m.id);
            // Its desktop in a window of its own: listed here all the same.
            let windowed = windowed_desktops.contains(&m.id);
            // Desktops only: every machine with a screen to show offers it.
            let offers_desktop = desktops_only && !has_desktop && !windowed && super::format::has_desktop(m);
            let sessions = if desktops_only { Vec::new() } else { sessions };
            let has_forwards = forwards.iter().any(|f| f.machine_id == m.id);
            // A machine on another one is a row like the rest under it; its line starts under its icon.
            let indent = if pos.depth > 0 { child_indent(pos.depth - 1) } else { 0. };
            self.sidebar_indent.set(indent);
            let has_rows = pos.has_kids || !sessions.is_empty() || has_desktop || windowed || offers_desktop || has_forwards || self.logs.contains_key(&m.id) || self.service_pages.contains_key(&m.id);
            let machine_row = if pos.depth > 0 {
                self.nested_machine_row(&theme, m, open, has_rows || !runners.is_empty(), alert, selected_machine.as_deref() == Some(&m.id), hint, cx).into_any_element()
            } else {
                self.machine_row(&theme, m, open, has_rows, alert, selected_machine.as_deref() == Some(&m.id), hint, cx).into_any_element()
            };
            let machine_row = tree_row(&theme, machine_row, indent, &pos.rails, (pos.depth > 0).then(|| (pos.depth - 1, pos.last)), CHILD_H);
            let at = rows.len();
            rows.push(machine_row);
            placed.push((m.id.as_str(), pos.depth, at));
            // Its own rows: the lines of what's above go on past them.
            let first_child_row = rows.len();
            self.sidebar_indent.set(child_indent(pos.depth));
            // Closed, it still lists what's on screen from it (its desktop, a
            // session, ...); open, everything.
            {
                // Agent sessions first: they're what you come back to. Helpers
                // under the session that started them. A long list shows the
                // first few, the ones that need you and the one on screen.
                let tree = crate::fleet::sessions::tree(&sessions);
                let on_screen = |x: &crate::fleet::sessions::SessionInfo| selected_session.as_deref() == Some(x.id.as_str());
                let shown = if !open {
                    tree.iter().map(|(_, x)| on_screen(x)).collect()
                } else if self.sidebar_more.contains(&m.id) || !q.is_empty() {
                    vec![true; tree.len()]
                } else {
                    crate::fleet::sessions::folded(&tree, SIDEBAR_SESSIONS, on_screen)
                };
                // Alone under a closed machine, a helper is a row like the rest.
                let listed: Vec<(usize, &crate::fleet::sessions::SessionInfo)> = tree.iter().zip(&shown).filter(|(_, v)| **v).map(|((d, x), _)| (if open { *d } else { 0 }, *x)).collect();
                for (n, (depth, x)) in listed.iter().enumerate() {
                    // The last helper of its parent: none of its siblings below it.
                    let last = listed[n + 1..].iter().take_while(|(d, _)| *d >= *depth).all(|(d, _)| *d > *depth);
                    rows.push(self.session_row(&theme, x, on_screen(x), *depth, last, cx));
                }
                let folded_away = shown.iter().filter(|v| !**v).count();
                if open && q.is_empty() && (folded_away > 0 || self.sidebar_more.contains(&m.id) && crate::fleet::sessions::folded(&tree, SIDEBAR_SESSIONS, on_screen).contains(&false)) {
                    rows.push(self.more_sessions_row(&theme, m, folded_away, cx));
                }
                // Which of its displays the desktop page shows, when it's on screen.
                let showing = (self.route == Route::Desktop(m.id.clone())).then(|| self.desktops.get(&m.id).map(|v| v.read(cx).display().map(str::to_string))).flatten();
                let on_virtual = showing.as_ref().is_some_and(|d| d.as_ref().is_some_and(|d| m.displays.iter().any(|x| &x.id == d && x.is_added())));
                // The open desktop: its main screen, then the virtual monitors
                // (closed together).
                if has_desktop {
                    if open || showing.is_some() && !on_virtual {
                        rows.push(self.desktop_row(&theme, m, true, showing.is_some() && !on_virtual, cx).into_any_element());
                    }
                    for d in m.displays.iter().filter(|d| d.is_added()) {
                        let selected = showing.as_ref().is_some_and(|s| s.as_deref() == Some(d.id.as_str()));
                        if open || selected {
                            rows.push(self.monitor_row(&theme, m, d, selected, cx).into_any_element());
                        }
                    }
                }
                if windowed && open {
                    rows.push(self.desktop_window_row(&theme, m, cx).into_any_element());
                }
                // Not open yet: a click opens it.
                if offers_desktop && open {
                    rows.push(self.desktop_row(&theme, m, false, false, cx).into_any_element());
                }
                if self.logs.contains_key(&m.id) && (open || self.route == Route::Logs(m.id.clone())) {
                    let shown = self.logs.get(&m.id).and_then(|v| v.read(cx).source_name().map(str::to_string));
                    rows.push(self.tool_row(&theme, m, Route::Logs(m.id.clone()), "scroll-text", "Logs", shown, cx).into_any_element());
                }
                if self.service_pages.contains_key(&m.id) && (open || self.route == Route::Services(m.id.clone())) {
                    rows.push(self.tool_row(&theme, m, Route::Services(m.id.clone()), "layers", "Services", None, cx).into_any_element());
                }
                // Its ports open on this computer.
                for f in forwards.iter().filter(|f| open && f.machine_id == m.id) {
                    rows.push(self.forward_row(&theme, m, f, cx));
                }
                // Runners as one line; a search shows the ones it found.
                if desktops_only {
                    // (Desktops only: no runners either.)
                } else if !open {
                    for r in runners.iter().filter(|r| selected_runner.as_deref() == Some(r.id.as_str())) {
                        rows.push(self.runner_row(&theme, &s, r, true, cx).into_any_element());
                    }
                } else if !machine_match {
                    for r in visible {
                        rows.push(self.runner_row(&theme, &s, r, selected_runner.as_deref() == Some(&r.id), cx).into_any_element());
                    }
                } else if !runners.is_empty() {
                    let listed = self.runners_open.contains(&m.id) && runners.len() > 1;
                    let here = !listed && selected_runner.as_deref().is_some_and(|r| r.starts_with(&format!("{}/", m.id)));
                    rows.push(self.runners_row(&theme, m, &runners, here, cx).into_any_element());
                    if listed {
                        for r in &runners {
                            rows.push(self.runner_row(&theme, &s, r, selected_runner.as_deref() == Some(&r.id), cx).into_any_element());
                        }
                    }
                }
            }
            // Each of its rows branches off its line, which goes on to the machines on it.
            let own: Vec<AnyElement> = rows.drain(first_child_row..).collect();
            let kids_below = pos.has_kids && open && q.is_empty();
            let mut rails = pos.rails.clone();
            if pos.depth > 0 && !pos.last {
                rails.push(pos.depth - 1);
            }
            let n_own = own.len();
            rows.extend(own.into_iter().enumerate().map(|(i, r)| tree_row(&theme, r, child_indent(pos.depth), &rails, Some((pos.depth, i + 1 == n_own && !kids_below)), CHILD_H)));
            // The machine's line, from under its icon, when something hangs off it.
            if n_own > 0 || kids_below {
                let (h, icon) = if pos.depth > 0 { (CHILD_H, 16.) } else { (44., 30.) };
                let from = (h + icon) / 2. + 2.;
                let row = std::mem::replace(&mut rows[at], div().into_any_element());
                rows[at] = div().relative().child(row).child(div().absolute().left(px(tree_x(pos.depth))).top(px(from)).bottom_0().w(px(1.)).bg(tree_color(&theme))).into_any_element();
            }
            self.sidebar_indent.set(0.);
        }
        // A machine dragged over another: a line where it will land. Above
        // that one, or under its last row (it goes after the machines on it).
        // A drag let go anywhere else never reaches `on_drop`.
        if !cx.has_active_drag() {
            self.machine_drop = None;
        }
        if let Some((dragged, target)) = &self.machine_drop
            && let Some(k) = placed.iter().position(|(id, ..)| id == target)
        {
            let (entries, sorted) = Self::order_entries(&s, cx);
            if let Some(after) = crate::fleet::order::lands_after(&entries, sorted, dragged, target) {
                let (_, depth, start) = placed[k];
                let end = placed[k + 1..].iter().find(|(_, d, _)| *d <= depth).map_or(rows.len(), |(.., at)| *at);
                let at = if after { end - 1 } else { start };
                let left = 10. + if depth > 0 { child_indent(depth - 1) } else { 0. };
                let line = div().absolute().left(px(left)).right(px(10.)).h(px(2.)).rounded_full().bg(theme.accent);
                let row = std::mem::replace(&mut rows[at], div().into_any_element());
                rows[at] = div().relative().child(row).child(if after { line.bottom_0() } else { line.top_0() }).into_any_element();
            }
        }
        // Always there (but in the demo), so joining a share is easy to find.
        if !self.engine.is_demo() {
            let count = (!self.joined.is_empty()).then_some(self.joined.len());
            rows.push(self.section_header("Shared with you", count, Some(SectionAdd::Share), cx).into_any_element());
            rows.extend(self.joined_rows(&theme, cx));
        }
        if !unassigned.is_empty() {
            rows.push(self.section_header("On GitHub only", Some(unassigned.len()), None, cx).into_any_element());
            // Indented like a machine's rows: row_width() counts it.
            self.sidebar_indent.set(22. - CHILD_PAD);
            for r in unassigned {
                let row = self.runner_row(&theme, &s, r, selected_runner.as_deref() == Some(&r.id), cx).into_any_element();
                rows.push(div().pl(px(22. - CHILD_PAD)).child(row).into_any_element());
            }
            self.sidebar_indent.set(0.);
        }
        if s.machines.is_empty() {
            rows.push(
                div()
                    .mx(px(18.))
                    .my(px(8.))
                    .text_size(px(12.5))
                    .text_color(theme.text_placeholder)
                    .child("No machines yet. Add one to start watching its runners.")
                    .into_any_element(),
            );
        }

        let nav = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(10.))
            .pt(px(6.))
            .child(self.nav_item("nav-overview", "gauge", kit::tiles::OVERVIEW, "Overview", None, Route::Overview, "overview", cx))
            .child(self.nav_item("nav-jobs", "workflow", kit::tiles::JOBS, "Jobs", Some(s.counts.queued + s.counts.running), Route::Jobs, "jobs", cx))
            .child(self.nav_item("nav-boxes", "box", super::boxes::TILE, "Boxes", Some(s.boxes.iter().filter(|b| b.state != "paused").count()), Route::Boxes, "boxes", cx))
            .child(self.nav_item("nav-github", "agent-github", super::github::TILE, "GitHub", self.gh.waiting(), Route::Github, "github", cx))
            .child(self.nav_item("nav-usage", "gauge", kit::tiles::USAGE, "Usage", None, Route::Usage, "usage", cx))
            .child(self.nav_item("nav-run", "zap", kit::tiles::RUN, "Run", None, Route::Run, "run", cx))
            .child(self.nav_item("nav-schedules", "clock", super::schedules::TILE, "Schedules", None, Route::Schedules, "schedules", cx))
            .child(self.activity_nav(&theme, running_ops, cx));
        let search = div().px(px(12.)).pt(px(12.)).pb(px(4.)).child(
            div()
                .relative()
                .child(self.filter.clone())
                .child(div().absolute().right(px(7.)).top(px(6.)).child(kit::kbd(&theme, "/"))),
        );
        // Too short for the lists to have room of their own (a small window, a
        // big interface): then all between the top and the footer scrolls as one.
        let short = points(window.viewport_size().height) < SIDEBAR_SHORT;
        // Every agent session, the ones that need you first (agent_list.rs).
        let agents = self.agents_section(!short, window, cx);

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.sidebar_width))
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border_variant)
            // Room for the macOS traffic lights; the window drags from here.
            .when(mac_titlebar, |d| {
                d.child(
                    div()
                        .id("sidebar-drag")
                        .h(gpui::px(40.))
                        .flex_none()
                        .on_mouse_down(gpui::MouseButton::Left, |e: &gpui::MouseDownEvent, window, _| super::title_bar_press(e, window)),
                )
            })
            .child(self.brand(&theme, &s, cx))
            .map(|d| {
                if short {
                    return d.child(
                        div()
                            .id("sidebar-scroll")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .child(nav.flex_none())
                            .child(search.flex_none())
                            .child(div().flex_none().pb(px(12.)).children(rows))
                            .children(agents),
                    );
                }
                d.child(nav)
                    .child(search)
                    // As tall as it needs, scrolling when the Agents section below needs the room.
                    // With more of it below, its end fades: a line running down there (to a
                    // machine on the one above) then reads as going on, not as a stray.
                    .child({
                        let list = &self.machine_list_scroll;
                        let more_below = f32::from(list.max_offset().height) + f32::from(list.offset().y) > 2.;
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_shrink()
                            .min_h(px(0.))
                            .child(div().id("machine-list").track_scroll(list).flex_shrink().min_h(px(0.)).overflow_y_scroll().pb(px(12.)).children(rows))
                            .when(more_below, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .bottom_0()
                                        .h(px(36.))
                                        .bg(gpui::linear_gradient(180., gpui::linear_color_stop(theme.sidebar.opacity(0.), 0.), gpui::linear_color_stop(theme.sidebar, 1.))),
                                )
                            })
                    })
                    .children(agents)
                    .child(div().flex_1())
            })
            // The "what's happening now" card is hidden for now (connection_card).
            .child(self.sidebar_footer(&theme, cx))
    }

    fn brand(&self, theme: &Theme, s: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        // GPUI 0.2 only ellipsizes text whose width is known before layout.
        let text_w = self.sidebar_width - 74. - if s.demo && self.demo_badge { 48. } else { 0. };
        div()
            .id("brand")
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(16.))
            .pt(px(if cfg!(target_os = "macos") { 2. } else { 14. }))
            .pb(px(8.))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| this.navigate(Route::About, window, cx)))
            .child(gpui::img("brand/icon.png").size(px(32.)).flex_none())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.))
                    .child(div().w(px(text_w)).truncate().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child("Muxin")),
            )
            .when(s.demo && self.demo_badge, |d| d.child(div().flex_1()).child(kit::pill("demo", theme.warning)))
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn nav_item(
        &self,
        id: &'static str,
        icon_name: &'static str,
        colors: (u32, u32),
        text: &'static str,
        count: Option<usize>,
        route: Route,
        shortcut: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        // While ⌘ is held the count gives way to the shortcut.
        let keys = self.show_keys.then(|| super::shortcuts::label_for(cx, shortcut)).filter(|k| !k.is_empty());
        let count = count.filter(|_| keys.is_none());
        // Agents' workspaces are listed on the Boxes page, so their pages keep "Boxes" highlighted.
        let active = self.route == route
            || (route == Route::Boxes && matches!(self.route, Route::Workspaces | Route::Workspace(_)))
            || (route == Route::Github && matches!(self.route, Route::GithubRepo(_) | Route::GithubItem(..)));
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(30.))
            .px(px(10.))
            .rounded(crate::ui::kit::corner(8.))
            .cursor_pointer()
            .text_size(px(13.))
            .text_color(if active { theme.text } else { theme.text_muted })
            .when(active, |d| d.bg(theme.element_selected))
            .when(!active, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(kit::tile(icon_name, colors.0, colors.1, 22.))
            .child(text)
            .child(div().flex_1())
            .children(count.filter(|n| *n > 0).map(|n| {
                div()
                    .px(px(6.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .bg(theme.element_hover)
                    .font_family(mono_font())
                    .text_size(px(11.))
                    .text_color(theme.text_muted)
                    .child(n.to_string())
            }))
            .children(keys.map(|k| kit::kbd(&theme, k)))
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(route.clone(), window, cx)))
    }

    fn activity_nav(&self, theme: &Theme, running: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.route == Route::Activity;
        div()
            .id("nav-activity")
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(30.))
            .px(px(10.))
            .rounded(crate::ui::kit::corner(8.))
            .cursor_pointer()
            .text_size(px(13.))
            .text_color(if open { theme.text } else { theme.text_muted })
            .when(open, |d| d.bg(theme.element_selected))
            .when(!open, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(kit::tile("activity", kit::tiles::ACTIVITY.0, kit::tiles::ACTIVITY.1, 22.))
            .child("Activity")
            .child(div().flex_1())
            .when(running > 0, |d| d.child(spinner("nav-activity-spin", 13., theme.accent)))
            .when(running == 0 && self.show_keys, |d| {
                let keys = super::shortcuts::label_for(cx, "activity");
                d.when(!keys.is_empty(), |d| d.child(kit::kbd(theme, keys)))
            })
            .on_click(cx.listener(|this, _, _, cx| this.show(Route::Activity, cx)))
    }

    pub(super) fn section_header(&self, title: &'static str, count: Option<usize>, add: Option<SectionAdd>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .mt(px(10.))
            .pl(px(20.))
            .pr(px(12.))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.text_placeholder)
            // A TUI look: "── Machines 4 ─────── +".
            .when(kit::square(), |d| d.child("──"))
            .child(title)
            .children(count.map(|n| div().font_family(mono_font()).child(n.to_string())))
            .child(div().flex_1().when(kit::square(), |d| d.h(px(1.)).mx(px(4.)).bg(theme.border)))
            // Machines: their desktops only (no sessions), for when Muxin is
            // the way to their screens. Kept between launches.
            .children(matches!(add, Some(SectionAdd::Machine)).then(|| {
                let on = cx.global::<super::theme::Appearance>().sidebar_desktops_only;
                Button::icon_only("sidebar-desktops-only", "monitor")
                    .style(if on { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
                    .tooltip(if on { "Showing desktops only. Click to show sessions too" } else { "Show desktops only (hide sessions)" })
                    .on_click(cx.listener(|_, _, _, cx| {
                        super::theme::remember(cx, |a| a.sidebar_desktops_only = !a.sidebar_desktops_only);
                        cx.notify();
                    }))
            }))
            .children(add.map(|add| match add {
                SectionAdd::Machine => Button::icon_only("sidebar-add-machine", "plus")
                    .tooltip(tip("Add machine", &super::shortcuts::label_for(cx, "add-machine")))
                    .on_click(cx.listener(|this, _, window, cx| this.show_add_machine(window, cx))),
                SectionAdd::Share => Button::icon_only("sidebar-join-share", "plus").tooltip("Join a share (paste a link someone sent you)").on_click(cx.listener(|this, _, window, cx| {
                    let _ = this.show_join(None, window, cx);
                })),
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn machine_row(
        &self,
        theme: &Theme,
        m: &Machine,
        open: bool,
        has_sessions: bool,
        alert: Option<crate::fleet::sessions::Mark>,
        selected: bool,
        hint: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = m.id.clone();
        let toggle_id = m.id.clone();
        // The shortcut takes the place of the toggle.
        let has_children = hint.is_none() && (has_sessions || !m.runner_ids.is_empty());
        let (subtitle, tone) = format::machine_subtitle_in(m, false);
        let tile = 30.;
        // The text column gets an explicit width: GPUI 0.2 only ellipsizes text
        // whose width is known before layout. Row chrome: margins, padding, tile, gaps.
        let favorite = Self::is_favorite(cx, &m.id);
        let trailing = if hint.is_some() { 40. } else if has_children { 32. } else { 0. }
            + if alert.is_some() { 18. } else { 0. }
            + if favorite { 22. } else { 0. };
        let text_w = (self.row_width() - 20. - 16. - tile - 10. - trailing).max(40.);
        div()
            .id(SharedString::from(format!("side-m-{}", m.id)))
            .group("machine-row")
            .map(|d| self.machine_drag(d, m, cx))
            // Files from the Finder dropped here are copied to the machine.
            .when(!m.host.is_empty(), |d| {
                let (mid, accent) = (m.id.clone(), theme.accent);
                d.drag_over::<gpui::ExternalPaths>(move |st, _, _, _| st.bg(accent.opacity(0.18)))
                    .on_drop(cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| this.copy_dropped(&mid, paths.paths(), window, cx)))
            })
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(44.))
            .mx(px(10.))
            .px(px(8.))
            .rounded(crate::ui::kit::corner(9.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            // OS tile with a status badge in the corner.
            .child(
                div().relative().flex_none().child(format::machine_badge(m, tile)).child(
                    div()
                        .absolute()
                        .right(px(-4.))
                        .bottom(px(-4.))
                        .size(px(13.))
                        .rounded_full()
                        .bg(theme.sidebar)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if m.checking {
                            spinner(SharedString::from(format!("side-spin-{}", m.id)), 10., theme.text_muted).into_any_element()
                        } else {
                            kit::dot(theme.machine_status(m), 8.).into_any_element()
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .gap(px(1.))
                    .child(
                        div()
                            .w(px(text_w))
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(m.name.clone()),
                    )
                    .child(
                        div()
                            .w(px(text_w))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(if tone == "error" { theme.error } else { theme.text_placeholder })
                            .child(subtitle),
                    ),
            )
            .children(alert.and_then(|mark| super::sessions::mark_view(theme, format!("side-m-mark-{}", m.id), mark, 8.)))
            .when(favorite, |d| d.child(icon("star-filled", 12., theme.warning)))
            .children(hint.map(|k| kit::kbd(theme, k)))
            .when(has_children, |d| {
                d.child(
                    div()
                        .relative()
                        .flex_none()
                        .min_w(px(22.))
                        .h(px(18.))
                        .flex()
                        .justify_end()
                        // The expand/collapse toggle, on hover.
                        .child(
                            div()
                                .id(SharedString::from(format!("side-t-{}", m.id)))
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .pr(px(4.))
                                .invisible()
                                .group_hover("machine-row", |st| st.visible())
                                .child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., theme.text_muted))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_folded(&toggle_id, cx);
                                })),
                        ),
                )
            })
            .on_mouse_down(MouseButton::Right, {
                let mid = m.id.clone();
                super::menu::on_right_click(move || super::menu::MenuTarget::Machine(mid.clone()), cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(Route::Machine(id.clone()), window, cx)))
    }

    /// A machine's row drags onto another at its level (the top-level ones,
    /// or those on the same host), and takes that one's place there. While
    /// it's over one, the sidebar draws a line where it will land.
    fn machine_drag(&self, row: gpui::Stateful<gpui::Div>, m: &Machine, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let host = Self::host_in_sidebar(&self.snapshot, m);
        let dragged = DraggedMachine { id: m.id.clone(), host: host.clone(), name: m.name.clone() };
        let (target, here) = (m.id.clone(), m.id.clone());
        let (over, over_host) = (m.id.clone(), host.clone());
        row.on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
            // Other drags (files from the Finder) are for the row's own drop.
            .can_drop(move |v, _, _| v.downcast_ref::<DraggedMachine>().is_none_or(|d| d.id != here && d.host == host))
            // Every row hears every move of the drag: this one is the target
            // while the pointer is on it.
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<DraggedMachine>, _, cx| {
                let d = e.drag(cx);
                let on = e.bounds.contains(&e.event.position) && d.id != over && d.host == over_host;
                let now = on.then(|| (d.id.clone(), over.clone()));
                let was_here = this.machine_drop.as_ref().is_some_and(|(_, t)| *t == over);
                if (on && this.machine_drop != now) || (!on && was_here) {
                    this.machine_drop = now;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |this, d: &DraggedMachine, _, cx| {
                this.machine_drop = None;
                this.move_machine(&d.id, crate::fleet::order::Move::Onto(target.clone()), cx)
            }))
    }

    /// A machine that runs on another one (a VM, a container), under it: a row
    /// like the others there, with its status on its icon and what it is (or
    /// why it's down) on the right. Its own rows hang off it like any machine's.
    #[allow(clippy::too_many_arguments)]
    fn nested_machine_row(
        &self,
        theme: &Theme,
        m: &Machine,
        open: bool,
        has_children: bool,
        alert: Option<crate::fleet::sessions::Mark>,
        selected: bool,
        hint: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (id, toggle_id) = (m.id.clone(), m.id.clone());
        let down = m.status != "online";
        // Down: one word ("Offline"), so the name keeps its room; the
        // machine's page says how long and why.
        let meta = if down {
            format::unreachable_word(m).to_string()
        } else {
            match m.parent.as_ref().map(|p| p.relation.as_str()) {
                Some("vm") => "VM".to_string(),
                Some("container") => "Container".to_string(),
                _ => String::new(),
            }
        };
        let favorite = Self::is_favorite(cx, &m.id);
        div()
            .id(SharedString::from(format!("side-m-{}", m.id)))
            .group("nested-row")
            .map(|d| self.machine_drag(d, m, cx))
            .when(!m.host.is_empty(), |d| {
                let (mid, accent) = (m.id.clone(), theme.accent);
                d.drag_over::<gpui::ExternalPaths>(move |st, _, _, _| st.bg(accent.opacity(0.18)))
                    .on_drop(cx.listener(move |this, paths: &gpui::ExternalPaths, window, cx| this.copy_dropped(&mid, paths.paths(), window, cx)))
            })
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(CHILD_H))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(
                div().relative().flex_none().child(format::machine_badge(m, 16.)).child(
                    div()
                        .absolute()
                        .right(px(-3.))
                        .bottom(px(-3.))
                        .size(px(9.))
                        .rounded_full()
                        .bg(theme.sidebar)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(if m.checking {
                            spinner(SharedString::from(format!("side-spin-{}", m.id)), 8., theme.text_muted).into_any_element()
                        } else {
                            kit::dot(theme.machine_status(m), 6.).into_any_element()
                        }),
                ),
            )
            .child(div().flex_1().min_w(px(0.)).overflow_hidden().whitespace_nowrap().text_size(px(12.5)).text_color(theme.text).child(m.name.clone()))
            .children(alert.and_then(|mark| super::sessions::mark_view(theme, format!("side-m-mark-{}", m.id), mark, 8.)))
            .when(favorite, |d| d.child(icon("star-filled", 11., theme.warning)))
            .children(hint.clone().map(|k| kit::kbd(theme, k)))
            .when(hint.is_none() && !meta.is_empty(), |d| {
                d.child(div().flex_none().text_size(px(11.)).text_color(theme.text_placeholder).when(has_children, |d| d.group_hover("nested-row", |st| st.invisible())).child(meta))
            })
            // The expand/collapse toggle, on hover (in the status's place).
            .when(has_children && hint.is_none(), |d| {
                d.child(
                    div()
                        .id(SharedString::from(format!("side-t-{}", m.id)))
                        .absolute()
                        .right(px(8.))
                        .invisible()
                        .group_hover("nested-row", |st| st.visible())
                        .child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., theme.text_muted))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_folded(&toggle_id, cx);
                        })),
                )
            })
            .on_mouse_down(MouseButton::Right, {
                let mid = m.id.clone();
                super::menu::on_right_click(move || super::menu::MenuTarget::Machine(mid.clone()), cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(Route::Machine(id.clone()), window, cx)))
    }

    /// A machine's runners as one line ("3 runners · 2 busy"). A click opens
    /// the runner when there's one, else lists them below it (or folds them).
    /// Under a machine's first few sessions: how many more, to list them all
    /// (or fewer again).
    fn more_sessions_row(&self, theme: &Theme, m: &Machine, more: usize, cx: &mut Context<Self>) -> AnyElement {
        let id = m.id.clone();
        let label = if more > 0 { format!("{more} more") } else { "Show fewer".to_string() };
        div()
            .id(SharedString::from(format!("side-more-{}", m.id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .hover(|st| st.bg(theme.ghost_hover))
            .child(div().size(px(16.)).flex().items_center().justify_center().child(icon("ellipsis", 13., theme.text_placeholder)))
            .child(div().flex_1().text_size(px(12.)).text_color(theme.text_placeholder).child(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.sidebar_more.remove(&id) {
                    this.sidebar_more.insert(id.clone());
                }
                cx.notify()
            }))
            .into_any_element()
    }

    fn runners_row(&self, theme: &Theme, m: &Machine, runners: &[&Runner], selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let id = m.id.clone();
        let only = (runners.len() == 1).then(|| runners[0].id.clone());
        let open = runners.len() > 1 && self.runners_open.contains(&m.id);
        let sum = &m.summary;
        let label = if sum.total == 1 { "1 runner".to_string() } else { format!("{} runners", sum.total) };
        let (state, color) = if sum.working > 0 {
            (format!("{} busy", sum.working), theme.text_accent)
        } else if sum.offline > 0 {
            (format!("{} stopped", sum.offline), theme.text_placeholder)
        } else {
            ("idle".to_string(), theme.text_placeholder)
        };
        let (from, to) = kit::tiles::JOBS;
        div()
            .id(SharedString::from(format!("side-rs-{}", m.id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(kit::tile("workflow", from, to, 16.))
            .child(div().flex_1().text_size(px(12.5)).text_color(if selected { theme.text } else { theme.text_muted }).child(label))
            .child(div().flex_none().text_size(px(11.)).text_color(color).child(state))
            .when(only.is_none(), |d| d.child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., theme.text_placeholder)))
            .on_click(cx.listener(move |this, _, window, cx| match &only {
                Some(r) => this.navigate(Route::Runner(r.clone()), window, cx),
                None => {
                    if !this.runners_open.remove(&id) {
                        this.runners_open.insert(id.clone());
                    }
                    cx.notify()
                }
            }))
    }

    fn runner_row(&self, theme: &Theme, s: &Snapshot, r: &Runner, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let id = r.id.clone();
        let job = r.job_id.and_then(|j| s.jobs.running.iter().find(|x| x.id == j));
        let right = match (r.state.as_str(), job) {
            ("working", Some(j)) => ellipsize(&j.name, (14. + (self.row_width() - SIDEBAR_DEFAULT) / 7.).max(6.) as usize),
            ("working", None) => "working".into(),
            ("offline", _) => "offline".into(),
            ("unknown", _) => "unknown".into(),
            _ => String::new(),
        };
        let dim = matches!(r.state.as_str(), "offline" | "unknown");
        let name_room = (self.row_width() - 90.).max(60.);
        div()
            .id(SharedString::from(format!("side-r-{}", r.id)))
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(div().flex_none().w(px(3.)).h(px(12.)).rounded_full().bg(if dim { theme.track } else { theme.state(&r.state) }))
            // The runner name wins; the job name takes whatever room is left.
            // A long one ("On GitHub only" lists any name) is cut by its
            // characters, leaving room for its state.
            .child(
                div()
                    .flex_none()
                    .max_w(px(name_room))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .font_family(mono_font())
                    .text_size(px(12.))
                    .text_color(if dim { theme.text_placeholder } else { theme.text_muted })
                    .child(ellipsize(&r.name, (name_room / 7.3) as usize)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .justify_end()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(11.))
                    .text_color(if r.state == "working" { theme.text_accent } else { theme.text_placeholder })
                    .child(right),
            )
            .on_mouse_down(MouseButton::Right, {
                let rid = r.id.clone();
                super::menu::on_right_click(move || super::menu::MenuTarget::Runner(rid.clone()), cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(Route::Runner(id.clone()), window, cx)))
    }

    /// A thin grip on the sidebar's edge: drag to resize, double-click to reset.
    fn sidebar_handle(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let resizing = self.sidebar_resizing;
        let hover = theme.accent.opacity(0.5);
        div()
            .id("sidebar-resize")
            .group("sidebar-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(self.sidebar_width - 4.))
            .w(px(6.))
            .flex()
            .justify_center()
            .cursor_col_resize()
            .child(
                div()
                    .w(px(2.))
                    .h_full()
                    .when(resizing, |d| d.bg(theme.accent))
                    .when(!resizing, |d| d.group_hover("sidebar-resize", |st| st.bg(hover))),
            )
            .on_drag(DraggedSidebar, |_, _, _, cx| cx.new(|_| DraggedSidebar))
            .on_click(cx.listener(|this, e: &ClickEvent, _, cx| {
                if e.click_count() == 2 {
                    this.sidebar_width = SIDEBAR_DEFAULT;
                    this.finish_sidebar_resize(cx);
                    cx.notify();
                }
            }))
    }

    fn resize_sidebar(&mut self, e: &DragMoveEvent<DraggedSidebar>, window: &mut Window, cx: &mut Context<Self>) {
        // A release GPUI never saw (e.g. outside the window) must not leave the
        // sidebar following a bare mouse.
        if e.event.pressed_button != Some(gpui::MouseButton::Left) {
            cx.stop_active_drag(window);
            self.finish_sidebar_resize(cx);
            cx.notify();
            return;
        }
        let width = points(e.event.position.x).round().clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        self.sidebar_resizing = true;
        if width != self.sidebar_width {
            self.sidebar_width = width;
            cx.notify();
        }
    }

    /// Follows the divider between a terminal and a desktop.
    pub(super) fn resize_split(&mut self, e: &DragMoveEvent<DraggedSplit>, window: &mut Window, cx: &mut Context<Self>) {
        if e.event.pressed_button != Some(gpui::MouseButton::Left) {
            cx.stop_active_drag(window);
            self.finish_split_resize(cx);
            return;
        }
        let (x, left, width) = (f32::from(e.event.position.x), f32::from(e.bounds.origin.x), f32::from(e.bounds.size.width));
        if width > 0. {
            self.split_ratio = ((x - left) / width).clamp(0.2, 0.8);
            self.split_resizing = true;
            cx.notify();
        }
    }

    /// Ends a divider drag and remembers where it was left.
    pub(super) fn finish_split_resize(&mut self, cx: &mut Context<Self>) {
        self.split_resizing = false;
        let ratio = self.split_ratio;
        super::theme::remember(cx, |a| a.split_ratio = ratio);
        cx.notify();
    }

    /// Ends a resize and remembers the width for next launch.
    fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        self.sidebar_resizing = false;
        super::theme::save_sidebar_width(cx, self.sidebar_width);
    }

    /// What's happening now, in a line: a copy or install under way, else an
    /// agent that needs you or is working, else a GitHub problem, else the
    /// machines. Clicking opens it (or checks the machines). Hidden for now.
    #[allow(dead_code)]
    fn connection_card(&self, theme: &Theme, s: &Snapshot, cx: &mut Context<Self>) -> impl IntoElement {
        enum Click {
            Op(u64),
            Session(String),
            Settings,
            Check,
        }
        let machine_name = |id: &str| s.machines.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.to_string());
        let who = |x: &crate::fleet::sessions::SessionInfo| if x.agent_name.is_empty() { "A session".to_string() } else { x.agent_name.clone() };
        let running: Vec<&crate::fleet::model::Operation> = s.operations.iter().filter(|o| o.status == "running" && o.kind != "logs").collect();
        let needs_you = s.sessions.iter().find(|x| x.mark() == crate::fleet::sessions::Mark::NeedsYou);
        let working: Vec<&crate::fleet::sessions::SessionInfo> = s.sessions.iter().filter(|x| x.busy && x.status == "running").collect();
        let github_trouble = s.github.configured && (!s.github.live || s.github.scopes.iter().any(|sc| sc.error.is_some()));
        let mut progress = None;
        let (color, title, detail, click) = if let Some(op) = running.first() {
            progress = op.progress.clone();
            let detail = match (&op.progress, running.len()) {
                (Some(p), 1) => super::activity::progress_text(p),
                (Some(p), n) => format!("{} · {} more", super::activity::progress_text(p), n - 1),
                (None, 1) => "Running…".to_string(),
                (None, n) => format!("{} more running", n - 1),
            };
            (theme.accent, op.title.clone(), detail, Click::Op(op.id))
        } else if let Some(x) = needs_you {
            // With only one asking, say what it asks.
            let alone = s.sessions.iter().filter(|y| y.mark() == crate::fleet::sessions::Mark::NeedsYou).count() == 1;
            let detail = x.asks_text().filter(|_| alone).unwrap_or_else(|| x.title.clone());
            (theme.warning, format!("{} on {} needs you", who(x), machine_name(&x.machine_id)), detail, Click::Session(x.id.clone()))
        } else if let Some(x) = working.first() {
            let title = match working.len() {
                1 => format!("{} is working on {}", who(x), machine_name(&x.machine_id)),
                n => format!("{n} agents are working"),
            };
            (theme.accent, title, x.title.clone(), Click::Session(x.id.clone()))
        } else if github_trouble {
            let (color, title) = github_status(theme, s);
            (color, title, "Runner status from GitHub".to_string(), Click::Settings)
        } else {
            let total = s.machines.iter().filter(|m| !m.host.is_empty()).count();
            let offline = s.machines.iter().filter(|m| m.status == "offline").count();
            // Asleep: nothing's wrong, and it's not online either.
            let asleep = s.machines.iter().filter(|m| m.is_asleep()).count();
            // Off, versus on but needing something (a key, Remote Login, ...).
            let off = s.machines.iter().filter(|m| format::is_just_offline(m)).count();
            let stuck = offline - off;
            let title = match (total, offline + asleep) {
                (0, _) => "No machines yet".to_string(),
                (1, 0) => "Your machine is online".to_string(),
                (n, 0) => format!("All {n} machines online"),
                (n, _) => {
                    let mut parts = vec![format!("{} online", n.saturating_sub(offline + asleep))];
                    if asleep > 0 {
                        parts.push(format!("{asleep} asleep"));
                    }
                    if off > 0 {
                        parts.push(format!("{off} offline"));
                    }
                    if stuck > 0 {
                        parts.push(format!("{stuck} can't connect"));
                    }
                    parts.join(" · ")
                }
            };
            let detail = if s.check.running {
                "Refreshing…".to_string()
            } else {
                match s.check.finished_at {
                    Some(t) => format!("Updated {}", format::ago(Some(t))),
                    None => "Not updated yet".to_string(),
                }
            };
            let color = if offline > 0 { theme.warning } else if total > 0 { theme.success } else { theme.text_placeholder };
            (color, title, detail, Click::Check)
        };
        // Outer and inner padding, border, dot and gap.
        let text_w = self.sidebar_width - 60.;
        div().flex_none().p(px(10.)).border_t_1().border_color(theme.border_variant).child(
            div()
                .id("connection")
                .flex()
                .items_start()
                .gap(px(10.))
                .px(px(10.))
                .py(px(9.))
                .rounded(crate::ui::kit::corner(10.))
                .border_1()
                .border_color(theme.border_variant)
                .bg(theme.surface)
                .cursor_pointer()
                .hover(|st| st.border_color(theme.border))
                .child(div().pt(px(4.)).child(kit::dot(color, 8.)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(2.))
                        .child(div().w(px(text_w)).truncate().text_size(px(12.5)).text_color(theme.text).child(title))
                        .child(div().w(px(text_w)).truncate().text_size(px(11.)).text_color(theme.text_placeholder).child(detail))
                        .children(progress.map(|p| div().w(px(text_w)).pt(px(3.)).child(super::activity::progress_bar(theme, &p)))),
                )
                .on_click(cx.listener(move |this, _, window, cx| match &click {
                    Click::Op(id) => this.show_operation(*id, cx),
                    Click::Session(id) => this.navigate(Route::Session(id.clone()), window, cx),
                    Click::Settings => this.navigate(Route::Settings, window, cx),
                    Click::Check => this.engine.trigger_check(None),
                })),
        )
    }

    /// Settings and About, with the version, at the bottom of the sidebar.
    fn sidebar_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let footer_button = |id: &'static str, icon_name: &'static str, label: &'static str, route: Route, cx: &mut Context<Self>| {
            let active = self.route == route;
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(26.))
                .px(px(8.))
                .rounded(crate::ui::kit::corner(7.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(if active { theme.text } else { theme.text_muted })
                .when(active, |d| d.bg(theme.element_selected))
                .when(!active, |d| d.hover(|st| st.bg(theme.ghost_hover).text_color(theme.text)))
                .child(kit::color_icon(theme, icon_name, 13., if active { theme.text } else { theme.text_placeholder }))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.navigate(route.clone(), window, cx)))
        };
        let footer = div()
            .flex()
            .items_center()
            .gap(px(2.))
            .pt(px(8.))
            .child(footer_button("footer-settings", "settings", "Settings", Route::Settings, cx))
            .child(footer_button("footer-about", "info", "About", Route::About, cx))
            .child(div().flex_1())
            .child(match super::updates::get(cx).latest {
                // A newer version: says so, and About says how to get it.
                Some(update) => div()
                    .id("footer-update")
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(crate::ui::kit::corner(5.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(theme.text_accent)
                    .hover(|st| st.bg(theme.ghost_hover))
                    .child(kit::dot(theme.accent, 6.))
                    .child(format!("{} is out", update.version))
                    .tooltip(move |window, cx| kit::Tooltip::view(format!("Muxin {} is out. See how to update.", update.version).into(), window, cx))
                    .on_click(cx.listener(|this, _, window, cx| this.navigate(Route::About, window, cx)))
                    .into_any_element(),
                None => div().pr(px(6.)).font_family(mono_font()).text_size(px(11.)).text_color(theme.text_placeholder).child(format!("v{}", env!("CARGO_PKG_VERSION"))).into_any_element(),
            });
        div().flex_none().px(px(10.)).pb(px(10.)).border_t_1().border_color(theme.border_variant).child(footer)
    }

    // -----------------------------------------------------------------------
    // Toolbar and overlays

    /// Hides or shows the sidebar, and remembers it.
    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_hidden = !self.sidebar_hidden;
        let hidden = self.sidebar_hidden;
        super::theme::remember(cx, |a| a.sidebar_hidden = hidden);
        cx.notify();
    }

    fn render_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let s = self.snapshot.clone();
        let (section, mut title) = route_title(&s, &self.route);
        // A shared machine goes by its name.
        if let Route::Shared(id) = &self.route
            && let Some(j) = self.joined.iter().find(|j| &j.id == id && j.info.whole_machine)
        {
            title = j.info.title.clone();
        }
        // Without the sidebar, the macOS window buttons sit on this bar.
        let traffic_lights = self.sidebar_hidden && cfg!(target_os = "macos") && !window.is_fullscreen();
        // A desktop's page without the sidebar: its tabs take the title's place.
        let tabs = match &self.route {
            Route::Desktop(id) if self.sidebar_hidden && cx.global::<super::theme::Appearance>().desktop_tabs => {
                // What the rest of the bar takes, about: its padding, the
                // sidebar button, Back and Forward, the gaps, + and Add machine,
                // and the window's own buttons where Muxin draws them.
                let buttons = if super::frame::window_buttons(window, cx).is_some() { 140. } else { 0. };
                let taken = if traffic_lights { crate::ui::zoom::fixed(86.) } else { 16. } + 16. + 28. + 58. + 40. + 32. + 130. + buttons;
                let room = points(window.viewport_size().width) - taken;
                let id = id.clone();
                Some(self.desktop_tabs(&id, room, &theme, cx))
            }
            _ => None,
        };
        let breadcrumb = tabs.is_none().then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w(px(0.))
                .text_size(px(13.5))
                .when_some(section, |d, sec| d.child(div().text_color(theme.text_placeholder).child(sec)).child(div().text_color(theme.text_placeholder).child("›")))
                .child(div().truncate().font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child(title))
        });
        div()
            .id("toolbar")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.))
            .h(px(52.))
            .pl(px(if traffic_lights { crate::ui::zoom::fixed(86.) } else { 16. }))
            .pr(px(16.))
            .border_b_1()
            .border_color(theme.border_variant)
            // The whole bar moves the window (except its buttons), like a title bar.
            .on_mouse_down(gpui::MouseButton::Left, |e: &gpui::MouseDownEvent, window, _| super::title_bar_press(e, window))
            .on_mouse_down(gpui::MouseButton::Right, |e: &gpui::MouseDownEvent, window, _| super::frame::title_bar_menu(e, window))
            .child(
                Button::icon_only("toggle-sidebar", "panel-left")
                    .tooltip(tip(if self.sidebar_hidden { "Show sidebar" } else { "Hide sidebar" }, &super::shortcuts::label_for(cx, "sidebar")))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(2.))
                    .child(
                        Button::icon_only("back", "arrow-left")
                            .tooltip(tip("Back", &super::shortcuts::label_for(cx, "back")))
                            .disabled(self.back.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.go_back(&GoBack, window, cx))),
                    )
                    .child(
                        Button::icon_only("forward", "arrow-right")
                            .tooltip(tip("Forward", &super::shortcuts::label_for(cx, "forward")))
                            .disabled(self.forward.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| this.go_forward(&GoForward, window, cx))),
                    ),
            )
            .children(breadcrumb)
            .children(tabs)
            .child(div().flex_1())
            // GitHub and the machine checks run by themselves; ⇧⌘R, ⌘R and the menu still force them.
            .child(
                Button::new("toolbar-add-machine", "Add machine")
                    .style(ButtonStyle::Primary)
                    .icon("plus")
                    .map(|b| match super::shortcuts::label_for(cx, "add-machine") {
                        k if self.show_keys && !k.is_empty() => b.key_hint(k),
                        _ => b,
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.show_add_machine(window, cx))),
            )
            .children(super::frame::window_buttons(window, cx))
    }

    fn render_notice(&self, theme: &Theme) -> Option<AnyElement> {
        let n = self.notice.as_ref()?;
        let color = if n.error { theme.error } else { theme.success };
        Some(
            div()
                .absolute()
                .bottom(px(18.))
                .right(px(18.))
                .child(
                    div()
                        .w(px(400.))
                        .flex()
                        .items_start()
                        .gap(px(10.))
                        .px(px(14.))
                        .py(px(11.))
                        .rounded(crate::ui::kit::corner(10.))
                        .bg(theme.elevated)
                        .border_1()
                        .border_color(theme.border)
                        .when(!crate::ui::kit::square(), |d| d.shadow_lg())
                        .text_size(px(12.5))
                        .text_color(theme.text)
                        .child(div().flex_none().w(px(3.)).h(px(16.)).rounded_full().bg(color))
                        .child(div().flex_1().min_w(px(0.)).whitespace_normal().child(n.text.clone())),
                )
                .into_any_element(),
        )
    }

    /// A machine's desktop: its toolbar (status, network, resolution, open in
    /// a window, close), then the screen.
    fn render_desktop(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.desktops.contains_key(id) {
            self.on_route_changed(window, cx);
        }
        let Some(view) = self.desktops.get(id).cloned() else { return div().into_any_element() };
        let (pop, close) = (id.to_string(), id.to_string());
        let machine = self.snapshot.machines.iter().find(|m| m.id == id);
        let shown = view.read(cx).display().map(str::to_string);
        let virtual_shown = shown.clone().filter(|d| machine.is_some_and(|m| m.displays.iter().any(|x| &x.id == d && x.is_added())));
        // Virtual monitors: Linux and Macs (Windows needs a display driver).
        let can_add = machine.is_some_and(|m| !m.platform.starts_with("windows")) && !self.snapshot.demo;
        // Words and icons, or just the icons when the bar is narrow (their
        // words on hover).
        let narrow = view.read(cx).narrow();
        let button = |id: &'static str, label: &'static str, glyph: &'static str| {
            if narrow { Button::icon_only(id, glyph).tooltip(label) } else { Button::new(id, label).style(ButtonStyle::Ghost).icon(glyph) }
        };
        let mut extra = Vec::new();
        if let Some(display) = virtual_shown {
            let mid = id.to_string();
            extra.push(
                button("desktop-remove-monitor", "Remove monitor", "trash-2")
                    .on_click(cx.listener(move |this, _, window, cx| this.remove_display(mid.clone(), display.clone(), window, cx)))
                    .into_any_element(),
            );
        } else if can_add {
            let mid = id.to_string();
            extra.push(
                button("desktop-add-monitor", "Add monitor", "plus")
                    .on_click(cx.listener(move |this, _, window, cx| this.show_add_display(mid.clone(), window, cx)))
                    .into_any_element(),
            );
        }
        // Its apps, each as a window of its own here.
        if machine.is_some() && !self.snapshot.demo {
            let mid = id.to_string();
            extra.push(
                button("desktop-apps", "Apps", "layout-grid")
                    .tooltip("Open one of its apps in a window of its own")
                    .on_click(cx.listener(move |this, e: &gpui::ClickEvent, _, cx| this.show_apps(&mid, e.position(), cx)))
                    .into_any_element(),
            );
        }
        extra.extend(vec![
            button("desktop-window", "Open in window", "external-link")
                .on_click(cx.listener(move |this, _, window, cx| this.pop_out_desktop(&pop, window, cx)))
                .into_any_element(),
            button("desktop-close", "Close", "x")
                .on_click(cx.listener(move |this, _, window, cx| this.close_desktop(&close, window, cx)))
                .into_any_element(),
        ]);
        let root = cx.entity().downgrade();
        let menu: super::desktop::DisplayMenu = std::rc::Rc::new(move |machine: &str, display: &str, at, _window, cx| {
            let target = super::menu::MenuTarget::Display { machine: machine.to_string(), display: display.to_string() };
            let _ = root.update(cx, |this, cx| this.open_menu(target, at, cx));
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(super::desktop::toolbar_with_menu(&view, extra, Some(menu), cx))
            .child(div().flex_1().min_h(px(0.)).child(view))
            .into_any_element()
    }

    /// The open desktops (each under its machine in the sidebar), in the
    /// sidebar's order.
    pub(super) fn open_desktops<'a>(s: &'a Snapshot, cx: &App) -> Vec<&'a Machine> {
        let open = &cx.global::<super::theme::Appearance>().desktops;
        Self::machine_order(s, cx).into_iter().filter(|m| open.contains(&m.id)).collect()
    }

    /// A machine whose desktop could open as another tab: it has one, it
    /// isn't this computer, and it isn't open yet (here or in a window).
    pub(super) fn desktop_to_open(m: &Machine, cx: &App) -> bool {
        let a = cx.global::<super::theme::Appearance>();
        format::has_desktop(m) && !m.local && !a.desktops.contains(&m.id) && !a.desktop_windows.contains(&m.id)
    }

    /// The next (or previous) open desktop, going round; from another page,
    /// the first (or last) one.
    fn step_desktop(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = Self::open_desktops(&self.snapshot, cx).into_iter().map(|m| m.id.clone()).collect();
        let at = match &self.route {
            Route::Desktop(id) => ids.iter().position(|x| x == id),
            _ => None,
        };
        if let Some(id) = step_round(&ids, at, step).cloned() {
            self.navigate(Route::Desktop(id), window, cx);
        }
    }

    /// The open desktops as tabs, in place of the title on a desktop's page
    /// while the sidebar is hidden: a click shows one (they all keep
    /// streaming, so it's at once, on the monitor it showed), × or a middle
    /// click closes it, and + opens another machine's. `room` is about the
    /// width they have.
    fn desktop_tabs(&self, shown: &str, room: f32, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let open: Vec<(String, String, gpui::Div)> = Self::open_desktops(&self.snapshot, cx).into_iter().map(|m| (m.id.clone(), m.name.clone(), format::machine_badge(m, 16.))).collect();
        let more = self.snapshot.machines.iter().any(|m| Self::desktop_to_open(m, cx));
        // Each tab's name, cut to its share of the room (its icon, ×
        // and padding take about 56).
        let share = (room / open.len().max(1) as f32).min(240.);
        let chars = (((share - 56.) / (12.5 * 0.62)) as usize).max(4);
        let tabs: Vec<AnyElement> = open
            .into_iter()
            .map(|(id, name, badge)| {
                let on = id == shown;
                let label = ellipsize(&name, chars);
                let cut = label != name;
                let (go, close, middle, menu_id) = (id.clone(), id.clone(), id.clone(), id.clone());
                div()
                    .id(SharedString::from(format!("desktop-tab-{id}")))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .pl(px(6.))
                    .pr(px(4.))
                    .rounded(crate::ui::kit::corner(6.))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .whitespace_nowrap()
                    .when(on, |d| d.bg(theme.element_selected).text_color(theme.text))
                    .when(!on, |d| d.text_color(theme.text_muted).hover(|st| st.bg(theme.ghost_hover)))
                    .when(cut, |d| d.tooltip(move |window, cx| kit::Tooltip::view(name.clone().into(), window, cx)))
                    .child(badge)
                    .child(label)
                    .child(
                        div()
                            .id(SharedString::from(format!("desktop-tab-x-{id}")))
                            .size(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(crate::ui::kit::corner(4.))
                            // Always there (only on hover, it went unseen).
                            .hover(|st| st.bg(theme.ghost_hover))
                            .tooltip(|window, cx| kit::Tooltip::view("Close the desktop".into(), window, cx))
                            .child(icon("x", 12., theme.text_placeholder))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_desktop_tab(&close, window, cx)
                            })),
                    )
                    .on_mouse_down(MouseButton::Right, super::menu::on_right_click(move || super::menu::MenuTarget::Machine(menu_id.clone()), cx))
                    .on_mouse_up(MouseButton::Middle, cx.listener(move |this, _, window, cx| this.close_desktop_tab(&middle, window, cx)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.route != Route::Desktop(go.clone()) {
                            this.navigate(Route::Desktop(go.clone()), window, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        div()
            .id("desktop-tabs")
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w(px(0.))
            .overflow_hidden()
            .child(
                div()
                    .id("desktop-tabs-strip")
                    .flex()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(crate::ui::kit::corner(8.))
                    .bg(theme.element)
                    .children(tabs),
            )
            .when(more, |d| {
                d.child(
                    Button::icon_only("desktop-tab-add", "plus")
                        .tooltip("Open another machine's desktop")
                        .on_click(cx.listener(|this, e: &ClickEvent, _, cx| this.open_menu(super::menu::MenuTarget::OpenDesktop, e.position(), cx))),
                )
            })
            .into_any_element()
    }

    /// Closes a desktop from its tab. The one on screen gives way to the tab
    /// beside it (the next, else the one before), so the tabs stay; the last
    /// one goes to its machine's page.
    fn close_desktop_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let beside = match &self.route {
            Route::Desktop(shown) if shown == id => {
                let ids: Vec<String> = Self::open_desktops(&self.snapshot, cx).into_iter().map(|m| m.id.clone()).collect();
                ids.iter().position(|x| x == id).and_then(|at| ids.get(at + 1).or_else(|| at.checked_sub(1).and_then(|i| ids.get(i)))).cloned()
            }
            _ => None,
        };
        if let Some(next) = beside {
            self.navigate(Route::Desktop(next), window, cx);
        }
        self.close_desktop(id, window, cx);
    }

    /// Lists a machine's desktop in the sidebar, under the machine.
    fn pin_desktop(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        if !cx.global::<super::theme::Appearance>().desktops.iter().any(|d| d == machine_id) {
            let id = machine_id.to_string();
            super::theme::remember(cx, |a| a.desktops.push(id));
        }
    }

    /// Closes a desktop: out of the sidebar, its stream stopped.
    pub(super) fn close_desktop(&mut self, machine_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = machine_id.to_string();
        super::theme::remember(cx, |a| a.desktops.retain(|d| *d != id));
        self.desktops.remove(machine_id);
        if self.route == Route::Desktop(machine_id.to_string()) {
            self.navigate(Route::Machine(machine_id.to_string()), window, cx);
        } else {
            cx.notify();
        }
    }

    /// The desktop beside a session's terminal becomes its own item in the
    /// sidebar (the same stream: nothing reconnects).
    pub(super) fn desktop_to_sidebar(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let machine = session_id.split('/').next().unwrap_or_default().to_string();
        self.pin_desktop(&machine, cx);
        if let Some(key) = self.page_split(session_id) {
            self.split.remove(&key);
        }
        self.navigate(Route::Desktop(machine), window, cx);
    }

    /// A desktop's item in the sidebar, under its machine. One that isn't
    /// `opened` (only offered, see `desktops_only`) is dimmed, with nothing to close.
    fn desktop_row(&self, theme: &Theme, m: &Machine, opened: bool, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (open, close) = (m.id.clone(), m.id.clone());
        let (from, to) = format::machine_tile(m);
        // Its main monitor: the size, and its menu on right-click (no Remove: it's real).
        let main = m.displays.iter().find(|d| d.main && d.id != "all").cloned();
        let size = main.as_ref().map(|d| format!("{}×{}", d.width as u32, d.height as u32));
        let right_click = main.map(|d| {
            let (machine, display) = (m.id.clone(), d.id);
            super::menu::on_right_click(move || super::menu::MenuTarget::Display { machine: machine.clone(), display: display.clone() }, cx)
        });
        div()
            .id(SharedString::from(format!("side-d-{}", m.id)))
            .group("desktop-row")
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .when(!opened, |d| d.tooltip(|window, cx| kit::Tooltip::view("Open the desktop".into(), window, cx)))
            .child(div().flex_none().when(!opened, |d| d.opacity(0.5)).child(kit::tile("monitor", from, to, 16.)))
            .child(div().flex_1().text_size(px(12.5)).text_color(if selected { theme.text } else if opened { theme.text_muted } else { theme.text_placeholder }).child("Desktop"))
            // The size lines up with the monitors' below; the close button
            // takes its place on hover.
            .children(size.map(|s| div().flex_none().font_family(mono_font()).text_size(px(10.5)).text_color(theme.text_placeholder).when(opened, |d| d.group_hover("desktop-row", |st| st.invisible())).child(s)))
            .children(opened.then(|| {
                div()
                    .id(SharedString::from(format!("side-d-x-{}", m.id)))
                    .absolute()
                    .right(px(8.))
                    .invisible()
                    .group_hover("desktop-row", |st| st.visible())
                    .tooltip(|window, cx| kit::Tooltip::view("Close the desktop".into(), window, cx))
                    .child(icon("x", 12., theme.text_placeholder))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_desktop(&close, window, cx)
                    }))
            }))
            .when_some(right_click, |el, f| el.on_mouse_down(MouseButton::Right, f))
            // Its main monitor (the virtual ones are listed below it).
            .on_click(cx.listener(move |this, _, window, cx| this.show_display(open.clone(), None, window, cx)))
    }

    /// A machine's open Logs or Services page in the sidebar (with what it
    /// shows, when there's something to say); × closes it.
    #[allow(clippy::too_many_arguments)]
    fn tool_row(&self, theme: &Theme, m: &Machine, route: Route, icon_name: &'static str, label: &'static str, shown: Option<String>, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.route == route;
        let (open, close) = (route.clone(), route);
        let (from, to) = format::machine_tile(m);
        let group = SharedString::from(format!("tool-row-{label}"));
        let hover = group.clone();
        div()
            .id(SharedString::from(format!("side-{label}-{}", m.id)))
            .group(group.clone())
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme.element_selected))
            .when(!selected, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .child(kit::tile(icon_name, from, to, 16.))
            .child(div().flex_none().text_size(px(12.5)).text_color(if selected { theme.text } else { theme.text_muted }).child(label))
            .child(div().flex_1())
            .children(shown.map(|s| {
                let w = (self.row_width() - 20. - 30. - 16. - 16. - 60. - 16.).max(30.);
                let hover = hover.clone();
                div().w(px(w)).flex().justify_end().group_hover(hover, |st| st.invisible()).child(div().max_w(px(w)).truncate().text_size(px(11.)).text_color(theme.text_placeholder).child(s))
            }))
            .child(
                div()
                    .id(SharedString::from(format!("side-{label}-x-{}", m.id)))
                    .absolute()
                    .right(px(8.))
                    .invisible()
                    .group_hover(group, |st| st.visible())
                    .tooltip(move |window, cx| kit::Tooltip::view(format!("Close {}", label.to_lowercase()).into(), window, cx))
                    .child(icon("x", 12., theme.text_placeholder))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tool(&close, window, cx)
                    })),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(open.clone(), window, cx)))
    }

    /// Closes a machine's Logs or Services page (logs stop following).
    pub(super) fn close_tool(&mut self, route: &Route, window: &mut Window, cx: &mut Context<Self>) {
        let machine = match route {
            Route::Logs(id) => {
                self.logs.remove(id);
                id.clone()
            }
            Route::Services(id) => {
                self.service_pages.remove(id);
                id.clone()
            }
            _ => return,
        };
        if &self.route == route {
            self.navigate(Route::Machine(machine), window, cx);
        }
        cx.notify();
    }

    /// The machine's log viewer, opened if it isn't.
    pub(super) fn logs_view(&mut self, machine: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<super::logs::LogsView> {
        let engine = self.engine.clone();
        self.logs.entry(machine.to_string()).or_insert_with(|| cx.new(|cx| super::logs::LogsView::new(engine, machine.to_string(), window, cx))).clone()
    }

    /// A virtual monitor's item in the sidebar, under its machine: opens the
    /// desktop page on it.
    fn monitor_row(&self, theme: &Theme, m: &Machine, d: &crate::fleet::model::DisplayInfo, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let (machine, display) = (m.id.clone(), d.id.clone());
        let remove = (m.id.clone(), d.id.clone());
        let (from, to) = format::machine_tile(m);
        div()
            .id(SharedString::from(format!("side-v-{}-{}", m.id, d.id)))
            .group("monitor-row")
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .when(selected, |el| el.bg(theme.element_selected))
            .when(!selected, |el| el.hover(|st| st.bg(theme.ghost_hover)))
            .child(kit::tile("monitor", from, to, 16.))
            // An explicit width: GPUI 0.2 only ellipsizes text whose width it knows.
            .child(div().w(px((self.row_width() - 20. - 30. - 16. - 16. - 74. - 52.).max(40.))).truncate().text_size(px(12.5)).text_color(if selected { theme.text } else { theme.text_muted }).child(d.name.clone()))
            .child(div().flex_1())
            // Which ones Muxin added (and the × takes away).
            .child(kit::pill("virtual", theme.accent))
            .child(div().flex_none().font_family(mono_font()).text_size(px(10.5)).text_color(theme.text_placeholder).group_hover("monitor-row", |st| st.invisible()).child(format!("{}×{}", d.width as u32, d.height as u32)))
            // On hover, in place of the size: unplug it.
            .child(
                div()
                    .id(SharedString::from(format!("side-v-x-{}-{}", m.id, d.id)))
                    .absolute()
                    .right(px(8.))
                    .invisible()
                    .group_hover("monitor-row", |st| st.visible())
                    .tooltip(|window, cx| kit::Tooltip::view("Remove this virtual monitor".into(), window, cx))
                    .child(icon("x", 12., theme.text_placeholder))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.remove_display(remove.0.clone(), remove.1.clone(), window, cx)
                    })),
            )
            .on_mouse_down(MouseButton::Right, {
                let (machine, display) = (m.id.clone(), d.id.clone());
                super::menu::on_right_click(move || super::menu::MenuTarget::Display { machine: machine.clone(), display: display.clone() }, cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| this.show_display(machine.clone(), Some(display.clone()), window, cx)))
    }

    /// The Apps menu for a machine: its apps' windows, looked up as it opens.
    pub(super) fn show_apps(&mut self, machine_id: &str, position: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        self.app_windows.insert(machine_id.to_string(), None);
        self.open_menu(super::menu::MenuTarget::Apps(machine_id.to_string()), position, cx);
        let (engine, id) = (self.engine.clone(), machine_id.to_string());
        let job = engine.runtime().spawn({
            let (engine, id) = (engine.clone(), id.clone());
            async move { engine.app_windows(&id).await }
        });
        cx.spawn(async move |this, cx| {
            let found = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.app_windows.insert(id, Some(found));
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens one of a machine's apps' windows as a window of its own here.
    pub(super) fn open_app_window(&mut self, machine_id: String, app: crate::fleet::desktop::AppWindowInfo, cx: &mut Context<Self>) {
        let name = self.snapshot.machines.iter().find(|m| m.id == machine_id).map(|m| m.name.clone()).unwrap_or_else(|| machine_id.clone());
        super::desktop::open_app_window(self.engine.clone(), machine_id, app, name, cx);
    }

    /// Moves a machine's desktop into a window of its own (and out of this one).
    pub(super) fn pop_out_desktop(&mut self, machine_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let display = self.desktops.get(machine_id).and_then(|v| v.read(cx).display().map(str::to_string));
        let id = machine_id.to_string();
        super::theme::remember(cx, |a| a.desktops.retain(|d| *d != id));
        self.desktops.remove(machine_id);
        self.open_desktop_window(machine_id, display, window, cx);
        match self.route.clone() {
            Route::Desktop(_) => self.navigate(Route::Machine(machine_id.to_string()), window, cx),
            Route::Session(sid) => {
                if let Some(key) = self.page_split(&sid) {
                    self.split.remove(&key);
                }
                self.on_route_changed(window, cx);
            }
            _ => {}
        }
    }

    /// Folds a machine in the sidebar, or opens it again. Kept between launches.
    fn toggle_folded(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(machine_id) {
            self.collapsed.insert(machine_id.to_string());
        }
        let mut folded: Vec<String> = self.collapsed.iter().cloned().collect();
        folded.sort();
        super::theme::remember(cx, |a| a.folded_machines = folded);
        cx.notify();
    }

    /// Opens a machine's desktop in a window of its own, and keeps it listed
    /// under its machine here: until the user closes that window (or the
    /// item), not when Muxin quits with it open, so it's there next time.
    fn open_desktop_window(&mut self, machine_id: &str, display: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.snapshot.machines.iter().find(|m| m.id == machine_id).map(|m| m.name.clone()).unwrap_or_else(|| machine_id.to_string());
        // On the screen this window is on (not always the main one).
        let on = window.display(cx).map(|d| d.id());
        let (root, id) = (cx.entity().downgrade(), machine_id.to_string());
        let closed: std::rc::Rc<dyn Fn(&mut App)> = std::rc::Rc::new(move |cx| {
            let _ = root.update(cx, |this, cx| this.forget_desktop_window(&id, cx));
        });
        let Some(opened) = super::desktop::open_window(self.engine.clone(), machine_id.to_string(), display, name, on, Some(closed), cx) else { return };
        if let Ok(page) = opened.update(cx, |_, _, cx| cx.entity()) {
            let id = opened.window_id();
            let machine = machine_id.to_string();
            let gone = cx.observe_release(&page, move |this, _, cx| {
                this.desktop_windows.retain(|(_, w)| w.window_id() != id);
                // Closed by the user, however (its close button, a shortcut):
                // no longer listed. Not when Muxin quits with it open.
                if !super::SHUTTING_DOWN.load(std::sync::atomic::Ordering::Relaxed) && !this.desktop_windows.iter().any(|(m, _)| *m == machine) {
                    this.forget_desktop_window(&machine, cx);
                }
                cx.notify();
            });
            self._subscriptions.push(gone);
        }
        self.desktop_windows.push((machine_id.to_string(), opened));
        let id = machine_id.to_string();
        if !cx.global::<super::theme::Appearance>().desktop_windows.contains(&id) {
            super::theme::remember(cx, |a| a.desktop_windows.push(id));
        }
        cx.notify();
    }

    /// A machine's desktop window was closed by the user: no longer listed.
    fn forget_desktop_window(&mut self, machine_id: &str, cx: &mut Context<Self>) {
        let id = machine_id.to_string();
        super::theme::remember(cx, |a| a.desktop_windows.retain(|d| *d != id));
        cx.notify();
    }

    /// Brings a machine's desktop window forward, when it has one. Whether it did.
    pub(super) fn raise_desktop_window(&mut self, machine_id: &str, cx: &mut Context<Self>) -> bool {
        let Some(window) = self.desktop_windows.iter().rev().find(|(id, _)| id == machine_id).map(|(_, w)| *w) else { return false };
        window.update(cx, |_, window, _| window.activate_window()).is_ok()
    }

    /// A desktop that's in a window of its own, under its machine in the
    /// sidebar: a click brings that window forward; × closes it.
    fn desktop_window_row(&self, theme: &Theme, m: &Machine, cx: &mut Context<Self>) -> impl IntoElement {
        let (open, close) = (m.id.clone(), m.id.clone());
        let (from, to) = format::machine_tile(m);
        div()
            .id(SharedString::from(format!("side-dw-{}", m.id)))
            .group("desktop-window-row")
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .mx(px(10.))
            .pl(px(CHILD_PAD))
            .pr(px(8.))
            .rounded(crate::ui::kit::corner(7.))
            .cursor_pointer()
            .hover(|st| st.bg(theme.ghost_hover))
            .tooltip(|window, cx| kit::Tooltip::view("In a window of its own: click to bring it forward".into(), window, cx))
            .child(kit::tile("monitor", from, to, 16.))
            .child(div().flex_1().text_size(px(12.5)).text_color(theme.text_muted).child("Desktop"))
            // (The close button takes its place on hover.)
            .child(div().flex_none().group_hover("desktop-window-row", |st| st.invisible()).child(icon("external-link", 12., theme.text_placeholder)))
            .child(
                div()
                    .id(SharedString::from(format!("side-dw-x-{}", m.id)))
                    .absolute()
                    .right(px(8.))
                    .invisible()
                    .group_hover("desktop-window-row", |st| st.visible())
                    .child(icon("x", 12., theme.text_placeholder))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let windows: Vec<_> = this.desktop_windows.iter().filter(|(id, _)| *id == close).map(|(_, w)| *w).collect();
                        for window in windows {
                            let _ = window.update(cx, |_, window, _| window.remove_window());
                        }
                        this.forget_desktop_window(&close, cx);
                    })),
            )
            // Its window, forward; opened again when it isn't open (Muxin was
            // quit with it open).
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.raise_desktop_window(&open, cx) {
                    this.open_desktop_window(&open, None, window, cx);
                }
            }))
    }

    /// Shows or hides a machine's desktop next to a session's terminal.
    pub(super) fn toggle_split(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.page_split(session_id) {
            Some(key) => {
                self.split.remove(&key);
            }
            None => {
                self.split.insert(session_id.to_string());
            }
        }
        self.on_route_changed(window, cx);
    }

    /// The desktop shown next to a session's terminal, if it's split.
    pub(super) fn split_desktop(&self, session_id: &str) -> Option<Entity<super::desktop::DesktopView>> {
        self.page_split(session_id)?;
        self.desktops.get(session_id.split('/').next().unwrap_or_default()).cloned()
    }

    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match self.route.clone() {
            Route::Overview => self.render_overview(window, cx).into_any_element(),
            Route::Jobs => self.render_jobs(cx).into_any_element(),
            Route::Workspaces => self.render_workspaces(cx).into_any_element(),
            Route::Boxes => self.render_boxes(cx).into_any_element(),
            Route::Workspace(id) => self.render_workspace(&id, cx),
            Route::Activity => self.render_activity(cx).into_any_element(),
            Route::Usage => self.render_usage(cx),
            Route::Run => self.render_run(window, cx),
            Route::Schedules => self.render_schedules(window, cx),
            Route::Machine(id) => self.render_machine(&id, cx),
            Route::Runner(id) => self.render_runner(&id, cx),
            Route::Session(id) => self.render_session(&id, window, cx),
            Route::Desktop(id) => self.render_desktop(&id, window, cx),
            Route::Logs(id) => match self.logs.get(&id).cloned() {
                Some(view) => view.into_any_element(),
                None => {
                    self.on_route_changed(window, cx);
                    div().into_any_element()
                }
            },
            Route::Services(id) => match self.service_pages.get(&id).cloned() {
                Some(view) => view.into_any_element(),
                None => {
                    self.on_route_changed(window, cx);
                    div().into_any_element()
                }
            },
            Route::About => self.render_about(cx),
            Route::Shared(id) => self.render_joined(&id, cx),
            Route::Github | Route::GithubRepo(_) | Route::GithubItem(..) => self.render_github(window, cx),
            Route::Settings => match &self.settings {
                Some(page) => page.clone().into_any_element(),
                None => {
                    self.on_route_changed(window, cx);
                    div().into_any_element()
                }
            },
        }
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::zoom::apply(window);
        if let Some(link) = self.pending_join.take() {
            let _ = self.show_join(Some(link), window, cx);
        }
        let theme = cx.theme();
        // A drag released outside the window never reaches `on_drop`.
        if self.sidebar_resizing && !cx.has_active_drag() {
            self.finish_sidebar_resize(cx);
        }
        if self.split_resizing && !cx.has_active_drag() {
            self.finish_split_resize(cx);
        }
        self.content_width = points(window.viewport_size().width) - if self.sidebar_hidden { 0. } else { self.sidebar_width } - 56.;
        self.pace_terminals(cx);
        // Switching away with ⌘ held (⌘Tab): its release never arrives here.
        let was_active = std::mem::replace(&mut self.window_active, window.is_window_active());
        // No notification for the session you're looking at.
        super::notify::set_in_front(match &self.route {
            Route::Session(id) if self.window_active => Some(id.clone()),
            _ => None,
        });
        if was_active && !self.window_active {
            self.show_keys = false;
            self.keys_soon = None;
        }
        if std::mem::take(&mut self.refocus) {
            // Moved to another pane of a split: its terminal; else the page.
            self.focus_page(window, cx);
        }
        let window_height = points(window.viewport_size().height);
        // Dialogs sit lower on tall windows and scroll when they don't fit.
        let modal_top = if window_height > 800. { 96. } else { 40. };
        let modal_max_height = (window_height - modal_top - 24.).max(200.);
        let page = self.render_page(window, cx);
        // Someone asking to join a share: over whatever page shows.
        let knocks = self.knock_cards(cx);
        let modal = self.modal.as_ref().map(|m| match m {
            Modal::AddMachine(d) => d.clone().into_any_element(),
            Modal::Install(d) => d.clone().into_any_element(),
            Modal::Confirm(d) => d.clone().into_any_element(),
            Modal::NewWorkspace(d) => d.clone().into_any_element(),
            Modal::NewSession(d) => d.clone().into_any_element(),
            Modal::Copy(d) => d.clone().into_any_element(),
            Modal::Cloud(d) => d.clone().into_any_element(),
            Modal::Vm(d) => d.clone().into_any_element(),
            Modal::Schedule(d) => d.clone().into_any_element(),
            Modal::NewBox(d) => d.clone().into_any_element(),
            Modal::Move(d) => d.clone().into_any_element(),
            Modal::Rename(d) => d.clone().into_any_element(),
            Modal::Snippet(d) => d.clone().into_any_element(),
            #[cfg(feature = "recipes")]
            Modal::Recipe(d) => d.clone().into_any_element(),
            Modal::AddDisplay(d) => d.clone().into_any_element(),
            Modal::MonitorPassword(d) => d.clone().into_any_element(),
            Modal::Power(d) => d.clone().into_any_element(),
            Modal::Share(d) => d.clone().into_any_element(),
            Modal::Join(d) => d.clone().into_any_element(),
            Modal::Licenses(d) => d.clone().into_any_element(),
        });
        let notice = self.render_notice(&theme);
        let menu = self.render_menu(&theme, window, cx);
        let palette = self.render_palette(&theme, window_height, cx);
        // The spinners turn over the window (spin.rs), unless something lies
        // over the page that they'd show through. (The menu is drawn after.)
        super::spin::drawing_again(modal.is_some() || palette.is_some() || notice.is_some() || !knocks.is_empty() || self.peek.is_some());

        div()
            .id("workspace")
            .key_context(WORKSPACE)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::check_now))
            .on_action(cx.listener(Self::sync_github))
            .on_action(cx.listener(Self::show_overview))
            .on_action(cx.listener(Self::show_jobs))
            .on_action(cx.listener(|this, _: &ShowWorkspaces, window, cx| this.navigate(Route::Workspaces, window, cx)))
            .on_action(cx.listener(|this, _: &ShowBoxes, window, cx| this.navigate(Route::Boxes, window, cx)))
            .on_action(cx.listener(|this, _: &ShowGithub, window, cx| this.navigate(Route::Github, window, cx)))
            .on_action(cx.listener(|this, _: &ShowUsage, window, cx| this.navigate(Route::Usage, window, cx)))
            .on_action(cx.listener(|this, _: &ShowRun, window, cx| this.navigate(Route::Run, window, cx)))
            .on_action(cx.listener(|this, _: &ShowSchedules, window, cx| this.navigate(Route::Schedules, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine1, window, cx| this.go_to_machine(1, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine2, window, cx| this.go_to_machine(2, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine3, window, cx| this.go_to_machine(3, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine4, window, cx| this.go_to_machine(4, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine5, window, cx| this.go_to_machine(5, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine6, window, cx| this.go_to_machine(6, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine7, window, cx| this.go_to_machine(7, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine8, window, cx| this.go_to_machine(8, window, cx)))
            .on_action(cx.listener(|this, _: &GoToMachine9, window, cx| this.go_to_machine(9, window, cx)))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::check_for_updates))
            .on_action(cx.listener(Self::show_shortcuts))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::go_forward))
            .on_action(cx.listener(Self::toggle_activity))
            .on_action(cx.listener(Self::add_machine))
            .on_action(cx.listener(Self::join_share))
            .on_action(cx.listener(Self::new_session))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split_session(false, window, cx)))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| this.split_session(true, window, cx)))
            .on_action(cx.listener(|this, _: &NextPane, window, cx| this.step_pane(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousPane, window, cx| this.step_pane(-1, window, cx)))
            .on_action(cx.listener(|this, _: &ClosePane, window, cx| this.close_shown_pane(window, cx)))
            .on_action(cx.listener(|this, _: &ZoomPane, _, cx| this.toggle_zoom(cx)))
            .on_action(cx.listener(|this, _: &NextSession, window, cx| this.step_session(1, false, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousSession, window, cx| this.step_session(-1, false, window, cx)))
            .on_action(cx.listener(|this, _: &NextAgent, window, cx| this.step_session(1, true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousAgent, window, cx| this.step_session(-1, true, window, cx)))
            .on_action(cx.listener(|this, _: &NextDesktop, window, cx| this.step_desktop(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousDesktop, window, cx| this.step_desktop(-1, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession1, window, cx| this.go_to_session(1, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession2, window, cx| this.go_to_session(2, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession3, window, cx| this.go_to_session(3, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession4, window, cx| this.go_to_session(4, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession5, window, cx| this.go_to_session(5, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession6, window, cx| this.go_to_session(6, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession7, window, cx| this.go_to_session(7, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession8, window, cx| this.go_to_session(8, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSession9, window, cx| this.go_to_session(9, window, cx)))
            .on_action(cx.listener(|this, _: &RenameShown, window, cx| this.rename_shown(window, cx)))
            .on_action(cx.listener(|this, _: &EndSession, window, cx| this.end_shown_session(window, cx)))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| this.open_palette(false, window, cx)))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| this.open_palette(true, window, cx)))
            .on_action(cx.listener(|this, _: &ShowAbout, window, cx| this.navigate(Route::About, window, cx)))
            .on_action(cx.listener(|this, _: &SignInGitHub, window, cx| {
                // GitHub CLI's browser sign-in, in a terminal on this computer.
                match this.snapshot.machines.iter().find(|m| m.host == "local").map(|m| m.id.clone()) {
                    Some(id) => this.gh_cli_sign_in(&id, window, cx),
                    None => this.notify_user("Add this computer as a machine first (host \"local\"), or run `gh auth login` in a terminal.", true, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &GrantGitHubAccess, window, cx| this.run_gh_fix("auth refresh -h github.com -s admin:org", window, cx)))
            .on_action(cx.listener(Self::dismiss))
            .on_drag_move(cx.listener(Self::resize_sidebar))
            .on_drop(cx.listener(|this, _: &DraggedSidebar, _, cx| {
                this.finish_sidebar_resize(cx);
                cx.notify();
            }))
            .relative()
            .flex()
            .size_full()
            .bg(theme.canvas)
            .when(super::frame::bordered(window), |d| d.border_1().border_color(theme.border))
            .text_color(theme.text)
            .font_family(ui_font())
            .text_size(px(13.))
            .when(!self.sidebar_hidden, |d| d.child(self.render_sidebar(window, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .child(self.render_toolbar(window, cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(0.))
                            .child(page)
                            .when(!knocks.is_empty(), |d| d.child(div().absolute().top_0().left_0().right_0().flex().flex_col().children(knocks))),
                    ),
            )
            .when(!self.sidebar_hidden, |d| d.child(self.sidebar_handle(&theme, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .children(notice)
            .children(menu)
            .children(palette)
            .when_some(modal, |d, modal| {
                d.child(
                    div()
                        .id("modal-layer")
                        .absolute()
                        .inset_0()
                        .bg(theme.scrim)
                        .flex()
                        .justify_center()
                        .pt(px(modal_top))
                        // Blocks the page; a click beside the dialog doesn't close it
                        // (and lose what was typed): Cancel, Escape or finishing it do.
                        .occlude()
                        .child(div().id("modal").max_h(px(modal_max_height)).overflow_y_scroll().rounded(crate::ui::kit::corner(10.)).child(modal)),
                )
            })
            // Over everything, dialogs too: the edges to resize the window from.
            .children(super::frame::resize_edges(window))
    }
}

impl Focusable for Root {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// What a sidebar section's + adds.
#[derive(Clone, Copy)]
pub(super) enum SectionAdd {
    Machine,
    Share,
}

pub(super) fn github_status(theme: &Theme, s: &Snapshot) -> (gpui::Hsla, String) {
    let g = &s.github;
    if g.token_source.is_empty() && !s.demo {
        (theme.warning, "GitHub not connected".into())
    } else if !g.configured {
        (theme.warning, "No GitHub org · using last check".into())
    } else if g.scopes.iter().all(|sc| sc.error.is_some()) && !g.scopes.is_empty() {
        (theme.error, g.error.clone().unwrap_or_else(|| "GitHub error".into()))
    } else if g.live {
        (theme.success, format!("Live · synced {}", format::ago(g.last_sync_at)))
    } else {
        (theme.text_placeholder, "Connecting to GitHub…".into())
    }
}

/// (section, title) for the toolbar.
fn route_title(s: &Snapshot, route: &Route) -> (Option<&'static str>, String) {
    match route {
        Route::Overview => (None, "Overview".into()),
        Route::Jobs => (None, "Jobs".into()),
        Route::Workspaces => (Some("Boxes"), "Agents' workspaces".into()),
        Route::Boxes => (None, "Boxes".into()),
        Route::Activity => (None, "Activity".into()),
        Route::Usage => (None, "Usage".into()),
        Route::Run => (None, "Run".into()),
        Route::Schedules => (None, "Schedules".into()),
        Route::Workspace(id) => (Some("Agents' workspaces"), s.workspaces.iter().find(|w| &w.id == id).map(|w| w.name.clone()).unwrap_or_else(|| id.clone())),
        Route::Settings => (None, "Settings".into()),
        Route::About => (None, "About".into()),
        Route::Shared(_) => (Some("Shared with you"), "Session".into()),
        Route::Github => (None, "GitHub".into()),
        Route::GithubRepo(name) => (Some("GitHub"), name.clone()),
        Route::GithubItem(repo, n) => (Some("GitHub"), format!("{repo} #{n}")),
        Route::Machine(id) => (Some("Machines"), s.machines.iter().find(|m| &m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone())),
        Route::Session(id) => {
            let x = s.sessions.iter().find(|x| &x.id == id);
            let section = if x.is_some_and(|x| x.box_id.is_some()) { "Boxes" } else { "Sessions" };
            (Some(section), x.map(|x| x.title.clone()).unwrap_or_else(|| id.clone()))
        }
        Route::Desktop(id) => (Some("Desktop"), s.machines.iter().find(|m| &m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone())),
        Route::Logs(id) => (Some("Logs"), s.machines.iter().find(|m| &m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone())),
        Route::Services(id) => (Some("Services"), s.machines.iter().find(|m| &m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone())),
        Route::Runner(id) => {
            let r = s.runners.iter().find(|r| &r.id == id);
            let machine = r.and_then(|r| r.machine_id.as_deref()).and_then(|mid| s.machines.iter().find(|m| m.id == mid));
            (Some(if machine.is_some() { "Runners" } else { "GitHub" }), r.map(|r| r.name.clone()).unwrap_or_else(|| id.clone()))
        }
    }
}

/// "build (macos-arm64)" -> "build (macos-arm6…" when longer than `max` characters.
pub(super) fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

/// The item `step` away from `at`, going round; with no `at`, the first
/// (going forward) or the last.
fn step_round<T>(items: &[T], at: Option<usize>, step: isize) -> Option<&T> {
    match at {
        _ if items.is_empty() => None,
        Some(i) => items.get((i as isize + step).rem_euclid(items.len() as isize) as usize),
        None if step > 0 => items.first(),
        None => items.last(),
    }
}

/// A tooltip with its shortcut, when it has one: "Back  ⌘[".
fn tip(text: &str, keys: &str) -> String {
    if keys.is_empty() { text.to_string() } else { format!("{text}  {keys}") }
}

/// The sidebar's tree: each machine's line runs down from the middle of its
/// icon, and every row under it (its sessions, desktop, runners, the machines
/// on it) branches off that line. A top-level machine's icon is centred at
/// `RAIL_0` (margin 10 + padding 8 + half its 30px tile); the rows under it
/// start `BRANCH` past its line, so their icons (16px, after `CHILD_PAD`)
/// centre one `LEVEL` further right, where their own lines run.
const RAIL_0: f32 = 33.;
const LEVEL: f32 = 26.;
const BRANCH: f32 = 12.;
/// The left padding of a row under a machine, and its height.
pub(super) const CHILD_PAD: f32 = 6.;
const CHILD_H: f32 = 26.;

/// The tree's lines: quieter than text, plainer than a border.
fn tree_color(theme: &Theme) -> gpui::Hsla {
    theme.text_placeholder.opacity(0.45)
}

/// Where the line of a machine at `level` runs: down the middle of its icon.
fn tree_x(level: usize) -> f32 {
    RAIL_0 + LEVEL * level as f32
}

/// How far the rows under a machine at `level` are moved right (their own
/// margin is 10), so they start just past its line's branches.
fn child_indent(level: usize) -> f32 {
    tree_x(level) + BRANCH - 10.
}

/// Where a machine sits in the sidebar's tree.
#[derive(Clone, Default)]
struct TreePos {
    /// 0: a machine of its own; 1: on one of those; ...
    depth: usize,
    /// The last machine under its host (its line ends here).
    last: bool,
    /// Machines run on it (a line goes down past its own rows to them).
    has_kids: bool,
    /// Levels whose line passes by its rows (an ancestor has more below).
    rails: Vec<usize>,
    /// The machines it's under, nearest first.
    ancestors: Vec<String>,
}

/// Each machine's place in the tree, for the sidebar's order (`machine_order`).
fn sidebar_tree(s: &Snapshot, order: &[&Machine]) -> HashMap<String, TreePos> {
    let host = |m: &Machine| Root::host_in_sidebar(s, m);
    let mut out: HashMap<String, TreePos> = HashMap::new();
    for m in order {
        let mut pos = TreePos { has_kids: order.iter().any(|c| host(c).as_deref() == Some(m.id.as_str())), ..Default::default() };
        if let Some(h) = host(m)
            && let Some(hp) = out.get(&h).cloned()
        {
            let siblings: Vec<&&Machine> = order.iter().filter(|c| host(c).as_deref() == Some(h.as_str())).collect();
            pos.depth = hp.depth + 1;
            pos.last = siblings.last().is_some_and(|c| c.id == m.id);
            pos.rails = hp.rails.clone();
            if hp.depth > 0 && !hp.last {
                pos.rails.push(hp.depth - 1);
            }
            pos.ancestors = std::iter::once(h.clone()).chain(hp.ancestors.iter().cloned()).collect();
        }
        out.insert(m.id.clone(), pos);
    }
    out
}

/// A sidebar row in the tree: indented, with the lines of the machines
/// above passing by on its left, and the branch from its machine's line
/// into it (`elbow`: that line's level, and whether it's the last row there).
fn tree_row(theme: &Theme, row: AnyElement, indent: f32, rails: &[usize], elbow: Option<(usize, bool)>, height: f32) -> AnyElement {
    if indent == 0. && rails.is_empty() && elbow.is_none() {
        return row;
    }
    let x = tree_x;
    let color = tree_color(theme);
    let line = |left: f32| div().absolute().left(px(left)).top_0().bottom_0().w(px(1.)).bg(color);
    div()
        .relative()
        .pl(px(indent))
        .overflow_hidden()
        .child(row)
        .children(rails.iter().map(|l| line(x(*l)).into_any_element()))
        .children(elbow.map(|(level, last)| {
            let mid = height / 2.;
            div()
                .absolute()
                .top_0()
                .left(px(x(level)))
                .w(px(BRANCH - 2.))
                .h(px(mid))
                .border_l_1()
                .border_b_1()
                .rounded_bl(crate::ui::kit::corner(5.))
                .border_color(color)
                // Not the last: the line goes on down past it.
                .when(!last, |d| d.child(div().absolute().left(px(-1.)).top(px(mid)).w(px(1.)).h(px(height - mid)).bg(color)))
                .into_any_element()
        }))
        .into_any_element()
}

/// Where the keyboard goes once the palette or a dialog has closed.
#[derive(Debug, PartialEq)]
enum FocusNext {
    /// Where it is: what was picked put it there.
    Stays,
    /// Back to what had it before.
    Before,
    /// To the page: what had it before is gone (its session ended meanwhile).
    Page,
}

/// `moved`: what was picked gave the keyboard to something. `other_page`: it
/// went to another page. `there`: what had it before still shows.
fn focus_next(moved: bool, other_page: bool, there: bool) -> FocusNext {
    if moved || other_page {
        FocusNext::Stays
    } else if there {
        FocusNext::Before
    } else {
        FocusNext::Page
    }
}

#[cfg(test)]
mod tests {
    use super::{FocusNext, focus_next, step_round};

    #[test]
    fn the_keyboard_goes_back_when_the_palette_or_a_dialog_closes() {
        // Escape, Cancel, or a command that leaves the keyboard alone.
        assert_eq!(focus_next(false, false, true), FocusNext::Before);
        // The session it was in ended while the palette was open.
        assert_eq!(focus_next(false, false, false), FocusNext::Page);
        for there in [true, false] {
            // A session picked, or a command for a text field.
            assert_eq!(focus_next(true, false, there), FocusNext::Stays);
            assert_eq!(focus_next(true, true, there), FocusNext::Stays);
            // A page that takes keys at the root, like Activity.
            assert_eq!(focus_next(false, true, there), FocusNext::Stays);
        }
    }

    #[test]
    fn steps_round() {
        let ids = ["a", "b", "c"];
        assert_eq!(step_round(&ids, Some(0), 1), Some(&"b"));
        assert_eq!(step_round(&ids, Some(2), 1), Some(&"a"));
        assert_eq!(step_round(&ids, Some(0), -1), Some(&"c"));
        assert_eq!(step_round(&ids, None, 1), Some(&"a"));
        assert_eq!(step_round(&ids, None, -1), Some(&"c"));
        assert_eq!(step_round::<&str>(&[], None, 1), None);
        assert_eq!(step_round(&["only"], Some(0), 1), Some(&"only"));
    }
}

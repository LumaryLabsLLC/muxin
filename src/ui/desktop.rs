//! A machine's desktop, live: frames from its agent over the machine's link
//! (see agent/src/desktop.rs), and the mouse and keyboard sent back. Or a
//! desktop someone shared with you, the same way over the share.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, InputHandler, SharedString, Corners, FocusHandle, Focusable, KeyBinding, KeyDownEvent, KeyUpEvent, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, NoAction, Pixels, Point, RenderImage, ScrollDelta, ScrollWheelEvent, Task, UTF16Selection, Window, canvas, div,
    prelude::*,
};
use serde_json::{Value, json};

use crate::ui::zoom::{points, px};
use super::desktop_keys::{self, Mods, Os, ReleaseKey};
use super::kit::{self, Button, ButtonStyle, spinner};
use super::terminal::{ime::Composition, keys};
use super::theme::{ActiveTheme, Appearance};
use crate::fleet::Engine;
use crate::fleet::desktop::{FRAME, INPUT, META, TILES, keysym};
use crate::fleet::model::DisplayInfo;
use crate::fleet::link::Link;
use crate::share::guest;

const CONTEXT: &str = "Desktop";
/// Also in the view's context while this computer's own shortcuts go to the
/// machine (see `crate::capture`): then Muxin's go there too.
const TAKEN: &str = "DesktopKeys";
const TAKEN_CONTEXT: &str = "Desktop DesktopKeys";

/// Keys that would otherwise run Muxin's own shortcuts go to the machine.
pub fn key_bindings(a: &Appearance) -> Vec<KeyBinding> {
    let mut keys: Vec<String> = ["escape", "/", "tab", "shift-tab"].map(String::from).to_vec();
    if cfg!(target_os = "macos") {
        keys.extend(["cmd-r", "cmd-t", "cmd-n", "cmd-f"].map(String::from));
    } else {
        keys.extend(super::shortcuts::ctrl_keys(a));
    }
    keys.iter().map(|k| KeyBinding::new(k, NoAction, Some(CONTEXT))).collect()
}

/// ⌘+, ⌘− and ⌘0 (Ctrl elsewhere) go to the machine, whose own apps have
/// them: a browser there zooms, not Muxin. Bound after the interface's size and
/// before the user's shortcuts: one of theirs on these keys still runs on a Mac.
pub fn zoom_keys() -> [KeyBinding; 4] {
    ["secondary-=", "secondary-+", "secondary--", "secondary-0"].map(|k| KeyBinding::new(k, NoAction, Some(CONTEXT)))
}

/// While the keyboard's shortcuts go to the machine, so does every key Muxin
/// has a shortcut on (⌘W, ⌘Q, ⌃1, the user's own): the release key gives
/// them back. `bound` is everything else that's bound: these come after it.
pub fn taken_bindings(bound: &[KeyBinding]) -> Vec<KeyBinding> {
    let mut keys: Vec<String> = bound.iter().filter(|b| b.keystrokes().len() == 1).map(|b| b.keystrokes()[0].inner().unparse()).collect();
    // (Only what reads back as a key: binding one that doesn't would panic.)
    keys.retain(|k| gpui::Keystroke::parse(k).is_ok());
    keys.sort();
    keys.dedup();
    keys.iter().map(|k| KeyBinding::new(k, NoAction, Some(TAKEN))).collect()
}

enum State {
    Connecting,
    Live,
    Ended(String),
}

enum Msg {
    /// The stream is up: its channel, frame size, how it travels, a note, and
    /// what else the machine said about it.
    Ready(Arc<Remote>, u32, u32, String, Option<String>, Value),
    /// The screen picture changed (see `Canvas`).
    Changed,
    /// The stream ended: why, and whether it may well work again in a moment
    /// (the connection dropped, as opposed to the machine saying no).
    Ended(String, bool),
    /// Nobody's screen is there to show (nobody signed in): why.
    NoScreen(String),
    /// The monitor asked for is gone: showing the default one instead.
    Gone,
    /// The monitor this stream shows, as the machine has it now (None: it
    /// didn't say).
    Showing(Option<Place>),
    /// The machine was just asked for its monitors.
    Listed,
    /// The app's window shown was closed there: why.
    Closed(String),
    /// What changed about the app's window shown (see `apply_meta`).
    Meta(Value),
}

/// The machine's screen as last received: patches land here as they arrive,
/// and the view takes a picture of it when it's ready to draw.
#[derive(Default)]
struct Canvas {
    w: u32,
    h: u32,
    /// BGRA, as GPUI draws images.
    data: Vec<u8>,
}

/// Tries at picking a dropped stream back up before saying it ended.
const RETRIES: u32 = 6;

/// A frame width meaning the screen's own size.
pub const NATIVE: u32 = 16384;

/// Monitor sizes with a short name, offered when the monitor has them.
const SIZES: [((u32, u32), &str); 4] = [((1280, 720), "720p"), ((1920, 1080), "1080p"), ((2560, 1440), "1440p"), ((3840, 2160), "4K")];

/// The sizes the bar offers for a monitor, smallest first: the named ones it
/// has, the size it's at, and the one it had before Muxin changed it (so
/// there's always a way back, whatever that size is).
fn size_choices(d: &DisplayInfo) -> Vec<((u32, u32), String)> {
    let mut choices: Vec<((u32, u32), String)> = SIZES.iter().filter(|(size, _)| d.any_size || d.modes.contains(size)).map(|(size, label)| (*size, label.to_string())).collect();
    for size in [Some(d.size()), d.before].into_iter().flatten() {
        if !choices.iter().any(|(s, _)| *s == size) {
            let label = SIZES.iter().find(|(s, _)| *s == size).map_or_else(|| format!("{}×{}", size.0, size.1), |(_, l)| l.to_string());
            choices.push((size, label));
        }
    }
    choices.sort_by_key(|&((w, h), _)| (w as u64 * h as u64, w));
    choices
}

/// A size in a monitor's menu.
#[derive(Debug, PartialEq)]
struct SizeRow {
    size: (u32, u32),
    /// "1080p", or the size itself when it has no short name.
    label: String,
    /// Beside it: "Original" for the monitor's own size, else a named
    /// size's numbers.
    note: String,
    /// The size it's at.
    on: bool,
}

/// What a monitor's menu offers: its own size first (the one it had before
/// Muxin changed it, so the way back is always the top line), then the
/// others (see `size_choices`), smallest first.
fn size_rows(d: &DisplayInfo) -> Vec<SizeRow> {
    let (current, original) = (d.size(), d.before.unwrap_or(d.size()));
    let mut choices = size_choices(d);
    choices.sort_by_key(|(size, _)| *size != original);
    choices
        .into_iter()
        .map(|(size, label)| {
            let numbers = format!("{}×{}", size.0, size.1);
            let note = if size == original { "Original".to_string() } else if label != numbers { numbers } else { String::new() };
            SizeRow { size, label, note, on: size == current }
        })
        .collect()
}

/// Whether a monitor has anything to pick in its menu: another size, or a scale.
fn has_monitor_menu(d: &DisplayInfo) -> bool {
    size_choices(d).len() > 1 || !d.scale_choices().is_empty()
}

/// How often a desktop that's showing asks its machine for its monitors.
const MONITOR_CHECK: Duration = Duration::from_secs(3);

/// How long the monitors a view last heard of are taken as they are: a
/// stream that starts within it doesn't wait for them to be asked for again.
const MONITORS_FRESH: Duration = Duration::from_secs(7);

/// How many monitors a view keeps the last picture of, besides the one showing.
const SEEN: usize = 2;

/// A monitor's size and where it sits on its machine's desktop, as a stream
/// of it began: the machine places the mouse by these, so a stream outlived
/// by them puts it beside where it points.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    id: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    /// A Mac's pixels per point (the same size, sharper or not, is another
    /// picture); elsewhere the size is in pixels already.
    scale: f64,
}

impl Place {
    fn of(d: &DisplayInfo, mac: bool) -> Place {
        Place { id: d.id.clone(), x: d.x, y: d.y, width: d.width, height: d.height, scale: if mac { d.scale } else { 0. } }
    }
}

/// The monitor a stream asked for as `display` shows, among the machine's:
/// that one, or with none named the main one (a Mac's own choice; on Linux
/// `start` asks for it by name).
fn shown_monitor<'a>(displays: &'a [DisplayInfo], display: &str) -> Option<&'a DisplayInfo> {
    if !display.is_empty() {
        return displays.iter().find(|d| d.id == display);
    }
    displays.iter().find(|d| d.main && d.id != "all").or_else(|| displays.iter().find(|d| d.id == "all")).or(displays.first())
}

/// Whether a stream that began showing `was` has to start over: its monitor
/// is another size or somewhere else on the desktop now, or it's gone. Not
/// while nothing is known of the machine's monitors.
fn moved(was: &Place, displays: &[DisplayInfo], display: &str, mac: bool) -> bool {
    match shown_monitor(displays, display) {
        Some(d) => Place::of(d, mac) != *was,
        None => !displays.is_empty(),
    }
}

/// What a screen with Fit on is remembered by (see Appearance's
/// `fitted_screens`): its machine and its name. Not its number, which can
/// be another when it's plugged in again; and the monitor standing in for a
/// fitted screen has the screen's name.
fn fit_key(machine: &str, screen: &str) -> String {
    format!("{machine}:{screen}")
}

/// Fit is off for a screen (it was turned off, or its stand-in removed by
/// hand): not fitted again by itself.
pub fn forget_fit(machine: &str, screen: &str, cx: &mut App) {
    let key = fit_key(machine, screen);
    if cx.global::<super::theme::Appearance>().fitted_screens.contains(&key) {
        super::theme::remember(cx, |a| a.fitted_screens.retain(|k| *k != key));
    }
}

/// How long a view stays one size before the screen fitted to it is asked
/// for that size (a window being resized passes through many).
const FIT_SETTLE: Duration = Duration::from_millis(900);

/// The size a screen fitted to a view drawn in `area` is, in points (even, so
/// a Retina one's pixels divide), and whether it's Retina: when this screen
/// is. None while the view is too small to be a desktop.
fn fit_size(area: Bounds<Pixels>, scale: f32) -> Option<((u32, u32), bool)> {
    let (w, h) = (f32::from(area.size.width).round() as u32 & !1, f32::from(area.size.height).round() as u32 & !1);
    (w >= 640 && h >= 480).then_some(((w, h), scale >= 1.5))
}

/// Whether a fitted screen that's `shown` points is asked for the `wanted`
/// size of its view: not when it's that size (or as near as makes no
/// difference), and not a size already asked for (the Mac gave what it could).
fn refit(shown: (u32, u32), wanted: (u32, u32), asked: Option<(u32, u32)>) -> bool {
    let near = shown.0.abs_diff(wanted.0) <= 2 && shown.1.abs_diff(wanted.1) <= 2;
    !near && asked != Some(wanted)
}

/// An app's window shown on its own (a `window:<id>` display), as its stream
/// describes it.
#[derive(Clone)]
pub struct AppShown {
    pub title: String,
    /// Frame pixels per point: how much its machine scales it up (2 at
    /// 200%), less how much the stream scales it down (on a slow network).
    pub scale: f32,
}

/// Where this computer's own shortcuts go while a desktop has the keyboard
/// (⌘Tab and Mission Control's on a Mac, Alt+Tab and the Windows key
/// elsewhere).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shortcuts {
    /// To the machine.
    There,
    /// They're this computer's; they can go to the machine.
    Here,
    /// A Mac: they can once Muxin is allowed under Accessibility.
    NeedsPermission,
    /// Nothing to offer: a desktop only watched, an app's window, a system
    /// that can't.
    NotOffered,
}

/// The desktop's channel: on the machine's link, or on a share.
enum Remote {
    Link(Arc<Link>, u32),
    Shared(Arc<guest::Joined>, u32),
}

impl Remote {
    fn input(&self, event: Value) {
        let bytes = serde_json::to_vec(&event).unwrap_or_default();
        match self {
            Remote::Link(link, channel) => link.send(*channel, INPUT, &bytes),
            Remote::Shared(joined, channel) => joined.send(*channel, INPUT, &bytes),
        }
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        match self {
            Remote::Link(link, channel) => link.close_channel(*channel),
            Remote::Shared(joined, channel) => joined.close(*channel),
        }
    }
}

pub struct DesktopView {
    engine: Arc<Engine>,
    machine: String,
    /// Someone's shared desktop (no machine of ours), and whether we may use
    /// its mouse and keyboard.
    shared: Option<Arc<guest::Joined>>,
    can_control: bool,
    /// A shared desktop's quality ("low" to "max", see share::host).
    quality: &'static str,
    /// One of the machine's displays (None: the whole desktop, or a Mac's
    /// main display), or an app's window (`window:<id>`).
    display: Option<String>,
    /// The monitor the stream shows, as it was when the stream began (None
    /// while one is starting, and for an app's window or a shared desktop).
    place: Option<Place>,
    /// When the machine was last asked for its monitors, by this view.
    monitors_at: Option<Instant>,
    /// The monitors shown before this one, as they last looked: (display,
    /// picture, its size). One gone back to shows at once, as it was, for the
    /// second or so its stream takes to start. The pictures alone, not
    /// their textures.
    seen: Vec<(String, Arc<RenderImage>, (u32, u32))>,
    /// That app's window, once its stream started; and the size last asked
    /// of it there (points), so a resize asks once.
    app: Option<AppShown>,
    asked: Option<(f32, f32)>,
    /// It was closed there.
    closed: bool,
    /// The pointer's shape over it, the parts of it that drag this window
    /// (frame pixels: x, y, w, h), whether it's minimized there, and whether
    /// this window is being dragged (that press's release isn't the app's).
    pointer: gpui::CursorStyle,
    drag: Vec<[f32; 4]>,
    minimized: bool,
    moving: bool,
    /// Until when an app's window says how to close it (its first few times).
    hint: Option<Instant>,
    /// The frame width asked for (None: native on a local network, else 1080p).
    width: Option<u32>,
    /// How the stream travels ("Direct · Local network").
    via: String,
    canvas: Arc<std::sync::Mutex<Canvas>>,
    /// A Changed message is on its way (so patches don't queue up draws).
    pending: Arc<std::sync::atomic::AtomicBool>,
    stream: Option<Task<()>>,
    state: State,
    remote: Option<Arc<Remote>>,
    frame: Option<Arc<RenderImage>>,
    /// The frame's size in pixels (what input coordinates refer to).
    size: (u32, u32),
    /// Where the frame was last drawn, for mapping the mouse.
    shown: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// The area it was drawn in (to place things over the picture).
    area: Rc<Cell<Option<Bounds<Pixels>>>>,
    focus: FocusHandle,
    /// The modifier keys held here, and what the machine was told of them
    /// (for Alt, see `option`).
    mods: Mods,
    /// Where Option stands, and so what the machine knows about Alt.
    option: OptionKey,
    /// Ctrl+Alt by themselves: gives the keyboard's shortcuts back to this
    /// computer, or takes them again.
    release: ReleaseKey,
    /// This computer's own shortcuts are going to the machine (see
    /// `crate::capture`), and the task bringing the keys taken around GPUI.
    capture: Option<crate::capture::Capture>,
    taken: Option<Task<()>>,
    /// The user gave them back: not taken again until they say so, or come
    /// back to the desktop from elsewhere.
    given_back: bool,
    /// The Windows key is held, as the keyboard hook says (GPUI never hears of it).
    hook_super: bool,
    /// The Keys menu is open: where its button was clicked.
    keys_menu: Option<Point<Pixels>>,
    /// The monitor's menu (its resolution and scale) is open: the same.
    monitor_menu: Option<Point<Pixels>>,
    /// A dead key waiting for the next key, with the input method (see `DesktopInput`).
    composing: Composition,
    /// Other keys (keysyms) and mouse buttons it has been told are down, let
    /// go when the view loses focus (else they'd stay held there).
    keys_down: Vec<u32>,
    buttons: desktop_keys::Buttons,
    last_move: Instant,
    scroll_rest: f32,
    frames: u64,
    /// Why the machine can't be reached ("Beelink is offline"), while it can't.
    offline: Option<String>,
    /// The machine is a Mac (⌘ stays ⌘).
    mac: bool,
    /// Its platform ("windows-x64"), for what its own remote desktop is called.
    platform: String,
    /// Nobody's screen is there (nobody signed in): its own remote desktop
    /// (RDP, VNC) is offered instead, which can sign someone in.
    no_screen: bool,
    /// Opening that, and what came of it (text, failed).
    opening: bool,
    opened: Option<(String, bool)>,
    /// What the machine says about the stream (e.g. view only).
    note: Option<String>,
    /// A monitor's size or scale being changed, and why the last change didn't happen.
    changing: bool,
    change_error: Option<String>,
    /// That change is the screen being fitted to this view (see `toggle_fit`).
    fitting: bool,
    /// The size last asked for a fitted screen, and which one (so a size the
    /// Mac can't give isn't asked again and again; another screen fitted
    /// from this view is asked for itself), and the size the one shown is
    /// about to be asked for, once the view has stayed that size a moment.
    fit_asked: Option<(String, (u32, u32))>,
    fit_due: Option<((u32, u32), Task<()>)>,
    /// Screens this view fitted again by itself (see `fit_remembered`): each
    /// once, so one that can't be fitted isn't tried over and over.
    refitted: Vec<String>,
    /// The stream ended while its monitor was being changed (the Mac ends a
    /// stream whose display is another size): it starts again once the
    /// change is over (see `after_change`), not before, on what was there.
    held_back: bool,
    /// Picking a dropped stream back up: tries so far, and the next one.
    resuming: bool,
    retries: u32,
    retry: Option<Task<()>>,
    /// Stopped while its window is closed, the picture kept (see `pause`).
    paused: bool,
    /// Another page is showing: the stream stays open, and the machine sends
    /// no pictures until this is back (see `set_hidden`).
    hidden: bool,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl Focusable for DesktopView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DesktopView {
    pub fn new(engine: Arc<Engine>, machine_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::make(engine, machine_id, None, None, "medium", window, cx)
    }

    /// Showing one of the machine's displays, or an app's window
    /// (`window:<id>`), from the start (not the default one first: two
    /// captures starting at once on a Mac can leave one never starting).
    pub fn showing(engine: Arc<Engine>, machine_id: String, display: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::make(engine, machine_id, None, display, "medium", window, cx)
    }

    /// A desktop someone shared with you: input goes there only while they
    /// let you control it (`set_control`).
    pub fn shared(engine: Arc<Engine>, joined: Arc<guest::Joined>, mac: bool, quality: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::make(engine, String::new(), Some(joined), None, quality, window, cx);
        view.mac = mac;
        view.mods.set_there(if mac { Os::Mac } else { Os::Pc });
        view
    }

    fn make(engine: Arc<Engine>, machine_id: String, shared: Option<Arc<guest::Joined>>, display: Option<String>, quality: &'static str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let can_control = shared.as_ref().is_none_or(|j| j.can_control());
        let mut view = DesktopView {
            engine,
            machine: machine_id,
            shared,
            can_control,
            quality,
            display: None,
            place: None,
            monitors_at: None,
            seen: Vec::new(),
            app: None,
            asked: None,
            closed: false,
            pointer: gpui::CursorStyle::Arrow,
            drag: Vec::new(),
            minimized: false,
            moving: false,
            hint: None,
            width: None,
            via: String::new(),
            canvas: Arc::new(std::sync::Mutex::new(Canvas::default())),
            pending: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            stream: None,
            state: State::Connecting,
            remote: None,
            frame: None,
            size: (0, 0),
            shown: Rc::new(Cell::new(None)),
            area: Rc::new(Cell::new(None)),
            focus: cx.focus_handle(),
            mods: Mods::new(Os::here(), Os::Pc),
            option: OptionKey::default(),
            release: ReleaseKey::default(),
            capture: None,
            taken: None,
            given_back: false,
            hook_super: false,
            keys_menu: None,
            monitor_menu: None,
            composing: Composition::default(),
            keys_down: Vec::new(),
            buttons: desktop_keys::Buttons::default(),
            last_move: Instant::now(),
            scroll_rest: 0.,
            frames: 0,
            offline: None,
            mac: false,
            platform: String::new(),
            no_screen: false,
            opening: false,
            opened: None,
            note: None,
            resuming: false,
            retries: 0,
            retry: None,
            paused: false,
            hidden: false,
            changing: false,
            change_error: None,
            fitting: false,
            fit_asked: None,
            fit_due: None,
            refitted: Vec::new(),
            held_back: false,
            _tasks: Vec::new(),
            _subscriptions: Vec::new(),
        };
        view.platform = view.engine.current().machines.iter().find(|m| m.id == view.machine).map(|m| m.platform.clone()).unwrap_or_default();
        view.mac = view.platform.starts_with("darwin");
        view.mods.set_there(if view.mac { Os::Mac } else { Os::Pc });
        view.display = display;
        view.start(window, cx);
        // Keys and buttons held when the view loses the keyboard (another
        // app, ⌘Q, a click elsewhere): let go on the machine too, and this
        // computer's shortcuts are its own again. They go to the machine
        // again when the keyboard comes back.
        let focus = cx.on_focus_in(&view.focus, window, |this, window, cx| {
            this.given_back = false;
            this.take_keyboard(false, window, cx);
        });
        let blur = cx.on_focus_out(&view.focus, window, |this, _, _, cx| this.lost_keyboard(cx));
        if view.shared.is_some() {
            let away = cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.lost_keyboard(cx);
                }
            });
            view._subscriptions = vec![focus, blur, away];
            return view;
        }
        let away = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.lost_keyboard(cx);
            } else if std::mem::take(&mut this.minimized) && this.shows_window() {
                // Its window here came back: so does the app's there.
                this.send(json!({ "t": "restore" }));
            }
        });
        view._subscriptions = vec![focus, blur, away];
        // Follow the machine: say so when it goes offline, and pick the stream
        // back up when it returns.
        let mut rx = view.engine.subscribe();
        let id = view.machine.clone();
        let follow = cx.spawn_in(window, async move |this, cx| {
            let mut last: Option<Option<String>> = None;
            let mut monitors: Option<Vec<DisplayInfo>> = None;
            loop {
                let (offline, displays, platform) = {
                    let snap = rx.borrow_and_update();
                    let machine = snap.machines.iter().find(|m| m.id == id);
                    let offline = machine.and_then(|m| {
                        if m.is_disconnected() {
                            Some(format!("Disconnected from {}: connect to it to see its desktop", m.name))
                        } else {
                            (m.status == "offline" || m.is_asleep()).then(|| m.unreachable.as_ref().map(|u| u.title.clone()).unwrap_or_else(|| format!("Can't reach {}", m.name)))
                        }
                    });
                    (offline, machine.map(|m| m.displays.clone()).unwrap_or_default(), machine.map(|m| m.platform.clone()))
                };
                if last.as_ref() != Some(&offline) {
                    last = Some(offline.clone());
                    if this.update_in(cx, |this, window, cx| this.set_offline(offline, window, cx)).is_err() {
                        break;
                    }
                }
                // Opened before the machine was first checked: what it is, now.
                if platform.as_ref().is_some_and(|p| !p.is_empty()) && this.update(cx, |this, _| this.learn_platform(platform.as_deref().unwrap_or_default())).is_err() {
                    break;
                }
                // Its monitors changed: the one shown may be another size now.
                if monitors.as_ref() != Some(&displays) {
                    monitors = Some(displays);
                    if this.update_in(cx, |this, window, cx| this.monitors_changed(window, cx)).is_err() {
                        break;
                    }
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
        view._tasks.push(follow);
        // A machine doesn't say when a monitor is plugged in or taken away,
        // or set to another size there: while its desktop shows, ask now and
        // then, so the bar offers the monitors it has and the stream follows
        // the one shown (see `monitors_changed`).
        let (engine, id) = (view.engine.clone(), view.machine.clone());
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MONITOR_CHECK).await;
                let Ok(showing) = this.update(cx, |this, _| this.watches_monitors()) else { break };
                if showing {
                    let (engine, id) = (engine.clone(), id.clone());
                    let asked = engine.runtime().clone().spawn(async move { engine.displays(&id).await }).await;
                    if matches!(asked, Ok(Ok(_))) && this.update(cx, |this, _| this.monitors_at = Some(Instant::now())).is_err() {
                        break;
                    }
                }
            }
        });
        view._tasks.push(watch);
        view
    }

    /// The machine's system, when the view was made before anyone knew it (its
    /// machine not checked yet): a Mac's keys and what's offered for a Mac go
    /// by it.
    fn learn_platform(&mut self, platform: &str) {
        if self.platform.is_empty() && !platform.is_empty() {
            self.platform = platform.to_string();
            self.mac = self.platform.starts_with("darwin");
            self.mods.set_there(if self.mac { Os::Mac } else { Os::Pc });
            // (What the stream began with was read as another system's: the
            // next stream's is compared, not this one's.)
            self.place = None;
        }
    }

    /// Whether to keep asking the machine for its monitors: while one of them
    /// shows, live.
    fn watches_monitors(&self) -> bool {
        matches!(self.state, State::Live) && !self.paused && self.offline.is_none() && !self.shows_window() && !self.engine.is_demo()
    }

    /// A change to the machine's monitors asked from here is over, and it
    /// didn't start the stream again itself: one that ended meanwhile starts
    /// now, and one still going is looked at (`monitors_changed`).
    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.held_back {
            self.retries = 0;
            self.start(window, cx);
        } else {
            self.monitors_changed(window, cx);
        }
    }

    /// The machine's monitors aren't what they were: when the one shown is
    /// another size or somewhere else on its desktop now (set there, or from
    /// another Muxin; another monitor resized beside it), the stream starts
    /// over, as the machine places the mouse by what the stream began with.
    /// One that's gone goes back to the default one (see `start`).
    fn monitors_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(was) = &self.place else { return };
        // (`change_display` starts it over itself.)
        if self.paused || self.changing || self.offline.is_some() || matches!(self.state, State::Ended(_)) {
            return;
        }
        let displays = self.engine.current().machines.iter().find(|m| m.id == self.machine).map(|m| m.displays.clone()).unwrap_or_default();
        if !moved(was, &displays, self.display.as_deref().unwrap_or(""), self.mac) {
            return;
        }
        tracing::info!("desktop {}: its monitor changed ({was:?}), starting over", self.machine);
        self.retries = 0;
        self.start(window, cx);
        cx.notify();
    }

    fn set_offline(&mut self, offline: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let back = self.offline.is_some() && offline.is_none();
        self.offline = offline;
        if back && !matches!(self.state, State::Live) {
            self.retries = 0;
            self.start(window, cx);
        }
        cx.notify();
    }

    /// Lets the mouse and keyboard through, or not (a shared desktop).
    pub fn set_control(&mut self, allowed: bool, cx: &mut Context<Self>) {
        if !allowed {
            self.let_go();
        }
        self.can_control = allowed;
        cx.notify();
    }

    /// A shared desktop's quality.
    pub fn quality(&self) -> &'static str {
        self.quality
    }

    /// Asks a shared desktop for another quality: a new stream, the picture
    /// kept until it comes.
    pub fn set_quality(&mut self, quality: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if quality != self.quality && self.shared.is_some() {
            self.quality = quality;
            self.retries = 0;
            self.start(window, cx);
            cx.notify();
        }
    }

    /// Stops the stream while its window is closed, keeping the picture.
    pub fn pause(&mut self) {
        if matches!(self.state, State::Ended(_)) {
            return;
        }
        self.let_go();
        self.paused = true;
        self.resuming = false;
        // Without its feed or its channel, the stream ends here and on the machine.
        (self.stream, self.retry, self.remote) = (None, None, None);
    }

    /// Picks the stream back up: the old picture shows until the new one comes.
    pub fn resume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.paused) {
            self.retries = 0;
            self.resuming = true;
            self.start(window, cx);
            cx.notify();
        }
    }

    /// Another page is showing, or this one is again. The stream stays open
    /// (starting one takes a second or so, and a Mac can refuse one just
    /// after another ended), and what changed meanwhile comes at once when
    /// it's back. An older agent goes on sending, as it always did.
    pub fn set_hidden(&mut self, hidden: bool) {
        if std::mem::replace(&mut self.hidden, hidden) != hidden {
            self.say_watched();
        }
    }

    fn say_watched(&self) {
        // (Someone's shared desktop: they send one stream to everyone in.)
        if let Some(remote) = &self.remote && matches!(**remote, Remote::Link(..)) {
            remote.input(json!({ "t": "watch", "on": !self.hidden }));
        }
    }

    /// How the stream travels, e.g. "Direct · Local network".
    pub fn via(&self) -> &str {
        &self.via
    }

    /// How wide it was last drawn (its toolbar is as wide): None before then.
    pub fn width(&self) -> Option<f32> {
        self.area.get().map(|b| points(b.size.width))
    }

    /// Whether its toolbar is narrow: its buttons show as icons then.
    pub fn narrow(&self) -> bool {
        self.width().is_some_and(|w| w < NARROW_BAR)
    }

    /// The display shown (None: the default one).
    pub fn display(&self) -> Option<&str> {
        self.display.as_deref()
    }

    /// Whether it shows an app's window rather than a display.
    pub fn shows_window(&self) -> bool {
        self.display.as_deref().is_some_and(|d| d.starts_with("window:"))
    }

    /// The app's window shown, once its stream has started.
    pub fn app(&self) -> Option<&AppShown> {
        self.app.as_ref()
    }

    /// Whether the app's window shown was closed there.
    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Whether the picture is up (not connecting, reconnecting or failed).
    pub fn live(&self) -> bool {
        matches!(self.state, State::Live) && self.frame.is_some() && self.offline.is_none()
    }

    /// The size last asked of the app's window there (points).
    pub fn asked(&self) -> Option<(f32, f32)> {
        self.asked
    }

    /// What changed about the app's window shown: its pointer's shape, the
    /// parts of it that drag this window, whether it was minimized there.
    fn apply_meta(&mut self, meta: &Value, window: &mut Window) {
        if let Some(kind) = meta["cursor"].as_str() {
            self.pointer = pointer_style(kind);
        }
        if let Some(rects) = meta["drag"].as_array() {
            self.drag = rects
                .iter()
                .filter_map(|r| {
                    let r = r.as_array()?;
                    let n = |i: usize| r.get(i).and_then(Value::as_f64).map(|v| v as f32);
                    Some([n(0)?, n(1)?, n(2)?, n(3)?])
                })
                .collect();
        }
        if let Some(minimized) = meta["minimized"].as_bool() {
            self.minimized = minimized;
            if minimized && self.shows_window() {
                window.minimize_window();
            }
        }
    }

    /// Whether a press here drags this window: an empty part of the app's
    /// own title bar.
    fn drags_window(&self, p: Point<Pixels>) -> bool {
        self.shows_window()
            && self.can_control
            && self.at(p).is_some_and(|(x, y)| {
                let (x, y) = (x as f32, y as f32);
                self.drag.iter().any(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
            })
    }

    /// The app's window's size in points (as big as it looks there).
    pub fn app_size(&self) -> Option<(f32, f32)> {
        let app = self.app.as_ref().filter(|_| self.size.0 > 0 && self.size.1 > 0)?;
        Some((self.size.0 as f32 / app.scale, self.size.1 as f32 / app.scale))
    }

    /// An app's window has nothing of ours around it: its first few times, a
    /// moment saying how to close it.
    fn show_close_hint(&mut self, cx: &mut Context<Self>) {
        const TIMES: u32 = 3;
        if cx.global::<super::theme::Appearance>().close_hints >= TIMES {
            return;
        }
        super::theme::remember(cx, |a| a.close_hints += 1);
        let shown = Duration::from_secs(5);
        self.hint = Some(Instant::now() + shown);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(shown).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// How many screen pixels here each of the app window's pixels takes, when
    /// that's a whole number above one (it's at 100% there, on a Retina screen
    /// here): its picture is then enlarged that much, each pixel a sharp block,
    /// rather than smoothed into its neighbours as it's drawn.
    fn crisp(&self, window: &Window) -> Option<u32> {
        let app = self.app.as_ref().filter(|_| self.shows_window())?;
        let m = window.scale_factor() / app.scale;
        let whole = m.round();
        (whole >= 2. && (m - whole).abs() < 0.05).then_some(whole as u32)
    }

    /// Resizes the app's window there to fill the space it's drawn in here
    /// (after this window was resized).
    pub fn fit_app(&mut self) {
        let (Some(have), Some(area)) = (self.app_size(), self.area.get()) else { return };
        let want = (f32::from(area.size.width).round(), f32::from(area.size.height).round());
        let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 4. && (a.1 - b.1).abs() < 4.;
        if near(want, have) || self.asked.is_some_and(|a| near(a, want)) {
            return;
        }
        self.asked = Some(want);
        self.send(json!({ "t": "resize", "w": want.0, "h": want.1 }));
    }

    /// Whether this desktop's screen can be made the size of this view: a
    /// Mac's (see `toggle_fit`), one of our own machines'.
    pub fn can_fit(&self) -> bool {
        self.mac && self.shared.is_none() && !self.shows_window() && !self.engine.is_demo()
    }

    /// The monitor shown, as the machine lists it now.
    fn monitor(&self) -> Option<DisplayInfo> {
        let snapshot = self.engine.current();
        let displays = &snapshot.machines.iter().find(|m| m.id == self.machine)?.displays;
        shown_monitor(displays, self.display.as_deref().unwrap_or("")).cloned()
    }

    /// The monitor shown when it's a fitted screen: its id and size.
    fn fitted(&self) -> Option<(String, (u32, u32))> {
        let snapshot = self.engine.current();
        let displays = &snapshot.machines.iter().find(|m| m.id == self.machine)?.displays;
        shown_monitor(displays, self.display.as_deref().unwrap_or("")).filter(|d| d.fit).map(|d| (d.id.clone(), d.size()))
    }

    /// The size a screen fitted to this view is: the room its picture has
    /// here, in points, and whether this screen is Retina (the Mac's is then
    /// too, so a point there is a point here, as sharp).
    fn fit_wanted(&self, window: &Window) -> Option<((u32, u32), bool)> {
        fit_size(self.area.get()?, window.scale_factor())
    }

    /// Fit, from the toolbar: the Mac's screen becomes the size of this view,
    /// as if the Mac were plugged into the screen the view is on (full screen
    /// on a 5K display: 2560×1440, Retina). The Mac gets a virtual monitor of
    /// that size, which its screen mirrors (see Engine::fit_display); the
    /// view shows that monitor, and it follows the view's size from then on
    /// (`follow_fit`). Again: the screen has its own size back.
    pub fn toggle_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changing || !self.can_fit() {
            return;
        }
        let Some(shown) = self.monitor() else { return };
        if !shown.fit {
            match self.fit_wanted(window) {
                Some((size, retina)) => self.fit(shown.id, size, retina, window, cx),
                None => {
                    self.change_error = Some("This view is too small for a desktop: make it bigger, then Fit.".into());
                    cx.notify();
                }
            }
            return;
        }
        (self.changing, self.fitting, self.change_error, self.fit_due, self.fit_asked) = (true, true, None, None, None);
        // Off until it's turned on again (and not by itself, when its screen shows).
        forget_fit(&self.machine, &shown.name, cx);
        if let Some(screen) = &shown.mirrors {
            self.refitted.push(screen.clone());
        }
        cx.notify();
        let (engine, machine) = (self.engine.clone(), self.machine.clone());
        let job = engine.runtime().spawn({
            let (engine, id) = (engine.clone(), shown.id.clone());
            async move { engine.remove_display(&machine, &id).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                (this.changing, this.fitting) = (false, false);
                match result {
                    // The screen it stood in for is back: that one shows.
                    Ok(Ok(())) => {
                        this.display = shown.mirrors.clone();
                        this.retries = 0;
                        this.monitors_at = Some(Instant::now());
                        this.start(window, cx);
                    }
                    Ok(Err(crate::fleet::desktop::AddDisplayError::NeedsPassword(e) | crate::fleet::desktop::AddDisplayError::Failed(e))) => {
                        this.change_error = Some(e);
                        this.after_change(window, cx);
                    }
                    Err(e) => {
                        this.change_error = Some(e.to_string());
                        this.after_change(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Asks the Mac to make `display` (a screen, or the monitor standing in
    /// for one already) `size` points, and shows what comes of it.
    fn fit(&mut self, display: String, size: (u32, u32), retina: bool, window: &mut Window, cx: &mut Context<Self>) {
        (self.changing, self.fitting, self.change_error, self.fit_due, self.fit_asked) = (true, true, None, None, Some((display.clone(), size)));
        cx.notify();
        let (engine, machine) = (self.engine.clone(), self.machine.clone());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.fit_display(&machine, &display, size.0, size.1, retina).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                (this.changing, this.fitting) = (false, false);
                match result {
                    Ok(fitted) => {
                        // On until it's turned off: kept, for the next time
                        // its desktop shows (after a quit, say).
                        let key = fit_key(&this.machine, &fitted.name);
                        if !cx.global::<super::theme::Appearance>().fitted_screens.contains(&key) {
                            super::theme::remember(cx, |a| a.fitted_screens.push(key));
                        }
                        // (Asked of the monitor standing in for the screen, from here on.)
                        this.fit_asked = Some((fitted.id.clone(), size));
                        this.display = Some(fitted.id);
                        this.retries = 0;
                        // Not the old shape stretched while the new one comes.
                        if let Some(old) = this.frame.take() {
                            cx.drop_image(old, Some(window));
                        }
                        this.monitors_at = Some(Instant::now());
                        this.start(window, cx);
                    }
                    Err(e) => {
                        this.change_error = Some(e);
                        this.after_change(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Fit stays on until it's turned off: a screen it was on for when it was
    /// last looked at (Muxin quit, its desktop closed: the Mac let it go a
    /// minute later) is fitted again when it shows here, live. Each screen
    /// once in a view's life.
    fn fit_remembered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefix = fit_key(&self.machine, "");
        if !cx.global::<super::theme::Appearance>().fitted_screens.iter().any(|k| k.starts_with(&prefix)) {
            return;
        }
        let Some((size, retina)) = self.fit_wanted(window) else { return };
        let Some(shown) = self.monitor().filter(|d| !d.fit && !d.is_virtual && !self.refitted.contains(&d.id)) else { return };
        if !cx.global::<super::theme::Appearance>().fitted_screens.contains(&fit_key(&self.machine, &shown.name)) {
            return;
        }
        self.refitted.push(shown.id.clone());
        self.fit(shown.id, size, retina, window, cx);
    }

    /// A fitted screen follows its view: when the view is another size (the
    /// window went full screen, a pane was dragged), the Mac is asked for
    /// that size once the view has stayed there a moment. Each size once.
    fn follow_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.changing || self.paused || !self.can_fit() || !matches!(self.state, State::Live) {
            return;
        }
        let Some(((id, shown), (size, retina))) = self.fitted().zip(self.fit_wanted(window)) else {
            self.fit_due = None;
            self.fit_remembered(window, cx);
            return;
        };
        // (What was asked of another screen says nothing of this one.)
        let asked = self.fit_asked.as_ref().filter(|(of, _)| *of == id).map(|(_, size)| *size);
        if !refit(shown, size, asked) {
            self.fit_due = None;
            return;
        }
        if self.fit_due.as_ref().is_some_and(|(due, _)| *due == size) {
            return;
        }
        let wait = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FIT_SETTLE).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.fit_due = None;
                // Still that size, and still fitted.
                if let Some(((id, _), (still, _))) = this.fitted().zip(this.fit_wanted(window))
                    && still == size
                    && !this.changing
                {
                    this.fit(id, size, retina, window, cx);
                }
            });
        });
        self.fit_due = Some((size, wait));
    }

    /// Shows another of the machine's displays: a new stream.
    pub fn set_display(&mut self, display: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if display != self.display {
            let (from, to) = (self.display.clone().unwrap_or_default(), display.clone().unwrap_or_default());
            // Not the last monitor's picture while the new one comes: it's
            // kept (without its texture) for coming back to that monitor...
            if let Some(old) = self.frame.take() {
                cx.drop_image(old.clone(), Some(window));
                self.seen.retain(|(d, ..)| *d != from);
                self.seen.push((from, old, self.size));
                if self.seen.len() > SEEN {
                    self.seen.remove(0);
                }
            }
            self.display = display;
            // ...and the one gone to shows as it last looked, at once, until
            // its stream starts (about a second, most of it the machine
            // starting to capture).
            if let Some(i) = self.seen.iter().position(|(d, ..)| *d == to) {
                let (_, picture, size) = self.seen.remove(i);
                (self.frame, self.size) = (Some(picture), size);
            }
            (self.app, self.asked) = (None, None);
            self.retries = 0;
            self.monitor_menu = None;
            self.start(window, cx);
            cx.notify();
        }
    }

    /// Sets a monitor's size or scale on the machine; a new stream at its new
    /// size once it has one.
    pub fn change_display(&mut self, display: String, size: Option<(u32, u32)>, scale: Option<f64>, window: &mut Window, cx: &mut Context<Self>) {
        if self.changing {
            return;
        }
        self.changing = true;
        self.change_error = None;
        cx.notify();
        let (engine, machine) = (self.engine.clone(), self.machine.clone());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.set_display(&machine, &display, size, scale).await }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.changing = false;
                match result {
                    Ok(()) if size.is_some() => {
                        this.retries = 0;
                        if let Some(old) = this.frame.take() {
                            cx.drop_image(old, Some(window));
                        }
                        // (Setting it asked for the monitors again.)
                        this.monitors_at = Some(Instant::now());
                        this.start(window, cx);
                    }
                    Ok(()) => this.after_change(window, cx),
                    Err(e) => {
                        this.change_error = Some(e);
                        this.after_change(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the machine's own remote desktop (RDP, VNC) in this computer's
    /// app for it: what there is when nobody's screen is.
    fn open_remote(&mut self, cx: &mut Context<Self>) {
        self.opening = true;
        self.opened = None;
        let (engine, id) = (self.engine.clone(), self.machine.clone());
        let name = engine.current().machines.iter().find(|m| m.id == id).map(|m| m.name.clone()).unwrap_or_else(|| id.clone());
        let job = engine.runtime().spawn({
            let engine = engine.clone();
            async move { engine.open_remote_desktop(&id, None).await }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                this.opened = Some(match result {
                    Ok(r) => (r.summary(&name), false),
                    Err(e) => (e, true),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// (Re)starts the stream from the machine.
    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // (The machine coming back, say. `resume` starts it.)
        if self.paused {
            return;
        }
        self.remote = None;
        self.place = None;
        self.held_back = false;
        self.state = State::Connecting;
        self.no_screen = false;
        self.opened = None;
        // Each stream has its own flag: an old stream's undelivered draw request
        // mustn't hold up the new one.
        self.pending = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<Msg>();
        let (engine, machine_id, wanted, mut display) = (self.engine.clone(), self.machine.clone(), self.width, self.display.clone().unwrap_or_default());
        let mac = self.mac;
        let listed = self.monitors_at.is_some_and(|at| at.elapsed() < MONITORS_FRESH);
        let (canvas, pending) = (self.canvas.clone(), self.pending.clone());
        let rt = engine.runtime().clone();
        if let Some(joined) = self.shared.clone() {
            let (tx, quality) = (tx.clone(), self.quality);
            rt.spawn(async move {
                let (channel, reply, mut frames) = match joined.open(json!({ "op": "desktop", "quality": quality })).await {
                    Ok(opened) => opened,
                    Err(e) => {
                        let _ = tx.unbounded_send(Msg::Ended(e, false));
                        return;
                    }
                };
                let (w, h) = (reply["width"].as_u64().unwrap_or(0) as u32, reply["height"].as_u64().unwrap_or(0) as u32);
                let _ = tx.unbounded_send(Msg::Ready(Arc::new(Remote::Shared(joined, channel)), w, h, "Shared".into(), None, reply));
                while let Some((kind, bytes)) = frames.recv().await {
                    if kind != TILES && kind != FRAME {
                        continue;
                    }
                    let canvas = canvas.clone();
                    let changed = tokio::task::spawn_blocking(move || if kind == TILES { paint_tiles(&canvas, &bytes) } else { paint_frame(&canvas, &bytes) }).await.unwrap_or(false);
                    if changed && !pending.swap(true, std::sync::atomic::Ordering::AcqRel) && tx.unbounded_send(Msg::Changed).is_err() {
                        return;
                    }
                }
                let _ = tx.unbounded_send(Msg::Ended("They stopped sharing the desktop.".into(), false));
            });
        } else {
            rt.spawn(async move {
                let Some((spec, _)) = engine.machine(&machine_id) else {
                    let _ = tx.unbounded_send(Msg::Ended("That machine is gone.".into(), false));
                    return;
                };
                if engine.is_demo() {
                    let _ = tx.unbounded_send(Msg::Ended("The demo has no desktops to show.".into(), false));
                    return;
                }
                // Its monitors, for the picker and to tell what to show (a gone one
                // falls back to the default; an app's window isn't one of them).
                // As this view heard of them a moment ago, when it did (it asks
                // every few seconds while it shows, and each change it makes
                // asks): a monitor switched to starts at once, and they're asked
                // for again meanwhile. Else asked for now.
                let known = engine.current().machines.iter().find(|m| m.id == machine_id).map(|m| m.displays.clone()).filter(|d| listed && !d.is_empty());
                let mut from_memory = known.is_some();
                let mut displays = match (display.starts_with("window:"), known) {
                    (true, _) => None,
                    (false, Some(known)) => {
                        let (engine, id) = (engine.clone(), machine_id.clone());
                        tokio::spawn(async move { engine.displays(&id).await });
                        Some(known)
                    }
                    (false, None) => {
                        let now = engine.displays(&machine_id).await.ok();
                        if now.is_some() {
                            let _ = tx.unbounded_send(Msg::Listed);
                        }
                        now
                    }
                };
                let (mut frames, what, asked, answers) = loop {
                    if let Some(displays) = &displays {
                        if !display.is_empty() && display != "all" && !displays.iter().any(|d| d.id == display) {
                            display.clear();
                            let _ = tx.unbounded_send(Msg::Gone);
                        }
                        // The default: the main monitor (the agent's own default on
                        // Linux is the whole desktop).
                        if display.is_empty()
                            && displays.iter().any(|d| d.id == "all")
                            && let Some(main) = displays.iter().find(|d| d.main && d.id != "all")
                        {
                            display = main.id.clone();
                        }
                        // What this stream begins with, to tell when it has changed.
                        let place = shown_monitor(displays, &display).map(|d| Place::of(d, mac));
                        let _ = tx.unbounded_send(Msg::Showing(place));
                    }
                    let Some(link) = crate::fleet::link::get(&spec).await else {
                        let _ = tx.unbounded_send(Msg::Ended(format!("Can't reach the agent on {}.", spec.name), true));
                        return;
                    };
                    let network = link.network();
                    // Full resolution on a local network; further away, 1080p (an app's
                    // window: up to 4K wide, as a big one on a Retina Mac is).
                    let far = if display.starts_with("window:") { 3840 } else { 1920 };
                    let width = wanted.unwrap_or(if matches!(network, Some("Local network" | "This computer")) { NATIVE } else { far });
                    let via = [Some(if link.transport() == "direct" { "Direct" } else { "Over ssh" }), network].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                    let (channel, frames) = link.open_channel();
                    let request = json!({ "op": "desktop", "channel": channel, "fps": 30, "quality": 78, "max_width": width, "tiles": true, "display": display, "flow": true });
                    let (asked, what) = (Instant::now(), format!("{} {} (channel {channel}, {via})", spec.name, if display.is_empty() { "desktop" } else { display.as_str() }));
                    tracing::info!("desktop {what}: asking{}", if from_memory { " (its monitors as last heard)" } else { "" });
                    // (A Mac's window may take a second try at starting: see mac_screen.m.)
                    let reply = link.request(request, Duration::from_secs(30)).await;
                    match &reply {
                        Ok(r) if r["ok"].as_bool() == Some(true) => tracing::info!("desktop {what}: ready after {:?}", asked.elapsed()),
                        Ok(r) => tracing::info!("desktop {what}: refused after {:?}: {}", asked.elapsed(), r["error"]),
                        Err(e) => tracing::info!("desktop {what}: no answer after {:?}: {e}", asked.elapsed()),
                    }
                    match reply {
                        Ok(r) if r["ok"].as_bool() == Some(true) => {
                            let (w, h) = (r["width"].as_u64().unwrap_or(0) as u32, r["height"].as_u64().unwrap_or(0) as u32);
                            let note = r["note"].as_str().map(str::to_string);
                            // Its agent waits to hear what was shown (an older one doesn't).
                            let answers = (r["flow"].as_bool() == Some(true)).then(|| (link.clone(), channel));
                            let _ = tx.unbounded_send(Msg::Ready(Arc::new(Remote::Link(link.clone(), channel)), w, h, format!("{via}|{width}"), note, r));
                            break (frames, what, asked, answers);
                        }
                        Ok(r) => {
                            link.close_channel(channel);
                            // The monitors were as heard of a moment ago: this one
                            // may have gone since (unplugged, a fitted screen let
                            // go). Asked for now; the default one when it has.
                            if std::mem::take(&mut from_memory)
                                && !display.is_empty()
                                && let Ok(now) = engine.displays(&machine_id).await
                                && !now.iter().any(|d| d.id == display)
                            {
                                let _ = tx.unbounded_send(Msg::Listed);
                                displays = Some(now);
                                continue;
                            }
                            let why = r["error"].as_str().unwrap_or("The machine can't show its desktop.").to_string();
                            let _ = tx.unbounded_send(match (r["no_session"].as_bool(), r["gone"].as_bool()) {
                                (Some(true), _) => Msg::NoScreen(why),
                                (_, Some(true)) => Msg::Closed(why),
                                _ => Msg::Ended(why, false),
                            });
                            return;
                        }
                        Err(e) => {
                            link.close_channel(channel);
                            let _ = tx.unbounded_send(Msg::Ended(e, true));
                            return;
                        }
                    }
                };
                let mut pictured = false;
                // How many pictures it has shown, for an agent that waits to
                // hear. (None at first, at once: that's how long word takes.)
                let mut shown = 0u64;
                let say = |shown: u64| {
                    if let Some((link, channel)) = &answers {
                        link.send(*channel, INPUT, &serde_json::to_vec(&json!({ "t": "ack", "n": shown })).unwrap_or_default());
                    }
                };
                say(shown);
                while let Some((kind, bytes)) = frames.recv().await {
                    if kind == META {
                        if let Ok(meta) = serde_json::from_slice::<Value>(&bytes)
                            && tx.unbounded_send(Msg::Meta(meta)).is_err()
                        {
                            tracing::info!("desktop {what}: closed here");
                            return;
                        }
                        continue;
                    }
                    if kind != TILES && kind != FRAME {
                        continue;
                    }
                    // Decoding is real work; keep it off the runtime's async threads.
                    let canvas = canvas.clone();
                    let changed = tokio::task::spawn_blocking(move || if kind == TILES { paint_tiles(&canvas, &bytes) } else { paint_frame(&canvas, &bytes) })
                        .await
                        .unwrap_or(false);
                    // Said for every one, painted or not: the machine counts them.
                    shown += 1;
                    say(shown);
                    if changed && !std::mem::replace(&mut pictured, true) {
                        tracing::info!("desktop {what}: first picture after {:?}", asked.elapsed());
                    }
                    // One draw request at a time; the view takes the newest picture.
                    if changed && !pending.swap(true, std::sync::atomic::Ordering::AcqRel) && tx.unbounded_send(Msg::Changed).is_err() {
                        tracing::info!("desktop {what}: closed here");
                        return;
                    }
                }
                tracing::info!("desktop {what}: the machine ended it after {:?}", asked.elapsed());
                let _ = tx.unbounded_send(Msg::Ended("The desktop stream stopped.".into(), true));
            });
        }

        let feed = cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update_in(cx, |this, window, cx| {
                    for msg in batch {
                        match msg {
                            Msg::Ready(remote, w, h, via, note, info) => {
                                this.note = note;
                                if this.shows_window() {
                                    let scale = info["scale"].as_f64().filter(|s| *s > 0.).unwrap_or(1.);
                                    let shrunk = w as f64 / info["screen_width"].as_f64().filter(|s| *s > 0.).unwrap_or(w as f64);
                                    this.app = Some(AppShown { title: info["title"].as_str().unwrap_or_default().to_string(), scale: (scale * shrunk) as f32 });
                                }
                                this.remote = Some(remote);
                                if this.hidden {
                                    this.say_watched();
                                }
                                this.size = (w, h);
                                this.state = State::Live;
                                this.retries = 0;
                                this.resuming = false;
                                this.via = via.split_once('|').map_or(via.as_str(), |(v, _)| v).to_string();
                                this.take_keyboard(false, window, cx);
                            }
                            Msg::Changed => {
                                this.pending.store(false, std::sync::atomic::Ordering::Release);
                                let picture = {
                                    let c = this.canvas.lock().unwrap();
                                    image::RgbaImage::from_raw(c.w, c.h, c.data.clone())
                                };
                                if let Some(mut picture) = picture {
                                    // An app's window changes size as it's resized there.
                                    this.size = picture.dimensions();
                                    this.frames += 1;
                                    if this.frames == 1 && this.shows_window() {
                                        this.show_close_hint(cx);
                                    }
                                    if let Some(m) = this.crisp(window) {
                                        picture = enlarge(picture, m);
                                    }
                                    let image = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(picture)]));
                                    // Only the newest picture matters; free the one it replaces.
                                    if let Some(old) = this.frame.replace(image) {
                                        cx.drop_image(old, Some(window));
                                    }
                                }
                            }
                            Msg::Gone => this.display = None,
                            Msg::Showing(place) => this.place = place,
                            Msg::Listed => this.monitors_at = Some(Instant::now()),
                            Msg::Meta(meta) => this.apply_meta(&meta, window),
                            Msg::Closed(why) => {
                                this.remote = None;
                                this.resuming = false;
                                this.closed = true;
                                this.state = State::Ended(why);
                            }
                            Msg::NoScreen(why) => {
                                this.remote = None;
                                this.resuming = false;
                                this.no_screen = true;
                                this.state = State::Ended(why);
                            }
                            Msg::Ended(why, may_return) => {
                                this.remote = None;
                                if may_return && this.offline.is_none() && this.changing {
                                    // Its monitor is being changed: what's doing
                                    // that starts it again, on what comes of it.
                                    this.resuming = true;
                                    this.held_back = true;
                                    this.state = State::Connecting;
                                } else if may_return && this.offline.is_none() && this.retries < RETRIES {
                                    // The connection dropped (another network, a
                                    // moment's hiccup): pick the stream back up.
                                    this.retries += 1;
                                    this.resuming = true;
                                    this.state = State::Connecting;
                                    let delay = Duration::from_millis(500 * this.retries as u64).min(Duration::from_secs(3));
                                    this.retry = Some(cx.spawn_in(window, async move |this, cx| {
                                        cx.background_executor().timer(delay).await;
                                        let _ = this.update_in(cx, |this, window, cx| {
                                            if this.resuming && this.offline.is_none() {
                                                this.start(window, cx);
                                            }
                                        });
                                    }));
                                } else {
                                    this.resuming = false;
                                    this.state = State::Ended(why);
                                }
                            }
                        }
                    }
                    // Nothing to send keys to: this computer's shortcuts are its own.
                    if matches!(this.state, State::Ended(_)) {
                        this.give_keyboard_back(cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        // Replacing the task stops the previous stream's feed.
        self.stream = Some(feed);
    }

    /// While the whole desktop shows, a label over each monitor's corner that
    /// opens that monitor (clicks elsewhere still go to the machine).
    fn monitor_labels(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.display.as_deref() != Some("all") || self.frame.is_none() {
            return Vec::new();
        }
        let displays = self.engine.current().machines.iter().find(|m| m.id == self.machine).map(|m| m.displays.clone()).unwrap_or_default();
        let Some(all) = displays.iter().find(|d| d.id == "all") else { return Vec::new() };
        let (Some(rect), Some(area)) = (self.shown.get(), self.area.get()) else { return Vec::new() };
        if all.width <= 0. {
            return Vec::new();
        }
        let theme = cx.theme();
        let scale = points(rect.size.width) / all.width as f32;
        let (ox, oy) = (points(rect.origin.x - area.origin.x), points(rect.origin.y - area.origin.y));
        displays
            .iter()
            .filter(|d| d.id != "all")
            .map(|d| {
                let id = d.id.clone();
                div()
                    .id(SharedString::from(format!("mon-label-{}", d.id)))
                    .absolute()
                    .left(px(ox + d.x as f32 * scale + 8.))
                    .top(px(oy + d.y as f32 * scale + 8.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(24.))
                    .px(px(9.))
                    .rounded(crate::ui::kit::corner(7.))
                    .bg(gpui::black().opacity(0.62))
                    .border_1()
                    .border_color(gpui::white().opacity(0.18))
                    .text_size(px(12.))
                    .text_color(gpui::white())
                    .cursor_pointer()
                    .hover(|st| st.bg(theme.accent))
                    .when(d.is_added(), |el| el.child(kit::dot(theme.accent, 6.)))
                    .child(d.name.clone())
                    .child(kit::icon("external-link", 11., gpui::white().opacity(0.8)))
                    // The click is for the label, not the machine.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, window, cx| this.set_display(Some(id.clone()), window, cx)))
                    .into_any_element()
            })
            .collect()
    }

    /// "Live", "Connecting…" or why it ended, for the page header.
    pub fn status(&self) -> String {
        if let (Some(why), false) = (&self.offline, matches!(self.state, State::Live)) {
            return why.clone();
        }
        if self.changing {
            return if self.fitting { "Fitting the screen…" } else { "Changing the monitor…" }.into();
        }
        if let Some(e) = &self.change_error {
            return e.clone();
        }
        match &self.state {
            State::Connecting if self.resuming => "Reconnecting…".into(),
            State::Connecting => "Connecting…".into(),
            State::Live if self.frame.is_none() => "Waiting for the first frame…".into(),
            State::Live => match &self.note {
                Some(n) => format!("Live · {}×{} · {n}", self.size.0, self.size.1),
                None => format!("Live · {}×{}", self.size.0, self.size.1),
            },
            State::Ended(why) => why.clone(),
        }
    }

    /// The mouse position in frame pixels, when it's over the frame.
    fn at(&self, p: Point<Pixels>) -> Option<(f64, f64)> {
        frame_point(self.shown.get()?, self.size, p, false)
    }

    fn send(&self, event: Value) {
        if let Some(r) = self.remote.as_ref().filter(|_| self.can_control) {
            r.input(event);
        }
    }

    /// Lets go of a mouse button there, at the place on the picture nearest
    /// the mouse. A Mac and Linux move the pointer to where a release says:
    /// let go off the picture, a drag ends at the edge it left by, not in the
    /// screen's corner.
    fn button_up(&self, b: u64, position: Point<Pixels>) {
        let (x, y) = self.shown.get().and_then(|shown| frame_point(shown, self.size, position, true)).unwrap_or((0., 0.));
        self.send(json!({ "t": "button", "b": b, "down": false, "x": x, "y": y }));
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
        // ~120 moves a second is plenty.
        if self.last_move.elapsed() < Duration::from_millis(8) {
            return;
        }
        if let Some((x, y)) = self.at(e.position) {
            self.last_move = Instant::now();
            self.send(json!({ "t": "move", "x": x, "y": y }));
        }
    }

    /// A mouse button pressed or let go here, with the modifiers its event has.
    fn mouse_button(&mut self, button: MouseButton, modifiers: Modifiers, position: Point<Pixels>, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_control {
            return;
        }
        // A ⌃-click is a right click (GPUI makes it one), let go as it was pressed (see `button_there`).
        let Some(button) = desktop_keys::button_there(button, native_left()) else { return };
        if !down && button.0 == 1 && std::mem::take(&mut self.moving) {
            // The press dragged this window (see the left button's listener).
            return;
        }
        let b = if down {
            window.focus(&self.focus);
            cx.notify();
            self.release.other();
            (self.keys_menu, self.monitor_menu) = (None, None);
            // What's held now, as the click has it: a modifier let go where the
            // view didn't hear of it would stay held there, and turn the click
            // into another (⌃ held on a Mac makes every left click a right one).
            self.click_modifiers(modifiers, cx);
            self.alt_needed();
            let keys = self.mods.needed();
            self.send_keys(keys);
            // A button still down there, its release never heard: let go first.
            for held in self.buttons.press(button) {
                self.button_up(held, position);
            }
            button.1
        } else {
            self.buttons.release(button)
        };
        if !down {
            // Let go outside the frame too: still released there.
            self.button_up(b, position);
        } else if let Some((x, y)) = self.at(position) {
            self.send(json!({ "t": "button", "b": b, "down": true, "x": x, "y": y }));
        }
    }

    /// A mouse button let go where the view isn't under the mouse: over the
    /// toolbar, another pane, off the window (easily, at the end of a drag).
    /// GPUI only calls `on_mouse_up` over the view, so the machine never heard
    /// of it and kept the button held. Out there the view hears every release
    /// in its window: only one whose press was the view's is passed on.
    fn mouse_up_out(&mut self, button: MouseButton, position: Point<Pixels>) {
        let Some(button) = desktop_keys::button_there(button, native_left()) else { return };
        if button.0 == 1 {
            // A press that dragged this window ends here too.
            self.moving = false;
        }
        if let Some(b) = self.buttons.release_pressed(button) {
            self.button_up(b, position);
        }
    }

    fn scroll(&mut self, e: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((x, y)) = self.at(e.position) else { return };
        let lines = match e.delta {
            ScrollDelta::Lines(l) => l.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 40.,
        };
        self.scroll_rest += lines;
        let notches = self.scroll_rest.trunc();
        if notches != 0. {
            self.scroll_rest -= notches;
            // What's held now, as a click does: with a ⌃ still held there (let
            // go where the view didn't hear of it) the wheel zooms instead.
            // Only while the view has the keyboard: the wheel doesn't take it
            // as a click does, and without it a key pressed there for this
            // would never be heard let go.
            if window.is_window_active() && self.focus.is_focused(window) {
                self.click_modifiers(e.modifiers, cx);
            }
            self.alt_needed();
            let keys = self.mods.needed();
            self.send_keys(keys);
            // Wheel up scrolls content up: X's button 4 (negative dy).
            self.send(json!({ "t": "scroll", "dy": -(notches as i64), "dx": 0, "x": x, "y": y }));
        }
    }

    /// The modifiers held with a click or a turn of the wheel, when they aren't
    /// what the machine was told (the view didn't hear them change: macOS kept
    /// the event, or it went elsewhere). As `on_modifiers_changed` does, but
    /// Option let go isn't Alt tapped there (that opens a Windows app's menu).
    fn click_modifiers(&mut self, mut m: Modifiers, cx: &App) {
        // The Windows key, when the keyboard hook took it (GPUI never hears of it).
        m.platform |= self.hook_super;
        let held = self.mods.held();
        if (Modifiers { function: false, ..m }) == (Modifiers { function: false, ..held }) {
            return;
        }
        if m.shift != held.shift {
            self.let_go_characters();
        }
        if !m.alt {
            let alt = self.option.let_go();
            self.tell_alt(alt);
        }
        self.modifiers(m, option_may_type(cx));
    }

    /// Tells the machine about modifier keys pressed or let go. `may_type`:
    /// a key pressed with Option can be a character here (see `OptionKey`).
    /// Which key each is there: see `Mods`.
    fn modifiers(&mut self, mut m: Modifiers, may_type: bool) {
        // The Windows key, when the keyboard hook took it.
        m.platform |= self.hook_super;
        // Alt first: what stands in for it there ends with what's held (`Mods::set`).
        let alt = self.option.pressed(m.alt, may_type);
        self.tell_alt(alt);
        let keys = self.mods.set(m);
        self.send_keys(keys);
    }

    fn send_keys(&self, keys: Vec<desktop_keys::Event>) {
        for (sym, down) in keys {
            self.send(json!({ "t": "key", "keysym": sym, "down": down }));
        }
    }

    fn tell_alt(&mut self, changes: &[bool]) {
        for down in changes {
            let keys = self.mods.alt(*down);
            self.send_keys(keys);
        }
    }

    fn alt_needed(&mut self) {
        let alt = self.option.needed();
        self.tell_alt(alt);
    }

    fn alt_for_typing(&mut self) {
        let alt = self.option.typing();
        self.tell_alt(alt);
    }

    /// Types characters on the machine, whatever its own keyboard's layout.
    /// Nothing stays held there that would change them.
    fn type_text(&mut self, text: &str) {
        self.alt_for_typing();
        self.modifiers(Modifiers { shift: false, ..self.mods.held() }, false);
        self.send(json!({ "t": "text", "s": text }));
    }

    fn key(&mut self, key: &str, down: bool, cx: &mut Context<Self>) {
        if !self.can_control {
            return;
        }
        // The key as the machine's keyboard has it: ⌘Q from a Mac is Alt+F4
        // on Windows (see `Mods`).
        let key = if down {
            self.release.other();
            let pressed = self.mods.key_down(key);
            self.send_keys(pressed.before);
            pressed.key
        } else {
            self.mods.key_up(key)
        };
        let Some(key) = key else {
            cx.stop_propagation();
            return;
        };
        if let Some(sym) = keysym(&key) {
            // A key let go that's not down there: its character went as text, or
            // it was let go when Shift changed (see `let_go_characters`).
            if down || self.keys_down.contains(&sym) {
                self.send(key_event(sym, down));
            }
            self.keys_down.retain(|x| *x != sym);
            // A Mac doesn't say when a key is let go while ⌘ is held: it's let go
            // there at once (held here, it repeats from here), or ⌘Tab would
            // leave Tab down on the machine, repeating.
            if down && cfg!(target_os = "macos") && self.mods.held().platform {
                self.send(key_event(sym, false));
            } else if down {
                self.keys_down.push(sym);
            }
            cx.stop_propagation();
        }
    }

    /// Shift changed. A key down that's a character has another name now (`@`
    /// pressed, `2` let go), so its key-up couldn't be matched: it's let go now.
    fn let_go_characters(&mut self) {
        let (characters, rest): (Vec<u32>, Vec<u32>) = std::mem::take(&mut self.keys_down).into_iter().partition(|sym| is_character(*sym));
        self.keys_down = rest;
        for sym in characters {
            self.send(key_event(sym, false));
        }
    }

    /// Where this computer's own shortcuts go, for the toolbar.
    pub fn shortcuts(&self) -> Shortcuts {
        use crate::capture::Ready;
        if !self.can_control || self.shows_window() {
            return Shortcuts::NotOffered;
        }
        if self.capture.is_some() {
            return Shortcuts::There;
        }
        match crate::capture::ready() {
            Ready::Yes => Shortcuts::Here,
            Ready::NeedsPermission => Shortcuts::NeedsPermission,
            Ready::No => Shortcuts::NotOffered,
        }
    }

    /// Starts sending this computer's own shortcuts to the machine (see
    /// `crate::capture`), if the desktop has the keyboard. `asked`: the user
    /// just said so (the release key, the toolbar); else only when Settings
    /// has it on and they haven't given the keyboard back. Not for an app's
    /// window, which is a window here like any other.
    fn take_keyboard(&mut self, asked: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.try_take_keyboard(asked, 0, window, cx);
    }

    fn try_take_keyboard(&mut self, asked: bool, tried: u32, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = asked || (self.engine.settings().desktop_shortcuts && !self.given_back);
        if self.capture.is_some() || !wanted || !self.can_control || self.shows_window() || self.remote.is_none() {
            return;
        }
        if !self.focus.is_focused(window) || !window.is_window_active() {
            return;
        }
        let Some(mut capture) = crate::capture::Capture::start(window) else {
            // Something else may hold the keyboard for a moment: on X11, the
            // window switcher that just brought it here. A few more tries.
            if tried < 5 && crate::capture::ready() == crate::capture::Ready::Yes {
                cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(200)).await;
                    let _ = this.update_in(cx, |this, window, cx| this.try_take_keyboard(asked, tried + 1, window, cx));
                })
                .detach();
            }
            return;
        };
        // Windows: the keys its hook takes never reach GPUI.
        self.taken = capture.keys().map(|mut keys| {
            cx.spawn(async move |this, cx| {
                while let Some((key, down)) = keys.next().await {
                    if this.update(cx, |this, cx| this.taken_key(key, down, cx)).is_err() {
                        break;
                    }
                }
            })
        });
        self.capture = Some(capture);
        self.mods.set_taking(true);
        // X11: once the grab has settled (see `lost_keyboard`), make sure the
        // keyboard didn't really go elsewhere meanwhile.
        if cfg!(target_os = "linux") {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(450)).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if !window.is_window_active() || !this.focus.is_focused(window) {
                        this.lost_keyboard(cx);
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// This computer's shortcuts are its own again.
    fn give_keyboard_back(&mut self, cx: &mut Context<Self>) {
        if self.capture.take().is_some() {
            self.taken = None;
            self.mods.set_taking(false);
            // A key its hook took may still be down there.
            self.let_go();
            cx.notify();
        }
    }

    /// The desktop lost the keyboard (another app, a click elsewhere): nothing
    /// stays held on the machine, and this computer's shortcuts are its own.
    fn lost_keyboard(&mut self, cx: &mut Context<Self>) {
        // An X11 grab takes the keyboard from the window for a moment as it
        // starts: that isn't the keyboard going elsewhere.
        if self.capture.as_ref().is_some_and(|c| c.settling()) {
            return;
        }
        self.let_go();
        self.give_keyboard_back(cx);
    }

    /// The release key or the toolbar: this computer's shortcuts change
    /// sides. `clicked`: from the toolbar, where a Mac that hasn't allowed
    /// Muxin under Accessibility yet is asked to.
    pub fn switch_keyboard(&mut self, clicked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.capture.is_some() {
            self.given_back = true;
            self.give_keyboard_back(cx);
            return;
        }
        self.given_back = false;
        if clicked {
            window.focus(&self.focus);
            if crate::capture::ready() == crate::capture::Ready::NeedsPermission {
                crate::capture::ask_permission();
            }
        }
        self.take_keyboard(true, window, cx);
        cx.notify();
    }

    /// A key the keyboard hook took before GPUI saw it (Windows): the Windows
    /// key, or one Windows keeps with Alt or Ctrl held (Alt+Tab).
    fn taken_key(&mut self, key: &'static str, down: bool, cx: &mut Context<Self>) {
        if key == "super" {
            self.hook_super = down;
            if down {
                self.release.other();
            }
            // (`modifiers` adds the Windows key back as the hook has it now.)
            self.modifiers(Modifiers { platform: false, ..self.mods.held() }, false);
            return;
        }
        if down {
            self.alt_needed();
        }
        self.key(key, down, cx);
    }

    /// Opens or closes the Keys menu, under where its button was clicked.
    pub fn toggle_keys_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.keys_menu = if self.keys_menu.is_some() { None } else { Some(at) };
        self.monitor_menu = None;
        cx.notify();
    }

    /// Opens or closes the monitor's menu, under where its button was clicked.
    pub fn toggle_monitor_menu(&mut self, at: Point<Pixels>, cx: &mut Context<Self>) {
        self.monitor_menu = if self.monitor_menu.is_some() { None } else { Some(at) };
        self.keys_menu = None;
        cx.notify();
    }

    /// The monitor's menu: the sizes it can be set to, its own first, and on
    /// desktops that offer it, how big things are. Kept out of the bar: most
    /// of the time a monitor is left at its own size.
    fn monitor_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = self.monitor_menu?;
        let shown = self.monitor().filter(|d| !d.fit && has_monitor_menu(d))?;
        let theme = cx.theme();
        const WIDTH: f32 = 216.;
        // Under its button, inside the picture.
        let left = self.area.get().map_or(8., |area| (points(at.x - area.origin.x) - WIDTH / 2.).min(points(area.size.width) - WIDTH - 8.).max(8.));
        let row = |id: SharedString, label: String, note: String, on: bool| {
            div()
                .id(id)
                .h(px(28.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .rounded(crate::ui::kit::corner(5.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(theme.text)
                .when(on, |d| d.bg(theme.element_selected))
                .when(!on, |d| d.hover(|st| st.bg(theme.ghost_hover)))
                .child(label)
                .child(div().text_size(px(11.5)).text_color(theme.text_placeholder).child(note))
        };
        let heading = |text: &'static str| div().px(px(10.)).pt(px(6.)).pb(px(4.)).text_size(px(11.)).text_color(theme.text_placeholder).child(text);
        let rows = size_rows(&shown);
        let sizes = (rows.len() > 1).then(|| {
            let lines: Vec<_> = rows
                .into_iter()
                .map(|r| {
                    let (id, size) = (shown.id.clone(), r.size);
                    row(format!("monitor-size-{}x{}", size.0, size.1).into(), r.label, r.note, r.on).on_click(cx.listener(move |this, _, window, cx| {
                        this.monitor_menu = None;
                        this.change_display(id.clone(), Some(size), None, window, cx);
                    }))
                })
                .collect();
            div().flex().flex_col().child(heading("Resolution")).children(lines)
        });
        let choices = shown.scale_choices();
        let scales = (!choices.is_empty()).then(|| {
            let lines: Vec<_> = choices
                .into_iter()
                .map(|scale| {
                    let id = shown.id.clone();
                    let (label, note) = shown.scale_label(scale);
                    row(format!("monitor-scale-{label}").into(), label, note.into(), (shown.scale - scale).abs() < 0.01).on_click(cx.listener(move |this, _, window, cx| {
                        this.monitor_menu = None;
                        this.change_display(id.clone(), None, Some(scale), window, cx);
                    }))
                })
                .collect();
            div().flex().flex_col().child(heading("Scale")).children(lines)
        });
        Some(
            div()
                .absolute()
                .top(px(6.))
                .left(px(left))
                .w(px(WIDTH))
                .p(px(4.))
                .flex()
                .flex_col()
                .rounded(crate::ui::kit::corner(8.))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .when(!crate::ui::kit::square(), |d| d.shadow_lg())
                .occlude()
                // A click in the menu isn't a click on the machine's screen.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(sizes)
                .children(scales)
                .into_any_element(),
        )
    }

    /// Presses a combination on the machine ("ctrl+right"), as the Keys menu
    /// does: with nothing else held there.
    fn send_combo(&mut self, keys: &str) {
        let Some(syms) = desktop_keys::combo_keys(keys).filter(|_| self.can_control) else { return };
        self.let_go();
        for sym in &syms {
            self.send(json!({ "t": "key", "keysym": sym, "down": true }));
        }
        for sym in syms.iter().rev() {
            self.send(json!({ "t": "key", "keysym": sym, "down": false }));
        }
    }

    /// The Keys menu: combinations this keyboard can't send, or that this
    /// computer keeps for itself, sent by a click.
    fn keys_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = self.keys_menu.filter(|_| self.can_control)?;
        let theme = cx.theme();
        const WIDTH: f32 = 228.;
        // Under its button, inside the picture.
        let left = self.area.get().map_or(8., |area| (points(at.x - area.origin.x) - WIDTH / 2.).min(points(area.size.width) - WIDTH - 8.).max(8.));
        let windows = self.platform.starts_with("windows");
        let rows = desktop_keys::menu(&self.platform, self.mac).into_iter().enumerate().map(|(i, combo)| {
            div()
                .id(("desktop-key", i))
                .h(px(28.))
                .px(px(10.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .rounded(crate::ui::kit::corner(5.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(theme.text)
                .hover(|st| st.bg(theme.ghost_hover))
                .child(combo.label)
                .child(div().text_size(px(11.5)).text_color(theme.text_placeholder).child(desktop_keys::combo_label(combo.keys, &self.platform, self.mac)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.send_combo(combo.keys);
                    this.keys_menu = None;
                    cx.notify();
                }))
        });
        Some(
            div()
                .absolute()
                .top(px(6.))
                .left(px(left))
                .w(px(WIDTH))
                .p(px(4.))
                .flex()
                .flex_col()
                .rounded(crate::ui::kit::corner(8.))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .when(!crate::ui::kit::square(), |d| d.shadow_lg())
                .occlude()
                // A click in the menu isn't a click on the machine's screen.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(rows)
                .when(windows, |d| {
                    d.child(div().px(px(10.)).pt(px(6.)).pb(px(4.)).text_size(px(11.)).text_color(theme.text_placeholder).child("Not Ctrl+Alt+Del or Win+L:"))
                        .child(div().px(px(10.)).pb(px(4.)).text_size(px(11.)).text_color(theme.text_placeholder).child("Windows takes those from its own keyboard only."))
                })
                .into_any_element(),
        )
    }

    /// Lets go of every key, modifier and button the machine was told is down.
    fn let_go(&mut self) {
        for sym in std::mem::take(&mut self.keys_down) {
            self.send(json!({ "t": "key", "keysym": sym, "down": false }));
        }
        self.composing.clear();
        // Keys let go from here on may never be heard of: the release key starts over.
        self.release = ReleaseKey::default();
        // (Its Alt goes with the rest.)
        let _ = self.option.let_go();
        self.hook_super = false;
        let keys = self.mods.let_go();
        self.send_keys(keys);
        for b in self.buttons.let_go() {
            self.send(json!({ "t": "button", "b": b, "down": false, "x": 0, "y": 0 }));
        }
    }
}

/// Option on this side, and what the machine knows about Alt. On a Mac layout
/// that types with Option, it can't be told Alt is down when Option goes down:
/// a character may come next, which Alt would turn into a shortcut, and Alt let
/// go just before it would open a Windows app's menu. So Alt waits until
/// something needs it: a key that isn't a character (Alt+Tab, Alt+F4), the mouse,
/// or Option let go by itself. On other layouts it's told at once.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum OptionKey {
    #[default]
    Up,
    /// Down, and nothing has needed Alt yet.
    Waiting,
    /// Down, and the last thing it did was type a character.
    Typed,
    /// Down, and the machine has been told Alt is down.
    Told,
}

impl OptionKey {
    /// Option is down or up here: what to tell the machine, in order (true: Alt down).
    fn pressed(&mut self, down: bool, may_type: bool) -> &'static [bool] {
        let (next, alt): (Self, &'static [bool]) = match (*self, down) {
            (Self::Up, true) if may_type => (Self::Waiting, &[]),
            (Self::Up, true) => (Self::Told, &[true]),
            (state, true) => (state, &[]),
            // By itself, it was Alt pressed and let go.
            (Self::Waiting, false) => (Self::Up, &[true, false]),
            (Self::Told, false) => (Self::Up, &[false]),
            (_, false) => (Self::Up, &[]),
        };
        *self = next;
        alt
    }

    /// Something that isn't a character, with Option down: it's Alt after all.
    fn needed(&mut self) -> &'static [bool] {
        if matches!(self, Self::Waiting | Self::Typed) {
            *self = Self::Told;
            return &[true];
        }
        &[]
    }

    /// A character, with Option down or not: Alt mustn't be down there for it.
    fn typing(&mut self) -> &'static [bool] {
        let alt: &'static [bool] = if *self == Self::Told { &[false] } else { &[] };
        if *self != Self::Up {
            *self = Self::Typed;
        }
        alt
    }

    /// The view is going away from the keys: no Alt left held, and none pressed.
    fn let_go(&mut self) -> &'static [bool] {
        let told = *self == Self::Told;
        *self = Self::Up;
        if told { &[false] } else { &[] }
    }
}

/// What the Mac's input method types on the machine. It only gets what `key_down`
/// leaves to it: characters on Option, and whatever a dead key among them
/// starts (German Option+N then N: `ñ`; then Space: `~`). Nothing draws the
/// waiting accent: it shows on the machine when it's typed.
struct DesktopInput(Entity<DesktopView>);

impl InputHandler for DesktopInput {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, cx: &mut App) -> Option<UTF16Selection> {
        let composing = &self.0.read(cx).composing;
        Some(UTF16Selection { range: composing.range_to_utf16(composing.selected.clone()), reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let text = &self.0.read(cx).composing.text;
        (!text.is_empty()).then(|| 0..text.encode_utf16().count())
    }

    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, cx: &mut App) -> Option<String> {
        let composing = &self.0.read(cx).composing;
        let range = composing.range_from_utf16(range);
        *adjusted = Some(composing.range_to_utf16(range.clone()));
        Some(composing.text[range].to_string())
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut App) {
        self.0.update(cx, |view, _| {
            view.composing.clear();
            view.type_text(text);
        });
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut App) {
        self.0.update(cx, |view, _| view.composing.update(range, text, selected));
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        self.0.update(cx, |view, _| view.composing.clear());
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: &mut Window, cx: &mut App) -> Option<Bounds<Pixels>> {
        self.0.read(cx).area.get()
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }

    /// Option+key held repeats it, as other keys do here, with no accent picker.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }
}

/// A picture `m` times as big, each pixel an m×m block (see `DesktopView::crisp`).
fn enlarge(picture: image::RgbaImage, m: u32) -> image::RgbaImage {
    let (w, h) = picture.dimensions();
    let src = picture.as_raw();
    let mut out = Vec::with_capacity((w * h * m * m * 4) as usize);
    let mut row = Vec::with_capacity((w * m * 4) as usize);
    for y in 0..h as usize {
        row.clear();
        for px in src[y * w as usize * 4..(y + 1) * w as usize * 4].as_chunks::<4>().0 {
            for _ in 0..m {
                row.extend_from_slice(px);
            }
        }
        for _ in 0..m {
            out.extend_from_slice(&row);
        }
    }
    image::RgbaImage::from_raw(w * m, h * m, out).unwrap_or(picture)
}

/// The pointer for a shape an app's window has there (see agent/src/desktop.rs).
fn pointer_style(kind: &str) -> gpui::CursorStyle {
    use gpui::CursorStyle::*;
    match kind {
        "text" => IBeam,
        "hand" => PointingHand,
        "ew" => ResizeLeftRight,
        "ns" => ResizeUpDown,
        "nwse" => ResizeUpLeftDownRight,
        "nesw" => ResizeUpRightDownLeft,
        "move" => ClosedHand,
        "no" => OperationNotAllowed,
        "crosshair" => Crosshair,
        _ => Arrow,
    }
}

/// Paints a TILES message into the canvas: `[w][h][count]`, then each
/// `[x][y][w][h][len: u32][jpeg]`. Patches decode side by side.
fn paint_tiles(canvas: &std::sync::Mutex<Canvas>, msg: &[u8]) -> bool {
    let u16_at = |o: usize| msg.get(o..o + 2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize);
    let (Some(fw), Some(fh), Some(n)) = (u16_at(0), u16_at(2), u16_at(4)) else { return false };
    let mut patches = Vec::with_capacity(n);
    let mut o = 6;
    for _ in 0..n {
        let (Some(x), Some(y), Some(w), Some(h)) = (u16_at(o), u16_at(o + 2), u16_at(o + 4), u16_at(o + 6)) else { return false };
        let Some(len) = msg.get(o + 8..o + 12).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize) else { return false };
        let Some(jpeg) = msg.get(o + 12..o + 12 + len) else { return false };
        patches.push((x, y, w, h, jpeg));
        o += 12 + len;
    }
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8).min(patches.len().max(1));
    let per = patches.len().div_ceil(workers).max(1);
    let decoded: Vec<(usize, usize, image::RgbaImage)> = std::thread::scope(|s| {
        let handles: Vec<_> = patches
            .chunks(per)
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|(x, y, _, _, jpeg)| {
                            let img = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).ok()?.into_rgba8();
                            Some((*x, *y, img))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut c = canvas.lock().unwrap();
    if (c.w as usize, c.h as usize) != (fw, fh) {
        *c = Canvas { w: fw as u32, h: fh as u32, data: vec![0; fw * fh * 4] };
    }
    for (x, y, img) in decoded {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let rgba = img.as_raw();
        for row in 0..h.min(fh.saturating_sub(y)) {
            let width = w.min(fw.saturating_sub(x));
            let dst = ((y + row) * fw + x) * 4;
            let src = row * w * 4;
            for (d, s) in c.data[dst..dst + width * 4].chunks_exact_mut(4).zip(rgba[src..src + width * 4].chunks_exact(4)) {
                d.copy_from_slice(&[s[2], s[1], s[0], 255]);
            }
        }
    }
    true
}

/// Paints a whole-frame JPEG (`[w][h][jpeg]`) into the canvas.
fn paint_frame(canvas: &std::sync::Mutex<Canvas>, msg: &[u8]) -> bool {
    let Some(img) = msg.get(4..).and_then(|j| image::load_from_memory_with_format(j, image::ImageFormat::Jpeg).ok()) else { return false };
    let mut data = img.into_rgba8();
    let (w, h) = data.dimensions();
    for px in data.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    *canvas.lock().unwrap() = Canvas { w, h, data: data.into_raw() };
    true
}

impl Render for DesktopView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // (Drawn, so it's looked at, whatever the window thought.)
        self.set_hidden(false);
        self.follow_fit(window, cx);
        let theme = cx.theme();
        let frame = self.frame.clone();
        let size = self.size;
        let shown = self.shown.clone();
        let area = self.area.clone();
        let (focus, view) = (self.focus.clone(), cx.entity());
        let picture = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                // Another size: drawn once more, so what goes by it does
                // (a fitted screen follows the view) though nothing else changes.
                if area.replace(Some(bounds)).is_some_and(|was| was.size != bounds.size) {
                    window.request_animation_frame();
                }
                if cfg!(target_os = "macos") {
                    window.handle_input(&focus, DesktopInput(view), cx);
                }
                let Some(frame) = frame else { return };
                // Fit the frame inside, keeping its shape.
                let (w, h) = (size.0.max(1) as f32, size.1.max(1) as f32);
                let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let s = (bw / w).min(bh / h);
                let (dw, dh) = (w * s, h * s);
                let rect = Bounds::new(
                    gpui::point(bounds.origin.x + gpui::px((bw - dw) / 2.), bounds.origin.y + gpui::px((bh - dh) / 2.)),
                    gpui::size(gpui::px(dw), gpui::px(dh)),
                );
                shown.set(Some(rect));
                let _ = window.paint_image(rect, Corners::default(), frame, 0, false);
            },
        )
        .size_full();
        let offline = self.offline.clone().filter(|_| !matches!(self.state, State::Live));
        let waiting = match (&self.state, offline) {
            (_, Some(why)) => Some(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(kit::color_tile("power", 44.))
                    .child(div().text_size(px(14.)).text_color(theme.text).child(why))
                    .child(div().text_size(px(12.5)).text_color(theme.text_muted).child("Comes back when it does.")),
            ),
            (State::Ended(why), None) => Some(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(kit::color_tile("monitor", 44.))
                    .child(div().max_w(px(460.)).text_center().text_size(px(13.)).text_color(theme.text_muted).child(why.clone()))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            // Nobody's screen: the machine's own remote desktop can sign someone in.
                            .when(self.no_screen, |d| {
                                d.child(
                                    Button::new("desktop-remote", crate::fleet::remote_desktop::open_label(&self.platform))
                                        .icon("external-link")
                                        .style(ButtonStyle::Primary)
                                        .disabled(self.opening)
                                        .on_click(cx.listener(|this, _, _, cx| this.open_remote(cx))),
                                )
                            })
                            .child(Button::new("desktop-retry", "Try again").icon("refresh-cw").on_click(cx.listener(|this, _, window, cx| {
                                this.retries = 0;
                                this.start(window, cx);
                                cx.notify();
                            })))
                            // An app's window has no title bar of its own until it shows.
                            .when(self.shows_window(), |d| d.child(Button::new("desktop-close-app", "Close").icon("x").on_click(|_, window, _| window.remove_window()))),
                    )
                    .children(self.opened.clone().map(|(text, failed)| {
                        div().max_w(px(460.)).text_center().text_size(px(12.5)).text_color(if failed { theme.error } else { theme.text_muted }).child(text)
                    })),
            ),
            (State::Connecting, None) if self.resuming && self.frame.is_some() => Some(
                div().flex().items_center().gap(px(10.)).child(spinner("desktop-resume", 16., theme.text_muted)).child(
                    div().text_size(px(13.)).text_color(theme.text_muted).child("Reconnecting…"),
                ),
            ),
            _ if self.frame.is_none() => Some(
                div().flex().items_center().gap(px(10.)).child(spinner("desktop-wait", 16., theme.text_muted)).child(
                    div().text_size(px(13.)).text_color(theme.text_muted).child(self.status()),
                ),
            ),
            _ => None,
        };
        // Showing every screen: each monitor's name over its corner opens it.
        let labels = self.monitor_labels(cx);
        let keys_menu = self.keys_menu(cx);
        let monitor_menu = self.monitor_menu(cx);
        let hint = self.hint.filter(|until| Instant::now() < *until && self.frame.is_some()).map(|_| {
            let keys = if cfg!(target_os = "macos") { "⌘W" } else { "Ctrl+Shift+W" };
            div().absolute().bottom(px(18.)).left_0().right_0().flex().justify_center().child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(30.))
                    .px(px(14.))
                    .rounded(crate::ui::kit::corner(15.))
                    .bg(gpui::black().opacity(0.72))
                    .border_1()
                    .border_color(gpui::white().opacity(0.14))
                    .text_size(px(12.5))
                    .text_color(gpui::white())
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(keys))
                    .child(div().text_color(gpui::white().opacity(0.8)).child("closes this window")),
            )
        });
        div()
            .id("desktop")
            .key_context(if self.capture.is_some() { TAKEN_CONTEXT } else { CONTEXT })
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(gpui::black())
            // An app's window: the pointer shaped as it is there.
            .cursor(if self.shows_window() { self.pointer } else { gpui::CursorStyle::Arrow })
            .child(picture)
            .children(labels)
            .children(hint)
            // Over the last picture, dimmed: it's no longer live.
            .children(waiting.map(|w| div().absolute().inset_0().flex().items_center().justify_center().when(self.frame.is_some(), |d| d.bg(gpui::black().opacity(0.72))).child(w)))
            .children(keys_menu)
            .children(monitor_menu)
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, w, cx| {
                    // A press on the app's own title bar drags this window, as
                    // a title bar here would (a double click zooms it).
                    this.moving = this.drags_window(e.position);
                    if this.moving {
                        super::title_bar_press(e, w);
                        return;
                    }
                    this.mouse_button(e.button, e.modifiers, e.position, true, w, cx)
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(|this, e: &MouseDownEvent, w, cx| this.mouse_button(e.button, e.modifiers, e.position, true, w, cx)))
            .on_mouse_down(MouseButton::Middle, cx.listener(|this, e: &MouseDownEvent, w, cx| this.mouse_button(e.button, e.modifiers, e.position, true, w, cx)))
            // (A release after a press that dragged the window goes nowhere: see `mouse_button`.)
            .on_mouse_up(MouseButton::Left, cx.listener(|this, e: &MouseUpEvent, w, cx| this.mouse_button(e.button, e.modifiers, e.position, false, w, cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|this, e: &MouseUpEvent, w, cx| this.mouse_button(e.button, e.modifiers, e.position, false, w, cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|this, e: &MouseUpEvent, w, cx| this.mouse_button(e.button, e.modifiers, e.position, false, w, cx)))
            // Let go anywhere else, which `on_mouse_up` doesn't hear of.
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, e: &MouseUpEvent, _, _| this.mouse_up_out(e.button, e.position)))
            .on_mouse_up_out(MouseButton::Right, cx.listener(|this, e: &MouseUpEvent, _, _| this.mouse_up_out(e.button, e.position)))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(|this, e: &MouseUpEvent, _, _| this.mouse_up_out(e.button, e.position)))
            .on_scroll_wheel(cx.listener(Self::scroll))
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, window, cx| {
                if e.modifiers.shift != this.mods.held().shift {
                    this.let_go_characters();
                }
                this.modifiers(e.modifiers, option_may_type(cx));
                // Ctrl+Alt by themselves: the keyboard's shortcuts change sides.
                if this.release.modifiers(&e.modifiers) && this.can_control && !this.shows_window() {
                    this.switch_keyboard(false, window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                // ⌘W closes an app's window here, as any window here (Ctrl+Shift+W
                // off a Mac: Ctrl+W is the app's); the app goes on there.
                let m = e.keystroke.modifiers;
                let close = if cfg!(target_os = "macos") { m.platform && !m.shift } else { m.control && m.shift };
                if this.shows_window() && close && e.keystroke.key.eq_ignore_ascii_case("w") {
                    cx.stop_propagation();
                    // The machine was told those keys are down: not left so.
                    this.let_go();
                    window.remove_window();
                    return;
                }
                // What this keyboard types with Option goes to the input method,
                // then `type_text`: the character itself, not the key, as the
                // machine's own layout may have it elsewhere or not at all.
                if cfg!(target_os = "macos") && keys::option_types_text(&e.keystroke, cx.keyboard_layout().id()) {
                    // Now, not when it's typed: a dead key types nothing yet,
                    // and Option let go after it isn't Alt pressed and let go.
                    this.alt_for_typing();
                    // A dead key held down has nothing to repeat.
                    if e.is_held && e.keystroke.key_char.as_ref().is_some_and(|c| c.ends_with('\u{a0}')) {
                        cx.stop_propagation();
                    }
                    return;
                }
                // Whether this key waits for the next is the input method's to know.
                if cfg!(target_os = "macos") && may_wait_for_next_key(&e.keystroke) {
                    return;
                }
                this.alt_needed();
                this.modifiers(modifiers_for_key(&e.keystroke, this.mods.held().shift), option_may_type(cx));
                this.key(&e.keystroke.key, true, cx)
            }))
            .on_key_up(cx.listener(|this, e: &KeyUpEvent, _, cx| this.key(&e.keystroke.key, false, cx)))
    }
}

/// A key that is the character it types (`@`, `/`, `ö`): GPUI names it that,
/// with Shift counted. Not a letter, which Shift comes on top of, or a named key.
fn is_character(sym: u32) -> bool {
    matches!(sym, 0x21..=0x60 | 0x7b..=0x7e | 0xa1..=0xff)
}

/// A key for the machine. With "char", it types that character whatever its own
/// keyboard needs for it (see `typed_char` in the agent).
fn key_event(sym: u32, down: bool) -> Value {
    if down && is_character(sym) {
        json!({ "t": "key", "keysym": sym, "down": true, "char": true })
    } else {
        json!({ "t": "key", "keysym": sym, "down": down })
    }
}

/// What a key has down with it. GPUI takes Shift off a character's key, though
/// it's still down here: the machine isn't told otherwise, so with the same
/// keyboard it sees just what happened here (Shift, then 2), and nothing that
/// looks like Shift tapped (it switches some input methods).
fn modifiers_for_key(stroke: &gpui::Keystroke, shift_told: bool) -> Modifiers {
    let character = keysym(&stroke.key).is_some_and(is_character);
    Modifiers { shift: if character { shift_told } else { stroke.modifiers.shift }, ..stroke.modifiers }
}

/// A character that's a dead key on some Mac layouts, and an ordinary key on
/// others: German `´` and Shift+`´`, French `^`. Only the input method can tell
/// (GPUI's key_char is the same either way), so it gets these, and types them
/// or what they make (`è`) through `DesktopInput`.
fn may_wait_for_next_key(stroke: &gpui::Keystroke) -> bool {
    let m = &stroke.modifiers;
    !m.control && !m.platform && !m.alt && !m.function && matches!(stroke.key.as_str(), "`" | "´" | "^" | "¨" | "~")
}

/// Where a point of the window is in a frame of `size` pixels drawn at `shown`.
/// Off the picture that's nowhere, or with `nearest` the place on it nearest
/// the point.
fn frame_point(shown: Bounds<Pixels>, size: (u32, u32), p: Point<Pixels>, nearest: bool) -> Option<(f64, f64)> {
    let (mut x, mut y) = (f32::from(p.x - shown.origin.x), f32::from(p.y - shown.origin.y));
    let (w, h) = (f32::from(shown.size.width), f32::from(shown.size.height));
    if w <= 0. || h <= 0. {
        return None;
    }
    if x < 0. || y < 0. || x >= w || y >= h {
        if !nearest {
            return None;
        }
        // Just inside the far edges, which are off the picture themselves.
        (x, y) = (x.clamp(0., (w - 1.).max(0.)), y.clamp(0., (h - 1.).max(0.)));
    }
    Some(((x / w * size.0 as f32) as f64, (y / h * size.1 as f32) as f64))
}

/// Whether the mouse event being handled is the left button's, as the Mac's own
/// event has it (GPUI calls a ⌃-click a right one: see `desktop_keys::button_there`).
/// False off a Mac, where GPUI's button is the mouse's.
#[allow(unexpected_cfgs)] // objc's msg_send! checks a cfg this crate doesn't declare
fn native_left() -> bool {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc::runtime::Object;
        use objc::{class, msg_send, sel, sel_impl};
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut Object = msg_send![app, currentEvent];
        if event.is_null() {
            return false;
        }
        // NSEventTypeLeftMouseDown, NSEventTypeLeftMouseUp.
        let kind: u64 = msg_send![event, type];
        matches!(kind, 1 | 2)
    }
    #[cfg(not(target_os = "macos"))]
    false
}

fn option_may_type(cx: &App) -> bool {
    cfg!(target_os = "macos") && keys::option_may_type(cx.keyboard_layout().id())
}

/// Opens a display's menu: (machine, display, where), from a right-click on it.
pub type DisplayMenu = Rc<dyn Fn(&str, &str, gpui::Point<Pixels>, &mut Window, &mut App)>;

/// Narrower than this, a desktop's toolbar shows its buttons as icons.
pub const NARROW_BAR: f32 = 600.;

/// Status, network and resolution for a desktop, then `extra` controls (close,
/// pop out, full screen): the bar above every desktop view.
pub fn toolbar(view: &Entity<DesktopView>, extra: Vec<AnyElement>, cx: &App) -> AnyElement {
    toolbar_with_menu(view, extra, None, cx)
}

/// The toolbar, with `menu` opening a monitor's menu on right-click.
pub fn toolbar_with_menu(view: &Entity<DesktopView>, extra: Vec<AnyElement>, menu: Option<DisplayMenu>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let (status, via, machine, shown, engine, shortcuts, keys_open, width, can_fit) = {
        let v = view.read(cx);
        (v.status(), v.via().to_string(), v.machine.clone(), v.display.clone(), v.engine.clone(), v.shortcuts(), v.keys_menu.is_some(), v.width(), v.can_fit())
    };
    let monitor_open = view.read(cx).monitor_menu.is_some();
    // Narrow (beside a terminal, a small window): Keys is just its icon, and
    // the status and the keyboard chip are cut to what's left, with "…".
    let narrow = width.is_some_and(|w| w < NARROW_BAR);
    let about = |text: &str, size: f32| text.chars().count() as f32 * size * 0.62 + 4.;
    // What the rest of the bar takes, about: its padding, the status's icon,
    // the monitors and their sizes, Keys and the controls after it (icons
    // when it's narrow, else most likely words).
    let mut taken = 28. + 24. + if narrow { 36. } else { 80. } + extra.len() as f32 * if narrow { 36. } else { 100. };
    // Its monitors, when it has more than one: pick the one to show (none
    // for an app's window).
    let app_window = shown.as_deref().is_some_and(|d| d.starts_with("window:"));
    let displays = match app_window {
        true => Vec::new(),
        false => engine.current().machines.iter().find(|m| m.id == machine).map(|m| m.displays.clone()).unwrap_or_default(),
    };
    // Shown unless another is picked: the main monitor.
    let default = displays.iter().find(|d| d.main && d.id != "all").or_else(|| displays.iter().find(|d| d.id != "all")).map(|d| d.id.clone());
    let showing = shown.or(default);
    if displays.len() > 1 {
        taken += 14. + displays.iter().map(|d| about(&d.name.chars().take(18).collect::<String>(), 11.5) + 18.).sum::<f32>();
    }
    let monitors = (displays.len() > 1).then(|| {
        div().flex().gap(px(2.)).p(px(2.)).rounded(crate::ui::kit::corner(7.)).bg(theme.element).children(displays.iter().map(|d| {
            let (on, id, view) = (showing.as_deref() == Some(d.id.as_str()), d.id.clone(), view.clone());
            let right_click = menu.clone().filter(|_| d.id != "all").map(|menu| {
                let (machine, display) = (machine.clone(), d.id.clone());
                move |e: &MouseDownEvent, window: &mut Window, cx: &mut App| menu(&machine, &display, e.position, window, cx)
            });
            let name = if d.name.chars().count() > 18 { format!("{}…", d.name.chars().take(17).collect::<String>()) } else { d.name.clone() };
            div()
                .id(SharedString::from(format!("disp-{}", d.id)))
                .px(px(8.))
                .h(px(22.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(crate::ui::kit::corner(5.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(if on { theme.text } else { theme.text_placeholder })
                .when(on, |d| d.bg(theme.element_selected))
                .when(!on, |d| d.hover(|st| st.bg(theme.ghost_hover)))
                .when(d.is_added(), |el| el.child(kit::dot(theme.accent, 5.)).tooltip(|window, cx| kit::Tooltip::view("Virtual monitor".into(), window, cx)))
                .child(name)
                .when_some(right_click, |el, f| el.on_mouse_down(MouseButton::Right, f))
                .on_click(move |_, window, cx| view.update(cx, |v, cx| v.set_display(Some(id.clone()), window, cx)))
        }))
    });
    // The monitor shown: its size (720p · 1080p · 1440p · 4K, the ones it
    // has) and scale (100% · 200%, and the ones it's at and is recommended),
    // set on the machine.
    let screen = showing.as_deref().filter(|id| *id != "all").and_then(|id| displays.iter().find(|d| d.id == id));
    let chip = |id: String, label: String, on: bool, tip: SharedString| {
        div()
            .id(SharedString::from(id))
            .px(px(8.))
            .h(px(22.))
            .flex()
            .items_center()
            .rounded(crate::ui::kit::corner(5.))
            .cursor_pointer()
            .text_size(px(11.5))
            .text_color(if on { theme.text } else { theme.text_placeholder })
            .when(on, |d| d.bg(theme.element_selected))
            .when(!on, |d| d.hover(|st| st.bg(theme.ghost_hover)))
            .tooltip(move |window, cx| kit::Tooltip::view(tip.clone(), window, cx))
            .child(label)
    };
    let group = |chips: Vec<gpui::Stateful<gpui::Div>>| div().flex_none().flex().gap(px(2.)).p(px(2.)).rounded(crate::ui::kit::corner(7.)).bg(theme.element).children(chips);
    // Fit: a Mac's screen made the size of this view, as if the Mac were
    // plugged into this screen. Not a virtual monitor someone added: that's
    // the size they gave it.
    let machine_name = engine.current().machines.iter().find(|m| m.id == machine).map(|m| m.name.clone()).unwrap_or_default();
    let fit_chip = screen.filter(|d| can_fit && (d.fit || !d.is_virtual)).map(|d| {
        taken += 14. + about("Fit", 11.5) + 18.;
        let to = if machine_name.is_empty() { "the Mac" } else { machine_name.as_str() };
        let tip = if d.fit {
            format!("This screen is the size of this view, and follows it. Click to give {to} its own size back.")
        } else {
            format!("Make this screen the size of this view, as if {to} were plugged into this screen. Its own screen shows the same.")
        };
        let view = view.clone();
        group(vec![chip("desktop-fit".into(), "Fit".into(), d.fit, tip.into()).on_click(move |_, window, cx| view.update(cx, |v, cx| v.toggle_fit(window, cx)))])
    });
    // The monitor's resolution and scale, in a menu under one button (a
    // fitted screen's size is its view's): its own size is where it's left
    // most of the time.
    let monitor_button = screen.filter(|d| !d.fit && has_monitor_menu(d)).map(|d| {
        taken += 36.;
        let view = view.clone();
        let (w, h) = d.size();
        let tip = match d.before {
            Some((ow, oh)) => format!("Resolution: {w}×{h} (its own: {ow}×{oh})"),
            None => format!("Resolution: {w}×{h}"),
        };
        Button::icon_only("desktop-monitor", "sliders-horizontal")
            .style(if monitor_open { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
            .tooltip(tip)
            .on_click(move |e: &gpui::ClickEvent, _, cx| view.update(cx, |v, cx| v.toggle_monitor_menu(e.position(), cx)))
    });
    // Where this computer's own shortcuts go: a click changes it, as the
    // release key does. By the machine's name (a shared desktop has none here).
    let there = shortcuts == Shortcuts::There;
    let name = machine_name;
    let switch = (shortcuts != Shortcuts::NotOffered).then(|| desktop_keys::switch_label(there, &name));
    // What's left is for the status and the chip: all of both when they fit
    // (the network too, when it also does). Else the chip keeps its words (it's
    // a button: cut, it read "Send ⌘Tab to F…") and the status gives way, down
    // to a few words; only then is the chip cut too.
    let chip_chrome = 26. + if there { 12. } else { 0. };
    let chip_need = switch.as_deref().map_or(0., |l| about(l, 11.5) + chip_chrome);
    let status_need = about(&status, 12.5);
    let via_need = if via.is_empty() { 0. } else { about(&via, 12.) + 27. };
    let (status_room, chip_room, show_via) = match width.map(|w| (w - taken).max(0.)) {
        None => (None, None, true),
        Some(r) if status_need + via_need + chip_need <= r => (None, None, true),
        Some(r) if status_need + chip_need <= r => (None, None, false),
        Some(r) => {
            let chip = chip_need.min((r - 90.).max(r * 0.45));
            (Some(r - chip), Some(chip), false)
        }
    };
    // Cut by characters, at about the width there is (None: all of it).
    let fit = |text: &str, room: Option<f32>, size: f32| match room {
        None => text.to_string(),
        Some(r) => super::root::ellipsize(text, (((r - 4.) / (size * 0.62)) as usize).max(4)),
    };
    let status = fit(&status, status_room, 12.5);
    let keyboard = switch.map(|label| {
        let (examples, release) = (desktop_keys::examples(), desktop_keys::release_key_label());
        let to = if name.is_empty() { "the machine" } else { name.as_str() };
        let tip = match shortcuts {
            Shortcuts::There => format!("{examples} go to {to}. Click, or press {release} by themselves, to get them back."),
            Shortcuts::NeedsPermission => format!("{examples} act on this computer. Click to send them to {to}: macOS asks to allow Muxin under Accessibility first."),
            _ => format!("{examples} act on this computer. Click, or press {release} by themselves, to send them to {to}."),
        };
        let label = fit(&label, chip_room.map(|r| r - chip_chrome), 11.5);
        let view = view.clone();
        div()
            .id("desktop-shortcuts")
            // It gives way, cut, if the guess above was short.
            .min_w(px(0.))
            .overflow_hidden()
            .whitespace_nowrap()
            .px(px(8.))
            .h(px(22.))
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(crate::ui::kit::corner(5.))
            .cursor_pointer()
            .text_size(px(11.5))
            .text_color(if there { theme.text } else { theme.text_muted })
            .when(there, |d| d.bg(theme.element_selected).child(kit::dot(theme.accent, 6.)))
            // An offer while they're this computer's: it reads as a button.
            .when(!there, |d| d.border_1().border_color(theme.border).hover(|st| st.bg(theme.ghost_hover)))
            .child(label)
            .tooltip(move |window, cx| kit::Tooltip::view(tip.clone().into(), window, cx))
            .on_click(move |_, window, cx| view.update(cx, |v, cx| v.switch_keyboard(true, window, cx)))
    });
    // Combinations to send by a click: a Mac's Spaces, the Windows key.
    let keys = (shortcuts != Shortcuts::NotOffered).then(|| {
        let view = view.clone();
        (if narrow { Button::icon_only("desktop-keys", "keyboard") } else { Button::new("desktop-keys", "Keys").icon("keyboard") })
            .style(if keys_open { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
            .tooltip("Send a key combination to the machine")
            .on_click(move |e: &gpui::ClickEvent, _, cx| view.update(cx, |v, cx| v.toggle_keys_menu(e.position(), cx)))
    });
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .h(px(36.))
        .px(px(14.))
        // Nothing draws past the pane's edge.
        .overflow_hidden()
        .border_b_1()
        .border_color(theme.border_variant)
        .bg(theme.surface)
        // Nothing moves under the mouse: the monitors and what's set on the
        // one shown hold the left edge, whatever comes and goes after them (a
        // monitor with sizes to pick has a button more); the keys and the
        // page's own controls hold the right one. What changes length (the
        // status, where the keyboard's shortcuts go) is between them, and
        // gives way first when the bar is narrow.
        .child(div().flex_none().child(kit::color_icon(&theme, "monitor", 14., theme.text_muted)))
        .children(monitors.map(|m| m.flex_none()))
        .children(fit_chip)
        .children(monitor_button)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().flex_none().whitespace_nowrap().text_size(px(12.5)).text_color(theme.text_muted).child(status))
                .when(show_via && !via.is_empty(), |d| {
                    d.child(div().flex_none().flex().items_center().gap(px(5.)).text_size(px(12.)).text_color(theme.text_placeholder).child(kit::color_icon(&theme, "network", 12., theme.text_placeholder)).child(via))
                }),
        )
        .children(keyboard)
        .children(keys)
        .children(extra)
        .into_any_element()
}

/// A desktop in a window of its own (to put on another screen, or full
/// screen), or an app's window from a machine, as a window here.
pub struct DesktopWindow {
    view: Entity<DesktopView>,
    /// An app's window: nothing around it but its own title bar and frame.
    app: bool,
    /// An app's window: this window took its size once it came, and the
    /// size it last matched (points).
    sized: bool,
    shown: Option<(f32, f32)>,
    /// Whether macOS's own buttons are hidden (the app's title bar is showing).
    buttons_hidden: bool,
    /// Until when this window's size changes are its own doing (sizing it to
    /// the app, or macOS fitting that on the screen), not someone resizing it:
    /// those don't resize the app there.
    settling: Option<std::time::Instant>,
    /// Its size last seen: a change of place alone (a move) isn't a resize.
    last_size: Option<gpui::Size<Pixels>>,
    /// Resizing the app's window there to this one's new size, a moment after
    /// the resizing here stops.
    fit: Option<Task<()>>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl Render for DesktopWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        super::zoom::apply(window);
        if self.app {
            return div().relative().size_full().bg(gpui::black()).child(self.view.clone()).children(super::frame::resize_edges(window)).into_any_element();
        }
        let full = window.is_fullscreen();
        let button = Button::new("desktop-fullscreen", if full { "Exit full screen" } else { "Full screen" })
            .style(ButtonStyle::Ghost)
            .icon(if full { "minimize" } else { "maximize" })
            .on_click(|_, window, _| window.toggle_fullscreen())
            .into_any_element();
        let mut extra = vec![button];
        extra.extend(super::frame::window_buttons(window, cx));
        // When the app draws the frame (Linux on Wayland), the toolbar is the
        // title bar: it moves the window and opens the window menu.
        let title_bar = super::frame::ours(window);
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().canvas)
            .when(super::frame::bordered(window), |d| d.border_1().border_color(cx.theme().border))
            // Room for the traffic lights on macOS: the window's title bar, as
            // far as the mouse goes (it moves the window, and a double click
            // zooms it, as on any window there).
            .when(cfg!(target_os = "macos") && !full, |d| {
                d.child(div().id("desktop-title").flex_none().h(gpui::px(28.)).on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, _| super::title_bar_press(e, window)))
            })
            .child(
                div()
                    .when(title_bar, |d| {
                        d.on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, _| super::title_bar_press(e, window))
                            .on_mouse_down(MouseButton::Right, |e: &MouseDownEvent, window, _| super::frame::title_bar_menu(e, window))
                    })
                    .child(toolbar(&self.view, extra, cx)),
            )
            .child(div().flex_1().min_h(px(0.)).child(self.view.clone()))
            .children(super::frame::resize_edges(window))
            .into_any_element()
    }
}

/// Opens a machine's desktop in its own window, on the screen `on` (the one
/// the window it's opened from is on; None: the main one): the window, when
/// it opened. `closed` is told when the user closes it (not when Muxin
/// quits with it open).
pub fn open_window(
    engine: Arc<Engine>,
    machine_id: String,
    display: Option<String>,
    name: String,
    on: Option<gpui::DisplayId>,
    closed: Option<Rc<dyn Fn(&mut App)>>,
    cx: &mut App,
) -> Option<gpui::WindowHandle<DesktopWindow>> {
    let bounds = Bounds::centered(on, gpui::size(gpui::px(1440.), gpui::px(900.)), cx);
    let title = format!("{name} · Desktop");
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions { title: Some(title.clone().into()), appears_transparent: cfg!(target_os = "macos"), traffic_light_position: None }),
        window_min_size: Some(gpui::size(gpui::px(480.), gpui::px(320.))),
        app_id: Some("muxin".into()),
        window_decorations: super::frame::requested(),
        // (Its bounds are counted from that screen's corner.)
        display_id: on,
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        // (Wayland gets no title from the options.)
        window.set_window_title(&title);
        super::theme::apply(window, cx);
        if let Some(closed) = closed {
            window.on_window_should_close(cx, move |_, cx| {
                closed(cx);
                true
            });
        }
        let view = cx.new(|cx| DesktopView::showing(engine, machine_id, display, window, cx));
        window.focus(&view.focus_handle(cx));
        cx.new(|_| DesktopWindow { view, app: false, sized: false, shown: None, buttons_hidden: false, settling: None, last_size: None, fit: None, _subscriptions: Vec::new() })
    });
    match opened {
        Ok(window) => Some(window),
        Err(e) => {
            tracing::warn!("couldn't open the desktop window: {e:#}");
            None
        }
    }
}

/// Hides macOS's close, minimize and zoom buttons (the app's own title bar
/// has its own), or shows them again (while it isn't showing: something to
/// close the window with).
#[allow(unexpected_cfgs)] // objc's msg_send! checks a cfg this crate doesn't declare
fn hide_window_buttons(window: &Window, hidden: bool) {
    #[cfg(target_os = "macos")]
    unsafe {
        use objc::runtime::{NO, Object, YES};
        use objc::{msg_send, sel, sel_impl};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
        let view = h.ns_view.as_ptr() as *mut Object;
        let ns_window: *mut Object = msg_send![view, window];
        if ns_window.is_null() {
            return;
        }
        // NSWindowCloseButton, NSWindowMiniaturizeButton, NSWindowZoomButton.
        for kind in 0u64..3 {
            let button: *mut Object = msg_send![ns_window, standardWindowButton: kind];
            if !button.is_null() {
                let _: () = msg_send![button, setHidden: if hidden { YES } else { NO }];
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, hidden);
}

/// `size` (points) made to fit this window's screen, keeping its shape: an
/// app's window bigger than the screen here shows smaller, rather than cut off
/// with bars beside it. (The screen less room for the menu bar and Dock.)
fn fit_on_screen(window: &Window, cx: &App, (w, h): (f32, f32)) -> (f32, f32) {
    let Some(screen) = window.display(cx).map(|d| d.bounds()) else { return (w.round(), h.round()) };
    let (room_w, room_h) = (f32::from(screen.size.width) * 0.95, f32::from(screen.size.height) - 90.);
    let k = (room_w / w.max(1.)).min(room_h / h.max(1.)).min(1.);
    ((w * k).round(), (h * k).round())
}

/// Opens an app's window from a machine as a window of its own here, as big
/// as it is there, with nothing around it but its own title bar: dragging
/// that moves this window, and resizing either one resizes the other.
pub fn open_app_window(engine: Arc<Engine>, machine_id: String, app: crate::fleet::desktop::AppWindowInfo, machine_name: String, cx: &mut App) {
    // Its size there (until its stream says how much Windows scales it up).
    let guess = gpui::size(gpui::px((app.width as f32).clamp(480., 1600.)), gpui::px((app.height as f32).clamp(320., 1000.)));
    let bounds = Bounds::centered(None, guess, cx);
    let title = format!("{} · {machine_name}", app.title);
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions { title: Some(title.clone().into()), appears_transparent: cfg!(target_os = "macos"), traffic_light_position: None }),
        window_min_size: Some(gpui::size(gpui::px(320.), gpui::px(240.))),
        app_id: Some("muxin".into()),
        window_decorations: super::frame::requested(),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        window.set_window_title(&title);
        super::theme::apply(window, cx);
        let view = cx.new(|cx| DesktopView::showing(engine, machine_id, Some(app.display()), window, cx));
        window.focus(&view.focus_handle(cx));
        cx.new(|cx| {
            // Once its stream says how big it is and what it's called now: that,
            // here. Later, when it changes size there by itself (maximized, or
            // kept from getting as small as asked): the same here.
            let started = cx.observe_in(&view, window, move |this: &mut DesktopWindow, view, window, cx| {
                let v = view.read(cx);
                // Closed there: closed here.
                if v.closed() {
                    window.remove_window();
                    return;
                }
                // macOS's own buttons only while the app isn't showing (connecting, failed).
                if this.buttons_hidden != v.live() {
                    this.buttons_hidden = v.live();
                    hide_window_buttons(window, this.buttons_hidden);
                }
                let (Some((w, h)), Some(app)) = (v.app_size(), v.app()) else { return };
                let near = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 4. && (a.1 - b.1).abs() < 4.;
                let follow = match (this.sized, this.shown) {
                    (false, _) => {
                        if !app.title.is_empty() {
                            window.set_window_title(&format!("{} · {machine_name}", app.title));
                        }
                        true
                    }
                    (true, Some(shown)) => !near(shown, (w, h)) && !v.asked().is_some_and(|a| near(a, (w, h))) && !window.is_fullscreen(),
                    (true, None) => false,
                };
                (this.sized, this.shown) = (true, Some((w, h)));
                if follow {
                    this.settling = Some(std::time::Instant::now() + Duration::from_millis(800));
                    let (w, h) = fit_on_screen(window, cx, (w, h));
                    window.resize(gpui::size(gpui::px(w), gpui::px(h)));
                }
            });
            // Resized here: the same there, once the resizing stops.
            let resized = cx.observe_window_bounds(window, |this: &mut DesktopWindow, window, cx| {
                let size = window.bounds().size;
                let moved = this.last_size.replace(size) == Some(size);
                if moved || !this.sized || window.is_fullscreen() || this.settling.is_some_and(|t| std::time::Instant::now() < t) {
                    return;
                }
                let view = this.view.clone();
                this.fit = Some(cx.spawn_in(window, async move |_, cx| {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let _ = view.update(cx, |v, _| v.fit_app());
                }));
            });
            DesktopWindow { view, app: true, sized: false, shown: None, buttons_hidden: false, settling: None, last_size: None, fit: None, _subscriptions: vec![started, resized] }
        })
    });
    if let Err(e) = opened {
        tracing::warn!("couldn't open the app's window: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GERMAN: &str = "com.apple.keylayout.German";
    const US: &str = "com.apple.keylayout.US";

    fn monitor(size: (u32, u32), modes: &[(u32, u32)], before: Option<(u32, u32)>) -> DisplayInfo {
        serde_json::from_value(json!({ "id": "2", "name": "BenQ RD280U", "width": size.0, "height": size.1, "modes": modes, "before": before })).unwrap()
    }

    fn labels(d: &DisplayInfo) -> Vec<String> {
        size_choices(d).into_iter().map(|(_, l)| l).collect()
    }

    /// A MacBook with a monitor above it, as its agent lists them.
    fn macbook_and_monitor() -> Vec<DisplayInfo> {
        serde_json::from_value(json!([
            { "id": "1", "name": "Built-in Retina Display", "x": 0, "y": 0, "width": 1728, "height": 1117, "main": true, "scale": 2.0 },
            { "id": "5", "name": "BenQ RD280UA", "x": -96, "y": -1707, "width": 2560, "height": 1707, "scale": 2.0 },
        ]))
        .unwrap()
    }

    #[test]
    fn a_monitors_menu_has_its_own_size_first() {
        let lines = |d: &DisplayInfo| size_rows(d).into_iter().map(|r| format!("{}{}{}", if r.on { "*" } else { "" }, r.label, if r.note.is_empty() { String::new() } else { format!(" ({})", r.note) })).collect::<Vec<_>>();
        // As it came: its own size is the one it's at, on top.
        let benq = monitor((2560, 1707), &[(3840, 2160), (2560, 1707), (1920, 1080), (1280, 720)], None);
        assert_eq!(lines(&benq), ["*2560×1707 (Original)", "720p (1280×720)", "1080p (1920×1080)", "4K (3840×2160)"]);
        // Set to 1080p from here: the way back stays the top line.
        let changed = monitor((1920, 1080), &[(3840, 2160), (2560, 1707), (1920, 1080), (1280, 720)], Some((2560, 1707)));
        assert_eq!(lines(&changed), ["2560×1707 (Original)", "720p (1280×720)", "*1080p (1920×1080)", "4K (3840×2160)"]);
        // Its own size has a short name.
        let studio = monitor((2560, 1440), &[(2560, 1440), (1920, 1080)], None);
        assert_eq!(lines(&studio), ["*1440p (Original)", "1080p (1920×1080)"]);
        // Nothing to pick: no menu (a laptop's screen, whose sizes have no short names).
        let built_in = monitor((1728, 1117), &[(3456, 2234), (1728, 1117)], None);
        assert!(!has_monitor_menu(&built_in));
        assert!(has_monitor_menu(&benq));
        // A scale to pick is a menu too.
        let scaled: DisplayInfo = serde_json::from_value(json!({ "id": "HDMI-A-0", "name": "HDMI", "width": 3840, "height": 2160, "scale": 2.0, "scales": [1.0, 2.0] })).unwrap();
        assert!(has_monitor_menu(&scaled));
    }

    #[test]
    fn a_monitors_scales_are_100_and_200_and_the_ones_its_at_and_recommended() {
        let scales = |d: &DisplayInfo| d.scale_choices().into_iter().map(|s| d.scale_label(s)).map(|(l, n)| if n.is_empty() { l } else { format!("{l} ({n})") }).collect::<Vec<_>>();
        // A 4K monitor on Windows, at the 150% it recommends: every step Windows
        // has would be eight lines; these four are the ones that matter.
        let windows: DisplayInfo = serde_json::from_value(json!({ "id": "1", "name": "DISPLAY1 (main)", "width": 3840, "height": 2160, "modes": [[3840, 2160], [2560, 1440], [1920, 1080]], "scale": 1.5, "recommended_scale": 1.5, "scales": [1.0, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5, 3.0] })).unwrap();
        assert_eq!(scales(&windows), ["100%", "150% (Recommended)", "200% (Twice as big, as sharp)"]);
        assert!(has_monitor_menu(&windows));
        // Set to 125% since: there too, so the menu shows where it is.
        let at_125 = DisplayInfo { scale: 1.25, ..windows.clone() };
        assert_eq!(scales(&at_125), ["100%", "125%", "150% (Recommended)", "200% (Twice as big, as sharp)"]);
        // A 1080p one, 125% at most: 100% and the one it's at.
        let small: DisplayInfo = serde_json::from_value(json!({ "id": "2", "name": "DISPLAY2", "width": 1920, "height": 1080, "scale": 1.25, "recommended_scale": 1.0, "scales": [1.0, 1.25] })).unwrap();
        assert_eq!(scales(&small), ["100% (Recommended)", "125%"]);
        // Linux and Macs as before: 100% and 200% when it has both.
        let linux: DisplayInfo = serde_json::from_value(json!({ "id": "HDMI-A-0", "name": "HDMI", "width": 3840, "height": 2160, "scale": 1.0, "scales": [1.0, 1.25, 1.5, 2.0] })).unwrap();
        assert_eq!(scales(&linux), ["100%", "200% (Twice as big, as sharp)"]);
        // One scale only, or none known: nothing to pick.
        let one: DisplayInfo = serde_json::from_value(json!({ "id": "1", "name": "One", "width": 1920, "height": 1080, "scale": 1.0, "scales": [1.0] })).unwrap();
        assert!(scales(&one).is_empty());
        let mac: DisplayInfo = serde_json::from_value(json!({ "id": "1", "name": "Built-in Retina Display", "width": 1728, "height": 1117, "scale": 2.0 })).unwrap();
        assert!(scales(&mac).is_empty());
    }

    #[test]
    fn a_fitted_screen_is_remembered_by_its_machine_and_name() {
        assert_eq!(fit_key("contractorhub", "BenQ RD280UA"), "contractorhub:BenQ RD280UA");
        // (Another machine's screen of the same name is another.)
        assert_ne!(fit_key("contractorhub", "Built-in Retina Display"), fit_key("adibs-macbook-pro", "Built-in Retina Display"));
        // Every screen of a machine: what its key starts with.
        assert!(fit_key("contractorhub", "BenQ RD280UA").starts_with(&fit_key("contractorhub", "")));
        assert!(!fit_key("contractorhub-2", "BenQ").starts_with(&fit_key("contractorhub", "")));
    }

    #[test]
    fn a_fitted_screen_is_the_size_of_its_view() {
        let area = |w: f32, h: f32| Bounds::new(gpui::point(px(0.), px(36.)), gpui::size(px(w), px(h)));
        // Full screen on a 5K display, under the toolbar: Retina, like it.
        assert_eq!(fit_size(area(2560., 1404.), 2.), Some(((2560, 1404), true)));
        // An odd size is the even one under it; a plain screen isn't Retina.
        assert_eq!(fit_size(area(1441., 811.4), 1.), Some(((1440, 810), false)));
        // Too small to be a desktop.
        assert_eq!(fit_size(area(520., 800.), 2.), None);
        assert_eq!(fit_size(area(900., 300.), 2.), None);
    }

    #[test]
    fn a_fitted_screen_follows_its_view_once_per_size() {
        // The size it is (a point or two off is nothing): left alone.
        assert!(!refit((2560, 1404), (2560, 1404), None));
        assert!(!refit((2560, 1404), (2558, 1404), Some((2560, 1404))));
        // The window left full screen: asked for the new size.
        assert!(refit((2560, 1404), (1440, 864), Some((2560, 1404))));
        // A size the Mac couldn't give (it gave what it could): not asked again.
        assert!(!refit((3840, 2160), (4200, 2300), Some((4200, 2300))));
    }

    #[test]
    fn a_stream_shows_the_monitor_asked_for_or_the_main_one() {
        let mac = macbook_and_monitor();
        assert_eq!(shown_monitor(&mac, "").map(|d| d.id.as_str()), Some("1"));
        assert_eq!(shown_monitor(&mac, "5").map(|d| d.id.as_str()), Some("5"));
        assert_eq!(shown_monitor(&mac, "7").map(|d| d.id.as_str()), None);
        // Linux: the main monitor by default (`start` asks for it by name),
        // the whole desktop when it's asked for or no monitor is the main one.
        let linux: Vec<DisplayInfo> = serde_json::from_value(json!([
            { "id": "all", "name": "All screens", "width": 5760, "height": 2160 },
            { "id": "HDMI-A-0", "name": "HDMI", "width": 3840, "height": 2160, "main": true },
            { "id": "DisplayPort-0", "name": "DisplayPort", "x": 3840, "width": 1920, "height": 1080 },
        ]))
        .unwrap();
        assert_eq!(shown_monitor(&linux, "").map(|d| d.id.as_str()), Some("HDMI-A-0"));
        assert_eq!(shown_monitor(&linux, "all").map(|d| d.id.as_str()), Some("all"));
        let no_main: Vec<DisplayInfo> = linux.iter().cloned().map(|d| DisplayInfo { main: false, ..d }).collect();
        assert_eq!(shown_monitor(&no_main, "").map(|d| d.id.as_str()), Some("all"));
        // One screen, listed by itself.
        let one: Vec<DisplayInfo> = serde_json::from_value(json!([{ "id": "eDP-1", "name": "Laptop", "width": 1920, "height": 1080 }])).unwrap();
        assert_eq!(shown_monitor(&one, "").map(|d| d.id.as_str()), Some("eDP-1"));
        assert_eq!(shown_monitor(&[], ""), None);
    }

    #[test]
    fn a_stream_starts_over_when_its_monitor_is_another_size_or_place() {
        let before = macbook_and_monitor();
        let (built_in, monitor) = (Place::of(&before[0], true), Place::of(&before[1], true));
        // Nothing changed, or only what the picture doesn't go by.
        assert!(!moved(&built_in, &before, "", true));
        assert!(!moved(&monitor, &before, "5", true));
        let renamed: Vec<DisplayInfo> = before.iter().cloned().map(|d| DisplayInfo { name: "Desk".into(), before: Some((1920, 1080)), ..d }).collect();
        assert!(!moved(&monitor, &renamed, "5", true));
        // The built-in screen set to "More Space" in System Settings there.
        let mut more_space = before.clone();
        (more_space[0].width, more_space[0].height) = (2056., 1329.);
        assert!(moved(&built_in, &more_space, "", true));
        assert!(moved(&built_in, &more_space, "1", true));
        // The monitor made less tall: it sits elsewhere above the built-in
        // screen, which is where it was.
        let mut shorter = before.clone();
        (shorter[1].height, shorter[1].y) = (1440., -1440.);
        assert!(moved(&monitor, &shorter, "5", true));
        assert!(!moved(&built_in, &shorter, "", true));
        // The monitor made the main one: everything is placed from it now,
        // and the default stream shows it.
        let mut swapped = before.clone();
        (swapped[0].main, swapped[0].y, swapped[1].main, swapped[1].x, swapped[1].y) = (false, 1707., true, 0., 0.);
        swapped[0].x = 96.;
        assert!(moved(&built_in, &swapped, "", true));
        assert!(moved(&built_in, &swapped, "1", true));
        // As big in points, not Retina anymore: another picture on a Mac.
        let mut plain = before.clone();
        plain[0].scale = 1.;
        assert!(moved(&built_in, &plain, "", true));
        // Elsewhere the scale isn't the picture's (it's in pixels already).
        let linux = Place::of(&before[0], false);
        assert!(!moved(&linux, &plain, "", false));
        // Unplugged: the stream goes back to the default monitor.
        assert!(moved(&monitor, &before[..1], "5", true));
        // Nothing known of its monitors (the machine didn't answer): left alone.
        assert!(!moved(&monitor, &[], "5", true));
    }

    #[test]
    fn the_size_it_had_stays_offered() {
        let modes = [(2560, 1707), (1920, 1080), (1280, 720)];
        // At its own size: that, and the named sizes it has.
        assert_eq!(labels(&monitor((2560, 1707), &modes, None)), ["720p", "1080p", "2560×1707"]);
        // Switched to 1080p by Muxin: the way back is still there.
        assert_eq!(labels(&monitor((1920, 1080), &modes, Some((2560, 1707)))), ["720p", "1080p", "2560×1707"]);
        // Even when the machine's list is short (an older agent) and the
        // size it came from has a name.
        assert_eq!(labels(&monitor((1280, 720), &[(1280, 720)], Some((1920, 1080)))), ["720p", "1080p"]);
        let back = size_choices(&monitor((1920, 1080), &[(1920, 1080), (1280, 720)], Some((2560, 1707))));
        assert_eq!(back.last().map(|c| c.0), Some((2560, 1707)));
    }

    /// As GPUI reports it on a Mac: Shift taken off, the key named what it types.
    fn stroke(key: &str, control: bool, platform: bool) -> gpui::Keystroke {
        gpui::Keystroke { modifiers: Modifiers { control, platform, ..Default::default() }, key: key.into(), key_char: None }
    }

    #[test]
    fn characters_are_told_apart_from_keys() {
        for key in ["@", "/", "2", "#", "+", "ö", "Ö", "§", "ß", "\\", "}"] {
            assert!(is_character(keysym(key).unwrap()), "{key}");
        }
        for key in ["a", "z", "space", "enter", "tab", "left", "f4", "shift", "backspace"] {
            assert!(!is_character(keysym(key).unwrap()), "{key}");
        }
    }

    #[test]
    fn a_characters_key_says_so_only_when_it_goes_down() {
        assert_eq!(key_event(0x40, true), json!({ "t": "key", "keysym": 0x40, "down": true, "char": true }));
        assert_eq!(key_event(0x40, false), json!({ "t": "key", "keysym": 0x40, "down": false }));
        assert_eq!(key_event('a' as u32, true), json!({ "t": "key", "keysym": 'a' as u32, "down": true }));
        assert_eq!(key_event(0xff0d, true), json!({ "t": "key", "keysym": 0xff0d, "down": true }));
    }

    #[test]
    fn shift_stays_as_the_machine_knows_it_for_a_character() {
        // Shift+2 on a US keyboard, Shift+7 on a German one: GPUI says `@` and `/`, no Shift.
        for key in ["@", "/"] {
            assert!(modifiers_for_key(&stroke(key, false, false), true).shift, "{key}");
            assert!(!modifiers_for_key(&stroke(key, false, false), false).shift, "{key}");
        }
        // With a shortcut too: ⌃⇧2, ⌘⇧3. The rest stays.
        let m = modifiers_for_key(&stroke("@", true, false), true);
        assert!(m.shift && m.control);
        let m = modifiers_for_key(&stroke("#", false, true), true);
        assert!(m.shift && m.platform);
    }

    #[test]
    fn shift_is_what_gpui_says_for_letters_and_named_keys() {
        let mut upper = stroke("a", false, false);
        upper.modifiers.shift = true;
        assert!(modifiers_for_key(&upper, false).shift);
        assert!(!modifiers_for_key(&stroke("a", false, false), true).shift);
        assert!(!modifiers_for_key(&stroke("tab", false, false), true).shift);
    }

    #[test]
    fn only_the_input_method_knows_a_dead_key() {
        for key in ["`", "´", "^", "¨", "~"] {
            assert!(may_wait_for_next_key(&stroke(key, false, false)), "{key}");
            // A shortcut is a key: ⌃` opens VS Code's terminal.
            assert!(!may_wait_for_next_key(&stroke(key, true, false)), "{key}");
            assert!(!may_wait_for_next_key(&stroke(key, false, true)), "{key}");
        }
        for key in ["@", "/", "a", "2", "enter"] {
            assert!(!may_wait_for_next_key(&stroke(key, false, false)), "{key}");
        }
    }

    fn option(key: &str, text: Option<&str>) -> gpui::Keystroke {
        let mut stroke = gpui::Keystroke::parse(&format!("alt-{key}")).unwrap();
        stroke.key_char = text.map(String::from);
        stroke
    }

    #[test]
    fn characters_on_option_go_as_text_and_the_rest_as_keys() {
        // As GPUI reports them on a Mac: key_char is what the layout types.
        for (key, text) in [("l", "@"), ("5", "["), ("6", "]"), ("8", "{"), ("9", "}"), ("7", "|"), ("/", "\\"), ("e", "€"), ("n", "~\u{a0}")] {
            assert!(keys::option_types_text(&option(key, Some(text)), GERMAN), "{key}");
        }
        // Alt's own shortcuts on a German keyboard: these have no character.
        for key in ["tab", "f4", "left", "backspace", "escape"] {
            assert!(!keys::option_types_text(&option(key, None), GERMAN), "{key}");
        }
        for (key, text) in [("enter", "\n"), ("space", " ")] {
            assert!(!keys::option_types_text(&option(key, Some(text)), GERMAN), "{key}");
        }
        // Fn+Option+letter stays Alt+letter there, which GPUI reports with no key_char.
        let mut with_fn = gpui::Keystroke::parse("fn-alt-f").unwrap();
        with_fn.key_char = None;
        assert!(!keys::option_types_text(&with_fn, GERMAN));
        // On a US keyboard Option+letter is Alt+letter, whatever macOS has on it.
        for (key, text) in [("f", "ƒ"), ("l", "¬"), ("d", "∂"), ("5", "∞")] {
            assert!(!keys::option_types_text(&option(key, Some(text)), US), "{key}");
        }
    }

    #[test]
    fn a_character_never_tells_the_machine_alt_is_down() {
        let mut option = OptionKey::default();
        assert_eq!(option.pressed(true, true), &[] as &[bool]);
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[] as &[bool]);
        assert_eq!(option, OptionKey::Up);
    }

    #[test]
    fn alt_waits_for_what_needs_it_on_a_layout_that_types() {
        // Alt+Tab, Alt+F4, Alt and the mouse.
        let mut option = OptionKey::default();
        assert_eq!(option.pressed(true, true), &[] as &[bool]);
        assert_eq!(option.needed(), &[true]);
        assert_eq!(option.needed(), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[false]);
        // Pressed and let go by itself: still Alt pressed and let go (a Windows app's menu).
        assert_eq!(option.pressed(true, true), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[true, false]);
    }

    #[test]
    fn characters_and_shortcuts_can_mix_while_option_stays_down() {
        let mut option = OptionKey::default();
        let _ = option.pressed(true, true);
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option.needed(), &[true]);
        // Alt comes up for the character, and goes down again for the next shortcut.
        assert_eq!(option.typing(), &[false]);
        assert_eq!(option.needed(), &[true]);
        assert_eq!(option.pressed(false, true), &[false]);
        // Up after a character: no Alt pressed and let go.
        let _ = option.pressed(true, true);
        let _ = option.typing();
        assert_eq!(option.pressed(false, true), &[] as &[bool]);
    }

    #[test]
    fn option_is_simply_alt_on_a_layout_that_does_not_type() {
        let mut option = OptionKey::default();
        assert_eq!(option.pressed(true, false), &[true]);
        assert_eq!(option.pressed(true, false), &[] as &[bool]);
        assert_eq!(option.needed(), &[] as &[bool]);
        assert_eq!(option.pressed(false, false), &[false]);
        assert_eq!(option, OptionKey::Up);
    }

    #[test]
    fn option_let_go_after_a_dead_key_is_not_alt() {
        // German Option+N: `key_down` marks it typed; the accent comes with the next key.
        let mut option = OptionKey::default();
        let _ = option.pressed(true, true);
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[] as &[bool]);
        // The letter it was waiting for, then the commit.
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option, OptionKey::Up);
    }

    #[test]
    fn typing_without_option_leaves_it_alone() {
        // The letter after a dead key, with Option up by then.
        let mut option = OptionKey::default();
        assert_eq!(option.typing(), &[] as &[bool]);
        assert_eq!(option, OptionKey::Up);
        assert_eq!(option.pressed(true, true), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[true, false]);
    }

    #[test]
    fn a_button_let_go_off_the_picture_is_let_go_at_its_nearest_edge() {
        // A 1024×512 frame drawn at half its size, 100 in and 50 down.
        let shown = Bounds { origin: gpui::point(px(100.), px(50.)), size: gpui::size(px(512.), px(256.)) };
        let at = |x: f32, y: f32, nearest: bool| frame_point(shown, (1024, 512), gpui::point(px(x), px(y)), nearest);
        // On the picture, the same place either way.
        assert_eq!(at(356., 178., false), Some((512., 256.)));
        assert_eq!(at(356., 178., true), Some((512., 256.)));
        // Off it, a move or a press is nowhere on the machine.
        assert_eq!(at(356., 10., false), None);
        assert_eq!(at(612., 178., false), None);
        // A release is at the edge the mouse left by (the toolbar above,
        // another pane to the right, off the window), not in the corner.
        assert_eq!(at(356., 10., true), Some((512., 0.)));
        assert_eq!(at(2000., 178., true), Some((1022., 256.)));
        assert_eq!(at(-30., 5000., true), Some((0., 510.)));
        // Nothing drawn yet.
        let nothing = Bounds { origin: gpui::point(px(0.), px(0.)), size: gpui::size(px(0.), px(0.)) };
        assert_eq!(frame_point(nothing, (0, 0), gpui::point(px(5.), px(5.)), true), None);
    }

    #[test]
    fn letting_go_leaves_nothing_held_and_presses_nothing() {
        let mut option = OptionKey::default();
        let _ = option.pressed(true, true);
        assert_eq!(option.let_go(), &[] as &[bool]);
        assert_eq!(option.pressed(false, true), &[] as &[bool]);
        let _ = option.pressed(true, true);
        let _ = option.needed();
        assert_eq!(option.let_go(), &[false]);
        let _ = option.pressed(true, false);
        assert_eq!(option.let_go(), &[false]);
    }
}

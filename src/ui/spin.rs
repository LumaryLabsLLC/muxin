//! Spinners, turned by one timer for the whole app (#101).
//!
//! A spinner used to be a GPUI animation. While one showed, it asked for
//! every display frame, and each frame drew the whole window again: the
//! sidebar, the page and their layout, about half a core.
//!
//! Now a spinner turns in steps: `STEPS` a turn, a turn in 900 ms as before.
//! One timer asks for a frame at each step, and only while a spinner shows.
//! While none of the windows that show one is in front, it asks once a second.
//!
//! The main window keeps `Root` as it was drawn until something in it changes
//! (`Shell` in mod.rs, through `Layer`). There a spinner doesn't draw itself:
//! it says where it is, and `Layer` draws all of them over `Root` at each
//! step. A step then draws the spinners, and `Root` is put back as it was.
//! While something lies over the page (a dialog, the palette, a notice), the
//! spinners draw themselves in their places under it, and a step draws `Root`
//! again.

use std::cell::{Cell, RefCell};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AsyncApp, Bounds, ContentMask, Element, ElementId, EntityId, GlobalElementId, Hsla, InspectorElementId, IntoElement,
    LayoutId, Pixels, SharedString, Transformation, TransformationMatrix, Window, percentage,
};

/// How long each step shows.
const STEP: Duration = Duration::from_millis(100);
/// Steps in a turn: a turn in 900 ms.
const STEPS: u128 = 9;
/// While no window with a spinner is in front: a step drawn every this many.
const SLOW: u128 = 10;
const ICON: &str = "loader-circle";

/// Time since the first spinner.
fn clock() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// Steps since the first spinner.
fn steps() -> u128 {
    clock().as_millis() / STEP.as_millis()
}

/// How far round a spinner is now, from 0 to 1, in whole steps: every
/// spinner shows the same step.
fn turn() -> f32 {
    (steps() % STEPS) as f32 / STEPS as f32
}

/// The views that drew a spinner since the last step, and whether their
/// window was in front.
#[derive(Default)]
struct Pacer {
    wanted: Vec<(EntityId, bool)>,
    running: bool,
}

impl gpui::Global for Pacer {}

/// Draws the view being painted again at the next step.
fn again(window: &Window, cx: &mut App) {
    let (view, front) = (window.current_view(), window.is_window_active());
    let pacer = cx.default_global::<Pacer>();
    match pacer.wanted.iter_mut().find(|(v, _)| *v == view) {
        Some(w) => w.1 |= front,
        None => pacer.wanted.push((view, front)),
    }
    if !std::mem::replace(&mut pacer.running, true) {
        cx.spawn(async |cx| run(cx).await).detach();
    }
}

/// The timer: at each step, draws again the views that asked. It stops at a
/// step where none did (no spinner shows any more, or none of their windows
/// was drawn: hidden).
async fn run(cx: &mut AsyncApp) {
    loop {
        let into = Duration::from_millis((clock().as_millis() % STEP.as_millis()) as u64);
        // (A little past the step, so a frame drawn at once shows the new one.)
        cx.background_executor().timer(STEP - into + Duration::from_millis(2)).await;
        let step = steps();
        let going = cx.update(|cx| {
            let pacer = cx.global_mut::<Pacer>();
            if pacer.wanted.is_empty() {
                pacer.running = false;
                return false;
            }
            let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut pacer.wanted).into_iter().partition(|(_, front)| *front || step.is_multiple_of(SLOW));
            pacer.wanted = later;
            for (view, _) in due {
                cx.notify(view);
            }
            true
        });
        if !going.unwrap_or(false) {
            break;
        }
    }
}

/// A spinner, as `kit::spinner` makes it.
pub struct Spinner {
    size: f32,
    color: Hsla,
}

impl Spinner {
    pub fn new(size: f32, color: Hsla) -> Self {
        Spinner { size, color }
    }
}

impl IntoElement for Spinner {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Spinner {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, AnyElement) {
        let mut icon = super::kit::icon(ICON, self.size, self.color).with_transformation(Transformation::rotate(percentage(turn()))).into_any_element();
        (icon.request_layout(window, cx), icon)
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, icon: &mut AnyElement, window: &mut Window, cx: &mut App) {
        icon.prepaint(window, cx);
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, icon: &mut AnyElement, _: &mut (), window: &mut Window, cx: &mut App) {
        // Under a `Layer` with nothing over the page: it draws this one.
        let taken = LAYER.with(|layer| layer.borrow().as_ref().is_some_and(|l| l.take(bounds, window.content_mask(), self.color)));
        if !taken {
            icon.paint(window, cx);
            again(window, cx);
        }
    }
}

/// Where the spinners are in what a `Layer` keeps, as it was last drawn.
#[derive(Clone, Default)]
pub struct Turning(Rc<Spinners>);

#[derive(Default)]
struct Spinners {
    /// Something lies over the page: spinners draw themselves.
    under: Cell<bool>,
    at: RefCell<Vec<Spot>>,
}

/// A spinner's place: its bounds, what it's cut to (a list scrolled under
/// its edge), and its color.
struct Spot {
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
    color: Hsla,
}

impl Spinners {
    /// Takes a spinner to draw over the page, unless something lies over it.
    fn take(&self, bounds: Bounds<Pixels>, mask: ContentMask<Pixels>, color: Hsla) -> bool {
        if self.under.get() {
            return false;
        }
        self.at.borrow_mut().push(Spot { bounds, mask, color });
        true
    }
}

thread_local! {
    /// The spinners of the `Layer` being drawn.
    static LAYER: RefCell<Option<Rc<Spinners>>> = const { RefCell::new(None) };
}

/// For the view under a `Layer` (`Root`), as it's drawn again: forget where its
/// spinners were, and say whether something lies over the page this time
/// (spinners then draw themselves, under it).
pub fn drawing_again(something_over: bool) {
    LAYER.with(|layer| {
        if let Some(l) = layer.borrow().as_ref() {
            l.at.borrow_mut().clear();
            l.under.set(something_over);
        }
    });
}

/// Draws `child` (a cached view: drawn again only when it changes), then the
/// spinners in it over it, a step at a time.
pub struct Layer {
    spinners: Rc<Spinners>,
    child: AnyElement,
}

impl Layer {
    pub fn new(turning: &Turning, child: impl IntoElement) -> Self {
        Layer { spinners: turning.0.clone(), child: child.into_any_element() }
    }

    /// Runs `f` with this layer's spinners as the ones being drawn.
    fn within<R>(spinners: &Rc<Spinners>, f: impl FnOnce() -> R) -> R {
        let was = LAYER.with(|layer| layer.replace(Some(spinners.clone())));
        let out = f();
        LAYER.with(|layer| *layer.borrow_mut() = was);
        out
    }
}

impl IntoElement for Layer {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Layer {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let child = &mut self.child;
        (Self::within(&self.spinners, || child.request_layout(window, cx)), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        let child = &mut self.child;
        Self::within(&self.spinners, || child.prepaint(window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let child = &mut self.child;
        Self::within(&self.spinners, || child.paint(window, cx));
        let at = self.spinners.at.borrow();
        if self.spinners.under.get() || at.is_empty() {
            return;
        }
        let (turn, scale, path) = (turn(), window.scale_factor(), SharedString::from(format!("icons/{ICON}.svg")));
        for spot in at.iter() {
            window.with_content_mask(Some(spot.mask.clone()), |window| {
                let _ = window.paint_svg(spot.bounds, path.clone(), rotation(spot.bounds, scale, turn), spot.color, cx);
            });
        }
        again(window, cx);
    }
}

/// `Transformation::rotate(percentage(turn))` about the middle of `bounds`,
/// as an svg element draws it (GPUI keeps that conversion to itself).
fn rotation(bounds: Bounds<Pixels>, scale: f32, turn: f32) -> TransformationMatrix {
    let (sin, cos) = (turn * TAU).sin_cos();
    let center = bounds.center();
    let (x, y) = (f32::from(center.x) * scale, f32::from(center.y) * scale);
    TransformationMatrix { rotation_scale: [[cos, -sin], [sin, cos]], translation: [x - (cos * x - sin * y), y - (sin * x + cos * y)] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_in_nine_steps_of_100_ms() {
        assert_eq!(STEP.as_millis() * STEPS, 900);
    }

    #[test]
    fn rotation_turns_about_the_middle() {
        let bounds = Bounds::new(gpui::point(gpui::px(10.), gpui::px(20.)), gpui::size(gpui::px(12.), gpui::px(12.)));
        let (x, y) = (16. * 2., 26. * 2.);
        for turn in [0., 1. / 9., 0.25, 0.5, 8. / 9.] {
            let m = rotation(bounds, 2., turn);
            let [[a, b], [c, d]] = m.rotation_scale;
            // The middle stays where it is.
            assert!((a * x + b * y + m.translation[0] - x).abs() < 1e-3, "{turn}");
            assert!((c * x + d * y + m.translation[1] - y).abs() < 1e-3, "{turn}");
        }
        // A quarter turn is clockwise on screen (y down): right of the middle goes below it.
        let m = rotation(bounds, 2., 0.25);
        let [[a, b], [c, d]] = m.rotation_scale;
        let (px_, py_) = (x + 10., y);
        assert!((a * px_ + b * py_ + m.translation[0] - x).abs() < 1e-3);
        assert!((c * px_ + d * py_ + m.translation[1] - (y + 10.)).abs() < 1e-3);
    }
}

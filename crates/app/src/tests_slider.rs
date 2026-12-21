//! GPUI tests for the sliders (`slider.rs`): a drag follows the pointer and ends even where
//! another element under the pointer keeps the moves and the release to itself.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, ParentElement as _,
    Pixels, Render, Styled as _, Window, div, point, px,
};

use super::*;
use crate::slider::{OnRelease, OnSlide, slider_with_release};

#[derive(Default)]
struct Harness {
    dragging: Rc<Cell<bool>>,
    fraction: Rc<Cell<f32>>,
    releases: Rc<Cell<usize>>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let dragging = Rc::clone(&self.dragging);
        let fraction = Rc::clone(&self.fraction);
        let on_slide: OnSlide = Rc::new({
            let fraction = Rc::clone(&self.fraction);
            move |value, _, _| fraction.set(value)
        });
        let on_release: OnRelease = Rc::new({
            let releases = Rc::clone(&self.releases);
            move |_, _| releases.set(releases.get() + 1)
        });
        div()
            .id("slider-harness")
            .relative()
            .size_full()
            .child(
                div()
                    .id("test-slider")
                    .debug_selector(|| "test-slider".to_owned())
                    .absolute()
                    .left(px(100.))
                    .top(px(80.))
                    .w(px(100.))
                    .child(slider_with_release(
                        fraction.get(),
                        dragging,
                        on_slide,
                        on_release,
                    )),
            )
            // Painted after the slider: its listeners run first while the event bubbles, and it
            // stops both the moves and the release, like an element acting on them.
            .child(
                div()
                    .id("keeper")
                    .absolute()
                    .left(px(240.))
                    .top(px(60.))
                    .size(px(100.))
                    .occlude()
                    .on_mouse_move(|_, _, cx| cx.stop_propagation())
                    .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            )
    }
}

fn harness(cx: &mut TestAppContext) -> (Entity<Harness>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(|_, _| Harness {
        fraction: Rc::new(Cell::new(0.5)),
        ..Harness::default()
    });
    cx.simulate_resize(gpui::size(px(400.), px(300.)));
    cx.run_until_parked();
    (view, cx)
}

/// A drag follows the pointer outside the slider, clamped at its ends, even while the pointer is
/// over an element that stops the moves; releasing there ends the drag and runs the release.
#[gpui::test]
fn a_drag_follows_the_pointer_over_an_element_that_stops_moves(cx: &mut TestAppContext) {
    let (view, cx) = harness(cx);
    let bounds = cx.debug_bounds("test-slider").expect("the slider is drawn");
    assert!(bounds.left() <= px(101.) && bounds.right() >= px(199.));

    let inside = point(bounds.center().x, bounds.center().y);
    let left_out: Pixels = px(50.);
    let over_keeper = point(px(290.), bounds.center().y);
    assert!(!bounds.contains(&over_keeper));

    cx.simulate_mouse_down(inside, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(view.read_with(cx, |h, _| h.dragging.get()));
    assert!((view.read_with(cx, |h, _| h.fraction.get()) - 0.5).abs() < 0.02);

    cx.simulate_mouse_move(over_keeper, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |h, _| h.fraction.get()), 1.0);
    assert!(view.read_with(cx, |h, _| h.dragging.get()));

    cx.simulate_mouse_move(
        point(left_out, bounds.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |h, _| h.fraction.get()), 0.0);
    assert!(view.read_with(cx, |h, _| h.dragging.get()));

    cx.simulate_mouse_move(over_keeper, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |h, _| h.fraction.get()), 1.0);

    cx.simulate_mouse_up(over_keeper, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(!view.read_with(cx, |h, _| h.dragging.get()));
    assert_eq!(view.read_with(cx, |h, _| h.releases.get()), 1);
    assert_eq!(view.read_with(cx, |h, _| h.fraction.get()), 1.0);
}

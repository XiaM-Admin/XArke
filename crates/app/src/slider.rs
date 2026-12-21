//! Horizontal slider: a thin track, filled in the accent color up to a round knob. Press anywhere on
//! it to jump there, drag to adjust; the value follows while dragging. Used by the background
//! opacity setting and the icon size in the view options flyout. The vertical [`volume_slider`]
//! is Quick Look's: a thin track growing upward from 0 at the bottom to 1 at the top.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, DispatchPhase, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Window, canvas, point, prelude::*, px, size,
};

use crate::theme;

const TRACK_H: f32 = 4.;
const KNOB: f32 = 18.;

/// The volume slider's track, its ring and the room the ring needs at either end.
const VOLUME_TRACK_W: f32 = 3.;
const VOLUME_RING: f32 = 10.;
const VOLUME_RING_DRAG: f32 = 12.;
const VOLUME_INSET: f32 = 6.;

/// Called with the new position, 0 (left) to 1 (right), on press and while dragging.
pub(crate) type OnSlide = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// Called once when the button is let go of and a drag ends.
pub(crate) type OnRelease = Rc<dyn Fn(&mut Window, &mut App)>;

/// Slider at `fraction` (0 to 1). `dragging` lives with the owner so a drag survives redraws.
/// Height is fixed; the caller sets the width.
pub(crate) fn slider(
    fraction: f32,
    dragging: Rc<Cell<bool>>,
    on_slide: OnSlide,
) -> impl IntoElement + Styled {
    slider_with_release(fraction, dragging, on_slide, Rc::new(|_, _| {}))
}

/// Same, with `on_release` run when a drag ends, after the `dragging` flag is down again.
pub(crate) fn slider_with_release(
    fraction: f32,
    dragging: Rc<Cell<bool>>,
    on_slide: OnSlide,
    on_release: OnRelease,
) -> impl IntoElement + Styled {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0., 1.)
    } else {
        0.
    };
    canvas(
        |bounds, _, _| bounds,
        move |_, bounds: Bounds<Pixels>, window, _| {
            let mid = bounds.origin.y + bounds.size.height / 2.;
            let left = bounds.origin.x + px(KNOB / 2.);
            let width = (bounds.size.width - px(KNOB)).max(px(1.));
            let track = Bounds::new(
                point(left, mid - px(TRACK_H / 2.)),
                size(width, px(TRACK_H)),
            );
            window
                .paint_quad(gpui::fill(track, theme::wash_strong()).corner_radii(px(TRACK_H / 2.)));
            let filled = Bounds::new(track.origin, size(width * fraction, px(TRACK_H)));
            window.paint_quad(gpui::fill(filled, theme::signal()).corner_radii(px(TRACK_H / 2.)));
            let x = left + width * fraction;
            let knob = Bounds::new(
                point(x - px(KNOB / 2.), mid - px(KNOB / 2.)),
                size(px(KNOB), px(KNOB)),
            );
            window.paint_quad(
                gpui::fill(knob, theme::overlay())
                    .corner_radii(px(KNOB / 2.))
                    .border_widths(px(1.))
                    .border_color(theme::line_strong()),
            );
            let dot = px(if dragging.get() { 8. } else { 10. });
            let center = Bounds::new(point(x - dot / 2., mid - dot / 2.), size(dot, dot));
            window.paint_quad(gpui::fill(center, theme::signal()).corner_radii(dot / 2.));

            let at = move |x: Pixels| ((x - left) / width).clamp(0., 1.);
            let (d, slide) = (Rc::clone(&dragging), Rc::clone(&on_slide));
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !bounds.contains(&e.position)
                {
                    return;
                }
                cx.stop_propagation();
                d.set(true);
                slide(at(e.position.x), window, cx);
                window.refresh();
            });
            // Moves and the release are heard on the window in the capture phase, wherever the
            // pointer goes and before another element can stop them: a drag that leaves the
            // slider (or the bar it sits in) keeps following the pointer until the button is up.
            // The rest of the event still bubbles, so hover and the controls' timers stay true.
            let (d, slide, release) = (Rc::clone(&dragging), on_slide, Rc::clone(&on_release));
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !d.get() {
                    return;
                }
                if e.pressed_button == Some(MouseButton::Left) {
                    slide(at(e.position.x), window, cx);
                } else if d.replace(false) {
                    // Let go where no release reached the window: end the drag and settle.
                    release(window, cx);
                }
                window.refresh();
            });
            let (d, release) = (dragging, on_release);
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && e.button == MouseButton::Left
                    && d.replace(false)
                {
                    release(window, cx);
                    window.refresh();
                }
            });
        },
    )
    .h(crate::theme::scaled_px(24.))
    .cursor_pointer()
}

/// Vertical volume slider: 0 at the bottom, 1 at the top, the accent fill running up from the
/// bottom to the knob. Press to jump, drag to slide, the ring grows while it is held; `live`
/// false draws it but ignores the pointer (the panel closing). Same contract as [`slider`]:
/// `dragging` lives with the owner so a drag survives redraws, and `on_release` runs at the end.
pub(crate) fn volume_slider(
    fraction: f32,
    live: bool,
    dragging: Rc<Cell<bool>>,
    on_slide: OnSlide,
    on_release: OnRelease,
) -> impl IntoElement + Styled {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0., 1.)
    } else {
        0.
    };
    canvas(
        |bounds, _, _| bounds,
        move |_, bounds: Bounds<Pixels>, window, _| {
            let middle = bounds.center().x;
            let top = bounds.origin.y + px(VOLUME_INSET);
            let bottom = bounds.origin.y + bounds.size.height - px(VOLUME_INSET);
            let travel = (bottom - top).max(px(1.));
            let track = Bounds::new(
                point(middle - px(VOLUME_TRACK_W / 2.), top),
                size(px(VOLUME_TRACK_W), travel),
            );
            window.paint_quad(
                gpui::fill(track, theme::wash_strong()).corner_radii(px(VOLUME_TRACK_W / 2.)),
            );
            let knob_y = bottom - travel * fraction;
            let filled = Bounds::new(
                point(track.origin.x, knob_y),
                size(px(VOLUME_TRACK_W), bottom - knob_y),
            );
            window.paint_quad(
                gpui::fill(filled, theme::signal()).corner_radii(px(VOLUME_TRACK_W / 2.)),
            );
            let held = dragging.get();
            let ring = px(if held { VOLUME_RING_DRAG } else { VOLUME_RING });
            let outer = Bounds::new(
                point(middle - ring / 2., knob_y - ring / 2.),
                size(ring, ring),
            );
            window.paint_quad(
                gpui::fill(outer, theme::overlay())
                    .corner_radii(ring / 2.)
                    .border_widths(px(1.))
                    .border_color(theme::line_strong()),
            );
            let dot = px(if held { 6. } else { 5. });
            let center = Bounds::new(point(middle - dot / 2., knob_y - dot / 2.), size(dot, dot));
            window.paint_quad(gpui::fill(center, theme::signal()).corner_radii(dot / 2.));

            if !live {
                return;
            }
            let at = move |y: Pixels| ((bottom - y) / travel).clamp(0., 1.);
            let (d, slide) = (Rc::clone(&dragging), Rc::clone(&on_slide));
            window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || e.button != MouseButton::Left
                    || !bounds.contains(&e.position)
                {
                    return;
                }
                cx.stop_propagation();
                d.set(true);
                slide(at(e.position.y), window, cx);
                window.refresh();
            });
            // As on the horizontal slider: the window hears the moves and the release in the
            // capture phase, wherever the pointer leaves the volume panel.
            let (d, slide, release) = (Rc::clone(&dragging), on_slide, Rc::clone(&on_release));
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !d.get() {
                    return;
                }
                if e.pressed_button == Some(MouseButton::Left) {
                    slide(at(e.position.y), window, cx);
                } else if d.replace(false) {
                    release(window, cx);
                }
                window.refresh();
            });
            let (d, release) = (dragging, on_release);
            window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && e.button == MouseButton::Left
                    && d.replace(false)
                {
                    release(window, cx);
                    window.refresh();
                }
            });
        },
    )
    .w_full()
    .h(crate::theme::scaled_px(88.))
    .cursor_pointer()
}

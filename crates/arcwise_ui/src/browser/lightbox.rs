//! The lightbox: a picture shown over the whole window. The wheel or a pinch zooms it around the
//! pointer, a click on the picture zooms in there or back out, and a drag or a touchpad's
//! two-finger swipe pans it while it is zoomed. A click beside the picture, or Esc, closes it.

use std::path::PathBuf;

use gpui::{
    Bounds, Context, DispatchPhase, ImageSource, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, PinchEvent, Pixels, Point, RenderImage, ScrollDelta,
    ScrollEvent, Size, Styled, WeakEntity, Window,
};

use super::browser_view::BrowserView;
use crate::images::Look;
use crate::{theme, ui};

/// The most the picture zooms, as a multiple of its fitted size.
const MAX_ZOOM: f32 = 6.;
/// The zoom a click on the fitted picture jumps to.
const CLICK_ZOOM: f32 = 2.5;
/// How fast the wheel zooms, per pixel it scrolls: a notch of Windows' default three lines zooms
/// about 1.25 times.
const WHEEL_RATE: f32 = 0.0037;
/// The pixels one line of a wheel's scroll counts as.
const WHEEL_LINE: Pixels = gpui::px(20.);
/// How far the pointer may move with the button held and still click rather than drag.
const DRAG_SLOP: f32 = 4.;
/// The margin around the fitted picture on each side, as a share of the lightbox's width.
const MARGIN: f32 = 0.05;

/// A picture shown over the whole window, and how far it is zoomed.
#[derive(Debug)]
pub(super) struct Lightbox {
    path: PathBuf,
    zoom: Zoom,
    /// The picture's size in pixels, from the last frame that drew it.
    picture: Option<Size<f32>>,
    /// The left button held down over the lightbox.
    press: Option<Press>,
}

impl Lightbox {
    /// The picture at `path`, fitted to the window.
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            zoom: Zoom::FIT,
            picture: None,
            press: None,
        }
    }

    /// Zooms the picture by `factor` around `pointer`.
    fn zoom_at(&mut self, pointer: Point<Pixels>, factor: f32, area: Bounds<Pixels>) {
        if let Some(picture) = self.picture {
            self.zoom = self.zoom.at(pointer, factor, area, picture);
        }
    }

    /// Moves the picture `by` with the pointer.
    fn pan(&mut self, by: Point<Pixels>, area: Bounds<Pixels>) {
        if let Some(picture) = self.picture {
            self.zoom = self.zoom.panned(by, area, picture);
        }
    }

    /// Follows a scroll at `pointer`: a wheel zooms around it, and a touchpad's two-finger swipe,
    /// which comes in exact pixels, moves the picture.
    fn scrolled(&mut self, pointer: Point<Pixels>, delta: ScrollDelta, area: Bounds<Pixels>) {
        let by = delta.pixel_delta(WHEEL_LINE);
        if delta.precise() {
            self.pan(by, area);
        } else {
            self.zoom_at(pointer, (f32::from(by.y) * WHEEL_RATE).exp(), area);
        }
    }

    /// Follows a press to `to`, panning once it is a drag, and says whether the picture moved. A
    /// move without the left button `pressed` is a release the window missed, as when another
    /// window took the pointer, and ends the press.
    fn moved(
        &mut self,
        to: Point<Pixels>,
        pressed: Option<MouseButton>,
        area: Bounds<Pixels>,
    ) -> bool {
        let Some(press) = &mut self.press else {
            return false;
        };
        if pressed != Some(MouseButton::Left) {
            self.press = None;
            return false;
        }
        let Some(by) = press.moved(to) else {
            return false;
        };
        let before = self.zoom;
        self.pan(by, area);
        self.zoom != before
    }

    /// Lets go of a press. A click on the picture zooms it in or out, and one beside it closes the
    /// lightbox; a drag does neither.
    fn released(&mut self, area: Bounds<Pixels>) -> Release {
        let Some(press) = self.press.take() else {
            return Release::Stay;
        };
        if press.dragged {
            return Release::Stay;
        }
        match self.picture {
            Some(picture) if self.zoom.rect(area, picture).contains(&press.at) => {
                self.zoom = self.zoom.clicked(press.at, area, picture);
                Release::Redraw
            }
            _ => Release::Close,
        }
    }
}

/// What letting go of a press on the lightbox does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    /// Nothing that shows.
    Stay,
    /// Zooms the picture.
    Redraw,
    /// Closes the lightbox.
    Close,
}

/// How far the picture is zoomed, and which part of it shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Zoom {
    /// The picture's size as a multiple of its fitted size, from 1 to [`MAX_ZOOM`].
    scale: f32,
    /// The point of the picture at the middle of the lightbox, as a share of its width and
    /// height.
    focus: Point<f32>,
}

impl Zoom {
    const FIT: Self = Self {
        scale: 1.,
        focus: Point { x: 0.5, y: 0.5 },
    };

    fn zoomed(self) -> bool {
        self.scale > 1.
    }

    /// Where the picture is drawn in `area`: centered along each side it does not fill, and
    /// never leaving a gap along a side it overfills.
    fn rect(self, area: Bounds<Pixels>, picture: Size<f32>) -> Bounds<Pixels> {
        let size = scaled(fitted(area, picture), self.scale);
        let focus = self.focus_within(area, size);
        let center = area.center();
        Bounds::new(
            Point::new(
                center.x - size.width * focus.x,
                center.y - size.height * focus.y,
            ),
            size,
        )
    }

    /// The focus moved as little as keeps the picture over the whole of `area` along each side
    /// it overfills, and centered along the others.
    fn focus_within(self, area: Bounds<Pixels>, size: Size<Pixels>) -> Point<f32> {
        let along = |focus: f32, room: Pixels, length: Pixels| {
            let half = room / length / 2.;
            if half.is_nan() || half >= 0.5 {
                0.5
            } else {
                focus.clamp(half, 1. - half)
            }
        };
        Point::new(
            along(self.focus.x, area.size.width, size.width),
            along(self.focus.y, area.size.height, size.height),
        )
    }

    /// Zoomed by `factor`, within 1 and [`MAX_ZOOM`], keeping the point of the picture under
    /// `pointer` where it is, as far as the picture's edges allow.
    fn at(
        self,
        pointer: Point<Pixels>,
        factor: f32,
        area: Bounds<Pixels>,
        picture: Size<f32>,
    ) -> Self {
        let scale = (self.scale * factor).clamp(1., MAX_ZOOM);
        let before = self.rect(area, picture);
        if scale.is_nan() || before.size.width <= Pixels::ZERO || before.size.height <= Pixels::ZERO
        {
            return self;
        }
        let under = Point::new(
            (pointer.x - before.origin.x) / before.size.width,
            (pointer.y - before.origin.y) / before.size.height,
        );
        let size = scaled(fitted(area, picture), scale);
        let origin = Point::new(
            pointer.x - size.width * under.x,
            pointer.y - size.height * under.y,
        );
        let center = area.center();
        let zoom = Self {
            scale,
            focus: Point::new(
                (center.x - origin.x) / size.width,
                (center.y - origin.y) / size.height,
            ),
        };
        Self {
            focus: zoom.focus_within(area, size),
            ..zoom
        }
    }

    /// Panned so the picture follows the pointer moving `by`.
    fn panned(self, by: Point<Pixels>, area: Bounds<Pixels>, picture: Size<f32>) -> Self {
        let size = scaled(fitted(area, picture), self.scale);
        if size.width <= Pixels::ZERO || size.height <= Pixels::ZERO {
            return self;
        }
        let focus = self.focus_within(area, size);
        let moved = Self {
            focus: Point::new(focus.x - by.x / size.width, focus.y - by.y / size.height),
            ..self
        };
        Self {
            focus: moved.focus_within(area, size),
            ..moved
        }
    }

    /// What a click at `pointer` does: zooms in there from fitted, and back out from zoomed.
    fn clicked(self, pointer: Point<Pixels>, area: Bounds<Pixels>, picture: Size<f32>) -> Self {
        if self.zoomed() {
            Self::FIT
        } else {
            self.at(pointer, CLICK_ZOOM, area, picture)
        }
    }
}

/// `size` made `by` times as big.
fn scaled(size: Size<Pixels>, by: f32) -> Size<Pixels> {
    Size::new(size.width * by, size.height * by)
}

/// The picture's size fitted inside `area`'s margins, keeping its shape.
fn fitted(area: Bounds<Pixels>, picture: Size<f32>) -> Size<Pixels> {
    let margin = area.size.width * MARGIN * 2.;
    let room = Size::new(
        f32::from(area.size.width - margin).max(0.),
        f32::from(area.size.height - margin).max(0.),
    );
    let scale = (room.width / picture.width).min(room.height / picture.height);
    if !scale.is_finite() {
        return Size::default();
    }
    Size::new(
        gpui::px(picture.width * scale),
        gpui::px(picture.height * scale),
    )
}

/// The left button held down over the lightbox, which lets go as a click unless the pointer
/// moved past [`DRAG_SLOP`] first, which makes it a drag.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Press {
    at: Point<Pixels>,
    /// Where the pointer was when the picture last panned.
    last: Point<Pixels>,
    dragged: bool,
}

impl Press {
    fn new(at: Point<Pixels>) -> Self {
        Self {
            at,
            last: at,
            dragged: false,
        }
    }

    /// Follows the pointer to `to`, and says how far to pan since the last move, once the
    /// press is a drag.
    fn moved(&mut self, to: Point<Pixels>) -> Option<Point<Pixels>> {
        if !self.dragged {
            let (x, y) = (f32::from(to.x - self.at.x), f32::from(to.y - self.at.y));
            if x.hypot(y) <= DRAG_SLOP {
                return None;
            }
            self.dragged = true;
        }
        let by = to - self.last;
        self.last = to;
        Some(by)
    }
}

/// The part of the window the lightbox covers: all of it below the header.
fn covered(window: &Window) -> Bounds<Pixels> {
    let size = window.viewport_size();
    Bounds::new(
        Point::new(Pixels::ZERO, ui::BAR_HEIGHT),
        Size::new(size.width, size.height - ui::BAR_HEIGHT),
    )
}

/// A picture's size in pixels.
#[expect(
    clippy::cast_precision_loss,
    reason = "a picture's sides are far below 2^24 pixels, which an f32 holds exactly"
)]
fn picture_size(image: &RenderImage) -> Size<f32> {
    let size = image.size(0);
    Size::new(size.width.0 as f32, size.height.0 as f32)
}

impl BrowserView {
    /// The picture in the lightbox, placed as it is zoomed, over a dark backdrop. An aim picture
    /// shows at the viewer's size until the full size is ready. It sits below the header, which
    /// stays usable as the window's title bar.
    pub(super) fn lightbox(
        &mut self,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<impl IntoElement + use<>> {
        use gpui::{InteractiveElement as _, ParentElement as _, StyledImage as _};

        let path = self.lightbox.as_ref()?.path.clone();
        let image = self.image(&path, cx).ready().or_else(|| {
            let look = Look::Fit(self.rows);
            self.images.update(cx, |images, _| images.peek(&path, look))
        });
        let lightbox = self.lightbox.as_mut()?;
        lightbox.picture = image.as_deref().map(picture_size);
        let area = covered(window);
        let shown = lightbox
            .picture
            .zip(image)
            .map(|(picture, image)| (lightbox.zoom.rect(area, picture), image));
        Some(
            gpui::div()
                .id("lightbox")
                .absolute()
                .inset_0()
                .top(ui::BAR_HEIGHT)
                .overflow_hidden()
                .bg(theme::alpha(gpui::black(), 0.87))
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, _| {
                        if let Some(lightbox) = &mut this.lightbox {
                            lightbox.press = Some(Press::new(event.position));
                        }
                    }),
                )
                .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                    if let Some(lightbox) = &mut this.lightbox {
                        lightbox.scrolled(event.position, event.delta, covered(window));
                        cx.notify();
                    }
                }))
                .on_pinch(cx.listener(|this, event: &PinchEvent, window, cx| {
                    if let Some(lightbox) = &mut this.lightbox {
                        lightbox.zoom_at(event.position, 1. + event.delta, covered(window));
                        cx.notify();
                    }
                }))
                .child(follow_press(cx.entity().downgrade()))
                .children(shown.map(|(rect, image)| {
                    gpui::div()
                        .absolute()
                        .left(rect.origin.x - area.origin.x)
                        .top(rect.origin.y - area.origin.y)
                        .w(rect.size.width)
                        .h(rect.size.height)
                        .cursor_pointer()
                        .child(
                            gpui::img(ImageSource::Render(image))
                                .size_full()
                                .object_fit(ObjectFit::Fill),
                        )
                })),
        )
    }
}

/// Follows a press on the lightbox wherever the pointer goes, over the header or out of the
/// window, which Windows still reports while the button is held, until the button is let go.
fn follow_press(browser: WeakEntity<BrowserView>) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |_, (), window, _| {
            let moved = browser.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && let Some(browser) = moved.upgrade()
                {
                    browser.update(cx, |this, cx| {
                        if let Some(lightbox) = &mut this.lightbox
                            && lightbox.moved(event.position, event.pressed_button, covered(window))
                        {
                            cx.notify();
                        }
                    });
                }
            });
            let released = browser.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == MouseButton::Left
                    && let Some(browser) = released.upgrade()
                {
                    browser.update(cx, |this, cx| {
                        let Some(lightbox) = &mut this.lightbox else {
                            return;
                        };
                        match lightbox.released(covered(window)) {
                            Release::Stay => return,
                            Release::Redraw => {}
                            Release::Close => this.lightbox = None,
                        }
                        cx.notify();
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, MouseButton, Pixels, Point, ScrollDelta, Size};

    use std::path::PathBuf;

    use super::{CLICK_ZOOM, Lightbox, MAX_ZOOM, Press, Release, Zoom};

    /// A 1600 by 900 lightbox below a 60 pixel header, whose margins leave 1440 by 740.
    fn area() -> Bounds<Pixels> {
        Bounds::new(
            Point::new(gpui::px(0.), gpui::px(60.)),
            Size::new(gpui::px(1600.), gpui::px(900.)),
        )
    }

    /// A 1920 by 1080 screenshot, which fits the area's 740 rows.
    fn picture() -> Size<f32> {
        Size::new(1920., 1080.)
    }

    fn close(a: Pixels, b: Pixels) -> bool {
        (f32::from(a) - f32::from(b)).abs() < 0.01
    }

    fn close_points(a: Point<Pixels>, b: Point<Pixels>) -> bool {
        close(a.x, b.x) && close(a.y, b.y)
    }

    /// The point of the drawn picture at `share` of its width and height.
    fn on(rect: Bounds<Pixels>, share: Point<f32>) -> Point<Pixels> {
        Point::new(
            rect.origin.x + rect.size.width * share.x,
            rect.origin.y + rect.size.height * share.y,
        )
    }

    #[test]
    fn a_fitted_picture_is_centered_inside_the_margins() {
        let rect = Zoom::FIT.rect(area(), picture());
        let height = 900. - 160.;
        let width = height * 16. / 9.;
        assert!(close(rect.size.height, gpui::px(height)), "{rect:?}");
        assert!(close(rect.size.width, gpui::px(width)), "{rect:?}");
        assert!(close_points(rect.center(), area().center()), "{rect:?}");
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer_still() {
        let fit = Zoom::FIT.rect(area(), picture());
        let share = Point::new(0.4, 0.45);
        let pointer = on(fit, share);
        let zoom = Zoom::FIT.at(pointer, 2., area(), picture());
        assert!(close(
            zoom.rect(area(), picture()).size.width,
            fit.size.width * 2.
        ));
        assert!(close_points(
            on(zoom.rect(area(), picture()), share),
            pointer
        ));
    }

    #[test]
    fn zoom_stays_between_fitted_and_the_most() {
        let center = area().center();
        let out = Zoom::FIT.at(center, 0.5, area(), picture());
        assert_eq!(out, Zoom::FIT);
        let deep = Zoom::FIT.at(center, 100., area(), picture());
        assert!((deep.scale - MAX_ZOOM).abs() < f32::EPSILON, "{deep:?}");
        let back = deep.at(center, 1. / 100., area(), picture());
        assert_eq!(back, Zoom::FIT);
    }

    #[test]
    fn zooming_near_a_corner_leaves_no_gap() {
        let fit = Zoom::FIT.rect(area(), picture());
        let zoom = Zoom::FIT.at(fit.origin, 3., area(), picture());
        let rect = zoom.rect(area(), picture());
        assert!(close(rect.origin.x, area().origin.x), "{rect:?}");
        assert!(close(rect.origin.y, area().origin.y), "{rect:?}");
    }

    #[test]
    fn zooming_out_centers_a_side_the_picture_no_longer_fills() {
        let fit = Zoom::FIT.rect(area(), picture());
        let zoom = Zoom::FIT.at(fit.origin, 3., area(), picture()).at(
            fit.origin,
            1. / 1.1,
            area(),
            picture(),
        );
        let rect = zoom.rect(area(), picture());
        assert!(rect.size.height > area().size.height, "{rect:?}");
        let zoom = zoom.at(fit.origin, 0.4, area(), picture());
        let rect = zoom.rect(area(), picture());
        assert!(rect.size.height < area().size.height, "{rect:?}");
        assert!(close(rect.center().y, area().center().y), "{rect:?}");
    }

    #[test]
    fn panning_follows_the_pointer_until_an_edge_meets_the_area() {
        let zoom = Zoom::FIT.at(area().center(), 4., area(), picture());
        let before = zoom.rect(area(), picture());
        let by = Point::new(gpui::px(30.), gpui::px(-20.));
        let after = zoom.panned(by, area(), picture()).rect(area(), picture());
        assert!(close_points(after.origin, before.origin + by), "{after:?}");
        let far = zoom
            .panned(
                Point::new(gpui::px(10_000.), gpui::px(10_000.)),
                area(),
                picture(),
            )
            .rect(area(), picture());
        assert!(close_points(far.origin, area().origin), "{far:?}");
    }

    #[test]
    fn a_fitted_picture_does_not_pan() {
        let panned = Zoom::FIT.panned(Point::new(gpui::px(200.), gpui::px(50.)), area(), picture());
        assert_eq!(panned, Zoom::FIT);
    }

    #[test]
    fn a_click_zooms_in_where_it_lands_and_another_zooms_back_out() {
        let fit = Zoom::FIT.rect(area(), picture());
        let pointer = on(fit, Point::new(0.5, 0.5));
        let zoomed = Zoom::FIT.clicked(pointer, area(), picture());
        assert!(
            (zoomed.scale - CLICK_ZOOM).abs() < f32::EPSILON,
            "{zoomed:?}"
        );
        assert!(close_points(
            on(zoomed.rect(area(), picture()), Point::new(0.5, 0.5)),
            pointer
        ));
        assert_eq!(zoomed.clicked(pointer, area(), picture()), Zoom::FIT);
    }

    #[test]
    fn a_picture_with_no_size_neither_zooms_nor_pans() {
        let empty = Size::new(0., 0.);
        assert_eq!(super::fitted(area(), empty), Size::default());
        let center = area().center();
        assert_eq!(Zoom::FIT.at(center, 2., area(), empty), Zoom::FIT);
        assert_eq!(
            Zoom::FIT.panned(Point::new(gpui::px(5.), gpui::px(5.)), area(), empty),
            Zoom::FIT
        );
    }

    #[test]
    fn a_window_too_small_for_its_margins_fits_nothing() {
        let tiny = Bounds::new(Point::default(), Size::new(gpui::px(10.), gpui::px(0.5)));
        assert_eq!(super::fitted(tiny, picture()), Size::default());
    }

    #[test]
    fn a_press_that_barely_moves_is_a_click() {
        let mut press = Press::new(Point::new(gpui::px(100.), gpui::px(100.)));
        assert_eq!(
            press.moved(Point::new(gpui::px(102.), gpui::px(103.))),
            None
        );
        assert!(!press.dragged);
    }

    #[test]
    fn a_drag_pans_by_every_move_from_the_press() {
        let mut press = Press::new(Point::new(gpui::px(100.), gpui::px(100.)));
        assert_eq!(
            press.moved(Point::new(gpui::px(102.), gpui::px(101.))),
            None
        );
        assert_eq!(
            press.moved(Point::new(gpui::px(110.), gpui::px(100.))),
            Some(Point::new(gpui::px(10.), gpui::px(0.)))
        );
        assert!(press.dragged);
        assert_eq!(
            press.moved(Point::new(gpui::px(111.), gpui::px(99.))),
            Some(Point::new(gpui::px(1.), gpui::px(-1.)))
        );
    }

    /// A lightbox over [`area`] showing [`picture`].
    fn lightbox() -> Lightbox {
        Lightbox {
            picture: Some(picture()),
            ..Lightbox::new(PathBuf::new())
        }
    }

    fn press_and_release(lightbox: &mut Lightbox, at: Point<Pixels>) -> Release {
        lightbox.press = Some(Press::new(at));
        lightbox.released(area())
    }

    #[test]
    fn panning_after_the_window_widens_moves_the_picture_at_once() {
        let fit = Zoom::FIT.rect(area(), picture());
        let zoom = Zoom::FIT.at(fit.origin, 2., area(), picture());
        let wider = Bounds::new(area().origin, Size::new(gpui::px(1800.), gpui::px(900.)));
        let before = zoom.rect(wider, picture());
        let by = Point::new(gpui::px(-10.), gpui::px(0.));
        let after = zoom.panned(by, wider, picture()).rect(wider, picture());
        assert!(
            close(after.origin.x, before.origin.x + by.x),
            "{before:?} {after:?}"
        );
    }

    #[test]
    fn a_click_on_the_picture_zooms_and_a_click_beside_it_closes() {
        let mut lightbox = lightbox();
        let center = area().center();
        assert_eq!(press_and_release(&mut lightbox, center), Release::Redraw);
        assert!(lightbox.zoom.zoomed());
        assert_eq!(press_and_release(&mut lightbox, center), Release::Redraw);
        assert_eq!(lightbox.zoom, Zoom::FIT);
        let beside = Point::new(gpui::px(10.), center.y);
        assert_eq!(press_and_release(&mut lightbox, beside), Release::Close);
    }

    #[test]
    fn a_click_before_the_picture_loads_closes() {
        let mut lightbox = Lightbox::new(PathBuf::new());
        assert_eq!(
            press_and_release(&mut lightbox, area().center()),
            Release::Close
        );
    }

    #[test]
    fn a_drag_neither_closes_nor_zooms() {
        let mut lightbox = lightbox();
        let start = Point::new(gpui::px(10.), area().center().y);
        lightbox.press = Some(Press::new(start));
        assert!(!lightbox.moved(
            start + Point::new(gpui::px(50.), gpui::px(0.)),
            Some(MouseButton::Left),
            area()
        ));
        assert_eq!(lightbox.released(area()), Release::Stay);
        assert_eq!(lightbox.zoom, Zoom::FIT);
    }

    #[test]
    fn a_drag_pans_the_zoomed_picture() {
        let mut lightbox = lightbox();
        lightbox.zoom_at(area().center(), 3., area());
        let before = lightbox.zoom;
        let start = area().center();
        lightbox.press = Some(Press::new(start));
        assert!(lightbox.moved(
            start + Point::new(gpui::px(40.), gpui::px(20.)),
            Some(MouseButton::Left),
            area()
        ));
        assert_ne!(lightbox.zoom, before);
        assert_eq!(lightbox.released(area()), Release::Stay);
    }

    #[test]
    fn a_move_without_the_button_ends_a_missed_release() {
        let mut lightbox = lightbox();
        let start = area().center();
        lightbox.press = Some(Press::new(start));
        assert!(!lightbox.moved(start, None, area()));
        assert_eq!(lightbox.press, None);
        assert_eq!(lightbox.released(area()), Release::Stay);
    }

    #[test]
    fn a_wheel_zooms_and_a_touchpad_swipe_pans() {
        let mut lightbox = lightbox();
        let center = area().center();
        lightbox.scrolled(center, ScrollDelta::Lines(Point::new(0., 15.)), area());
        assert!(lightbox.zoom.scale > 2., "{:?}", lightbox.zoom);
        let zoomed = lightbox.zoom;
        let swipe = Point::new(gpui::px(30.), gpui::px(-15.));
        lightbox.scrolled(center, ScrollDelta::Pixels(swipe), area());
        assert!((lightbox.zoom.scale - zoomed.scale).abs() < f32::EPSILON);
        let moved = lightbox.zoom.rect(area(), picture()).origin;
        let was = zoomed.rect(area(), picture()).origin;
        assert!(close_points(moved, was + swipe), "{was:?} {moved:?}");
    }
}

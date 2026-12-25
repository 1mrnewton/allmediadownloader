//! Puts an element beside another one, on top of the window and inside it.

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, Pixels, Point, Position, Size, Style, Window, point,
    px, relative, size,
};

use crate::theme::{BORDER, SP_4};

/// The distance a popup keeps from what it belongs to, and from the edges of
/// a window it can't stand in otherwise.
const GAP: f32 = SP_4;

/// The most room a popup has from top to bottom.
pub(super) fn tallest(window: &Window) -> Pixels {
    window.viewport_size().height - px(GAP + GAP)
}

/// Where a popup stands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Place {
    /// Under the element it belongs to, left edges aligned; over it when
    /// there is no room below.
    Below,
    /// To the right of a menu item, its first item level with that one; to
    /// the left when there is no room.
    Beside,
    /// With a corner at a point of the window.
    At(Point<Pixels>),
}

/// A child that is drawn beside its parent. The parent is `relative()`; the
/// popup measures it, then its own content, and picks the side.
pub(super) struct Popup {
    content: AnyElement,
    /// Covers the window under the content.
    behind: Option<AnyElement>,
    place: Place,
}

impl Popup {
    /// A popup that is drawn over everything else in the window. `behind`
    /// covers the window under it and takes the presses outside of it.
    pub(super) fn over_all(
        content: impl IntoElement,
        behind: impl IntoElement,
        place: Place,
    ) -> Self {
        Self {
            content: content.into_any_element(),
            behind: Some(behind.into_any_element()),
            place,
        }
    }

    /// A popup inside another one, which is over everything already.
    pub(super) fn nested(content: impl IntoElement, place: Place) -> Self {
        Self {
            content: content.into_any_element(),
            behind: None,
            place,
        }
    }
}

impl IntoElement for Popup {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Popup {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    /// Fills the parent without taking room in it, so that its own bounds
    /// are the parent's.
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style {
            position: Position::Absolute,
            size: size(relative(1.).into(), relative(1.).into()),
            ..Style::default()
        };
        style.inset.top = px(0.).into();
        style.inset.left = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let viewport = window.viewport_size();
        let room = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let content = self.content.layout_as_root(room, window, cx);
        let origin = origin(self.place, bounds, content, viewport);
        let Some(mut behind) = self.behind.take() else {
            self.content.prepaint_at(origin, window, cx);
            return;
        };
        behind.layout_as_root(viewport.map(AvailableSpace::Definite), window, cx);
        window.defer_draw(behind, Point::default(), 0);
        let content = std::mem::replace(&mut self.content, gpui::Empty.into_any_element());
        window.defer_draw(content, origin, 0);
        // What is left here is empty, and is laid out only to be painted.
        self.content.layout_as_root(room, window, cx);
        self.content.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.content.paint(window, cx);
    }
}

/// The top left corner of a popup of size `content`: on its first side, on
/// the other one when it does not fit there, and pushed inside the window
/// when it fits on neither.
fn origin(
    place: Place,
    anchor: Bounds<Pixels>,
    content: Size<Pixels>,
    window: Size<Pixels>,
) -> Point<Pixels> {
    let gap = px(GAP);
    // (first choice, second choice) along each axis.
    let (across, down) = match place {
        Place::Below => (
            (anchor.left(), anchor.right() - content.width),
            (anchor.bottom() + gap, anchor.top() - gap - content.height),
        ),
        Place::Beside => {
            // The padding and the border above a menu's first item.
            let above = px(SP_4 + BORDER);
            (
                (anchor.right() + gap, anchor.left() - gap - content.width),
                (
                    anchor.top() - above,
                    anchor.bottom() + above - content.height,
                ),
            )
        }
        Place::At(at) => ((at.x, at.x - content.width), (at.y, at.y - content.height)),
    };
    point(
        inside(across, content.width, window.width),
        inside(down, content.height, window.height),
    )
}

fn inside((first, second): (Pixels, Pixels), length: Pixels, limit: Pixels) -> Pixels {
    let fits = |at: Pixels| at >= px(0.) && at + length <= limit;
    if fits(first) {
        first
    } else if fits(second) {
        second
    } else {
        let gap = px(GAP);
        first.min(limit - gap - length).max(gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Size<Pixels> = Size {
        width: px(800.),
        height: px(600.),
    };
    const MENU: Size<Pixels> = Size {
        width: px(200.),
        height: px(150.),
    };

    fn button(x: f32, y: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(80.), px(28.)))
    }

    #[test]
    fn a_menu_opens_below_its_button() {
        let at = origin(Place::Below, button(100., 50.), MENU, WINDOW);
        assert_eq!(at, point(px(100.), px(50. + 28. + SP_4)));
    }

    #[test]
    fn a_menu_flips_at_the_edges() {
        // No room below: over the button. No room on the right: right edges
        // aligned.
        let at = origin(Place::Below, button(700., 560.), MENU, WINDOW);
        assert_eq!(at, point(px(700. + 80. - 200.), px(560. - SP_4 - 150.)));
    }

    #[test]
    fn a_menu_at_the_pointer_flips_around_it() {
        let place = |x, y| origin(Place::At(point(px(x), px(y))), button(0., 0.), MENU, WINDOW);
        assert_eq!(place(10., 20.), point(px(10.), px(20.)));
        assert_eq!(place(790., 590.), point(px(590.), px(440.)));
    }

    #[test]
    fn a_submenu_stands_beside_its_item() {
        let at = origin(Place::Beside, button(100., 50.), MENU, WINDOW);
        assert_eq!(at, point(px(180. + SP_4), px(50. - SP_4 - BORDER)));
        let at = origin(Place::Beside, button(700., 50.), MENU, WINDOW);
        assert_eq!(at.x, px(700. - SP_4 - 200.));
    }

    #[test]
    fn a_menu_that_fits_nowhere_stays_inside() {
        let tall = size(px(200.), px(580.));
        let at = origin(Place::Below, button(100., 300.), tall, WINDOW);
        assert_eq!(at.y, px(20. - GAP));
        let taller = size(px(200.), px(700.));
        let at = origin(Place::Below, button(100., 300.), taller, WINDOW);
        assert_eq!(at.y, px(GAP));
    }
}

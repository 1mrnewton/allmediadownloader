//! A long list inside an area that scrolls more than the list.
//!
//! gpui's own `uniform_list` scrolls by itself, and in the sheet the body is
//! the only thing that scrolls (§5.10). [`rows`] takes the room of all its
//! rows and draws those that can be seen.

use std::ops::Range;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, Style, Window, point, px, relative, size,
};

type Draw = Box<dyn Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement>>;

/// `count` rows of one `height`. `draw` gives the rows of a range.
pub(super) fn rows(
    count: usize,
    height: f32,
    draw: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
) -> Rows {
    Rows {
        count,
        height: px(height),
        draw: Box::new(draw),
        drawn: Vec::new(),
    }
}

pub(super) struct Rows {
    count: usize,
    height: Pixels,
    draw: Draw,
    drawn: Vec<AnyElement>,
}

impl IntoElement for Rows {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Rows {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(
                relative(1.).into(),
                (self.height * self.count as f32).into(),
            ),
            flex_shrink: 0.,
            ..Style::default()
        };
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
        let seen = window.content_mask().bounds;
        let range = visible(bounds, seen, self.height, self.count);
        let room = size(bounds.size.width, self.height).map(Into::into);
        self.drawn = (self.draw)(range.clone(), window, cx);
        for (row, ix) in self.drawn.iter_mut().zip(range) {
            row.layout_as_root(room, window, cx);
            let down = self.height * ix as f32;
            row.prepaint_at(bounds.origin + point(px(0.), down), window, cx);
        }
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
        for row in &mut self.drawn {
            row.paint(window, cx);
        }
    }
}

/// The rows of a list at `bounds` that reach into `seen`.
fn visible(
    bounds: Bounds<Pixels>,
    seen: Bounds<Pixels>,
    height: Pixels,
    count: usize,
) -> Range<usize> {
    let row_at = |y: Pixels| ((y - bounds.top()) / height).max(0.);
    let first = (row_at(seen.top()).floor() as usize).min(count);
    let end = (row_at(seen.bottom()).ceil() as usize).min(count);
    first..end.max(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_rows_in_sight_are_drawn() {
        let height = px(10.);
        let at = |top: f32| Bounds::new(point(px(0.), px(top)), size(px(100.), height * 1000.));
        let seen = Bounds::new(point(px(0.), px(100.)), size(px(100.), px(50.)));
        let range = |top| visible(at(top), seen, height, 1000);
        assert_eq!(range(100.), 0..5);
        assert_eq!(range(95.), 0..6);
        // Partly in sight, below what comes before it.
        assert_eq!(range(130.), 0..2);
        assert_eq!(range(-4900.), 500..505);
        // At the end, and out of sight on both sides.
        assert_eq!(range(-9870.), 997..1000);
        assert_eq!(range(200.), 0..0);
        assert_eq!(range(-10_000.), 1000..1000);
    }
}

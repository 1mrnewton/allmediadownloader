//! What scrolls in the gallery: an element that draws all there is in it, and
//! a list that draws only the rows in sight. Each has the same bar.

use gpui::{
    App, Context, Div, Entity, ScrollHandle, Stateful, UniformListScrollHandle, div, point,
    prelude::*, px, uniform_list,
};

use crate::{
    Gallery, group,
    theme::{FeaturesExt, ROW_H_COMPACT, SP_8, SP_16, TEXT_SM, TextExt, Theme, features_name},
    ui::{Scrollbar, cut_text},
};

/// How many rows the list has, and how many of them are in sight.
const ROWS: usize = 500;
const IN_SIGHT: f32 = 7.;

const NAMES: [&str; 5] = [
    "a-b-c.zip",
    "field-recording-north-pier.flac",
    "The long way home - all of it.mp4",
    "all-in-one-manual.pdf",
    "lights-1080p-60.webm",
];

/// One of the two.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Scrolled {
    Area,
    List,
}

impl Scrolled {
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "area" => Some(Self::Area),
            "list" => Some(Self::List),
            _ => None,
        }
    }
}

pub(crate) struct Scrolling {
    area: ScrollHandle,
    area_bar: Entity<Scrollbar>,
    list: UniformListScrollHandle,
    list_bar: Entity<Scrollbar>,
}

impl Scrolling {
    pub(crate) fn new(cx: &mut Context<Gallery>) -> Self {
        let (area, list) = (ScrollHandle::new(), UniformListScrollHandle::new());
        Self {
            area_bar: cx.new(|_| Scrollbar::new(area.clone())),
            list_bar: cx.new(|_| Scrollbar::of_list(&list)),
            area,
            list,
        }
    }

    fn handle(&self, which: Scrolled) -> ScrollHandle {
        match which {
            Scrolled::Area => self.area.clone(),
            Scrolled::List => self.list.0.borrow().base_handle.clone(),
        }
    }

    /// How far down it is: 0 at the top and 1 at the end.
    pub(crate) fn share(&self, which: Scrolled) -> f32 {
        let handle = self.handle(which);
        -handle.offset().y / handle.max_offset().height
    }

    pub(crate) fn go(&self, which: Scrolled, share: f32, cx: &mut App) {
        let handle = self.handle(which);
        let down = handle.max_offset().height * share;
        handle.set_offset(point(px(0.), -down));
        let bar = match which {
            Scrolled::Area => &self.area_bar,
            Scrolled::List => &self.list_bar,
        };
        bar.update(cx, Scrollbar::show);
    }

    /// An element that scrolls, with its bar over it.
    pub(crate) fn area(&self, area: Stateful<Div>) -> Div {
        let bar = self.area_bar.clone();
        div()
            .relative()
            .child(
                area.overflow_y_scroll()
                    .track_scroll(&self.area)
                    .on_scroll_wheel(move |_, _, cx| bar.update(cx, Scrollbar::show)),
            )
            .child(self.area_bar.clone())
    }

    pub(crate) fn long_list(&self, t: &Theme) -> Div {
        let bar = self.list_bar.clone();
        let (name, number) = (t.text_primary, t.text_tertiary);
        let row = move |ix: usize| {
            div()
                .id(ix)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(SP_8))
                .w_full()
                .h(px(ROW_H_COMPACT))
                .px(px(SP_16))
                .child(
                    cut_text("name", NAMES[ix % NAMES.len()], 1)
                        .flex_1()
                        .features(features_name())
                        .text_color(name),
                )
                .child(
                    div()
                        .flex_none()
                        .text(TEXT_SM)
                        .text_color(number)
                        .child((ix + 1).to_string()),
                )
        };
        let rows = uniform_list("list", ROWS, move |range, _, _| {
            range.map(row).collect::<Vec<_>>()
        })
        .track_scroll(self.list.clone())
        .on_scroll_wheel(move |_, _, cx| bar.update(cx, Scrollbar::show))
        .size_full();
        group("A list of 500 rows", t).child(
            div()
                .relative()
                .h(px(IN_SIGHT * ROW_H_COMPACT))
                .bg(t.bg_field)
                .child(rows)
                .child(self.list_bar.clone()),
        )
    }
}

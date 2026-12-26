//! The box with a report (§5.23): text to read, to select and to copy, and
//! not to change. A report can have thousands of lines, or one that is
//! endless, so only the rows that are in view are laid out and drawn.

use std::ops::Range;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, Element,
    ElementId, Entity, FocusHandle, Font, GlobalElementId, Hsla, InspectorElementId, IntoElement,
    KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad,
    Pixels, Point, Render, ScrollHandle, ShapedLine, SharedString, Style, TextRun, Window, div,
    fill, point, prelude::*, px, relative, size,
};

use super::rows::{Unit, Widths, readable, rows};
use crate::{
    theme::{
        BORDER, FONT_UI, FeaturesExt, R_MD, REPORT_BOX_H, Ring, SP_8, SP_12, TEXT_SM, TextExt,
        Theme, features_data, focus_ring,
    },
    ui::{Scrollbar, shows_ring},
};

pub(super) struct TextBox {
    text: SharedString,
    /// A tab stop, so that the ring shows what the arrows scroll.
    focus: FocusHandle,
    scroll: ScrollHandle,
    scrollbar: Entity<Scrollbar>,
    layout: Layout,
    selection: Selection,
}

/// The text as it was drawn last.
struct Layout {
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    widths: Widths,
    /// The rows, and the width of the box they are for.
    rows: Vec<Range<usize>>,
    room: Option<Pixels>,
    /// Where all of the rows are, also those out of view.
    bounds: Bounds<Pixels>,
    #[cfg(test)]
    work: Work,
}

/// What drawing took, for the tests: a stall is too much of it.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Work {
    /// How often the text was cut into rows.
    pub(super) cuts: usize,
    /// How many rows the last frame laid out, and how long the longest is.
    pub(super) rows: usize,
    pub(super) longest: usize,
}

#[derive(Debug, Default)]
struct Selection {
    range: Range<usize>,
    /// What the first press took. It stays selected while the pointer moves.
    origin: Range<usize>,
    unit: Unit,
    /// The mouse button is down.
    is_dragging: bool,
}

impl TextBox {
    pub(super) fn new(text: &str, cx: &mut Context<Self>) -> Self {
        let scroll = ScrollHandle::new();
        Self {
            text: readable(text).into(),
            focus: cx.focus_handle().tab_stop(true),
            scrollbar: cx.new(|_| Scrollbar::new(scroll.clone())),
            scroll,
            layout: Layout {
                font: gpui::font(FONT_UI),
                font_size: px(TEXT_SM.size),
                line_height: px(TEXT_SM.line),
                widths: Widths::default(),
                rows: Vec::new(),
                room: None,
                bounds: Bounds::default(),
                #[cfg(test)]
                work: Work::default(),
            },
            selection: Selection::default(),
        }
    }

    /// All of the text, as it is shown.
    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn selected(&self) -> &str {
        &self.text[self.selection.range.clone()]
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection.range = 0..self.text.len();
        self.selection.origin = 0..0;
        cx.notify();
    }

    pub(super) fn copy_selected(&self, cx: &App) {
        if !self.selection.range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.selected().to_owned()));
        }
    }

    /// Scrolls with the keys that do so everywhere.
    pub(super) fn on_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let (line, view) = (self.layout.line_height, self.scroll.bounds().size.height);
        // A page leaves a line of the one before.
        let page = view - line;
        let end = self.scroll.max_offset().height;
        let by = match event.keystroke.key.as_str() {
            "up" => -line,
            "down" => line,
            "pageup" => -page,
            "pagedown" => page,
            "home" => -end,
            "end" => end,
            _ => return,
        };
        self.scroll_by(by, cx);
    }

    fn scroll_by(&mut self, by: Pixels, cx: &mut Context<Self>) {
        let end = self.scroll.max_offset().height;
        let to = (-self.scroll.offset().y + by).clamp(px(0.), end);
        self.scroll.set_offset(point(px(0.), -to));
        self.scrollbar.update(cx, Scrollbar::show);
        cx.notify();
    }

    // ---- the mouse ----------------------------------------------------------

    /// One press begins a selection, the second takes the word and the third
    /// the line. With Shift the selection grows up to here.
    fn on_press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let unit = if event.modifiers.shift {
            Unit::Character
        } else {
            Unit::of_clicks(event.click_count)
        };
        let at = self.layout.find(&self.text, event.position, unit, window);
        let selection = &mut self.selection;
        selection.unit = unit;
        selection.is_dragging = true;
        if !event.modifiers.shift {
            selection.origin = unit.around(&self.text, at);
        }
        self.select_to(at, cx);
    }

    fn on_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selection.is_dragging {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go outside the window.
            self.selection.is_dragging = false;
            return;
        }
        let unit = self.selection.unit;
        let at = self.layout.find(&self.text, event.position, unit, window);
        self.select_to(at, cx);
        // The text comes after a pointer that has left the box.
        let (view, y) = (self.scroll.bounds(), event.position.y);
        if y < view.top() {
            self.scroll_by(y - view.top(), cx);
        } else if y > view.bottom() {
            self.scroll_by(y - view.bottom(), cx);
        }
    }

    fn select_to(&mut self, at: usize, cx: &mut Context<Self>) {
        let selection = &mut self.selection;
        let here = selection.unit.around(&self.text, at);
        let origin = &selection.origin;
        selection.range = origin.start.min(here.start)..origin.end.max(here.end);
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn work(&self) -> Work {
        self.layout.work
    }

    #[cfg(test)]
    pub(super) fn focus(&self) -> &FocusHandle {
        &self.focus
    }

    /// The middle of the left edge of the character at `at`.
    #[cfg(test)]
    pub(super) fn place_of(&self, at: usize, window: &Window) -> Point<Pixels> {
        let layout = &self.layout;
        let row = layout.rows.iter().rposition(|row| row.start <= at).unwrap();
        let line = layout.shape(&self.text, row, &[], window);
        let x = line.x_for_index(at - layout.rows[row].start);
        let y = layout.line_height * (row as f32 + 0.5);
        layout.bounds.origin + point(x, y)
    }
}

impl Layout {
    /// Cuts the text into rows for a box of this width, unless that is what
    /// was done last.
    fn fit(&mut self, text: &str, room: Pixels, window: &Window) {
        if self.room == Some(room) {
            return;
        }
        self.room = Some(room);
        let (font, font_size) = (&self.font, self.font_size);
        let measure = |c: char| {
            let run = plain_run(c.len_utf8(), font);
            let text = window.text_system();
            let line = text.shape_line(c.to_string().into(), font_size, &[run], None);
            line.width.into()
        };
        let (room, em) = (room.into(), font_size.into());
        self.rows = rows(text, room, em, &mut self.widths, measure);
        #[cfg(test)]
        {
            self.work.cuts += 1;
        }
    }

    /// Takes the font from the elements around the text.
    fn set_font(&mut self, window: &Window) {
        let style = window.text_style();
        let font = style.font();
        let font_size = style.font_size.to_pixels(window.rem_size());
        if font != self.font || font_size != self.font_size {
            (self.font, self.font_size) = (font, font_size);
            self.widths = Widths::default();
            self.room = None;
        }
        self.line_height = window.line_height();
    }

    /// The rows that can be seen through `mask`.
    fn in_view(&self, mask: Bounds<Pixels>) -> Range<usize> {
        let row_at = |y: Pixels| (y - self.bounds.top()) / self.line_height;
        // A number below zero becomes zero.
        let first = row_at(mask.top()).floor() as usize;
        let end = row_at(mask.bottom()).ceil() as usize;
        let count = self.rows.len();
        first.min(count)..end.min(count)
    }

    /// A row, ready to be drawn. `parts` are the lengths and the colours of
    /// what is in it; without any, only its layout is of use.
    fn shape(
        &self,
        text: &str,
        row: usize,
        parts: &[(usize, Hsla)],
        window: &Window,
    ) -> ShapedLine {
        let row = &text[self.rows[row].clone()];
        let plain = [(row.len(), Hsla::default())];
        let parts = if parts.is_empty() { &plain } else { parts };
        let runs: Vec<_> = parts
            .iter()
            .filter(|(len, _)| *len > 0)
            .map(|(len, color)| TextRun {
                color: *color,
                ..plain_run(*len, &self.font)
            })
            .collect();
        let text = SharedString::from(row.to_owned());
        window
            .text_system()
            .shape_line(text, self.font_size, &runs, None)
    }

    /// Where in the text a press at `at` is: between the two characters it is
    /// closest to, or for a word or a line at the one that is under it.
    fn find(&self, text: &str, at: Point<Pixels>, unit: Unit, window: &Window) -> usize {
        if self.rows.is_empty() || at.y < self.bounds.top() {
            return 0;
        }
        let row = ((at.y - self.bounds.top()) / self.line_height) as usize;
        let Some(range) = self.rows.get(row) else {
            return text.len();
        };
        let line = self.shape(text, row, &[], window);
        let x = at.x - self.bounds.left();
        let within = match unit {
            Unit::Character => line.closest_index_for_x(x),
            Unit::Word | Unit::Line => line.index_for_x(x).unwrap_or(range.len()),
        };
        let mut at = range.start + within.min(range.len());
        // The text system counts in letters of its own.
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }
}

fn plain_run(len: usize, font: &Font) -> TextRun {
    TextRun {
        len,
        font: font.clone(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

impl Render for TextBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let scrollbar = self.scrollbar.clone();
        let ringed = shows_ring(&self.focus, window, cx);
        div()
            .relative()
            .h(px(REPORT_BOX_H))
            .rounded(px(R_MD))
            .bg(t.bg_field)
            .border(px(BORDER))
            .border_color(t.border_control)
            .child(
                div()
                    .id("report")
                    .debug_selector(|| "report".into())
                    .track_focus(&self.focus)
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_press))
                    .cursor(CursorStyle::IBeam)
                    .px(px(SP_12))
                    .py(px(SP_8))
                    .text(TEXT_SM)
                    .text_color(t.text_secondary)
                    .features(features_data())
                    .child(Page(cx.entity())),
            )
            .child(self.scrollbar.clone())
            .when(ringed, |page| {
                page.child(focus_ring(Ring::Outside, R_MD, cx).m(px(-BORDER)))
            })
    }
}

/// The text itself.
struct Page(Entity<TextBox>);

struct Drawn {
    marks: Vec<PaintQuad>,
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    line_height: Pixels,
}

impl IntoElement for Page {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Page {
    type RequestLayoutState = ();
    type PrepaintState = Drawn;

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
        self.0.update(cx, |this, _| this.layout.set_font(window));
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let this = self.0.clone();
        let layout = window.request_measured_layout(style, move |known, around, window, cx| {
            let room = known.width.or(match around.width {
                AvailableSpace::Definite(width) => Some(width),
                _ => None,
            });
            this.update(cx, |this, _| {
                let layout = &mut this.layout;
                // It has no width of its own: it takes the one it gets.
                let Some(room) = room else {
                    return size(px(0.), layout.line_height);
                };
                layout.fit(&this.text, room, window);
                size(room, layout.line_height * layout.rows.len() as f32)
            })
        });
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Drawn {
        let t = Theme::of(cx);
        // A window behind another keeps its selection, in a quieter colour.
        let mark = if window.is_window_active() {
            t.text_selection
        } else {
            t.fill_pressed
        };
        let mask = window.content_mask().bounds;
        self.0.update(cx, |this, _| {
            let TextBox { text, layout, .. } = this;
            layout.fit(text, bounds.size.width, window);
            layout.bounds = bounds;
            let line_height = layout.line_height;
            let selected = &this.selection.range;
            let (mut marks, mut lines) = (Vec::new(), Vec::new());
            for ix in layout.in_view(mask) {
                let row = layout.rows[ix].clone();
                // The part of the selection that is in this row.
                let from = selected.start.clamp(row.start, row.end) - row.start;
                let to = selected.end.clamp(row.start, row.end) - row.start;
                let parts = [
                    (from, t.text_secondary),
                    (to - from, t.text_primary),
                    (row.len() - to, t.text_secondary),
                ];
                let line = layout.shape(text, ix, &parts, window);
                let origin = bounds.origin + point(px(0.), line_height * ix as f32);
                let has_break = text[row.end..].starts_with('\n') && selected.start <= row.end;
                let goes_on = selected.end > row.end && (from < to || has_break);
                if from < to || goes_on {
                    // A selection that goes on in the next row takes the rest
                    // of this one. So an empty line is seen to be part of it.
                    let right = if goes_on {
                        bounds.size.width
                    } else {
                        line.x_for_index(to)
                    };
                    let left = origin + point(line.x_for_index(from), px(0.));
                    let end = origin + point(right, line_height);
                    marks.push(fill(Bounds::from_corners(left, end), mark));
                }
                lines.push((origin, line));
            }
            #[cfg(test)]
            {
                let longest = lines.iter().map(|(_, line)| line.len()).max();
                layout.work.longest = longest.unwrap_or_default();
                layout.work.rows = lines.len();
            }
            Drawn {
                marks,
                lines,
                line_height,
            }
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        drawn: &mut Drawn,
        window: &mut Window,
        cx: &mut App,
    ) {
        for mark in drawn.marks.drain(..) {
            window.paint_quad(mark);
        }
        for (origin, line) in drawn.lines.drain(..) {
            // Only a glyph that can't be drawn is an error here.
            let _ = line.paint(origin, drawn.line_height, window, cx);
        }
        // Of the whole window: a selection goes on outside the box.
        let this = self.0.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture {
                this.update(cx, |this, cx| this.on_move(event, window, cx));
            }
        });
        let this = self.0.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                this.update(cx, |this, _| this.selection.is_dragging = false);
            }
        });
    }
}

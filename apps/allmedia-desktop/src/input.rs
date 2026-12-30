//! A single-line text input: typing, IME, selection, clipboard, undo. Emits
//! [`Submit`] on Enter. Based on gpui's `input` example.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, KeyBinding,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point,
    ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div,
    fill, point, prelude::*, px, relative, size,
};

use crate::theme::{BORDER, CARET_W, Theme};

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        SelectAll,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        DeleteWordLeft,
        DeleteWordRight,
        Home,
        End,
        SelectHome,
        SelectEnd,
        /// Deletes from the caret to the start.
        DeleteToStart,
        Undo,
        Redo,
        Paste,
        Cut,
        Copy,
        Enter,
        ShowCharacterPalette,
    ]
);

const CONTEXT: &str = "TextInput";

/// Key bindings for every [`TextInput`]. Call once at startup.
pub(crate) fn bind_keys(cx: &mut App) {
    let c = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, c),
        KeyBinding::new("delete", Delete, c),
        KeyBinding::new("left", Left, c),
        KeyBinding::new("right", Right, c),
        KeyBinding::new("shift-left", SelectLeft, c),
        KeyBinding::new("shift-right", SelectRight, c),
        KeyBinding::new("secondary-a", SelectAll, c),
        KeyBinding::new("secondary-v", Paste, c),
        KeyBinding::new("secondary-c", Copy, c),
        KeyBinding::new("secondary-x", Cut, c),
        KeyBinding::new("home", Home, c),
        KeyBinding::new("end", End, c),
        KeyBinding::new("shift-home", SelectHome, c),
        KeyBinding::new("shift-end", SelectEnd, c),
        KeyBinding::new("secondary-z", Undo, c),
        KeyBinding::new("secondary-shift-z", Redo, c),
        KeyBinding::new("enter", Enter, c),
        KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, c),
    ]);
    // Each system's own keys for words, and for the ends of the line.
    cx.bind_keys(if cfg!(target_os = "macos") {
        vec![
            KeyBinding::new("alt-left", WordLeft, c),
            KeyBinding::new("alt-right", WordRight, c),
            KeyBinding::new("alt-shift-left", SelectWordLeft, c),
            KeyBinding::new("alt-shift-right", SelectWordRight, c),
            KeyBinding::new("alt-backspace", DeleteWordLeft, c),
            KeyBinding::new("alt-delete", DeleteWordRight, c),
            KeyBinding::new("cmd-left", Home, c),
            KeyBinding::new("cmd-right", End, c),
            KeyBinding::new("cmd-shift-left", SelectHome, c),
            KeyBinding::new("cmd-shift-right", SelectEnd, c),
            KeyBinding::new("cmd-backspace", DeleteToStart, c),
            KeyBinding::new("ctrl-a", Home, c),
            KeyBinding::new("ctrl-e", End, c),
        ]
    } else {
        vec![
            KeyBinding::new("ctrl-left", WordLeft, c),
            KeyBinding::new("ctrl-right", WordRight, c),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, c),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, c),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, c),
            KeyBinding::new("ctrl-delete", DeleteWordRight, c),
            KeyBinding::new("ctrl-y", Redo, c),
        ]
    });
}

/// Enter was pressed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Submit;

/// What the user has done with the clipboard here, with the text: what is
/// offered of copied links goes by it.
pub(crate) enum Clip {
    /// Copied or cut out of the field.
    Copied(String),
    Pasted(String),
}

/// The text and the selection at one time.
#[derive(Clone, Debug, Default, PartialEq)]
struct Moment {
    content: SharedString,
    selected: Range<usize>,
    reversed: bool,
}

/// What an edit does. Edits of one kind that follow each other are undone
/// together: a word typed is one step, not one for each letter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    Typing,
    Deleting,
    /// Always a step of its own: a paste, a cut, a cleared field.
    Whole,
}

/// What Undo goes back to, and Redo forward to.
#[derive(Default)]
struct History {
    past: Vec<Moment>,
    future: Vec<Moment>,
    /// The kind of the last edit, while the next one may still belong to it.
    open: Option<Edit>,
}

impl History {
    /// More than anyone goes back in a field of one line.
    const MOST: usize = 100;

    /// An edit is about to change what is `now`.
    fn note(&mut self, edit: Edit, now: Moment) {
        self.future.clear();
        if self.open == Some(edit) && edit != Edit::Whole {
            return;
        }
        self.open = Some(edit);
        if self.past.len() == Self::MOST {
            self.past.remove(0);
        }
        self.past.push(now);
    }

    fn undo(&mut self, now: Moment) -> Option<Moment> {
        self.open = None;
        let then = self.past.pop()?;
        self.future.push(now);
        Some(then)
    }

    fn redo(&mut self, now: Moment) -> Option<Moment> {
        self.open = None;
        let then = self.future.pop()?;
        self.past.push(now);
        Some(then)
    }
}

pub(crate) struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
    history: History,
    /// How far the text is moved to the left, so that the caret of a text
    /// longer than the field is in sight.
    scrolled: Pixels,
}

impl EventEmitter<Submit> for TextInput {}
impl EventEmitter<Clip> for TextInput {}

impl TextInput {
    pub(crate) fn new(placeholder: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            content: SharedString::default(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            history: History::default(),
            scrolled: px(0.),
        }
    }

    /// Its place in the order of Tab, among what is around it.
    pub(crate) fn tab_index(mut self, index: isize) -> Self {
        self.focus_handle = self.focus_handle.tab_index(index);
        self
    }

    pub(crate) fn text(&self) -> &str {
        &self.content
    }

    /// Empties the field. Undo brings the text back.
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        if self.content.is_empty() {
            return;
        }
        self.history.note(Edit::Whole, self.now());
        self.set(Moment::default(), cx);
    }

    /// Takes the text away for good, which has done its work, and leaves
    /// `rest` of it with the caret at the end.
    pub(crate) fn reset(&mut self, rest: impl Into<SharedString>, cx: &mut Context<Self>) {
        let content = rest.into();
        let end = content.len();
        self.history = History::default();
        self.set(
            Moment {
                content,
                selected: end..end,
                reversed: false,
            },
            cx,
        );
    }

    fn now(&self) -> Moment {
        Moment {
            content: self.content.clone(),
            selected: self.selected_range.clone(),
            reversed: self.selection_reversed,
        }
    }

    fn set(&mut self, moment: Moment, cx: &mut Context<Self>) {
        self.content = moment.content;
        self.selected_range = moment.selected;
        self.selection_reversed = moment.reversed;
        self.marked_range = None;
        cx.notify();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(then) = self.history.undo(self.now()) {
            self.set(then, cx);
        }
    }

    fn redo(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(then) = self.history.redo(self.now()) {
            self.set(then, cx);
        }
    }

    fn left(&mut self, _: &Left, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), cx);
        } else {
            self.move_to(self.selected_range.start, cx);
        }
    }

    fn right(&mut self, _: &Right, _: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), cx);
        } else {
            self.move_to(self.selected_range.end, cx);
        }
    }

    fn select_left(&mut self, _: &SelectLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), cx);
    }

    fn select_right(&mut self, _: &SelectRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
        self.select_to(self.content.len(), cx);
    }

    fn word_left(&mut self, _: &WordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(word_before(&self.content, self.cursor_offset()), cx);
    }

    fn word_right(&mut self, _: &WordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(word_after(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_left(&mut self, _: &SelectWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(word_before(&self.content, self.cursor_offset()), cx);
    }

    fn select_word_right(&mut self, _: &SelectWordRight, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(word_after(&self.content, self.cursor_offset()), cx);
    }

    fn select_home(&mut self, _: &SelectHome, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(0, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, _: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.content.len(), cx);
    }

    fn home(&mut self, _: &Home, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, cx);
    }

    fn end(&mut self, _: &End, _: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), cx);
    }

    /// Deletes the selection, or what is between the caret and `to`.
    fn delete_to(&mut self, to: usize, edit: Edit, cx: &mut Context<Self>) {
        let at = self.cursor_offset();
        let (range, edit) = if self.selected_range.is_empty() {
            (at.min(to)..at.max(to), edit)
        } else {
            (self.selected_range.clone(), Edit::Whole)
        };
        if !range.is_empty() {
            self.replace(&range, "", edit, cx);
        }
    }

    fn backspace(&mut self, _: &Backspace, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.previous_boundary(self.cursor_offset());
        self.delete_to(to, Edit::Deleting, cx);
    }

    fn delete(&mut self, _: &Delete, _: &mut Window, cx: &mut Context<Self>) {
        let to = self.next_boundary(self.cursor_offset());
        self.delete_to(to, Edit::Deleting, cx);
    }

    fn delete_word_left(&mut self, _: &DeleteWordLeft, _: &mut Window, cx: &mut Context<Self>) {
        let to = word_before(&self.content, self.cursor_offset());
        self.delete_to(to, Edit::Whole, cx);
    }

    fn delete_word_right(&mut self, _: &DeleteWordRight, _: &mut Window, cx: &mut Context<Self>) {
        let to = word_after(&self.content, self.cursor_offset());
        self.delete_to(to, Edit::Whole, cx);
    }

    fn delete_to_start(&mut self, _: &DeleteToStart, _: &mut Window, cx: &mut Context<Self>) {
        self.delete_to(0, Edit::Whole, cx);
    }

    fn enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(Submit);
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.is_selecting = true;
        let at = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.select_to(at, cx);
        } else {
            self.move_to(at, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    pub(crate) fn paste(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            // One line only; links copied from some apps carry a newline.
            let line = text.trim().replace(['\n', '\r'], " ");
            let range = self.selected_range.clone();
            self.replace(&range, &line, Edit::Whole, cx);
            cx.emit(Clip::Pasted(line));
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.content[self.selected_range.clone()].to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            cx.emit(Clip::Copied(text));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            self.copy(&Copy, window, cx);
            self.delete_to(0, Edit::Whole, cx);
        }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        // What is typed here is undone apart from what was typed there.
        self.history.open = None;
        cx.notify();
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        line.closest_index_for_x(position.x - bounds.left() + self.scrolled)
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.history.open = None;
        cx.notify();
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        utf16_to_utf8(&self.content, offset)
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16 = 0;
        let mut utf8 = 0;
        for ch in self.content.chars() {
            if utf8 >= offset {
                break;
            }
            utf8 += ch.len_utf8();
            utf16 += ch.len_utf16();
        }
        utf16
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range.start)..self.offset_from_utf16(range.end)
    }

    // Char boundaries rather than grapheme clusters: good enough for links
    // and file names, and saves a Unicode-segmentation dependency.
    fn previous_boundary(&self, offset: usize) -> usize {
        self.content[..offset]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content[offset..]
            .chars()
            .next()
            .map_or(self.content.len(), |c| offset + c.len_utf8())
    }

    fn splice(&mut self, range: &Range<usize>, new_text: &str) {
        self.content = format!(
            "{}{new_text}{}",
            &self.content[..range.start],
            &self.content[range.end..]
        )
        .into();
    }

    /// Puts `new_text` in the place of `range` and the caret behind it.
    fn replace(
        &mut self,
        range: &Range<usize>,
        new_text: &str,
        edit: Edit,
        cx: &mut Context<Self>,
    ) {
        // A word that is being composed is one edit, noted when it began.
        if self.marked_range.is_none() {
            self.history.note(edit, self.now());
        }
        self.splice(range, new_text);
        let end = range.start + new_text.len();
        self.selected_range = end..end;
        self.selection_reversed = false;
        self.marked_range = None;
        cx.notify();
    }
}

/// The place in `text` that is `offset` UTF-16 units from its start.
fn utf16_to_utf8(text: &str, offset: usize) -> usize {
    let mut utf8 = 0;
    let mut utf16 = 0;
    for ch in text.chars() {
        if utf16 >= offset {
            break;
        }
        utf16 += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

/// Where the word before `at` begins. Whatever is no letter and no digit
/// stands between words, so in a link each part of it is one.
fn word_before(text: &str, at: usize) -> usize {
    let before = text[..at].trim_end_matches(|c: char| !c.is_alphanumeric());
    before.trim_end_matches(char::is_alphanumeric).len()
}

/// Where the word after `at` ends.
fn word_after(text: &str, at: usize) -> usize {
    let after = text[at..].trim_start_matches(|c: char| !c.is_alphanumeric());
    text.len() - after.trim_start_matches(char::is_alphanumeric).len()
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let edit = if self.selected_range.is_empty() && !new_text.is_empty() {
            Edit::Typing
        } else {
            Edit::Whole
        };
        self.replace(&range, new_text, edit, cx);
        // What is typed over a selection goes on as typing.
        if edit == Edit::Whole && !new_text.is_empty() {
            self.history.open = Some(Edit::Typing);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        if self.marked_range.is_none() {
            self.history.note(Edit::Whole, self.now());
        }
        self.splice(&range, new_text);
        self.marked_range =
            (!new_text.is_empty()).then(|| range.start..range.start + new_text.len());
        // The new selection counts from the start of the new text.
        let within = |utf16| range.start + utf16_to_utf8(new_text, utf16);
        self.selected_range = new_selected_range_utf16.map_or_else(
            || range.start + new_text.len()..range.start + new_text.len(),
            |r| within(r.start)..within(r.end),
        );
        self.selection_reversed = false;
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let left = bounds.left() - self.scrolled;
        Some(Bounds::from_corners(
            point(left + layout.x_for_index(range.start), bounds.top()),
            point(left + layout.x_for_index(range.end), bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let local = self.last_bounds?.localize(&point)?;
        let layout = self.last_layout.as_ref()?;
        let utf8 = layout.index_for_x(local.x + self.scrolled)?;
        Some(self.offset_to_utf16(utf8))
    }
}

/// Paints the text, selection and cursor, and registers the IME handler.
struct TextElement {
    input: Entity<TextInput>,
}

struct Prepaint {
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
    scrolled: Pixels,
}

impl IntoElement for TextElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let theme = Theme::of(cx);
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected = input.selected_range.clone();
        let cursor = input.cursor_offset();
        let style = window.text_style();

        let (shown, color) = if content.is_empty() {
            (input.placeholder.clone(), theme.text_tertiary)
        } else {
            (content, style.color)
        };
        let run = TextRun {
            len: shown.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = match input.marked_range.as_ref() {
            Some(marked) => [
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(BORDER),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: shown.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|r| r.len > 0)
            .collect(),
            None => vec![run],
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(shown, font_size, &runs, None);

        let caret = line.x_for_index(cursor);
        let scrolled = scrolled(input.scrolled, caret, line.width, bounds.size.width);
        let left = bounds.left() - scrolled;
        let (selection, cursor) = if selected.is_empty() {
            let quad = fill(
                Bounds::new(
                    point(left + caret, bounds.top()),
                    size(px(CARET_W), bounds.size.height),
                ),
                theme.accent,
            );
            (None, Some(quad))
        } else {
            let quad = fill(
                Bounds::from_corners(
                    point(left + line.x_for_index(selected.start), bounds.top()),
                    point(left + line.x_for_index(selected.end), bounds.bottom()),
                ),
                // A window behind another keeps its selection, without
                // the colour that says "typing goes here".
                if window.is_window_active() {
                    theme.text_selection
                } else {
                    theme.fill_pressed
                },
            );
            (Some(quad), None)
        };
        Prepaint {
            line: Some(line),
            cursor,
            selection,
            scrolled,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection);
        }
        let Some(line) = prepaint.line.take() else {
            return;
        };
        let origin = point(bounds.left() - prepaint.scrolled, bounds.top());
        let _ = line.paint(origin, window.line_height(), window, cx);
        // No caret in a window that is not the active one: keys do not
        // arrive there.
        if focus.is_focused(window)
            && window.is_window_active()
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }
        self.input.update(cx, |input, _| {
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
            input.scrolled = prepaint.scrolled;
        });
    }
}

/// How far a text is moved to the left so that its caret is in a field of
/// width `room`: as little as it takes from where it `was`, and no further
/// than the text's end.
fn scrolled(was: Pixels, caret: Pixels, text: Pixels, room: Pixels) -> Pixels {
    // The caret stands behind the last letter and wants a place too.
    let caret_end = caret + px(CARET_W);
    let furthest = (text + px(CARET_W) - room).max(px(0.));
    was.min(caret)
        .max(caret_end - room)
        .min(furthest)
        .max(px(0.))
}

impl Render for TextInput {
    /// Draws only the text; the caller supplies the field around it.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The Edit menu offers what has a handler here, so what would do
        // nothing has none.
        let has_text = !self.content.is_empty();
        let has_selection = !self.selected_range.is_empty();
        let can_undo = !self.history.past.is_empty();
        let can_redo = !self.history.future.is_empty();
        div()
            .flex()
            .flex_1()
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::delete_to_start))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .when(can_undo, |field| field.on_action(cx.listener(Self::undo)))
            .when(can_redo, |field| field.on_action(cx.listener(Self::redo)))
            .when(has_text, |field| {
                field.on_action(cx.listener(Self::select_all))
            })
            .when(has_selection, |field| {
                field
                    .on_action(cx.listener(Self::cut))
                    .on_action(cx.listener(Self::copy))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .h_full()
            .items_center()
            .text_color(Theme::of(cx).text_primary)
            .overflow_hidden()
            .child(TextElement { input: cx.entity() })
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    const LINK: &str = "https://files.test/a-b.zip";

    /// A field alone in a window, with the focus.
    fn field(cx: &mut TestAppContext) -> (Entity<TextInput>, &mut VisualTestContext) {
        cx.update(|cx| {
            cx.set_global(Theme::dark());
            bind_keys(cx);
        });
        let (input, cx) = cx.add_window_view(|window, cx| {
            let input = TextInput::new("Paste a link", cx);
            window.focus(&input.focus_handle);
            input
        });
        cx.run_until_parked();
        (input, cx)
    }

    fn press(keys: [&str; 2], cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(keys[usize::from(!cfg!(target_os = "macos"))]);
    }

    /// The text, with the selection between brackets or the caret as a bar.
    fn seen(input: &Entity<TextInput>, cx: &mut VisualTestContext) -> String {
        input.read_with(cx, |input, _| {
            let (text, range) = (&input.content, input.selected_range.clone());
            let (before, after) = (&text[..range.start], &text[range.end..]);
            match &text[range] {
                "" => format!("{before}|{after}"),
                selected => format!("{before}[{selected}]{after}"),
            }
        })
    }

    #[gpui::test]
    fn home_and_end_go_to_the_ends(cx: &mut TestAppContext) {
        let (input, cx) = field(cx);
        cx.simulate_input("one two");
        cx.simulate_keystrokes("home");
        assert_eq!(seen(&input, cx), "|one two");
        cx.simulate_keystrokes("end");
        assert_eq!(seen(&input, cx), "one two|");
        cx.simulate_keystrokes("left shift-home");
        assert_eq!(seen(&input, cx), "[one tw]o");
        // The other end of the selection stays where it was.
        cx.simulate_keystrokes("shift-end");
        assert_eq!(seen(&input, cx), "one tw[o]");
        cx.simulate_keystrokes("left");
        assert_eq!(seen(&input, cx), "one tw|o");
        if cfg!(target_os = "macos") {
            cx.simulate_keystrokes("cmd-left");
            assert_eq!(seen(&input, cx), "|one two");
            cx.simulate_keystrokes("cmd-shift-right");
            assert_eq!(seen(&input, cx), "[one two]");
        }
    }

    #[gpui::test]
    fn a_word_is_a_part_of_a_link(cx: &mut TestAppContext) {
        const LEFT: [&str; 2] = ["alt-left", "ctrl-left"];
        const RIGHT: [&str; 2] = ["alt-right", "ctrl-right"];
        const SELECT_LEFT: [&str; 2] = ["alt-shift-left", "ctrl-shift-left"];
        const SELECT_RIGHT: [&str; 2] = ["alt-shift-right", "ctrl-shift-right"];
        const DELETE_LEFT: [&str; 2] = ["alt-backspace", "ctrl-backspace"];
        const DELETE_RIGHT: [&str; 2] = ["alt-delete", "ctrl-delete"];
        let (input, cx) = field(cx);
        cx.simulate_input(LINK);
        press(LEFT, cx);
        assert_eq!(seen(&input, cx), "https://files.test/a-b.|zip");
        press(LEFT, cx);
        assert_eq!(seen(&input, cx), "https://files.test/a-|b.zip");
        press(SELECT_LEFT, cx);
        press(SELECT_LEFT, cx);
        assert_eq!(seen(&input, cx), "https://files.[test/a-]b.zip");
        press(SELECT_RIGHT, cx);
        assert_eq!(seen(&input, cx), "https://files.test[/a-]b.zip");
        cx.simulate_keystrokes("home");
        press(LEFT, cx);
        assert_eq!(seen(&input, cx), format!("|{LINK}"));
        press(RIGHT, cx);
        assert_eq!(seen(&input, cx), "https|://files.test/a-b.zip");
        press(DELETE_RIGHT, cx);
        assert_eq!(seen(&input, cx), "https|.test/a-b.zip");
        press(DELETE_LEFT, cx);
        assert_eq!(seen(&input, cx), "|.test/a-b.zip");
    }

    #[gpui::test]
    fn undo_goes_back_by_whole_edits_and_redo_forward(cx: &mut TestAppContext) {
        let (input, cx) = field(cx);
        cx.simulate_input("abc");
        cx.write_to_clipboard(ClipboardItem::new_string(" d ".to_owned()));
        cx.simulate_keystrokes("secondary-v backspace backspace");
        assert_eq!(seen(&input, cx), "ab|");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "abcd|");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "abc|");
        cx.simulate_keystrokes("secondary-shift-z secondary-shift-z");
        assert_eq!(seen(&input, cx), "ab|");
        cx.simulate_keystrokes("secondary-z secondary-z secondary-z");
        assert_eq!(seen(&input, cx), "|");
        // There is nothing before the first edit.
        cx.simulate_keystrokes("secondary-z secondary-shift-z");
        assert_eq!(seen(&input, cx), "abc|");
        // A new edit ends the way forward.
        cx.simulate_input("x");
        cx.simulate_keystrokes("secondary-shift-z");
        assert_eq!(seen(&input, cx), "abcx|");
    }

    #[gpui::test]
    fn what_is_replaced_comes_back_selected(cx: &mut TestAppContext) {
        let (input, cx) = field(cx);
        cx.simulate_input("one two");
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("xy");
        assert_eq!(seen(&input, cx), "xy|");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "[one two]");
        // What was typed in another place is a step of its own.
        cx.simulate_keystrokes("end");
        cx.simulate_input("!");
        cx.simulate_keystrokes("home");
        cx.simulate_input("?");
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "|one two!");
    }

    #[gpui::test]
    fn a_link_that_was_added_does_not_come_back(cx: &mut TestAppContext) {
        let (input, cx) = field(cx);
        cx.simulate_input(LINK);
        input.update(cx, |input, cx| input.reset("", cx));
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "|");
        // Nor when others that were typed with it are left.
        input.update(cx, |input, cx| input.reset("a b", cx));
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(seen(&input, cx), "a b|");
    }

    #[test]
    fn words_are_found_beside_letters_of_any_length() {
        let text = "é über-日本 x";
        let ends: Vec<_> = [0, 3, 8].map(|at| word_after(text, at)).into();
        assert_eq!(ends, [2, 8, 15]);
        assert_eq!(word_before(text, 15), 9);
        assert_eq!(word_before(text, 2), 0);
        assert_eq!(word_after("a--", 1), 3);
        assert_eq!(word_before("--a", 2), 0);
    }

    #[test]
    fn a_long_text_moves_only_as_far_as_its_caret_needs() {
        let scrolled = |was: f32, caret: f32, text: f32| {
            f32::from(scrolled(px(was), px(caret), px(text), px(100.))) as i32
        };
        let caret_w = CARET_W as i32;
        // It fits.
        assert_eq!(scrolled(0., 50., 50.), 0);
        // Typed past the end, then Home, then a step back from there.
        assert_eq!(scrolled(0., 300., 300.), 200 + caret_w);
        assert_eq!(scrolled(202., 0., 300.), 0);
        assert_eq!(scrolled(0., 60., 300.), 0);
        // Deleted down to what fits.
        assert_eq!(scrolled(202., 90., 90.), 0);
    }
}

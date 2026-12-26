//! How the highlight of a menu moves with the keyboard (§5.9): with the arrows,
//! and to the item whose name is typed. Every list to choose from asks here
//! where to go, and keeps the place itself.

use std::time::{Duration, Instant};

use gpui::Keystroke;

use super::choice::step;
use crate::theme::MS_TYPE_SELECT;

/// The letters typed one soon after another, which are the beginning of a
/// name. It is told the time.
#[derive(Debug, Default)]
pub(crate) struct Typed {
    text: String,
    last: Option<Instant>,
}

impl Typed {
    /// Whether a letter typed now belongs to the ones before it.
    pub(crate) fn goes_on(&self, now: Instant) -> bool {
        let pause = Duration::from_millis(MS_TYPE_SELECT);
        self.last
            .is_some_and(|last| now.saturating_duration_since(last) < pause)
    }

    /// What is typed when this comes after it. After a pause it is the first.
    pub(crate) fn with(&self, letter: &str, now: Instant) -> String {
        let before = if self.goes_on(now) { &self.text } else { "" };
        format!("{before}{}", letter.to_lowercase())
    }

    pub(crate) fn add(&mut self, letter: &str, now: Instant) -> &str {
        self.text = self.with(letter, now);
        self.last = Some(now);
        &self.text
    }
}

/// The text a key types, if it types any and is no shortcut.
pub(crate) fn typed_letter(stroke: &Keystroke) -> Option<&str> {
    let m = &stroke.modifiers;
    let text = stroke.key_char.as_deref()?;
    let is_text = !text.is_empty() && !text.contains(char::is_control);
    (is_text && !m.control && !m.platform && !m.function).then_some(text)
}

/// The next item after `at` whose name begins with `typed`, round the end. One
/// letter, typed once or again and again, goes on through the items that begin
/// with it. What `name` has none for can't be chosen.
pub(crate) fn named_item<'a, T>(
    items: &'a [T],
    at: Option<usize>,
    typed: &str,
    name: impl Fn(&'a T) -> Option<&'a str>,
) -> Option<usize> {
    let count = items.len();
    let first = typed.chars().next()?;
    let is_one = typed.chars().all(|letter| letter == first);
    let wanted = if is_one {
        &typed[..first.len_utf8()]
    } else {
        typed
    };
    let start = match at {
        Some(at) if is_one => at + 1,
        // The item the letters have led to so far may still be the one.
        Some(at) => at,
        None => 0,
    };
    (0..count)
        .map(|on| (start + on) % count)
        .find(|ix| name(&items[*ix]).is_some_and(|name| name.to_lowercase().starts_with(wanted)))
}

/// The next item that can be chosen, or the one before, round the end. From a
/// place that a shorter list no longer has, that is the first or the last.
pub(crate) fn next_item<T>(
    items: &[T],
    at: Option<usize>,
    forward: bool,
    can_choose: impl Fn(&T) -> bool,
) -> Option<usize> {
    let mut at = at.filter(|&at| at < items.len());
    for _ in items {
        at = step(at, items.len(), forward, true);
        if at.is_some_and(|ix| can_choose(&items[ix])) {
            return at;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line in the place of an item can't be chosen.
    fn name<'a>(item: &'a &str) -> Option<&'a str> {
        (*item != "-").then_some(*item)
    }

    #[test]
    fn the_arrows_pass_separators_and_go_round() {
        let next = |menu: &[&str], at, forward| next_item(menu, at, forward, |item| *item != "-");
        let menu = ["Every day", "-", "Mon", "Tue"];
        assert_eq!(next(&menu, None, true), Some(0));
        assert_eq!(next(&menu, Some(0), true), Some(2));
        assert_eq!(next(&menu, Some(3), true), Some(0));
        assert_eq!(next(&menu, Some(2), false), Some(0));
        assert_eq!(next(&menu, Some(0), false), Some(3));
        assert_eq!(next(&menu, None, false), Some(3));
        assert_eq!(next(&["-", "-"], None, true), None);
        assert_eq!(next(&[], None, true), None);
    }

    #[test]
    fn a_place_past_the_end_of_a_shorter_list_is_no_place() {
        let next = |menu: &[&str], at, forward| next_item(menu, at, forward, |item| *item != "-");
        for at in [2, 3, 9] {
            assert_eq!(next(&["Mon", "Tue"], Some(at), true), Some(0));
            assert_eq!(next(&["Mon", "Tue"], Some(at), false), Some(1));
            assert_eq!(next(&["Mon", "-"], Some(at), false), Some(0));
            assert_eq!(next(&[], Some(at), true), None);
            // A letter finds its name from there too.
            assert_eq!(named_item(&["Mon", "Tue"], Some(at), "t", name), Some(1));
        }
    }

    #[test]
    fn a_letter_goes_on_through_the_names() {
        let menu = ["Sat", "-", "Mon", "Sun"];
        assert_eq!(named_item(&menu, None, "s", name), Some(0));
        assert_eq!(named_item(&menu, Some(0), "s", name), Some(3));
        assert_eq!(named_item(&menu, Some(3), "s", name), Some(0));
        assert_eq!(named_item(&menu, Some(3), "x", name), None);
        assert_eq!(named_item(&menu, Some(0), "ss", name), Some(3));
        // The name of a separator is no name.
        assert_eq!(named_item(&menu, None, "-", name), None);
        assert_eq!(named_item(&[], None, "s", name), None);
    }

    #[test]
    fn more_letters_say_more_of_the_name() {
        let menu = ["Mon", "Tue", "Thu", "Sat", "Sun"];
        // "t" has led to Tue, "s" to Sat.
        assert_eq!(named_item(&menu, Some(1), "th", name), Some(2));
        assert_eq!(named_item(&menu, Some(3), "su", name), Some(4));
        // It is there already.
        assert_eq!(named_item(&menu, Some(1), "tu", name), Some(1));
        assert_eq!(named_item(&menu, Some(2), "tu", name), Some(1));
        assert_eq!(named_item(&menu, Some(1), "tx", name), None);
    }

    #[test]
    fn letters_after_a_pause_begin_a_new_word() {
        let (mut typed, start) = (Typed::default(), Instant::now());
        let at = |millis| start + Duration::from_millis(millis);
        assert!(!typed.goes_on(start));
        assert_eq!(typed.add("S", start), "s");
        // What would come of a letter says nothing about the letters so far.
        assert_eq!(typed.with("h", at(MS_TYPE_SELECT - 1)), "sh");
        assert_eq!(typed.with("t", at(MS_TYPE_SELECT)), "t");
        assert_eq!(typed.add("h", at(MS_TYPE_SELECT - 1)), "sh");
        // The time counts from the last letter.
        assert!(typed.goes_on(at(2 * MS_TYPE_SELECT - 2)));
        assert_eq!(typed.with("o", at(MS_TYPE_SELECT + 1)), "sho");
        assert_eq!(typed.add("o", at(2 * MS_TYPE_SELECT - 1)), "o");
    }

    #[test]
    fn only_keys_that_type_are_letters() {
        let key = |source: &str, typed: Option<&str>| {
            let mut stroke = Keystroke::parse(source).expect("a keystroke");
            stroke.key_char = typed.map(str::to_owned);
            typed_letter(&stroke).map(str::to_owned)
        };
        assert_eq!(key("a", Some("a")).as_deref(), Some("a"));
        assert_eq!(key("shift-a", Some("A")).as_deref(), Some("A"));
        assert_eq!(key("cmd-a", Some("a")), None);
        assert_eq!(key("enter", Some("\n")), None);
        assert_eq!(key("tab", Some("\t")), None);
        assert_eq!(key("down", None), None);
    }
}

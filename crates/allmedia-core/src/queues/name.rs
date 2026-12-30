//! What the name of a queue can be.

use super::{MAX_QUEUE_NAME, QueueProblem};

/// The name as it is kept, without the spaces around it.
pub(super) fn read(text: &str) -> Result<String, QueueProblem> {
    let name = text.trim();
    if name.is_empty() {
        return Err(QueueProblem::NoName);
    }
    let mut before = None;
    for c in name.chars() {
        // In 👩‍💻 and ❤️ such characters join two pictures, or choose one.
        let is_in_picture = before.is_some_and(is_picture) && matches!(c, '\u{200D}' | '\u{FE0F}');
        if c.is_control() || is_hidden(c) && !is_in_picture {
            return Err(QueueProblem::HiddenCharacter);
        }
        before = Some(c);
    }
    if name.chars().count() > MAX_QUEUE_NAME {
        return Err(QueueProblem::LongName);
    }
    Ok(name.to_owned())
}

/// Whether two names are the same to a reader who doesn't look at the case.
pub(super) fn is_same(one: &str, other: &str) -> bool {
    one.to_lowercase() == other.to_lowercase()
}

/// No letter and no sign of ASCII, and not itself unseen but for what can be in
/// the middle of a picture.
fn is_picture(c: char) -> bool {
    let is_plain = c.is_ascii() || c.is_alphanumeric() || c.is_whitespace();
    !is_plain && (c == '\u{FE0F}' || !is_hidden(c))
}

/// Characters that take no room or look like a space, by the list of those that
/// Unicode calls ignorable, and what ends a line without being a control
/// character.
fn is_hidden(c: char) -> bool {
    matches!(
        c,
        '\u{AD}' | '\u{34F}' | '\u{61C}' | '\u{115F}'..='\u{1160}' | '\u{17B4}'..='\u{17B5}'
        | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}' | '\u{3164}' | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}'
        | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}' | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}' | '\u{E0000}'..='\u{E0FFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_kept_without_the_spaces_around_it() {
        let longest = "ä".repeat(MAX_QUEUE_NAME);
        let around = format!("  {longest}\t");
        for (text, name) in [
            ("Films", "Films"),
            (" \u{3000}Films at night \n", "Films at night"),
            ("夜", "夜"),
            ("👩\u{200D}💻 ❤\u{FE0F}", "👩\u{200D}💻 ❤\u{FE0F}"),
            ("❤\u{FE0F}\u{200D}🔥", "❤\u{FE0F}\u{200D}🔥"),
            (&around, &longest),
        ] {
            assert_eq!(read(text).as_deref(), Ok(name), "{text:?}");
        }
    }

    #[test]
    fn what_nobody_can_see_or_read_is_no_name() {
        use QueueProblem::*;
        let long = "x".repeat(MAX_QUEUE_NAME + 1);
        for (text, problem) in [
            ("", NoName),
            (" \u{A0}\t\n", NoName),
            (&long, LongName),
            ("Fi\0lms", HiddenCharacter),
            ("Fi\nlms", HiddenCharacter),
            ("Fi\u{2028}lms", HiddenCharacter),
            ("Films\u{200B}", HiddenCharacter),
            ("Fi\u{200D}lms", HiddenCharacter),
            ("Films\u{FE0F}", HiddenCharacter),
            ("\u{202E}smliF", HiddenCharacter),
            ("Films\u{E0041}", HiddenCharacter),
            ("\u{3164}", HiddenCharacter),
        ] {
            assert_eq!(read(text), Err(problem), "{text:?}");
        }
    }

    #[test]
    fn large_letters_make_no_other_name() {
        assert!(is_same("Films", "fILMS"));
        assert!(is_same("ÜBER", "über"));
        assert!(!is_same("Films", "Film"));
    }
}

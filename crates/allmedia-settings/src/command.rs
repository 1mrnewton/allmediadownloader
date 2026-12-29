//! The command that follows a download ("Then run"): how the text that was
//! typed becomes a program and its arguments.

/// The program and its arguments in a typed command. The list is empty if
/// there is no command. The error is a message for the user.
///
/// No shell reads it, so there are only two rules:
///
/// 1. White space divides the words. The first one is the program.
/// 2. What stands between two `"`, or between two `'`, belongs together as it
///    is, with its spaces and with quotes of the other sort. The two quotes go.
///    They can begin and end within a word, and `""` is an empty argument.
///
/// Nothing else has a meaning: a `\` is one, as in the paths of Windows, and
/// `;`, `|`, `>`, `&&`, `*`, `~`, `$HOME`, `$(…)` and `%PATH%` are given to the
/// program as they stand there. Who wants a shell names it as the program:
/// `sh -c '…'`.
///
/// ```
/// use allmedia_settings::read_command;
///
/// let words = read_command(r#""/Applications/My Tool" --note 'it is "done"'"#).unwrap();
/// assert_eq!(words, ["/Applications/My Tool", "--note", r#"it is "done""#]);
/// assert_eq!(read_command("  ").unwrap(), [""; 0]);
/// assert!(read_command("say don't").is_err());
/// ```
pub fn read_command(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    // The word that is being read. An empty one is there all the same if it
    // has quotes.
    let mut word: Option<String> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                let word = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some(end) if end == c => break,
                        Some(inside) => word.push(inside),
                        None => return Err(format!("There is a {c} without a second one.")),
                    }
                }
            }
            c if c.is_whitespace() => words.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    if words.first().is_some_and(String::is_empty) {
        return Err("Enter the program first.".to_owned());
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_divide_and_quotes_hold_together() {
        for (typed, words) in [
            ("", &[] as &[&str]),
            (" \t\n", &[]),
            ("say", &["say"]),
            ("  say \t done\n", &["say", "done"]),
            (r#"say "all done""#, &["say", "all done"]),
            (r#"say 'all "done"'"#, &["say", r#"all "done""#]),
            (r#"say "it's done""#, &["say", "it's done"]),
            // Within a word, and more than one in it.
            (r#"--note="a b"'c d'e"#, &["--note=a bc de"]),
            (r#"x "" ''"#, &["x", "", ""]),
            (
                r#""C:\My Tools\x.exe" \"a""#,
                &[r"C:\My Tools\x.exe", r"\a"],
            ),
        ] {
            assert_eq!(read_command(typed).unwrap(), words, "{typed}");
        }
    }

    #[test]
    fn what_a_shell_would_act_on_is_text() {
        let typed = r"x; rm -rf ~ && echo $(id) `id` $HOME %PATH% * > out | y \";
        let words: Vec<_> = typed.split(' ').collect();
        assert_eq!(read_command(typed).unwrap(), words);
    }

    #[test]
    fn what_can_be_no_command_is_said() {
        assert_eq!(
            read_command("say don't").unwrap_err(),
            "There is a ' without a second one."
        );
        assert_eq!(
            read_command(r#"say "a 'b'"#).unwrap_err(),
            "There is a \" without a second one."
        );
        for typed in [r#""""#, "'' x"] {
            assert_eq!(read_command(typed).unwrap_err(), "Enter the program first.");
        }
    }
}

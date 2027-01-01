//! An app on a Mac: what it says it is, and who signed it.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

use super::{
    InstallError,
    tools::{CODESIGN, Tools, ask, failed},
};
use crate::{OsVersion, Version};

/// Longer than any `Info.plist`.
const MAX_PLIST: u64 = 1024 * 1024;

/// What the `Info.plist` of an app says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct About {
    pub(super) id: String,
    /// Numbers only: Apple allows no `-beta.1` here.
    pub(super) version: Version,
    /// The name of the program that is started, in `Contents/MacOS`.
    program: String,
    /// The lowest version of macOS it starts on, as it stands there.
    min_os: Option<String>,
}

impl About {
    pub(super) fn read(app: &Path) -> Result<Self, InstallError> {
        let read = || {
            let mut strings = list_of(app)?;
            let program = strings.remove("CFBundleExecutable")?;
            // A name, and not a way out of the folder.
            let mut parts = Path::new(&program).components();
            let is_name = matches!(
                (parts.next(), parts.next()),
                (Some(Component::Normal(name)), None) if name == OsStr::new(&program)
            );
            Some(Self {
                id: strings.remove("CFBundleIdentifier")?,
                version: strings.remove("CFBundleShortVersionString")?.parse().ok()?,
                program: is_name.then_some(program)?,
                min_os: strings.remove("LSMinimumSystemVersion"),
            })
        };
        read().ok_or_else(|| InstallError::Unreadable(app.to_owned()))
    }

    /// Whether the app of an update, which this is about, starts on a Mac with
    /// the version `this` of macOS.
    pub(super) fn starts_on(&self, this: Option<OsVersion>) -> Result<(), InstallError> {
        let Some(min) = &self.min_os else {
            return Ok(());
        };
        let Ok(min) = min.parse::<OsVersion>() else {
            let said = format!("LSMinimumSystemVersion is {min:?}");
            return Err(InstallError::UpdateUnreadable(said));
        };
        match this.is_some_and(|this| min <= this) {
            true => Ok(()),
            false => Err(InstallError::NeedsOs { min, this }),
        }
    }

    /// The program that starts the app.
    pub(super) fn program(&self, app: &Path) -> PathBuf {
        app.join("Contents/MacOS").join(&self.program)
    }
}

/// The bundle identifier of an app, if only that can be read: the version of
/// another app can be one that this crate does not know, such as `16.9`.
pub(super) fn id_of(app: &Path) -> Option<String> {
    list_of(app)?.remove("CFBundleIdentifier")
}

/// The texts in the `Info.plist` of an app.
fn list_of(app: &Path) -> Option<BTreeMap<String, String>> {
    let mut text = String::new();
    let file = File::open(app.join("Contents/Info.plist")).ok()?;
    file.take(MAX_PLIST).read_to_string(&mut text).ok()?;
    strings(&text)
}

/// The team whose certificate signed an app. `None` if it is not signed, or
/// without a certificate, as every build is that its developer makes for
/// himself.
pub(super) fn team_of(tools: &dyn Tools, app: &Path) -> Result<Option<String>, InstallError> {
    let args = ["--display", "--verbose=4"].map(OsStr::new);
    let said = ask(tools, CODESIGN, &[args[0], args[1], app.as_os_str()])?;
    if !said.is_ok() {
        // Any other answer could hide a team, and then the new app would be
        // asked for none.
        return match said.errors.contains("not signed at all") {
            true => Ok(None),
            false => Err(failed(CODESIGN, said.last_line())),
        };
    }
    let mut lines = said.errors.lines();
    let team = lines.find_map(|line| line.strip_prefix("TeamIdentifier="));
    match team {
        None | Some("not set") => Ok(None),
        // It becomes a part of the rule below.
        Some(team) if !team.is_empty() && team.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Ok(Some(team.to_owned()))
        }
        Some(team) => Err(failed(CODESIGN, format!("no name of a team: {team}"))),
    }
}

/// Checks the seal of an app: that it is signed, and nothing was changed in it
/// since. With a `team`, also that this team signed it, with a certificate of
/// Apple's. The name of a team alone proves nothing, as anybody can write one
/// into a signature.
pub(super) fn check_seal(
    tools: &dyn Tools,
    app: &Path,
    team: Option<&str>,
) -> Result<(), InstallError> {
    let rule = team.map(|team| {
        let rule = "anchor apple generic and certificate leaf[subject.OU]";
        OsString::from(format!("-R={rule} = \"{team}\""))
    });
    let mut args = ["--verify", "--deep", "--strict"].map(OsStr::new).to_vec();
    args.extend(rule.as_deref());
    args.push(app.as_os_str());
    let said = ask(tools, CODESIGN, &args)?;
    match said.code {
        Some(0) => Ok(()),
        // The seal is whole, and the rule is not met.
        Some(3) if team.is_some() => Err(InstallError::OtherTeam),
        _ => {
            let lines: Vec<_> = said.errors.lines().map(str::trim).collect();
            Err(InstallError::BrokenSeal(lines.join("; ")))
        }
    }
}

/// The texts at the top of a property list in XML, by name. `None` if it is
/// anything else, or not whole.
///
/// It reads what `plutil` and Xcode write, and nothing cleverer: no texts in
/// `CDATA`, no names for texts of one's own, no name twice. An app is refused
/// for these rather than guessed at.
pub(crate) fn strings(xml: &str) -> Option<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    let (mut rest, mut open) = (xml, Vec::new());
    let mut key = None;
    loop {
        let (text, tag) = rest.split_once('<')?;
        // Within a text there is nothing but its end.
        let in_text = matches!(open.last(), Some(&("key" | "string")));
        if in_text && !tag.starts_with('/') {
            return None;
        }
        if let Some(comment) = tag.strip_prefix("!--") {
            rest = comment.split_once("-->")?.1;
            continue;
        }
        let (tag, after) = tag.split_once('>')?;
        rest = after;
        if tag.starts_with('?') || tag.starts_with("!DOCTYPE") {
            continue;
        }
        let name = tag.trim_start_matches('/');
        let name = name.split([' ', '\t', '\r', '\n', '/']).next()?;
        // Of the `dict` in the `plist`, and of nothing deeper.
        let is_top = |open: &[&str]| open == ["plist", "dict"];
        if tag.starts_with('/') {
            if open.pop() != Some(name) {
                return None;
            }
            match (name, is_top(&open)) {
                ("key", true) => key = Some(plain(text)?.into_owned()),
                ("string", true) => {
                    if found
                        .insert(key.take()?, plain(text)?.into_owned())
                        .is_some()
                    {
                        return None;
                    }
                }
                ("plist", _) if open.is_empty() => return Some(found),
                (_, true) => key = None,
                _ => {}
            }
        } else if !tag.ends_with('/') {
            if name.is_empty() || name.starts_with('!') {
                return None;
            }
            open.push(name);
        } else if is_top(&open) {
            key = None;
        }
    }
}

/// A text without the five names that XML has for signs of its own.
fn plain(text: &str) -> Option<Cow<'_, str>> {
    if !text.contains('&') {
        return Some(text.into());
    }
    let mut plain = String::new();
    let mut rest = text;
    while let Some((before, name)) = rest.split_once('&') {
        let (name, after) = name.split_once(';')?;
        plain.push_str(before);
        plain.push(match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => return None,
        });
        rest = after;
    }
    plain.push_str(rest);
    Some(plain.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_at_the_top_are_read() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- <key>A</key><string>not this</string> -->
<plist version="1.0">
<dict>
	<key>A</key>
	<string>one &amp; &lt;two&gt;</string>
	<key>No</key> <true/>
	<key>Deep</key>
	<array><dict><key>A</key><string>deeper</string></dict></array>
	<key>Empty</key> <string></string>
	<key>Short</key> <string/>
	<!-- between -->
	<key>B</key>
	<string>&quot;b&quot;&apos;</string>
</dict>
</plist>
"#;
        let found = strings(xml).unwrap();
        let expected = [("A", "one & <two>"), ("B", "\"b\"'"), ("Empty", "")];
        let expected = expected.map(|(k, v)| (k.to_owned(), v.to_owned()));
        assert_eq!(found, expected.into());
    }

    #[test]
    fn what_is_no_such_list_is_refused() {
        let list = |inside: &str| format!("<plist><dict>{inside}</dict></plist>");
        assert!(strings(&list("<key>A</key><string>a</string>")).is_some());
        for bad in [
            "bplist00\u{1}".to_owned(),
            String::new(),
            "<plist><dict>".to_owned(),
            "<plist><dict></plist></dict>".to_owned(),
            list("<string>a</string>"),
            list("<key>A</key><string>a</string><key>A</key><string>b</string>"),
            list("<key>A</key><string><![CDATA[a]]></string>"),
            list("<key>A</key><string>a<!-- -->b</string>"),
            list("<key>A</key><string>a<b/></string>"),
            list("<key>A</key><string>&own;</string>"),
            list("<key>A</key><string>&amp</string>"),
        ] {
            assert_eq!(strings(&bad), None, "{bad}");
        }
    }
}

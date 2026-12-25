//! The `<video>` and `<audio>` elements of a page, each with its sources.

use crate::html::{self, Tag};

/// One media element.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Player {
    /// The start tag. `None` for `<source>` tags outside of `<video>` and
    /// `<audio>`, which some player components take: neighbours are the
    /// choices of one player, with its subtitles perhaps between them.
    pub(super) tag: Option<Tag>,
    pub(super) sources: Vec<Tag>,
}

impl Player {
    /// The tags that may have a `src`, in document order.
    pub(super) fn tags(&self) -> impl Iterator<Item = &Tag> {
        self.tag.iter().chain(&self.sources)
    }

    /// Whether a script has yet to give it something to play.
    fn is_empty(&self) -> bool {
        let mut links = self.tags().filter_map(|tag| tag.attr("src"));
        links.all(|link| link.trim().is_empty())
    }
}

/// The players in the markup of `page`, in document order. What is commented
/// out isn't on the page, and markup in a script or a `<template>` is there
/// for a script that may or may not show it.
pub(super) fn on_page(page: &str) -> Vec<Player> {
    scan(page, false)
}

/// The players in the markup of `page` and in its scripts and templates.
/// Their links may have yet to be filled in.
pub(super) fn with_scripts(page: &str) -> Vec<Player> {
    scan(page, true)
}

fn scan(page: &str, scripts: bool) -> Vec<Player> {
    let lower = page.to_ascii_lowercase();
    let mut players: Vec<Player> = Vec::new();
    // How many templates are open, one in the other.
    let mut templates = 0_usize;
    let mut in_noscript = false;
    // Whether the last player is an element that is still open.
    let mut is_open = false;
    // Where the last `<source>` outside of an element ended, or what may stand
    // between it and a neighbour. `None` once something else came.
    let mut stray_end: Option<usize> = None;
    let mut at = 0;
    while let Some(i) = lower[at..].find('<') {
        let start = at + i;
        at = start + 1;
        let rest = &lower[at..];
        let is_adjacent = stray_end
            .take()
            .is_some_and(|end| page[end..start].trim().is_empty());
        if rest.starts_with("!--") {
            // Looked for from the opening dashes on: `<!-->` is a comment.
            let Some(end) = rest[1..].find("-->") else {
                break;
            };
            at += 1 + end + "-->".len();
            stray_end = is_adjacent.then_some(at);
        } else if !scripts && is_named(rest, "script") {
            let Some(end) = rest.find("</script") else {
                break;
            };
            at += end;
        } else if is_named(rest, "template") {
            let (tag, end) = html::start_tag(page, at + "template".len());
            // One with this attribute is shown where it stands.
            if templates > 0 || tag.attr("shadowrootmode").is_none() {
                templates += 1;
            }
            at = end;
        } else if is_named(rest, "/template") {
            templates = templates.saturating_sub(1);
        } else if !scripts && templates > 0 {
            // Not on the page.
        } else if is_named(rest, "noscript") || is_named(rest, "/noscript") {
            in_noscript = !rest.starts_with('/');
        } else if is_named(rest, "/video") || is_named(rest, "/audio") {
            is_open = false;
        } else if let Some(name) = ["video", "audio"].into_iter().find(|n| is_named(rest, n)) {
            // One that was never closed ends where the next begins.
            let (tag, end) = html::start_tag(page, at + name.len());
            if in_noscript && players.last().is_some_and(Player::is_empty) {
                // A player that loads late, and after it the same one for
                // browsers without scripts.
                players.pop();
            }
            players.push(Player {
                tag: Some(tag),
                sources: Vec::new(),
            });
            is_open = true;
            at = end;
        } else if is_named(rest, "source") {
            let (source, end) = html::start_tag(page, at + "source".len());
            at = end;
            if !is_open {
                if source.attr("src").is_none() {
                    // A picture's: those have a `srcset`.
                    stray_end = is_adjacent.then_some(at);
                    continue;
                }
                if !is_adjacent {
                    players.push(Player::default());
                }
                stray_end = Some(at);
            }
            if let Some(player) = players.last_mut() {
                player.sources.push(source);
            }
        } else if let Some(name) = ["/source", "track", "/track"]
            .into_iter()
            .find(|n| is_named(rest, n))
        {
            (_, at) = html::start_tag(page, at + name.len());
            stray_end = is_adjacent.then_some(at);
        }
    }
    players
}

/// Whether the lowercase text after a `<` is a tag of this name:
/// `<videos>` is no `<video>`.
fn is_named(rest: &str, name: &str) -> bool {
    rest.strip_prefix(name)
        .and_then(|after| after.bytes().next())
        .is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `src` values of every player, `-` for a tag without one.
    fn links(players: &[Player]) -> Vec<String> {
        let of = |player: &Player| {
            let links: Vec<_> = player
                .tags()
                .map(|tag| tag.attr("src").unwrap_or("-"))
                .collect();
            links.join(" ")
        };
        players.iter().map(of).collect()
    }

    #[test]
    fn sources_belong_to_their_player() {
        let page = r#"<VIDEO SRC="a" title="One &amp; only"><source src=b><Source src="c"/></VIDEO>
            <p>text</p><audio><source src="d"></audio> <video src="e"/></video>
            <video controls></video>"#;
        let players = on_page(page);
        assert_eq!(links(&players), ["a b c", "- d", "e", "-"]);
        let title = |n: usize| players[n].tag.as_ref().and_then(|tag| tag.attr("title"));
        assert_eq!((title(0), title(1)), (Some("One & only"), None));
    }

    #[test]
    fn players_that_are_never_closed() {
        let page =
            r#"<video src="a"><source src="b"><video src="c"><audio src="d"><source src="e">"#;
        assert_eq!(links(&on_page(page)), ["a b", "c", "d e"]);
    }

    #[test]
    fn sources_without_a_player() {
        let page = r#"<source src="a">
            <source src="b"> <p>or</p> <source src="c">
            <video src="d"></video><source src="e"><source src="f"><video src="g"></video>"#;
        assert_eq!(links(&on_page(page)), ["a b", "c", "d", "e f", "g"]);
        assert_eq!(on_page(page)[0].tag, None);

        // What may stand between two of one player, and what may not.
        for (between, one) in [
            ("<!-- better --> <!---->\n", true),
            ("</source>", true),
            (r#"<track src="en.vtt"></track> <TRACK src="de.vtt">"#, true),
            (r#"<source data-src="c">"#, true),
            ("<!-- a -->x<!-- b -->", false),
            ("<track src=\"en.vtt\">Or", false),
            ("</my-player><my-player>", false),
            ("<video></video>", false),
        ] {
            let page = format!(r#"<source src="a">{between}<source src="b">"#);
            let strays = on_page(&page).into_iter().filter(|p| p.tag.is_none());
            assert_eq!(strays.count(), if one { 1 } else { 2 }, "{between}");
        }

        // Pictures have sources as well.
        let picture = r#"<picture><source srcset="a.webp"><source srcset="a.avif">
            <img src="a.jpg"></picture>"#;
        assert!(on_page(&picture.repeat(2)).is_empty());
        let page = format!(r#"{picture}<video src="a"></video>{picture}"#);
        assert_eq!(links(&on_page(&page)), ["a"]);
    }

    #[test]
    fn comments_and_scripts_are_no_markup() {
        let page = r#"<!-- <video src="old"></video> --><!--><video src="a"></video><!---->
            <script>x = '<video src="' + link + '"></video>'</script >
            <SCRIPT type="text/template"><video src="b"></video></SCRIPT>
            <scripted><video src="c"><!-- <source src="off"> --><source src="d"></video>"#;
        assert_eq!(links(&on_page(page)), ["a", "c d"]);
        let all = with_scripts(page);
        assert_eq!(links(&all), ["a", "' + link + '", "b", "c d"]);
    }

    #[test]
    fn players_for_browsers_without_scripts() {
        let page = r#"<video data-src="a"></video><noscript><video src="a"></video></noscript>
            <video src=""><source data-src="b"></video>
            <noscript><video><source src="b"></video></noscript>
            <video id="c"></video><p>text</p><video src="d"></video>
            <noscript><video src="e"></video></noscript><video></video><video src="f"></video>"#;
        assert_eq!(links(&on_page(page)), ["a", "- b", "-", "d", "e", "-", "f"]);
        let page = r#"<video data-src="a"><noscript><source src="a"></noscript></video>"#;
        assert_eq!(links(&on_page(page)), ["- a"]);
    }

    #[test]
    fn templates_are_no_markup() {
        let page = r#"<video src="a"><template></video><source src="{{ url }}"></template>
            <source src="b"></video>
            <template id="t"><template><video src="{{ a }}"></video></template>
            <script>"</template>"</script><!-- </template> --><video src="{{ b }}"></video></template>
            <video src="c"></video>"#;
        assert_eq!(links(&on_page(page)), ["a b", "c"]);
        let all = ["a", "{{ url }}", "b", "{{ a }}", "{{ b }}", "c"];
        assert_eq!(links(&with_scripts(page)), all);

        // The inside of a component that comes with the page is shown.
        let page = r#"<my-player><template shadowrootmode="open"><video src="a"></video>
            <template><video src="{{ b }}"></video></template><video src="c"></video></template>
            </my-player><video src="d"></video>"#;
        assert_eq!(links(&on_page(page)), ["a", "c", "d"]);
    }

    #[test]
    fn other_tags_and_broken_ones() {
        assert!(on_page("<videos src=a><video-js src=b><sources src=c></video>").is_empty());
        for (page, want) in [
            ("<video", 0),
            ("<video ", 1),
            ("<video src=\"a", 1),
            ("<source", 0),
            ("<", 0),
            ("<!--", 0),
            ("<!-- <video src=a>", 0),
            ("<script><video src=a>", 0),
            ("<template><video src=a>", 0),
            ("</template><video src=a>", 1),
            ("<template-x><video src=a>", 1),
            ("é<é<video src=é>é", 1),
        ] {
            assert_eq!(on_page(page).len(), want, "{page}");
        }
    }

    #[test]
    fn a_hostile_page_takes_no_longer_than_its_length() {
        // Anything that looks back at the tags before would not end.
        for unit in [
            "<",
            "<!--",
            "<!-->",
            "<script>",
            "<template>",
            "<source>",
            "<source src=a>",
            "<source src=a></source",
            "<source src=a><!---->",
            "<source src=a> x ",
            "<track",
            "<video a=\"",
            "<video><source>",
        ] {
            let page = unit.repeat(400_000 / unit.len());
            let players = on_page(&page).len() + with_scripts(&page).len();
            assert!(players <= page.len());
        }
    }
}

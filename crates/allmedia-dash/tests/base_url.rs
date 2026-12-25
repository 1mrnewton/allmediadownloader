//! `BaseURL` at every level, resolved from the outside in.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{DashError, Limits, Url, parse};

/// The link of the one segment of a manifest with these `BaseURL`s at the
/// four levels. An empty text stands for no element.
fn link(address: &str, levels: [&str; 4], media: &str) -> Result<String, DashError> {
    let [mpd, period, set, inner] = levels.map(|link| match link {
        "" => String::new(),
        link => format!("<BaseURL>{link}</BaseURL>"),
    });
    let segments = match media {
        "" => String::new(),
        media => format!("<SegmentTemplate media='{media}'/>"),
    };
    let text = format!(
        "<MPD>{mpd}<Period>{period}<AdaptationSet>{set}\
         <Representation id='v'>{inner}{segments}</Representation>\
         </AdaptationSet></Period></MPD>"
    );
    let manifest = parse(&text, &Url::parse(address).unwrap())?;
    let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
    let segment = encoding.segments()?.next().unwrap()?;
    Ok(segment.url.to_string())
}

const ADDRESS: &str = "https://media.example/a/b/manifest.mpd?token=t";

#[test]
fn relative_links_add_up_from_the_outside_in() {
    let read = |levels, media| link(ADDRESS, levels, media).unwrap();
    assert_eq!(
        read(["m/", "p/", "s/", "r/"], "x.m4s"),
        "https://media.example/a/b/m/p/s/r/x.m4s"
    );
    assert_eq!(
        read(["m/", "p/", "s/", "r.mp4"], ""),
        "https://media.example/a/b/m/p/s/r.mp4"
    );
    for (levels, expected) in [
        (["m/", "", "", ""], "https://media.example/a/b/m/x.m4s"),
        (["", "p/", "", ""], "https://media.example/a/b/p/x.m4s"),
        (["", "", "s/", ""], "https://media.example/a/b/s/x.m4s"),
        (["", "", "", "r/"], "https://media.example/a/b/r/x.m4s"),
        (["", "", "", ""], "https://media.example/a/b/x.m4s"),
        (["./", "", "", ""], "https://media.example/a/b/x.m4s"),
        (["m/", "../", "", ""], "https://media.example/a/b/x.m4s"),
        // Without a slash at the end the last name is a file, and what
        // follows stands beside it.
        (["m", "p", "s/", ""], "https://media.example/a/b/s/x.m4s"),
    ] {
        assert_eq!(read(levels, "x.m4s"), expected, "{levels:?}");
    }
}

#[test]
fn an_absolute_link_at_any_level_starts_over() {
    let read = |levels| link(ADDRESS, levels, "x.m4s").unwrap();
    let there = "https://cdn.example/v/";
    assert_eq!(
        read([there, "p/", "s/", "r/"]),
        "https://cdn.example/v/p/s/r/x.m4s"
    );
    assert_eq!(
        read(["m/", there, "s/", "r/"]),
        "https://cdn.example/v/s/r/x.m4s"
    );
    assert_eq!(
        read(["m/", "p/", there, "r/"]),
        "https://cdn.example/v/r/x.m4s"
    );
    assert_eq!(
        read(["m/", "p/", "s/", there]),
        "https://cdn.example/v/x.m4s"
    );
    // From the root of the host, and with the scheme left out.
    assert_eq!(
        read(["m/", "p/", "/s/", "r/"]),
        "https://media.example/s/r/x.m4s"
    );
    assert_eq!(
        read(["m/", "//cdn.example/", "", ""]),
        "https://cdn.example/x.m4s"
    );
}

#[test]
fn a_segment_with_a_link_of_its_own() {
    let levels = ["https://cdn.example/v/", "p/", "", ""];
    assert_eq!(
        link(ADDRESS, levels, "https://other.example/$Number$.m4s").unwrap(),
        "https://other.example/1.m4s"
    );
    assert_eq!(
        link(ADDRESS, levels, "/$Number$.m4s").unwrap(),
        "https://cdn.example/1.m4s"
    );
}

#[test]
fn queries_belong_to_the_link_they_are_written_in() {
    assert_eq!(
        link(ADDRESS, ["", "", "", "v.mp4?a=1&amp;b=%2F"], "").unwrap(),
        "https://media.example/a/b/v.mp4?a=1&b=%2F"
    );
    // The query of a folder does not go on to the files in it.
    assert_eq!(
        link(ADDRESS, ["v/?a=1", "", "", ""], "x.m4s").unwrap(),
        "https://media.example/a/b/v/x.m4s"
    );
}

#[test]
fn the_first_of_several_is_used_and_space_around_it_is_cut() {
    let text = "<MPD><BaseURL serviceLocation='a'>\n  https://one.example/\n</BaseURL>\
        <BaseURL>https://two.example/</BaseURL><Period><AdaptationSet><Representation>\
        <BaseURL><![CDATA[v.mp4?a=1&b=2]]></BaseURL></Representation></AdaptationSet></Period></MPD>";
    let manifest = parse(text, &Url::parse(ADDRESS).unwrap()).unwrap();
    let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
    let segment = encoding.segments().unwrap().next().unwrap().unwrap();
    assert_eq!(segment.url.as_str(), "https://one.example/v.mp4?a=1&b=2");
}

#[test]
fn an_empty_one_is_passed_over() {
    let first = |text: &str| {
        let manifest = parse(text, &Url::parse(ADDRESS).unwrap()).unwrap();
        let encoding = &manifest.periods[0].adaptation_sets[0].representations[0];
        let segment = encoding.segments().unwrap().next().unwrap().unwrap();
        segment.url.to_string()
    };
    // Below one that counts, and before one that does.
    assert_eq!(
        first(
            "<MPD><BaseURL>v.mp4?a=1</BaseURL><Period><BaseURL/><AdaptationSet>\
             <Representation><BaseURL> </BaseURL></Representation></AdaptationSet></Period></MPD>"
        ),
        "https://media.example/a/b/v.mp4?a=1"
    );
    assert_eq!(
        first(
            "<MPD><Period><AdaptationSet><Representation><BaseURL/><BaseURL>v.mp4</BaseURL>\
             </Representation></AdaptationSet></Period></MPD>"
        ),
        "https://media.example/a/b/v.mp4"
    );
}

#[test]
fn a_script_that_gives_both_the_manifest_and_the_media() {
    let address = "https://media.example/get?file=manifest";
    assert_eq!(
        link(address, ["", "", "", "?file=video"], "").unwrap(),
        "https://media.example/get?file=video"
    );
    for itself in ["?file=manifest", "#t", "get?file=manifest#t"] {
        assert!(matches!(
            link(address, ["", "", "", itself], ""),
            Err(DashError::InvalidElement { .. })
        ));
    }
}

#[test]
fn links_that_cannot_be_used() {
    let bad = "https://[::1/";
    for levels in [
        [bad, "", "", ""],
        ["", bad, "", ""],
        ["", "", bad, ""],
        ["", "", "", bad],
    ] {
        assert_eq!(
            link(ADDRESS, levels, "x"),
            Err(DashError::InvalidUrl { line: 1 })
        );
    }
    assert_eq!(
        link(ADDRESS, ["", "", "", ""], "https://[::$Number$/x"),
        Err(DashError::InvalidUrl { line: 1 })
    );
    // A `data:` address is no folder.
    assert_eq!(
        link("data:application/dash+xml,x", ["", "", "", ""], "x"),
        Err(DashError::InvalidUrl { line: 1 })
    );
}

#[test]
fn links_do_not_grow_from_level_to_level() {
    let half = format!("{}/", "x".repeat(Limits::MAX_LINK_BYTES / 2));
    assert!(link(ADDRESS, [&half, "", "", ""], "x").is_ok());
    assert_eq!(
        link(ADDRESS, [&half, &half, "", ""], "x"),
        Err(DashError::LinkTooLong { line: 1 })
    );
}

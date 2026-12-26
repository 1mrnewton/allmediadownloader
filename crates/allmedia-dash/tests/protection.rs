//! What a manifest says about protection, and what the result keeps quiet.

#![allow(clippy::unwrap_used)]

use allmedia_dash::{
    DashError, DrmSystem, Limits, Manifest, Protection, Url, parse, parse_or_refusal, parse_with,
    protection,
};

const WIDEVINE: &str = "urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";
const PLAYREADY: &str = "urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95";
const FAIRPLAY: &str = "urn:uuid:94ce86fb-07ff-4f43-adb8-93d2fa968ca2";
const COMMON: &str = "urn:mpeg:dash:mp4protection:2011";

fn read(text: &str) -> Manifest {
    let address = Url::parse("https://media.example/show/manifest.mpd").unwrap();
    parse(text, &address).unwrap()
}

fn element(scheme: &str) -> String {
    format!("<ContentProtection schemeIdUri='{scheme}'/>")
}

/// A manifest with something at each of the five levels.
fn with(mpd: &str, period: &str, set: &str, inner: &str, below: &str) -> String {
    format!(
        "<MPD>{mpd}<Period>{period}<AdaptationSet>{set}\
         <Representation id='v'>{inner}<BaseURL>v.mp4</BaseURL>\
         <SubRepresentation>{below}</SubRepresentation></Representation>\
         </AdaptationSet></Period></MPD>"
    )
}

fn on_set(content: &str) -> Protection {
    let text = with("", "", content, "", "");
    let manifest = read(&text);
    let set = &manifest.periods[0].adaptation_sets[0];
    let found = set.representations[0].protection.clone();
    assert_eq!(set.protection(), found);
    assert_eq!(manifest.protection(), found);
    assert_eq!(protection(&text), Ok(found.clone()));
    found
}

#[test]
fn each_system_is_named_from_its_uuid_in_any_letter_case() {
    for (scheme, system, name) in [
        (WIDEVINE, DrmSystem::Widevine, "Widevine"),
        (PLAYREADY, DrmSystem::PlayReady, "PlayReady"),
        (FAIRPLAY, DrmSystem::FairPlay, "FairPlay"),
    ] {
        let mixed: String = scheme
            .char_indices()
            .map(|(index, c)| {
                if index % 2 == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        for written in [
            scheme.to_owned(),
            scheme.to_uppercase(),
            mixed,
            format!(" {scheme}\n"),
        ] {
            let found = on_set(&element(&written));
            assert_eq!(found, Protection::Drm(system.clone()), "{written}");
            assert!(found.is_drm());
        }
        assert_eq!(system.to_string(), name);
    }
}

#[test]
fn the_generic_scheme_alone_is_drm() {
    let found = on_set(&element(COMMON));
    assert_eq!(
        found,
        Protection::Drm(DrmSystem::Other("common encryption".to_owned()))
    );
}

#[test]
fn a_named_system_outranks_the_generic_scheme_in_any_order() {
    let common = element(COMMON);
    let named = element(PLAYREADY);
    let expected = Protection::Drm(DrmSystem::PlayReady);
    assert_eq!(on_set(&format!("{common}{named}")), expected);
    assert_eq!(on_set(&format!("{named}{common}")), expected);
    // Of two with a name, the first.
    let both = format!("{common}{named}{}", element(WIDEVINE));
    assert_eq!(on_set(&both), expected);
}

#[test]
fn a_system_not_known_here_is_drm_named_by_its_scheme() {
    let scheme = "urn:uuid:5e629af5-38da-4063-8977-97ffbd9902d4";
    assert_eq!(
        on_set(&element(scheme)),
        Protection::Drm(DrmSystem::Other(scheme.to_owned()))
    );
    for broken in [
        "<ContentProtection/>",
        "<ContentProtection schemeIdUri=''/>",
    ] {
        assert!(on_set(broken).is_drm(), "{broken}");
    }
    assert!(on_set(&element(&"x".repeat(10_000))).is_drm());
    // Whatever prefix the namespace has.
    assert!(on_set("<d:ContentProtection xmlns:d='urn:mpeg:dash:schema:mpd:2011'/>").is_drm());
}

#[test]
fn a_manifest_without_content_protection_is_clear() {
    assert_eq!(on_set(""), Protection::Clear);
    assert!(!Protection::Clear.is_drm());
    // Only the element counts, not a mention of it.
    let mention = format!(
        "<!-- {} --><Label>ContentProtection</Label>",
        element(WIDEVINE)
    );
    assert_eq!(on_set(&mention), Protection::Clear);
}

#[test]
fn it_applies_from_every_level_to_all_below() {
    let protect = element(WIDEVINE);
    for text in [
        with(&protect, "", "", "", ""),
        with("", &protect, "", "", ""),
        with("", "", &protect, "", ""),
        with("", "", "", &protect, ""),
        with("", "", "", "", &protect),
    ] {
        let manifest = read(&text);
        let set = &manifest.periods[0].adaptation_sets[0];
        let expected = Protection::Drm(DrmSystem::Widevine);
        assert_eq!(set.representations[0].protection, expected, "{text}");
        assert_eq!(set.protection(), expected);
        assert_eq!(manifest.protection(), expected);
    }
}

#[test]
fn it_does_not_spread_to_what_stands_beside_it() {
    let manifest = read(include_str!("manifests/protected.mpd"));
    let sets = &manifest.periods[0].adaptation_sets;
    assert_eq!(sets[0].protection(), Protection::Drm(DrmSystem::Widevine));
    assert_eq!(sets[1].protection(), Protection::Clear);
    assert_eq!(sets[1].representations[0].protection, Protection::Clear);
    // Any protected part is told of the whole.
    assert_eq!(manifest.protection(), Protection::Drm(DrmSystem::Widevine));

    // One protected encoding among clear ones.
    let text = format!(
        "<MPD><Period><AdaptationSet>\
         <Representation id='a'><BaseURL>a</BaseURL></Representation>\
         <Representation id='b'><BaseURL>b</BaseURL>{}</Representation>\
         </AdaptationSet></Period></MPD>",
        element(FAIRPLAY)
    );
    let manifest = read(&text);
    let set = &manifest.periods[0].adaptation_sets[0];
    assert_eq!(set.representations[0].protection, Protection::Clear);
    assert!(set.representations[1].protection.is_drm());
    assert!(set.protection().is_drm());
}

#[test]
fn a_protected_set_without_encodings_still_counts() {
    let text = format!(
        "<MPD><Period><AdaptationSet>{}</AdaptationSet></Period></MPD>",
        element(WIDEVINE)
    );
    assert!(read(&text).protection().is_drm());
    let empty = format!("<MPD><Period>{}</Period></MPD>", element(WIDEVINE));
    assert!(read(&empty).protection().is_drm());
}

#[test]
fn nothing_a_drm_client_needs_is_in_the_result() {
    let text = include_str!("manifests/protected.mpd");
    let shown = format!("{:?}", read(text)).to_ascii_lowercase();
    for secret in ["zmls", "face", "pssh", "pro>", "kid"] {
        assert!(text.to_ascii_lowercase().contains(secret), "{secret}");
        assert!(!shown.contains(secret), "{secret} is in the result");
    }
}

#[test]
fn protection_is_told_even_when_the_manifest_is_refused() {
    let text = format!(
        "<MPD><Period xlink:href='https://ads.example/1'><AdaptationSet>{}\
         <SegmentTemplate timescale='0'/></AdaptationSet></Period></MPD>",
        element(WIDEVINE)
    );
    let address = Url::parse("https://media.example/").unwrap();
    assert!(parse(&text, &address).is_err());
    assert_eq!(protection(&text), Ok(Protection::Drm(DrmSystem::Widevine)));
    assert_eq!(protection("<html></html>"), Err(DashError::NotAManifest));
}

#[test]
fn a_refusal_says_whether_the_manifest_is_protected() {
    let address = Url::parse("https://media.example/").unwrap();
    let refused = |text: &str, limits: &Limits| {
        let refusal = parse_or_refusal(text, &address, limits).unwrap_err();
        // The same refusal as without the word on protection.
        assert_eq!(
            parse_with(text, &address, limits),
            Err(refusal.error.clone())
        );
        assert_eq!(refusal.to_string(), refusal.error.to_string());
        (refusal.error, refusal.protection)
    };
    let defaults = Limits::default();
    let drm = Protection::Drm(DrmSystem::Widevine);
    let many = |inside: &str| {
        let periods = "<Period/>".repeat(10_001);
        format!("<MPD>{periods}<Period>{inside}</Period></MPD>")
    };
    // Also what stands after the place that is refused.
    for (inside, protection) in [
        (element(WIDEVINE), &drm),
        (String::new(), &Protection::Clear),
    ] {
        let too_many = DashError::TooManyEntries { limit: 10_000 };
        let (error, told) = refused(&many(&inside), &defaults);
        assert_eq!((error, &told), (too_many, protection));
    }
    let text = many(&element(WIDEVINE));
    let tight = Limits {
        max_resolved_bytes: text.len() as u64 + 1_000,
        ..Limits::default()
    };
    let (error, told) = refused(&text, &tight);
    assert!(matches!(error, DashError::LinksTooLarge { .. }), "{error}");
    assert_eq!(told, drm);

    // Nobody knows what the rest of these would have said.
    let broken = format!("<MPD><Period>{}</Perio></MPD>", element(WIDEVINE));
    let few = Limits {
        max_elements: 10_002,
        ..Limits::default()
    };
    for (text, limits) in [(&broken, &defaults), (&text, &few)] {
        assert_eq!(refused(text, limits).1, Protection::Clear);
    }
}

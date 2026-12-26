//! Every limit, and every kind of answer that is none.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use std::time::Duration;

use allmedia_extract::{ExtractError, Extraction, Extractor, types::PlaylistEntry};
use allmedia_js::JsError;
use allmedia_scripts::{Failure, Fault, Limits, ScriptedExtractor};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};
use support::{cx, is_built_in, limits, registry, script, url};

/// Runs `source` for a link nobody serves.
async fn run(source: &str, limits: Limits) -> Result<Extraction, Failure> {
    let link = url("http://127.0.0.1:9/v");
    script(source, limits).run(&cx(), &link).await
}

async fn fault(source: &str, limits: Limits) -> Fault {
    match run(source, limits).await {
        Err(Failure::Script(fault)) => fault,
        other => panic!("{source}: {other:?}"),
    }
}

/// The fault of a script whose whole answer is `answer`.
async fn answered(answer: &str) -> String {
    let source = format!("function step(input) {{ return {answer}; }}");
    match fault(&source, limits()).await {
        fault @ (Fault::Answer(_) | Fault::Sandbox(JsError::Conversion(_))) => fault.to_string(),
        other => panic!("{answer}: {other:?}"),
    }
}

/// A media with one format, in which one field has another value.
fn media(place: &str, name: &str, value: &str) -> String {
    format!(
        "(function () {{
            var media = {{ id: '1', formats: [{{
                id: 'a', kind: 'muxed', ext: 'mp4', url: 'https://cdn.example/a' }}] }};
            {place}[{name:?}] = {value};
            return {{ media: media }};
        }})()"
    )
}

const FORMAT: &str = "media.formats[0]";

#[tokio::test]
async fn a_script_that_never_ends_is_stopped() {
    let limits = Limits {
        step_time: Duration::from_millis(200),
        ..limits()
    };
    for source in [
        "function step(input) { for (;;) {} }",
        // While it is loaded.
        "for (;;) {} function step(input) {}",
    ] {
        let fault = fault(source, limits).await;
        assert_eq!(fault, Fault::Sandbox(JsError::TimeLimit), "{source}");
    }
}

#[tokio::test]
async fn a_script_has_a_limit_on_memory() {
    let source = "function step(input) { for (var all = [];;) all.push('x' + all.length); }";
    let fault = fault(source, limits()).await;
    assert_eq!(fault, Fault::Sandbox(JsError::MemoryLimit));
}

const ASKS_FOR_EVER: &str = "function step(input) {
    return { request: { url: input.url }, state: (input.state || 0) + 1 };
}";

async fn one_page(body: impl Into<Vec<u8>>) -> PageServer {
    serve_pages_logged(vec![Page::new("/v", "text/plain", body)]).await
}

async fn fault_at(site: &PageServer, script: &ScriptedExtractor) -> Fault {
    let link = url(&format!("{}/v", site.base));
    match script.run(&cx(), &link).await {
        Err(Failure::Script(fault)) => fault,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_script_that_asks_for_ever_is_stopped() {
    let site = one_page("again").await;
    let asks = script(ASKS_FOR_EVER, limits());
    assert_eq!(fault_at(&site, &asks).await, Fault::TooManySteps(12));
    assert_eq!(site.requests_to("/v").len(), 11);
}

#[tokio::test]
async fn all_steps_together_have_a_limit_on_time() {
    // Takes the connection and never answers.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = url(&format!("http://{}/v", silent.local_addr().unwrap()));
    let total_time = Duration::from_millis(300);
    let limits = Limits {
        total_time,
        ..limits()
    };
    match script(ASKS_FOR_EVER, limits).run(&cx(), &link).await {
        Err(Failure::Script(fault)) => assert_eq!(fault, Fault::TooSlow(total_time)),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_reply_over_the_limit_is_refused_and_not_cut() {
    let limits = Limits {
        reply_bytes: 1000,
        steps: 2,
        ..limits()
    };
    let asks = script(ASKS_FOR_EVER, limits);
    let fits = one_page("x".repeat(1000)).await;
    assert_eq!(fault_at(&fits, &asks).await, Fault::TooManySteps(2));
    let too_long = one_page("x".repeat(1001)).await;
    let fault = fault_at(&too_long, &asks).await;
    assert!(matches!(fault, Fault::TooLarge(_, 1000)), "{fault}");
}

#[tokio::test]
async fn a_reply_as_large_as_allowed_fits_the_sandbox() {
    let most = limits().reply_bytes;
    // The worst case: every character takes two bytes inside.
    let mut body = "\u{416}".repeat(most / 2 - 1);
    body.push_str("ok");
    let site = one_page(body).await;
    let source = "function step(input) {
        if (!input.reply) return { request: { url: input.url } };
        var again = JSON.parse(JSON.stringify([input.reply.text]))[0];
        return { redirect: 'https://' + again.slice(-2) + '.example/' + again.length };
    }";
    let link = url(&format!("{}/v", site.base));
    let result = script(source, limits()).run(&cx(), &link).await;
    let expected = format!("https://ok.example/{}", most / 2 + 1);
    assert_eq!(result.unwrap(), Extraction::Redirect(url(&expected)));
}

#[tokio::test]
async fn state_request_and_answer_have_a_largest_size() {
    let source = |answer: &str| format!("function step(input) {{ return {answer}; }}");
    let limits = limits();
    let ask = "url: 'http://127.0.0.1:9/v'";
    for (answer, most) in [
        (
            format!("{{ request: {{ {ask} }}, state: 'x'.repeat(300000) }}"),
            limits.state_bytes,
        ),
        // Small things add up as well.
        (
            format!("{{ request: {{ {ask} }}, state: Array(40000).fill(0) }}"),
            limits.state_bytes,
        ),
        (
            format!("{{ request: {{ {ask}, method: 'POST', body: 'x'.repeat(70000) }} }}"),
            limits.request_bytes,
        ),
        (
            "{ request: { url: 'http://127.0.0.1:9/' + 'x'.repeat(70000) } }".into(),
            limits.request_bytes,
        ),
        (
            "{ redirect: 'x'.repeat(50 * 1000 * 1000) }".into(),
            limits.answer_bytes,
        ),
    ] {
        match fault(&source(&answer), limits).await {
            Fault::TooLarge(_, limit) => assert_eq!(limit, most, "{answer}"),
            other => panic!("{answer}: {other:?}"),
        }
    }
    // More than the sandbox holds.
    let huge = source("{ redirect: 'x'.repeat(100 * 1000 * 1000) }");
    let fault = fault(&huge, limits).await;
    assert_eq!(fault, Fault::Sandbox(JsError::MemoryLimit));
}

#[tokio::test]
async fn a_script_that_throws_is_told_with_its_words() {
    for (source, words) in [
        (
            "function step(input) { throw new Error('no\\nplayer'); }",
            "no player",
        ),
        (
            "function step(input) { return input.nothing.here; }",
            "TypeError",
        ),
        ("function step(input) { return step(input); }", "RangeError"),
        ("function step(input) {", "syntax error"),
        ("var other = 1;", "`step`"),
    ] {
        let text = fault(source, limits()).await.to_string();
        assert!(text.contains(words), "{source}: {text}");
        assert!(text.len() <= 300, "{text}");
    }
}

#[tokio::test]
async fn what_is_no_plain_value_is_no_answer() {
    for answer in [
        "function () {}",
        "{ media: function () {} }",
        "(function () { var a = {}; a.a = a; return a; })()",
        "{ request: { url: input.url }, state: function () {} }",
        "Promise.resolve({ redirect: 'https://a.example/' })",
        "{ redirect: '\\ud800' }",
        "undefined",
        "null",
        "1",
        "'media'",
        "[]",
        "{}",
        "{ media: null }",
        "{ media: {}, error: {} }",
        "{ redirect: 'https://a.example/', state: 1 }",
        "{ result: {} }",
        "{ media: [] }",
        "{ error: 'gone' }",
        "{ error: { kind: 'gone' } }",
        "{ error: { message: 'gone' } }",
        "{ redirect: 'file:///etc/hosts' }",
        "{ redirect: '/watch' }",
        "{ redirect: input.url }",
        "{ redirect: input.url + '#t=1' }",
        "{ redirect: input.url.replace('//', '//me:pass@') }",
    ] {
        answered(answer).await;
    }
}

#[tokio::test]
async fn a_wrong_value_is_named_with_its_place() {
    for (place, name, value, told) in [
        (FORMAT, "height", "NaN", "media.formats[0].height"),
        (FORMAT, "height", "Infinity", "media.formats[0].height"),
        (FORMAT, "height", "-1", "media.formats[0].height"),
        (FORMAT, "height", "719.5", "whole number"),
        (FORMAT, "height", "5e9", "media.formats[0].height"),
        (FORMAT, "height", "'720'", "media.formats[0].height"),
        (FORMAT, "heigth", "720", "media.formats[0].heigth"),
        (FORMAT, "fps", "NaN", "media.formats[0].fps"),
        (FORMAT, "filesize", "1e300", "media.formats[0].filesize"),
        (FORMAT, "url", "'file:///etc/hosts'", "http or https"),
        (FORMAT, "url", "'data:video/mp4,x'", "http or https"),
        (
            FORMAT,
            "url",
            "undefined",
            "media.formats[0].url is missing",
        ),
        (
            FORMAT,
            "kind",
            "'both'",
            "one of muxed, video_only, audio_only",
        ),
        (FORMAT, "protocol", "'rtmp'", "one of http, hls, dash"),
        (FORMAT, "ext", "'../sh'", "media.formats[0].ext"),
        (FORMAT, "id", "''", "media.formats[0].id"),
        (FORMAT, "id", "'x'.repeat(257)", "media.formats[0].id"),
        (
            FORMAT,
            "http_headers",
            "{ Range: 'bytes=0-1' }",
            "http_headers.Range",
        ),
        (
            FORMAT,
            "http_headers",
            "{ 'X-A': 'a\\r\\nB: c' }",
            "http_headers.X-A",
        ),
        (
            "media",
            "http_headers",
            "{ cookie: 'a=1' }",
            "http_headers.cookie",
        ),
        (
            "media",
            "http_headers",
            "{ 'X-A': '1', 'x-a': '2' }",
            "media.http_headers",
        ),
        ("media", "formats", "[]", "media.formats"),
        ("media", "formats", "{}", "media.formats"),
        (
            "media",
            "formats",
            "media.formats.concat(media.formats)",
            "twice",
        ),
        ("media", "id", "undefined", "media.id is missing"),
        ("media", "title", "7", "media.title"),
        ("media", "duration_ms", "1e12", "media.duration_ms"),
        ("media", "is_live", "1", "media.is_live"),
        (
            "media",
            "webpage_url",
            "'javascript:alert(1)'",
            "media.webpage_url",
        ),
        (
            "media",
            "thumbnails",
            "[{ url: 'file:///a' }]",
            "media.thumbnails[0].url",
        ),
        (
            "media",
            "subtitles",
            "[{ url: 'https://a.example/' }]",
            "media.subtitles[0]",
        ),
        ("media", "extractor", "'other'", "media.extractor"),
    ] {
        let text = answered(&media(place, name, value)).await;
        assert!(text.contains(told), "{name} = {value}: {text}");
    }
    for answer in [
        "{ playlist: { id: '1', entries: [] } }",
        "{ playlist: { id: '1', entries: [{ url: 'file:///a' }] } }",
        "{ playlist: { id: '1', entries: [{ url: 'https://a.example/', media: {} }] } }",
        "{ playlist: { id: '1', entries: [{}] } }",
        "{ file: { name: 'a.zip', url: 'file:///a' } }",
        "{ file: { url: 'https://a.example/' } }",
        "{ file: { name: 'a.zip', url: 'https://a.example/', size: 1.5 } }",
        "{ request: { url: input.url, method: 'PUT' } }",
        "{ request: { url: input.url, body: 'x' } }",
        "{ request: { url: 'file:///etc/hosts' } }",
        "{ request: { url: 'https://me:pass@127.0.0.1/' } }",
        "{ request: { url: input.url, headers: { Host: 'b.example' } } }",
        "{ request: { url: input.url, headers: { Cookie: 'a=1' } } }",
        "{ request: { url: input.url, headers: { 'a b': '1' } } }",
        "{ request: { url: input.url, timeout: 1 } }",
    ] {
        answered(answer).await;
    }
}

#[tokio::test]
async fn long_texts_are_cut() {
    let source = "function step(input) { return { media: {
        id: '1', title: ' ' + 'é'.repeat(9000), description: 'd'.repeat(20000),
        uploader: { name: 'n'.repeat(9000) },
        formats: [{ id: 'a', kind: 'audio_only', ext: 'M4A', url: 'https://cdn.example/a',
            acodec: 'c'.repeat(100), note: '' }]
    } }; }";
    let Ok(Extraction::Media(media)) = run(source, limits()).await else {
        panic!("no media");
    };
    assert_eq!(media.title, "é".repeat(500));
    assert_eq!(media.description.unwrap().len(), 10_000);
    assert_eq!(media.uploader.unwrap().name.len(), 500);
    let format = &media.formats[0];
    assert_eq!(format.acodec.as_ref().unwrap().len(), 64);
    assert_eq!((format.note.as_deref(), format.ext.as_str()), (None, "m4a"));
}

#[tokio::test]
async fn the_other_results_arrive() {
    let run = |answer: &str| {
        let source = format!("function step(input) {{ return {answer}; }}");
        async move { run(&source, limits()).await }
    };
    let file = "{ file: { name: 'a.zip', url: 'https://cdn.example/1', size: 7,
        http_headers: { Referer: 'https://a.example/' } } }";
    match run(file).await {
        Ok(Extraction::File(file)) => {
            assert_eq!((file.name.as_str(), file.size), ("a.zip", Some(7)));
            assert_eq!(file.http_headers["Referer"], "https://a.example/");
            assert_eq!(file.extractor, "site");
        }
        other => panic!("{other:?}"),
    }
    let one = "{ id: '1', formats: [{ id: 'a', kind: 'muxed', ext: 'mp4',
        url: 'https://cdn.example/a' }] }";
    let list = format!(
        "{{ playlist: {{ id: 'p', title: 'All', entries: [
            {{ url: 'https://a.example/2' }}, {{ media: {one} }}] }} }}"
    );
    match run(&list).await {
        Ok(Extraction::Playlist(list)) => {
            assert_eq!(
                (list.title.as_deref(), list.entries.len()),
                (Some("All"), 2)
            );
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_error_of_the_script_is_an_error_of_ours() {
    let error = |kind: &str| {
        let source = format!(
            "function step(input) {{
                return {{ error: {{ kind: '{kind}', message: 'why' }} }}; }}"
        );
        async move { run(&source, limits()).await.unwrap_err() }
    };
    use ExtractError as E;
    use Failure::Site;
    assert!(matches!(error("not_found").await, Site(E::NotFound)));
    assert!(matches!(error("private").await, Site(E::LoginRequired)));
    assert!(matches!(error("drm").await, Site(E::Drm)));
    assert!(matches!(error("geo").await, Site(E::GeoBlocked)));
    assert!(matches!(error("rate_limited").await, Site(E::RateLimited)));
    assert!(matches!(
        error("unsupported").await,
        Site(E::Unsupported(_))
    ));
    match error("changed").await {
        Failure::Script(fault) => assert_eq!(fault, Fault::Changed("why".into())),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn protected_media_is_reported_and_leaves_the_rest_of_a_list() {
    let run = |answer: String| async move {
        let source = format!("function step(input) {{ return {answer}; }}");
        run(&source, limits()).await
    };
    let list = |entries: &[&str]| {
        let entries = entries.join(", ");
        format!("{{ playlist: {{ id: 'p', entries: [{entries}] }} }}")
    };
    let free = media("media", "title", "'free'");
    let protected = media("media", "drm", "true");
    // Nothing of it is fetched, so a script need not name what there is.
    let bare = "{ media: { id: '2', drm: true } }";

    // Alone, or with others like it, it is the answer for the link.
    for answer in [&protected, bare, &list(&[&protected, bare])] {
        let result = run(answer.to_owned()).await;
        let is_drm = matches!(result, Err(Failure::Site(ExtractError::Drm)));
        assert!(is_drm, "{answer}: {result:?}");
    }
    let link = "{ url: 'https://a.example/2' }";
    let Ok(Extraction::Playlist(mixed)) = run(list(&[&free, &protected, bare, link])).await else {
        panic!("no list");
    };
    let marks: Vec<_> = mixed
        .entries
        .iter()
        .map(|entry| match entry {
            PlaylistEntry::Media(item) => Some(item.drm),
            PlaylistEntry::Url { .. } => None,
        })
        .collect();
    assert_eq!(marks, [Some(false), Some(true), Some(true), None]);

    // A mark is no way around the checks.
    let wrong = "{ media: { id: '2', drm: true, title: 7 } }";
    let result = run(list(&[&free, wrong])).await;
    assert!(matches!(result, Err(Failure::Script(_))), "{result:?}");
}

/// Through the registry, as an app does it.
#[tokio::test]
async fn whatever_a_script_does_wrong_the_built_in_extractor_answers() {
    let link = url("http://127.0.0.1:9/v");
    for source in [
        "function step(input) { throw new Error('x'); }",
        "function step(input) { for (var all = [];;) all.push('x' + all.length); }",
        "function step(input) { return function () {}; }",
        "function step(input) { return { redirect: 'file:///etc/hosts' }; }",
        "function step(input) { return { redirect: input.url }; }",
        "function step(input) { return { request: { url: 'https://b.example/' } }; }",
        "function step(input) { return { error: { kind: 'changed' } }; }",
        "function step(",
    ] {
        let result = registry(source).extract(&cx(), &link).await;
        assert!(is_built_in(&result), "{source}: {result:?}");
    }
    // Its other errors are answers.
    let source = "function step(input) { return { error: { kind: 'geo' } }; }";
    let result = registry(source).extract(&cx(), &link).await;
    assert!(
        matches!(result, Err(ExtractError::GeoBlocked)),
        "{result:?}"
    );
    // When it works, it goes first.
    let source = "function step(input) { return { file: {
        name: 'scripted', url: 'https://cdn.example/1' } }; }";
    let result = registry(source).extract(&cx(), &link).await;
    assert!(
        matches!(&result, Ok(Extraction::File(file)) if file.name == "scripted"),
        "{result:?}"
    );
}

/// A script for short links, on the day the site shows a page of its own in
/// place of the redirect. The link has what a user's link can have.
#[tokio::test]
async fn a_short_link_that_leads_nowhere_goes_to_the_built_in_extractor() {
    let site = one_page("sign in").await;
    let source = "function step(input) {
        if (!input.reply) return { request: { url: input.url } };
        return { redirect: input.reply.url };
    }";
    let mut link = url(&format!("{}/v#t=1", site.base));
    link.set_username("me").unwrap();
    let result = registry(source).extract(&cx(), &link).await;
    assert!(is_built_in(&result), "{result:?}");
    assert_eq!(site.requests_to("/v").len(), 1);
}

#[tokio::test]
async fn nothing_is_started_while_too_many_others_can_not_be_stopped() {
    let none = Limits {
        runaway_threads: 0,
        ..limits()
    };
    let source = "function step(input) { return { redirect: 'https://a.example/' }; }";
    assert_eq!(fault(source, none).await, Fault::Busy);
}

/// On a runtime with a single thread: a script that is stuck does not hold it.
#[test]
fn a_script_that_is_stuck_does_not_stop_others() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let stuck = script(
            "function step(input) { for (;;) {} }",
            Limits {
                step_time: Duration::from_secs(60),
                total_time: Duration::from_secs(120),
                ..limits()
            },
        );
        let quick = script(
            "function step(input) { return { redirect: 'https://a.example/' }; }",
            limits(),
        );
        let (cx, link) = (cx(), url("http://127.0.0.1:9/v"));
        tokio::select! {
            biased;
            result = stuck.extract(&cx, &link) => panic!("{result:?}"),
            result = quick.run(&cx, &link) => assert!(result.is_ok(), "{result:?}"),
        }
    });
    // Without waiting for the thread that is stuck. It ends with the tests.
    runtime.shutdown_background();
}

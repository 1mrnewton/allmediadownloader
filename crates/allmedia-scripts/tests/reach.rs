//! What a script can reach, and what it never gets to see.

#![allow(clippy::unwrap_used, unreachable_pub)]

mod support;

use std::sync::{Arc, Mutex};

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url};
use allmedia_net::{Net, NetConfig, RetryPolicy};
use allmedia_scripts::{Failure, Fault, extractors, with_scripts};
use allmedia_testkit::{Page, PageServer, serve_pages_logged};
use serde_json::json;
use support::{app, builtin, cx, is_built_in, limits, open, payload, registry, script, url};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Asks for `link` and gives back all it is told, as the description.
fn tells_all(link: &str) -> String {
    format!(
        "var link = {link:?};
        function step(input) {{
            if (!input.reply) {{
                return {{ request: {{ url: link, headers: {{ 'X-Own': '1' }} }},
                    state: JSON.stringify(input) }};
            }}
            return {{ media: {{
                id: '1', description: input.state + JSON.stringify(input),
                formats: [{{ id: 'a', kind: 'muxed', ext: 'mp4', url: 'https://cdn.example/a' }}]
            }} }};
        }}"
    )
}

async fn told(source: &str, link: &Url, headers: &[(&str, &str)]) -> String {
    let headers: Vec<_> = headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    let cx = cx().with_link_headers(link, &headers);
    match script(source, limits()).run(&cx, link).await {
        Ok(Extraction::Media(media)) => media.description.unwrap(),
        other => panic!("{other:?}"),
    }
}

/// The same server under a name no file lists.
fn elsewhere(site: &PageServer, path: &str) -> String {
    format!("{}{path}", site.base.replace("127.0.0.1", "localhost"))
}

#[tokio::test]
async fn a_host_that_is_not_listed_is_never_asked() {
    let other = serve_pages_logged(vec![Page::new("/api", "text/plain", "secret")]).await;
    let link = url("http://127.0.0.1:9/v");
    let to = elsewhere(&other, "/api");
    // It can be reached: only the list is in the way.
    cx().get(&url(&to), &[]).await.unwrap();
    assert_eq!(other.requests_to("/api").len(), 1);

    let source = tells_all(&to);
    match script(&source, limits()).run(&cx(), &link).await {
        Err(Failure::Script(fault)) => assert_eq!(fault, Fault::NotAllowed(to)),
        other => panic!("{other:?}"),
    }
    let result = registry(&source).extract(&cx(), &link).await;
    assert!(is_built_in(&result), "{result:?}");
    assert_eq!(other.request_log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_reply_from_a_host_that_is_not_listed_is_not_handed_over() {
    let other = serve_pages_logged(vec![Page::new("/api", "text/plain", "secret")]).await;
    let to = elsewhere(&other, "/api");
    let site = serve_pages_logged(vec![
        Page::redirect("/away", &to),
        Page::redirect("/here", "/v"),
        Page::new("/v", "text/plain", "hello"),
    ])
    .await;
    let link = url(&format!("{}/v", site.base));

    let away = tells_all(&format!("{}/away", site.base));
    match script(&away, limits()).run(&cx(), &link).await {
        Err(Failure::Script(fault)) => assert_eq!(fault, Fault::NotAllowed(to)),
        other => panic!("{other:?}"),
    }
    // Redirected on its own host, it is told where that led.
    let here = tells_all(&format!("{}/here", site.base));
    let text = told(&here, &link, &[]).await;
    assert!(text.contains(&format!("\"url\":\"{link}\"")), "{text}");
    assert!(text.contains("\"text\":\"hello\""), "{text}");
}

#[tokio::test]
async fn a_script_sees_no_credentials_and_the_site_gets_them_all_the_same() {
    let site = serve_pages_logged(vec![
        Page::new("/v", "text/plain", "hello")
            .with_header("Set-Cookie", "sid=t0psecret; Path=/")
            .with_header("Set-Cookie", "other=t0psecret")
            .with_header("Cookie", "sid=t0psecret")
            .with_header("Authorization", "Bearer t0psecret")
            .with_header("WWW-Authenticate", "Basic realm=t0psecret")
            .with_header("Proxy-Authorization", "Basic t0psecret")
            .with_header("X-Visible", "one")
            .with_header("X-Visible", "two"),
    ])
    .await;
    let mut link = url(&format!("{}/v", site.base));
    let source = tells_all(link.as_str());
    link.set_username("me").unwrap();
    link.set_password(Some("t0psecret")).unwrap();
    let headers = [
        ("Cookie", "sid=t0psecret"),
        ("Authorization", "Bearer t0psecret"),
    ];
    let text = told(&source, &link, &headers).await;
    assert!(text.contains(r#""x-visible":"one, two""#), "{text}");
    assert!(text.contains(r#""status":200"#), "{text}");
    assert!(!text.contains("t0psecret"), "{text}");
    let lower = text.to_lowercase();
    assert!(
        !lower.contains("cookie") && !lower.contains("authori"),
        "{text}"
    );

    let asked = &site.requests_to("/v")[0];
    assert_eq!(asked.header("cookie"), Some("sid=t0psecret"));
    assert_eq!(asked.header("authorization"), Some("Bearer t0psecret"));
    assert_eq!(asked.header("x-own"), Some("1"));
}

#[tokio::test]
async fn a_refusal_of_the_site_is_a_reply_and_no_connection_is_an_error() {
    let gone = Page::new("/v", "application/json", r#"{"why":"gone"}"#).with_status(410);
    let site = serve_pages_logged(vec![gone]).await;
    let link = url(&format!("{}/v", site.base));
    let text = told(&tells_all(link.as_str()), &link, &[]).await;
    assert!(text.contains(r#""status":410"#), "{text}");
    assert!(text.contains("gone"), "{text}");

    // A port that was free a moment ago.
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = url(&format!("http://{}/v", free.local_addr().unwrap()));
    drop(free);
    let result = script(&tells_all(link.as_str()), limits())
        .run(&cx(), &link)
        .await;
    let is_net = matches!(result, Err(Failure::Site(ExtractError::Net(_))));
    assert!(is_net, "{result:?}");
}

/// Nothing leaves this machine: the way out is a proxy that is not there.
#[tokio::test]
async fn an_api_that_gives_no_reply_leaves_the_link_to_the_built_in_extractor() {
    let free = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = url(&format!("http://{}", free.local_addr().unwrap()));
    drop(free);
    let net = Net::new(&NetConfig {
        proxy: Some(proxy),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    });
    let cx = ExtractCx::new(net.unwrap());

    let mut payload = payload(&tells_all("https://api.site.example/v?key=k3y"));
    payload["scripts"][0]["links"] = json!(["site.example"]);
    payload["scripts"][0]["requests"] = json!(["site.example"]);
    let (scripts, builtin) = (open(&payload), builtin("site.example"));
    let alone = extractors(&scripts, app(), &builtin, limits()).remove(0);
    let registry = with_scripts(&scripts, app(), &builtin, limits());

    let link = url("https://site.example/v");
    match alone.run(&cx, &link).await {
        Err(Failure::Script(fault @ Fault::NoReply(_))) => {
            assert!(!fault.to_string().contains("k3y"), "{fault}");
        }
        other => panic!("{other:?}"),
    }
    let result = registry.extract(&cx, &link).await;
    assert!(is_built_in(&result), "{result:?}");

    // For a link to that host it is the site that can't be reached.
    let link = url("https://api.site.example/v");
    let result = registry.extract(&cx, &link).await;
    assert!(matches!(result, Err(ExtractError::Net(_))), "{result:?}");
}

/// A proxy that writes down who is asked for, and lets nobody through.
async fn closed_proxy() -> (ExtractCx, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = url(&format!("http://{}", listener.local_addr().unwrap()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                match socket.read_u8().await {
                    Ok(byte) => head.push(byte),
                    Err(_) => break,
                }
            }
            let head = String::from_utf8(head).unwrap();
            let line = head.lines().next().unwrap_or_default();
            log.lock().unwrap().push(line.to_owned());
            let refusal = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n";
            let _ = socket.write_all(refusal).await;
        }
    });
    let net = Net::new(&NetConfig {
        proxy: Some(proxy),
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    });
    (ExtractCx::new(net.unwrap()), asked)
}

/// The script gets the link over https and asks for nothing else. If the site
/// can't be reached that way, the built-in extractor gets the link as it was.
#[tokio::test]
async fn an_http_link_is_asked_over_https() {
    let (cx, asked) = closed_proxy().await;
    let mut payload = payload("function step(i) { return { request: { url: i.url } }; }");
    payload["scripts"][0]["links"] = json!(["site.example"]);
    payload["scripts"][0]["requests"] = json!(["site.example"]);
    let (scripts, builtin) = (open(&payload), builtin("site.example"));
    let alone = extractors(&scripts, app(), &builtin, limits()).remove(0);
    let registry = with_scripts(&scripts, app(), &builtin, limits());

    let link = url("http://site.example/v");
    let result = alone.run(&cx, &link).await;
    let is_no_reply = matches!(result, Err(Failure::Script(Fault::NoReply(_))));
    assert!(is_no_reply, "{result:?}");
    match registry.extract(&cx, &link).await {
        Ok(Extraction::File(file)) => assert_eq!(file.url, link),
        other => panic!("{other:?}"),
    }
    let asked = std::mem::take(&mut *asked.lock().unwrap());
    let connect = "CONNECT site.example:443 HTTP/1.1";
    assert_eq!(asked, [connect, connect]);

    // For an https link, that is the answer.
    let result = registry.extract(&cx, &url("https://site.example/v")).await;
    assert!(matches!(result, Err(ExtractError::Net(_))), "{result:?}");
}

/// It would come back to the script as the link it was given.
#[tokio::test]
async fn a_redirect_from_https_to_http_is_no_way_out() {
    let links = ["http://site.example/v", "https://site.example/v"];
    for to in ["i.url", "'http://site.example/v'"] {
        let mut payload = payload(&format!(
            "function step(i) {{ return {{ redirect: {to} }}; }}"
        ));
        payload["scripts"][0]["links"] = json!(["site.example"]);
        let builtin = builtin("site.example");
        let registry = with_scripts(&open(&payload), app(), &builtin, limits());
        for link in links {
            let result = registry.extract(&cx(), &url(link)).await;
            assert!(is_built_in(&result), "{link} to {to}: {result:?}");
        }
    }
}

/// No globals, no functions of ours: a step knows its input and nothing else.
#[tokio::test]
async fn nothing_is_left_from_one_step_to_the_next_but_the_state() {
    let site = serve_pages_logged(vec![Page::new("/v", "text/plain", "hello")]).await;
    let link = url(&format!("{}/v", site.base));
    let source = "var calls = 0;
        function step(input) {
            calls += 1;
            var names = Object.getOwnPropertyNames(input).join();
            if (!input.reply) return { request: { url: input.url }, state: [calls, names, null] };
            var ours = ['fetch', 'require', 'console', 'process', 'setTimeout'].filter(
                function (name) { return name in globalThis; });
            return { redirect: 'https://a.example/?' + [input.v, calls, ours.length, names]
                .concat(input.state).join() };
        }";
    let result = script(source, limits()).run(&cx(), &link).await.unwrap();
    let expected = "https://a.example/?1,1,0,v,url,state,reply,1,v,url,state,";
    assert_eq!(result, Extraction::Redirect(url(expected)));
}

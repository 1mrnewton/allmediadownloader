//! One step of a script in the sandbox, and the requests in between.

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Url};
use allmedia_js::{JsError, Limits as SandboxLimits, Sandbox, Value};
use allmedia_net::{
    NetResponse, decode_text,
    header::{CONTENT_TYPE, HeaderMap},
    shown,
};

use crate::{
    Failure, Fault, ScriptedExtractor,
    answer::{Answer, Asked, Request},
    hosts,
};

/// The function a script defines.
pub(crate) const ENTRY: &str = "step";

/// The version of the contract, `v` of every input.
const VERSION: f64 = 1.0;

pub(crate) fn sandbox_limits(limits: &crate::Limits) -> SandboxLimits {
    SandboxLimits {
        memory_bytes: limits.memory_bytes,
        time_per_call: limits.step_time,
        ..SandboxLimits::default()
    }
}

impl ScriptedExtractor {
    /// Runs the script for `url`, without the built-in extractor behind it.
    /// For trying out a script; [`extract`](allmedia_extract::Extractor::extract)
    /// is this and what comes after a [`Fault`].
    pub async fn run(&self, cx: &ExtractCx, url: &Url) -> Result<Extraction, Failure> {
        // A login in the link is the user's. The script does not get it, and
        // so nothing it makes of the link has it. It asks over `https` only,
        // so that is what it gets as well.
        let link = hosts::over_https(&without_login(url));
        let changed = link.scheme() != url.scheme();
        let send =
            |request| -> BoxFuture<'_, _> { Box::pin(self.send(cx, &link, changed, request)) };
        let most = self.limits.total_time;
        match tokio::time::timeout(most, self.steps(&link, send)).await {
            Ok(result) => result,
            Err(_) => Err(Fault::TooSlow(most).into()),
        }
    }

    /// `send` makes a request that is allowed.
    async fn steps<'a>(
        &self,
        link: &Url,
        send: impl Fn(Request) -> BoxFuture<'a, Result<Value, Failure>>,
    ) -> Result<Extraction, Failure> {
        let asked = Asked {
            extractor: self.id,
            link,
        };
        let mut state = Value::Null;
        let mut reply = None;
        for step in 1..=self.limits.steps {
            let answer = self.step(input(link, state, reply)).await?;
            let request = match Answer::read(asked, answer, &self.limits)? {
                Answer::Done(result) => return Ok(result),
                Answer::Ask(request, next) => {
                    state = next;
                    request
                }
            };
            // Nobody would read the reply.
            if step == self.limits.steps {
                break;
            }
            self.may_ask(link, &request.url)?;
            reply = Some(send(request).await?);
        }
        Err(Fault::TooManySteps(self.limits.steps).into())
    }

    /// Calls the script once, on a thread where that holds up nothing else.
    ///
    /// Every step has a sandbox of its own. So nothing is kept between steps
    /// but the state, and none is held while a request is on its way.
    async fn step(&self, input: Value) -> Result<Value, Fault> {
        if Sandbox::runaway_threads() >= self.limits.runaway_threads {
            return Err(Fault::Busy);
        }
        let limits = sandbox_limits(&self.limits);
        let script = self.script.clone();
        let call = move || {
            let mut sandbox = Sandbox::new(limits)?;
            sandbox.run(&script.source)?;
            sandbox.call(ENTRY, &[input])
        };
        match tokio::task::spawn_blocking(call).await {
            Ok(answer) => answer.map_err(Fault::Sandbox),
            // It panicked, or the runtime is shutting down.
            Err(_) => Err(Fault::Sandbox(JsError::Poisoned)),
        }
    }

    fn may_ask(&self, link: &Url, url: &Url) -> Result<(), Fault> {
        match hosts::may_ask(&self.script.requests, link, url) {
            true => Ok(()),
            false => Err(Fault::NotAllowed(shown(url))),
        }
    }

    /// Makes a request for the script. Returns the `reply` it gets, whatever
    /// its status. `changed`: the user's link was not `https`, as `link` is.
    async fn send(
        &self,
        cx: &ExtractCx,
        link: &Url,
        changed: bool,
        request: Request,
    ) -> Result<Value, Failure> {
        let Request { url, headers, body } = request;
        // The site is out of reach, or only a host the script names: one that
        // is mistyped or gone, and that the built-in extractor may not need.
        // Nor is it the site's answer if only our `https` found nobody.
        let is_the_site = url.host() == link.host() && !changed;
        let no_reply = |error: ExtractError| match is_the_site {
            true => Failure::Site(error),
            false => Fault::NoReply(error.to_string()).into(),
        };
        let headers: Vec<_> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let reply = match body {
            None => cx.get_any(&url, &headers).await,
            Some(body) => cx.post_any(&url, &headers, body).await,
        };
        let reply = reply.map_err(no_reply)?;
        // The client follows redirects and tells only where they ended.
        self.may_ask(link, reply.url())?;
        self.read(reply, no_reply).await
    }

    async fn read(
        &self,
        mut reply: NetResponse,
        no_reply: impl Fn(ExtractError) -> Failure,
    ) -> Result<Value, Failure> {
        let status = f64::from(reply.status().as_u16());
        let url = without_login(reply.url());
        let headers = visible(reply.headers());
        let content_type = reply.headers().get(CONTENT_TYPE).cloned();
        let most = self.limits.reply_bytes;
        let too_large = || Failure::from(Fault::TooLarge("a reply to the script", most));
        let mut body = Vec::new();
        loop {
            let chunk = reply.chunk().await.map_err(|e| no_reply(e.into()))?;
            let Some(chunk) = chunk else { break };
            if body.len() + chunk.len() > most {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        // Text in another encoding can get longer.
        let text = decode_text(body, content_type.as_ref());
        Ok(object([
            ("status", Value::Number(status)),
            ("url", Value::String(url.into())),
            ("headers", headers),
            ("text", Value::String(text)),
        ]))
    }
}

fn input(link: &Url, state: Value, reply: Option<Value>) -> Value {
    let mut fields = vec![
        ("v", Value::Number(VERSION)),
        ("url", Value::String(link.as_str().to_owned())),
        ("state", state),
    ];
    fields.extend(reply.map(|reply| ("reply", reply)));
    object(fields)
}

fn object<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> Value {
    let owned = |(name, value): (&str, Value)| (name.to_owned(), value);
    Value::Object(fields.into_iter().map(owned).collect())
}

pub(crate) fn without_login(url: &Url) -> Url {
    let mut url = url.clone();
    // These fail only for links that can't have one.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url
}

/// The headers of a reply a script gets to see: all but those that set or name
/// a credential. Several with one name are put together with a comma, as HTTP
/// has it.
fn visible(headers: &HeaderMap) -> Value {
    let secret = |name: &str| {
        ["cookie", "authoriz", "authentic"]
            .iter()
            .any(|part| name.contains(part))
    };
    let names = headers.keys().filter(|name| !secret(name.as_str()));
    object(names.map(|name| {
        let values: Vec<_> = headers
            .get_all(name)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()))
            .collect();
        (name.as_str(), Value::String(values.join(", ")))
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use allmedia_extract::Registry;
    use allmedia_signed::{Kind, SigningKey};
    use serde_json::json;

    use super::*;
    use crate::{Limits, Scripts, extractors};

    /// The first block of JavaScript in the README, for `site.example`.
    fn readme_script() -> ScriptedExtractor {
        let readme = include_str!("../README.md");
        let (_, rest) = readme.split_once("```js\n").unwrap();
        let payload = json!({"scripts": [{
            "id": "generic",
            "links": ["site.example"],
            "requests": ["site.example"],
            "source": rest.split_once("```").unwrap().0,
        }]});
        // A test key: it exists for the length of one test.
        let key = SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap();
        let file = key.sign(Kind::Scripts, 1, payload.to_string().as_bytes());
        let scripts = Scripts::open(&file.unwrap(), &[key.public()], 1).unwrap();
        let app = "0.1.0".parse().unwrap();
        extractors(&scripts, app, &Registry::builtin(), Limits::default()).remove(0)
    }

    /// The site as it is over `https`, which no test server can be: the client
    /// trusts no certificate of ours. All else is as in `run`.
    async fn ask(link: &str) -> (Extraction, Vec<String>) {
        let asked = Mutex::new(Vec::new());
        let send = |request: Request| -> BoxFuture<'_, _> {
            let url = request.url.to_string();
            let text = match (url.as_str(), &request.body) {
                ("https://site.example/watch/42", None) => {
                    r#"<div data-video="42" data-key="k3y"></div>"#.to_owned()
                }
                ("https://site.example/api/streams", Some(_)) => json!({
                    "title": "A walk in Accra", "by": "Ama", "seconds": 90,
                    "streams": [{"src": "https://cdn.example/42.mp4", "width": 640,
                        "height": 360, "kbps": 500}],
                })
                .to_string(),
                other => panic!("{other:?}"),
            };
            let reply = object([
                ("status", Value::Number(200.0)),
                ("url", Value::String(url.clone())),
                ("headers", object([])),
                ("text", Value::String(text)),
            ]);
            asked.lock().unwrap().push(url);
            Box::pin(async { Ok(reply) })
        };
        let link = hosts::over_https(&Url::parse(link).unwrap());
        let result = readme_script().steps(&link, send).await.unwrap();
        (result, asked.into_inner().unwrap())
    }

    #[tokio::test]
    async fn the_script_of_the_readme_answers_for_an_http_link_as_for_the_https_one() {
        let (plain, asked) = ask("http://site.example/watch/42").await;
        let Extraction::Media(media) = &plain else {
            panic!("{plain:?}");
        };
        assert_eq!(media.title, "A walk in Accra");
        assert_eq!(asked.len(), 2);
        assert_eq!((plain, asked), ask("https://site.example/watch/42").await);
    }
}

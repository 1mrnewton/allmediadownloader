//! One step of a script in the sandbox, and the requests in between.

use allmedia_extract::{ExtractCx, ExtractError, Extraction, Url};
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
        let most = self.limits.total_time;
        match tokio::time::timeout(most, self.steps(cx, url)).await {
            Ok(result) => result,
            Err(_) => Err(Fault::TooSlow(most).into()),
        }
    }

    async fn steps(&self, cx: &ExtractCx, url: &Url) -> Result<Extraction, Failure> {
        // A login in the link is the user's. The script does not get it, and
        // so nothing it makes of the link has it.
        let link = without_login(url);
        let asked = Asked {
            extractor: self.id,
            link: &link,
        };
        let mut state = Value::Null;
        let mut reply = None;
        for step in 1..=self.limits.steps {
            let answer = self.step(input(&link, state, reply)).await?;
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
            reply = Some(self.send(cx, &link, request).await?);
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

    /// Makes a request for the script. Returns the `reply` it gets, whatever
    /// its status.
    async fn send(&self, cx: &ExtractCx, link: &Url, request: Request) -> Result<Value, Failure> {
        let may_ask = |url: &Url| match hosts::may_ask(&self.script.requests, link, url) {
            true => Ok(()),
            false => Err(Fault::NotAllowed(shown(url))),
        };
        let Request { url, headers, body } = request;
        may_ask(&url)?;
        // The site is out of reach, or only a host the script names: one that
        // is mistyped or gone, and that the built-in extractor may not need.
        let is_the_site = url.host() == link.host();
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
        may_ask(reply.url())?;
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

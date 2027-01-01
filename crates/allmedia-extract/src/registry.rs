use std::{fmt, sync::Arc};

use allmedia_net::shown;
use tracing::debug;
use url::Url;

use crate::{Embed, ExtractCx, ExtractError, Extraction, Extractor};

/// How many times one link may be handed between extractors.
const MAX_REDIRECTS: usize = 5;

/// The set of extractors, and the routing from a link to one of them.
///
/// Site extractors are tried in the order they were added; the fallback
/// (usually [`crate::Generic`]) only if none matches.
#[derive(Clone, Default)]
pub struct Registry {
    extractors: Vec<Arc<dyn Extractor>>,
    fallback: Option<Arc<dyn Extractor>>,
}

impl fmt::Debug for Registry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field(
                "extractors",
                &self.extractors.iter().map(|e| e.id()).collect::<Vec<_>>(),
            )
            .field("fallback", &self.fallback.as_ref().map(|e| e.id()))
            .finish()
    }
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every extractor in this crate, with [`crate::Generic`] as the fallback.
    pub fn builtin() -> Self {
        let mut r = Self::new();
        r.set_fallback(crate::Generic);
        r
    }

    pub fn add(&mut self, extractor: impl Extractor + 'static) -> &mut Self {
        self.extractors.push(Arc::new(extractor));
        self
    }

    /// Adds an extractor that is tried before all others so far, such as a
    /// newer one for a site that has one already.
    pub fn add_first(&mut self, extractor: impl Extractor + 'static) -> &mut Self {
        self.extractors.insert(0, Arc::new(extractor));
        self
    }

    pub fn set_fallback(&mut self, extractor: impl Extractor + 'static) -> &mut Self {
        self.fallback = Some(Arc::new(extractor));
        self
    }

    /// The site extractor for `url`, ignoring the fallback.
    pub fn site_for(&self, url: &Url) -> Option<&dyn Extractor> {
        self.extractors
            .iter()
            .find(|e| e.matches(url))
            .map(|e| e.as_ref())
    }

    /// The extractor that would handle `url`, fallback included.
    pub fn find(&self, url: &Url) -> Option<&dyn Extractor> {
        self.site_for(url).or_else(|| {
            self.fallback
                .as_deref()
                .filter(|fallback| fallback.matches(url))
        })
    }

    /// Ids of every extractor, fallback last.
    pub fn ids(&self) -> Vec<&'static str> {
        self.extractors
            .iter()
            .chain(self.fallback.iter())
            .map(|e| e.id())
            .collect()
    }

    /// Extracts `url`, following [`Extraction::Redirect`]s to other extractors,
    /// and [`Extraction::Embed`]s: what was left out on the way is told with
    /// what is found in the end. If that is nothing, and one of those left out
    /// is protected, that is the reason.
    ///
    /// Where the last of them has no answer, the error names `url` and not
    /// only the address it led to: see [`ExtractError::Elsewhere`].
    pub async fn extract(&self, cx: &ExtractCx, url: &Url) -> Result<Extraction, ExtractError> {
        let explain = |error: ExtractError, at: &Url| match at == url {
            true => error,
            false => error.led_from(url, at),
        };
        let mut current = url.clone();
        let mut seen = vec![current.clone()];
        let mut embed: Option<Embed> = None;
        for _ in 0..=MAX_REDIRECTS {
            let extractor = self
                .find(&current)
                .ok_or_else(|| explain(ExtractError::Unsupported(current.clone()), &current))?;
            debug!(extractor = extractor.id(), url = %shown(&current), "extracting");
            let answer = extractor.extract(cx, &current).await;
            let next = match answer {
                Ok(Extraction::Redirect(next)) => next,
                Ok(Extraction::Embed(inner)) => {
                    let next = inner.url().clone();
                    embed = Some(match embed.take() {
                        Some(outer) => inner.inside(outer),
                        None => *inner,
                    });
                    next
                }
                Ok(mut done) => {
                    if let Some(embed) = embed {
                        embed.tell(&mut done);
                    }
                    return Ok(done);
                }
                Err(ExtractError::NoMedia(_))
                    if embed.as_ref().is_some_and(Embed::has_protected) =>
                {
                    return Err(ExtractError::Drm);
                }
                Err(error) => return Err(explain(error, &current)),
            };
            if seen.contains(&next) {
                return Err(ExtractError::RedirectLoop(next));
            }
            seen.push(next.clone());
            current = next;
        }
        Err(ExtractError::RedirectLoop(current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoxFuture;
    use allmedia_net::{Net, NetConfig};
    use allmedia_types::Playlist;

    /// Matches one host; redirects to `to` or returns an empty playlist.
    struct Fake {
        id: &'static str,
        host: &'static str,
        to: Option<&'static str>,
    }

    impl Extractor for Fake {
        fn id(&self) -> &'static str {
            self.id
        }
        fn matches(&self, url: &Url) -> bool {
            url.host_str() == Some(self.host)
        }
        fn extract<'a>(
            &'a self,
            _: &'a ExtractCx,
            url: &'a Url,
        ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
            Box::pin(async move {
                Ok(match self.to {
                    Some(to) => Extraction::Redirect(Url::parse(to).expect("url")),
                    None => Extraction::Playlist(Playlist {
                        extractor: self.id.into(),
                        id: "p".into(),
                        title: None,
                        webpage_url: url.clone(),
                        entries: vec![],
                        left_out: vec![],
                    }),
                })
            })
        }
    }

    fn cx() -> ExtractCx {
        ExtractCx::new(Net::new(&NetConfig::default()).expect("net"))
    }

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[tokio::test]
    async fn follows_redirects_and_stops_loops() {
        let mut r = Registry::new();
        r.add(Fake {
            id: "short",
            host: "s.example",
            to: Some("https://site.example/v/1"),
        })
        .add(Fake {
            id: "site",
            host: "site.example",
            to: None,
        })
        .add(Fake {
            id: "a",
            host: "a.example",
            to: Some("https://b.example/"),
        })
        .add(Fake {
            id: "b",
            host: "b.example",
            to: Some("https://a.example/"),
        });

        match r.extract(&cx(), &url("https://s.example/x")).await {
            Ok(Extraction::Playlist(p)) => assert_eq!(p.extractor, "site"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(
            r.extract(&cx(), &url("https://a.example/")).await,
            Err(ExtractError::RedirectLoop(_))
        ));
        assert!(matches!(
            r.extract(&cx(), &url("https://nope.example/")).await,
            Err(ExtractError::Unsupported(_))
        ));
    }

    #[test]
    fn extractors_are_asked_in_order_and_the_fallback_last() {
        let mut r = Registry::new();
        r.set_fallback(Fake {
            id: "fallback",
            host: "site.example",
            to: None,
        });
        r.add(Fake {
            id: "site",
            host: "site.example",
            to: None,
        });
        assert_eq!(
            r.find(&url("https://site.example/")).map(|e| e.id()),
            Some("site")
        );
        assert_eq!(r.ids(), ["site", "fallback"]);
        r.add_first(Fake {
            id: "newer",
            host: "site.example",
            to: None,
        });
        assert_eq!(r.ids(), ["newer", "site", "fallback"]);
        let first = r.find(&url("https://site.example/")).map(|e| e.id());
        assert_eq!(first, Some("newer"));
    }
}

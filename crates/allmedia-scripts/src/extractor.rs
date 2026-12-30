use std::sync::Arc;

use allmedia_extract::{BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Registry, Url};
use allmedia_net::shown;
use allmedia_patches::Version;
use tracing::{debug, warn};

use crate::{Failure, Limits, Scripts, hosts, payload::Script};

/// A site extractor whose work is done by a signed script, with the built-in
/// one behind it.
#[derive(Debug, Clone)]
pub struct ScriptedExtractor {
    pub(crate) id: &'static str,
    pub(crate) script: Arc<Script>,
    pub(crate) limits: Limits,
    /// Of the file it is from.
    serial: u64,
    /// What there is without any script.
    builtin: Registry,
}

/// The extractors a file has for this version of the app, to be put in front
/// of those in `builtin`. None, if the file is for other versions.
///
/// They are in the order of the built-in ones they stand in for, which is the
/// order to ask them in: where two take the same link, the first gets it. So
/// the one for the fallback comes last, wherever the file has it.
///
/// A script stands in for a built-in extractor and has its id. One with an id
/// that `builtin` does not have is left out: it is for an app that knows the
/// site. The id of the fallback (`generic`) is for sites without an extractor
/// of their own.
///
/// `builtin` is always the registry without scripts, also when a newer file
/// replaces one in use. [`with_scripts`] does the rest as well.
pub fn extractors(
    scripts: &Scripts,
    app: Version,
    builtin: &Registry,
    limits: Limits,
) -> Vec<ScriptedExtractor> {
    let serial = scripts.serial();
    if !scripts.payload().is_for(app) {
        debug!(serial, "the scripts are for other versions of the app");
        return Vec::new();
    }
    let ids = builtin.ids();
    let known = |script: &Arc<Script>| {
        let id = ids.iter().copied().find(|id| *id == script.id);
        if id.is_none() {
            warn!(serial, id = script.id, "a script for an unknown extractor");
        }
        Some(ScriptedExtractor {
            id: id?,
            script: script.clone(),
            limits,
            serial,
            builtin: builtin.clone(),
        })
    };
    let known = scripts.payload().scripts().iter().filter_map(known);
    let mut known: Vec<_> = known.collect();
    known.sort_by_key(|script| ids.iter().position(|id| *id == script.id));
    known
}

/// `builtin` with the [`extractors`] of a file in front.
pub fn with_scripts(
    scripts: &Scripts,
    app: Version,
    builtin: &Registry,
    limits: Limits,
) -> Registry {
    let mut registry = builtin.clone();
    // Each goes in front of the one before.
    for extractor in extractors(scripts, app, builtin, limits).into_iter().rev() {
        registry.add_first(extractor);
    }
    registry
}

impl Extractor for ScriptedExtractor {
    fn id(&self) -> &'static str {
        self.id
    }

    /// A link that belongs to the built-in extractor of another site stays
    /// there, whatever the script says. So no script gets to see a link to a
    /// service that is only reported as protected.
    fn matches(&self, url: &Url) -> bool {
        let ours = |site: &dyn Extractor| site.id() == self.id;
        hosts::is_on(&self.script.links, url) && self.builtin.site_for(url).is_none_or(ours)
    }

    /// What the built-in extractor of the site says, as the file has no way to
    /// say it of a script. It only decides whether a link is offered without
    /// being asked for: one that the user adds goes to the script either way.
    fn refuses(&self, url: &Url) -> bool {
        self.builtin
            .site_for(url)
            .is_some_and(|site| site.refuses(url))
    }

    fn extract<'a>(
        &'a self,
        cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            let fault = match self.run(cx, url).await {
                Ok(result) => return Ok(result),
                Err(Failure::Site(error)) => return Err(error),
                Err(Failure::Script(fault)) => fault,
            };
            let builtin = self.builtin.find(url);
            warn!(
                extractor = self.id,
                serial = self.serial,
                url = shown(url),
                %fault,
                instead = builtin.map(|builtin| builtin.id()),
                "a signed script failed, the built-in extractor is tried"
            );
            match builtin {
                Some(builtin) => builtin.extract(cx, url).await,
                None => Err(ExtractError::parse(self.id, fault.to_string())),
            }
        })
    }
}

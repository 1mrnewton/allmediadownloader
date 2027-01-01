//! The key and the address that are built into the app, and the pages that an
//! update may lead to.

use allmedia_net::Url;
use allmedia_update::PublicKey;

use crate::REPOSITORY;

/// Who may sign an update, and where the manifest is that tells of it.
#[derive(Clone, Debug)]
pub(crate) struct Source {
    pub(crate) keys: Vec<PublicKey>,
    pub(crate) manifests: Vec<Url>,
}

struct BuiltIn {
    /// Public halves, as `allmedia-sign public` prints them. One as a rule, and
    /// two for as long as one takes the place of the other.
    keys: &'static [&'static str],
    /// The next one is asked only if the one before has nothing that can be
    /// used. `https` only.
    manifests: &'static [&'static str],
}

/// **The one place for the key and the address of the updates.**
///
/// There are none yet, so nothing is asked for and nothing is shown. How to make
/// the key and what to publish is in `apps/allmedia-sign/README.md`. It goes
/// here as
///
/// ```text
/// Some(BuiltIn {
///     keys: &["<the 64 digits of the public half of allmedia-updates.key>"],
///     manifests: &["https://<address>/update.signed"],
/// })
/// ```
///
/// Nothing else is to be done. Only a release build looks there: a build for
/// work on the app, and with that every test, asks nobody.
const BUILT_IN: Option<BuiltIn> = None;

/// What is built in. `None` until the project has a key and an address.
pub(super) fn source() -> Option<Source> {
    BUILT_IN.filter(|_| !cfg!(debug_assertions))?.read()
}

impl BuiltIn {
    /// `None` if one of the texts can't be read, or there is none. A test sees
    /// to that.
    fn read(&self) -> Option<Source> {
        let keys = self.keys.iter().map(|key| key.parse().ok());
        let manifests = self.manifests.iter().map(|link| link.parse().ok());
        let source = Source {
            keys: keys.collect::<Option<_>>()?,
            manifests: manifests.collect::<Option<_>>()?,
        };
        let is_whole = !source.keys.is_empty() && !source.manifests.is_empty();
        is_whole.then_some(source)
    }
}

/// The page with the newest release, for who has to install it by hand.
pub(super) fn release_page() -> String {
    format!("{REPOSITORY}/releases/latest")
}

/// Whether "What’s new" may open this page. The manifest is signed, and still it
/// can only lead to the project's own pages.
pub(super) fn is_our_page(link: &Url) -> bool {
    let Ok(project) = REPOSITORY.parse::<Url>() else {
        return false;
    };
    let is_inside = |path: &str| {
        let rest = path.strip_prefix(project.path());
        // Not those of a project whose name begins like this one's.
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    link.scheme() == "https" && link.origin() == project.origin() && is_inside(link.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The public key of the first test in RFC 8032: nobody's.
    const KEY: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    const LINK: &str = "https://example.com/update.signed";

    #[test]
    fn what_is_built_in_can_be_read() {
        if let Some(built_in) = BUILT_IN {
            let source = built_in.read().expect("a key and an address");
            assert!(source.manifests.iter().all(|link| link.scheme() == "https"));
        }
        let read = |keys, manifests| BuiltIn { keys, manifests }.read();
        let source = read(&[KEY], &[LINK]).unwrap();
        assert_eq!((source.keys.len(), source.manifests.len()), (1, 1));
        const WRONG: [(&[&str], &[&str]); 4] = [
            (&[], &[LINK]),
            (&[KEY], &[]),
            (&["d75a98"], &[LINK]),
            (&[KEY], &["update.signed"]),
        ];
        for (keys, manifests) in WRONG {
            assert!(read(keys, manifests).is_none(), "{keys:?} {manifests:?}");
        }
    }

    #[test]
    fn whats_new_is_a_page_of_the_project() {
        let is_ours = |link: &str| is_our_page(&link.parse().unwrap());
        assert!(is_ours(&release_page()));
        assert!(is_ours(&format!("{REPOSITORY}/releases/tag/v1.1.0")));
        for link in [
            REPOSITORY.replace("https:", "http:"),
            format!("{REPOSITORY}-copy/releases"),
            format!("{REPOSITORY}/../other/releases"),
            REPOSITORY.replace("github.com", "github.com.example.com"),
            REPOSITORY.replace("github.com", "github.com:8443"),
            REPOSITORY.replace("github.com", "github.com@example.com"),
            "https://example.com/releases".to_owned(),
        ] {
            assert!(!is_ours(&link), "{link}");
        }
    }
}

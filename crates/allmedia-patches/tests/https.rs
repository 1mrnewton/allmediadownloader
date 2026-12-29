//! A file that comes over TLS, as a real one does, and where a redirect may
//! lead.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

#[path = "../../allmedia-engine/tests/https/mod.rs"]
mod https;
mod support;

use std::sync::{Arc, atomic::Ordering};

use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_patches::{Error, Patches, Refresh};
use https::{Server, Speaks, serve};
use support::{Answer, Folder, Site, config, doc_id, signed, test_key};

/// The app with `source`, which trusts the certificate of `server`.
fn start(
    server: &Server,
    source: Url,
    folder: &Folder,
    key: &allmedia_signed::SigningKey,
) -> Patches {
    let mut config = config(Some(&source), folder, &[key]);
    config.net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        trusted_certificates: vec![server.certificate.clone()],
        ..NetConfig::default()
    })
    .unwrap();
    Patches::new(config)
}

#[tokio::test]
async fn every_step_of_a_redirect_has_to_be_https() {
    let (key, folder) = (test_key(), Folder::new("https"));
    let server = serve(Speaks::Both, Arc::new(signed(&key, 1, "one"))).await;
    let to = |link: &Url| server.base.join(&format!("/to/{link}")).unwrap();

    // Over http and back to https, where the genuine file is.
    let plain = Site::new(Answer::Redirect(server.base.to_string())).await;
    let mut detour = plain.url.clone();
    detour.set_query(Some("token=hunter2"));
    let patches = start(&server, to(&detour), &folder, &key);
    let error = patches.refresh().await.unwrap_err();
    assert!(
        matches!(&error, Error::Insecure(link) if *link == plain.url.as_str()),
        "{error:?}"
    );
    assert_eq!(plain.asked(), [], "it was not sent there");
    assert_eq!(server.state.connections.load(Ordering::SeqCst), 1);
    assert_eq!(doc_id(&patches), "the default");
    assert!(!folder.0.exists());

    let patches = start(&server, to(&server.base), &folder, &key);
    assert!(matches!(patches.refresh().await, Ok(Refresh::New(_))));
    assert_eq!(doc_id(&patches), "one");
}

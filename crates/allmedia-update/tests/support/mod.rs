//! A site that publishes updates, and what the tests share. The keys here
//! are test keys: each exists for the length of one test.

use std::{
    fs,
    future::pending,
    path::{Path, PathBuf},
    sync::Arc,
};

use allmedia_net::{Net, NetConfig, RetryPolicy, Url};
use allmedia_signed::{Kind, SigningKey};
use allmedia_testkit::{RequestRecord, Server, ServerConfig, body, serve};
use allmedia_update::{Check, Config, Error, Ready, Release, Sha256, System, Updates};

pub const MANIFEST: &str = "/update.signed";
pub const FILE: &str = "/app.dmg";

pub fn test_key() -> SigningKey {
    SigningKey::from_pkcs8(&SigningKey::generate().expect("a key")).expect("a key")
}

pub fn sign(key: &SigningKey, serial: u64, payload: &str) -> Vec<u8> {
    key.sign(Kind::Update, serial, payload.as_bytes())
        .expect("a signed file")
}

pub fn sum(bytes: &[u8], folder: &Folder) -> Sha256 {
    let path = folder.0.with_extension("sum");
    fs::write(&path, bytes).expect("a file");
    let (_, sum) = Sha256::of_file(&path).expect("a sum");
    fs::remove_file(&path).expect("cleaned up");
    sum
}

/// Serves a signed manifest at [`MANIFEST`] and one file at [`FILE`].
pub struct Site {
    pub server: Server,
    pub key: SigningKey,
    pub file: Arc<Vec<u8>>,
    pub folder: Folder,
}

impl Site {
    /// With a file of `len` bytes, published as version 0.2.0 and number 1.
    pub async fn new(name: &str, len: usize) -> Self {
        Self::with(name, body(len)).await
    }

    /// The same with this file.
    pub async fn with(name: &str, file: Vec<u8>) -> Self {
        let server = serve(ServerConfig::new(1)).await;
        let file = server.add_body(FILE, file, "\"f\"");
        let site = Self {
            server,
            key: test_key(),
            file,
            folder: Folder::new(name),
        };
        site.publishes(1, "0.2.0");
        site
    }

    pub fn url(&self) -> Url {
        self.server.url_for(MANIFEST)
    }

    /// The JSON of a manifest for the file.
    pub fn manifest(&self, version: &str) -> String {
        self.manifest_for(version, &self.server.url_for(FILE), &self.file)
    }

    /// The same with one more field for the file.
    pub fn manifest_with(&self, field: &str) -> String {
        let json = self.manifest("0.2.0");
        json.replacen(r#""size":"#, &format!(r#"{field}, "size":"#), 1)
    }

    pub fn manifest_for(&self, version: &str, url: &Url, file: &[u8]) -> String {
        let (size, sum) = (file.len(), sum(file, &self.folder));
        format!(
            r#"{{"version": "{version}", "date": "2026-12-25",
                "notes": "https://files.example/{version}.html",
                "files": {{"macos-aarch64":
                    {{"url": "{url}", "size": {size}, "sha256": "{sum}"}}}}}}"#
        )
    }

    pub fn publishes(&self, serial: u64, version: &str) {
        self.publishes_json(serial, &self.manifest(version));
    }

    pub fn publishes_json(&self, serial: u64, json: &str) {
        self.serves(sign(&self.key, serial, json));
    }

    /// Puts these bytes at the address of the manifest.
    pub fn serves(&self, bytes: Vec<u8>) {
        self.server.add_body(MANIFEST, bytes, "\"m\"");
    }

    /// Version 0.1.0 of the app on a Mac with macOS 26, as it starts.
    pub fn app(&self) -> Updates {
        Updates::new(self.config())
    }

    pub fn config(&self) -> Config {
        config(&self.folder.0, &self.url(), &self.key)
    }

    pub async fn release(&self) -> Release {
        available(self.app().check().await)
    }

    /// Downloads what is published now, with an app of its own.
    pub async fn download(&self) -> Result<Ready, Error> {
        let app = self.app();
        let release = available(app.check().await);
        app.download(&release, |_| {}, pending()).await
    }

    /// Every request for the file so far.
    pub fn asked(&self) -> Vec<RequestRecord> {
        self.server.state.requests_to(FILE)
    }

    /// The `Range` of every request for the file so far.
    pub fn ranges(&self) -> Vec<Option<String>> {
        let range = |r: &RequestRecord| r.header("range").map(str::to_owned);
        self.asked().iter().map(range).collect()
    }
}

pub fn config(folder: &Path, source: &Url, key: &SigningKey) -> Config {
    let net = Net::new(&NetConfig {
        retry: RetryPolicy::NONE,
        ..NetConfig::default()
    });
    let version = "0.1.0".parse().expect("a version");
    let mut config = Config::new(net.expect("a client"), folder, version);
    config.sources = vec![source.clone()];
    config.keys = vec![key.public()];
    config.system = Some(System::MacosAarch64);
    config.os = Some("26.0".parse().expect("the version of a system"));
    config
}

pub fn available(check: Result<Check, Error>) -> Release {
    match check {
        Ok(Check::Available(release)) => release,
        other => panic!("no release: {other:?}"),
    }
}

/// A folder in `target`, gone after the test. It is not there at first.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let name = format!("update-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// The names of all files, except those of the locks.
    pub fn names(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.0).expect("the folder");
        let name = |entry: std::io::Result<fs::DirEntry>| entry.expect("an entry").file_name();
        let mut names: Vec<_> = entries
            .map(|entry| name(entry).into_string().expect("a name"))
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    /// The one file whose name ends like this.
    pub fn only(&self, end: &str) -> PathBuf {
        let mut names = self.names();
        names.retain(|name| name.ends_with(end));
        let [name] = &names[..] else {
            panic!("not one {end}: {names:?}");
        };
        self.file(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

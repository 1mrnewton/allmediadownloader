//! The tool as it is run, with keys made here and thrown away.

#![allow(clippy::unwrap_used)]

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use allmedia_patches::Payload;
use allmedia_signed::{Kind, PublicKey, SigningKey, verify};

const PAYLOAD: &str = r#"{"patches": {"x": {"query_id": "abc"}}}"#;

/// A folder in `target`, gone after the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("sign-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("payload.json"), PAYLOAD).unwrap();
        Self(path)
    }

    /// Runs the tool in this folder. Returns whether it succeeded, and all it
    /// printed.
    fn run(&self, line: &str) -> (bool, Vec<u8>) {
        self.run_args(line.split_whitespace())
    }

    fn run_args(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> (bool, Vec<u8>) {
        let output = Command::new(env!("CARGO_BIN_EXE_allmedia-sign"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), text)
    }

    fn succeeds(&self, line: &str) -> String {
        let (done, text) = self.run(line);
        let text = String::from_utf8(text).unwrap();
        assert!(done, "{line}: {text}");
        text
    }

    fn fails(&self, line: &str) -> String {
        let (done, text) = self.run(line);
        let text = String::from_utf8(text).unwrap();
        assert!(!done, "{line}: {text}");
        text
    }

    /// Makes the key `test.key`.
    fn keygen(&self) -> PublicKey {
        public_key(&self.succeeds("keygen --out test.key"))
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn public_key(output: &str) -> PublicKey {
    let line = output.lines().find_map(|l| l.strip_prefix("public key: "));
    line.expect("a public key").parse().unwrap()
}

const SIGN: &str =
    "sign --kind patches --serial 7 --key test.key payload.json --out patches.signed";

#[test]
fn a_signed_file_is_accepted_and_no_bit_of_it_can_change() {
    let folder = Folder::new("sign");
    let key = folder.keygen();
    let said = folder.succeeds(SIGN);
    assert!(
        said.contains("number 7") && said.contains("values: 1"),
        "{said}"
    );

    let mut file = folder.read("patches.signed");
    let checked = verify(&file, Kind::Patches, &[key], 7).unwrap();
    assert_eq!(checked.payload(), PAYLOAD.as_bytes());
    assert_eq!(checked.serial(), 7);
    let payload = Payload::parse(checked.payload()).unwrap();
    assert_eq!(payload.patches().str("x", "query_id", ""), "abc");

    for bit in 0..file.len() * 8 {
        file[bit / 8] ^= 1 << (bit % 8);
        assert!(
            verify(&file, Kind::Patches, &[key], 0).is_err(),
            "bit {bit}"
        );
        file[bit / 8] ^= 1 << (bit % 8);
    }
}

#[test]
fn verify_tells_a_good_file_from_a_bad_one() {
    let folder = Folder::new("verify");
    let key = folder.keygen();
    folder.succeeds(SIGN);
    let good = folder.succeeds(&format!("verify --public {key} patches.signed"));
    assert!(good.contains("patches, number 7"), "{good}");
    assert!(good.contains(&key.id().to_string()), "{good}");

    let stranger = SigningKey::from_pkcs8(&SigningKey::generate().unwrap()).unwrap();
    let line = format!("verify --public {} patches.signed", stranger.public());
    assert!(folder.fails(&line).contains("unknown key"));

    let mut bad = folder.read("patches.signed");
    *bad.last_mut().unwrap() ^= 1;
    fs::write(folder.0.join("bad"), bad).unwrap();
    let said = folder.fails(&format!("verify --public {key} bad"));
    assert!(said.contains("signature"), "{said}");
    folder.fails(&format!("verify --public {key} payload.json"));
    folder.fails(&format!("verify --public {key} missing"));
}

#[test]
fn public_prints_what_keygen_printed() {
    let folder = Folder::new("public");
    let key = folder.keygen();
    let said = folder.succeeds("public test.key");
    assert_eq!(public_key(&said), key);
    assert!(said.contains(&format!("key id: {}", key.id())), "{said}");
}

#[test]
fn nothing_is_ever_replaced() {
    let folder = Folder::new("replace");
    folder.keygen();
    let key = folder.read("test.key");
    assert!(
        folder
            .fails("keygen --out test.key")
            .contains("not replaced")
    );
    folder.succeeds(SIGN);
    let signed = folder.read("patches.signed");
    folder.fails(&SIGN.replace("--serial 7", "--serial 8"));
    folder.fails(&SIGN.replace("patches.signed", "test.key"));
    folder.fails(&SIGN.replace("patches.signed", "payload.json"));
    assert_eq!(folder.read("test.key"), key);
    assert_eq!(folder.read("patches.signed"), signed);
    assert_eq!(folder.read("payload.json"), PAYLOAD.as_bytes());

    // Not through a link either, also one that leads nowhere.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("elsewhere", folder.0.join("link")).unwrap();
        folder.fails("keygen --out link");
        assert!(!folder.0.join("elsewhere").exists());
    }
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read_a_key() {
    use std::os::unix::fs::PermissionsExt;

    let folder = Folder::new("mode");
    folder.keygen();
    let mode = fs::metadata(folder.0.join("test.key"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_payload_the_app_can_not_read_is_not_signed() {
    let folder = Folder::new("payload");
    folder.keygen();
    for bad in [
        "",
        "[]",
        r#"{"x": {"query_id": "abc"}}"#,
        r#"{"patches": {"x": 1}}"#,
    ] {
        fs::write(folder.0.join("payload.json"), bad).unwrap();
        folder.fails(SIGN);
    }
    fs::write(folder.0.join("payload.json"), vec![b' '; 300 * 1024]).unwrap();
    assert!(folder.fails(SIGN).contains("larger"));
    // Values for the extractors are no update manifest.
    folder.fails(&SIGN.replace("patches ", "update "));
    assert!(!folder.0.join("patches.signed").exists());
}

#[test]
fn the_private_key_is_never_printed() {
    let folder = Folder::new("secret");
    let public = folder.keygen();
    let document = folder.read("test.key");
    assert!(SigningKey::from_pkcs8(&document).is_ok());
    // Where ring's PKCS#8 has the 32 secret bytes.
    let secret = &document[16..48];
    let hex: String = secret.iter().map(|b| format!("{b:02x}")).collect();
    // As `{:?}` would print them.
    let list = format!("{secret:?}");
    let list = list.trim_matches(['[', ']']);

    // A key that is damaged, so that reading it fails.
    let mut damaged = document.clone();
    *damaged.last_mut().unwrap() ^= 1;
    fs::write(folder.0.join("damaged.key"), &damaged).unwrap();

    let mut said = Vec::new();
    for line in [
        "keygen --out test.key",
        "public test.key",
        "public damaged.key",
        SIGN,
        SIGN,
        "sign --kind patches --serial 8 --key damaged.key payload.json --out o",
        // Files in each other's place.
        "sign --kind patches --serial 8 --key payload.json test.key --out o",
        "sign --kind patches --serial 8 --key test.key test.key --out o",
        &format!("verify --public {public} test.key"),
        &format!("verify --public {public} patches.signed"),
        "verify --public test.key patches.signed",
        // The secret itself where the public key belongs.
        &format!("verify --public {hex}0 patches.signed"),
        &format!("verify {hex} {hex}"),
        &format!("--{hex}"),
        &format!("public --{hex}"),
    ] {
        said.extend(folder.run(line).1);
    }
    let text = String::from_utf8_lossy(&said).to_lowercase();
    assert!(text.contains(&public.to_string()), "{text}");
    assert!(!text.contains(&hex), "{text}");
    assert!(!text.contains(list), "{text}");
    for part in secret.windows(8) {
        assert!(!said.windows(8).any(|w| w == part));
    }
    // Nor is it in what gets published.
    let signed = folder.read("patches.signed");
    assert!(!signed.windows(8).any(|w| w == &secret[..8]));
}

//! The tool as it is run, with keys made here and thrown away.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

mod support;

use std::fs;

use allmedia_patches::Payload;
use allmedia_signed::{Kind, SigningKey, verify};
use support::{Folder, PAYLOAD, public_key};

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
fn a_name_that_no_extractor_reads_is_warned_of() {
    let folder = Folder::new("names");
    folder.keygen();
    // A right file, first and with every option.
    for line in [SIGN, &format!("{SIGN} --strict")] {
        let said = folder.succeeds(line);
        assert!(!said.contains("warning"), "{said}");
        fs::remove_file(folder.0.join("patches.signed")).unwrap();
    }

    let slips = r#"{"patches": {
        "x": {"querry_id": "abc", "bearer": "def"},
        "instagramm": {"referer": "ghi"}
    }}"#;
    fs::write(folder.0.join("payload.json"), slips).unwrap();
    let output = folder.output(&format!("{SIGN} --strict"));
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let strict = String::from_utf8(output.stderr).unwrap();
    assert!(
        strict.contains("error: payload.json: not signed"),
        "{strict}"
    );
    assert!(!folder.0.join("patches.signed").exists());

    let output = folder.output(SIGN);
    assert_eq!(output.status.code(), Some(0));
    let said = String::from_utf8(output.stderr).unwrap();
    let warnings: Vec<_> = said.lines().collect();
    assert_eq!(warnings.len(), 2, "{said}");
    for (warning, slip, meant) in [
        (warnings[0], "`x.querry_id`", "`x.query_id`"),
        (warnings[1], "`instagramm.referer`", "`instagram.referer`"),
    ] {
        assert!(warning.starts_with("warning: "), "{warning}");
        assert!(
            warning.contains(slip) && warning.contains(meant),
            "{warning}"
        );
        assert!(strict.contains(warning), "{strict}");
    }
    let said = String::from_utf8(output.stdout).unwrap();
    assert!(said.contains("values: 3"), "{said}");
    assert!(folder.0.join("patches.signed").exists());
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

//! A file of extractor scripts, from the maintainer's hands to the app's.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

mod support;

use std::fs;

use allmedia_scripts::Scripts;
use serde_json::{Value, json};
use support::Folder;

const SIGN: &str =
    "sign --kind scripts --serial 7 --key test.key scripts.json --out scripts.signed";

fn payload(host: &str, source: &str) -> Value {
    json!({
        "app": {"before": "0.4.0"},
        "scripts": [{"id": "site", "links": [host], "requests": [host], "source": source}],
    })
}

fn write(folder: &Folder, payload: &Value) {
    fs::write(folder.0.join("scripts.json"), payload.to_string()).unwrap();
}

const SOURCE: &str = "function step(input) { return { error: { kind: 'changed' } }; }";

#[test]
fn a_file_of_scripts_is_signed_and_the_app_takes_it() {
    let folder = Folder::new("scripts");
    let key = folder.keygen();
    write(&folder, &payload("a.example", SOURCE));
    let said = folder.succeeds(SIGN);
    assert!(
        said.contains("scripts, number 7, scripts: site, key"),
        "{said}"
    );
    let said = folder.succeeds(&format!("verify --public {key} scripts.signed"));
    assert!(said.contains("is good: scripts, number 7"), "{said}");
    assert!(!said.contains("tests only"), "{said}");

    let file = folder.read("scripts.signed");
    let scripts = Scripts::open(&file, &[key], 7).unwrap();
    assert_eq!(scripts.serial(), 7);
    assert_eq!(scripts.payload().ids().collect::<Vec<_>>(), ["site"]);
    assert!(Scripts::open(&file, &[key], 8).is_err());
}

#[test]
fn a_file_for_tests_says_so_and_an_empty_one_is_fine() {
    let folder = Folder::new("scripts-tests");
    folder.keygen();
    write(&folder, &payload("127.0.0.1", SOURCE));
    let said = folder.succeeds(SIGN);
    assert!(said.contains("for tests only"), "{said}");

    write(&folder, &json!({"scripts": []}));
    let said = folder.succeeds(&SIGN.replace("scripts.signed", "none.signed"));
    assert!(said.contains("scripts: none"), "{said}");
}

#[test]
fn a_script_the_app_could_not_use_is_not_signed() {
    let folder = Folder::new("scripts-bad");
    folder.keygen();
    let mut unknown = payload("a.example", SOURCE);
    unknown["scripts"][0]["only_on"] = json!("windows");
    for (bad, why) in [
        (unknown, "only_on"),
        (payload("https://a.example", SOURCE), "not a host"),
        (
            payload("a.example", "function step(input) {"),
            "syntax error",
        ),
        (
            payload("a.example", "function other() {}"),
            "no function `step`",
        ),
        (json!({"patches": {}}), "patches"),
    ] {
        write(&folder, &bad);
        let said = folder.fails(SIGN);
        assert!(said.contains(why), "{said}");
    }
    // A good file of scripts is still no patch file, nor the reverse.
    write(&folder, &payload("a.example", SOURCE));
    folder.fails(&SIGN.replace("--kind scripts", "--kind patches"));
    folder.fails(&SIGN.replace("scripts.json", "payload.json"));
    assert!(!folder.0.join("scripts.signed").exists());
}

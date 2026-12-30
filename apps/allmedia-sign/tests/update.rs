//! An update from its files to the app: this tool makes and signs the
//! manifest, a server publishes it, and `allmedia-update` takes it.

#![allow(clippy::unwrap_used, unreachable_pub, dead_code)]

mod support;

use std::{fs, future::pending};

use allmedia_net::{Net, NetConfig, Url};
use allmedia_signed::PublicKey;
use allmedia_testkit::{ServerConfig, body, body_salted, serve};
use allmedia_update::{Check, Config, OsVersion, System, Unfit, Updates};
use support::Folder;

const NOTES: &str = "--notes https://files.example/0.2.0.html";

fn app(folder: &Folder, source: &Url, key: PublicKey, system: System) -> Updates {
    let net = Net::new(&NetConfig::default()).unwrap();
    let place = folder.0.join(format!("app-{system}"));
    let mut config = Config::new(net, place, "0.1.0".parse().unwrap());
    config.sources = vec![source.clone()];
    config.keys = vec![key];
    config.system = Some(system);
    // Known of a Mac only.
    config.os = system.name().starts_with("macos").then(|| os("14.1"));
    Updates::new(config)
}

fn os(text: &str) -> OsVersion {
    text.parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_manifest_for_two_files_is_signed_and_the_app_takes_it() {
    let folder = Folder::new("update");
    let key = folder.keygen();
    let (mac, windows) = (body(300_000), body_salted(200_000, 9));
    fs::write(folder.0.join("AMD 0.2.0.dmg"), &mac).unwrap();
    fs::write(folder.0.join("AMD.msi"), &windows).unwrap();

    let server = serve(ServerConfig::new(1)).await;
    let base = server.url_for("/v0.2.0/");
    let line = format!(
        "manifest --version 0.2.0 --date 2026-12-25 {NOTES} --direct-from 0.1.0 \
         --min-macos 13.3 --base {base} --windows-x86_64 AMD.msi --macos-aarch64"
    );
    let args = line.split_whitespace().chain(["AMD 0.2.0.dmg"]);
    let (done, json) = folder.run_args(args);
    assert!(done, "{}", String::from_utf8_lossy(&json));
    fs::write(folder.0.join("update.json"), json).unwrap();

    let said = folder.succeeds(
        "sign --kind update --serial 2026122501 --key test.key update.json --out update.signed",
    );
    let what = "version 0.2.0 for macos-aarch64 from 13.3, windows-x86_64 (for tests only";
    assert!(said.contains(what), "{said}");
    let said = folder.succeeds(&format!("verify --public {key} update.signed"));
    assert!(said.contains("update, number 2026122501"), "{said}");
    assert!(said.contains(what), "{said}");

    server.add_body("/update.signed", folder.read("update.signed"), "");
    server.add_body("/v0.2.0/AMD%200.2.0.dmg", mac.clone(), "");
    server.add_body("/v0.2.0/AMD.msi", windows.clone(), "");
    let source = server.url_for("/update.signed");
    for (system, file) in [
        (System::MacosAarch64, mac),
        (System::WindowsX86_64, windows),
    ] {
        let app = app(&folder, &source, key, system);
        let Check::Available(release) = app.check().await.unwrap() else {
            panic!("nothing for {system}");
        };
        assert_eq!(release.size(), file.len() as u64);
        let ready = app.download(&release, |_| {}, pending()).await.unwrap();
        assert_eq!(fs::read(&ready.path).unwrap(), file);
        assert_eq!(app.ready().await.unwrap(), Some(ready));
    }
    let linux = app(&folder, &source, key, System::LinuxX86_64);
    let check = linux.check().await.unwrap();
    assert!(
        matches!(check, Check::NotForThisSystem(_, Unfit::NoFile)),
        "{check:?}"
    );
}

#[test]
fn what_would_make_a_bad_manifest_is_refused() {
    let folder = Folder::new("bad-update");
    folder.keygen();
    fs::write(folder.0.join("a.dmg"), "abc").unwrap();
    fs::write(folder.0.join("empty.dmg"), "").unwrap();
    let good = format!(
        "manifest --version 0.2.0 --date 2026-12-25 {NOTES} \
         --base https://files.example/v/ --macos-aarch64 a.dmg"
    );
    let json = folder.succeeds(&good);
    assert!(json.contains("https://files.example/v/a.dmg"), "{json}");
    assert!(!json.contains("min_os"), "{json}");
    // `printf abc | shasum -a 256`
    let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert!(json.contains(sum), "{json}");
    for (from, to) in [
        ("2026-12-25", "2026-12-32"),
        ("https://files.example/0", "http://files.example/0"),
        ("https://files.example/v/", "http://files.example/v/"),
        ("https://files.example/v/", "https://me:pw@files.example/v/"),
        ("a.dmg", "empty.dmg"),
        ("a.dmg", "missing.dmg"),
        ("--macos-aarch64", "--direct-from 0.3.0 --macos-aarch64"),
    ] {
        assert!(good.contains(from), "{from}");
        folder.fails(&good.replacen(from, to, 1));
    }

    // Equal names from two folders: only one of them can be at the address.
    for (system, content) in [("arm", "abc"), ("x64", "xyz")] {
        fs::create_dir(folder.0.join(system)).unwrap();
        fs::write(folder.0.join(system).join("a.dmg"), content).unwrap();
    }
    let two = good.replace("a.dmg", "arm/a.dmg --macos-x86_64 x64/a.dmg");
    let said = folder.fails(&two);
    assert!(said.contains("one address for two"), "{said}");

    // The app would leave this out in silence; a slip of the pen is not signed.
    let slip = json.replace("\"date\"", "\"direct_form\": \"0.1.0\", \"date\"");
    // And this one it would offer to nobody.
    let nobody = json.replace("\"size\"", "\"min_os\": \"10.0\", \"size\"");
    let nobody = nobody.replace("macos-aarch64", "windows-x86_64");
    let sign = "sign --kind update --serial 1 --key test.key update.json --out update.signed";
    for (json, word) in [
        (slip, "direct_form"),
        (nobody, "min_os"),
        (json.replace("sha256", "sha"), "sha256"),
    ] {
        fs::write(folder.0.join("update.json"), json).unwrap();
        let said = folder.fails(sign);
        assert!(said.contains(word), "{said}");
    }
    fs::write(folder.0.join("update.json"), &json).unwrap();
    assert!(!folder.succeeds(sign).contains("for tests only"));
}

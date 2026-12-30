//! `allmedia-sign`: makes the keys that sign patch files, update manifests and
//! extractor scripts, and signs them.
//! For the maintainer; it is not part of what users get.

mod args;
mod names;

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};

use allmedia_patches::Payload;
use allmedia_scripts::Payload as Scripts;
use allmedia_signed::{Kind, MAX_LEN, PublicKey, Refusal, SigningKey, Verified, verify};
use allmedia_update::{Manifest, Package, Sha256, System};
use args::Command;
use serde_json::json;

/// Far longer than any key.
const MAX_KEY_LEN: usize = 4096;

fn main() -> ExitCode {
    let command = match args::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("error: {e}\n\nRun `allmedia-sign --help` for usage.");
            return ExitCode::from(2);
        }
    };
    let done = run(command).and_then(|text| {
        writeln!(io::stdout(), "{text}").map_err(|e| format!("the output can't be written: {e}"))
    });
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Returns what to print.
fn run(command: Command) -> Result<String, String> {
    match command {
        Command::Help => Ok(args::USAGE.into()),
        Command::Keygen { out } => {
            let document = SigningKey::generate().map_err(|e| e.to_string())?;
            let key = SigningKey::from_pkcs8(&document).map_err(|e| e.to_string())?;
            create(&out, &document, Access::Owner)?;
            let public = public_half(&key.public());
            Ok(format!(
                "The key is in {}. Keep it offline.\n{public}",
                out.display()
            ))
        }
        Command::Public { key } => Ok(public_half(&read_key(&key)?.public())),
        Command::Manifest(about) => manifest(&about),
        Command::Sign {
            kind,
            serial,
            key,
            payload,
            out,
            strict,
        } => {
            let key = read_key(&key)?;
            let content = read(&payload, MAX_LEN)?;
            let failed = |e: String| format!("{}: {e}", payload.display());
            let what = describe(kind, &content).map_err(failed)?;
            let without_use = warn(kind, &content).map_err(failed)?;
            if strict && without_use > 0 {
                return Err(failed("not signed, because of `--strict`".into()));
            }
            let file = key
                .sign(kind, serial, &content)
                .map_err(|e| e.to_string())?;
            create(&out, &file, Access::Everyone)?;
            // What is on the disk now, read as the app would.
            let written = read(&out, MAX_LEN)?;
            let good = verify(&written, kind, &[key.public()], serial)
                .is_ok_and(|v| v.serial() == serial && v.payload() == content);
            if !good {
                let _ = fs::remove_file(&out);
                return Err(format!("{} did not come out right", out.display()));
            }
            Ok(format!(
                "{} is signed: {kind}, number {serial}, {what}, key {}",
                out.display(),
                key.public().id()
            ))
        }
        Command::Verify { public, file } => {
            let bytes = read(&file, MAX_LEN)?;
            let failed = |e: String| format!("{}: {e}", file.display());
            let (kind, verified) =
                verify_any(&bytes, &public).map_err(|e| failed(e.to_string()))?;
            let what = describe(kind, verified.payload()).map_err(failed)?;
            Ok(format!(
                "{} is good: {kind}, number {}, {what}, key {}",
                file.display(),
                verified.serial(),
                verified.key()
            ))
        }
    }
}

fn public_half(key: &PublicKey) -> String {
    format!("public key: {key}\nkey id: {}", key.id())
}

/// Checks a file of whatever kind it is.
fn verify_any<'a>(bytes: &'a [u8], key: &PublicKey) -> Result<(Kind, Verified<'a>), Refusal> {
    let mut refused = Refusal::NotSigned;
    for kind in Kind::ALL {
        match verify(bytes, kind, &[*key], 0) {
            Ok(verified) => return Ok((kind, verified)),
            Err(e) => refused = e,
        }
    }
    Err(refused)
}

/// Reads a payload the way the app does. Says in a few words what is in it.
fn describe(kind: Kind, payload: &[u8]) -> Result<String, String> {
    match kind {
        Kind::Patches => match Payload::parse(payload) {
            Ok(payload) => Ok(format!("values: {}", payload.len())),
            Err(e) => Err(e.to_string()),
        },
        Kind::Update => match Manifest::parse_strict(payload) {
            Ok(manifest) => {
                let name = |(system, file): (&System, &Package)| match file.min_os {
                    Some(min) => format!("{system} from {min}"),
                    None => system.to_string(),
                };
                let systems: Vec<_> = manifest.files.iter().map(name).collect();
                let systems = match systems.is_empty() {
                    true => "no system".into(),
                    false => systems.join(", "),
                };
                let mut links = manifest.files.values().map(|file| &file.url);
                let note = match links.all(|link| link.scheme() == "https") {
                    true => "",
                    false => " (for tests only: not over https)",
                };
                Ok(format!("version {} for {systems}{note}", manifest.version))
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Scripts => match Scripts::parse(payload) {
            Ok(scripts) => {
                // Written by whoever holds the key, so they may run here.
                scripts.try_load().map_err(|e| e.to_string())?;
                let ids: Vec<_> = scripts.ids().collect();
                let ids = match ids.is_empty() {
                    true => "none".into(),
                    false => ids.join(", "),
                };
                let note = match scripts.is_for_tests() {
                    false => "",
                    true => " (for tests only: with 127.0.0.1 as a host)",
                };
                Ok(format!("scripts: {ids}{note}"))
            }
            Err(e) => Err(e.to_string()),
        },
        _ => Err(format!(
            "this tool can't check the content of kind `{kind}` yet"
        )),
    }
}

/// Warns of what the app would read and never use. Returns how much that is.
/// In the other kinds, such a thing is an error in any case.
fn warn(kind: Kind, payload: &[u8]) -> Result<usize, String> {
    if kind != Kind::Patches {
        return Ok(0);
    }
    let payload = Payload::parse(payload).map_err(|e| e.to_string())?;
    let unknown = names::unknown(&payload);
    for unknown in &unknown {
        eprintln!("warning: {unknown}");
    }
    Ok(unknown.len())
}

/// The JSON of an update manifest, for the files as they are now.
fn manifest(about: &args::Manifest) -> Result<String, String> {
    let mut files = serde_json::Map::new();
    for (system, path) in &about.files {
        let name = path.file_name().and_then(|name| name.to_str());
        let name = name.ok_or(format!("the name of the file for {system} is not text"))?;
        let mut url = about.base.clone();
        url.path_segments_mut()
            .map_err(|()| "nothing can be added to `--base`")?
            .pop_if_empty()
            .push(name);
        let (size, sha256) = Sha256::of_file(path).map_err(failed(path))?;
        let mut file = json!({"url": url, "size": size, "sha256": sha256.to_string()});
        if let Some(min) = about.min_macos.filter(|_| args::is_macos(*system)) {
            file["min_os"] = min.to_string().into();
        }
        files.insert(system.name().into(), file);
    }
    let mut manifest = json!({
        "version": about.version.to_string(),
        "date": about.date,
        "notes": about.notes,
        "files": files,
    });
    if let Some(from) = &about.direct_from {
        manifest["direct_from"] = from.to_string().into();
    }
    let json = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    Manifest::parse_strict(json.as_bytes()).map_err(|e| e.to_string())?;
    Ok(json)
}

fn read_key(path: &Path) -> Result<SigningKey, String> {
    let document = read(path, MAX_KEY_LEN)?;
    SigningKey::from_pkcs8(&document).map_err(|e| format!("{}: {e}", path.display()))
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let read = || {
        let mut bytes = Vec::new();
        let file = File::open(path)?;
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    match read() {
        Ok(bytes) if bytes.len() > limit => {
            Err(format!("{} is larger than {limit} bytes", path.display()))
        }
        Ok(bytes) => Ok(bytes),
        Err(e) => Err(failed(path)(e)),
    }
}

/// Who may read a new file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Owner,
    Everyone,
}

/// Writes a new file. One that is there is never replaced.
fn create(path: &Path, bytes: &[u8], access: Access) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if access == Access::Owner {
        // From the start, so that there is no moment to read it in.
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    #[cfg(not(unix))]
    let _ = access;
    let mut file = options.open(path).map_err(failed(path))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    written.map_err(|e| {
        // It is ours, and not whole.
        let _ = fs::remove_file(path);
        failed(path)(e)
    })
}

fn failed(path: &Path) -> impl Fn(io::Error) -> String {
    move |e| match e.kind() {
        io::ErrorKind::AlreadyExists => {
            format!("{} is there already and is not replaced", path.display())
        }
        _ => format!("{}: {e}", path.display()),
    }
}

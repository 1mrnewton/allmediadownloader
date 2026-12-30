//! The tool as it is run, in a folder of its own.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use allmedia_signed::PublicKey;

pub const PAYLOAD: &str = r#"{"patches": {"x": {"query_id": "abc"}}}"#;

/// A folder in `target`, gone after the test.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let name = format!("sign-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("payload.json"), PAYLOAD).unwrap();
        Self(path)
    }

    /// Runs the tool in this folder. Returns whether it succeeded, and all it
    /// printed.
    pub fn run(&self, line: &str) -> (bool, Vec<u8>) {
        self.run_args(line.split_whitespace())
    }

    pub fn run_args(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> (bool, Vec<u8>) {
        let output = self.output_of(args);
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), text)
    }

    /// Runs the tool in this folder, for what [`Folder::run`] mixes up.
    pub fn output(&self, line: &str) -> Output {
        self.output_of(line.split_whitespace())
    }

    fn output_of(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Output {
        Command::new(env!("CARGO_BIN_EXE_allmedia-sign"))
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap()
    }

    pub fn succeeds(&self, line: &str) -> String {
        let (done, text) = self.run(line);
        let text = String::from_utf8(text).unwrap();
        assert!(done, "{line}: {text}");
        text
    }

    pub fn fails(&self, line: &str) -> String {
        let (done, text) = self.run(line);
        let text = String::from_utf8(text).unwrap();
        assert!(!done, "{line}: {text}");
        text
    }

    /// Makes the key `test.key`.
    pub fn keygen(&self) -> PublicKey {
        public_key(&self.succeeds("keygen --out test.key"))
    }

    pub fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn public_key(output: &str) -> PublicKey {
    let line = output.lines().find_map(|l| l.strip_prefix("public key: "));
    line.expect("a public key").parse().unwrap()
}

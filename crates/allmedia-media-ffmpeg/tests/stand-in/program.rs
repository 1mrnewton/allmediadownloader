//! Stands in for ffmpeg in the tests of this crate.
//!
//! A test puts it into a folder under the name `ffmpeg` and writes beside it
//! how it is to behave, as lines of `key=value` in a file named `behaviour`:
//!
//! - `version`: its version, or `hang`, `fail`, `foreign`;
//! - `encoders`: the encoders it says it has;
//! - `look`: a file with what it says about its inputs;
//! - `work`: what it does when it is to write an output, see [`work`].
//!
//! It keeps a note of every start in `starts`, a line of arguments each,
//! and while it hangs it writes to `beat`, so a test can tell whether it
//! still runs.

use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread,
    time::Duration,
};

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let program = PathBuf::from(&args[0]);
    let folder = program.parent().expect("started by its full path");
    let behaviour = fs::read_to_string(folder.join("behaviour")).unwrap_or_default();
    let how = |key: &str| {
        behaviour
            .lines()
            .filter_map(|line| line.split_once('='))
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.to_owned())
    };
    if args.iter().any(|arg| arg == "hold-the-pipes") {
        thread::sleep(Duration::from_secs(30));
        return ExitCode::SUCCESS;
    }
    note(&folder.join("starts"), &(args[1..].join("\u{1f}") + "\n"));

    if args.iter().any(|arg| arg == "-version") {
        return match how("version").as_deref() {
            Some("hang") => hang(folder),
            Some("fail") => {
                eprintln!("dyld: Library not loaded: libx264.164.dylib");
                ExitCode::FAILURE
            }
            Some("foreign") => {
                println!("some other program 8.1");
                ExitCode::SUCCESS
            }
            version => {
                println!(
                    "ffmpeg version {} Copyright (c) 2000-2026 the FFmpeg developers",
                    version.unwrap_or("8.1.1")
                );
                ExitCode::SUCCESS
            }
        };
    }
    if args.iter().any(|arg| arg == "-encoders") {
        println!("Encoders:\n ------");
        let encoders = how("encoders").unwrap_or("aac libmp3lame libopus mov_text webvtt".into());
        for encoder in encoders.split_whitespace() {
            println!(" A....D {encoder}   for the tests");
        }
        return ExitCode::SUCCESS;
    }
    if !args.iter().any(|arg| arg == "-progress") {
        if let Some(look) = how("look") {
            eprint!("{}", fs::read_to_string(folder.join(look)).expect("a look"));
        }
        eprintln!("[fatal] At least one output file must be specified");
        return ExitCode::FAILURE;
    }
    let out = args.last().and_then(|arg| arg.strip_prefix("file:"));
    let out = PathBuf::from(out.expect("an output"));
    work(&how("work").unwrap_or_default(), &program, folder, &out)
}

fn work(how: &str, program: &Path, folder: &Path, out: &Path) -> ExitCode {
    let write = |text: &str| fs::write(out, text).expect("write the output");
    match how {
        // Goes on for ever, in the middle of its output.
        "hang" => {
            write("half of it");
            println!("out_time_us=1000000\nprogress=continue");
            hang(folder)
        }
        // 10 MB on stderr, then a failure.
        "flood" | "flood-without-lines" => {
            write("half of it");
            let mut err = io::stderr().lock();
            let end = if how == "flood" { "\n" } else { "" };
            let line = format!("[error] the same complaint again, {}{end}", "x".repeat(90));
            for _ in 0..10 * 1024 * 1024 / line.len() {
                err.write_all(line.as_bytes()).expect("stderr is read");
            }
            err.write_all(b"\n[error] and this is the last of it\n")
                .expect("stderr is read");
            ExitCode::FAILURE
        }
        "fail" => {
            write("half of it");
            eprintln!("[mp4 @ 0x1] [warning] not worth a word");
            eprintln!("[out#0/mp4 @ 0x2] [error] Could not write header");
            eprintln!("[fatal] Conversion failed!");
            ExitCode::from(234)
        }
        // Says what is in the file `said`, and fails.
        "say" => {
            write("half of it");
            let said = fs::read_to_string(folder.join("said")).expect("something to say");
            eprint!("{said}");
            ExitCode::from(183)
        }
        "full-disk" => {
            write("half of it");
            eprintln!("[error] Error writing trailer: No space left on device");
            ExitCode::FAILURE
        }
        "cut-short" => {
            write("what there was");
            eprintln!("[mov @ 0x1] [error] stream 0, offset 0x30: partial file");
            ExitCode::SUCCESS
        }
        "write-nothing" => ExitCode::SUCCESS,
        // Writes what it is fed.
        "copy" => {
            let mut file = File::create(out).expect("the output");
            io::copy(&mut io::stdin().lock(), &mut file).expect("copy");
            ExitCode::SUCCESS
        }
        // Reads a little of what it is fed and calls it done.
        "lose-interest" => {
            let mut some = [0; 10];
            io::stdin().read_exact(&mut some).expect("read");
            write("a little");
            ExitCode::SUCCESS
        }
        // Leaves a process behind that holds its pipes.
        "leave-a-child" => {
            write("all of it");
            #[expect(clippy::zombie_processes, reason = "it is to be left behind")]
            Command::new(program)
                .arg("hold-the-pipes")
                .stdin(Stdio::null())
                .spawn()
                .expect("a child");
            ExitCode::SUCCESS
        }
        _ => {
            for second in 1..=3 {
                println!("total_size={}\nout_time_us={second}000000", second * 100);
                println!("progress=continue");
                io::stdout().flush().expect("stdout is read");
                thread::sleep(Duration::from_millis(120));
            }
            write("all of it");
            println!("progress=end");
            ExitCode::SUCCESS
        }
    }
}

fn hang(folder: &Path) -> ExitCode {
    // Not for ever, in case the test that should end it is broken.
    for _ in 0..3000 {
        note(&folder.join("beat"), ".");
        thread::sleep(Duration::from_millis(10));
    }
    ExitCode::FAILURE
}

fn note(file: &Path, text: &str) {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(file)
        .expect("a file for notes");
    file.write_all(text.as_bytes()).expect("take a note");
}

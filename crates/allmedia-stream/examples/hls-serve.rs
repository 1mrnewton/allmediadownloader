//! Serves a small made-up HLS stream on this machine, for trying `hls-get`
//! without a real site.
//!
//! ```text
//! cargo run -p allmedia-stream --example hls-serve
//! ```
//!
//! It binds to 127.0.0.1 on a free port (or on the port given as its one
//! argument), prints the links and serves until it is stopped. The stream
//! is a master playlist with two variants and an audio track; every media
//! playlist has 40 segments of made-up bytes shaped like MPEG-TS packets.

use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::ExitCode,
};

const SEGMENTS: usize = 40;

const MASTER: &str = "#EXTM3U\n\
    #EXT-X-VERSION:3\n\
    #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"English\",LANGUAGE=\"en\",DEFAULT=YES,URI=\"audio/index.m3u8\"\n\
    #EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720,CODECS=\"avc1.64001f\",AUDIO=\"aac\"\n\
    720p/index.m3u8\n\
    #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS=\"avc1.4d401e\",AUDIO=\"aac\"\n\
    360p/index.m3u8\n";

/// The streams, and how many packets a segment of each has at least.
const STREAMS: [(&str, usize); 3] = [("720p", 600), ("360p", 200), ("audio", 40)];

fn main() -> ExitCode {
    let port = match std::env::args().nth(1).map(|port| port.parse::<u16>()) {
        None => 0,
        Some(Ok(port)) => port,
        Some(Err(_)) => {
            eprintln!("usage: hls-serve [port]");
            return ExitCode::from(2);
        }
    };
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("hls-serve: {error}");
            return ExitCode::FAILURE;
        }
    };
    let Ok(address) = listener.local_addr() else {
        return ExitCode::FAILURE;
    };
    println!("master playlist: http://{address}/master.m3u8");
    println!("media playlist:  http://{address}/720p/index.m3u8");
    println!("serving until stopped (Ctrl-C)");

    for connection in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = answer(connection);
        });
    }
    ExitCode::SUCCESS
}

/// Reads one request, answers it and closes the connection.
fn answer(mut connection: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(connection.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // The headers are read and not used.
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 {
        line.clear();
    }

    let target = request_line.split(' ').nth(1).unwrap_or("/");
    let path = target.split('?').next().unwrap_or(target);
    let (status, kind, body) = match content(path) {
        Some((kind, body)) => ("200 OK", kind, body),
        None => ("404 Not Found", "text/plain", b"not found\n".to_vec()),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    connection.write_all(head.as_bytes())?;
    connection.write_all(&body)?;
    connection.flush()
}

/// What is served at `path`: its content type and bytes.
fn content(path: &str) -> Option<(&'static str, Vec<u8>)> {
    const PLAYLIST: &str = "application/vnd.apple.mpegurl";
    if path == "/master.m3u8" {
        return Some((PLAYLIST, MASTER.as_bytes().to_vec()));
    }
    let (stream, file) = path.strip_prefix('/')?.split_once('/')?;
    let (number, packets) = STREAMS
        .iter()
        .enumerate()
        .find(|(_, (name, _))| *name == stream)
        .map(|(number, (_, packets))| (number, *packets))?;
    if file == "index.m3u8" {
        return Some((PLAYLIST, media_playlist().into_bytes()));
    }
    let index: usize = file
        .strip_prefix("seg-")?
        .strip_suffix(".ts")?
        .parse()
        .ok()?;
    (index < SEGMENTS).then(|| ("video/mp2t", segment(number, index, packets)))
}

fn media_playlist() -> String {
    let mut text = String::from(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXT-X-PLAYLIST-TYPE:VOD\n",
    );
    for index in 0..SEGMENTS {
        text.push_str(&format!("#EXTINF:4.0,\nseg-{index}.ts\n"));
    }
    text.push_str("#EXT-X-ENDLIST\n");
    text
}

/// Made-up bytes in packets of 188, each starting with the MPEG-TS sync
/// byte. The same stream and index always give the same bytes.
fn segment(stream: usize, index: usize, packets: usize) -> Vec<u8> {
    let length = (packets + index % 7) * 188;
    let mut bytes: Vec<u8> = (0..length)
        .map(|at| ((at * 31 + index * 89 + stream * 13 + 7) % 251) as u8)
        .collect();
    for packet in bytes.chunks_mut(188) {
        packet[0] = 0x47;
    }
    bytes
}

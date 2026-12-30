//! Records from before failures had facts and jobs had ranges: they load,
//! say what they can, and go on.
//!
//! The texts are what the version before wrote, letter for letter. Only the
//! folders and the port of the server are this test's.

#![allow(clippy::unwrap_used)]

mod support;

use allmedia_core::{Core, DiskFull, DiskProblem, FailureFacts, FailureKind, JobRange, JobState};
use allmedia_store::{JobRecord, Store};
use allmedia_testkit::{ServerConfig, serve};
use support::*;

/// 2 MiB with two connections, paused after 300 KiB of each.
const HALF: &str = r#"{"total":2097152,"etag":"\"v1\"","last_modified":null,"segments":[{"start":0,"end":1048575,"downloaded":307200},{"start":1048576,"end":2097151,"downloaded":307200}]}"#;

const PAIR: &str = r#"{"assembly":{"parts":[{"saved":{"file":{"etag":"\"v\"","last_modified":null,"segments":[{"downloaded":307200,"end":2097151,"start":0},{"downloaded":307200,"end":4194303,"start":2097152},{"downloaded":307200,"end":6291455,"start":4194304},{"downloaded":307200,"end":8388607,"start":6291456}],"total":8388608}},"shape":"file H.264 (MP4)"},{"saved":{"complete":{"bytes":5051}},"shape":"file AAC (M4A)"}],"version":1}}"#;
const PAIR_META: &str = r#"{"title":"Sunset","site":"testsite","format":{"ids":["v","a"],"label":"1080p mp4"},"released":true}"#;

const FULL_META: &str = r#"{"failure":"disk","disk_full":{"needed":1125899915231232,"free":56684756992},"released":true}"#;
const REFUSED_META: &str = r#"{"failure":"server"}"#;
/// The disk had run full while the file was written, so there are no numbers.
const WRITE_META: &str = r#"{"failure":"disk"}"#;

#[tokio::test(flavor = "multi_thread")]
async fn records_of_the_version_before_load_and_go_on() {
    const SIZE: usize = 2048 * KIB;
    let server = serve(ServerConfig::new(SIZE)).await;
    let dir = temp_dir("older");
    let mut cfg = config(&dir);
    cfg.database = Some(dir.join("amd.sqlite3"));
    cfg.resume_on_start = false;
    let downloads = dir.join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();

    let record = |name: &str, state| JobRecord {
        filename: Some(name.into()),
        dest: Some(downloads.join(name)),
        state,
        ..JobRecord::new(server.url(), &downloads)
    };
    let half = JobRecord {
        total: Some(SIZE as u64),
        downloaded: 614_400,
        resume: Some(HALF.into()),
        ..record("file.bin", JobState::Paused)
    };
    let pair = JobRecord {
        total: Some(8_393_659),
        downloaded: 1_233_851,
        resume: Some(PAIR.into()),
        meta: Some(PAIR_META.into()),
        ..record("Sunset.mp4", JobState::Paused)
    };
    let failed = |reason: &str| JobState::Failed {
        reason: reason.into(),
    };
    let full = JobRecord {
        total: Some(1_125_899_906_842_624),
        meta: Some(FULL_META.into()),
        ..record(
            "file (1).bin",
            failed(
                "not enough space on the disk: 1.1 PB needed, 52.7 GB free; free up 1.0 PB and \
                 try again",
            ),
        )
    };
    let refused = JobRecord {
        filename: None,
        dest: None,
        meta: Some(REFUSED_META.into()),
        ..record(
            "",
            failed("server returned 403 Forbidden for http://127.0.0.1:55061/nowhere/x"),
        )
    };
    let code = if cfg!(windows) { 112 } else { 28 };
    let write = JobRecord {
        meta: Some(WRITE_META.into()),
        ..record(
            "file (2).bin",
            failed(&format!(
                "disk error: No space left on device (os error {code})"
            )),
        )
    };
    let ids = [&half, &pair, &full, &refused, &write].map(|rec| rec.id);
    {
        let store = Store::open(&dir.join("amd.sqlite3")).unwrap();
        for rec in [half, pair, full, refused, write] {
            store.insert_job(rec).await.unwrap();
        }
    }
    // The partial file as it was.
    let mut part = vec![0; SIZE];
    for start in [0, SIZE / 2] {
        let there = start..start + 300 * KIB;
        part[there.clone()].copy_from_slice(&server.body[there]);
    }
    std::fs::write(downloads.join("file.bin.amdpart"), part).unwrap();

    let core = Core::spawn(cfg).await.unwrap();
    let [half, pair, full, refused, write] = [
        job(&core, ids[0]).await,
        job(&core, ids[1]).await,
        job(&core, ids[2]).await,
        job(&core, ids[3]).await,
        job(&core, ids[4]).await,
    ];
    let range = |start, end| JobRange {
        start,
        end,
        is_writing: false,
    };
    assert_eq!(
        half.details.ranges.as_deref(),
        Some(&[range(0, 307_200), range(1_048_576, 1_355_776)][..])
    );
    assert_eq!(
        pair.details.ranges.as_deref(),
        Some(
            &[
                range(0, 307_200),
                range(2_097_152, 2_404_352),
                range(4_194_304, 4_501_504),
                range(6_291_456, 6_598_656),
                range(8_388_608, 8_393_659),
            ][..]
        )
    );
    assert_eq!(half.details.facts, FailureFacts::default());
    assert_eq!(pair.details.title.as_deref(), Some("Sunset"));
    // Nobody had asked yet whether its page has others.
    assert_eq!(pair.details.left_out, []);

    assert_eq!(full.details.failure, Some(FailureKind::Disk));
    let room = DiskFull {
        needed: 1_125_899_915_231_232,
        free: 56_684_756_992,
    };
    let disk = DiskProblem::Full { room: Some(room) };
    assert_eq!(full.details.facts.disk, Some(disk));
    // These were only in the words.
    assert_eq!(refused.details.failure, Some(FailureKind::Server));
    assert_eq!(refused.details.facts.status, Some(403));
    let disk = DiskProblem::Full { room: None };
    assert_eq!(write.details.facts.disk, Some(disk));

    let before = server.state.range_log.lock().unwrap().len();
    core.resume(ids[0]).await.unwrap();
    let done = wait_for(&core, ids[0], "completion", is(JobState::Completed)).await;
    assert!(std::fs::read(done.dest.unwrap()).unwrap() == *server.body);
    let asked = ranges_since(&server, before);
    assert!(
        asked.iter().all(|range| range_start(range) >= 300 * KIB),
        "{asked:?}"
    );
    core.shutdown().await.unwrap();
}

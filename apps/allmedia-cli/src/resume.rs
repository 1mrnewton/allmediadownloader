//! Keeps resume state next to the download: `<file>.amdpart` holds the data,
//! `<file>.amdpart.json` the segment map. Delete both to start over.

use std::path::{Path, PathBuf};

use allmedia_engine::ResumeState;

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(suffix);
    p.into()
}

pub(crate) fn part_path(dest: &Path) -> PathBuf {
    with_suffix(dest, ".amdpart")
}

pub(crate) fn state_path(dest: &Path) -> PathBuf {
    with_suffix(dest, ".amdpart.json")
}

/// Loads saved state, but only if the partial data it describes still exists.
pub(crate) fn load(state_path: &Path, part: &Path) -> Option<ResumeState> {
    if !part.exists() {
        return None;
    }
    let text = std::fs::read_to_string(state_path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Writes atomically (temp file + rename), so a crash mid-save never leaves
/// a half-written state file.
pub(crate) fn save(state_path: &Path, state: &ResumeState) -> std::io::Result<()> {
    let tmp = with_suffix(state_path, ".tmp");
    let json = serde_json::to_vec(state).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, state_path)
}

pub(crate) fn clear(state_path: &Path) {
    let _ = std::fs::remove_file(state_path);
}

#[cfg(test)]
mod tests {
    use allmedia_engine::Segment;

    use super::*;

    #[test]
    fn save_load_roundtrip_requires_part_file() {
        let dir = std::env::temp_dir().join(format!("amd-cli-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("file.bin");
        let state = ResumeState {
            total: 10,
            etag: Some("\"x\"".into()),
            last_modified: None,
            segments: vec![Segment {
                start: 0,
                end: 9,
                downloaded: 4,
            }],
        };
        save(&state_path(&dest), &state).unwrap();
        assert_eq!(
            load(&state_path(&dest), &part_path(&dest)),
            None,
            "no part file yet"
        );

        std::fs::write(part_path(&dest), b"0123").unwrap();
        assert_eq!(load(&state_path(&dest), &part_path(&dest)), Some(state));

        clear(&state_path(&dest));
        assert!(!state_path(&dest).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

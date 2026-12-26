use std::time::Duration;

/// How much a picture and the folder may take. [`Limits::default`] is what
/// the app uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The largest file that is accepted, in bytes. No more is read.
    pub file_bytes: usize,
    /// The longest side that is accepted, in points.
    pub side: u32,
    /// The most points that are accepted: width times height, for all frames
    /// of an animation together. Whoever shows the file makes room for four
    /// bytes for each.
    pub points: u64,
    /// Time for one picture, from the first request to the last byte,
    /// redirects included. Waiting for others to finish, pictures or
    /// downloads, does not count.
    pub time: Duration,
    /// Pictures that are fetched at the same time.
    pub at_once: usize,
    /// The same, for one host.
    pub per_host: usize,
    /// What the files in the folder may take together, in bytes. The picture
    /// that was fetched last stays in any case.
    pub folder_bytes: u64,
    /// The most files in the folder.
    pub folder_files: usize,
    /// How long a link is not asked again that leads to nothing (404, 410) or
    /// to something that can't be used.
    pub gone_for: Duration,
    /// How long it is not asked again if the server refused for another
    /// reason (500, 403), was too slow or may have sent half a picture. If it
    /// says itself how long to wait, that counts, up to [`Limits::gone_for`].
    pub refused_for: Duration,
    /// How long an [`Error`](crate::Error) is given again without another
    /// attempt.
    pub failed_for: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            file_bytes: 2 * 1024 * 1024,
            side: 4096,
            points: 16_000_000,
            time: Duration::from_secs(20),
            at_once: 4,
            per_host: 2,
            folder_bytes: 100_000_000,
            folder_files: 5_000,
            gone_for: Duration::from_secs(60 * 60),
            refused_for: Duration::from_secs(5 * 60),
            failed_for: Duration::from_secs(30),
        }
    }
}

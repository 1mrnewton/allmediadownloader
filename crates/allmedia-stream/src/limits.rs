//! How much a server may make a plan or a fetch do.

/// The bounds a plan or a fetch keeps, whatever the server sends.
///
/// A playlist is text from a server nobody vouches for, and every number in
/// it decides how much is downloaded. These limits are checked before
/// anything is trusted: the playlist's own size, what its links come to, how
/// many segments it lists, and how many bytes a piece may bring. All of them
/// hold for a DASH manifest too, which counts as a playlist here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes of playlist text that are read. The default is 16 MiB.
    /// The text is held in memory while it is parsed. A DASH manifest in
    /// another encoding than UTF-8 becomes up to three times as long as it was
    /// sent, so its text has to keep to the limit once more after that.
    pub max_playlist_bytes: u64,
    /// The most bytes a link may have: the playlist's own address, as given
    /// and as it is after redirects, and the link of every piece. The
    /// default is 8 KiB. A server decides where a playlist redirects to,
    /// and every relative link in the playlist is resolved against that
    /// address. The link of a piece's key has the same limit, and so has
    /// every link in the playlist's text, before the playlist is parsed.
    pub max_link_bytes: usize,
    /// The most memory a playlist may take once every link in it is written
    /// out in full, in bytes: twice its text, and for each line that holds a
    /// link twice the playlist's address and the link, because a text that
    /// grows gets up to twice the room it needs. The default is 64 MiB.
    ///
    /// A short relative link takes as much of it as the address it is
    /// resolved against, so a playlist at a long address may list fewer
    /// segments: at the default, 100 000 with an address of up to about 300
    /// bytes, its query not counted. It is counted from the text, before the
    /// playlist is parsed, and errs upwards.
    ///
    /// For a DASH manifest it holds twice: for the text with all that is kept
    /// of it but its elements and attributes, counted as it is read, and then
    /// for the links of the track that is fetched, twice their length.
    pub max_resolved_bytes: u64,
    /// The most segments a media playlist may list. The default is 100 000:
    /// almost a week of six-second segments.
    pub max_segments: usize,
    /// The most bytes one piece may have. The default is 4 GiB. A piece with
    /// a byte range may never have more than its range says, whatever this
    /// limit is.
    pub max_piece_bytes: u64,
    /// The most bytes the whole stream may bring to disk in one fetch, or
    /// `None` for no bound beyond the two above. The default is `None`.
    pub max_total_bytes: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_playlist_bytes: 16 * 1024 * 1024,
            max_link_bytes: 8 * 1024,
            max_resolved_bytes: 64 * 1024 * 1024,
            max_segments: 100_000,
            max_piece_bytes: 4 * 1024 * 1024 * 1024,
            max_total_bytes: None,
        }
    }
}

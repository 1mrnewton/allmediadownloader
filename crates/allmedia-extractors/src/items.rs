//! Not a site: what the videos of a post are known by.
//!
//! A download of one item of a post finds it by its id when the post is read
//! again. The item's place in the post is no id: when another is added in
//! front or taken out, the download would go on with the neighbour. So an id
//! is made of the site's own for the media, or else of the path of its file.
//! One that does change finds nothing, and the download says so.

use std::collections::{HashMap, HashSet};

use allmedia_extract::{
    Url,
    types::{Format, MediaInfo, PlaylistEntry},
};

/// The id of a video of `post`. `media` is what the site calls the video. It
/// is the same for the only video of a post, which may be the last of several.
pub(crate) fn id(post: &str, media: Option<&str>, formats: &[Format]) -> String {
    let media = media.map(str::to_owned);
    let media = media.or_else(|| file(formats, |url| url.path().to_owned()));
    match media {
        Some(media) => format!("{post}-{media}"),
        None => post.to_owned(),
    }
}

/// Makes sure that no two entries of a post have the same id, should a site
/// give one twice. Both have the link to their file in it then.
pub(crate) fn tell_apart(entries: &mut [PlaylistEntry]) {
    let mut videos: Vec<&mut MediaInfo> = entries
        .iter_mut()
        .filter_map(|entry| match entry {
            PlaylistEntry::Media(info) => Some(&mut **info),
            PlaylistEntry::Url { .. } => None,
        })
        .collect();
    let mut uses: HashMap<String, usize> = HashMap::new();
    for video in &videos {
        *uses.entry(video.id.clone()).or_default() += 1;
    }
    for video in videos.iter_mut().filter(|video| uses[&video.id] > 1) {
        if let Some(link) = file(&video.formats, |url| url.as_str().to_owned()) {
            video.id = format!("{}-{link}", video.id);
        }
    }
    // What is the same now is one file listed twice: either is the right one.
    let mut taken = HashSet::new();
    for video in videos {
        let id = video.id.clone();
        let mut n = 2;
        while !taken.insert(video.id.clone()) {
            video.id = format!("{id}-{n}");
            n += 1;
        }
    }
}

/// One of the files, in words. Which one does not depend on their order.
fn file(formats: &[Format], words: fn(&Url) -> String) -> Option<String> {
    formats.iter().map(|format| words(&format.url)).min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use allmedia_extract::util::{new_format, new_media};

    fn format(link: &str) -> Format {
        let url = Url::parse("https://cdn.example/").expect("base");
        new_format("a", url.join(link).expect("url"), "mp4")
    }

    #[test]
    fn made_of_the_sites_id_or_the_file() {
        let formats = [format("/b/1.mp4?token=1"), format("/a/1.mp4?token=1")];
        assert_eq!(id("post", Some("71"), &formats), "post-71");
        assert_eq!(id("post", None, &formats), "post-/a/1.mp4");
        assert_eq!(id("post", None, &[]), "post");
    }

    #[test]
    fn no_two_are_the_same() {
        let video = |id: &str, link: &str| {
            let page = Url::parse("https://site.example/post").expect("url");
            let info = new_media("site", id, "Title", page, vec![format(link)]);
            PlaylistEntry::Media(Box::new(info))
        };
        let picture = PlaylistEntry::Url {
            url: format("/p.jpg").url,
        };
        let mut entries = vec![
            video("post-1", "/one.mp4"),
            picture,
            video("post-2", "/two.mp4"),
            video("post-2", "/three.mp4"),
            video("post-2", "/two.mp4"),
        ];
        tell_apart(&mut entries);
        let ids = entries.iter().filter_map(|entry| match entry {
            PlaylistEntry::Media(info) => Some(info.id.as_str()),
            PlaylistEntry::Url { .. } => None,
        });
        assert_eq!(
            ids.collect::<Vec<_>>(),
            [
                "post-1",
                "post-2-https://cdn.example/two.mp4",
                "post-2-https://cdn.example/three.mp4",
                "post-2-https://cdn.example/two.mp4-2",
            ]
        );
    }
}

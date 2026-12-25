//! Shared Google Drive files. See `docs/extractors/gdrive.md`.

use allmedia_extract::{
    BoxFuture, ExtractCx, ExtractError, Extraction, Extractor, Url, host_matches,
};

const ID: &str = "gdrive";

/// Shared Google Drive files.
#[derive(Debug, Clone, Copy, Default)]
pub struct GoogleDrive;

/// What a Google Drive link points at.
#[derive(Debug, PartialEq, Eq)]
enum Link {
    File {
        id: String,
        /// Links to files shared before late 2021 may carry a second key,
        /// and the file is not found without it.
        resource_key: Option<String>,
    },
    Folder,
}

fn classify(url: &Url) -> Option<Link> {
    if ![
        "drive.google.com",
        "docs.google.com",
        "drive.usercontent.google.com",
    ]
    .iter()
    .any(|host| host_matches(url, host))
    {
        return None;
    }
    let mut parts: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    // `/a/<company domain>/...` is the same link opened from a work account.
    if parts.len() > 2 && parts[0] == "a" {
        parts.drain(..2);
    }
    // `u/<n>` picks one of the signed-in accounts; it can sit at the start
    // or after the first part (`/file/u/0/d/<id>`).
    if let Some(i) = parts.iter().take(2).position(|p| *p == "u")
        && parts.get(i + 1).is_some_and(|n| is_number(n))
    {
        parts.drain(i..i + 2);
    }
    let file = |id: &str| {
        is_file_id(id).then(|| Link::File {
            id: id.to_owned(),
            resource_key: query(url, "resourcekey"),
        })
    };
    match parts.as_slice() {
        ["file", "d", id] | ["file", "d", id, "view" | "edit" | "preview"] => file(id),
        ["open" | "uc" | "download"] => file(&query(url, "id")?),
        ["drive", "folders", _id, ..] | ["drive", "mobile", "folders", _id, ..] => {
            Some(Link::Folder)
        }
        ["folderview" | "embeddedfolderview"] => query(url, "id").map(|_| Link::Folder),
        _ => None,
    }
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// File ids are 28 characters (older files) or 33 and more.
fn is_file_id(s: &str) -> bool {
    s.len() >= 20
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The first non-empty value of query parameter `name`.
fn query(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v.into_owned())
}

impl Extractor for GoogleDrive {
    fn id(&self) -> &'static str {
        ID
    }

    fn matches(&self, url: &Url) -> bool {
        classify(url).is_some()
    }

    fn extract<'a>(
        &'a self,
        _cx: &'a ExtractCx,
        url: &'a Url,
    ) -> BoxFuture<'a, Result<Extraction, ExtractError>> {
        Box::pin(async move {
            match classify(url) {
                Some(Link::Folder) => Err(ExtractError::NotSupported("Google Drive folders")),
                _ => Err(ExtractError::Unsupported(url.clone())),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE_ID: &str = "1Abc-def_GHIjklMNOpqrSTUvwxYZ0123";

    fn url(s: &str) -> Url {
        Url::parse(s).expect("url")
    }

    #[test]
    fn file_links() {
        for link in [
            "https://drive.google.com/file/d/{id}/view?usp=sharing",
            "https://drive.google.com/file/d/{id}/edit?pli=1",
            "https://drive.google.com/file/d/{id}/preview",
            "https://drive.google.com/file/d/{id}",
            "https://drive.google.com/file/u/0/d/{id}/view",
            "https://drive.google.com/a/example.com/file/d/{id}/view",
            "https://docs.google.com/file/d/{id}/edit",
            "https://drive.google.com/open?id={id}",
            "https://drive.google.com/uc?id={id}",
            "https://drive.google.com/uc?export=download&id={id}",
            "https://drive.google.com/u/1/uc?id={id}&export=download",
            "https://docs.google.com/uc?export=download&id={id}",
            "https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t",
            "http://drive.google.com/open?id={id}",
        ] {
            let link = link.replace("{id}", FILE_ID);
            let want = Link::File {
                id: FILE_ID.into(),
                resource_key: None,
            };
            assert_eq!(classify(&url(&link)), Some(want), "{link}");
        }
    }

    #[test]
    fn older_links_keep_their_resource_key() {
        let link = url(&format!(
            "https://drive.google.com/file/d/{FILE_ID}/view?usp=sharing&resourcekey=0-AbC_d"
        ));
        let want = Link::File {
            id: FILE_ID.into(),
            resource_key: Some("0-AbC_d".into()),
        };
        assert_eq!(classify(&link), Some(want));
    }

    #[test]
    fn folder_links() {
        for link in [
            "https://drive.google.com/drive/folders/{id}",
            "https://drive.google.com/drive/folders/{id}?usp=sharing",
            "https://drive.google.com/drive/u/0/folders/{id}",
            "https://drive.google.com/drive/mobile/folders/{id}",
            "https://drive.google.com/folderview?id={id}",
            "https://drive.google.com/embeddedfolderview?id={id}#list",
        ] {
            let link = link.replace("{id}", FILE_ID);
            assert_eq!(classify(&url(&link)), Some(Link::Folder), "{link}");
        }
    }

    #[test]
    fn links_of_others() {
        for link in [
            "https://docs.google.com/document/d/{id}/edit",
            "https://docs.google.com/spreadsheets/d/{id}/edit#gid=0",
            "https://docs.google.com/presentation/d/{id}/edit",
            "https://docs.google.com/forms/d/{id}/viewform",
            "https://drive.google.com/",
            "https://drive.google.com/drive/my-drive",
            "https://drive.google.com/open",
            "https://drive.google.com/uc?id=",
            "https://drive.google.com/file/d/short/view",
            "https://drive.google.com.example/file/d/{id}/view",
            "https://www.google.com/file/d/{id}/view",
        ] {
            let link = link.replace("{id}", FILE_ID);
            assert_eq!(classify(&url(&link)), None, "{link}");
        }
    }
}

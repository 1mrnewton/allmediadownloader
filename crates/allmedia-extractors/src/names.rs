//! What a patch file can change: the one list of names, for the extractors
//! that read the values and for the tool that signs such a file.
//!
//! An extractor reads with the names from here (`name::query_id`), so one that
//! is missing does not compile, and one that nobody reads is a warning.

/// Makes a module for each extractor, named after its id, with a constant for
/// each value it reads, and [`ALL`] of them.
macro_rules! names {
    ($($extractor:ident { $($name:ident),* $(,)? })*) => {
        $(
            #[allow(non_upper_case_globals, reason = "it is the name itself")]
            pub(crate) mod $extractor {
                $(pub(crate) const $name: &str = stringify!($name);)*
            }
        )*

        const ALL: &[(&str, &str)] = &[
            $($((stringify!($extractor), stringify!($name)),)*)*
        ];
    };
}

names! {
    bluesky { api_base, did_directory, picture_ext, signed_in_label }
    dropbox { base_url, password_path, sign_in_title, traffic_text }
    gdrive {
        download_url,
        folder_end,
        folder_entry,
        folder_entry_name,
        folder_list,
        folder_url,
        form_id,
        quota_text,
        quota_title,
        sign_in_host,
    }
    github { api_base, api_version, web_base }
    gitlab { api_base, web_base }
    instagram {
        api_base,
        encoding_key,
        encoding_param,
        fetch_mode,
        fetch_mode_header,
        media_key,
        missing_marker,
        post_path,
        referer,
        shown_key,
        user_agent,
    }
    mediafire {
        api_version,
        base,
        blocked_class,
        button_id,
        chunk_size,
        encoded_attr,
        error_class,
        name_class,
        password_class,
    }
    onedrive { api_base, app_id, page_size, sharepoint_base, token_url }
    pinterest { api_base, field_set, handler }
    reddit { blocked_text, embed_base, image_base, json_suffix, user_agent, video_base, web_base }
    tiktok { detail_key, referer, state_script_id }
    x {
        api_base,
        bearer,
        features,
        field_toggles,
        guest_path,
        operation,
        picture_size,
        query_id,
        variables,
    }
    youtube { language, player_marker, watch_url }
}

/// Every value that a patch file can change, by the id of the extractor and
/// the name of the value. A patch for any other changes nothing.
pub fn patch_names() -> impl Iterator<Item = (&'static str, &'static str)> {
    let services = allmedia_extract::PROTECTED_SERVICES;
    ALL.iter().copied().chain([services])
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs, path::Path};

    use super::*;

    #[test]
    fn every_name_is_that_of_an_extractor_and_there_once() {
        let ids = crate::registry().ids();
        let mut seen = HashSet::new();
        for (extractor, name) in patch_names() {
            assert!(ids.contains(&extractor), "{extractor}");
            assert!(seen.insert((extractor, name)), "{extractor}.{name}");
        }
        assert!(seen.contains(&("x", "query_id")));
        assert!(seen.contains(&("streaming", "domains")));
    }

    /// With a name in quotes, an extractor would read a value that this list
    /// does not know.
    #[test]
    fn the_extractors_read_with_the_names_from_here() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut read = 0;
        for file in fs::read_dir(folder).expect("the sources") {
            let path = file.expect("a source").path();
            let text = fs::read_to_string(&path).expect("a text");
            let code = text.split("#[cfg(test)]\nmod tests").next();
            // However the calls are broken into lines.
            let code: String = code.unwrap_or_default().split_whitespace().collect();
            for call in [".str(ID,", ".get(ID,"] {
                for after in code.split(call).skip(1) {
                    let known = after.starts_with("name::");
                    let start: String = after.chars().take(30).collect();
                    assert!(known, "{}: {call}{start}: see names.rs", path.display());
                    read += 1;
                }
            }
        }
        assert!(read > 50, "{read}");
    }
}

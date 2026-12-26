//! What errors say to the user.

use allmedia_extract::ExtractError;

#[test]
fn what_to_do_instead_ends_the_sentence() {
    let words = |what| ExtractError::NotSupported(what).to_string();
    assert_eq!(words("photo posts"), "photo posts aren't supported yet");
    assert_eq!(
        words("tag pages; open a video and copy its link"),
        "tag pages aren't supported yet; open a video and copy its link"
    );
}

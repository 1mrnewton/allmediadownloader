//! What tells links to one page apart (§5.10.2): "?v=one" and "?v=two". Some
//! sites name the file there and nowhere else, but a query is also where keys
//! travel. So no more of it is shown than it takes, and nothing that may be
//! one.

use std::collections::{HashMap, HashSet};

use allmedia_core::Url;
use gpui::SharedString;

use super::{links::bare_text, names::plain};

/// More parameters than these are not looked at.
const MOST: usize = 32;

/// Parts of the names of those that may be a key, or the signature of a link.
/// "redeem" is OneDrive's: the link that opens the whole folder. "hdnts" and
/// its like are signatures as well.
const SAYS_KEY: [&str; 17] = [
    "auth", "cred", "hash", "hdn", "hmac", "jwt", "key", "md5", "pass", "policy", "pwd", "redeem",
    "secret", "sess", "sig", "ticket", "token",
];

/// Whole names of the same kind, which as a part say nothing: "sid" is a
/// session, and "side" is a side.
const IS_KEY: [&str; 1] = ["sid"];

struct Param {
    /// Empty for what has a value alone.
    name: String,
    /// How many of this name stand before it: "?id=1&id=2" has two.
    nth: usize,
    /// What each of the links has there, in their order.
    values: Vec<Option<SharedString>>,
}

impl Param {
    fn is_id(&self) -> bool {
        let name = self.name.to_ascii_lowercase();
        name == "v" || name.ends_with("id")
    }
}

/// For each of these links, in their order, the part of its query that tells
/// it from the others. It is empty when nothing that may be shown does.
pub(super) fn telling(links: &[&Url]) -> Vec<String> {
    let params = params(links);
    let mut told = vec![String::new(); links.len()];
    let mut apart = 1;
    loop {
        let with = |param: &Param| {
            let read = told.iter().zip(&param.values);
            read.collect::<HashSet<_>>().len()
        };
        // Of equals an id, and then the first.
        let ranked = params.iter().rev().map(|param| (with(param), param));
        let best = ranked.max_by_key(|(apart, param)| (*apart, param.is_id()));
        let Some((more, best)) = best.filter(|(more, _)| *more > apart) else {
            return told;
        };
        apart = more;
        for (told, value) in told.iter_mut().zip(&best.values) {
            let Some(value) = value else {
                continue;
            };
            told.push(if told.is_empty() { '?' } else { '&' });
            if !best.name.is_empty() {
                told.push_str(&best.name);
                told.push('=');
            }
            told.push_str(value);
        }
    }
}

/// The parameters that may be shown, in the order they come up.
fn params(links: &[&Url]) -> Vec<Param> {
    let mut params: Vec<Param> = Vec::new();
    for (at, link) in links.iter().enumerate() {
        let mut before: HashMap<String, usize> = HashMap::new();
        for (name, value) in link.query_pairs().take(MOST) {
            if may_be_a_key(&name) {
                continue;
            }
            // In "?1234" it is the name that counts.
            let (name, value) = if value.is_empty() {
                ("".into(), name)
            } else {
                (name, value)
            };
            let count = before.entry(name.clone().into_owned()).or_default();
            let nth = std::mem::replace(count, *count + 1);
            let is_it = |param: &Param| param.nth == nth && param.name == *name;
            let place = params.iter().position(is_it).unwrap_or(params.len());
            if place == MOST {
                continue;
            }
            if place == params.len() {
                params.push(Param {
                    name: name.into_owned(),
                    nth,
                    values: vec![None; links.len()],
                });
            }
            params[place].values[at] = bare_text(&value);
        }
    }
    params.retain(|param| param.name.is_empty() || plain(&param.name).is_some());
    params
}

fn may_be_a_key(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    SAYS_KEY.iter().any(|says| name.contains(says)) || IS_KEY.contains(&&*name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(links: &[&str]) -> Vec<String> {
        let links: Vec<Url> = links.iter().map(|link| Url::parse(link).unwrap()).collect();
        telling(&links.iter().collect::<Vec<_>>())
    }

    #[test]
    fn as_few_parameters_as_it_takes() {
        for (links, parts) in [
            (
                [
                    "https://a.example/watch?app=tv&v=one&n=1",
                    "https://a.example/watch?app=tv&v=two&n=2",
                ],
                ["?v=one", "?v=two"],
            ),
            // An id says more than a place in a list.
            (
                [
                    "https://a.example/?n=1&clip_id=71",
                    "https://a.example/?n=2&clip_id=72",
                ],
                ["?clip_id=71", "?clip_id=72"],
            ),
            (
                [
                    "https://a.example/?n=1&page=x",
                    "https://a.example/?n=2&page=y",
                ],
                ["?n=1", "?n=2"],
            ),
            // One of them has none, or no name for it.
            (
                ["https://a.example/watch", "https://a.example/watch?v=two"],
                ["", "?v=two"],
            ),
            (
                [
                    "https://a.example/watch?1234",
                    "https://a.example/watch?1235",
                ],
                ["?1234", "?1235"],
            ),
            // As people read it, if they can.
            (
                [
                    "https://a.example/?t=Talk+%26+tea",
                    "https://a.example/?t=Caf%C3%A9",
                ],
                ["?t=Talk & tea", "?t=Café"],
            ),
            (
                [
                    "https://a.example/?t=1%E2%80%AE&u=1",
                    "https://a.example/?t=2%E2%80%AE&u=2",
                ],
                ["?u=1", "?u=2"],
            ),
            (
                [
                    "https://a.example/watch?v=one",
                    "https://a.example/watch?v=one",
                ],
                ["", ""],
            ),
            // The same name twice: each counts for itself.
            (
                [
                    "https://a.example/?id=7&id=1",
                    "https://a.example/?id=7&id=2",
                ],
                ["?id=1", "?id=2"],
            ),
            (
                ["https://a.example/?7&1", "https://a.example/?7&2"],
                ["?1", "?2"],
            ),
        ] {
            assert_eq!(told(&links), parts);
        }
        // What is no link is not cut as one.
        assert_eq!(
            told(&[
                "https://a.example/?t=Track%20%231",
                "https://a.example/?t=Track%20%232",
                "https://a.example/?t=Sun",
            ]),
            ["?t=Track #1", "?t=Track #2", "?t=Sun"]
        );
        // No single one is enough here.
        let links = ["disc=1&n=1", "disc=1&n=2", "disc=2&n=1", "disc=2&n=2"];
        let links = links.map(|query| format!("https://a.example/?by=ama&{query}"));
        assert_eq!(
            told(&links.each_ref().map(String::as_str)),
            ["?disc=1&n=1", "?disc=1&n=2", "?disc=2&n=1", "?disc=2&n=2"]
        );
    }

    #[test]
    fn nothing_that_may_be_a_key_is_told() {
        for name in [
            "authkey",
            "resourcekey",
            "X-Amz-Signature",
            "X-Amz-Credential",
            "access_TOKEN",
            "id_token",
            "auth%6Bey",
            "password",
            "PHPSESSID",
            "redeem",
            "md5",
            "ticket",
            "sid",
            "SID",
        ] {
            let links = ["1", "2"].map(|n| format!("https://a.example/?{name}=hunter{n}"));
            assert_eq!(told(&links.each_ref().map(String::as_str)), ["", ""]);
        }
        assert_eq!(
            told(&["https://a.example/?side=a", "https://a.example/?side=b"]),
            ["?side=a", "?side=b"]
        );
        // A player that is given a link.
        let video = |name: &str, key: &str| {
            format!(
                "https://a.example/embed?url=https%3A%2F%2Fbob%3Ahunter2%40cdn.example%2F{name}\
                 %3Ftoken%3D{key}%26x%3D1&u=ann%3Ahunter2%40a.example"
            )
        };
        assert_eq!(
            told(&[&video("one.mp4", "hunter2"), &video("two.mp4", "hunter3")]),
            [
                "?url=https://cdn.example/one.mp4",
                "?url=https://cdn.example/two.mp4"
            ]
        );
        assert_eq!(
            told(&[&video("one.mp4", "hunter2"), &video("one.mp4", "hunter3")]),
            ["", ""]
        );
    }

    #[test]
    fn a_query_without_end_is_read_in_part() {
        // Each has names of its own.
        let query = |link: usize| {
            let names = (0..200).map(|n| format!("p{link}x{n}=1"));
            names.collect::<Vec<_>>().join("&")
        };
        let links = (0..200).map(|link| format!("https://a.example/?{}", query(link)));
        let links: Vec<Url> = links.map(|link| Url::parse(&link).unwrap()).collect();
        assert_eq!(params(&links.iter().collect::<Vec<_>>()).len(), MOST);
    }
}

//! What can go wrong, said without a word of what was read.
//!
//! A line of a cookies file is a password in all but name. Nothing here holds
//! or prints text from the input, not even the parts that are not values: in
//! a line that is broken, nobody can tell which part is the value.

use std::{fmt, io};

/// Why a list of cookies, or a saved jar, could not be used.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file could not be read or written.
    Io(io::Error),
    /// There is something else in the place of the file: a folder, or a named
    /// pipe, which would have its reader wait for ever.
    NotAFile,
    /// The input is larger than cookies ever are.
    TooLarge {
        /// The most that is read, in bytes.
        limit: usize,
    },
    /// There are more cookies than a list or a jar holds.
    TooManyCookies {
        /// The most there can be.
        limit: usize,
    },
    /// What the extension sent is not a JSON list. What is wrong with one
    /// thing in the list is a [`Reason`].
    NotAList {
        /// Where the JSON stops making sense, counted from 1.
        line: usize,
        /// The place in that line.
        column: usize,
    },
    /// The text does not name one site: it is no host name, or one that many
    /// sites share, such as `com` or `co.uk`.
    NotASite,
    /// There is no cookie of the site that was named.
    NothingForSite,
    /// A saved jar cannot be read.
    Damaged,
    /// The jar was saved by a newer version, in a form this one does not
    /// know.
    Newer {
        /// The version of that form.
        version: u32,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "the cookies file can't be used: {error}"),
            Self::NotAFile => f.write_str("this is not an ordinary file"),
            Self::TooLarge { limit } => write!(
                f,
                "too large for a file of cookies: more than {} MB",
                limit / (1024 * 1024)
            ),
            Self::TooManyCookies { limit } => write!(f, "more than {limit} cookies"),
            Self::NotAList { line, column } => write!(
                f,
                "not a list of cookies in JSON (line {line}, column {column})"
            ),
            Self::NotASite => f.write_str("this is not the name of one site"),
            Self::NothingForSite => f.write_str("there are no cookies of this site in it"),
            Self::Damaged => f.write_str("the saved cookies can't be read"),
            Self::Newer { version } => write!(
                f,
                "the cookies were saved by a newer version (form {version})"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// A cookie that was left out of a [`CookieList`](crate::CookieList): where
/// it stands, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    /// Where the cookie stands in what was read.
    pub place: Place,
    /// Why it was left out.
    pub reason: Reason,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.place, self.reason)
    }
}

/// Where a cookie stands in what was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The line of a `cookies.txt`, counted from 1. Blank lines and comments
    /// count.
    Line(usize),
    /// The place in the extension's list, counted from 1.
    Item(usize),
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Line(number) => write!(f, "line {number}"),
            Self::Item(number) => write!(f, "cookie {number}"),
        }
    }
}

/// Why a cookie was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// The line is not UTF-8 text.
    NotText,
    /// The line does not have the seven fields of a cookie, set apart by
    /// tabs. Six will do: editors cut off the tab before an empty value.
    Fields,
    /// One of the two yes-or-no fields is neither `TRUE` nor `FALSE`.
    Flag,
    /// The expiry date is not a number of seconds.
    Expiry,
    /// What stands in the extension's list is no object, or one that has a
    /// field twice.
    NotAnObject,
    /// A field the browsers always give is not there, is of another kind than
    /// they give it, or is a text that is not Unicode.
    Missing {
        /// The name of the field.
        field: &'static str,
    },
    /// The cookie has no name.
    NoName,
    /// Name and value together are longer than the
    /// [4096 bytes](crate::Cookie::MAX_NAME_AND_VALUE) browsers take, or the
    /// path is longer than [1024](crate::Cookie::MAX_PATH).
    TooLong,
    /// There is a control character, such as a line break, in the name, the
    /// value or the path. In a header it would start a header of its own.
    ControlCharacter,
    /// There is a `;` in the name or the value, or a `=` in the name. It
    /// would make another cookie of the rest.
    Separator,
    /// The path does not start with `/`.
    Path,
    /// The domain is not a host name.
    Domain,
    /// The domain is shared by strangers, such as `com` or `co.uk`.
    PublicSuffix,
    /// The browser keeps the cookie for when its site is shown inside
    /// another.
    OtherPartition,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotText => "not text",
            Self::Fields => "not seven fields with tabs between them",
            Self::Flag => "a field that is neither TRUE nor FALSE",
            Self::Expiry => "the expiry date is not a number",
            Self::NotAnObject => "not an object with the fields of a cookie",
            Self::Missing { field } => return write!(f, "no usable field \"{field}\""),
            Self::NoName => "no name",
            Self::TooLong => "too long",
            Self::ControlCharacter => "a line break or another control character",
            Self::Separator => "a character that ends a name or a value",
            Self::Path => "the path does not start with /",
            Self::Domain => "the domain is not a host name",
            Self::PublicSuffix => "the domain belongs to more than one site",
            Self::OtherPartition => "kept for use inside another site",
        })
    }
}

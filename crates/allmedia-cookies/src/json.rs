//! A JSON list that can't grow without end.

use std::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, SeqAccess, Visitor},
};

use crate::{CookieList, Error};

/// The items of a list, as far as there is a use for them. Those past the
/// limit are skipped while they are read, so a list of millions takes no more
/// memory than one that is just too long.
pub(crate) struct Items<T>(Vec<T>);

impl<T> Items<T> {
    const MAX: usize = CookieList::MAX_COOKIES;

    /// All items, if there are not too many.
    pub(crate) fn all(self) -> Result<Vec<T>, Error> {
        if self.0.len() > Self::MAX {
            return Err(Error::TooManyCookies { limit: Self::MAX });
        }
        Ok(self.0)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Items<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct List<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for List<T> {
            type Value = Items<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Items<T>, A::Error> {
                let mut items = Vec::new();
                while items.len() <= Items::<T>::MAX {
                    match list.next_element()? {
                        Some(item) => items.push(item),
                        None => return Ok(Items(items)),
                    }
                }
                while list.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Items(items))
            }
        }

        deserializer.deserialize_seq(List(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_is_read_to_its_end_and_not_kept() {
        let max = CookieList::MAX_COOKIES;
        let list = |length| format!("[{}0]", "0,".repeat(length - 1));
        let read = |text: &str| serde_json::from_str::<Items<u8>>(text);

        assert_eq!(read(&list(max)).unwrap().all().unwrap().len(), max);
        let long = read(&list(1_000_000)).unwrap();
        assert_eq!(long.0.len(), max + 1);
        assert!(long.all().is_err());
        // The end is still looked at.
        assert!(read(&list(1_000_000).replace(']', "")).is_err());
    }
}

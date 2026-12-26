//! Which items of a list the user wants: the value of `--items`.

use std::fmt;

/// Items by the numbers that `amd info` prints, which start at 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Items {
    All,
    /// The first and the last number of each range. They are in order, and
    /// between any two there is a gap, so one choice is written in one way.
    These(Vec<(usize, usize)>),
}

impl Items {
    /// `all`, or numbers and ranges with commas between them: `1,3-5`.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        if text.trim().eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        let number = |n: &str| n.trim().parse::<usize>().ok();
        let mut ranges = Vec::new();
        for part in text.split(',') {
            let range = match part.split_once('-') {
                Some((first, last)) => number(first).zip(number(last)),
                None => number(part).map(|n| (n, n)),
            };
            match range {
                Some((0, _)) => return Err("the items of a list are counted from 1".into()),
                Some((first, last)) if first > last => {
                    return Err(format!(
                        "the items `{first}-{last}` run backwards; write {last}-{first}"
                    ));
                }
                Some(range) => ranges.push(range),
                None => {
                    return Err(format!(
                        "`{text}` isn't a choice of items like 1,3-5 or all"
                    ));
                }
            }
        }
        Ok(Self::from_ranges(ranges))
    }

    pub(crate) fn from_numbers(numbers: impl IntoIterator<Item = usize>) -> Self {
        Self::from_ranges(numbers.into_iter().map(|n| (n, n)).collect())
    }

    fn from_ranges(mut ranges: Vec<(usize, usize)>) -> Self {
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (first, last) in ranges {
            match merged.last_mut() {
                Some(before) if first <= before.1.saturating_add(1) => {
                    before.1 = before.1.max(last);
                }
                _ => merged.push((first, last)),
            }
        }
        Self::These(merged)
    }

    /// No list, however long, has more than one item of this choice.
    pub(crate) fn is_single(&self) -> bool {
        matches!(self, Self::These(ranges) if matches!(ranges[..], [(first, last)] if first == last))
    }

    /// The numbers in a list of this length, or what is wrong with them.
    pub(crate) fn numbers(&self, count: usize) -> Result<Vec<usize>, String> {
        let ranges = match self {
            Self::All => return Ok((1..=count).collect()),
            Self::These(ranges) => ranges,
        };
        // The last range has the largest number.
        if let Some(&(first, last)) = ranges.last()
            && last > count
        {
            let missing = first.max(count.saturating_add(1));
            let holds = match count {
                1 => "one item".to_owned(),
                n => format!("{n} items"),
            };
            return Err(format!(
                "there is no item {missing}: this link holds {holds}"
            ));
        }
        Ok(ranges
            .iter()
            .flat_map(|&(first, last)| first..=last)
            .collect())
    }
}

impl fmt::Display for Items {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ranges = match self {
            Self::All => return f.write_str("all"),
            Self::These(ranges) => ranges,
        };
        for (n, (first, last)) in ranges.iter().enumerate() {
            let comma = if n > 0 { "," } else { "" };
            write!(f, "{comma}{first}")?;
            if first != last {
                write!(f, "-{last}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn one_choice_is_written_in_one_way() {
        for (text, want) in [
            ("all", "all"),
            (" ALL ", "all"),
            ("3", "3"),
            ("1,3-5", "1,3-5"),
            ("3 - 5, 1", "1,3-5"),
            ("5,4,3,1,1", "1,3-5"),
            ("2-9,3-4,10", "2-10"),
            ("7-7", "7"),
            ("1-18446744073709551615,3", "1-18446744073709551615"),
        ] {
            assert_eq!(Items::parse(text).unwrap().to_string(), want, "{text:?}");
        }
        assert_eq!(Items::from_numbers([4, 1, 5]).to_string(), "1,4-5");
    }

    #[test]
    fn what_is_no_choice_is_refused() {
        for (text, want) in [
            ("0", "counted from 1"),
            ("1,0-3", "counted from 1"),
            ("5-3", "write 3-5"),
            ("", "like 1,3-5 or all"),
            ("1,", "like 1,3-5 or all"),
            ("3-", "like 1,3-5 or all"),
            ("-3", "like 1,3-5 or all"),
            ("1-2-3", "like 1,3-5 or all"),
            ("one", "like 1,3-5 or all"),
            ("1.5", "like 1,3-5 or all"),
            ("all,1", "like 1,3-5 or all"),
            ("99999999999999999999", "like 1,3-5 or all"),
        ] {
            let words = Items::parse(text).unwrap_err();
            assert!(words.contains(want), "{text:?}: {words}");
        }
    }

    #[test]
    fn the_numbers_are_those_of_the_list() {
        let numbers = |text, count| Items::parse(text).unwrap().numbers(count);
        assert_eq!(numbers("4-5,2", 5), Ok(vec![2, 4, 5]));
        assert_eq!(numbers("all", 3), Ok(vec![1, 2, 3]));
        for (text, count, words) in [
            ("9", 5, "there is no item 9: this link holds 5 items"),
            ("1,4-9", 5, "there is no item 6: this link holds 5 items"),
            ("2", 1, "there is no item 2: this link holds one item"),
            // Nobody waits for a number like this to be counted to.
            (
                "1-18446744073709551615",
                2,
                "there is no item 3: this link holds 2 items",
            ),
        ] {
            assert_eq!(numbers(text, count), Err(words.into()), "{text}");
        }
    }

    #[test]
    fn only_one_number_is_a_single_item() {
        for (text, single) in [("3", true), ("3-3,3", true), ("3-4", false), ("1,3", false)] {
            assert_eq!(Items::parse(text).unwrap().is_single(), single, "{text}");
        }
        assert!(!Items::All.is_single());
    }
}

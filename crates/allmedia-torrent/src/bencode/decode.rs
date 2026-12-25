//! The decoder.

use super::error::{Error, ErrorKind};
use super::value::{Kind, Value};

/// Decodes `input`, which must be exactly one value.
///
/// ```
/// use allmedia_torrent::bencode;
///
/// let value = bencode::decode(b"4:spam").unwrap();
/// assert_eq!(value.as_bytes(), Some(&b"spam"[..]));
/// assert!(bencode::decode(b"4:spam!").is_err());
/// ```
pub fn decode(input: &[u8]) -> Result<Value<'_>, Error> {
    let (value, rest) = decode_prefix(input)?;
    if rest.is_empty() {
        Ok(value)
    } else {
        Err(Error::new(ErrorKind::TrailingBytes, value.raw().len()))
    }
}

/// Decodes the one value `input` starts with and returns it with the bytes
/// that follow.
///
/// For messages that carry a bencoded header followed by raw data.
///
/// ```
/// use allmedia_torrent::bencode;
///
/// let (value, rest) = bencode::decode_prefix(b"i7edata").unwrap();
/// assert_eq!(value.as_int(), Some(7));
/// assert_eq!(rest, b"data");
/// ```
pub fn decode_prefix(input: &[u8]) -> Result<(Value<'_>, &[u8]), Error> {
    let mut parser = Parser { input, position: 0 };
    let value = parser.value()?;
    Ok((value, &input[parser.position..]))
}

struct Parser<'a> {
    input: &'a [u8],
    /// Always at most `input.len()`.
    position: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.position).copied()
    }

    fn error(&self, kind: ErrorKind) -> Error {
        Error::new(kind, self.position)
    }

    fn value(&mut self) -> Result<Value<'a>, Error> {
        let start = self.position;
        let kind = match self.peek() {
            None => return Err(self.error(ErrorKind::UnexpectedEnd)),
            Some(b'i') => {
                self.position += 1;
                Kind::Int(self.integer()?)
            }
            Some(b'0'..=b'9') => Kind::Bytes(self.byte_string()?),
            Some(other) => return Err(self.error(ErrorKind::UnexpectedByte(other))),
        };
        Ok(Value {
            raw: &self.input[start..self.position],
            kind,
        })
    }

    /// The rest of an integer, after its `i`.
    fn integer(&mut self) -> Result<i64, Error> {
        let start = self.position;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.position += 1;
        }
        let digits_start = self.position;
        // Collected as a negative number, because the negative half of i64
        // reaches one further than the positive half.
        let mut number: i64 = 0;
        loop {
            match self.peek() {
                Some(digit @ b'0'..=b'9') => {
                    number = number
                        .checked_mul(10)
                        .and_then(|number| number.checked_sub(i64::from(digit - b'0')))
                        .ok_or(Error::new(ErrorKind::IntegerOverflow, start))?;
                    self.position += 1;
                }
                Some(b'e') => break,
                Some(other) => return Err(self.error(ErrorKind::UnexpectedByte(other))),
                None => return Err(self.error(ErrorKind::UnexpectedEnd)),
            }
        }
        let digits = &self.input[digits_start..self.position];
        if digits.is_empty() {
            return Err(Error::new(ErrorKind::EmptyInteger, start));
        }
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(Error::new(ErrorKind::LeadingZero, start));
        }
        if negative && number == 0 {
            return Err(Error::new(ErrorKind::NegativeZero, start));
        }
        self.position += 1; // the `e`
        if negative {
            Ok(number)
        } else {
            number
                .checked_neg()
                .ok_or(Error::new(ErrorKind::IntegerOverflow, start))
        }
    }

    /// A byte string, from the first digit of its length.
    fn byte_string(&mut self) -> Result<&'a [u8], Error> {
        let start = self.position;
        let mut length: usize = 0;
        loop {
            match self.peek() {
                Some(digit @ b'0'..=b'9') => {
                    // A length that does not even fit in a usize is past the end.
                    length = length
                        .checked_mul(10)
                        .and_then(|length| length.checked_add(usize::from(digit - b'0')))
                        .ok_or(Error::new(ErrorKind::StringPastEnd, start))?;
                    self.position += 1;
                }
                Some(b':') => break,
                Some(other) => return Err(self.error(ErrorKind::UnexpectedByte(other))),
                None => return Err(self.error(ErrorKind::UnexpectedEnd)),
            }
        }
        let digits = &self.input[start..self.position];
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(Error::new(ErrorKind::LeadingZero, start));
        }
        self.position += 1; // the `:`
        let left = self.input.len() - self.position;
        if length > left {
            return Err(Error::new(ErrorKind::StringPastEnd, start));
        }
        let bytes = &self.input[self.position..self.position + length];
        self.position += length;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind_of(input: &[u8]) -> ErrorKind {
        decode(input).unwrap_err().kind()
    }

    #[test]
    fn integers() {
        assert_eq!(decode(b"i0e").unwrap().as_int(), Some(0));
        assert_eq!(decode(b"i3e").unwrap().as_int(), Some(3));
        assert_eq!(decode(b"i-3e").unwrap().as_int(), Some(-3));
        assert_eq!(
            decode(b"i1234567890e").unwrap().as_int(),
            Some(1_234_567_890)
        );
    }

    #[test]
    fn integers_reach_both_ends_of_i64_and_no_further() {
        assert_eq!(
            decode(b"i9223372036854775807e").unwrap().as_int(),
            Some(i64::MAX)
        );
        assert_eq!(
            decode(b"i-9223372036854775808e").unwrap().as_int(),
            Some(i64::MIN)
        );
        assert_eq!(
            kind_of(b"i9223372036854775808e"),
            ErrorKind::IntegerOverflow
        );
        assert_eq!(
            kind_of(b"i-9223372036854775809e"),
            ErrorKind::IntegerOverflow
        );
        let huge = format!("i{}e", "9".repeat(4000));
        assert_eq!(kind_of(huge.as_bytes()), ErrorKind::IntegerOverflow);
    }

    #[test]
    fn integers_with_a_leading_zero_are_rejected() {
        assert_eq!(kind_of(b"i03e"), ErrorKind::LeadingZero);
        assert_eq!(kind_of(b"i00e"), ErrorKind::LeadingZero);
        assert_eq!(kind_of(b"i-03e"), ErrorKind::LeadingZero);
        let zeros = format!("i{}e", "0".repeat(4000));
        assert_eq!(kind_of(zeros.as_bytes()), ErrorKind::LeadingZero);
    }

    #[test]
    fn minus_zero_is_rejected() {
        let error = decode(b"i-0e").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NegativeZero);
        assert_eq!(error.offset(), 1);
    }

    #[test]
    fn integers_without_digits_are_rejected() {
        assert_eq!(kind_of(b"ie"), ErrorKind::EmptyInteger);
        assert_eq!(kind_of(b"i-e"), ErrorKind::EmptyInteger);
    }

    #[test]
    fn integers_with_other_bytes_are_rejected() {
        assert_eq!(kind_of(b"i+3e"), ErrorKind::UnexpectedByte(b'+'));
        assert_eq!(kind_of(b"i3-e"), ErrorKind::UnexpectedByte(b'-'));
        assert_eq!(kind_of(b"i--3e"), ErrorKind::UnexpectedByte(b'-'));
        assert_eq!(kind_of(b"i 3e"), ErrorKind::UnexpectedByte(b' '));
        assert_eq!(kind_of(b"i3.5e"), ErrorKind::UnexpectedByte(b'.'));
        assert_eq!(kind_of(b"i0x1e"), ErrorKind::UnexpectedByte(b'x'));
    }

    #[test]
    fn integers_cut_short_are_rejected() {
        assert_eq!(kind_of(b"i"), ErrorKind::UnexpectedEnd);
        assert_eq!(kind_of(b"i-"), ErrorKind::UnexpectedEnd);
        assert_eq!(kind_of(b"i12"), ErrorKind::UnexpectedEnd);
    }

    #[test]
    fn strings_borrow_from_the_input() {
        let input = b"4:spam".to_vec();
        let value = decode(&input).unwrap();
        let bytes = value.as_bytes().unwrap();
        assert_eq!(bytes, b"spam");
        assert!(std::ptr::eq(bytes.as_ptr(), input[2..].as_ptr()));
        assert_eq!(value.as_str(), Some("spam"));
    }

    #[test]
    fn strings_may_be_empty_or_hold_any_bytes() {
        assert_eq!(decode(b"0:").unwrap().as_bytes(), Some(&b""[..]));
        let value = decode(b"3:\xff\x00e").unwrap();
        assert_eq!(value.as_bytes(), Some(&b"\xff\x00e"[..]));
        assert_eq!(value.as_str(), None);
        assert_eq!(value.as_int(), None);
    }

    #[test]
    fn a_string_longer_than_the_data_is_rejected() {
        let error = decode(b"5:spam").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::StringPastEnd);
        assert_eq!(error.offset(), 0);
        assert_eq!(kind_of(b"1:"), ErrorKind::StringPastEnd);
        // Lengths near and past the largest usize must not wrap around.
        assert_eq!(kind_of(b"18446744073709551615:a"), ErrorKind::StringPastEnd);
        assert_eq!(kind_of(b"18446744073709551616:a"), ErrorKind::StringPastEnd);
        let huge = format!("{}:a", "9".repeat(4000));
        assert_eq!(kind_of(huge.as_bytes()), ErrorKind::StringPastEnd);
    }

    #[test]
    fn a_length_with_a_leading_zero_is_rejected() {
        assert_eq!(kind_of(b"04:spam"), ErrorKind::LeadingZero);
        assert_eq!(kind_of(b"00:"), ErrorKind::LeadingZero);
    }

    #[test]
    fn strings_cut_short_are_rejected() {
        assert_eq!(kind_of(b"4"), ErrorKind::UnexpectedEnd);
        assert_eq!(kind_of(b"4spam"), ErrorKind::UnexpectedByte(b's'));
        assert_eq!(kind_of(b"-1:a"), ErrorKind::UnexpectedByte(b'-'));
    }

    #[test]
    fn empty_input_and_stray_bytes_are_rejected() {
        assert_eq!(kind_of(b""), ErrorKind::UnexpectedEnd);
        assert_eq!(kind_of(b"e"), ErrorKind::UnexpectedByte(b'e'));
        assert_eq!(kind_of(b"x"), ErrorKind::UnexpectedByte(b'x'));
        assert_eq!(kind_of(b":"), ErrorKind::UnexpectedByte(b':'));
    }

    #[test]
    fn bytes_after_the_value_are_rejected() {
        let error = decode(b"i1ei2e").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TrailingBytes);
        assert_eq!(error.offset(), 3);
        assert_eq!(kind_of(b"4:spam\n"), ErrorKind::TrailingBytes);
    }

    #[test]
    fn a_prefix_leaves_the_rest() {
        let (value, rest) = decode_prefix(b"4:spami1e").unwrap();
        assert_eq!(value.raw(), b"4:spam");
        assert_eq!(rest, b"i1e");
        let (_, rest) = decode_prefix(b"i1e").unwrap();
        assert!(rest.is_empty());
    }

    #[test]
    fn raw_is_the_bytes_of_the_value() {
        assert_eq!(decode(b"i-42e").unwrap().raw(), b"i-42e");
        assert_eq!(decode(b"0:").unwrap().raw(), b"0:");
    }

    #[test]
    fn debug_output_is_readable() {
        assert_eq!(format!("{:?}", decode(b"i-42e").unwrap()), "-42");
        assert_eq!(
            format!("{:?}", decode(b"3:a\"\xff").unwrap()),
            r#""a\"\xff""#
        );
    }
}

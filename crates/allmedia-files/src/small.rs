//! Files that are small unless something is wrong with them.

use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// All of the file at `path`, or `None` if there is none.
///
/// One that is longer than `most` bytes is an error of the kind
/// [`FileTooLarge`](io::ErrorKind::FileTooLarge), and no more than that is
/// read of it. So whoever gets bytes has all of them, never a text that was
/// cut.
pub fn read(path: &Path, most: usize) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    let mut bytes = Vec::new();
    // Not by the size that the system tells: the file may be growing. One byte
    // more than allowed is enough to know.
    let most = most as u64;
    file.take(most.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("the file is larger than {most} bytes"),
        ));
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::testing::Folder;

    #[test]
    fn a_file_is_read_whole_or_not_at_all() {
        let temp = Folder::new("small");
        let path = temp.join("note");
        assert_eq!(read(&path, 5).unwrap(), None);
        for text in ["", "12345"] {
            fs::write(&path, text).unwrap();
            assert_eq!(read(&path, 5).unwrap().unwrap(), text.as_bytes());
        }
        fs::write(&path, "123456").unwrap();
        let error = read(&path, 5).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(error.to_string(), "the file is larger than 5 bytes");
        assert_eq!(read(&path, usize::MAX).unwrap().unwrap(), b"123456");
        // A folder is no file.
        assert!(read(temp.as_ref(), 5).is_err());
    }
}

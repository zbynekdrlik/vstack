//! The names of senders, and what Spout keeps about them in memory that every program can open:
//!
//! - the list [`LIST`] of all names, each in a field of [`FIELD`] bytes ([`listed`]);
//! - an [`Entry`] for each sender under the sender's own name.
//!
//! Each has a lock, [`lock_of`], and so have the pictures of a sender, [`lock_of_the_picture`].
//!
//! `spout-out` sends and `spout-in` receives; both read it here. On Windows `senders`, `entry` and
//! `glance` ask the computer, the rest calls nothing of it.

#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(unsafe_code)] // calls of Windows
mod win;

#[cfg(windows)]
pub use win::{entry, glance, has_entry, senders};

/// The list of all senders. A sender has its entry under its own name, so none may have this one.
pub const LIST: &str = "SpoutSenderNames";

/// The bytes that a name has in the list.
pub const FIELD: usize = 256;

/// The bytes of an entry.
#[cfg(any(windows, test))]
const ENTRY: usize = 280;
/// Where in it the path of the program is.
#[cfg(any(windows, test))]
const PROGRAM: std::ops::Range<usize> = 20..276;

/// The name of the lock of what has the name `name` in the shared memory.
pub fn lock_of(name: &str) -> String {
    format!("{name}_mutex")
}

/// The name of the lock that a program holds while it writes or reads a picture of this sender.
pub fn lock_of_the_picture(sender: &str) -> String {
    format!("{sender}_SpoutAccessMutex")
}

/// The names in the list, read as the library reads it: up to the first field that is empty, begins
/// with something else than ASCII, or has no end.
pub fn listed(list: &[u8]) -> Vec<String> {
    let name = |field: &[u8; FIELD]| {
        let end = field.iter().position(|&byte| byte == 0)?;
        let is_one = end > 0 && field[0].is_ascii();
        is_one.then(|| String::from_utf8_lossy(&field[..end]).into_owned())
    };
    list.as_chunks().0.iter().map_while(name).collect()
}

/// What Spout says about one sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The handle of its picture on the graphics card. It has 32 bits in Spout.
    pub handle: u32,
    pub width: u32,
    pub height: u32,
    /// The `DXGI_FORMAT` of its points; 87 is BGRA with 8 bits.
    pub format: u32,
    /// The path of the program that sends.
    pub program: String,
}

impl Entry {
    /// `None` when it is cut short. What comes after it is not looked at: a piece of shared memory
    /// is never smaller than a page.
    #[cfg(any(windows, test))]
    fn read(bytes: &[u8]) -> Option<Entry> {
        let entry: &[u8; ENTRY] = bytes.first_chunk()?;
        let numbers = entry.as_chunks().0;
        let number = |place: usize| u32::from_le_bytes(numbers[place]);
        let program = &entry[PROGRAM];
        let end = program.iter().position(|&byte| byte == 0);
        let program = &program[..end.unwrap_or(program.len())];
        Some(Entry {
            handle: number(0),
            width: number(1),
            height: number(2),
            format: number(3),
            program: String::from_utf8_lossy(program).into_owned(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NamesError {
    #[error("{call} failed ({code:#010x})")]
    Windows { call: &'static str, code: u32 },
    #[error("what Spout says about {name:?} cannot be read: {why}")]
    Entry { name: String, why: &'static str },
}

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: there is no shared memory with this name. That is no
/// failure, there is just no such sender.
#[cfg(any(windows, test))]
fn is_missing(code: u32) -> bool {
    code == 0x8007_0002
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_shared_has_a_lock_with_its_name() {
        assert_eq!(lock_of(LIST), "SpoutSenderNames_mutex");
        assert_eq!(lock_of("wall-songs TXT"), "wall-songs TXT_mutex");
        assert_eq!(lock_of_the_picture("TXT"), "TXT_SpoutAccessMutex");
    }

    /// The list as Spout writes it: every name with a zero after it, the rest empty.
    fn list(names: &[&[u8]], fields: usize) -> Vec<u8> {
        let mut list = vec![0; fields * FIELD];
        for (field, name) in list.chunks_mut(FIELD).zip(names) {
            field[..name.len()].copy_from_slice(name);
        }
        list
    }

    #[test]
    fn the_list_ends_at_the_first_empty_field() {
        assert_eq!(
            listed(&list(&[b"Arena", b"TXT", b"BG"], 64)),
            ["Arena", "TXT", "BG"]
        );
        assert_eq!(
            listed(&list(&[b"A", b"", b"B"], 4)),
            ["A"],
            "B is an old one"
        );
        assert!(listed(&list(&[], 64)).is_empty());
        assert!(listed(&[]).is_empty());
    }

    #[test]
    fn a_field_that_the_library_does_not_read_ends_the_list() {
        for first in [0x80, 0xC3, 0xFF] {
            let list = list(&[b"A", &[first, b'b'], b"C"], 3);
            assert_eq!(listed(&list), ["A"], "{first:#x}");
        }
        // The last byte below them is read, and so is a name that fills its field.
        let full = [b'n'; FIELD - 1];
        let names = listed(&list(&[b"\x7fb", &full, b"C"], 3));
        assert_eq!((names[0].as_str(), names[1].len()), ("\u{7f}b", 255));
        assert_eq!(names[2], "C");
        assert_eq!(
            listed(&list(&[b"A", &[b'z'; FIELD], b"C"], 3)),
            ["A"],
            "without an end"
        );
    }

    #[test]
    fn half_a_field_is_none() {
        let list = list(&[b"A", b"B"], 2);
        assert_eq!(listed(&list[..FIELD + 10]), ["A"]);
        assert!(listed(&list[..FIELD - 1]).is_empty());
    }

    /// A page of shared memory with an entry in which every number is another one.
    fn entry(program: &[u8]) -> Vec<u8> {
        let mut page = vec![0; 4096];
        for (at, number) in [
            (0, 0xC000_1A42_u32),
            (4, 1920),
            (8, 1080),
            (12, 87),
            (16, 5),
        ] {
            page[at..at + 4].copy_from_slice(&number.to_le_bytes());
        }
        page[20..20 + program.len()].copy_from_slice(program);
        page[276..280].copy_from_slice(&[b'!'; 4]);
        page
    }

    #[test]
    fn an_entry_has_the_picture_and_the_program() {
        let page = entry(b"C:\\songs\\wall-songs.exe\0old");
        let read = Entry::read(&page).unwrap();
        let expected = Entry {
            handle: 0xC000_1A42,
            width: 1920,
            height: 1080,
            format: 87,
            program: "C:\\songs\\wall-songs.exe".into(),
        };
        assert_eq!(read, expected);
        assert_eq!(Entry::read(&page[..280]), Some(expected));
        assert_eq!(Entry::read(&page[..279]), None);
        let long = Entry::read(&entry(&[b'p'; 256])).unwrap();
        assert_eq!(long.program, "p".repeat(256), "a path that fills its field");
    }

    #[test]
    fn only_a_missing_file_means_that_there_is_no_sender() {
        assert!(is_missing(0x8007_0002));
        for code in [0x8007_0005, 2, 0] {
            assert!(!is_missing(code), "{code:#x}");
        }
    }
}

//! Hash data with many algorithms in a single pass.
//!
//! ```
//! use hasher::{Algorithm, Hasher};
//!
//! let algorithms = ["sha256", "blake3", "shake256_1024", "crc32c"]
//!     .iter()
//!     .map(|name| Algorithm::parse(name))
//!     .collect::<Result<Vec<_>, _>>()?;
//!
//! let mut hasher = Hasher::new(algorithms);
//! let (size, digests) = hasher.hash_reader(&b"hello"[..])?;
//!
//! assert_eq!(size, 5);
//! assert_eq!(
//!     digests.hex("sha256").unwrap(),
//!     "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
//! );
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! [`Algorithm`] names a hash function; the built-in ones are listed by
//! [`Algorithm::builtin`] and anything else can be plugged in through
//! [`Algorithm::custom`] and the [`HashFunction`] trait. [`Hasher`] feeds one
//! stream of input to any number of them, spreading the work over threads
//! when the input is large enough to be worth it.

use std::fmt;
use std::io;

mod algorithm;
mod multi;

pub use algorithm::{is_valid_name, Algorithm, HashFunction, Kind, MAX_NAME_LEN, MAX_XOF_OUTPUT};
pub use multi::{open_regular, open_regular_no_follow, Digests, Hasher};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The file was modified while it was being read.
    FileChanged,
    /// The path does not name a regular file.
    NotAFile,
    /// No built-in algorithm has this name.
    UnknownAlgorithm(String),
    /// The algorithm name or its parameters are not acceptable.
    InvalidAlgorithm(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::FileChanged => f.write_str("file was modified while it was being read"),
            Error::NotAFile => f.write_str("not a regular file"),
            Error::UnknownAlgorithm(name) => write!(f, "unknown algorithm: {name}"),
            Error::InvalidAlgorithm(why) => write!(f, "invalid algorithm {why}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

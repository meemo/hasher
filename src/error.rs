//! The command line program's error type: a message for the user.

use std::fmt::Display;

/// An error that ends the run. Anything printable converts into it, so `?`
/// works on I/O, database and hashing errors alike.
#[derive(Debug)]
pub struct Failure(pub String);

impl<E: Display> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Failure>;

/// Build a [`Failure`] with `format!` syntax.
macro_rules! failure {
    ($($arg:tt)*) => {
        $crate::error::Failure(format!($($arg)*))
    };
}
pub(crate) use failure;

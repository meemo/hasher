//! Algorithm names come from the command line, config files and the column
//! names of databases. Whatever parses must be a plain identifier (it ends
//! up in SQL) of bounded output size, and must produce what it promises.
#![no_main]

use hasher::{is_valid_name, Algorithm, MAX_XOF_OUTPUT};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|name: &str| {
    let Ok(algorithm) = Algorithm::parse(name) else {
        return;
    };
    assert!(is_valid_name(algorithm.name()), "{name:?}");
    assert!(
        (1..=MAX_XOF_OUTPUT).contains(&algorithm.output_len()),
        "{name:?}"
    );
    assert_eq!(
        Algorithm::parse(algorithm.name()).unwrap().output_len(),
        algorithm.output_len()
    );

    let mut state = algorithm.hasher();
    state.update(name.as_bytes());
    assert_eq!(state.finalize_reset().len(), algorithm.output_len());
});

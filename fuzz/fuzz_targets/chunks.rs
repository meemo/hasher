//! However the input is cut up and however many threads share the work, the
//! digests are those of the whole input, and a hasher is clean afterwards.
#![no_main]

use hasher::{Algorithm, Hasher};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    let [first, second, threads, cuts, data @ ..] = input else {
        return;
    };
    let all: Vec<Algorithm> = Algorithm::builtin().collect();
    let chosen = [
        all[*first as usize % all.len()].clone(),
        all[*second as usize % all.len()].clone(),
    ];

    let expected = Hasher::new(chosen.iter().cloned()).hash_bytes(data);

    let mut hasher = Hasher::new(chosen.iter().cloned()).with_threads(*threads as usize % 4);
    for _ in 0..2 {
        let step = (*cuts as usize % 67) + 1;
        for chunk in data.chunks(step) {
            hasher.update(chunk);
        }
        assert!(hasher.finalize() == expected);
    }
    assert!(hasher.hash_reader(data).unwrap().1 == expected);
});

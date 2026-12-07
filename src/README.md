# Source Structure

The crate is a library (the hashing) and a binary built on it (files, databases, the command line).

## Library

- `lib.rs` — Public API and the error type
- `algorithm.rs` — `Algorithm`, the `HashFunction` trait and the table of built-in algorithms
- `multi.rs` — `Hasher`: many algorithms over one pass of the input, on several threads for large inputs

Adding an algorithm is one line in the `BUILTIN` table in `algorithm.rs`: `fixed!` for a RustCrypto digest, `xof!` for
an extendable-output function, `checksum!` with a small adapter for anything else. Its name becomes the `--algo`
name, the JSON key and the database column, and the tests in that file pick it up automatically.

## Binary

- `main.rs` — Entry point, logging, exit status
- `cli.rs` — Command line definition (clap)
- `config.rs` — Config file, merged with the command line into `Settings`
- `db.rs` — The database: SQLite, PostgreSQL and MySQL through one code path
- `pool.rs` — Worker pool for processing several files at once
- `error.rs` — The binary's error type
- `commands/mod.rs` — What the commands share: directory walking, JSON output
- `commands/hash.rs`, `verify.rs`, `copy.rs` — The commands

Hashing and file IO are synchronous. Only `db.rs` touches the async database driver, on a private single-threaded
runtime, and all database access happens on the main thread.

## Tests

- Unit tests sit next to the code they test.
- `tests/cli.rs` runs the built binary end to end.

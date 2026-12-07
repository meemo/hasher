# TODO

## Higher Priority

- Add a lockfile for directories currently being hashed
  - Ensuring 2 instances of hasher don't hash the same major directory
  - Lockfile will contain the required information to resume an interrupted run
  - Make sure there's both *nix-like and windows support
- Skip files that are already recorded with the same size and a newer `hashed_at` than their modification time, so an
  interrupted or repeated run only hashes what is new

- Security hardening left after the 0.9.0 review
  - Run `cargo audit` in CI (it was clean when 0.9.0 was prepared)
  - Decide whether `./config.toml` should still be picked up implicitly, or renamed to something hasher-specific
  - Fuzz the config file and database URL handling too; those live in the binary, out of reach of the `fuzz/`
    targets, and have unit tests only
  - `-L` on Windows only refuses a link in the last path component
  - Test on real Windows. 0.9.0 was tested as 32-bit and 64-bit Windows builds under Wine only, which says nothing
    about NTFS permissions or files held open by other programs

## Lower Priority

- Add CI for tests, `cargo fmt --check` and `cargo clippy`, including a PostgreSQL and a MariaDB service
- `verify` loads the whole table into memory; stream it for very large databases
- Progress bar / ETA for large directory hashing
- Commit pending rows on Ctrl-C instead of losing up to a second of them
- Windows: `copy` cannot replace a read-only destination file (the rename is refused) and has not been tried on
  files that are in use
- Faster SHA-256 on CPUs without SHA extensions (the portable implementation is about half the speed of OpenSSL's)
- More algorithms: cSHAKE and other customisable functions need a way to pass parameters; `sha1-checked` once it has a
  stable release
- Publish rustdoc for the library

## Completed (0.9.0)

- [x] Focused rewrite: `download`, compression on write and retries removed
- [x] Database, table and columns are created automatically
- [x] PostgreSQL and MySQL/MariaDB support
- [x] XOFs (SHAKE, TurboSHAKE, KangarooTwelve, Ascon-XOF128, extended BLAKE3) with selectable output length
- [x] Algorithms pluggable through a trait instead of a fixed enum
- [x] bash-hash, Kupyna, BLAKE3, JH, Skein, Ascon-Hash256, SHA-512/224, SHA-512/256
- [x] CRC32C, CRC64, Adler-32, xxHash
- [x] `crc32` in the conventional byte order (breaking; see the changelog)
- [x] Algorithm selection on the command line (`--algo`, `--all-algos`)
- [x] Config file not required
- [x] Bounded memory use; streaming everywhere
- [x] Process several files at once (`--jobs`)
- [x] `verify` checks every stored hash and sets the exit status
- [x] `copy` hashes in the same pass and writes atomically
- [x] End-to-end tests in `cargo test`, replacing `test.py`

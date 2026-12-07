# Changelog/Version History

## 0.9.0: Focused rewrite

A rewrite that brings hasher back to its core: hashing files, recording the hashes, verifying them. The library and
the program were rebuilt on a smaller design; `download`, compression on write and their options are gone. Existing
config files keep working, and so do existing databases once their `crc32` column is converted (see below).

### Breaking changes

**`crc32` changed byte order. Existing databases need a one-time conversion.**

Every earlier release stored and printed `crc32` least significant byte first: `86a61036` for a file whose CRC32
every other tool gives as `3610a686`. From 0.9.0 it is most significant byte first, like everywhere else.

`crc32` values recorded by earlier versions therefore no longer match. `verify` reports those rows as mismatches,
with a `note` saying that the stored value is in the old byte order. It deliberately does not accept both orders:
that would double the chance of a damaged file passing a 32-bit checksum by accident. The other hashes in those
rows are unaffected (`verify -a sha256` checks them alone).

Convert a table **once**, with the statement for your database in
[database.md](database.md#converting-crc32-from-before-09). Running it a second time would turn the values back.

**The exit status now reports failures.** `hash`, `verify` and `copy` used to exit with 0 whenever the run got to
the end, even if files could not be read or failed verification. Now: 0 when everything succeeded, 1 when some
files could not be processed or failed verification, 2 when the run could not be carried out (bad arguments,
database not reachable, `--fail-fast` hit an error). Scripts that treated any non-zero status as a crash, or that
relied on 0 after a failed verification, need a look.

**The library API is new.** `Hasher` is now built from a list of `Algorithm` values instead of a config struct of
booleans, and returns a `Digests` value instead of a vector of name and bytes pairs. Code using the 0.8 crate has to
be adapted; see the crate documentation.

**Rust 1.94 or newer is needed to build**, because the database library (sqlx 0.9) requires it.

Also different from 0.8, each described further down: `download`, compression on `copy` and the retry options are
gone; an unknown algorithm name is an error instead of being ignored; `verify` checks every stored hash of the
newest row for a path; tables gain a `hashed_at` column the first time 0.9 writes to them; SQLite databases stay in
WAL mode once `--use-wal` was used.

### Fixes

Security and data safety:

- `copy` could destroy its source: copying a file onto itself truncated it before reading. This is now refused, as is
  copying a directory into itself
- `copy` wrote through a symlink sitting at the destination, overwriting whatever it pointed to. Files are now written
  under a temporary name and renamed into place, which also means a failed copy no longer leaves a truncated file
  behind
- `copy` hashed by reading the source a second time after copying, so the recorded hash did not necessarily describe
  what was written. Data is now hashed on its way to the destination, in a single read
- Memory use was unbounded: files were read in chunks of up to 512 MiB, and standard input, `.gz` contents and both
  files of a `--skip-existing` comparison were loaded whole. A small `.gz` file could expand to exhaust memory.
  Everything is now streamed in 1 MiB blocks
- `copy` gave every destination file default permissions, so a copy of a private file was readable by other users.
  Copies are now private while they are written and then get the source's permissions, without set-user-ID,
  set-group-ID and sticky bits
- Hashing a directory containing a FIFO hung forever. Anything that is not a regular file is now left out before it
  is opened, and opening never blocks if a file is swapped for a FIFO in between
- Table and column names are quoted in every statement, on top of the existing validation, and algorithm names
  (which become column names) are restricted to plain identifiers
- Database passwords are kept out of log and error messages, including those of URLs too malformed to parse, and
  `HASHER_DB` allows keeping them off the command line
- With `--no-follow-symlinks`, a file could be replaced by a symlink between being listed and being opened, and was
  then followed. Such a file is now refused (Unix), also when a directory above it was replaced
- The bundled SQLite is 3.54 or newer, which fixes a disclosure of process memory when opening a crafted database
  (RUSTSEC-2026-0459), and SQLite extension loading is no longer compiled in. `cargo audit` reports nothing for
  this release
- Database paths containing `?`, `#` or `%` were misread as URL syntax

Logic:

- An unknown name in `--algo` was dropped silently, and if none were left the config file's set was used instead. It
  is now an error, as is enabling an unknown algorithm in the config file
- `verify` only ever checked CRC32 and SHA-256, and reported records without both as "file not found". It now checks
  every hash a record holds
- `verify` picked an arbitrary record when a file had been hashed more than once. It now uses the newest
- `verify` ran one unindexed query per file, which made large databases quadratically slow
- `verify` created an empty database when none existed
- `verify` and `hash` exited with status 0 even when files failed. See the breaking changes above
- `--breadth-first` did not change the order files were processed in. It now does what it says
- `copy` ignored `--silent-failures`, and `--dry-run` printed nothing at all
- `--sql-only` together with `--json-only` was accepted and meant neither
- A config file named with `--config-file` that did not exist was silently ignored
- The SQLite database was hashed into itself when it lay in the directory being hashed
- File change detection compared modification times by path between chunks. It now compares size and time on the open
  file, before and after
- The same file could be recorded under several spellings of its path (`a//b`, `a/./b`, and on Windows `a/b` next
  to `a\b`), which `verify` then took for different files. Paths are now recorded in one plain form
- `sqlite://C:/...` URLs lost their drive letter and could not be opened on Windows
- Every row was inserted in its own transaction. Rows are now committed in batches (at most 500 rows or one second)

### Databases

- No setup: the database file, the table and the columns for the algorithms in use are created when needed. The schema
  that had to be applied by hand is gone
- PostgreSQL and MySQL/MariaDB are supported next to SQLite, chosen by the database URL. One code path serves all
  three. Each backend is a Cargo feature, all on by default
- New `hashed_at` column (Unix time). It is added to existing tables; rows from earlier versions have it empty
- Tables from earlier versions are used as they are
- `--db` takes a file path or a URL (`--db-path` still works), `--table` selects the table, `HASHER_DB` sets the
  database from the environment
- `--use-wal` no longer switches the database back out of WAL mode at the end of a run
- The database library is sqlx 0.9
- See [database.md](database.md), which replaces sqlite.md

### Hashing

- Algorithms are no longer a fixed list in the library: anything implementing the two-method `HashFunction` trait can
  be used through `Algorithm::custom`, and a built-in one is a single line in a table
- Extendable-output functions with any output length, as `<name>_<bits>`: SHAKE128/256, TurboSHAKE128/256,
  KangarooTwelve (`kt128`, `kt256`), Ascon-XOF128, and BLAKE3 beyond its 256 bits (`blake3_512`)
- New digests from RustCrypto: bash-hash (STB 34.101.77), Kupyna (DSTU 7564), plus the ones added during 0.9
  development: BLAKE3, JH, Skein, Ascon-Hash256, SHA-512/224 and SHA-512/256
- New checksums and fast hashes: CRC32C, CRC64 (XZ and ECMA-182), Adler-32, XXH32, XXH64, XXH3 (64 and 128 bit)
- 83 algorithms in total; `hasher algorithms` lists them
- All RustCrypto crates moved to their current releases (digest 0.11 generation)
- Large files are hashed by worker threads that stay alive for the whole file instead of being spawned per chunk
- `-J`/`--jobs` processes several files at once

### Command line

- `-a`/`--algo` and `--all-algos` choose algorithms without a config file
- `hash` takes any number of paths
- `verify` takes paths to limit what is verified, and honours `--algo`
- `copy` preserves permissions and modification times
- `copy` syncs every file to disk before it replaces the destination, so a crash cannot leave an empty or partial
  file under a name whose hash is already recorded. This costs time with many small files, more on spinning disks;
  `--jobs` wins it back, and `--no-sync` turns it off
- `copy -R`/`--read-back` reads every copy back from the disk and compares it with what was written before it
  replaces the destination
- `-x`/`--decompress` hashes the contents of `.gz` files, streaming; it is the one compression option left
- Options may be given before or after the command
- Exit status: 0 success, 1 some files failed (or failed verification), 2 the run could not be carried out
- JSON output lists `file_path` and `file_size` first; `verify` output gained a `reason` field
- `hasher algorithms` lists the supported algorithms with their output sizes
- `-s`/`--sql-only` and `-j`/`--json-only` can no longer be combined
- A closed output pipe (`hasher hash ... | head`) ends the run quietly
- The config file is optional and unknown settings in it are reported instead of being fatal
- The options of single commands (`mismatches_only`, `store_source_path`, `skip_existing`, `no_hash_existing`,
  `read_back`, `no_sync`) can be set in the config file's `[options]` too

### Removed

- `download` and everything HTTP
- Compressing on `copy` (`--compress`, `--compression-level`) and the `--hash-compressed`, `--hash-both` and
  `--hash-uncompressed` options. Config files that still set them get a warning
- `--retry-count` and `--retry-delay`
- `test.py`; `cargo test` now runs end-to-end tests of the binary, and `fuzz/` holds `cargo fuzz` targets for
  algorithm names and chunked hashing

## 0.8.18: Code quality improvements and bug fixes

- Fixed major performance issue in verify command where files were being hashed twice unnecessarily
- Removed duplicate database insertion code in output.rs, now using the centralized insert_single_hash function
- Improved error handling in database initialization by replacing panic-prone expect() calls with proper error propagation
- Applied rustfmt formatting to entire codebase for consistent code style
- Enhanced maintainability by reducing code duplication and improving function organization
- These improvements ensure better performance and reliability when processing large datasets

## 0.8.17: Bug fixes: critical copy and decompression fixes

- Fixed critical bug where "hash match" skip was incorrectly triggered for non-existent destination files
- Improved file existence checking logic in copy command with clearer separation of conditions
- Added redundant safety checks to prevent attempting to read non-existent files
- Fixed double-buffering performance issue in direct file copy operations
- Enhanced error handling for edge cases where files might disappear during processing
- Fixed `--decompress` option to properly remove the .gz extension from output files
- Modified destination path handling to correctly strip .gz extension when decompressing

## 0.8.16: Confirguration enhancements, hash uncompressed option

- Added `--hash-uncompressed` (`-U`) option to always hash the uncompressed content even when source is compressed
- This is particularly useful when copying compressed files and wanting to store the hash of the original uncompressed content
- Implemented consistently across all commands (hash, verify, copy, download)
- Fixed handling of multiple compression-related flags to ensure consistent behavior
- Added support for specifying command line options as defaults in `config.toml`
- Added `[options]` section to config file for setting command line defaults
- Improved documentation around compression options and flag precedence
- Added fallback for missing config file with sensible defaults
- Enhanced documentation for database behavior and Windows path handling
- Clarified that command line options always override config file settings

## 0.8.15: Download output improvements

- Modified download command to output a single JSON object per download that combines both download status and hash information
- Fixed error handling across multiple commands to be more consistent
- Updated error type to be cloneable and handle errors more uniformly

## 0.8.14: Bug fixes: File extension and windows path handling

- Fixed a bug where `copy`ing compressed files would incorrectly duplicate extensions (e.g., `.tar.gz` becoming `.tar.gz.gz`)
- Fixed Windows paths having a `\\\\?\\` prefix

## 0.8.13: Error handling and output improvements

- Errors no longer fatal by default (Removed `--continue-on-error`)
- Added `--fail-fast` to make errors fatal
- Unified output control under `--silent-failures` (replaces `--skip-failures` and `--silent-skip`)
- Error messages and skip notifications shown by default
- Added short options for CLI arguments
- Updated test file to reflect new changes

## 0.8.12: Bug fix: Arguments properly implemented

- There were many issues with arguments not behaving properly now fixed:
  - Fixed stdin handling to properly respect json_only and sql_only flags
  - Fixed hash_compressed option handling in all commands
  - Made compression handling consistent across hash, verify, and copy commands
  - Fixed decompression handling in copy command
  - Fixed compression-related argument handling in file existence checks
  - Fixed verify command to properly give compressed hashes

## 0.8.11: Bug fixes, copy improvements, general changes

- `--hash-both` is now properly implemented across all commands
- Console output added for skipped files by default
- `--silent-skip` added to silence that console output
- General code cleanup
- rustfmt run
- Bump dependencies

## 0.8.10: Bug fix: Consistent database initialization

- Only `hash` would initialize databases that don't exist, now all commands do

## 0.8.9: Copy improvements, DB override option

- Add `--db-path` option to override the database path in the config file
- Add `--skip-existing` and `--no-hash-existing` options for `copy` to not copy files that already exist in the target
directory
- Update README to contain all available CLI options
- Minor code cleanup

## 0.8.8: Download improvements

- Download changes:
  - Downloading from a URL list file will no longer wait until the list is downloaded to display json
  - JSON output improved
  - Handle errors relating to downloading from URL list files
- Minor code cleanup

## 0.8.7: Download improvements, more tests

- `--skip-failures`, etc implemented for `download`
- Add compressed file contents hashing support to `hash`
- `download` now properly download from a list
- Make Cargo.toml description up-to-date
- Rewrote usage of README, added other sections

## 0.8.6: Add tests, fix bugs

- Implement testing
- Fixed a bug with `--store-source-path` using the short `-s` which is already in use
- Fixed a bug with `download` not creating the directory structures it should have been
- Clean up lib.rs a bit
- Remove excess macros

## 0.8.5: Implement compression, download changes

- Implement compression for `copy` and `download`, as well as support for decompression in `verify`
- `download` now uses rustls instead of the system's native TLS implementation
- Add `--no-clobber` for `download`
- Create this changelog, backfill changes

## 0.8.4: Implement downloading, use rustfmt

- `download` command implemented
- Ran `rustfmt` for a consistent code style, which caused many changes to the files

## 0.8.3: Rewrite verification, various improvements

- `verify` command was producing the wrong hashes because they weren't stored/accessed in a deterministic way

## 0.8.2: Implement copying

- `copy` command implemented

## 0.8.1: Implement verification

- `verify` command implemented

## 0.8.0: Massive usage change, prepping for new feature

- Big changes in preparation for future versions
- Implemented the backend for the new command interface

## 0.7.3: JSON output redone, skip files removed, cleanup

- JSON output changed
- `--skip-files` removed

## 0.7.1: Improve error handling, CLI option adjustments

- Properly handle errors that were previously not handled well

## 0.7.0: Library rewrite, dependency bumps

- Core functionality has been rewritten in library format that can be used outside this program

## 0.6.0: Cleanup, improvements, bump dependencies

- Cleanup
- Bump dependencies

## 0.5.1: SQL out no longer prevents JSON out

- `--sql-out` can now be used with `--json-out`

## 0.5.0: SQLite DB support

- SQLite databases finally supported

## 0.4.4: Final final DB prep

- Entire program is now async
- Bring in database driver, implement Error for it

## 0.4.3: Prep before DB integration

- Cleanup like macro usage
- Fix groestl384 being spelled wrong in config
- Created sqlite schema document

## 0.4.2: --stdin, --skip-files

- Add `--stdin` and `--skip-files` arguments

## 0.4.1: Optimize hashing, add verbosity to args

- Add `-vvv`, `-qqq` functionality to control output of logging
- Remove `--write-config-template`
- Major changes to core functionality

## 0.4.0: More hashes, config files, cleanup

- Add additional hashes
- Add config files

## 0.3.0: First functional version (JSON output)

- Add JSON output

## 0.2.2: Logging and general improvements

- General improvements
- `rustfmt` ran

## 0.2.1: Fix crc32 not being logged

- CRC32 now logged

## 0.2.0: Command line arguments implemented

- Add initial CLI args, currently controlling each hash and various other things

## 0.1.1: Fleshing out features

- Breaking out code into more files

## 0.1.0: Basic functionality implemented

- Begin simultaneous hashing implementation

## 0.0.1: Initial version

- Proofs of concept, nothing useful

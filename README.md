# hasher

hasher hashes files with any number of hash algorithms while reading each file only once, and keeps the results in a
database so the files can be verified later. 83 algorithms are built in, from CRC32 to SHA-3 and BLAKE3, and the
hashing runs on several threads, so in almost all cases the limiting factor is IO.

```shell
hasher hash ~/photos            # hash everything below ~/photos into ./myhashes.db, printing JSON
hasher verify                   # check every recorded file against its hashes
hasher copy ~/photos /mnt/backup/photos   # copy, recording the hashes of what was written
```

There is nothing to set up first: the database, the table and the columns for the algorithms in use are created when
they are needed.

## Building

hasher requires Rust 1.94 or newer. All development is done on the latest stable release.

Install Rust using the instructions located [here](https://www.rust-lang.org/tools/install).

To build, run the following at the root of the repository:

```shell
cargo build -r
```

After this is complete your binary will be located at `target/release/hasher` and can be moved wherever you desire,
or leave it in place and use `cargo run -r`.

### musl libc Builds

On Linux systems you may run into some glibc version issues if you, for example, build on an Arch Linux system and then
run on a Debian Stable system. The easiest way to alleviate this issue is to build the application on the target you
are running, however that's not always possible or desirable, so there is another option: static compilation with libc
built into the binary. This can be done by following the following steps:

```shell
sudo apt install musl-tools  # Or equivalent package for musl-gcc on your system

rustup target add x86_64-unknown-linux-musl
cargo build -r --target=x86_64-unknown-linux-musl
```

This will create a release build in the same location as normal builds but now it will not use glibc. Note that this
will slightly impact performance, as the program is being compiled for a generic x86_64 system, and can't include
instructions from extensions that only exist on modern CPUs.

## Usage

```shell
hasher <COMMAND> [OPTIONS] [PATHS]
```

Options can be given before or after the command. `hasher help <COMMAND>` shows everything a command accepts.

### `hash`: Hash Files and Directories

```shell
hasher hash [OPTIONS] [PATHS]...
```

Hashes the given files and everything below the given directories (the current directory if none are given). For each
file one row is written to the database and one line of JSON is printed:

```json
{"file_path":"data/a.txt","file_size":5,"crc32":"3610a686","md5":"5d41402abc4b2a76b9719d911017c592","sha1":"aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d","sha256":"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"}
```

Only regular files are hashed. Paths are recorded the way they were given, so hash with absolute paths if you want to
verify from a different directory later. The SQLite database being written to is left out if it lies in the tree.

- `-n`/`--stdin`
  - Hash standard input instead. A path, if given, is the name it is recorded under (default `-`).

### `verify`: Verify Files

```shell
hasher verify [OPTIONS] [PATHS]...
```

Hashes every file recorded in the database again and compares. Every hash stored for a file is checked, whichever
algorithms it was made with; name algorithms with `--algo` to check only those. If a file was hashed more than once,
its newest record counts. Given paths limit verification to the records at or below them.

One line of JSON is printed per file: `{"valid":true,"file_path":"..."}`, or `"valid":false` with a `reason`
(`mismatch`, `file not found`, `no hashes to check`, `error`) and, for a mismatch, the algorithm and both values.

- `-M`/`--mismatches-only`
  - Only report files that fail.

### `copy`: Copy Files

```shell
hasher copy [OPTIONS] <SOURCE> <DESTINATION>
```

Copies a file or a directory tree and records the hashes of the copies. The data is hashed on its way to the
destination, so the source is read once and the hashes describe exactly what was written. Each file is written under a
temporary name and renamed into place when complete, with the source's permissions and modification time.

- `-S`/`--store-source-path`
  - Record the source path instead of the destination path
- `-k`/`--skip-existing`
  - Leave destination files alone if they already hold the same data (same size and SHA-256)
- `-H`/`--no-hash-existing`
  - With `--skip-existing`, compare sizes only
- `-R`/`--read-back`
  - Read each copy back from the disk and compare it with what was written, before it replaces the destination
- `--no-sync`
  - Do not wait for each copy to reach the disk. Faster with many small files, but a crash shortly afterwards can
    leave empty or partial files whose hashes are already recorded. Ignored with `--read-back`

### `algorithms`: List Algorithms

Prints every supported algorithm with its kind and output length.

### Options

- `-a`/`--algo <NAMES>`
  - Algorithms to use, comma separated. Default: `crc32,md5,sha1,sha256`
- `--all-algos`
  - Use every supported algorithm
- `-D`/`--db <PATH|URL>`
  - Database to use: an SQLite file path, or a `sqlite://`, `postgres://` or `mysql://` URL. Can also be set with the
    `HASHER_DB` environment variable, which keeps passwords off the command line. Default: `myhashes.db`
- `--table <NAME>`
  - Table to use. Default: `hashes`
- `-s`/`--sql-only`, `-j`/`--json-only`
  - Only write to the database, or only print JSON
- `-p`/`--pretty-json`
  - Pretty-print JSON output
- `-t`/`--dry-run`
  - Do everything except write: nothing is stored or copied
- `-J`/`--jobs <N>`
  - Number of files to process at once (default 1). Worth raising for many small files on fast storage; output then
    comes in completion order
- `-x`/`--decompress`
  - Hash the decompressed contents of `.gz` files instead of the files themselves. Use the same setting to verify
- `-m`/`--max-depth <N>`
  - Maximum directory depth (default 30)
- `-L`/`--no-follow-symlinks`
  - Do not follow symbolic links
- `-b`/`--breadth-first`
  - Process the files of a directory before its subdirectories
- `-e`/`--fail-fast`
  - Stop at the first error. By default a file that cannot be processed is reported and the run carries on
- `-Q`/`--silent-failures`
  - Do not print per-file error and skip messages
- `-w`/`--use-wal`
  - Use write-ahead logging (SQLite only)
- `-c`/`--config-file <FILE>`
  - Config file. Default: `./config.toml`, if it exists
- `-v`/`--verbose`, `-q`/`--quiet`
  - Logging verbosity; `-vvv` for the most

### Exit Status

- `0`: everything succeeded
- `1`: the run completed, but some files could not be processed or failed verification
- `2`: the run could not be carried out (bad arguments, database not reachable, `--fail-fast` hit an error)

### Config File

A config file is optional. It selects the database and the algorithms, and can turn on any option of any command;
the command line always wins for values, and can turn on what the file leaves off. Only `--stdin`, the logging
options and `--config-file` itself are command line only. See the example [`config.toml`](config.toml).

## Databases

SQLite, PostgreSQL and MySQL/MariaDB are supported, chosen by what `--db` (or `db_string` in the config file) says:

```shell
hasher hash --db /data/hashes.db ~/photos
HASHER_DB=postgres://user:password@localhost/archive hasher hash ~/photos
HASHER_DB=mysql://user:password@localhost/archive hasher verify
```

The table layout is the same everywhere: `file_path`, `file_size`, `hashed_at` and one binary column per algorithm.
Tables written by earlier versions of hasher are used as they are and extended when needed.
[`docs/database.md`](docs/database.md) has the details, example queries and how to build with fewer backends.

## Supported Hashes

`hasher algorithms` prints the full list. The names below are what `--algo` and the config file take, and what the
JSON keys and database columns are called.

| Family | Names |
| --- | --- |
| Checksums | `crc32` `crc32c` `crc64` `crc64_ecma` `adler32` |
| xxHash | `xxh32` `xxh64` `xxh3_64` `xxh3_128` |
| MD | `md2` `md4` `md5` |
| SHA-1, SHA-2 | `sha1` `sha224` `sha256` `sha384` `sha512` `sha512_224` `sha512_256` |
| SHA-3, Keccak | `sha3_224` `sha3_256` `sha3_384` `sha3_512` `keccak224` `keccak256` `keccak384` `keccak512` |
| BLAKE | `blake2s256` `blake2b512` `blake3` |
| BelT, bash (STB) | `belt_hash` `bash_hash256` `bash_hash384` `bash_hash512` |
| Streebog, GOST R 34.11-94 | `streebog256` `streebog512` `gost94_cryptopro` `gost94_test` `gost94_ua` `gost94_s2015` |
| Kupyna (DSTU 7564) | `kupyna224` `kupyna256` `kupyna384` `kupyna512` |
| SM3 | `sm3` |
| Whirlpool, Tiger | `whirlpool` `tiger` `tiger2` |
| RIPEMD | `ripemd128` `ripemd160` `ripemd256` `ripemd320` |
| FSB | `fsb160` `fsb224` `fsb256` `fsb384` `fsb512` |
| Grøstl | `groestl224` `groestl256` `groestl384` `groestl512` |
| Shabal | `shabal192` `shabal224` `shabal256` `shabal384` `shabal512` |
| JH | `jh224` `jh256` `jh384` `jh512` |
| Skein | `skein256_256` `skein512_256` `skein512_512` `skein1024_256` `skein1024_512` |
| Ascon | `ascon_hash256` `ascon_xof128` |
| SHAKE, TurboSHAKE | `shake128` `shake256` `turboshake128` `turboshake256` |
| KangarooTwelve | `kt128` `kt256` |

Extendable-output functions (`blake3`, `shake*`, `turboshake*`, `kt*`, `ascon_xof128`) produce output of any length:
append the length in bits, as in `shake256_1024` or `blake3_512`. Without a suffix they use their usual length.

Checksums are printed most significant byte first, the way other tools print them. Versions before 0.9 had `crc32`
the other way around; databases from then need a
[one-time conversion](docs/database.md#converting-crc32-from-before-09).

## As a Library

The hashing is a library crate that the command line program is built on:

```rust
use hasher::{Algorithm, Hasher};

let algorithms = vec![Algorithm::parse("sha256")?, Algorithm::parse("blake3_512")?];
let mut hasher = Hasher::new(algorithms);
let (size, digests) = hasher.hash_file("some/file".as_ref())?;
println!("{size} bytes, sha256 {}", digests.hex("sha256").unwrap());
```

Hash functions that are not built in can be added by implementing the two-method `HashFunction` trait and wrapping it
with `Algorithm::custom`. See [`src/README.md`](src/README.md) for how the code is laid out.

## Testing

```shell
cargo test
```

runs the unit tests and the end-to-end tests of the binary, using SQLite in temporary directories. To run the database
round trip against another server as well, point `HASHER_TEST_DB` at it (the test uses its own table):

```shell
HASHER_TEST_DB=postgres://user:password@localhost/test cargo test --test cli external
```

The library has two fuzz targets, run with [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) on a nightly
toolchain:

```shell
cargo +nightly fuzz run names   # algorithm name parsing
cargo +nightly fuzz run chunks  # digests do not depend on how the input is cut up
```

The suite also runs as a Windows build under Wine, given the `mingw-w64` toolchain and the Rust target
(`i686-pc-windows-gnu` instead for a 32-bit Wine):

```shell
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine cargo test --target x86_64-pc-windows-gnu
```

## Code Style

hasher follows `rustfmt` code style (`cargo fmt`) and is kept free of `cargo clippy` warnings.

## Notes

### Security

What hasher guards against, and what it does not:

- Recorded hashes are only as trustworthy as the database. Anyone who can write to it can make `verify` pass for a
  changed file. Keep it somewhere the files' writers cannot reach if that matters to you.
- `./config.toml` is read from the directory hasher is started in, and it chooses the database. Do not run hasher
  from a directory someone else controls, or name a config file with `-c`.
- A database URL on the command line is visible to other users of the machine in the process list. Use `HASHER_DB` or
  the config file for URLs with a password. Connections to a database server are not verified unless the URL asks
  for it; see [Encryption in Transit](docs/database.md#encryption-in-transit).
- Symbolic links are followed unless `-L` is given, so hashing or copying a tree that someone else can write to
  reads whatever their links point at, with your permissions. `-L` leaves links out, and on Unix also refuses a
  file that was swapped for a link, or moved behind one, after it was listed. `verify` opens the paths recorded in
  the database as they are; `-L` does not apply to it.
- `copy` follows directories that already exist at the destination, including symbolic links to directories, as `cp`
  does. Files themselves are never written through a link.
- `copy` records the hash of the data it wrote. Every file is synced to disk before it takes its place, so a disk
  that refuses the data is noticed, but one that stores it wrongly is not. `--read-back` reads each copy back and
  compares it before it replaces the destination; on Linux the system is asked to drop its cached copy first, so
  that the read comes from the disk. That is a request, not a guarantee: for certainty, run `verify` later.
- CRC32, Adler-32, xxHash, MD5, SHA-1 and other old functions detect accidents, not tampering. Include a current
  cryptographic hash such as `sha256` or `blake3` when files have to be protected against deliberate change.

### Memory Integrity

While hasher being written in Rust makes it immune to memory safety bugs, hasher does not have any protections against
issues that may compromise memory integrity like cosmic bitflips. This is not a concern for most activities on servers
that have ECC memory, however this is important to keep in mind if you are doing very large amounts of hashing on
conventional computers with non-ECC memory. Trust, but verify.

### Changelog

See [`docs/CHANGELOG.md`](docs/CHANGELOG.md) for version history and [`docs/TODO.md`](docs/TODO.md) for what is
planned.

### Other

Sponsored by 📼 🚙

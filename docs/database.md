# Databases

hasher stores its results in SQLite, PostgreSQL or MySQL/MariaDB. Which one is decided by the database setting alone:

| Setting | Database |
| --- | --- |
| `hashes.db`, `/data/hashes.db` | SQLite file at that path |
| `sqlite://hashes.db`, `sqlite:///data/hashes.db` | SQLite file (two slashes: relative, three: absolute) |
| `postgres://user:password@host:5432/database` | PostgreSQL |
| `mysql://user:password@host:3306/database` | MySQL or MariaDB (`mariadb://` also works) |

It can be given with `--db`, with the `HASHER_DB` environment variable or as `db_string` in the config file, in that
order of precedence. Prefer the environment variable for URLs with a password: command lines are visible to other
users of the machine. hasher never prints the password itself; it shows as `***` in log and error messages.

## Nothing to Set Up

- An SQLite file is created when it does not exist. For a server, the database itself has to exist and the user needs
  the right to create and alter tables in it.
- The table (`hashes` unless `--table`/`table_name` says otherwise) is created on first use.
- A column is added for each algorithm the first time it is used.

`verify` only reads: it creates nothing, and fails if the database or table is not there.

## Table Layout

```sql
CREATE TABLE hashes (
    file_path text NOT NULL,   -- as given on the command line
    file_size bigint NOT NULL, -- bytes hashed
    hashed_at bigint,          -- Unix time of hashing; NULL in rows from before 0.9
    crc32     blob,            -- one column per algorithm, named after it,
    sha256    blob,            -- holding the raw digest bytes;
    ...                        -- NULL where a row was hashed without it
);
```

The binary type is `blob` in SQLite and MySQL and `bytea` in PostgreSQL. Algorithm names are the ones `hasher
algorithms` prints, including any output length (`shake256_1024`).

Every hashing of a file adds a row; nothing is updated or deleted, so the table is also a history. `verify` uses the
newest row for each path. Columns that hasher does not know are left alone, so you can add your own.

### Tables From Earlier Versions

Before 0.9 the table had to be created by hand from a fixed schema. Those tables keep working as they are: the
`hashed_at` column and any missing algorithm columns are added to them on the next `hash` or `copy`. Their existing
rows verify unchanged, with one exception: `crc32`.

### Converting crc32 From Before 0.9

Versions before 0.9 stored `crc32` least significant byte first (`86a61036` where other tools, and hasher from 0.9
on, say `3610a686`). Until a table is converted, `verify` reports its old rows as `crc32` mismatches carrying a
`note` that says so. It does not accept both orders, because that would double the chance of a damaged file passing
a 32-bit checksum by accident.

Reverse the bytes of the old values with one statement. **Run it once**: a second run turns them back. Make a
backup first.

```sql
-- SQLite
UPDATE hashes SET crc32 = cast(substr(crc32, 4, 1) || substr(crc32, 3, 1) ||
                               substr(crc32, 2, 1) || substr(crc32, 1, 1) AS blob)
WHERE length(crc32) = 4;

-- PostgreSQL
UPDATE hashes SET crc32 = substring(crc32 from 4 for 1) || substring(crc32 from 3 for 1) ||
                          substring(crc32 from 2 for 1) || substring(crc32 from 1 for 1)
WHERE length(crc32) = 4;

-- MySQL / MariaDB
UPDATE hashes SET crc32 = reverse(crc32) WHERE length(crc32) = 4;
```

If 0.9 has already written to the table, its rows are in the new order and must be left alone. They are the ones
with a `hashed_at` value, so add `AND hashed_at IS NULL` to the statement.

## Queries

Digests are stored as bytes; use the database's hex functions to read or match them.

```sql
-- SQLite
SELECT file_path, hex(sha256) FROM hashes WHERE file_path LIKE '%.iso';
SELECT file_path FROM hashes WHERE sha256 = x'2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824';

-- PostgreSQL
SELECT file_path, encode(sha256, 'hex') FROM hashes;
SELECT file_path FROM hashes WHERE sha256 = '\x2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824';

-- MySQL / MariaDB
SELECT file_path, hex(sha256) FROM hashes;
SELECT file_path FROM hashes WHERE sha256 = x'2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824';

-- Duplicate files (any of them)
SELECT sha256, count(*) FROM hashes GROUP BY sha256 HAVING count(*) > 1;
```

If you look files up by path or by hash a lot, add an index yourself, for example
`CREATE INDEX hashes_sha256 ON hashes (sha256)`. hasher does not need any.

## Encryption in Transit

By default the PostgreSQL and MySQL drivers use TLS when the server offers it, fall back to an unencrypted
connection when it does not, and do not check the server's certificate. That is fine on localhost and on a network
you trust, and nowhere else: the password and everything hasher stores can be read or altered on the way. For a
server reached over an untrusted network, demand a verified connection in the URL:

```
postgres://user:password@db.example.com/archive?sslmode=verify-full
mysql://user:password@db.example.com/archive?ssl-mode=VERIFY_IDENTITY
```

Certificates are checked against the public certificate authorities; for a private one add `sslrootcert=/path/ca.pem`
(PostgreSQL) or `ssl-ca=/path/ca.pem` (MySQL).

## Behaviour Worth Knowing

- Rows are written in transactions of up to 500 rows or one second, whichever comes first. A run that is killed can
  lose the rows of its last second; files hashed before that are safe.
- SQLite waits up to five seconds for a lock held by another process. `--use-wal` switches the file to write-ahead
  logging, which lets readers and a writer work at the same time; the setting stays with the database file.
- When hashing a directory that contains the SQLite database in use, the database and its journal files are left out.
- `verify` loads the table into memory before it starts, a few hundred bytes per row.

## Building With Fewer Backends

All three backends are compiled in by default. Each is a Cargo feature (`sqlite`, `postgres`, `mysql`), so a smaller
binary can be built with only what is needed:

```shell
cargo build -r --no-default-features --features sqlite
```

With no backend at all, hasher still hashes and prints JSON (`--json-only`).

## Tested Against

The test suite runs against SQLite. The same round trip (create, extend, insert, verify, copy) has been run against
PostgreSQL 17 and MariaDB 11.8; `HASHER_TEST_DB=postgres://... cargo test --test cli external` repeats it against a
server of your choice.

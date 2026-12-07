//! Storage of hash records in SQLite, PostgreSQL or MySQL/MariaDB.
//!
//! One table holds one row per hashing of a file: `file_path`, `file_size`,
//! `hashed_at` (Unix seconds) and one binary column per algorithm, named
//! after the algorithm. The table and any missing columns are created on
//! demand, so there is nothing to set up, and a table written by an older
//! version is extended in place.
//!
//! Everything goes through sqlx's `Any` driver with SQL that is common to the
//! three backends; the few places where they differ are methods of
//! [`Backend`]. The rest of the program is synchronous, so the async driver
//! is run on a private single-threaded runtime.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hasher::{Algorithm, Digests};
use sqlx::{AnyConnection, Connection, Row};
use tokio::runtime::Runtime;

use crate::error::{failure, Result};

const PATH_COLUMN: &str = "file_path";
const SIZE_COLUMN: &str = "file_size";
const TIME_COLUMN: &str = "hashed_at";

/// Inserts are grouped into transactions of at most this many rows...
const COMMIT_ROWS: usize = 500;
/// ...and this much time, which bounds what an interrupted run can lose.
const COMMIT_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Sqlite,
    Postgres,
    Mysql,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::Sqlite => "SQLite",
            Backend::Postgres => "PostgreSQL",
            Backend::Mysql => "MySQL",
        }
    }

    fn compiled_in(self) -> bool {
        match self {
            Backend::Sqlite => cfg!(feature = "sqlite"),
            Backend::Postgres => cfg!(feature = "postgres"),
            Backend::Mysql => cfg!(feature = "mysql"),
        }
    }

    fn quote(self, identifier: &str) -> String {
        match self {
            Backend::Mysql => format!("`{identifier}`"),
            _ => format!("\"{identifier}\""),
        }
    }

    /// The `n`th (1-based) bind parameter.
    fn placeholder(self, n: usize) -> String {
        match self {
            Backend::Postgres => format!("${n}"),
            _ => "?".to_string(),
        }
    }

    fn blob_type(self) -> &'static str {
        match self {
            Backend::Sqlite => "blob",
            Backend::Postgres => "bytea",
            // Up to 64 KiB, far beyond the longest digest.
            Backend::Mysql => "blob",
        }
    }

    /// Target type for casting a number to a 64-bit integer.
    fn integer_cast(self) -> &'static str {
        match self {
            Backend::Sqlite => "integer",
            Backend::Postgres => "bigint",
            Backend::Mysql => "signed",
        }
    }

    /// A query returning the column names of `table`, one per row. `table`
    /// has been validated, so it is safe to put in a string literal.
    fn columns_query(self, table: &str) -> String {
        match self {
            Backend::Sqlite => format!("SELECT name FROM pragma_table_info('{table}')"),
            Backend::Postgres => format!(
                "SELECT column_name::text FROM information_schema.columns \
                 WHERE table_schema = current_schema() AND table_name = '{table}'"
            ),
            Backend::Mysql => format!(
                "SELECT CAST(column_name AS CHAR) FROM information_schema.columns \
                 WHERE table_schema = database() AND table_name = '{table}'"
            ),
        }
    }
}

/// One stored hashing of one file.
pub struct Record {
    pub path: String,
    pub size: u64,
    /// When the hashes were taken; unknown for rows written before 0.9.
    pub hashed_at: Option<i64>,
    pub hashes: Vec<(Algorithm, Vec<u8>)>,
}

pub struct Database {
    runtime: Runtime,
    connection: AnyConnection,
    backend: Backend,
    url: String,
    table: String,
    columns: HashSet<String>,
    uncommitted: usize,
    transaction_started: Instant,
}

impl Database {
    /// Connect to `target`: a database URL, or a path to an SQLite file.
    /// With `create`, a missing SQLite file is created.
    pub fn open(target: &str, table: &str, create: bool, wal: bool) -> Result<Self> {
        validate_table_name(table)?;
        let (backend, url) = resolve_target(target, create)?;
        if !backend.compiled_in() {
            return Err(failure!(
                "this build of hasher has no {} support (see the Cargo features)",
                backend.name()
            ));
        }

        #[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
        sqlx::any::install_default_drivers();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        // The driver's message can quote the URL; keep the password out of it.
        let connection = runtime
            .block_on(AnyConnection::connect(&url))
            .map_err(|e| {
                failure!(
                    "cannot open database {}: {}",
                    redact(&url),
                    redact_in(&e.to_string(), &url)
                )
            })?;

        let mut db = Database {
            runtime,
            connection,
            backend,
            url,
            table: table.to_string(),
            columns: HashSet::new(),
            uncommitted: 0,
            transaction_started: Instant::now(),
        };

        if backend == Backend::Sqlite && wal {
            db.execute("PRAGMA journal_mode=WAL")?;
        }
        db.columns = db.read_columns()?;
        log::info!("using {} database {}", backend.name(), db.describe());
        Ok(db)
    }

    /// The database location with any password removed.
    pub fn describe(&self) -> String {
        redact(&self.url)
    }

    /// The files an SQLite database lives in, so that a directory walk can
    /// leave them out.
    pub fn sqlite_files(&self) -> Vec<PathBuf> {
        if self.backend != Backend::Sqlite {
            return Vec::new();
        }
        let Some(path) = sqlite_path(&self.url) else {
            return Vec::new();
        };
        ["", "-journal", "-wal", "-shm"]
            .iter()
            .map(|suffix| PathBuf::from(format!("{path}{suffix}")))
            .collect()
    }

    /// Create the table if it does not exist and add whatever columns are
    /// missing for these algorithms.
    pub fn prepare(&mut self, algorithms: &[Algorithm]) -> Result<()> {
        let b = self.backend;
        let table = b.quote(&self.table);

        if self.columns.is_empty() {
            self.execute(&format!(
                "CREATE TABLE IF NOT EXISTS {table} ({} text NOT NULL, {} bigint NOT NULL, {} bigint)",
                b.quote(PATH_COLUMN),
                b.quote(SIZE_COLUMN),
                b.quote(TIME_COLUMN),
            ))?;
            self.columns = self.read_columns()?;
            log::info!("created table {}", self.table);
        }
        for required in [PATH_COLUMN, SIZE_COLUMN] {
            if !self.columns.contains(required) {
                return Err(failure!(
                    "table {} exists but has no {required} column; is it a hasher table?",
                    self.table
                ));
            }
        }

        let mut wanted = vec![(TIME_COLUMN.to_string(), "bigint")];
        wanted.extend(
            algorithms
                .iter()
                .map(|a| (a.name().to_string(), b.blob_type())),
        );
        for (column, sql_type) in wanted {
            if self.columns.contains(&column) {
                continue;
            }
            let added = self.execute(&format!(
                "ALTER TABLE {table} ADD COLUMN {} {sql_type}",
                b.quote(&column)
            ));
            if let Err(e) = added {
                // Another instance may have added it in the meantime.
                if !self.read_columns()?.contains(&column) {
                    return Err(failure!(
                        "cannot add column {column} to table {}: {}",
                        self.table,
                        e.0
                    ));
                }
            }
            log::info!("added column {column} to table {}", self.table);
            self.columns.insert(column);
        }
        Ok(())
    }

    /// Record one hashed file. Rows are committed in batches; call
    /// [`Database::commit`] when done.
    pub fn insert(&mut self, path: &str, size: u64, digests: &Digests) -> Result<()> {
        let b = self.backend;
        let size = i64::try_from(size)
            .map_err(|_| failure!("file size {size} does not fit the database"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);

        let mut names = vec![
            b.quote(PATH_COLUMN),
            b.quote(SIZE_COLUMN),
            b.quote(TIME_COLUMN),
        ];
        names.extend(
            digests
                .iter()
                .map(|(algorithm, _)| b.quote(algorithm.name())),
        );
        let placeholders: Vec<String> = (1..=names.len()).map(|n| b.placeholder(n)).collect();
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            b.quote(&self.table),
            names.join(", "),
            placeholders.join(", ")
        );

        if self.uncommitted == 0 {
            self.execute("BEGIN")?;
            self.transaction_started = Instant::now();
        }
        let mut query = sqlx::query(audited(&sql))
            .bind(path.to_string())
            .bind(size)
            .bind(now);
        for (_, digest) in digests.iter() {
            query = query.bind(digest.to_vec());
        }
        self.runtime.block_on(query.execute(&mut self.connection))?;
        self.uncommitted += 1;

        if self.uncommitted >= COMMIT_ROWS || self.transaction_started.elapsed() >= COMMIT_INTERVAL
        {
            self.commit()?;
        }
        Ok(())
    }

    /// Make everything inserted so far durable.
    pub fn commit(&mut self) -> Result<()> {
        if self.uncommitted > 0 {
            self.uncommitted = 0;
            self.execute("COMMIT")?;
        }
        Ok(())
    }

    /// Every record in the table, with the hashes of algorithms this build
    /// knows. Columns that are not hasher's are left alone.
    pub fn records(&mut self) -> Result<Vec<Record>> {
        let b = self.backend;
        if self.columns.is_empty() {
            return Err(failure!(
                "table {} does not exist in {}",
                self.table,
                self.describe()
            ));
        }
        for required in [PATH_COLUMN, SIZE_COLUMN] {
            if !self.columns.contains(required) {
                return Err(failure!("table {} has no {required} column", self.table));
            }
        }

        let mut algorithms: Vec<Algorithm> = self
            .columns
            .iter()
            .filter(|c| ![PATH_COLUMN, SIZE_COLUMN, TIME_COLUMN].contains(&c.as_str()))
            .filter_map(|c| Algorithm::parse(c).ok())
            .collect();
        algorithms.sort_by(|x, y| x.name().cmp(y.name()));
        let has_time = self.columns.contains(TIME_COLUMN);

        // The size is cast because tables made for versions before 0.9
        // declared it `numeric`.
        let mut select = vec![
            b.quote(PATH_COLUMN),
            format!("CAST({} AS {})", b.quote(SIZE_COLUMN), b.integer_cast()),
            if has_time {
                b.quote(TIME_COLUMN)
            } else {
                "NULL".to_string()
            },
        ];
        select.extend(algorithms.iter().map(|a| b.quote(a.name())));
        let sql = format!("SELECT {} FROM {}", select.join(", "), b.quote(&self.table));

        let rows = self
            .runtime
            .block_on(sqlx::query(audited(&sql)).fetch_all(&mut self.connection))?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let path = text(&row, 0)?;
            let size = row.try_get::<Option<i64>, _>(1)?.unwrap_or(0).max(0) as u64;
            let hashed_at = if has_time {
                row.try_get::<Option<i64>, _>(2)?
            } else {
                None
            };
            let mut hashes = Vec::new();
            for (i, algorithm) in algorithms.iter().enumerate() {
                // A value that is not binary is not one of ours.
                if let Ok(Some(digest)) = row.try_get::<Option<Vec<u8>>, _>(3 + i) {
                    if !digest.is_empty() {
                        hashes.push((algorithm.clone(), digest));
                    }
                }
            }
            records.push(Record {
                path,
                size,
                hashed_at,
                hashes,
            });
        }
        Ok(records)
    }

    fn execute(&mut self, sql: &str) -> Result<()> {
        self.runtime
            .block_on(sqlx::query(audited(sql)).execute(&mut self.connection))?;
        Ok(())
    }

    fn read_columns(&mut self) -> Result<HashSet<String>> {
        let sql = self.backend.columns_query(&self.table);
        let rows = self
            .runtime
            .block_on(sqlx::query(audited(&sql)).fetch_all(&mut self.connection))?;
        rows.iter().map(|row| text(row, 0)).collect()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if let Err(e) = self.commit() {
            log::error!("database commit failed: {}", e.0);
        }
    }
}

/// A text value. MySQL reports some text as binary depending on collation.
fn text(row: &sqlx::any::AnyRow, index: usize) -> Result<String> {
    match row.try_get::<String, _>(index) {
        Ok(value) => Ok(value),
        Err(e) => match row.try_get::<Vec<u8>, _>(index) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(_) => Err(e.into()),
        },
    }
}

/// Table names are put into SQL text, so only plain identifiers are allowed.
/// Mark a statement built in this module as safe to run.
///
/// sqlx wants every statement that is not a literal vouched for. The claim
/// rests on this: the only things ever spliced into a statement are the
/// table name (`validate_table_name`), the three fixed column names, column
/// types from this file, and algorithm names (`hasher::is_valid_name`).
/// All of them are plain ASCII identifiers. Paths, sizes, times and digests
/// are always bound as parameters.
fn audited(sql: &str) -> sqlx::AssertSqlSafe<&str> {
    sqlx::AssertSqlSafe(sql)
}

fn validate_table_name(name: &str) -> Result<()> {
    let mut chars = name.chars();
    let valid = name.len() <= 63
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(failure!(
            "invalid table name {name:?}: use letters, digits and underscores, at most 63, not starting with a digit"
        ))
    }
}

/// Work out the backend and connection URL for what the user gave.
fn resolve_target(target: &str, create: bool) -> Result<(Backend, String)> {
    if target.is_empty() {
        return Err(failure!("no database given"));
    }
    // `sqlite://C:/dir/file.db` would be read as host `C` with an empty
    // port, and the drive would be lost. Without the slashes it is a path.
    let drive_form;
    let target = match target.strip_prefix("sqlite://") {
        Some(rest) if starts_with_drive(rest) => {
            drive_form = format!("sqlite:{rest}");
            drive_form.as_str()
        }
        _ => target,
    };
    let scheme = target.split_once("://").map(|(scheme, _)| scheme);
    match scheme {
        Some("postgres" | "postgresql") => Ok((Backend::Postgres, target.to_string())),
        Some("mysql") => Ok((Backend::Mysql, target.to_string())),
        Some("mariadb") => Ok((Backend::Mysql, target.replacen("mariadb", "mysql", 1))),
        Some("sqlite") => Ok((Backend::Sqlite, sqlite_mode(target.to_string(), create))),
        Some(other) if other.chars().all(|c| c.is_ascii_alphanumeric()) && other.len() > 1 => Err(failure!(
            "unsupported database type {other}://; use sqlite://, postgres:// or mysql://, or a file path"
        )),
        _ if target.starts_with("sqlite:") => Ok((Backend::Sqlite, sqlite_mode(target.to_string(), create))),
        // Anything else is the path of an SQLite file. The characters that
        // would be read as URL syntax are escaped.
        _ => {
            let escaped = target.replace('%', "%25").replace('?', "%3F").replace('#', "%23");
            Ok((Backend::Sqlite, sqlite_mode(format!("sqlite:{escaped}"), create)))
        }
    }
}

/// Whether `path` begins with a Windows drive, as in `C:\dir` or `C:/dir`.
fn starts_with_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// Ask SQLite to create the file if the URL does not say otherwise.
fn sqlite_mode(url: String, create: bool) -> String {
    if !create || url.contains("mode=") || url.contains(":memory:") {
        url
    } else if url.contains('?') {
        format!("{url}&mode=rwc")
    } else {
        format!("{url}?mode=rwc")
    }
}

/// The file an SQLite URL points at.
fn sqlite_path(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("sqlite://")
        .or_else(|| url.strip_prefix("sqlite:"))?;
    let path = rest.split('?').next()?;
    if path.is_empty() || path.contains(":memory:") {
        return None;
    }
    // `sqlite:///C:/dir/file.db` names `C:/dir/file.db`.
    let path = match path.strip_prefix('/') {
        Some(drive) if starts_with_drive(drive) => drive,
        _ => path,
    };
    Some(percent_decode(path))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escape = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        match escape {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `url` with the password, if any, replaced by `***`.
///
/// Deliberately greedy: everything from the first `:` after the scheme up
/// to the last `@` counts as password. A password containing `/`, `?` or
/// `@` without percent-encoding makes for a URL that cannot be parsed
/// properly, and such a URL must still not end up in an error message.
/// The price is that an `@` in the path or the parameters hides more than
/// the password.
fn redact(url: &str) -> String {
    match credentials(url) {
        Some((scheme, user, _, rest)) => format!("{scheme}://{user}:***{rest}"),
        None => url.to_string(),
    }
}

/// Scheme, user, password and remainder (from the `@` on) of a server URL
/// that carries a password.
fn credentials(url: &str) -> Option<(&str, &str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme == "sqlite" {
        return None;
    }
    let at = rest.rfind('@')?;
    let (user, password) = rest[..at].split_once(':')?;
    Some((scheme, user, password, &rest[at..]))
}

/// `message` with any occurrence of `url` or its password redacted.
fn redact_in(message: &str, url: &str) -> String {
    let mut message = message.replace(url, &redact(url));
    let Some((_, _, password, _)) = credentials(url) else {
        return message;
    };
    // The password as written, as a driver would decode it, and as far as
    // a URL parser would take it to reach.
    let end = password
        .find(['@', '/', '?', '#'])
        .unwrap_or(password.len());
    let decoded = percent_decode(password);
    for secret in [password, decoded.as_str(), &password[..end]] {
        // Shorter strings turn up in messages by coincidence.
        if secret.len() >= 3 {
            message = message.replace(secret, "***");
        }
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        let url = |target, create| resolve_target(target, create).unwrap();
        assert_eq!(
            url("sqlite://C:/dir/h.db", false),
            (Backend::Sqlite, "sqlite:C:/dir/h.db".into())
        );
        assert_eq!(
            url("C:\\dir\\h.db", false),
            (Backend::Sqlite, "sqlite:C:\\dir\\h.db".into())
        );
        assert_eq!(
            url("hashes.db", true),
            (Backend::Sqlite, "sqlite:hashes.db?mode=rwc".into())
        );
        assert_eq!(
            url("hashes.db", false),
            (Backend::Sqlite, "sqlite:hashes.db".into())
        );
        assert_eq!(
            url("/data/a?b#c%d.db", false).1,
            "sqlite:/data/a%3Fb%23c%25d.db"
        );
        assert_eq!(url("sqlite://my.db", true).1, "sqlite://my.db?mode=rwc");
        assert_eq!(
            url("sqlite://my.db?mode=ro", true).1,
            "sqlite://my.db?mode=ro"
        );
        assert_eq!(url("sqlite::memory:", true).1, "sqlite::memory:");
        assert_eq!(
            url("postgres://u:p@h/d", true),
            (Backend::Postgres, "postgres://u:p@h/d".into())
        );
        assert_eq!(
            url("mariadb://u:p@h/d", true),
            (Backend::Mysql, "mysql://u:p@h/d".into())
        );
        assert!(resolve_target("mssql://h/d", true).is_err());
        assert!(resolve_target("", true).is_err());
    }

    #[test]
    fn sqlite_paths_round_trip() {
        for path in ["hashes.db", "/data/a?b#c%d.db", "with space.db"] {
            let (_, url) = resolve_target(path, true).unwrap();
            assert_eq!(sqlite_path(&url).as_deref(), Some(path));
        }
        assert_eq!(
            sqlite_path("sqlite:///abs/my.db?mode=rwc").as_deref(),
            Some("/abs/my.db")
        );
        assert_eq!(sqlite_path("sqlite::memory:"), None);
    }

    #[test]
    fn passwords_are_redacted() {
        assert_eq!(
            redact("postgres://me:secret@host:5432/db"),
            "postgres://me:***@host:5432/db"
        );
        assert_eq!(
            redact("postgres://me:p@ss@host/db"),
            "postgres://me:***@host/db"
        );
        assert_eq!(redact("postgres://me@host/db"), "postgres://me@host/db");
        // Passwords that should have been percent-encoded but were not.
        for password in ["pa/ss", "pa?ss", "p@ss/w", "a#b@c/d?e", "x:y:z"] {
            let url = format!("mysql://me:{password}@host/db");
            assert_eq!(redact(&url), "mysql://me:***@host/db", "{password}");
            let message = redact_in(&format!("cannot parse {url}, near {password}"), &url);
            assert!(!message.contains(password), "{message}");
        }
        assert_eq!(
            redact_in(
                "wrong password p%40ss or p@ss",
                "postgres://me:p%40ss@host/db"
            ),
            "wrong password *** or ***"
        );
        assert_eq!(redact("sqlite://a/b@c.db"), "sqlite://a/b@c.db");
        assert_eq!(
            redact_in(
                "failed for postgres://me:secret@host/db: bad password secret",
                "postgres://me:secret@host/db"
            ),
            "failed for postgres://me:***@host/db: bad password ***"
        );
    }

    #[test]
    fn table_names() {
        for good in ["hashes", "_h", "Files_2024"] {
            assert!(validate_table_name(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "1abc",
            "a-b",
            "a b",
            "a;drop table x",
            "a\"b",
            "é",
            &"x".repeat(64),
        ] {
            assert!(validate_table_name(bad).is_err(), "{bad}");
        }
    }
}

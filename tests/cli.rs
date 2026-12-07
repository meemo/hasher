//! End-to-end tests of the `hasher` binary.
//!
//! Everything runs against SQLite in a temporary directory. To run the
//! database round trip against another server as well, set `HASHER_TEST_DB`
//! to its URL (the test creates and drops its own table):
//!
//! ```sh
//! HASHER_TEST_DB=postgres://user:pw@localhost/test cargo test --test cli external
//! ```

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

const SHA256_HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
const SHA256_TEST_DATA: &str = "916f0027a575074ce72a331777c3478d6513f786a591bd892da1a577bf2335f9";

/// A scratch directory with a few files under `data/`.
fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("data/sub")).unwrap();
    fs::write(dir.path().join("data/a.txt"), "hello").unwrap();
    fs::write(dir.path().join("data/empty"), "").unwrap();
    fs::write(dir.path().join("data/sub/b.txt"), "test data").unwrap();
    dir
}

fn hasher(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hasher"))
        .args(args)
        .current_dir(dir)
        .env_remove("HASHER_DB")
        .output()
        .unwrap()
}

/// Run and require the given exit status; returns the JSON lines printed.
fn run(dir: &Path, args: &[&str], status: i32) -> Vec<Value> {
    let output = hasher(dir, args);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(status),
        "hasher {args:?}: {stderr}"
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("bad JSON {line:?}: {e}")))
        .map(with_forward_slashes)
        .collect()
}

/// Paths are printed with the platform's separator; the tests are written
/// with `/`.
fn with_forward_slashes(mut line: Value) -> Value {
    if cfg!(windows) {
        if let Some(path) = line["file_path"].as_str() {
            line["file_path"] = path.replace('\\', "/").into();
        }
    }
    line
}

fn by_path<'a>(lines: &'a [Value], path: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["file_path"] == path)
        .unwrap_or_else(|| panic!("no output for {path} in {lines:?}"))
}

#[test]
fn hash_prints_json_in_name_order() {
    let dir = fixture();
    let lines = run(dir.path(), &["hash", "--json-only", "data"], 0);
    let paths: Vec<&str> = lines
        .iter()
        .map(|l| l["file_path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["data/a.txt", "data/empty", "data/sub/b.txt"]);

    let a = by_path(&lines, "data/a.txt");
    assert_eq!(a["file_size"], 5);
    assert_eq!(a["sha256"], SHA256_HELLO);
    assert_eq!(a["md5"], "5d41402abc4b2a76b9719d911017c592");
    assert_eq!(a["sha1"], "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d");
    assert_eq!(by_path(&lines, "data/empty")["file_size"], 0);

    // --json-only leaves no database behind.
    assert!(!dir.path().join("myhashes.db").exists());
}

#[test]
fn algorithms_can_be_chosen() {
    let dir = fixture();
    let lines = run(
        dir.path(),
        &["hash", "-j", "-a", "sha256,shake128_64,xxh64", "data/a.txt"],
        0,
    );
    let keys: Vec<&String> = lines[0].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["file_path", "file_size", "sha256", "shake128_64", "xxh64"]
    );
    assert_eq!(lines[0]["shake128_64"].as_str().unwrap().len(), 16);

    let all = run(dir.path(), &["hash", "-j", "--all-algos", "data/a.txt"], 0);
    let listed = hasher(dir.path(), &["algorithms"]);
    let count = String::from_utf8(listed.stdout).unwrap().lines().count();
    assert!(count > 80);
    assert_eq!(all[0].as_object().unwrap().len(), count + 2);
}

#[test]
fn unknown_algorithm_is_fatal() {
    let dir = fixture();
    let output = hasher(dir.path(), &["hash", "-j", "-a", "sha256,sha257", "data"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("sha257"));
}

#[test]
fn stdin() {
    let dir = fixture();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hasher"))
        .args(["hash", "--stdin", "-j", "label"])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let line: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(line["file_path"], "label");
    assert_eq!(line["file_size"], 5);
    assert_eq!(line["sha256"], SHA256_HELLO);
}

#[test]
fn hash_then_verify() {
    let dir = fixture();
    let d = dir.path();

    // No setup: the database and table appear on first use, and the
    // database is not hashed into itself.
    let lines = run(d, &["hash", "."], 0);
    assert_eq!(lines.len(), 3);
    assert!(d.join("myhashes.db").exists());

    let lines = run(d, &["verify"], 0);
    assert_eq!(lines.len(), 3);
    assert!(lines.iter().all(|l| l["valid"] == true));
    assert!(run(d, &["verify", "--mismatches-only"], 0).is_empty());

    // A changed file and a missing file are both reported, and the exit
    // status says so.
    fs::write(d.join("data/a.txt"), "HELLO").unwrap();
    fs::remove_file(d.join("data/sub/b.txt")).unwrap();
    let lines = run(d, &["verify", "--mismatches-only"], 1);
    assert_eq!(lines.len(), 2);
    let changed = by_path(&lines, "./data/a.txt");
    assert_eq!(changed["valid"], false);
    assert_eq!(changed["reason"], "mismatch");
    assert_eq!(changed["original"]["size"], 5);
    assert_eq!(
        by_path(&lines, "./data/sub/b.txt")["reason"],
        "file not found"
    );

    // Verification can be limited to a subtree...
    let lines = run(d, &["verify", "./data/sub"], 1);
    assert_eq!(lines.len(), 1);

    // ...and hashing a file again supersedes its old record.
    run(d, &["hash", "--sql-only", "./data/a.txt"], 0);
    assert!(run(d, &["verify", "./data/a.txt", "./data/empty"], 0)
        .iter()
        .all(|l| l["valid"] == true));
}

#[test]
fn columns_are_added_as_algorithms_are_used() {
    let dir = fixture();
    let d = dir.path();
    run(d, &["hash", "-s", "-a", "sha256", "data"], 0);
    run(d, &["hash", "-s", "-a", "blake3,kt128_512", "data"], 0);

    // The newest records only hold the new algorithms; they verify, and
    // asking for an algorithm they lack is reported rather than passed.
    assert_eq!(run(d, &["verify"], 0).len(), 3);
    let lines = run(d, &["verify", "-a", "sha256"], 1);
    assert!(lines.iter().all(|l| l["reason"] == "no hashes to check"));
}

#[test]
fn verify_does_not_create_a_database() {
    let dir = fixture();
    let output = hasher(dir.path(), &["verify"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!dir.path().join("myhashes.db").exists());
}

#[test]
fn parallel_jobs_give_the_same_results() {
    let dir = fixture();
    let d = dir.path();
    for i in 0..40 {
        fs::write(d.join(format!("data/sub/file{i}")), format!("contents {i}")).unwrap();
    }
    let sorted = |mut lines: Vec<Value>| {
        lines.sort_by_key(|l| l["file_path"].as_str().unwrap().to_string());
        lines
    };
    let one = run(d, &["hash", "-j", "data"], 0);
    let many = sorted(run(d, &["hash", "-j", "-J", "8", "data"], 0));
    assert_eq!(one, many);

    run(d, &["hash", "-s", "-J", "8", "data"], 0);
    assert_eq!(run(d, &["verify", "-J", "8"], 0).len(), 43);
}

#[test]
fn failures_do_not_stop_the_run_unless_asked() {
    let dir = fixture();
    let d = dir.path();
    let lines = run(d, &["hash", "-j", "data", "no-such-dir"], 1);
    assert_eq!(lines.len(), 3);

    let output = hasher(d, &["hash", "-j", "--fail-fast", "no-such-dir", "data"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn decompress_hashes_the_contents() {
    let dir = fixture();
    let d = dir.path();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"hello").unwrap();
    fs::write(d.join("data/a.txt.gz"), gz.finish().unwrap()).unwrap();

    let plain = run(d, &["hash", "-j", "data/a.txt.gz"], 0);
    assert_ne!(plain[0]["sha256"], SHA256_HELLO);

    let lines = run(d, &["hash", "--decompress", "data"], 0);
    let inner = by_path(&lines, "data/a.txt.gz");
    assert_eq!(inner["sha256"], SHA256_HELLO);
    assert_eq!(inner["file_size"], 5);

    assert_eq!(run(d, &["verify", "--decompress"], 0).len(), 4);
    // Without the flag the .gz file itself is hashed, which does not match.
    assert_eq!(run(d, &["verify", "-M"], 1).len(), 1);
}

#[test]
fn copy_directory() {
    let dir = fixture();
    let d = dir.path();
    let lines = run(d, &["copy", "data", "out"], 0);
    assert_eq!(lines.len(), 3);
    assert_eq!(by_path(&lines, "out/sub/b.txt")["sha256"], SHA256_TEST_DATA);
    assert_eq!(fs::read(d.join("out/a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(d.join("out/sub/b.txt")).unwrap(), b"test data");
    assert_eq!(fs::read(d.join("out/empty")).unwrap(), b"");

    // The recorded hashes are those of the copies.
    assert_eq!(run(d, &["verify", "out"], 0).len(), 3);

    // No temporary files are left behind.
    let leftovers: Vec<_> = fs::read_dir(d.join("out"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("hasher-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// `--read-back` gives the same results, also when the recorded hash is of a
/// `.gz` file's contents rather than of the bytes copied.
#[test]
fn copy_read_back() {
    let dir = fixture();
    let d = dir.path();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(b"hello").unwrap();
    fs::write(d.join("data/a.txt.gz"), gz.finish().unwrap()).unwrap();

    let lines = run(
        d,
        &["copy", "--read-back", "-x", "-J", "2", "data", "out"],
        0,
    );
    assert_eq!(lines.len(), 4);
    assert_eq!(by_path(&lines, "out/a.txt")["sha256"], SHA256_HELLO);
    assert_eq!(by_path(&lines, "out/a.txt.gz")["sha256"], SHA256_HELLO);
    assert_eq!(
        fs::read(d.join("out/a.txt.gz")).unwrap(),
        fs::read(d.join("data/a.txt.gz")).unwrap()
    );
    assert_eq!(run(d, &["verify", "-x"], 0).len(), 4);

    // Nothing but the copies is left behind.
    let left: Vec<_> = fs::read_dir(d.join("out")).unwrap().collect();
    assert_eq!(left.len(), 4);
}

/// A disk that returns something other than what was written, played by
/// this test: while hasher is still writing a large file, the start of its
/// temporary file is overwritten. hasher has hashed those bytes already, so
/// only reading the copy back can notice.
#[test]
fn copy_read_back_catches_a_corrupted_copy() {
    use std::io::{Seek, SeekFrom};
    use std::time::{Duration, Instant};

    let dir = fixture();
    let d = dir.path();
    let data: Vec<u8> = (0..3u32 << 20).map(|i| (i % 251) as u8).collect();
    fs::write(d.join("big"), &data).unwrap();
    fs::create_dir(d.join("out")).unwrap();

    // Every algorithm at once, to make the copy take a while.
    let mut child = Command::new(env!("CARGO_BIN_EXE_hasher"))
        .args(["copy", "--read-back", "--all-algos", "-j", "big", "out/big"])
        .current_dir(d)
        .env_remove("HASHER_DB")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(120);
    let mut corrupted = false;
    while !corrupted && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
        let temporary = fs::read_dir(d.join("out"))
            .unwrap()
            .filter_map(|entry| entry.ok())
            .find(|entry| entry.metadata().is_ok_and(|m| m.len() > 0));
        if let Some(entry) = temporary {
            assert_ne!(entry.file_name(), "big", "the copy finished too soon");
            let mut file = fs::OpenOptions::new()
                .write(true)
                .open(entry.path())
                .unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            file.write_all(&[0xFF; 16]).unwrap();
            corrupted = true;
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(corrupted, "never saw the temporary file");

    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("read back differs"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "nothing may be reported as copied"
    );
    // Neither the corrupted copy nor its temporary file is left.
    assert_eq!(fs::read_dir(d.join("out")).unwrap().count(), 0);
    assert_eq!(fs::read(d.join("big")).unwrap(), data);

    // The same tampering goes unnoticed without --read-back, which is what
    // the option is for; and an undisturbed copy passes with it.
    run(d, &["copy", "--read-back", "-j", "big", "out/big"], 0);
    assert_eq!(fs::read(d.join("out/big")).unwrap(), data);
}

#[test]
fn copy_skip_existing() {
    let dir = fixture();
    let d = dir.path();
    run(d, &["copy", "-j", "data", "out"], 0);

    // Same size, different contents: only hashing tells them apart.
    fs::write(d.join("out/a.txt"), "HELLO").unwrap();
    let lines = run(
        d,
        &[
            "copy",
            "-j",
            "--skip-existing",
            "--no-hash-existing",
            "data",
            "out",
        ],
        0,
    );
    assert!(lines
        .iter()
        .all(|l| l["status"] == "skipped" && l["reason"] == "size match"));
    assert_eq!(fs::read(d.join("out/a.txt")).unwrap(), b"HELLO");

    let lines = run(d, &["copy", "-j", "--skip-existing", "data", "out"], 0);
    assert_eq!(by_path(&lines, "out/a.txt")["sha256"], SHA256_HELLO);
    assert_eq!(by_path(&lines, "out/empty")["reason"], "hash match");
    assert_eq!(fs::read(d.join("out/a.txt")).unwrap(), b"hello");
}

#[test]
fn copy_single_file_and_source_path() {
    let dir = fixture();
    let d = dir.path();
    fs::create_dir(d.join("out")).unwrap();

    let lines = run(d, &["copy", "-j", "data/a.txt", "out"], 0);
    assert_eq!(lines[0]["file_path"], "out/a.txt");
    let lines = run(
        d,
        &[
            "copy",
            "-j",
            "--store-source-path",
            "data/a.txt",
            "out/renamed.txt",
        ],
        0,
    );
    assert_eq!(lines[0]["file_path"], "data/a.txt");
    assert_eq!(fs::read(d.join("out/renamed.txt")).unwrap(), b"hello");
}

#[test]
fn copy_refuses_to_destroy_its_source() {
    let dir = fixture();
    let d = dir.path();

    // Onto itself.
    run(d, &["copy", "-j", "data/a.txt", "data/a.txt"], 1);
    run(d, &["copy", "-j", "data/a.txt", "data"], 1);
    assert_eq!(fs::read(d.join("data/a.txt")).unwrap(), b"hello");

    // Into itself.
    let output = hasher(d, &["copy", "-j", "data", "data/sub/copy"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!d.join("data/sub/copy").exists());
}

#[test]
fn dry_run_writes_nothing() {
    let dir = fixture();
    let d = dir.path();
    let lines = run(d, &["copy", "--dry-run", "data", "out"], 0);
    assert_eq!(lines.len(), 3);
    assert!(!d.join("out").exists());
    assert!(!d.join("myhashes.db").exists());

    run(d, &["hash", "--dry-run", "data"], 0);
    assert!(!d.join("myhashes.db").exists());
}

#[cfg(unix)]
#[test]
fn copy_does_not_write_through_a_symlink() {
    let dir = fixture();
    let d = dir.path();
    fs::create_dir(d.join("out")).unwrap();
    fs::write(d.join("precious"), "do not touch").unwrap();
    std::os::unix::fs::symlink(d.join("precious"), d.join("out/a.txt")).unwrap();

    run(d, &["copy", "-j", "data", "out"], 0);
    assert_eq!(fs::read(d.join("precious")).unwrap(), b"do not touch");
    assert_eq!(fs::read(d.join("out/a.txt")).unwrap(), b"hello");
    assert!(!fs::symlink_metadata(d.join("out/a.txt"))
        .unwrap()
        .is_symlink());
}

/// A copy takes the source's permissions, minus set-user-ID and friends, and
/// is not left readable by others when the source is not.
#[cfg(unix)]
#[test]
fn copy_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fixture();
    let d = dir.path();
    let mode = |path: &str| fs::metadata(d.join(path)).unwrap().permissions().mode() & 0o7777;
    fs::set_permissions(d.join("data/a.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(d.join("data/sub/b.txt"), fs::Permissions::from_mode(0o4755)).unwrap();

    run(d, &["copy", "-j", "data", "out"], 0);
    assert_eq!(mode("out/a.txt"), 0o600);
    assert_eq!(mode("out/sub/b.txt"), 0o755);
}

/// `-L` leaves links out and still hashes and copies everything else, from
/// every way of naming the root.
#[cfg(unix)]
#[test]
fn no_follow_symlinks() {
    let dir = fixture();
    let d = dir.path();
    std::os::unix::fs::symlink(d.join("data/a.txt"), d.join("data/link.txt")).unwrap();
    std::os::unix::fs::symlink(d.join("data/sub"), d.join("data/linked")).unwrap();

    assert_eq!(run(d, &["hash", "-j", "data"], 0).len(), 5);
    assert_eq!(run(d, &["hash", "-j", "-L", "data"], 0).len(), 3);
    assert_eq!(run(d, &["hash", "-j", "-L", "./data/"], 0).len(), 3);
    assert_eq!(run(d, &["hash", "-j", "-L", "data/a.txt"], 0).len(), 1);
    let absolute = d.join("data");
    assert_eq!(
        run(d, &["hash", "-j", "-L", absolute.to_str().unwrap()], 0).len(),
        3
    );
    assert_eq!(run(&d.join("data"), &["hash", "-j", "-L"], 0).len(), 3);

    assert_eq!(run(d, &["copy", "-j", "-L", "data", "out"], 0).len(), 3);
    assert!(!d.join("out/link.txt").exists() && !d.join("out/linked").exists());
}

/// File names and tables that look like SQL are data, never statements.
#[test]
fn sql_in_names_is_inert() {
    let dir = fixture();
    let d = dir.path();
    // Windows does not allow quotes or backslashes in file names.
    let names: &[&str] = if cfg!(windows) {
        &["x'); DROP TABLE hashes; --", "a`b%s' OR '1'='1", "a%20b;--"]
    } else {
        &[
            "x'); DROP TABLE hashes; --",
            "\"; DROP TABLE hashes; --",
            "a`b\\c%s' OR '1'='1",
        ]
    };
    for &name in names {
        fs::write(d.join("data").join(name), name).unwrap();
    }
    run(d, &["hash", "-s", "data"], 0);
    let lines = run(d, &["verify"], 0);
    assert_eq!(lines.len(), 6);
    for name in names {
        assert_eq!(by_path(&lines, &format!("data/{name}"))["valid"], true);
    }

    // A column that hasher did not make, with a name to match, is ignored.
    let altered = Command::new("sqlite3")
        .arg(d.join("myhashes.db"))
        .arg("alter table hashes add column \"sha256\"\"; drop table hashes; --\" blob;")
        .status();
    if altered.is_ok_and(|s| s.success()) {
        run(d, &["hash", "-s", "data"], 0);
        assert_eq!(run(d, &["verify"], 0).len(), 6);
    }

    for table in ["hashes; drop table hashes", "a\"b", "a'b", "a b", ""] {
        let output = hasher(d, &["hash", "--table", table, "data"]);
        assert_eq!(output.status.code(), Some(2), "{table:?}");
    }
    assert_eq!(run(d, &["verify"], 0).len(), 6);
}

#[cfg(unix)]
#[test]
fn special_files_are_left_out() {
    let dir = fixture();
    let d = dir.path();
    // Opening a FIFO for reading would block forever.
    let made = Command::new("mkfifo").arg(d.join("data/fifo")).status();
    if !made.is_ok_and(|s| s.success()) {
        return;
    }
    assert_eq!(run(d, &["hash", "-j", "data"], 0).len(), 3);
    run(d, &["hash", "-j", "data/fifo"], 0);
}

#[test]
fn config_file() {
    let dir = fixture();
    let d = dir.path();
    fs::write(
        d.join("config.toml"),
        "[database]\ndb_string = \"sqlite://custom.db\"\ntable_name = \"files\"\n\
         [hashes]\nsha256 = true\nblake3 = true\nmd5 = false\n\
         [options]\nretry_count = 5\n",
    )
    .unwrap();

    let lines = run(d, &["hash", "data/a.txt"], 0);
    let keys: Vec<&String> = lines[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["file_path", "file_size", "blake3", "sha256"]);
    assert!(d.join("custom.db").exists());
    assert_eq!(run(d, &["verify"], 0).len(), 1);

    // A config file that was asked for must exist.
    assert_eq!(
        hasher(d, &["hash", "-j", "-c", "missing.toml", "data"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn bad_table_name_is_rejected() {
    let dir = fixture();
    let output = hasher(
        dir.path(),
        &["hash", "--table", "x; drop table hashes", "data"],
    );
    assert_eq!(output.status.code(), Some(2));
}

/// A table laid out the way versions before 0.9 required, with the size
/// stored as `numeric` and no `hashed_at`, keeps working. Its `crc32` values
/// are in the old byte order: they fail with a note until they are converted
/// with the statement from docs/database.md.
#[test]
fn tables_from_older_versions() {
    let dir = fixture();
    let d = dir.path();
    let sql = format!(
        "create table hashes (file_path text not null, file_size numeric, crc32 blob, md5 blob, sha256 blob);\
         insert into hashes values ('data/a.txt', 5.0, x'86a61036', NULL, x'{SHA256_HELLO}');\
         insert into hashes values ('data/sub/b.txt', 9.0, x'00000000', NULL, x'{SHA256_TEST_DATA}');"
    );
    let created = Command::new("sqlite3")
        .arg(d.join("myhashes.db"))
        .arg(&sql)
        .status();
    if !created.is_ok_and(|s| s.success()) {
        eprintln!("sqlite3 command not available, skipping");
        return;
    }

    let lines = run(d, &["verify"], 1);
    let old = by_path(&lines, "data/a.txt");
    assert_eq!(
        (&old["valid"], &old["algorithm"], old["note"].is_string()),
        (&false.into(), &"crc32".into(), true)
    );
    // The other hashes of such a row are unaffected.
    let lines = run(d, &["verify", "-a", "sha256"], 0);
    assert_eq!(by_path(&lines, "data/a.txt")["valid"], true);

    let convert = "update hashes set crc32 = cast(substr(crc32, 4, 1) || substr(crc32, 3, 1) \
                   || substr(crc32, 2, 1) || substr(crc32, 1, 1) as blob) where length(crc32) = 4;";
    let converted = Command::new("sqlite3")
        .arg(d.join("myhashes.db"))
        .arg(convert)
        .status();
    assert!(converted.is_ok_and(|s| s.success()));

    let lines = run(d, &["verify"], 1);
    assert_eq!(by_path(&lines, "data/a.txt")["valid"], true);
    let bad = by_path(&lines, "data/sub/b.txt");
    assert!(bad["note"].is_null());
    assert_eq!(
        (&bad["algorithm"], &bad["original"]["size"]),
        (&"crc32".into(), &9.into())
    );

    // New results go into the same table, which gains what it lacks.
    run(d, &["hash", "-s", "-a", "sha256,blake3", "data"], 0);
    assert_eq!(run(d, &["verify"], 0).len(), 3);
}

/// The same round trip against whatever `HASHER_TEST_DB` points at.
#[test]
fn external_database() {
    let Ok(url) = std::env::var("HASHER_TEST_DB") else {
        return;
    };
    let dir = fixture();
    let d = dir.path();
    let table = format!("hasher_test_{}", std::process::id());
    let with_db = |args: &[&str]| {
        let mut full = vec!["--db", url.as_str(), "--table", table.as_str()];
        full.extend(args);
        full.iter().map(|s| s.to_string()).collect::<Vec<_>>()
    };
    let go = |args: &[&str], status: i32| {
        let owned = with_db(args);
        run(
            d,
            &owned.iter().map(String::as_str).collect::<Vec<_>>(),
            status,
        )
    };

    go(&["hash", "-s", "data"], 0);
    go(
        &[
            "hash",
            "-s",
            "-J",
            "4",
            "-a",
            "sha256,shake256_1024,crc64",
            "data",
        ],
        0,
    );
    assert_eq!(go(&["verify"], 0).len(), 3);
    assert_eq!(go(&["verify", "-a", "shake256_1024"], 0).len(), 3);

    fs::write(d.join("data/a.txt"), "HELLO").unwrap();
    let lines = go(&["verify", "-M"], 1);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["reason"], "mismatch");

    go(&["copy", "-s", "data", "out"], 0);
    assert_eq!(go(&["verify", "out"], 0).len(), 3);
}

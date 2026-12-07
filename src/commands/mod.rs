//! The commands, and what they share: walking directories, hashing one
//! path, and printing JSON.

use std::ffi::OsString;
use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};

use flate2::read::MultiGzDecoder;
use hasher::{Digests, Hasher};
use serde_json::{json, Map, Value};
use walkdir::WalkDir;

use crate::config::Settings;
use crate::db::Database;
use crate::error::{failure, Failure, Result};

pub mod copy;
pub mod hash;
pub mod verify;

/// How a run went, for the exit status.
#[derive(Default)]
pub struct Tally {
    pub succeeded: u64,
    pub failed: u64,
}

/// Print one JSON document per line (or pretty-printed) on standard output.
pub fn print_json(value: &Value, pretty: bool) -> Result<()> {
    let text = if pretty {
        serde_json::to_string_pretty(value)?
    } else {
        serde_json::to_string(value)?
    };
    let mut out = std::io::stdout().lock();
    writeln!(out, "{text}").map_err(|e| match e.kind() {
        // The reader went away (`| head`): stop without a fuss.
        std::io::ErrorKind::BrokenPipe => Failure(String::new()),
        _ => failure!("cannot write to standard output: {e}"),
    })
}

/// The JSON form of one hashed file: path, size, then one hex string per
/// algorithm.
pub fn record_json(path: &str, size: u64, digests: &Digests) -> Value {
    let mut map = Map::new();
    map.insert("file_path".into(), json!(path));
    map.insert("file_size".into(), json!(size));
    for (algorithm, digest) in digests.iter() {
        map.insert(algorithm.name().into(), json!(hex::encode(digest)));
    }
    Value::Object(map)
}

/// The form in which a file's path is recorded and printed.
///
/// One file must not get two spellings, or `verify` takes them for two
/// files: `a//b`, `a/./b` and, on Windows, `a/b` and `a\b` all become the
/// platform's plain form. Nothing is resolved; a leading `./` or `..` stays.
pub fn recorded(path: &Path) -> String {
    let plain: PathBuf = path.components().collect();
    plain.to_string_lossy().into_owned()
}

/// Store and/or print one result, as the settings say.
pub fn emit(
    settings: &Settings,
    db: &mut Option<Database>,
    path: &str,
    size: u64,
    digests: &Digests,
) -> Result<()> {
    if let Some(db) = db {
        db.insert(path, size, digests)?;
    }
    if !settings.sql_only {
        print_json(&record_json(path, size, digests), settings.pretty_json)?;
    }
    Ok(())
}

/// Open the database for writing results, unless this run stores nothing.
pub fn open_for_writing(settings: &Settings) -> Result<Option<Database>> {
    if settings.json_only || settings.dry_run {
        return Ok(None);
    }
    let mut db = Database::open(&settings.database, &settings.table, true, settings.use_wal)?;
    db.prepare(&settings.algorithms)?;
    Ok(Some(db))
}

pub fn is_gzip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("gz"))
}

/// Hash a file, or with `decompress` the decompressed contents of a `.gz`
/// file. Returns the number of bytes hashed. Everything is streamed, so
/// neither a huge file nor a decompression bomb costs memory.
pub fn hash_path(
    hasher: &mut Hasher,
    path: &Path,
    decompress: bool,
) -> std::result::Result<(u64, Digests), hasher::Error> {
    hash_open(hasher, &hasher::open_regular(path)?, path, decompress)
}

/// [`hash_path`] for a file that is already open, read from where it stands.
pub fn hash_open(
    hasher: &mut Hasher,
    file: &File,
    path: &Path,
    decompress: bool,
) -> std::result::Result<(u64, Digests), hasher::Error> {
    let stamp = |f: &File| f.metadata().map(|m| (m.len(), m.modified().ok()));
    let before = stamp(file)?;
    let contents = decompress && is_gzip(path);
    let result = if contents {
        hasher.hash_reader(MultiGzDecoder::new(BufReader::new(file)))?
    } else {
        hasher.hash_reader(file)?
    };
    if stamp(file)? != before || (!contents && result.0 != before.0) {
        return Err(hasher::Error::FileChanged);
    }
    Ok(result)
}

/// Opens the files a walk found.
///
/// When symbolic links are not to be followed, listing a file and opening
/// it are two steps, and whoever can write to the tree can swap the file, or
/// a directory above it, for a link in between. So the file is opened
/// refusing a link in its last component, and then has to be the very file
/// that sits at the link-free location below its root. A swap either fails
/// the open, moves the real location, or leaves a different file there.
pub struct Opener {
    /// The roots as given, with where they really are; `None` to follow links.
    roots: Option<Vec<(PathBuf, PathBuf)>>,
}

impl Opener {
    pub fn new(roots: &[PathBuf], settings: &Settings) -> Self {
        if settings.follow_symlinks {
            Opener { roots: None }
        } else {
            Self::refusing_links(roots)
        }
    }

    fn refusing_links(roots: &[PathBuf]) -> Self {
        let roots = roots
            .iter()
            .filter_map(|root| Some((root.clone(), root.canonicalize().ok()?)))
            .collect();
        Opener { roots: Some(roots) }
    }

    pub fn open(&self, path: &Path) -> std::result::Result<File, hasher::Error> {
        let Some(roots) = &self.roots else {
            return hasher::open_regular(path);
        };
        let through_link = || std::io::Error::other("reached through a symbolic link");

        let expected = roots
            .iter()
            .find_map(|(root, real)| {
                let below = path.strip_prefix(root).ok()?;
                Some(if below.as_os_str().is_empty() {
                    real.clone()
                } else {
                    real.join(below)
                })
            })
            .ok_or_else(through_link)?;
        let file = hasher::open_regular_no_follow(path)?;
        if path.canonicalize()? != expected || !same_file(&file, &expected)? {
            return Err(through_link().into());
        }
        Ok(file)
    }
}

/// Whether `file` is what `path` names right now.
fn same_file(file: &File, path: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (open, named) = (file.metadata()?, std::fs::symlink_metadata(path)?);
        Ok((open.dev(), open.ino()) == (named.dev(), named.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (file, path);
        Ok(true)
    }
}

/// Files that a walk must leave out: the SQLite database being written to.
pub struct Exclusions(Vec<(OsString, PathBuf)>);

impl Exclusions {
    pub fn of(db: &Option<Database>) -> Self {
        let files = db.as_ref().map(Database::sqlite_files).unwrap_or_default();
        Exclusions(
            files
                .into_iter()
                .filter_map(|file| {
                    // The journal files come and go, so resolve the
                    // directory rather than the file.
                    let name = file.file_name()?.to_os_string();
                    let parent = match file.parent() {
                        Some(p) if !p.as_os_str().is_empty() => p,
                        _ => Path::new("."),
                    };
                    Some((name.clone(), parent.canonicalize().ok()?.join(name)))
                })
                .collect(),
        )
    }

    fn contains(&self, path: &Path) -> bool {
        let Some(name) = path.file_name() else {
            return false;
        };
        self.0
            .iter()
            .any(|(n, full)| n == name && path.canonicalize().is_ok_and(|p| p == *full))
    }
}

/// The regular files at and below `roots`, in name order. Problems (an
/// unreadable directory, a symlink loop, a missing root) are yielded as
/// errors and the walk carries on.
pub fn walk<'a>(
    roots: &'a [PathBuf],
    settings: &'a Settings,
    exclude: &'a Exclusions,
) -> impl Iterator<Item = std::result::Result<PathBuf, String>> + Send + 'a {
    roots.iter().flat_map(move |root| {
        let walker = WalkDir::new(root)
            .max_depth(settings.max_depth)
            .follow_links(settings.follow_symlinks);
        let walker = if settings.breadth_first {
            // Files sort before directories, so a directory's own files
            // come before anything deeper.
            walker.sort_by(|a, b| {
                (a.file_type().is_dir(), a.file_name())
                    .cmp(&(b.file_type().is_dir(), b.file_name()))
            })
        } else {
            walker.sort_by_file_name()
        };
        walker.into_iter().filter_map(move |entry| match entry {
            Ok(entry) if entry.file_type().is_file() => {
                if exclude.contains(entry.path()) {
                    log::debug!("leaving out the database file {}", entry.path().display());
                    None
                } else {
                    Some(Ok(entry.into_path()))
                }
            }
            Ok(entry) => {
                if !entry.file_type().is_dir() {
                    log::debug!("not a regular file, left out: {}", entry.path().display());
                }
                None
            }
            Err(e) => Some(Err(e.to_string())),
        })
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn recorded_paths_have_one_spelling() {
        for same in ["data/sub/b", "data//sub/b", "data/./sub/b", "data/sub/b/"] {
            assert_eq!(recorded(Path::new(same)), "data/sub/b");
        }
        assert_eq!(recorded(Path::new("./a")), "./a");
        assert_eq!(recorded(Path::new("../a")), "../a");
        assert_eq!(recorded(Path::new("/a/b")), "/a/b");
    }

    /// What an attacker does between the walk listing a file and hasher
    /// opening it.
    #[test]
    fn opener_refuses_links_swapped_in_after_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        let outside = dir.path().join("outside");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(root.join("a"), "inside").unwrap();
        fs::write(root.join("sub/b"), "inside").unwrap();
        fs::write(outside.join("secret"), "outside").unwrap();
        fs::write(outside.join("sub/b"), "outside").unwrap();

        let opener = Opener::refusing_links(std::slice::from_ref(&root));
        assert!(opener.open(&root.join("a")).is_ok());
        assert!(opener.open(&root.join("sub/b")).is_ok());

        // The file itself becomes a link.
        fs::remove_file(root.join("a")).unwrap();
        symlink(outside.join("secret"), root.join("a")).unwrap();
        assert!(opener.open(&root.join("a")).is_err());

        // A directory above it becomes a link to a look-alike.
        fs::remove_dir_all(root.join("sub")).unwrap();
        symlink(outside.join("sub"), root.join("sub")).unwrap();
        assert!(opener.open(&root.join("sub/b")).is_err());

        // Not below any root at all.
        assert!(opener.open(&outside.join("secret")).is_err());

        // Following links, all of it opens.
        let following = Opener { roots: None };
        assert!(following.open(&root.join("a")).is_ok());
        assert!(following.open(&root.join("sub/b")).is_ok());
    }

    /// A root that is itself reached through a link is where the user
    /// pointed, and stays usable.
    #[test]
    fn opener_accepts_a_linked_root() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("real")).unwrap();
        fs::write(dir.path().join("real/a"), "x").unwrap();
        symlink(dir.path().join("real"), dir.path().join("link")).unwrap();

        let root = dir.path().join("link");
        let opener = Opener::refusing_links(std::slice::from_ref(&root));
        assert!(opener.open(&root.join("a")).is_ok());
    }
}

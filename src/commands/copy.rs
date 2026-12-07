//! `hasher copy`: copy files, hashing the bytes as they are written.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use hasher::{Algorithm, Digests, Hasher};
use serde_json::json;

use super::{
    emit, hash_open, is_gzip, open_for_writing, print_json, recorded, walk, Exclusions, Opener,
    Tally,
};
use crate::cli::CopyArgs;
use crate::config::Settings;
use crate::error::{failure, Failure, Result};
use crate::pool;

enum Outcome {
    Copied {
        path: PathBuf,
        size: u64,
        digests: Digests,
    },
    Skipped {
        path: PathBuf,
        reason: &'static str,
    },
}

type Job = std::result::Result<(PathBuf, PathBuf), String>;

pub fn run(mut args: CopyArgs, settings: &Settings) -> Result<Tally> {
    settings.command_defaults.apply_to_copy(&mut args);
    let source_meta =
        fs::metadata(&args.source).map_err(|e| failure!("{}: {e}", args.source.display()))?;
    let mut db = open_for_writing(settings)?;
    let exclude = Exclusions::of(&db);
    let roots = [args.source.clone()];
    let opener = Opener::new(&roots, settings);

    let jobs: Box<dyn Iterator<Item = Job> + Send + '_> = if source_meta.is_dir() {
        // Copying a directory into itself would copy its own output.
        let source = fs::canonicalize(&args.source)?;
        if resolve(&args.destination)?.starts_with(&source) {
            return Err(failure!(
                "destination {} is inside the source directory",
                args.destination.display()
            ));
        }
        Box::new(walk(&roots, settings, &exclude).map(|item| {
            let path = item?;
            let relative = path
                .strip_prefix(&args.source)
                .map_err(|_| format!("{}: outside the source directory", path.display()))?;
            let destination = args.destination.join(relative);
            Ok((path, destination))
        }))
    } else {
        let destination = match args.source.file_name() {
            Some(name) if args.destination.is_dir() => args.destination.join(name),
            _ => args.destination.clone(),
        };
        Box::new(std::iter::once(Ok((args.source.clone(), destination))))
    };

    let threads = settings.threads_per_file();
    let mut tally = Tally::default();
    let mut skipped = 0u64;
    let mut fatal: Option<Failure> = None;

    pool::run(
        settings.jobs,
        jobs,
        |job| {
            let (source, destination) = job?;
            copy_file(&source, &destination, &args, settings, &opener, threads)
                .map_err(|e| format!("{} -> {}: {e}", source.display(), destination.display()))
        },
        |result: std::result::Result<Outcome, String>| {
            let done = match result {
                Ok(Outcome::Copied {
                    path,
                    size,
                    digests,
                }) => {
                    tally.succeeded += 1;
                    emit(settings, &mut db, &recorded(&path), size, &digests)
                }
                Ok(Outcome::Skipped { path, reason }) => {
                    skipped += 1;
                    if settings.silent_failures || settings.sql_only {
                        log::info!("skipped {} ({reason})", path.display());
                        Ok(())
                    } else {
                        let note = json!({
                            "status": "skipped",
                            "file_path": recorded(&path),
                            "reason": reason,
                        });
                        print_json(&note, settings.pretty_json)
                    }
                }
                Err(message) => {
                    tally.failed += 1;
                    if settings.fail_fast {
                        Err(Failure(message))
                    } else {
                        if !settings.silent_failures {
                            log::error!("{message}");
                        }
                        Ok(())
                    }
                }
            };
            match done {
                Ok(()) => ControlFlow::Continue(()),
                Err(e) => {
                    fatal = Some(e);
                    ControlFlow::Break(())
                }
            }
        },
    );

    if let Some(db) = &mut db {
        db.commit()?;
    }
    if let Some(e) = fatal {
        return Err(e);
    }
    log::info!(
        "copied {} files, skipped {skipped}, {} failed",
        tally.succeeded,
        tally.failed
    );
    Ok(tally)
}

fn copy_file(
    source: &Path,
    destination: &Path,
    args: &CopyArgs,
    settings: &Settings,
    opener: &Opener,
    threads: usize,
) -> std::result::Result<Outcome, hasher::Error> {
    let input = opener.open(source)?;
    let before = input.metadata()?;
    let recorded = if args.store_source_path {
        source
    } else {
        destination
    };

    if let Ok(existing) = fs::metadata(destination) {
        if existing.is_dir() {
            return Err(io::Error::other("destination is a directory").into());
        }
        if fs::canonicalize(source)? == fs::canonicalize(destination)? {
            return Err(io::Error::other("source and destination are the same file").into());
        }
        if args.skip_existing && existing.is_file() {
            if let Some(reason) = same_contents(source, destination, args.no_hash_existing)? {
                return Ok(Outcome::Skipped {
                    path: destination.to_path_buf(),
                    reason,
                });
            }
        }
    }

    // With --decompress the recorded hash is of a .gz file's contents, as
    // `hash` and `verify` have it, which takes a separate pass. Otherwise
    // the bytes are hashed on their way to the destination.
    let hash_contents = settings.decompress && is_gzip(source);
    let check_only = [Algorithm::parse("sha256")?];
    let algorithms = match (hash_contents, args.read_back) {
        (false, _) => &settings.algorithms[..],
        // Reading back needs something to compare.
        (true, true) => &check_only[..],
        (true, false) => &[][..],
    };
    let mut hasher = Hasher::new(algorithms.iter().cloned()).with_threads(threads);

    let (mut size, mut digests) = if settings.dry_run {
        let result = hasher.hash_reader(&input)?;
        ensure_unchanged(&input, &before, result.0)?;
        result
    } else {
        // Reading back is pointless before the data has reached the disk.
        let sync = args.read_back || !args.no_sync;
        write_atomically(
            &mut hasher,
            &input,
            &before,
            destination,
            sync,
            args.read_back,
        )?
    };

    if hash_contents {
        // The same open file again, not whatever the path names by now.
        (&input).seek(SeekFrom::Start(0))?;
        let mut hasher = Hasher::new(settings.algorithms.iter().cloned()).with_threads(threads);
        (size, digests) = hash_open(&mut hasher, &input, source, true)?;
    }

    Ok(Outcome::Copied {
        path: recorded.to_path_buf(),
        size,
        digests,
    })
}

/// Copy `input` to `destination` through a temporary file in the same
/// directory, renamed into place once complete. A failed copy therefore
/// never leaves a truncated file under the destination's name, and nothing
/// is ever written through a symlink sitting at the destination.
fn write_atomically(
    hasher: &mut Hasher,
    input: &File,
    input_meta: &fs::Metadata,
    destination: &Path,
    sync: bool,
    read_back: bool,
) -> std::result::Result<(u64, Digests), hasher::Error> {
    let name = destination
        .file_name()
        .ok_or_else(|| io::Error::other("destination has no file name"))?;
    let directory = match destination.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;

    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(format!(".{}.hasher-tmp", std::process::id()));
    let temp = TempFile(directory.join(temp_name));

    // `create_new` refuses to open anything that already exists. The file
    // is private until it is complete: a copy of a file only its owner may
    // read must not be readable by others while it is being written.
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let output = options.open(&temp.0)?;
    let result = hasher.copy(input, &output)?;
    // A source that changed mid-copy leaves the destination untouched.
    ensure_unchanged(input, input_meta, result.0)?;

    // Best effort: not every filesystem supports these.
    let _ = output.set_permissions(copied_permissions(input_meta));
    if let Ok(modified) = input_meta.modified() {
        let _ = output.set_modified(modified);
    }
    // The data has to be on the disk before the file takes the destination's
    // name: otherwise a crash shortly after could leave an empty or partial
    // file there, with its hash already recorded. This is also where a disk
    // that failed to take the data says so.
    if sync {
        output.sync_all()?;
    }
    drop(output);
    if read_back {
        let reread = File::open(&temp.0)?;
        drop_cache(&reread);
        if hasher.hash_reader(&reread)? != result {
            return Err(
                io::Error::other("the copy read back differs from what was written").into(),
            );
        }
    }

    fs::rename(&temp.0, destination)?;
    temp.keep();
    if sync {
        sync_directory(directory);
    }
    Ok(result)
}

/// Ask the system to forget its cached copy of `file`, so that reading it
/// comes from the disk rather than from the memory it was just written
/// from. Only a request, and only made where it exists.
fn drop_cache(file: &File) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for the duration of the call, and
        // the call takes no pointers.
        unsafe {
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

/// Make a rename in `directory` durable, where directories can be synced.
fn sync_directory(directory: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = File::open(directory) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = directory;
}

/// The source's permissions without set-user-ID, set-group-ID and sticky
/// bits: the copy belongs to whoever runs the copy, and must not become a
/// set-user-ID program of theirs.
fn copied_permissions(source: &fs::Metadata) -> fs::Permissions {
    #[allow(unused_mut)]
    let mut permissions = source.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() & 0o777);
    }
    permissions
}

/// Fail if `file` no longer looks the way it did when `before` was taken, or
/// if a different number of bytes was read from it.
fn ensure_unchanged(
    file: &File,
    before: &fs::Metadata,
    bytes_read: u64,
) -> std::result::Result<(), hasher::Error> {
    let after = file.metadata()?;
    if after.len() != before.len()
        || after.modified().ok() != before.modified().ok()
        || bytes_read != before.len()
    {
        return Err(hasher::Error::FileChanged);
    }
    Ok(())
}

/// Removes the file when dropped, unless told to keep it.
struct TempFile(PathBuf);

impl TempFile {
    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Why `destination` can be taken to already hold `source`'s data, if it can.
fn same_contents(
    source: &Path,
    destination: &Path,
    sizes_only: bool,
) -> std::result::Result<Option<&'static str>, hasher::Error> {
    if fs::metadata(source)?.len() != fs::metadata(destination)?.len() {
        return Ok(None);
    }
    if sizes_only {
        return Ok(Some("size match"));
    }
    let mut hasher = Hasher::new([Algorithm::parse("sha256")?]);
    let (_, ours) = hasher.hash_file(source)?;
    let (_, theirs) = hasher.hash_file(destination)?;
    Ok((ours == theirs).then_some("hash match"))
}

/// `path` made absolute with symlinks resolved, as far as it exists.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(resolved) = existing.canonicalize() {
            return Ok(rest
                .iter()
                .rev()
                .fold(resolved, |path, name| path.join(name)));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return Ok(absolute),
        }
    }
}

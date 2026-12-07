//! `hasher hash`: hash files, directories or standard input.

use std::ops::ControlFlow;
use std::path::PathBuf;

use hasher::Hasher;

use super::{emit, hash_open, open_for_writing, recorded, walk, Exclusions, Opener, Tally};
use crate::cli::HashArgs;
use crate::config::Settings;
use crate::error::{failure, Failure, Result};
use crate::pool;

pub fn run(args: HashArgs, settings: &Settings) -> Result<Tally> {
    let mut db = open_for_writing(settings)?;
    let mut tally = Tally::default();

    if args.stdin {
        if args.paths.len() > 1 {
            return Err(failure!("--stdin takes at most one name"));
        }
        let name = args
            .paths
            .first()
            .map_or("-".into(), |p| p.to_string_lossy().into_owned());
        let mut hasher = Hasher::new(settings.algorithms.iter().cloned());
        let (size, digests) = hasher
            .hash_reader(std::io::stdin().lock())
            .map_err(|e| failure!("standard input: {e}"))?;
        emit(settings, &mut db, &name, size, &digests)?;
        tally.succeeded = 1;
    } else {
        let roots = if args.paths.is_empty() {
            vec![PathBuf::from(".")]
        } else {
            args.paths
        };
        let exclude = Exclusions::of(&db);
        let opener = Opener::new(&roots, settings);
        let threads = settings.threads_per_file();
        let mut fatal: Option<Failure> = None;

        pool::run(
            settings.jobs,
            walk(&roots, settings, &exclude),
            |item| {
                let path = item?;
                let mut hasher =
                    Hasher::new(settings.algorithms.iter().cloned()).with_threads(threads);
                let hashed = opener
                    .open(&path)
                    .and_then(|file| hash_open(&mut hasher, &file, &path, settings.decompress));
                match hashed {
                    Ok((size, digests)) => Ok((path, size, digests)),
                    Err(e) => Err(format!("{}: {e}", path.display())),
                }
            },
            |result: std::result::Result<_, String>| match result {
                Ok((path, size, digests)) => {
                    match emit(settings, &mut db, &recorded(&path), size, &digests) {
                        Ok(()) => {
                            tally.succeeded += 1;
                            ControlFlow::Continue(())
                        }
                        // Not being able to record results ends the run.
                        Err(e) => {
                            fatal = Some(e);
                            ControlFlow::Break(())
                        }
                    }
                }
                Err(message) => {
                    tally.failed += 1;
                    if settings.fail_fast {
                        fatal = Some(Failure(message));
                        return ControlFlow::Break(());
                    }
                    if !settings.silent_failures {
                        log::error!("{message}");
                    }
                    ControlFlow::Continue(())
                }
            },
        );

        if let Some(e) = fatal {
            // Keep what was hashed before the failure.
            if let Some(db) = &mut db {
                db.commit()?;
            }
            return Err(e);
        }
    }

    if let Some(db) = &mut db {
        db.commit()?;
    }
    log::info!("hashed {} files, {} failed", tally.succeeded, tally.failed);
    Ok(tally)
}

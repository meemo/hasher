//! `hasher verify`: check files against their recorded hashes.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::Path;

use hasher::{Algorithm, Hasher};
use serde_json::json;

use super::{hash_path, print_json, Tally};
use crate::cli::VerifyArgs;
use crate::config::Settings;
use crate::db::{Database, Record};
use crate::error::{Failure, Result};
use crate::pool;

enum Verdict {
    Valid,
    Mismatch {
        algorithm: String,
        stored: Vec<u8>,
        current: Vec<u8>,
        current_size: u64,
    },
    Missing,
    /// The record holds no hash that can be checked.
    NoHashes,
    Error(String),
}

pub fn run(mut args: VerifyArgs, settings: &Settings) -> Result<Tally> {
    settings.command_defaults.apply_to_verify(&mut args);
    let mut db = Database::open(&settings.database, &settings.table, false, false)?;
    let records = latest_per_path(db.records()?, &args);
    drop(db);
    log::info!("verifying {} files", records.len());

    // Everything recorded is checked unless algorithms were named.
    let only: Option<&[Algorithm]> = settings
        .algorithms_explicit
        .then_some(&settings.algorithms[..]);
    let threads = settings.threads_per_file();
    let mut tally = Tally::default();
    let mut fatal: Option<Failure> = None;
    let mut old_crc32 = false;

    pool::run(
        settings.jobs,
        records.into_iter(),
        |record| {
            let verdict = check(&record, only, settings.decompress, threads);
            (record, verdict)
        },
        |(record, verdict)| {
            let valid = matches!(verdict, Verdict::Valid);
            if let Verdict::Mismatch {
                algorithm,
                stored,
                current,
                ..
            } = &verdict
            {
                old_crc32 |= is_old_crc32(algorithm, stored, current);
            }
            if valid {
                tally.succeeded += 1;
            } else {
                tally.failed += 1;
            }

            if let Verdict::Error(message) = &verdict {
                if settings.fail_fast {
                    fatal = Some(Failure(format!("{}: {message}", record.path)));
                    return ControlFlow::Break(());
                }
                if !settings.silent_failures {
                    log::error!("{}: {message}", record.path);
                }
            }
            if !(valid && args.mismatches_only) {
                if let Err(e) = print_json(&report(&record, &verdict), settings.pretty_json) {
                    fatal = Some(e);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        },
    );

    if let Some(e) = fatal {
        return Err(e);
    }
    if old_crc32 {
        log::warn!("{OLD_CRC32_NOTE}");
    }
    if tally.failed > 0 {
        log::error!(
            "{} of {} files failed verification",
            tally.failed,
            tally.succeeded + tally.failed
        );
    } else {
        log::info!("all {} files verified", tally.succeeded);
    }
    Ok(tally)
}

/// A file hashed several times has several rows; the newest one is what the
/// file should look like now. Rows from before `hashed_at` existed count as
/// oldest, and among equals the later row wins.
fn latest_per_path(records: Vec<Record>, args: &VerifyArgs) -> Vec<Record> {
    let wanted = |record: &Record| {
        args.paths.is_empty()
            || args
                .paths
                .iter()
                .any(|prefix| Path::new(&record.path).starts_with(prefix))
    };

    let mut latest: HashMap<String, Record> = HashMap::new();
    for record in records.into_iter().filter(wanted) {
        match latest.get(&record.path) {
            Some(kept) if kept.hashed_at > record.hashed_at => {}
            _ => {
                latest.insert(record.path.clone(), record);
            }
        }
    }
    let mut records: Vec<Record> = latest.into_values().collect();
    records.sort_by(|a, b| a.path.cmp(&b.path));
    records
}

fn check(record: &Record, only: Option<&[Algorithm]>, decompress: bool, threads: usize) -> Verdict {
    let expected: Vec<&(Algorithm, Vec<u8>)> = record
        .hashes
        .iter()
        .filter(|(algorithm, _)| only.is_none_or(|only| only.contains(algorithm)))
        .collect();
    if expected.is_empty() {
        return Verdict::NoHashes;
    }

    let mut hasher = Hasher::new(expected.iter().map(|(a, _)| a.clone())).with_threads(threads);
    let (current_size, digests) = match hash_path(&mut hasher, Path::new(&record.path), decompress)
    {
        Ok(result) => result,
        Err(hasher::Error::Io(e)) if e.kind() == ErrorKind::NotFound => return Verdict::Missing,
        Err(e) => return Verdict::Error(e.to_string()),
    };

    for (algorithm, stored) in expected {
        let current = digests.get(algorithm.name()).unwrap_or_default();
        if current != stored.as_slice() {
            return Verdict::Mismatch {
                algorithm: algorithm.name().to_string(),
                stored: stored.clone(),
                current: current.to_vec(),
                current_size,
            };
        }
    }
    Verdict::Valid
}

const OLD_CRC32_NOTE: &str =
    "stored crc32 is in the byte order used before 0.9; convert the table, see docs/database.md";

/// Whether a crc32 mismatch is a row written before 0.9, which stored the
/// value least significant byte first. Such a row still fails: accepting
/// both orders would double the chance of a 32-bit checksum passing by
/// accident. This only explains the failure.
fn is_old_crc32(algorithm: &str, stored: &[u8], current: &[u8]) -> bool {
    algorithm == "crc32" && stored.len() == 4 && stored.iter().rev().eq(current.iter())
}

fn report(record: &Record, verdict: &Verdict) -> serde_json::Value {
    let path = &record.path;
    match verdict {
        Verdict::Valid => json!({ "valid": true, "file_path": path }),
        Verdict::Mismatch {
            algorithm,
            stored,
            current,
            current_size,
        } => {
            let mut report = json!({
                "valid": false,
                "file_path": path,
                "reason": "mismatch",
                "algorithm": algorithm,
                "original": { "size": record.size, "hash": hex::encode(stored) },
                "current": { "size": current_size, "hash": hex::encode(current) },
            });
            if is_old_crc32(algorithm, stored, current) {
                report["note"] = OLD_CRC32_NOTE.into();
            }
            report
        }
        Verdict::Missing => json!({
            "valid": false,
            "file_path": path,
            "reason": "file not found",
            "original": { "size": record.size },
        }),
        Verdict::NoHashes => json!({
            "valid": false,
            "file_path": path,
            "reason": "no hashes to check",
        }),
        Verdict::Error(message) => json!({
            "valid": false,
            "file_path": path,
            "reason": "error",
            "error": message,
        }),
    }
}

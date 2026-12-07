//! The config file, and its merge with the command line into [`Settings`].

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use hasher::Algorithm;
use serde::Deserialize;

use crate::cli::{CopyArgs, Options, VerifyArgs};
use crate::error::{failure, Result};

const DEFAULT_CONFIG_FILE: &str = "config.toml";
const DEFAULT_DATABASE: &str = "sqlite://myhashes.db";
const DEFAULT_TABLE: &str = "hashes";
const DEFAULT_MAX_DEPTH: usize = 30;

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileConfig {
    database: DatabaseSection,
    /// `name = true/false`. Absent means the default set.
    hashes: Option<BTreeMap<String, bool>>,
    options: OptionsSection,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DatabaseSection {
    #[serde(alias = "url")]
    db_string: Option<String>,
    #[serde(alias = "table")]
    table_name: Option<String>,
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OptionsSection {
    fail_fast: bool,
    silent_failures: bool,
    sql_only: bool,
    json_only: bool,
    pretty_json: bool,
    use_wal: bool,
    max_depth: Option<usize>,
    no_follow_symlinks: bool,
    breadth_first: bool,
    dry_run: bool,
    decompress: bool,
    jobs: Option<usize>,
    // Defaults for the options of single commands.
    mismatches_only: bool,
    store_source_path: bool,
    skip_existing: bool,
    no_hash_existing: bool,
    read_back: bool,
    no_sync: bool,
    /// Options of earlier versions end up here and are reported, so an old
    /// config file keeps working.
    #[serde(flatten)]
    unknown: BTreeMap<String, toml::Value>,
}

/// What the config file sets for options that belong to one command. The
/// command line can turn these on, not off.
#[derive(Default, Clone, Copy)]
pub struct CommandDefaults {
    mismatches_only: bool,
    store_source_path: bool,
    skip_existing: bool,
    no_hash_existing: bool,
    read_back: bool,
    no_sync: bool,
}

impl CommandDefaults {
    pub fn apply_to_copy(self, args: &mut CopyArgs) {
        args.store_source_path |= self.store_source_path;
        args.skip_existing |= self.skip_existing;
        args.no_hash_existing |= self.no_hash_existing;
        args.read_back |= self.read_back;
        args.no_sync |= self.no_sync;
    }

    pub fn apply_to_verify(self, args: &mut VerifyArgs) {
        args.mismatches_only |= self.mismatches_only;
    }
}

/// Everything the commands need to know, after the command line has been
/// laid over the config file.
pub struct Settings {
    pub database: String,
    pub table: String,
    pub algorithms: Vec<Algorithm>,
    /// Whether the algorithms were named on the command line, as opposed to
    /// coming from the config file or the defaults.
    pub algorithms_explicit: bool,
    pub sql_only: bool,
    pub json_only: bool,
    pub pretty_json: bool,
    pub dry_run: bool,
    pub jobs: usize,
    pub decompress: bool,
    pub max_depth: usize,
    pub follow_symlinks: bool,
    pub breadth_first: bool,
    pub fail_fast: bool,
    pub silent_failures: bool,
    pub use_wal: bool,
    pub command_defaults: CommandDefaults,
}

impl Settings {
    pub fn load(cli: &Options) -> Result<Self> {
        let file = match &cli.config_file {
            // A config file that was asked for has to exist.
            Some(path) => {
                read(path)?.ok_or_else(|| failure!("config file {} not found", path.display()))?
            }
            None => read(Path::new(DEFAULT_CONFIG_FILE))?.unwrap_or_default(),
        };
        Self::resolve(cli, file)
    }

    fn resolve(cli: &Options, file: FileConfig) -> Result<Self> {
        for key in file.unknown.keys() {
            log::warn!("config file: unknown section [{key}] ignored");
        }
        for key in file.database.unknown.keys() {
            log::warn!("config file: unknown [database] setting {key} ignored");
        }
        for key in file.options.unknown.keys() {
            log::warn!("config file: unknown [options] setting {key} ignored");
        }

        let algorithms_explicit = cli.all_algos || !cli.algo.is_empty();
        let algorithms = if cli.all_algos {
            Algorithm::builtin().collect()
        } else if !cli.algo.is_empty() {
            parse_algorithms(cli.algo.iter().map(String::as_str))?
        } else if let Some(hashes) = &file.hashes {
            let enabled = hashes
                .iter()
                .filter(|(_, on)| **on)
                .map(|(name, _)| name.as_str());
            parse_algorithms(enabled).map_err(|e| failure!("config file [hashes]: {}", e.0))?
        } else {
            Algorithm::defaults()
        };

        let opts = &file.options;
        let sql_only = cli.sql_only || (opts.sql_only && !cli.json_only);
        let json_only = cli.json_only || (opts.json_only && !cli.sql_only);
        if sql_only && json_only {
            return Err(failure!(
                "config file: sql_only and json_only cannot both be set"
            ));
        }

        let jobs = cli.jobs.or(opts.jobs).unwrap_or(1);
        if jobs == 0 {
            return Err(failure!("--jobs must be at least 1"));
        }

        Ok(Settings {
            database: cli
                .db
                .clone()
                .or(file.database.db_string)
                .unwrap_or_else(|| DEFAULT_DATABASE.to_string()),
            table: cli
                .table
                .clone()
                .or(file.database.table_name)
                .unwrap_or_else(|| DEFAULT_TABLE.to_string()),
            algorithms,
            algorithms_explicit,
            sql_only,
            json_only,
            pretty_json: cli.pretty_json || opts.pretty_json,
            dry_run: cli.dry_run || opts.dry_run,
            jobs,
            decompress: cli.decompress || opts.decompress,
            max_depth: cli
                .max_depth
                .or(opts.max_depth)
                .unwrap_or(DEFAULT_MAX_DEPTH),
            follow_symlinks: !(cli.no_follow_symlinks || opts.no_follow_symlinks),
            breadth_first: cli.breadth_first || opts.breadth_first,
            fail_fast: cli.fail_fast || opts.fail_fast,
            silent_failures: cli.silent_failures || opts.silent_failures,
            use_wal: cli.use_wal || opts.use_wal,
            command_defaults: CommandDefaults {
                mismatches_only: opts.mismatches_only,
                store_source_path: opts.store_source_path,
                skip_existing: opts.skip_existing,
                no_hash_existing: opts.no_hash_existing,
                read_back: opts.read_back,
                no_sync: opts.no_sync,
            },
        })
    }

    /// Threads one file's hashing may use, so that `jobs` files at once do
    /// not oversubscribe the machine.
    pub fn threads_per_file(&self) -> usize {
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        (cpus / self.jobs).max(1)
    }
}

fn read(path: &Path) -> Result<Option<FileConfig>> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text)
            .map(Some)
            .map_err(|e| failure!("config file {}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failure!("config file {}: {e}", path.display())),
    }
}

/// Unknown names are an error: silently hashing with fewer algorithms than
/// asked for is how hashes go missing.
fn parse_algorithms<'a>(names: impl Iterator<Item = &'a str>) -> Result<Vec<Algorithm>> {
    let mut algorithms = Vec::new();
    for name in names {
        let algorithm = Algorithm::parse(name.trim())?;
        if !algorithms.contains(&algorithm) {
            algorithms.push(algorithm);
        }
    }
    if algorithms.is_empty() {
        return Err(failure!("no hash algorithms selected"));
    }
    Ok(algorithms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn settings(args: &[&str], config: &str) -> Result<Settings> {
        let mut argv = vec!["hasher", "hash"];
        argv.extend(args);
        let cli = Cli::try_parse_from(argv).unwrap();
        Settings::resolve(&cli.options, toml::from_str(config).unwrap())
    }

    fn names(settings: &Settings) -> Vec<&str> {
        settings.algorithms.iter().map(|a| a.name()).collect()
    }

    #[test]
    fn defaults() {
        let s = settings(&[], "").unwrap();
        assert_eq!(names(&s), ["crc32", "md5", "sha1", "sha256"]);
        assert_eq!(s.database, "sqlite://myhashes.db");
        assert_eq!(s.table, "hashes");
        assert_eq!(s.jobs, 1);
        assert!(s.follow_symlinks && !s.algorithms_explicit);
    }

    #[test]
    fn config_file_then_command_line() {
        let config = r#"
            [database]
            db_string = "postgres://db.example/hashes"
            table_name = "files"
            [hashes]
            sha256 = true
            md5 = false
            shake256_1024 = true
            [options]
            pretty_json = true
            max_depth = 3
        "#;
        let s = settings(&[], config).unwrap();
        assert_eq!(names(&s), ["sha256", "shake256_1024"]);
        assert_eq!(
            (s.database.as_str(), s.table.as_str()),
            ("postgres://db.example/hashes", "files")
        );
        assert!(s.pretty_json);
        assert_eq!(s.max_depth, 3);

        let s = settings(
            &["-a", "blake3,crc32c", "-D", "other.db", "-m", "9"],
            config,
        )
        .unwrap();
        assert_eq!(names(&s), ["blake3", "crc32c"]);
        assert!(s.algorithms_explicit);
        assert_eq!(s.database, "other.db");
        assert_eq!(s.max_depth, 9);
    }

    #[test]
    fn unknown_algorithms_are_errors() {
        assert!(settings(&["-a", "sha256,sha257"], "").is_err());
        assert!(settings(&[], "[hashes]\nsha257 = true").is_err());
        // Switched off, an unknown name does no harm (old config files).
        assert!(settings(&[], "[hashes]\nsha257 = false\nmd5 = true").is_ok());
        assert!(settings(&[], "[hashes]\nmd5 = false").is_err());
    }

    #[test]
    fn output_selection() {
        assert!(settings(&[], "[options]\nsql_only = true\njson_only = true").is_err());
        // The command line wins over the config file.
        let s = settings(&["-j"], "[options]\nsql_only = true").unwrap();
        assert!(s.json_only && !s.sql_only);
    }

    #[test]
    fn command_options_from_the_config_file() {
        use clap::Parser;
        let config = "[options]\nskip_existing = true\nno_sync = true\nmismatches_only = true";
        let defaults = settings(&[], config).unwrap().command_defaults;

        let cli = Cli::try_parse_from(["hasher", "copy", "-R", "a", "b"]).unwrap();
        let crate::cli::Command::Copy(mut copy) = cli.command else {
            panic!()
        };
        defaults.apply_to_copy(&mut copy);
        assert!(copy.skip_existing && copy.no_sync && copy.read_back);
        assert!(!copy.store_source_path && !copy.no_hash_existing);

        let cli = Cli::try_parse_from(["hasher", "verify"]).unwrap();
        let crate::cli::Command::Verify(mut verify) = cli.command else {
            panic!()
        };
        defaults.apply_to_verify(&mut verify);
        assert!(verify.mismatches_only);
    }

    #[test]
    fn options_of_older_versions_are_tolerated() {
        let config = "[options]\nretry_count = 5\ncompress = true\nhash_both = true";
        assert!(settings(&[], config).is_ok());
    }
}

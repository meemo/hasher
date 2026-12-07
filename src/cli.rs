//! Command line definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(version, about, max_term_width = 100)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    #[command(flatten)]
    pub options: Options,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Hash files and record the results
    Hash(HashArgs),
    /// Check files against the hashes recorded in the database
    Verify(VerifyArgs),
    /// Copy files, hashing them as they are written
    Copy(CopyArgs),
    /// List the supported hash algorithms
    Algorithms,
}

/// Options shared by every command. They may be given before or after the
/// command name.
#[derive(Args, Debug)]
pub struct Options {
    /// Hash algorithms to use, comma separated (e.g. sha256,blake3,shake256_1024)
    #[arg(
        short = 'a',
        long,
        value_delimiter = ',',
        value_name = "NAMES",
        global = true
    )]
    pub algo: Vec<String>,

    /// Use every supported algorithm
    #[arg(long, global = true, conflicts_with = "algo")]
    pub all_algos: bool,

    /// Database to use: a file path (SQLite) or a sqlite://, postgres:// or mysql:// URL
    #[arg(
        short = 'D',
        long,
        visible_alias = "db-path",
        env = "HASHER_DB",
        hide_env_values = true,
        value_name = "PATH|URL",
        global = true
    )]
    pub db: Option<String>,

    /// Database table to use
    #[arg(long, value_name = "NAME", global = true)]
    pub table: Option<String>,

    /// Only write to the database, print no JSON
    #[arg(short = 's', long, global = true, conflicts_with = "json_only")]
    pub sql_only: bool,

    /// Only print JSON, do not touch the database
    #[arg(short = 'j', long, global = true)]
    pub json_only: bool,

    /// Pretty-print JSON output
    #[arg(short = 'p', long, global = true)]
    pub pretty_json: bool,

    /// Do everything except write: nothing is stored or copied
    #[arg(short = 't', long, global = true)]
    pub dry_run: bool,

    /// Number of files to process at once [default: 1]
    #[arg(short = 'J', long, value_name = "N", global = true)]
    pub jobs: Option<usize>,

    /// Hash the decompressed contents of .gz files instead of the files themselves
    #[arg(short = 'x', long, global = true)]
    pub decompress: bool,

    /// Maximum directory depth to descend [default: 30]
    #[arg(short = 'm', long, value_name = "N", global = true)]
    pub max_depth: Option<usize>,

    /// Do not follow symbolic links
    #[arg(short = 'L', long, global = true)]
    pub no_follow_symlinks: bool,

    /// Process the files of a directory before its subdirectories
    #[arg(short = 'b', long, global = true)]
    pub breadth_first: bool,

    /// Stop at the first error instead of carrying on with the next file
    #[arg(short = 'e', long, global = true)]
    pub fail_fast: bool,

    /// Do not print per-file error and skip messages
    #[arg(short = 'Q', long, global = true)]
    pub silent_failures: bool,

    /// Use write-ahead logging (SQLite only)
    #[arg(short = 'w', long, global = true)]
    pub use_wal: bool,

    /// Config file [default: ./config.toml if it exists]
    #[arg(short = 'c', long, value_name = "FILE", global = true)]
    pub config_file: Option<PathBuf>,

    /// More logging (-v info, -vv debug, -vvv trace)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    /// Only log errors
    #[arg(short, long, global = true)]
    pub quiet: bool,
}

#[derive(Args, Debug)]
pub struct HashArgs {
    /// Files or directories to hash [default: the current directory]
    pub paths: Vec<PathBuf>,

    /// Hash standard input; the first PATH, if given, is the name it is recorded under
    #[arg(short = 'n', long)]
    pub stdin: bool,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    /// Only verify recorded files at or below these paths [default: everything]
    pub paths: Vec<PathBuf>,

    /// Only report files that fail verification
    #[arg(short = 'M', long)]
    pub mismatches_only: bool,
}

#[derive(Args, Debug)]
pub struct CopyArgs {
    /// File or directory to copy
    pub source: PathBuf,

    /// Where to copy to
    pub destination: PathBuf,

    /// Record the source path instead of the destination path
    #[arg(short = 'S', long)]
    pub store_source_path: bool,

    /// Leave destination files alone if they already hold the same data
    #[arg(short = 'k', long)]
    pub skip_existing: bool,

    /// With --skip-existing, compare sizes only instead of hashing both files
    #[arg(short = 'H', long)]
    pub no_hash_existing: bool,

    /// Read every copy back from the disk and compare it before it replaces the destination
    #[arg(short = 'R', long)]
    pub read_back: bool,

    /// Do not wait for each copy to reach the disk (faster with many small files, unsafe if the machine crashes)
    #[arg(long)]
    pub no_sync: bool,
}

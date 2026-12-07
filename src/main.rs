use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use hasher::{Algorithm, Kind};

mod cli;
mod commands;
mod config;
mod db;
mod error;
mod pool;

use cli::{Cli, Command};
use commands::Tally;
use config::Settings;

/// Exit status when some files could not be processed or failed verification.
const EXIT_FAILURES: u8 = 1;
/// Exit status when the run could not be carried out at all.
const EXIT_FATAL: u8 = 2;

fn main() -> ExitCode {
    let cli = Cli::parse();
    setup_logging(cli.options.verbose, cli.options.quiet);
    let started = std::time::Instant::now();

    let result = run(cli);
    log::info!("finished in {:.2?}", started.elapsed());

    match result {
        Ok(tally) if tally.failed == 0 => ExitCode::SUCCESS,
        Ok(_) => ExitCode::from(EXIT_FAILURES),
        Err(e) => {
            if !e.0.is_empty() {
                log::error!("{}", e.0);
            }
            ExitCode::from(EXIT_FATAL)
        }
    }
}

fn run(cli: Cli) -> error::Result<Tally> {
    if let Command::Algorithms = cli.command {
        list_algorithms()?;
        return Ok(Tally::default());
    }
    let settings = Settings::load(&cli.options)?;
    match cli.command {
        Command::Hash(args) => commands::hash::run(args, &settings),
        Command::Verify(args) => commands::verify::run(args, &settings),
        Command::Copy(args) => commands::copy::run(args, &settings),
        Command::Algorithms => unreachable!("handled above"),
    }
}

fn list_algorithms() -> error::Result<()> {
    let mut out = std::io::stdout().lock();
    for algorithm in Algorithm::builtin() {
        let note = match algorithm.kind() {
            Kind::Xof => format!("  (default; any length as {}_<bits>)", algorithm.name()),
            _ => String::new(),
        };
        let written = writeln!(
            out,
            "{:<18} {:<9} {:>4} bits{note}",
            algorithm.name(),
            algorithm.kind().to_string(),
            algorithm.output_len() * 8
        );
        match written {
            // The reader went away (`| head`): stop without a fuss.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                return Err(error::Failure(String::new()))
            }
            other => other?,
        }
    }
    Ok(())
}

fn setup_logging(verbose: u8, quiet: bool) {
    let level = match (quiet, verbose) {
        (true, _) => log::LevelFilter::Error,
        (false, 0) => log::LevelFilter::Warn,
        (false, 1) => log::LevelFilter::Info,
        (false, 2) => log::LevelFilter::Debug,
        (false, _) => log::LevelFilter::Trace,
    };
    env_logger::Builder::new()
        .filter_level(level)
        .format(|buf, record| writeln!(buf, "[{}] {}", record.level(), record.args()))
        .init();
}

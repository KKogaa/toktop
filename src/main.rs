use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    let cli = toktop::cli::Cli::parse();
    match toktop::cli::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("toktop: {err:#}");
            ExitCode::FAILURE
        }
    }
}

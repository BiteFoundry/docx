#![forbid(unsafe_code)]

use std::process::ExitCode;

use bitefoundry_runtime::cli::{
    needs_multi_thread_runtime, run_with_adaptive_runtime, JsonErrorEnvelope,
};
use clap::Parser;
use docx_cli::cli::{self, Cli};

fn main() -> ExitCode {
    // Usage errors exit 1 like every other failure; help and version exit 0.
    let args = cli::startup_args(std::env::args_os());
    let multi_thread = needs_multi_thread_runtime(&args, &["--font-dir"], &["serve"]);
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return if err.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    let json = cli.wants_json();
    match run_with_adaptive_runtime(multi_thread, move || cli::run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if json {
                println!(
                    "{}",
                    JsonErrorEnvelope::from_anyhow("command_error", &err).to_json_string()
                );
            } else {
                eprintln!("error: {err:#}");
            }
            ExitCode::FAILURE
        }
    }
}

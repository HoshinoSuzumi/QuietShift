use std::io;
use std::process::ExitCode;

use qs_bridge::{CliAction, McpServer, parse_cli_args};

fn main() -> ExitCode {
    match parse_cli_args(std::env::args_os()) {
        Ok(CliAction::RunMcp) => {}
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::from(2);
        }
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut server = McpServer::new(qs_common::rpc);
    match server.run_stdio(stdin.lock(), stdout.lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("qs-bridge stdio error: {err}");
            ExitCode::FAILURE
        }
    }
}

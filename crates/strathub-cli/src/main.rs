use std::process::ExitCode;

fn format_version() -> String {
    let summary = strathub_engine::engine_summary();
    format!(
        "strathub {} ({}={}, {}={}, {}={}; venues: {})",
        strathub_core::VERSION,
        summary.core.name,
        summary.core.version,
        summary.feeds.name,
        summary.feeds.version,
        summary.engine.name,
        summary.engine.version,
        summary.venues.join(", "),
    )
}

fn format_help() -> String {
    let venues = strathub_feeds::SUPPORTED_VENUES.join(", ");
    format!(
        "StratHub {} CLI\n\
         \n\
         Usage:\n\
           strathub <command>\n\
         \n\
         Planned commands:\n\
           fetch      Download historical market snapshots and settlements\n\
           record     Record live public orderbook updates to disk\n\
           backtest   Run an event-driven backtest on recorded data\n\
           optimize   Run grid and walk-forward parameter optimization\n\
           serve      Start the headless strathub-engine HTTP/WS daemon\n\
         \n\
         Flags:\n\
           --help, help         Show this help message\n\
           --version, version   Show version and workspace info\n\
         \n\
         Supported venues: {venues}",
        strathub_core::VERSION,
    )
}

fn run_args(args: &[String]) -> Result<String, String> {
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") | Some("help") => Ok(format_help()),
        Some("--version") | Some("-V") | Some("version") => Ok(format_version()),
        Some(cmd) => Err(format!(
            "unknown command '{cmd}'. Run 'strathub --help' for usage."
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run_args(&args) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn version_command_outputs_workspace_info() {
        let out = run_args(&s(&["--version"])).expect("version should succeed");
        assert!(out.contains(strathub_core::VERSION));
        assert!(out.contains("strathub-core="));
        assert!(out.contains("strathub-feeds="));
        assert!(out.contains("strathub-engine="));
        assert!(out.contains("kalshi"));
        assert!(out.contains("polymarket"));
    }

    #[test]
    fn help_and_empty_args_show_usage() {
        let help = run_args(&s(&["--help"])).expect("help should succeed");
        let empty = run_args(&s(&[])).expect("empty args should succeed");
        assert_eq!(help, empty);
        assert!(help.contains("fetch"));
        assert!(help.contains("record"));
        assert!(help.contains("backtest"));
        assert!(help.contains("optimize"));
        assert!(help.contains("serve"));
    }

    #[test]
    fn unknown_command_returns_error() {
        let err = run_args(&s(&["bogus"])).expect_err("unknown command should fail");
        assert!(err.contains("bogus"));
        assert!(err.contains("--help"));
    }
}

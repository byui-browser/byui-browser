//! Command-line entry point for the `byui-browser-mcp` binary.
//!
//! Kept in the library so its log lines carry the `mcp` target that
//! `common::logging` knows about.

use std::io;
use std::process::ExitCode;
use std::time::Duration;

use browser::BrowserRuntime;
use webapis::ViewportSize;

use crate::{HeadlessBrowser, HeadlessOptions, McpServer};

/// Usage text printed for `--help`, above the shared logging options.
pub const USAGE: &str = "\
Usage: byui-browser-mcp [options]

Runs a Model Context Protocol server on standard input and output so AI
assistants can browse with the BYUI Browser engine. Logs go to standard error.

Options:
  --timeout <seconds>    Longest time a page load may take. Default: 30.
  --viewport <W>x<H>     Viewport size in CSS pixels. Default: 1280x800.
  --profile <directory>  Keep site storage (localStorage) in this directory
                         instead of in memory. Default: in memory.
  -h, --help             Show this help.";

/// Options parsed from the command line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// Settings for the headless browser.
    pub headless: HeadlessOptions,
    /// Directory for persistent storage, or `None` for in-memory storage.
    pub profile: Option<std::path::PathBuf>,
}

/// Parses the non-logging arguments. Returns a message for the user on
/// invalid input.
pub fn parse_options(arguments: &[String]) -> Result<Options, String> {
    let mut options = Options::default();
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_owned())),
            _ => (argument.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| arguments.next().cloned())
                .ok_or_else(|| format!("`{name}` needs a value"))
        };
        match name {
            "--timeout" => {
                let value = value()?;
                let seconds: f64 = value
                    .parse()
                    .ok()
                    .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
                    .ok_or_else(|| format!("invalid --timeout {value:?}: expected seconds > 0"))?;
                options.headless.load_timeout = Duration::from_secs_f64(seconds);
            }
            "--viewport" => {
                let value = value()?;
                options.headless.viewport = parse_viewport(&value)
                    .ok_or_else(|| format!("invalid --viewport {value:?}: expected WxH"))?;
            }
            "--profile" => options.profile = Some(value()?.into()),
            _ => return Err(format!("unrecognized argument `{argument}`")),
        }
    }
    Ok(options)
}

fn parse_viewport(value: &str) -> Option<ViewportSize> {
    let (width, height) = value.split_once(['x', 'X'])?;
    let width: u32 = width.trim().parse().ok().filter(|w| *w > 0)?;
    let height: u32 = height.trim().parse().ok().filter(|h| *h > 0)?;
    Some(ViewportSize { width, height })
}

/// Runs the server on standard input and output until input ends.
pub fn run() -> ExitCode {
    let command_line = common::logging::init_from_command_line();
    if command_line.help_requested {
        // Standard output carries the protocol, but --help is not an MCP
        // session, so print it there like other command-line programs.
        println!("{USAGE}\n\n{}", common::logging::USAGE);
        return ExitCode::SUCCESS;
    }
    let options = match parse_options(&command_line.remaining) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let runtime = match &options.profile {
        Some(directory) => match BrowserRuntime::open(directory) {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!(
                    "error: could not open profile {}: {error}",
                    directory.display()
                );
                return ExitCode::FAILURE;
            }
        },
        None => BrowserRuntime::in_memory(),
    };
    let browser = match HeadlessBrowser::with_runtime(runtime, options.headless) {
        Ok(browser) => browser,
        Err(error) => {
            eprintln!("error: could not start the page loader: {error}");
            return ExitCode::FAILURE;
        }
    };
    log::info!("byui-browser-mcp {} ready on stdio", crate::SERVER_VERSION);
    let stdin = io::stdin();
    match McpServer::new(browser).serve(stdin.lock(), io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("mcp transport failed: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(arguments: &[&str]) -> Vec<String> {
        arguments
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect()
    }

    #[test]
    fn parses_options() {
        let options = parse_options(&strings(&[
            "--timeout",
            "2.5",
            "--viewport=800x600",
            "--profile",
            "p",
        ]))
        .unwrap();
        assert_eq!(options.headless.load_timeout, Duration::from_millis(2500));
        assert_eq!(
            options.headless.viewport,
            ViewportSize {
                width: 800,
                height: 600
            }
        );
        assert_eq!(options.profile, Some("p".into()));
    }

    #[test]
    fn rejects_bad_options() {
        assert!(parse_options(&strings(&["--timeout", "0"])).is_err());
        assert!(parse_options(&strings(&["--viewport", "wide"])).is_err());
        assert!(parse_options(&strings(&["--timeout"])).is_err());
        assert!(parse_options(&strings(&["--bogus"])).is_err());
    }
}

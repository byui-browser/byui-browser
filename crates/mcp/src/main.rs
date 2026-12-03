//! `byui-browser-mcp`: a Model Context Protocol server on standard input and
//! output that lets AI assistants browse with the BYUI Browser engine.
//!
//! See [`mcp::cli::USAGE`] or run with `--help` for options.

#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    mcp::cli::run()
}

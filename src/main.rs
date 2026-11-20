//! imagine.exe: Grok Imagine images and video on a Grok subscription. The
//! commands, flags and output follow mage.exe; the sign-in, endpoints and
//! submission mechanics are translated from grokcli (MIT, © 2026 Fo Yu).

mod auth;
mod cli;
mod client;
mod config;
mod doctor;
mod errors;
mod fsutil;
mod ini;
mod media;
mod models;
mod output;
mod presets;
mod quota;
mod transport;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::run(&args) {
        Ok(code) => std::process::ExitCode::from(code as u8),
        Err(error) => {
            output::render_error(&error, cli::wants_json(&args));
            std::process::ExitCode::from(error.exit_code as u8)
        }
    }
}

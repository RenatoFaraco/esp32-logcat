//! The esp-logcat host tool.

use std::io::{self, Write};
use std::process::ExitCode;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use esp_logcat::filter::Filter;
use esp_logcat::render;
use esp_logcat::stream::{Stream, follow};
use logcat_serial::{Options, Stop, System, Transport, choose, list};

const FILTER_HELP: &str = "\
filters (like adb logcat; quote them in bash so * is not expanded):
  esp-logcat stream \"*:W\"                    warnings and errors only
  esp-logcat stream \"*:S\" \"PRESSURE:D\"       only PRESSURE, down to debug
  esp-logcat stream \"*:W\" \"HEARTBEAT:I\"      warnings and errors, plus the heartbeat
Without *:L every other tag stays visible (default *:V). Lines without a tag (ROM text,
invalid lines) always pass. Filtering only hides lines: gaps and the summary count all of them.
Keep \"LOGCAT:W\" when silencing everything: it shows the device's own loss reports.";

const USAGE: u8 = 2;
/// The shell's code for a program ended by Ctrl+C.
const INTERRUPTED: i32 = 130;

#[derive(Parser)]
#[command(
    name = "esp-logcat",
    version,
    about = "Logs of an ESP32 board, like adb logcat."
)]
#[command(arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List serial ports
    Ports,
    /// Stream live logs from the device
    #[command(after_help = FILTER_HELP)]
    Stream(StreamArgs),
}

#[derive(Args)]
struct StreamArgs {
    /// logcat-style filter: L is V D I W E, or S/N to silence (default *:V)
    #[arg(value_name = "TAG:L")]
    filters: Vec<String>,
    /// Serial port (default: the native USB port, if unique)
    #[arg(long)]
    port: Option<String>,
    /// Baud rate
    #[arg(long, default_value_t = 115_200, value_parser = clap::value_parser!(u32).range(1..))]
    baud: u32,
    /// Reset the device after opening
    #[arg(long)]
    reset: bool,
}

fn main() -> ExitCode {
    let done = match Cli::parse().command {
        Command::Ports => ports(),
        Command::Stream(args) => stream(args),
    };
    done.unwrap_or_else(|error| {
        complain(&format!(
            "esp-logcat: {}",
            render::escaped(&error.to_string())
        ));
        ExitCode::FAILURE
    })
}

fn ports() -> io::Result<ExitCode> {
    let ports = list()?;
    let mut text = String::new();
    if ports.is_empty() {
        text.push_str("no serial ports found\n");
    }
    for port in &ports {
        text += &format!("{}\n", render::port(port));
    }
    match io::stdout().lock().write_all(text.as_bytes()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(ExitCode::SUCCESS),
    }
}

fn stream(args: StreamArgs) -> io::Result<ExitCode> {
    let filter = match Filter::parse(&args.filters) {
        Ok(filter) => filter,
        Err(error) => usage_error(&render::escaped(&error.to_string())),
    };
    let port = match args.port.filter(|port| !port.is_empty()) {
        Some(port) => port,
        None => {
            let ports = list()?;
            let Some(port) = choose(&ports) else {
                complain("esp-logcat: cannot choose a port; use --port. Ports found:");
                for port in &ports {
                    complain(&format!("  {}", render::port(port)));
                }
                if ports.is_empty() {
                    complain("  none");
                }
                return Ok(ExitCode::from(USAGE));
            };
            port.device.clone()
        }
    };

    let stop = Stop::default();
    stop_on_ctrl_c(stop.clone())?;
    let options = Options {
        port,
        baud: args.baud,
        reset: args.reset,
    };
    let mut stream = Stream::new(filter, io::stdout().lock(), io::stderr());
    let transport = Transport::start(System, options, stop.clone())?;
    let result = follow(&transport, &mut stream, &stop);
    drop(transport); // the port is closed before the summary
    stream.summary();
    result.map(|()| ExitCode::SUCCESS)
}

fn stop_on_ctrl_c(stop: Stop) -> io::Result<()> {
    ctrlc::set_handler(move || {
        if stop.is_set() {
            // Again: the output is stuck (a paused terminal), and the first one cannot be seen.
            std::process::exit(INTERRUPTED);
        }
        stop.set();
    })
    .map_err(io::Error::other)
}

fn usage_error(message: &str) -> ! {
    let mut command = Cli::command();
    command.build();
    match command.find_subcommand_mut("stream") {
        Some(stream) => stream.error(ErrorKind::ValueValidation, message).exit(),
        None => command.error(ErrorKind::ValueValidation, message).exit(),
    }
}

/// Without a place for messages, there is nobody to tell.
fn complain(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

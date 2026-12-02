//! The esp-logcat host tool.

use std::io::{self, Write};
use std::process::ExitCode;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use esp_logcat::filter::Filter;
use esp_logcat::render;
use esp_logcat::stream::{Flow, Stream};
use logcat_serial::{Options, PortInfo, Stop, System, Transport, choose, list};

const FILTER_HELP: &str = "\
filters (like adb logcat; quote them in bash so * is not expanded):
  esp-logcat stream \"*:W\"                    warnings and errors only
  esp-logcat stream \"*:S\" \"PRESSURE:D\"       only PRESSURE, down to debug
  esp-logcat stream \"*:W\" \"HEARTBEAT:I\"      warnings and errors, plus the heartbeat
Without *:L every other tag stays visible (default *:V). Lines without a tag (ROM text,
invalid lines) always pass. Filtering only hides lines: gaps and the summary count all of them.
Keep \"LOGCAT:W\" when silencing everything: it shows the device's own loss reports.";

/// How often a stop is looked for while nothing arrives.
const TICK: Duration = Duration::from_millis(100);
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
        text += &format!("{}\n", describe(port));
    }
    match io::stdout().lock().write_all(text.as_bytes()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error),
        _ => Ok(ExitCode::SUCCESS),
    }
}

fn describe(port: &PortInfo) -> String {
    let usb = port
        .usb
        .map_or("-".to_owned(), |(vid, pid)| format!("{vid:04X}:{pid:04X}"));
    let serial = port
        .serial_number
        .as_ref()
        .map(|number| format!("SER={number}"));
    let kind = port
        .is_native()
        .then(|| "native USB-Serial-JTAG".to_owned());
    let fields = [
        Some(port.device.clone()),
        Some(usb),
        serial,
        kind,
        Some(port.description.clone()),
    ];
    let fields: Vec<String> = fields
        .into_iter()
        .flatten()
        .filter(|field| !field.is_empty())
        .collect();
    // The description comes from the USB device.
    render::escaped(&fields.join("  "))
}

fn stream(args: StreamArgs) -> io::Result<ExitCode> {
    let filter = match Filter::parse(&args.filters) {
        Ok(filter) => filter,
        Err(error) => usage_error(&error.to_string()),
    };
    let port = match args.port {
        Some(port) => port,
        None => {
            let ports = list()?;
            let Some(port) = choose(&ports) else {
                complain("esp-logcat: cannot choose a port; use --port. Ports found:");
                for port in &ports {
                    complain(&format!("  {}", describe(port)));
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

fn follow(
    transport: &Transport,
    stream: &mut Stream<impl Write, impl Write>,
    stop: &Stop,
) -> io::Result<()> {
    while !stop.is_set() {
        match transport.next(TICK) {
            Ok(None) => {}
            Ok(Some(event)) => {
                if stream.take(event)? == Flow::Closed {
                    break;
                }
            }
            // The reader only ends when stopped, or by a bug of its own.
            Err(_) if stop.is_set() => break,
            Err(_) => return Err(io::Error::other("the serial reader ended")),
        }
    }
    Ok(())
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

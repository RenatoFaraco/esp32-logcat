//! The esp-logcat host tool.

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anstream::AutoStream;
use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use esp_logcat::filter::Filter;
use esp_logcat::pipeline::{Pipeline, reason};
use esp_logcat::render::{self, Span, Styled};
use esp_logcat::source::read_file;
use esp_logcat::stream::{Stream, follow};
use esp_logcat::tui::worker::Source;
use logcat_serial::{Options, Stop, System, Transport, choose, list};
use logcat_wire::session::Timestamp;

/// The filter help, as a literal: `replay` puts its own text before it.
macro_rules! filter_help {
    () => {
        "\
filters (like adb logcat; quote them in bash so * is not expanded):
  esp-logcat stream \"*:W\"                    warnings and errors only
  esp-logcat stream \"*:S\" \"PRESSURE:D\"       only PRESSURE, down to debug
  esp-logcat stream \"*:W\" \"HEARTBEAT:I\"      warnings and errors, plus the heartbeat
Without *:L every other tag stays visible (default *:V). Lines without a tag (ROM text,
invalid lines) always pass. Filtering only hides lines: gaps and the summary count all of them.
Keep \"LOGCAT:W\" when silencing everything: it shows the device's own loss reports."
    };
}

const FILTER_HELP: &str = filter_help!();
const REPLAY_HELP: &str = concat!(
    "\
replay reads a saved log (from `esp-logcat stream > file`, `--save`, a dump, a capture) through
the same pipeline as stream: colors, filters, gap and restart notices, summary. Files saved by
Windows PowerShell 5.1 (UTF-16) are read too.

",
    filter_help!()
);
const TUI_HELP: &str = concat!(
    "\
keys: space pause/follow · f edit the filter (Enter applies, Esc cancels) · t PC time column ·
c clear · q or Ctrl+C quit. The summary is printed when the TUI closes.

",
    filter_help!()
);
const SAVE_HELP: &str = "Save the whole session (every line, unfiltered, with the PC time) to \
                         FILE; replay reads it back";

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
    /// Replay a saved log file with filters
    #[command(after_help = REPLAY_HELP)]
    Replay(ReplayArgs),
    /// Follow the device interactively (scroll, pause, live filter)
    #[command(after_help = TUI_HELP)]
    Tui(TuiArgs),
}

#[derive(Args)]
struct TuiArgs {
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
    /// Show a saved log instead of the device
    #[arg(long, value_name = "FILE")]
    replay: Option<PathBuf>,
    /// With --replay: hand-edited files
    #[arg(long)]
    lenient: bool,
    #[arg(long, value_name = "FILE", help = SAVE_HELP)]
    save: Option<PathBuf>,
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
    /// Add the PC time to each line
    #[arg(long)]
    time: bool,
    #[arg(long, value_name = "FILE", help = SAVE_HELP)]
    save: Option<PathBuf>,
}

#[derive(Args)]
struct ReplayArgs {
    /// Log file to replay ("-" reads stdin)
    file: PathBuf,
    /// logcat-style filter: L is V D I W E, or S/N to silence (default *:V)
    #[arg(value_name = "TAG:L")]
    filters: Vec<String>,
    /// Accept "TAG:" without the space of an empty message, and a last line without its newline
    /// (hand-edited files)
    #[arg(long)]
    lenient: bool,
    /// Show the PC time saved with each line
    #[arg(long)]
    time: bool,
    #[arg(long, value_name = "FILE", help = SAVE_HELP)]
    save: Option<PathBuf>,
}

fn main() -> ExitCode {
    let done = match Cli::parse().command {
        Command::Ports => ports(),
        Command::Stream(args) => stream(args),
        Command::Replay(args) => replay(args),
        Command::Tui(args) => tui(args),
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
    const NAME: &str = "stream";
    let filter = parse_filter(NAME, &args.filters);
    let Some(port) = chosen_port(args.port)? else {
        return Ok(ExitCode::from(USAGE));
    };
    let mut pipeline = Pipeline::live(Some(now));
    if let Some(save) = open_save(NAME, args.save.as_deref(), None) {
        pipeline.record(Box::new(save), now);
    }

    let stop = Stop::default();
    stop_on_ctrl_c(stop.clone())?;
    let options = Options {
        port,
        baud: args.baud,
        reset: args.reset,
    };
    let mut stream = terminal(pipeline, filter).show_time(args.time);
    stream.begin();
    let transport = Transport::start(System, options, stop.clone())?;
    let result = follow(&transport, &mut stream, &stop);
    drop(transport); // the port is closed before the summary
    stream.summary();
    result.map(|()| ExitCode::SUCCESS)
}

fn tui(args: TuiArgs) -> io::Result<ExitCode> {
    const NAME: &str = "tui";
    let filter = parse_filter(NAME, &args.filters);
    let stop = Stop::default();
    let (label, pipeline, source) = if let Some(file) = &args.replay {
        if file.as_os_str() == "-" {
            // The TUI reads the keyboard from the console: a piped log would compete with it.
            usage_error(NAME, "tui cannot replay stdin; use: esp-logcat replay -");
        }
        let input = open_input(NAME, file);
        if !input.metadata().is_ok_and(|metadata| metadata.is_file()) {
            // A pipe or a device could block a read forever, and leaving waits for the reader.
            let shown = render::escaped(&file.display().to_string());
            usage_error(
                NAME,
                &format!("{shown} is not a regular file; use: esp-logcat replay {shown}"),
            );
        }
        need_terminal(NAME);
        let mut pipeline = Pipeline::file(args.lenient);
        if let Some(save) = open_save(NAME, args.save.as_deref(), Some(file)) {
            pipeline.record(Box::new(save), now);
        }
        let name = file.display().to_string();
        let source = Source::File {
            input: Box::new(input),
            name: name.clone(),
        };
        (format!("replay {name}"), pipeline, source)
    } else {
        need_terminal(NAME);
        let Some(port) = chosen_port(args.port)? else {
            return Ok(ExitCode::from(USAGE));
        };
        let mut pipeline = Pipeline::live(Some(now));
        if let Some(save) = open_save(NAME, args.save.as_deref(), None) {
            pipeline.record(Box::new(save), now);
        }
        let options = Options {
            port: port.clone(),
            baud: args.baud,
            reset: args.reset,
        };
        let transport = Transport::start(System, options, stop.clone())?;
        (port, pipeline, Source::Port(transport))
    };
    let ended = esp_logcat::tui::run(label, filter, pipeline, source, stop)?;
    let summary = Styled(vec![Span {
        style: render::SUMMARY_STYLE,
        text: ended.summary,
    }]);
    let _ = writeln!(AutoStream::auto(io::stderr()), "{}", summary.ansi());
    // A read error must not look like a whole replay.
    Ok(if ended.failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// The TUI draws on a terminal: into a pipe or a file it would write escape codes, and a half
/// set-up terminal could stay in raw mode.
fn need_terminal(command: &str) {
    if !io::stdout().is_terminal() {
        usage_error(
            command,
            "the output is not a terminal; for a pipe or a file use: esp-logcat stream \
             (or replay)",
        );
    }
}

/// The `--port`, or the only native USB port. `None`: none could be chosen, and it was said.
fn chosen_port(port: Option<String>) -> io::Result<Option<String>> {
    if let Some(port) = port.filter(|port| !port.is_empty()) {
        return Ok(Some(port));
    }
    let ports = list()?;
    let Some(port) = choose(&ports) else {
        complain("esp-logcat: cannot choose a port; use --port. Ports found:");
        for port in &ports {
            complain(&format!("  {}", render::port(port)));
        }
        if ports.is_empty() {
            complain("  none");
        }
        return Ok(None);
    };
    Ok(Some(port.device.clone()))
}

fn replay(args: ReplayArgs) -> io::Result<ExitCode> {
    const NAME: &str = "replay";
    let shown = args.file.display().to_string();
    if file_after_filters(&args) {
        usage_error(
            NAME,
            &format!(
                "{shown} looks like a filter: the file comes first \
                 (esp-logcat replay FILE [TAG:L ...])"
            ),
        );
    }
    let filter = parse_filter(NAME, &args.filters);
    let stdin = args.file.as_os_str() == "-";
    let (mut input, name): (Box<dyn Read>, String) = if stdin {
        (Box::new(io::stdin().lock()), "stdin".to_owned())
    } else {
        (Box::new(open_input(NAME, &args.file)), shown)
    };
    let source = if stdin {
        None
    } else {
        Some(args.file.as_path())
    };
    let mut pipeline = Pipeline::file(args.lenient);
    if let Some(save) = open_save(NAME, args.save.as_deref(), source) {
        pipeline.record(Box::new(save), now);
    }

    let stop = Stop::default();
    stop_on_ctrl_c(stop.clone())?;
    let mut stream = terminal(pipeline, filter).show_time(args.time);
    stream.begin();
    let mut text = format!("replaying {name}");
    if stdin && io::stdin().is_terminal() {
        text += " from the terminal (end with Ctrl+Z, Enter; or pipe a file in)";
    }
    let failed = read_file(&mut input, &name, text, &stop, |step| {
        stream.apply(|pipeline| step.apply(pipeline))
    })?;
    stream.summary();
    // A read error must not look like a whole replay.
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Colors where the output is a terminal that shows them, and `NO_COLOR` is not set.
fn terminal(
    pipeline: Pipeline,
    filter: Filter,
) -> Stream<AutoStream<io::StdoutLock<'static>>, AutoStream<io::Stderr>> {
    let out = AutoStream::auto(io::stdout().lock());
    let err = AutoStream::auto(io::stderr());
    Stream::with(pipeline, filter, out, err).colored(true)
}

/// The PC's local time, to the millisecond.
fn now() -> Timestamp {
    let now = jiff::Zoned::now().datetime();
    let time = || {
        Timestamp::new(
            (
                u16::try_from(now.year()).ok()?,
                u8::try_from(now.month()).ok()?,
                u8::try_from(now.day()).ok()?,
            ),
            (
                u8::try_from(now.hour()).ok()?,
                u8::try_from(now.minute()).ok()?,
                u8::try_from(now.second()).ok()?,
            ),
            u16::try_from(now.millisecond()).ok()?,
        )
    };
    time().unwrap_or(Timestamp::MIN)
}

fn parse_filter(command: &str, specs: &[String]) -> Filter {
    match Filter::parse(specs) {
        Ok(filter) => filter,
        Err(error) => usage_error(command, &render::escaped(&error.to_string())),
    }
}

fn is_filter(text: &str) -> bool {
    Filter::parse(&[text.to_owned()]).is_ok()
}

/// `replay "*:W" session.log`: the "file" is a filter, and a filter is an existing file.
fn file_after_filters(args: &ReplayArgs) -> bool {
    !args.file.exists()
        && args.file.to_str().is_some_and(is_filter)
        && args.filters.iter().any(|spec| Path::new(spec).is_file())
}

fn open_input(command: &str, path: &Path) -> File {
    let shown = path.display().to_string();
    // Windows says "access denied" for a directory.
    let opened = if path.is_dir() {
        Err("is a directory".to_owned())
    } else {
        File::open(path).map_err(|error| reason(&error))
    };
    opened.unwrap_or_else(|why| {
        let mut message = format!("cannot read {shown}: {why}");
        if shown.contains(':') && !path.exists() && is_filter(&shown) {
            message += " (the file comes first: esp-logcat replay FILE [TAG:L ...])";
        }
        usage_error(command, &render::escaped(&message))
    })
}

/// The `--save` file, created (or emptied) before anything is read.
fn open_save(command: &str, save: Option<&Path>, source: Option<&Path>) -> Option<File> {
    let save = save?;
    let shown = save.display().to_string();
    if source.is_some_and(|source| same_file(save, source)) {
        usage_error(
            command,
            &render::escaped(&format!("--save {shown} is the file being replayed")),
        );
    }
    match File::create(save) {
        Ok(file) => Some(file),
        Err(error) => usage_error(
            command,
            &render::escaped(&format!("cannot write {shown}: {}", reason(&error))),
        ),
    }
}

/// The same file, by its identity on the disk: a hard link or another spelling of the path too.
fn same_file(first: &Path, second: &Path) -> bool {
    same_file::is_same_file(first, second).unwrap_or(false)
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

fn usage_error(command: &str, message: &str) -> ! {
    let mut cli = Cli::command();
    cli.build();
    match cli.find_subcommand_mut(command) {
        Some(sub) => sub.error(ErrorKind::ValueValidation, message).exit(),
        None => cli.error(ErrorKind::ValueValidation, message).exit(),
    }
}

/// Without a place for messages, there is nobody to tell.
fn complain(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

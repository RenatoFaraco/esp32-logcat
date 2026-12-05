//! The esp-logcat host tool.

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use anstream::AutoStream;
use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use esp_logcat::console::{self, COMMANDS, Exchange};
use esp_logcat::dump::{self, Saved};
use esp_logcat::filter::Filter;
use esp_logcat::pipeline::{Pipeline, reason};
use esp_logcat::render::{self, Span, Styled};
use esp_logcat::shell::{self, Interrupt, Printer, SharedPrinter, Shell};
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
const SHELL_HELP: &str = concat!(
    "\
one command, then exit (0 when it worked, 1 otherwise):
  esp-logcat shell info
  esp-logcat shell log level APP D
  esp-logcat shell stats --json
interactive (log lines show between the replies, filtered like stream):
  esp-logcat shell
  esp-logcat shell \"*:W\"
from a pipe, one command per line:
  \"info`nstats\" | esp-logcat shell          (PowerShell)
The shell adds the request id. Type help at the prompt for the list of commands.

",
    filter_help!()
);
const DUMP_HELP: &str =
    "dump asks the device for its flash log (`log dump`, one block per file) and saves each file
whose CRC matches, as the device has it, into a new directory: nothing is written over. A file
that did not arrive whole is reported and left out (exit code 1). Read the files with:
  esp-logcat replay DIR/log_000.txt";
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
    /// Send console commands to the device
    #[command(after_help = SHELL_HELP)]
    Shell(ShellArgs),
    /// Save the log files of the device's flash, checked by their CRC
    #[command(after_help = DUMP_HELP)]
    Dump(DumpArgs),
}

#[derive(Args)]
struct DumpArgs {
    /// Serial port (default: the native USB port, if unique)
    #[arg(long)]
    port: Option<String>,
    /// Baud rate
    #[arg(long, default_value_t = 115_200, value_parser = clap::value_parser!(u32).range(1..))]
    baud: u32,
    /// A new directory for the files (default: dump-YYYYMMDD-HHMMSS)
    #[arg(long, value_name = "DIR")]
    out: Option<PathBuf>,
}

#[derive(Args)]
struct ShellArgs {
    /// A device command (info, stats, log ..., reboot, crash ...) to run once, or filters for the
    /// log lines of the interactive shell
    #[arg(value_name = "COMMAND | TAG:L")]
    words: Vec<String>,
    /// Serial port (default: the native USB port, if unique)
    #[arg(long)]
    port: Option<String>,
    /// Baud rate
    #[arg(long, default_value_t = 115_200, value_parser = clap::value_parser!(u32).range(1..))]
    baud: u32,
    /// One command: print the reply as JSON
    #[arg(long)]
    json: bool,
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
        Command::Shell(args) => shell(args),
        Command::Dump(args) => dump_files(args),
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

fn shell(args: ShellArgs) -> io::Result<ExitCode> {
    const NAME: &str = "shell";
    const COMMAND_WORDS: &str = "a device command starts with one of: info stats log reboot crash";
    if args.words == ["help"] {
        println!("{}", shell::HELP);
        return Ok(ExitCode::SUCCESS);
    }
    let one_command = shell::is_command(&args.words);
    let mut filter = Filter::default();
    if !one_command {
        if args.json {
            usage_error(
                NAME,
                "--json goes with one command: esp-logcat shell stats --json",
            );
        }
        // A filter here always has its level: a mistyped command ("infoo") must not open the
        // prompt as if it were a tag filter.
        if let Some(stray) = args.words.iter().find(|word| !word.contains(':')) {
            let stray = render::escaped(stray);
            let message = if COMMANDS.contains(&stray.as_str()) {
                format!(
                    "the command comes first ({stray} ...); filters are only for the interactive \
                     shell"
                )
            } else {
                format!("unknown command: {stray} ({COMMAND_WORDS}; a filter is TAG:L)")
            };
            usage_error(NAME, &message);
        }
        filter = match Filter::parse(&args.words) {
            Ok(filter) => filter,
            Err(error) => {
                let message = format!("{error} ({COMMAND_WORDS})");
                usage_error(NAME, &render::escaped(&message))
            }
        };
    }
    let Some(port) = chosen_port(args.port)? else {
        return Ok(ExitCode::from(USAGE));
    };
    let interactive = !one_command && io::stdin().is_terminal() && io::stdout().is_terminal();

    let interrupt = Arc::new(Interrupt::default());
    {
        let interrupt = Arc::clone(&interrupt);
        ctrlc::set_handler(move || {
            // Waiting for a reply, it abandons the request; at the prompt, the prompt has it.
            if !interrupt.hit() && !interactive {
                std::process::exit(INTERRUPTED);
            }
        })
        .map_err(io::Error::other)?;
    }
    let mut editor = None;
    let mut printing = None;
    let printer: SharedPrinter = if interactive {
        let mut prompt = rustyline::DefaultEditor::new().map_err(io::Error::other)?;
        let colors = colors_on_stdout();
        let printer = prompt.create_external_printer().map_err(io::Error::other)?;
        let (printer, thread) = PromptPrinter::start(printer, colors)?;
        editor = Some(prompt);
        printing = Some(thread);
        Arc::new(Mutex::new(printer))
    } else {
        Arc::new(Mutex::new(TerminalPrinter::new()))
    };

    let stop = Stop::default();
    let options = Options {
        port,
        baud: args.baud,
        reset: false,
    };
    let transport = Transport::start(System, options, stop.clone())?;
    let logs = (!one_command).then(|| Arc::clone(&printer));
    let shell = Shell::start(transport, stop, Exchange::default(), filter, logs)?;
    let code = if one_command {
        shell::run_one(&shell, &args.words, args.json, &printer, &interrupt)
    } else if let Some(editor) = &mut editor {
        Ok(shell::run_prompt(&shell, editor, &printer, &interrupt).map_err(io::Error::other)?)
    } else {
        shell::run_lines(&shell, io::stdin().lock(), &printer, &interrupt)
    };
    let Ok(code) = code else {
        // Interrupted: the shell's code for a program ended by Ctrl+C.
        return Ok(ExitCode::from(u8::try_from(INTERRUPTED).unwrap_or(1)));
    };
    if !one_command {
        // Closed first: the reader has stopped, so the summary counts everything shown.
        let summary = Styled(vec![Span {
            style: render::SUMMARY_STYLE,
            text: shell.close(),
        }]);
        printer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .err(&summary);
    }
    // The reader has stopped: this was the last owner of the printer. Its queue goes out.
    drop(printer);
    if let Some(printing) = printing {
        let _ = printing.join();
    }
    Ok(ExitCode::from(code))
}

fn dump_files(args: DumpArgs) -> io::Result<ExitCode> {
    const NAME: &str = "dump";
    let dir = args.out.unwrap_or_else(|| {
        let now = jiff::Zoned::now().datetime();
        let part = |value: i8| u8::try_from(value).unwrap_or_default();
        dump::default_dir(
            (
                u16::try_from(now.year()).unwrap_or_default(),
                part(now.month()),
                part(now.day()),
            ),
            (part(now.hour()), part(now.minute()), part(now.second())),
        )
    });
    let shown = render::escaped(&dir.display().to_string());
    if dir.exists() {
        usage_error(
            NAME,
            &format!("{shown} exists: a dump goes into a new directory"),
        );
    }
    let Some(port) = chosen_port(args.port)? else {
        return Ok(ExitCode::from(USAGE));
    };
    let interrupt = Arc::new(Interrupt::default());
    {
        let interrupt = Arc::clone(&interrupt);
        ctrlc::set_handler(move || {
            if !interrupt.hit() {
                std::process::exit(INTERRUPTED);
            }
        })
        .map_err(io::Error::other)?;
    }
    let mut printer = TerminalPrinter::new();
    let stop = Stop::default();
    let options = Options {
        port,
        baud: args.baud,
        reset: false,
    };
    let transport = Transport::start(System, options, stop.clone())?;
    let shell = Shell::start(
        transport,
        stop,
        Exchange::default(),
        Filter::default(),
        None,
    )?;
    if !shell.wait_connected(shell::CONNECT_TIMEOUT) {
        complain(&format!(
            "esp-logcat: {}",
            render::escaped(&shell.not_open())
        ));
        return Ok(ExitCode::FAILURE);
    }
    // Cut by Ctrl+C, the blocks that arrived whole are still saved.
    let (reply, interrupted) = match shell.request("log dump", &interrupt) {
        Ok(reply) => (reply, false),
        Err(shell::Interrupted { reply }) => (*reply, true),
    };
    drop(shell); // the port is closed before the disk is written
    let dim = |text: String| {
        Styled(vec![Span {
            style: render::SUMMARY_STYLE,
            text,
        }])
    };
    let (saved, written) = match dump::save(&reply, &dir) {
        Ok(saved) => (saved, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let mut complete = written.is_none() && reply.ok();
    let (mut files, mut bytes) = (0, 0);
    for entry in &saved {
        match entry {
            Saved::Written(path, size) => {
                files += 1;
                bytes += size;
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                printer.out(&dim(format!("{name}: {size} bytes, CRC ok")));
            }
            Saved::Skipped(name, why) => {
                complete = false;
                printer.err(&console_error(&format!("{name}: not saved, {why}")));
            }
        }
    }
    if let Some(error) = written {
        let text = format!("cannot write into {shown}: {}", reason(&error));
        printer.err(&console_error(&text));
    }
    // The device's own error, or why there was no reply: as the shell says it.
    for line in console::printed(&reply).err {
        printer.err(&line);
    }
    let summary = if files == 0 {
        "nothing saved".to_owned()
    } else {
        format!("{files} files, {bytes} bytes in {shown}")
    };
    printer.out(&dim(summary));
    if interrupted {
        return Ok(ExitCode::from(u8::try_from(INTERRUPTED).unwrap_or(1)));
    }
    Ok(if complete {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// An error line, as the shell prints them.
fn console_error(text: &str) -> Styled {
    let mut line = Styled::default();
    let style = anstyle::Style::new()
        .fg_color(Some(anstyle::Color::Ansi(anstyle::AnsiColor::Red)))
        .effects(anstyle::Effects::BOLD);
    line.device(text, style);
    line
}

/// Whether stdout shows colors (a terminal, and `NO_COLOR` is not set). On Windows this also
/// turns on the escape codes of the console.
fn colors_on_stdout() -> bool {
    AutoStream::choice(&io::stdout()) != anstream::ColorChoice::Never
        && AutoStream::auto(io::stdout()).current_choice() != anstream::ColorChoice::Never
}

/// Prints to stdout and stderr, with colors where they show.
struct TerminalPrinter {
    out: AutoStream<io::Stdout>,
    err: AutoStream<io::Stderr>,
}

impl TerminalPrinter {
    fn new() -> Self {
        Self {
            out: AutoStream::auto(io::stdout()),
            err: AutoStream::auto(io::stderr()),
        }
    }
}

impl Printer for TerminalPrinter {
    fn out(&mut self, line: &Styled) {
        // A closed stdout (`| head`) is not a reason to stop talking to the device.
        let _ = writeln!(self.out, "{}", line.ansi());
        let _ = self.out.flush();
    }

    fn err(&mut self, line: &Styled) {
        let _ = writeln!(self.err, "{}", line.ansi());
        let _ = self.err.flush();
    }
}

/// Prints above the line being typed at the prompt. rustyline's printer may wait until the
/// prompt takes the line, so a thread of its own calls it: whoever prints only queues, and
/// never waits for the terminal while it holds the shell's printer.
struct PromptPrinter {
    lines: mpsc::Sender<String>,
    colors: bool,
}

impl PromptPrinter {
    /// The printer, and its thread: it ends when the printer is dropped, after the last line.
    fn start(
        mut printer: impl rustyline::ExternalPrinter + Send + 'static,
        colors: bool,
    ) -> io::Result<(Self, thread::JoinHandle<()>)> {
        let (lines, queue) = mpsc::channel::<String>();
        let thread = thread::Builder::new()
            .name("prompt printer".to_owned())
            .spawn(move || {
                for line in queue {
                    let _ = printer.print(line);
                }
            })?;
        Ok((Self { lines, colors }, thread))
    }

    fn print(&self, line: &Styled) {
        let text = if self.colors {
            line.ansi()
        } else {
            line.plain()
        };
        let _ = self.lines.send(format!("{text}\n"));
    }
}

impl Printer for PromptPrinter {
    fn out(&mut self, line: &Styled) {
        self.print(line);
    }

    fn err(&mut self, line: &Styled) {
        self.print(line);
    }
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

//! Development CLI for skydive sessions.
//!
//! The default is completely offline: a mock provider and an in-memory computer. Real OS input
//! requires two explicit flags, and audio/screen adapters are never started implicitly.

use std::env;
use std::fmt;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use cu_core::{Action, Backend, CaptureOptions, Point};
use cu_skydive::frames::FrameEncoder;
use cu_skydive::microphone::{SystemMicrophone, SystemPlayback};
use cu_skydive::openai::OpenAiProvider;
use cu_skydive::{
    GuardedSystem, MockProvider, NativeOverlay, NativeOverlayHandle, OverlayCommand, OverlayStyle,
    ProposedAction, ProviderEvent, RealtimeConfig, Session, SessionEvent, SessionHandle, SessionState,
};
use serde::Deserialize;
use serde_json::{json, Value};

const HELP: &str = "\
skydive — realtime computer-use development CLI

USAGE:
    skydive [OPTIONS]

OPTIONS:
    --provider <mock|openai>  Model provider (default: mock)
    --backend <mock|system>   Computer backend (default: mock)
    --allow-real-input        Consent to real OS input; requires --backend system
    --read-only               Allow system capture but policy-deny all OS input
    --jsonl                   Read JSON commands and write JSON events, one per line
    --microphone              Explicitly start microphone input (OpenAI only)
    --playback                Explicitly start spoken-audio output (OpenAI only)
    --frames                  Explicitly start screen-frame streaming (OpenAI only)
    --native-overlay          Show nonactivating native annotations and a Stop button
    --status                  Print the selected configuration without connecting
    -h, --help                Print this help without connecting

SAFETY:
    The default uses MockProvider + MockComputer and performs no network, capture,
    microphone, daemon, or real-input operations. --backend system requires either
    --read-only or --allow-real-input. The OpenAI API key is read only from OPENAI_API_KEY.
    Use headphones with --microphone --playback; echo cancellation is not provided.

TYPED COMMANDS:
    /text TEXT             Send a text turn (bare text does the same)
    /action click X Y      Emit a mock click action (mock provider only)
    /overlay TEXT          Emit a mock overlay action (mock provider only)
    /stop                  Interrupt the current turn
    /status                Show session state and safety configuration
    /quit                  Stop and exit

JSONL COMMANDS:
    {\"command\":\"text\",\"text\":\"hello\"}
    {\"command\":\"action\",\"action\":\"click\",\"x\":10,\"y\":20}
    {\"command\":\"overlay\",\"text\":\"hello\"}
    {\"command\":\"stop\"}  {\"command\":\"status\"}  {\"command\":\"quit\"}
";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ProviderKind {
    #[default]
    Mock,
    OpenAi,
}

impl ProviderKind {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "mock" => Ok(Self::Mock),
            "openai" => Ok(Self::OpenAi),
            _ => Err(format!("unknown provider {value:?}; expected mock or openai")),
        }
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Mock => "mock",
            Self::OpenAi => "openai",
        })
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum BackendKind {
    #[default]
    Mock,
    System,
}

impl BackendKind {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "mock" => Ok(Self::Mock),
            "system" => Ok(Self::System),
            _ => Err(format!("unknown backend {value:?}; expected mock or system")),
        }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Mock => "mock",
            Self::System => "system",
        })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    provider: ProviderKind,
    backend: BackendKind,
    allow_real_input: bool,
    read_only: bool,
    jsonl: bool,
    microphone: bool,
    playback: bool,
    frames: bool,
    native_overlay: bool,
    status: bool,
    help: bool,
}

impl Args {
    fn validate(&self) -> Result<(), String> {
        if self.help {
            return Ok(());
        }
        if self.allow_real_input && self.backend != BackendKind::System {
            return Err("--allow-real-input requires --backend system".into());
        }
        if self.read_only && self.backend != BackendKind::System {
            return Err("--read-only requires --backend system".into());
        }
        if self.read_only && self.allow_real_input {
            return Err("--read-only conflicts with --allow-real-input".into());
        }
        if self.backend == BackendKind::System && !self.allow_real_input && !self.read_only {
            return Err("--backend system requires --read-only or --allow-real-input".into());
        }
        if self.microphone && self.provider != ProviderKind::OpenAi {
            return Err("--microphone requires --provider openai".into());
        }
        if self.playback && self.provider != ProviderKind::OpenAi {
            return Err("--playback requires --provider openai".into());
        }
        if self.frames && self.provider != ProviderKind::OpenAi {
            return Err("--frames requires --provider openai".into());
        }
        Ok(())
    }
}

fn parse_args(arguments: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut args = Args::default();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--provider" => {
                let value = arguments.next().ok_or("--provider requires a value")?;
                args.provider = ProviderKind::parse(&value)?;
            }
            "--backend" => {
                let value = arguments.next().ok_or("--backend requires a value")?;
                args.backend = BackendKind::parse(&value)?;
            }
            "--allow-real-input" => args.allow_real_input = true,
            "--read-only" => args.read_only = true,
            "--jsonl" => args.jsonl = true,
            "--microphone" => args.microphone = true,
            "--playback" => args.playback = true,
            "--frames" => args.frames = true,
            "--native-overlay" => args.native_overlay = true,
            "--status" => args.status = true,
            "-h" | "--help" => args.help = true,
            _ => return Err(format!("unknown argument {argument:?}; use --help for usage")),
        }
    }
    args.validate()?;
    Ok(args)
}

fn main() -> ExitCode {
    let args = match parse_args(env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(2);
        }
    };
    if args.help {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    if args.status {
        return match write_startup_status(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn write_startup_status(args: &Args) -> io::Result<()> {
    let stdout = io::stdout();
    let mut output = stdout.lock();
    if args.jsonl {
        write_json(&mut output, &status_value(args, None, false))
    } else {
        writeln!(
            output,
            "not connected: provider={} backend={} real_input={} read_only={} microphone={} playback={} frames={} native_overlay={}",
            args.provider,
            args.backend,
            args.allow_real_input,
            args.read_only,
            args.microphone,
            args.playback,
            args.frames,
            args.native_overlay
        )
    }
}

fn run(args: Args) -> Result<(), String> {
    // This is the only path that can construct a backend or connect a provider. Help and status
    // return before reaching it, and argument validation has already enforced the consent pair.
    let openai_api_key = if args.provider == ProviderKind::OpenAi {
        Some(
            env::var("OPENAI_API_KEY")
                .ok()
                .filter(|key| !key.trim().is_empty())
                .ok_or("OPENAI_API_KEY is required for --provider openai")?,
        )
    } else {
        None
    };
    let (backend, system_guard) = match args.backend {
        BackendKind::Mock => (cu_core::mock::MockComputer::new().backend(), None),
        BackendKind::System => {
            let policy =
                if args.read_only { cu_safety::Policy::read_only() } else { cu_safety::Policy::default() };
            let guard = GuardedSystem::new(policy).map_err(|error| error.to_string())?;
            let backend = guard.backend();
            (backend, Some(guard))
        }
    };

    let capture_backend = backend.clone();
    let config = RealtimeConfig {
        model: match args.provider {
            ProviderKind::Mock => "mock",
            ProviderKind::OpenAi => "gpt-realtime-2.1",
        }
        .into(),
        voice: match args.provider {
            ProviderKind::Mock => "mock",
            ProviderKind::OpenAi => "marin",
        }
        .into(),
        instructions: "Use computer actions carefully and only for the user's explicit request.".into(),
    };

    let (session, mock_provider) = match args.provider {
        ProviderKind::Mock => {
            let provider = MockProvider::new();
            let session = Session::connect(Arc::new(provider.clone()), backend, config)
                .map_err(|error| error.to_string())?;
            (session, Some(provider))
        }
        ProviderKind::OpenAi => {
            let api_key = openai_api_key.expect("OpenAI key was checked before backend construction");
            let provider = Arc::new(OpenAiProvider::new(api_key));
            let session = Session::connect(provider, backend, config).map_err(|error| error.to_string())?;
            (session, None)
        }
    };

    // Construction of these adapters is inactive; only the explicit flags call their start
    // methods. No audio device or screen capture is touched on the default/mock path.
    let mut microphone = if args.microphone {
        let mut microphone = SystemMicrophone::new();
        let handle = session.handle();
        microphone
            .start(move |chunk| {
                let _ = handle.push_audio(chunk);
            })
            .map_err(|error| error.to_string())?;
        Some(microphone)
    } else {
        None
    };
    let mut playback = if args.playback {
        let mut playback = SystemPlayback::new();
        playback.start().map_err(|error| error.to_string())?;
        Some(playback)
    } else {
        None
    };
    let frames =
        if args.frames { Some(FrameCapture::start(capture_backend, session.handle())?) } else { None };

    let result = run_ui(session, mock_provider, &args, playback.as_ref());
    if let Some(microphone) = &mut microphone {
        microphone.stop();
    }
    if let Some(playback) = &mut playback {
        playback.stop();
    }
    drop(frames);
    drop(system_guard);
    result
}

struct FrameCapture {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl FrameCapture {
    fn start(backend: Backend, handle: SessionHandle) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker = std::thread::Builder::new()
            .name("skydive-capture".into())
            .spawn(move || {
                let mut encoder = FrameEncoder::new();
                let options = CaptureOptions { max_dimension: Some(1_568), ..CaptureOptions::default() };
                while !worker_stop.load(Ordering::Acquire) {
                    let result =
                        backend.screen.capture(&options).map_err(|error| error.to_string()).and_then(
                            |frame| {
                                let packet = encoder.encode(&frame).map_err(|error| error.to_string())?;
                                handle
                                    .push_image_with_bounds(
                                        packet.jpeg_base64,
                                        packet.width,
                                        packet.height,
                                        packet.sequence,
                                        packet.bounds,
                                    )
                                    .map_err(|error| error.to_string())
                            },
                        );
                    if let Err(error) = result {
                        if !worker_stop.load(Ordering::Acquire) && handle.state() != SessionState::Stopped {
                            eprintln!("frame streaming stopped: {error}");
                        }
                        break;
                    }
                    for _ in 0..25 {
                        if worker_stop.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { stop, worker: Some(worker) })
    }
}

impl Drop for FrameCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Debug)]
enum Command {
    Text(String),
    Click { x: f64, y: f64 },
    Overlay(String),
    Stop,
    Status,
    Help,
    Quit,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum JsonCommand {
    Text { text: String },
    Action { action: String, x: f64, y: f64 },
    Overlay { text: String },
    Stop,
    Status,
    Quit,
}

impl TryFrom<JsonCommand> for Command {
    type Error = String;

    fn try_from(command: JsonCommand) -> Result<Self, Self::Error> {
        match command {
            JsonCommand::Text { text } => text_command(text),
            JsonCommand::Action { action, x, y } => {
                if action != "click" {
                    return Err(format!("unsupported mock action {action:?}; expected click"));
                }
                click_command(x, y)
            }
            JsonCommand::Overlay { text } => overlay_command(text),
            JsonCommand::Stop => Ok(Self::Stop),
            JsonCommand::Status => Ok(Self::Status),
            JsonCommand::Quit => Ok(Self::Quit),
        }
    }
}

fn text_command(text: String) -> Result<Command, String> {
    if text.trim().is_empty() {
        Err("text may not be empty".into())
    } else {
        Ok(Command::Text(text))
    }
}

fn overlay_command(text: String) -> Result<Command, String> {
    if text.trim().is_empty() {
        Err("overlay text may not be empty".into())
    } else {
        Ok(Command::Overlay(text))
    }
}

fn click_command(x: f64, y: f64) -> Result<Command, String> {
    if !x.is_finite() || !y.is_finite() {
        Err("click coordinates must be finite numbers".into())
    } else {
        Ok(Command::Click { x, y })
    }
}

fn parse_typed_command(line: &str) -> Result<Option<Command>, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    if !line.starts_with('/') {
        return text_command(line.to_owned()).map(Some);
    }
    let (name, rest) =
        line.split_once(char::is_whitespace).map_or((line, ""), |(name, rest)| (name, rest.trim()));
    let command = match name {
        "/text" => text_command(rest.to_owned())?,
        "/action" => {
            let fields = rest.split_whitespace().collect::<Vec<_>>();
            if fields.len() != 3 || fields[0] != "click" {
                return Err("usage: /action click X Y".into());
            }
            let x = fields[1].parse::<f64>().map_err(|_| "click X must be a number".to_owned())?;
            let y = fields[2].parse::<f64>().map_err(|_| "click Y must be a number".to_owned())?;
            click_command(x, y)?
        }
        "/overlay" => overlay_command(rest.to_owned())?,
        "/stop" if rest.is_empty() => Command::Stop,
        "/status" if rest.is_empty() => Command::Status,
        "/help" if rest.is_empty() => Command::Help,
        "/quit" if rest.is_empty() => Command::Quit,
        "/stop" | "/status" | "/help" | "/quit" => {
            return Err(format!("{name} does not take arguments"));
        }
        _ => return Err(format!("unknown command {name:?}; use /help for commands")),
    };
    Ok(Some(command))
}

fn run_ui(
    session: Session,
    mock_provider: Option<MockProvider>,
    args: &Args,
    playback: Option<&SystemPlayback>,
) -> Result<(), String> {
    let (input_tx, input_rx) = mpsc::channel();
    let (native_overlay, overlay_handle) = if args.native_overlay {
        let stop_tx = input_tx.clone();
        let (overlay, handle) = NativeOverlay::new(move || {
            let _ = stop_tx.send(Ok("/stop".into()));
        })
        .map_err(|error| error.to_string())?;
        handle.apply(OverlayCommand::Status { text: "Ready".into() });
        (Some(overlay), Some(handle))
    } else {
        (None, None)
    };
    std::thread::Builder::new()
        .name("skydive-stdin".into())
        .spawn(move || {
            let stdin = io::stdin();
            for line in stdin.lock().lines() {
                if input_tx.send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| error.to_string())?;

    let stdout = io::stdout();
    let mut output = stdout.lock();
    let mut next_call_id = 1_u64;
    let mut quitting = false;

    if !args.jsonl {
        writeln!(
            output,
            "skydive development UI (provider={} backend={}; type /help for commands)",
            args.provider, args.backend
        )
        .map_err(|error| error.to_string())?;
        write_prompt(&mut output).map_err(|error| error.to_string())?;
    }

    while !quitting {
        if let Some(overlay) = &native_overlay {
            overlay.pump(Duration::from_millis(2));
        }
        while let Some(event) = session.try_recv() {
            write_session_event(&mut output, event, args.jsonl, playback, overlay_handle.as_ref())
                .map_err(|error| error.to_string())?;
        }

        match input_rx.recv_timeout(Duration::from_millis(25)) {
            Ok(Ok(line)) => {
                let parsed = if args.jsonl {
                    serde_json::from_str::<JsonCommand>(&line)
                        .map_err(|error| format!("invalid JSON command: {error}"))
                        .and_then(Command::try_from)
                        .map(Some)
                } else {
                    parse_typed_command(&line)
                };
                let command = match parsed {
                    Ok(command) => command,
                    Err(error) => {
                        write_error(&mut output, &error, args.jsonl).map_err(|error| error.to_string())?;
                        if !args.jsonl {
                            write_prompt(&mut output).map_err(|error| error.to_string())?;
                        }
                        continue;
                    }
                };
                let Some(command) = command else {
                    if !args.jsonl {
                        write_prompt(&mut output).map_err(|error| error.to_string())?;
                    }
                    continue;
                };

                if matches!(command, Command::Help) {
                    write!(output, "{HELP}").map_err(|error| error.to_string())?;
                } else if matches!(command, Command::Status) {
                    write_runtime_status(&mut output, args, session.handle().state())
                        .map_err(|error| error.to_string())?;
                } else {
                    match execute_command(
                        command,
                        &session.handle(),
                        mock_provider.as_ref(),
                        &mut next_call_id,
                    ) {
                        Ok(quit) => quitting = quit,
                        Err(error) => {
                            write_error(&mut output, &error, args.jsonl).map_err(|error| error.to_string())?
                        }
                    }
                }
                if !args.jsonl && !quitting {
                    write_prompt(&mut output).map_err(|error| error.to_string())?;
                }
            }
            Ok(Err(error)) => {
                write_error(&mut output, &format!("stdin: {error}"), args.jsonl)
                    .map_err(|error| error.to_string())?;
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    session.stop().map_err(|error| error.to_string())?;
    while let Some(event) = session.recv() {
        write_session_event(&mut output, event, args.jsonl, playback, overlay_handle.as_ref())
            .map_err(|error| error.to_string())?;
    }
    output.flush().map_err(|error| error.to_string())
}

fn execute_command(
    command: Command,
    handle: &SessionHandle,
    mock_provider: Option<&MockProvider>,
    next_call_id: &mut u64,
) -> Result<bool, String> {
    match command {
        Command::Text(text) => {
            handle.send_text(text.clone()).map_err(|error| error.to_string())?;
            if let Some(provider) = mock_provider {
                provider
                    .emit(ProviderEvent::TextDelta(format!("mock echo: {text}")))
                    .map_err(|error| error.to_string())?;
                provider.emit(ProviderEvent::ResponseDone).map_err(|error| error.to_string())?;
            }
        }
        Command::Click { x, y } => {
            let provider = mock_provider.ok_or("/action requires --provider mock")?;
            handle.send_text(format!("mock click at {x}, {y}")).map_err(|error| error.to_string())?;
            let call_id = format!("mock-click-{}", *next_call_id);
            *next_call_id += 1;
            provider
                .emit(ProviderEvent::Action {
                    call_id,
                    action: ProposedAction::Computer { action: Action::click(Point::new(x, y)) },
                })
                .map_err(|error| error.to_string())?;
            provider.emit(ProviderEvent::ResponseDone).map_err(|error| error.to_string())?;
        }
        Command::Overlay(text) => {
            let provider = mock_provider.ok_or("/overlay requires --provider mock")?;
            handle.send_text("mock overlay").map_err(|error| error.to_string())?;
            let call_id = format!("mock-overlay-{}", *next_call_id);
            *next_call_id += 1;
            provider
                .emit(ProviderEvent::Action {
                    call_id,
                    action: ProposedAction::Overlay {
                        command: OverlayCommand::Text {
                            text,
                            at: None,
                            style: OverlayStyle::default(),
                            ttl_ms: 4_000,
                        },
                    },
                })
                .map_err(|error| error.to_string())?;
            provider.emit(ProviderEvent::ResponseDone).map_err(|error| error.to_string())?;
        }
        Command::Stop => {
            handle.interrupt();
        }
        Command::Quit => return Ok(true),
        Command::Status | Command::Help => unreachable!("handled by the UI loop"),
    }
    Ok(false)
}

fn write_prompt(output: &mut impl Write) -> io::Result<()> {
    write!(output, "> ")?;
    output.flush()
}

fn write_runtime_status(output: &mut impl Write, args: &Args, state: SessionState) -> io::Result<()> {
    if args.jsonl {
        write_json(output, &status_value(args, Some(state), true))
    } else {
        writeln!(
            output,
            "state={state:?} provider={} backend={} real_input={} read_only={} microphone={} playback={} frames={} native_overlay={}",
            args.provider,
            args.backend,
            args.allow_real_input,
            args.read_only,
            args.microphone,
            args.playback,
            args.frames,
            args.native_overlay
        )
    }
}

fn status_value(args: &Args, state: Option<SessionState>, connected: bool) -> Value {
    let state = state.map_or_else(
        || Value::String("not_started".into()),
        |state| serde_json::to_value(state).unwrap_or(Value::Null),
    );
    json!({
        "event": "status",
        "connected": connected,
        "state": state,
        "provider": args.provider.to_string(),
        "backend": args.backend.to_string(),
        "real_input": args.allow_real_input,
        "read_only": args.read_only,
        "microphone": args.microphone,
        "playback": args.playback,
        "frames": args.frames,
        "native_overlay": args.native_overlay,
    })
}

fn write_error(output: &mut impl Write, message: &str, jsonl: bool) -> io::Result<()> {
    if jsonl {
        write_json(output, &json!({ "event": "error", "message": message }))
    } else {
        writeln!(output, "error: {message}")
    }
}

fn write_session_event(
    output: &mut impl Write,
    event: SessionEvent,
    jsonl: bool,
    playback: Option<&SystemPlayback>,
    overlay: Option<&NativeOverlayHandle>,
) -> io::Result<()> {
    if let Some(overlay) = overlay {
        match &event {
            SessionEvent::Overlay { command } => overlay.apply(command.clone()),
            SessionEvent::State { state } => {
                overlay.apply(OverlayCommand::Status { text: format!("{state:?}") });
            }
            _ => {}
        }
    }
    if let Some(playback) = playback {
        match &event {
            SessionEvent::ResponseAudio { samples, .. } => {
                playback.play(samples).map_err(io::Error::other)?;
            }
            SessionEvent::PlaybackClear => playback.clear(),
            _ => {}
        }
    }
    if jsonl {
        let value = session_event_value(event)?;
        write_json(output, &value)
    } else {
        match event {
            SessionEvent::State { state } => writeln!(output, "state: {state:?}"),
            SessionEvent::Transcript { text, is_final } => {
                writeln!(output, "transcript{}: {text}", if is_final { "" } else { " (partial)" })
            }
            SessionEvent::ResponseText { delta } => writeln!(output, "assistant: {delta}"),
            SessionEvent::ResponseAudio { samples, sample_rate } => {
                if playback.is_some() {
                    Ok(())
                } else {
                    writeln!(
                        output,
                        "assistant audio: {} samples at {sample_rate} Hz (not played or logged)",
                        samples.len()
                    )
                }
            }
            SessionEvent::PlaybackClear => writeln!(output, "playback cleared"),
            SessionEvent::MicrophoneLevel { level } => writeln!(output, "microphone level: {level:.3}"),
            SessionEvent::ActionStarted { call_id, description } => {
                writeln!(output, "action {call_id} started: {description}")
            }
            SessionEvent::ActionFinished { call_id, ok, message } => {
                writeln!(output, "action {call_id} {}: {message}", if ok { "finished" } else { "failed" })
            }
            SessionEvent::Overlay { command } => writeln!(output, "overlay: {command:?}"),
            SessionEvent::Error { message } => writeln!(output, "error: {message}"),
            other => writeln!(output, "event: {other:?}"),
        }
    }
}

fn session_event_value(event: SessionEvent) -> io::Result<Value> {
    match event {
        SessionEvent::ResponseAudio { samples, sample_rate } => Ok(json!({
            "event": "response_audio",
            "sample_rate": sample_rate,
            "sample_count": samples.len(),
            "samples": "[redacted]",
        })),
        other => serde_json::to_value(other).map_err(io::Error::other),
    }
}

fn write_json(output: &mut impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, value).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Args, String> {
        parse_args(arguments.iter().map(|argument| (*argument).to_owned()))
    }

    #[test]
    fn defaults_are_offline_mocks() {
        let args = parse(&[]).unwrap();
        assert_eq!(args.provider, ProviderKind::Mock);
        assert_eq!(args.backend, BackendKind::Mock);
        assert!(!args.allow_real_input);
        assert!(!args.read_only);
        assert!(!args.microphone);
        assert!(!args.playback);
        assert!(!args.frames);
        assert!(!args.native_overlay);
        assert!(!args.jsonl);
    }

    #[test]
    fn real_input_requires_both_consent_flags() {
        assert!(parse(&["--backend", "system"]).unwrap_err().contains("--allow-real-input"));
        assert!(parse(&["--allow-real-input"]).unwrap_err().contains("--backend system"));
        let args = parse(&["--backend", "system", "--allow-real-input"]).unwrap();
        assert_eq!(args.backend, BackendKind::System);
        assert!(args.allow_real_input);
    }

    #[test]
    fn read_only_system_mode_is_explicit_and_excludes_input_consent() {
        let args = parse(&["--backend", "system", "--read-only"]).unwrap();
        assert!(args.read_only);
        assert!(!args.allow_real_input);
        assert!(parse(&["--read-only"]).unwrap_err().contains("--backend system"));
        assert!(parse(&["--backend", "system", "--read-only", "--allow-real-input"])
            .unwrap_err()
            .contains("conflicts"));
    }

    #[test]
    fn real_input_flag_is_rejected_for_mock_backend() {
        let error = parse(&["--backend", "mock", "--allow-real-input"]).unwrap_err();
        assert!(error.contains("requires --backend system"));
    }

    #[test]
    fn help_and_status_are_side_effect_free_startup_modes() {
        assert!(parse(&["--help", "--backend", "system"]).unwrap().help);
        assert!(parse(&["--status", "--provider", "openai"]).unwrap().status);
        assert!(parse(&["--status", "--allow-real-input"]).is_err());
    }

    #[test]
    fn api_keys_are_never_accepted_as_cli_arguments() {
        let error = parse(&["--api-key", "secret"]).unwrap_err();
        assert!(error.contains("unknown argument"));
    }

    #[test]
    fn capture_adapters_require_explicit_openai_mode() {
        assert!(parse(&["--microphone"]).is_err());
        assert!(parse(&["--playback"]).is_err());
        assert!(parse(&["--frames"]).is_err());
        let args = parse(&["--provider", "openai", "--microphone", "--playback", "--frames"]).unwrap();
        assert!(args.microphone && args.playback && args.frames);
    }

    #[test]
    fn typed_commands_cover_mock_development() {
        assert!(matches!(
            parse_typed_command("hello").unwrap(),
            Some(Command::Text(text)) if text == "hello"
        ));
        assert!(matches!(
            parse_typed_command("/action click 12.5 -4").unwrap(),
            Some(Command::Click { x, y }) if x == 12.5 && y == -4.0
        ));
        assert!(matches!(
            parse_typed_command("/overlay hello world").unwrap(),
            Some(Command::Overlay(text)) if text == "hello world"
        ));
        assert!(parse_typed_command("/action click nope 2").is_err());
        assert!(parse_typed_command("/stop now").is_err());
    }

    #[test]
    fn json_commands_are_typed() {
        let command: JsonCommand =
            serde_json::from_str(r#"{"command":"action","action":"click","x":1.5,"y":2.5}"#).unwrap();
        assert!(matches!(
            Command::try_from(command).unwrap(),
            Command::Click { x, y } if x == 1.5 && y == 2.5
        ));
        assert!(serde_json::from_str::<JsonCommand>(r#"{"command":"api_key","key":"x"}"#).is_err());
    }

    #[test]
    fn jsonl_redacts_raw_response_audio() {
        let value =
            session_event_value(SessionEvent::ResponseAudio { samples: vec![1, 2, 3], sample_rate: 24_000 })
                .unwrap();
        assert_eq!(value["event"], "response_audio");
        assert_eq!(value["sample_count"], 3);
        assert_eq!(value["samples"], "[redacted]");
        assert!(!value.to_string().contains("[1,2,3]"));
    }
}

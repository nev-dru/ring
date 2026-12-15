//! The `ring` command.
//!
//! `next`, `last` and `skip` only talk to herdr: they read the marks the daemon keeps on the
//! agents and act on them. `skip` leaves a token for the daemon to pick up, so the daemon stays
//! the only writer of the ledger. `install-hooks` and `remove-hooks` edit Claude's settings
//! only after showing the change and getting a yes.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use crate::daemon::{self, DaemonConfig, Exit};
use crate::engine::{Command, Target, TOKEN_MARK, TOKEN_PREV, TOKEN_SKIP, TOKEN_WAIT};
use crate::herdr::{Herdr, HerdrError};
use crate::hook::{self, HookEnv};
use crate::ledger::Ledger;
use crate::live;
use crate::model::{AgentObs, Observation};
use crate::paths::{paths, Paths};
use crate::picker::Popup;
use crate::popups;
use crate::reentry;
use crate::search::SearchEnv;
use crate::settings::{self, EditError, SaveError};
use crate::transcript::one_line;

pub const DEFAULT_SESSION: &str = "ring";

/// Exit status for a command `ring` does not know (BSD `EX_USAGE`). Not 2: Claude Code treats
/// exit 2 from a hook as "block the turn", so the `hook` commands and unknown commands never
/// exit 2. (`ring`, `ring stop` and `ring reset` pass ring-herdr's own exit status through.)
pub const EXIT_USAGE: i32 = 64;

const HELP: &str = "\
ring                start Ring, or reattach to it (conversations resume after a stop)
ring next           jump to the next session that needs you
ring last           jump back to the session you were in before
ring skip           pass over the next session until it changes, or until tomorrow
ring card           show the card for this session: what Claude says and what Ring saw
ring sweep          go through the conversations left untouched longest, five a day
ring search         search every Claude conversation; Enter jumps to it or resumes it
ring find           find among what is open in Ring; Enter jumps to it
ring status         show whether Ring is running and how many sessions are waiting
ring stats          report how many sessions you move and how long they wait, beside the baseline
ring stop           stop Ring, keeping spaces, tabs and groups
ring reset          stop Ring and wipe its saved layout and groups (asks first)
ring install-hooks  add Ring's two hooks to ~/.claude/settings.json (shows the change, asks first)
ring remove-hooks   take Ring's hooks out of it again (both take --settings <path>)
ring daemon         run the part that keeps the queue and groups (started for you by `ring`)
ring timing [word]  time what Search and Find ask herdr and Claude for, to see what is slow
ring help           show this text
(ring rows, ring preview, ring shift and ring open are used by the popups)
";

/// What the command needs to know about where it runs.
pub struct Env {
    pub session: String,
    /// Ring's build of herdr.
    pub ring_herdr: PathBuf,
    pub paths: Paths,
    /// Where hooks run, when a test supplies it. `None` reads the real process and runs `ps`.
    pub hook_env: Option<HookEnv>,
    /// The pane a key command was pressed in (`HERDR_ACTIVE_PANE_ID`).
    pub active_pane: Option<String>,
    /// The user's home folder: `install-hooks` edits `.claude/settings.json` in it.
    pub home: PathBuf,
    /// What search reaches outside the process, when a test supplies it. `None` uses the real
    /// transcripts and programs.
    pub search: Option<SearchEnv>,
}

impl Env {
    /// From `RING_SESSION` (default `ring`), `RING_HERDR` (default `~/.local/bin/ring-herdr`)
    /// and `HOME`.
    pub fn from_process() -> Self {
        let session = std::env::var("RING_SESSION")
            .ok()
            .filter(|session| !session.is_empty())
            .unwrap_or_else(|| DEFAULT_SESSION.to_string());
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let ring_herdr = std::env::var_os("RING_HERDR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/bin/ring-herdr"));
        Env {
            paths: paths(&session),
            session,
            ring_herdr,
            hook_env: None,
            active_pane: std::env::var("HERDR_ACTIVE_PANE_ID")
                .ok()
                .filter(|pane| !pane.is_empty()),
            home,
            search: None,
        }
    }
}

/// Run one command. `input` answers prompts; `out` receives everything printed; `err` receives
/// usage errors. Returns the exit status.
pub fn run(
    args: &[String],
    env: &Env,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let command = args.first().map_or("start", String::as_str);
    match command {
        "start" => start(env, input, out),
        "daemon" => run_daemon(env, out),
        "next" => jump(env, Goal::Next, out),
        "last" => jump(env, Goal::Previous, out),
        "skip" => skip(env, out),
        "card" => card(env, out),
        "search" => popups::popup(Popup::Search, env, input, out),
        "find" => popups::popup(Popup::Find, env, input, out),
        "rows" => popups::rows(args, env, out, err),
        "preview" => popups::preview(args, env, out),
        "shift" => popups::shift(args),
        "open" => popups::open(args, env, input, out, err),
        "status" => status(env, out),
        "stats" => stats(env, out),
        "timing" => popups::timing(args, env, out),
        "sweep" => crate::sweep::run(env, &mut reentry::read_key, input, out),
        "stop" => stop(env, out),
        "reset" => reset(env, input, out),
        "hook" => run_hook(args, env, input, out),
        "install-hooks" => edit_hooks(args, env, HookEdit::Install, input, out, err),
        "remove-hooks" => edit_hooks(args, env, HookEdit::Remove, input, out, err),
        "help" | "-h" | "--help" => {
            let _ = out.write_all(HELP.as_bytes());
            0
        }
        "--version" => {
            let _ = writeln!(out, "ring {}", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            let _ = err.write_all(HELP.as_bytes());
            EXIT_USAGE
        }
    }
}

/// `ring hook …`. Always 0 and silent unless a hook has JSON to say, so a hook can never hurt
/// a session.
fn run_hook(args: &[String], env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> i32 {
    let which = args.get(1).map(String::as_str);
    if !matches!(which, Some("start" | "stop")) {
        return 0;
    }
    let hook_env = env.hook_env.clone().unwrap_or_else(HookEnv::from_process);
    // Outside herdr, stop before reading stdin: a session outside Ring pays nothing, and a run
    // by hand at a terminal does not wait for the end of input.
    if hook_env.herdr_env.as_deref() != Some("1") {
        return 0;
    }
    let mut text = String::new();
    let _ = input.read_to_string(&mut text);
    let json = if which == Some("start") {
        hook::start(&text, &hook_env, &env.paths)
    } else {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        hook::stop(&text, &hook_env, &env.paths, now)
    };
    if let Some(json) = json {
        let _ = out.write_all(json.as_bytes());
    }
    0
}

/// Which way `install-hooks` or `remove-hooks` edits Claude's settings.
#[derive(Clone, Copy)]
enum HookEdit {
    Install,
    Remove,
}

/// `ring install-hooks|remove-hooks [--settings <path>]`. 0 when done, declined or already as
/// wanted; 1 when the file cannot be read, understood or written; 64 for unknown arguments.
fn edit_hooks(
    args: &[String],
    env: &Env,
    edit: HookEdit,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let path = match &args[1..] {
        [] if env.home.as_os_str().is_empty() => {
            let _ = writeln!(
                err,
                "ring: HOME is not set; name the file with --settings <path>"
            );
            return 1;
        }
        [] => env.home.join(".claude").join("settings.json"),
        [flag, path] if flag == "--settings" && !path.is_empty() => PathBuf::from(path),
        _ => {
            let _ = writeln!(err, "usage: ring {} [--settings <path>]", args[0]);
            return EXIT_USAGE;
        }
    };
    match edit_settings(&path, edit, input, out) {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(err, "ring: {message}");
            1
        }
    }
}

/// Show the change to the settings at `path`, ask, and make it on a yes. The error is the
/// message to print.
fn edit_settings(
    path: &Path,
    edit: HookEdit,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), String> {
    let shown = path.display();
    let original = std::fs::read(path).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => format!("{shown} does not exist; nothing changed"),
        _ => format!("cannot read {shown}: {error}"),
    })?;
    let text = std::str::from_utf8(&original)
        .map_err(|_| format!("cannot edit {shown}: it is not UTF-8 text"))?;
    let edited = match edit {
        HookEdit::Install => settings::install(text),
        HookEdit::Remove => settings::remove(text),
    }
    .map_err(|error| format!("cannot edit {shown}: {}", explain(&error)))?;
    if edited == text {
        let _ = writeln!(out, "nothing to change");
        return Ok(());
    }
    let (question, done) = match edit {
        HookEdit::Install => ("Add these two hooks to", "Added Ring's hooks to"),
        HookEdit::Remove => ("Remove Ring's hooks from", "Removed Ring's hooks from"),
    };
    let _ = out.write_all(settings::diff(text, &edited).as_bytes());
    let _ = write!(out, "{question} {shown}? [y/N] ");
    let _ = out.flush();
    let mut answer = String::new();
    let _ = input.read_line(&mut answer);
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        let _ = writeln!(out, "nothing changed");
        return Ok(());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let backup = settings::save(path, &original, &edited, now).map_err(|error| match error {
        SaveError::Changed => format!(
            "{shown} changed while the change was showing; nothing changed. Run the command again."
        ),
        SaveError::Backup(error) => {
            format!("cannot write a backup next to {shown}: {error}; nothing changed")
        }
        SaveError::Write(backup, error) => format!(
            "cannot write {shown}: {error}; it is unchanged, and a backup is at {}",
            backup.display()
        ),
    })?;
    let _ = writeln!(
        out,
        "{done} {shown}. The old file is at {}.",
        backup.display()
    );
    Ok(())
}

/// What is wrong with a settings file, for the person who owns it.
fn explain(error: &EditError) -> String {
    match error {
        EditError::NotAnObject => {
            "it is not a JSON object (comments and trailing commas are not JSON)".to_string()
        }
        EditError::HooksNotAnObject => "its \"hooks\" is not an object".to_string(),
        EditError::EventNotAnArray(event) => format!("its \"hooks.{event}\" is not an array"),
        EditError::WouldChangeMeaning => {
            "Ring could not change it without touching more than its own hooks \
             (is a key there twice?)"
                .to_string()
        }
    }
}

pub(crate) fn herdr(env: &Env) -> Herdr {
    Herdr::new(env.paths.socket.clone())
}

pub(crate) fn report(error: &HerdrError, out: &mut dyn Write) -> i32 {
    let _ = match error {
        HerdrError::NotRunning => writeln!(out, "ring is not running"),
        HerdrError::Protocol(message) => writeln!(out, "ring: herdr said: {message}"),
    };
    1
}

/// Which session a jump goes to.
#[derive(Clone, Copy)]
enum Goal {
    /// The one the queue marks as next.
    Next,
    /// The one the user was in before. It has its own token, because a row shows one mark and
    /// "next" wins over "previous" there.
    Previous,
}

/// The pane a jump should land on, if any.
fn goal_pane(env: &Env, goal: Goal) -> Result<Option<String>, HerdrError> {
    Ok(herdr(env)
        .observe()?
        .agents
        .into_iter()
        .find(|agent| match goal {
            Goal::Next => agent.tokens.get(TOKEN_MARK).map(String::as_str) == Some("next"),
            Goal::Previous => agent.tokens.contains_key(TOKEN_PREV),
        })
        .map(|agent| agent.pane_id))
}

fn jump(env: &Env, goal: Goal, out: &mut dyn Write) -> i32 {
    match goal_pane(env, goal) {
        Ok(Some(pane)) => herdr(env)
            .focus_pane(&pane)
            .map_or_else(|error| report(&error, out), |()| 0),
        // Nothing is waiting, or there is no previous session: not an error.
        Ok(None) => 0,
        Err(error) => report(&error, out),
    }
}

fn skip(env: &Env, out: &mut dyn Write) -> i32 {
    match goal_pane(env, Goal::Next) {
        Ok(Some(pane)) => herdr(env)
            .apply(&Command {
                target: Target::Pane(pane),
                tokens: BTreeMap::from([(TOKEN_SKIP.to_string(), Some("1".to_string()))]),
            })
            .map_or_else(|error| report(&error, out), |()| 0),
        Ok(None) => 0,
        Err(error) => report(&error, out),
    }
}

/// Whether a daemon holds this session's lock.
fn daemon_running(env: &Env) -> bool {
    match std::fs::File::open(&env.paths.lock) {
        Ok(lock) => lock.try_lock().is_err(),
        Err(_) => false,
    }
}

/// Whether the daemon that wrote `lock` when it began is older than the program at `program`:
/// Ring was installed again since, and the daemon still runs the build from before.
fn outdated(lock: &Path, program: &Path) -> bool {
    let changed = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    match (changed(lock), changed(program)) {
        (Some(began), Some(installed)) => began < installed,
        _ => false,
    }
}

/// End this session's daemon, if one is running, and wait for it to let go of the lock. The
/// daemon keeps the ledger in memory, so it has to be gone before the ledger is wiped, and a
/// stopped session should not leave one behind to race the next start.
fn stop_daemon(env: &Env) {
    if !daemon_running(env) {
        return;
    }
    let pid = std::fs::read_to_string(&env.paths.lock)
        .ok()
        .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
        .filter(|pid| *pid > 1);
    let Some(pid) = pid else {
        return;
    };
    // SAFETY: `kill` takes plain integers and has no memory-safety preconditions.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while daemon_running(env) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn status(env: &Env, out: &mut dyn Write) -> i32 {
    let daemon = if daemon_running(env) {
        "running"
    } else {
        "not running"
    };
    match herdr(env).observe() {
        Ok(seen) => {
            let waiting = seen
                .agents
                .iter()
                .filter(|agent| agent.tokens.contains_key(TOKEN_WAIT))
                .count();
            let _ = writeln!(
                out,
                "ring: session {} is running, {} agents, {waiting} waiting; daemon {daemon}",
                env.session,
                seen.agents.len()
            );
            0
        }
        Err(HerdrError::NotRunning) => {
            let _ = writeln!(
                out,
                "ring: session {} is not running; daemon {daemon}",
                env.session
            );
            0
        }
        Err(error) => report(&error, out),
    }
}

/// The card popup width, matching the key's popup (`width = 64`, less the border).
const CARD_WIDTH: usize = 60;

/// `ring card`: show the card of the session in the pane the key was pressed in, then wait for a
/// key. Only reads: the ledger belongs to the daemon.
fn card(env: &Env, out: &mut dyn Write) -> i32 {
    let text = match herdr(env).observe() {
        Ok(seen) => card_text(env, &seen),
        Err(HerdrError::NotRunning) => "ring is not running\n".to_string(),
        Err(HerdrError::Protocol(message)) => format!("ring: herdr said: {message}\n"),
    };
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
    reentry::wait_for_key();
    0
}

fn card_text(env: &Env, seen: &Observation) -> String {
    let wanted = env.active_pane.as_deref();
    let agent = seen
        .agents
        .iter()
        .find(|agent| {
            Some(agent.pane_id.as_str()) == wanted && agent.agent.as_deref() == Some("claude")
        })
        .or_else(|| {
            if wanted.is_some() {
                return None;
            }
            seen.agents
                .iter()
                .find(|agent| agent.focused && agent.agent.as_deref() == Some("claude"))
        });
    let Some(agent) = agent else {
        return "No Claude session in this tab.\n".to_string();
    };
    let saved = agent
        .conversation
        .as_deref()
        .and_then(|id| hook::load_card(&env.paths, id));
    let observed = saved
        .as_ref()
        .and_then(|saved| saved.transcript_path.as_deref())
        .and_then(|path| std::fs::File::open(path).ok())
        .map(|file| reentry::observe_reader(std::io::BufReader::new(file)))
        .unwrap_or_default();
    reentry::render(
        &card_title(agent, seen),
        waiting_secs(env, agent),
        saved.as_ref(),
        &observed,
        CARD_WIDTH,
    )
}

/// "<space label> › <tab>", or the pane id when herdr gave neither.
pub(crate) fn card_title(agent: &AgentObs, seen: &Observation) -> String {
    let space = seen
        .spaces
        .iter()
        .find(|space| space.workspace_id == agent.workspace_id)
        .map(|space| space.label.as_str())
        .filter(|label| !label.is_empty());
    let tab = agent
        .tab_id
        .rsplit(':')
        .next()
        .map(|tab| tab.trim_start_matches('t'))
        .filter(|tab| !tab.is_empty());
    match (space, tab) {
        (Some(space), Some(tab)) => format!("{space} › {tab}"),
        (Some(space), None) => space.to_string(),
        (None, Some(tab)) => format!("{} › {tab}", agent.pane_id),
        (None, None) => agent.pane_id.clone(),
    }
}

/// Seconds the conversation has waited, read from the ledger without touching it.
fn waiting_secs(env: &Env, agent: &AgentObs) -> Option<u64> {
    let text = std::fs::read_to_string(&env.paths.ledger).ok()?;
    let ledger: Ledger = serde_json::from_str(&text).ok()?;
    let since = ledger
        .conversations
        .get(agent.conversation.as_deref()?)?
        .waiting_since?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Some(now.saturating_sub(since))
}

fn run_daemon(env: &Env, out: &mut dyn Write) -> i32 {
    match daemon::run(&env.paths, DaemonConfig::default()) {
        Exit::AlreadyRunning => {
            let _ = writeln!(
                out,
                "ring: a daemon is already running for session {}",
                env.session
            );
            0
        }
        Exit::ServerGone => 0,
    }
}

/// Ring's herdr, with the environment of any surrounding herdr removed so Ring can be started
/// from inside a stock herdr pane.
fn ring_herdr(env: &Env) -> Process {
    let mut process = Process::new(&env.ring_herdr);
    for name in [
        "HERDR_ENV",
        "HERDR_PANE_ID",
        "HERDR_SOCKET_PATH",
        "HERDR_TAB_ID",
        "HERDR_WORKSPACE_ID",
        "HERDR_BIN_PATH",
        "HERDR_CONFIG_PATH",
        "HERDR_SESSION",
    ] {
        process.env_remove(name);
    }
    process.arg("--session").arg(&env.session);
    process
}

/// Seconds east of UTC for local time now.
fn utc_offset_secs(now: u64) -> i64 {
    // SAFETY: `localtime_r` fills the zeroed struct this function owns.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        let time = now as libc::time_t;
        if libc::localtime_r(&time, &mut local).is_null() {
            return 0;
        }
        local.tm_gmtoff as i64
    }
}

/// `ring stats`: the baseline's numbers from the event log. Only reads.
fn stats(env: &Env, out: &mut dyn Write) -> i32 {
    let Ok(log) = std::fs::read(&env.paths.events) else {
        let _ = writeln!(out, "no events logged yet");
        return 0;
    };
    // A damaged byte spoils one line, not the report.
    let log = String::from_utf8_lossy(&log);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let numbers = crate::stats::compute(&crate::stats::parse(&log), now, utc_offset_secs(now));
    let _ = out.write_all(crate::stats::render(&numbers).as_bytes());
    0
}

/// Where Ring's herdr saves its layout, beside its socket.
fn saved_layout(env: &Env) -> PathBuf {
    env.paths.socket.with_file_name("session.json")
}

/// Whether to go on starting Ring. When Ring's server is not running, herdr is about to resume
/// every conversation in its saved layout; if any of them is live in another terminal, say
/// which and ask. Silent when Ring is already running (this is a reattach), when nothing
/// overlaps, and when the check itself fails: a broken `claude` must not stop Ring starting.
fn may_start(env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> bool {
    if herdr(env).is_running() {
        return true;
    }
    let saved = std::fs::read_to_string(saved_layout(env))
        .map(|layout| live::saved_sessions(&layout))
        .unwrap_or_default();
    if saved.is_empty() {
        return true;
    }
    let Some(outside) = live::outside_folders(&popups::search_env(env).claude) else {
        return true;
    };
    let twice: Vec<(&String, &String)> = saved
        .iter()
        .filter_map(|id| outside.get_key_value(id))
        .collect();
    if twice.is_empty() {
        return true;
    }
    for (id, folder) in &twice {
        let name = Path::new(folder.as_str())
            .file_name()
            .map(|name| one_line(&name.to_string_lossy()))
            .unwrap_or_default();
        let _ = writeln!(out, "  {name}  {id}");
    }
    let which = match twice.len() {
        1 => "This conversation is already open in another terminal. Starting Ring will open \
              it a second time."
            .to_string(),
        count => format!(
            "These {count} conversations are already open in another terminal. Starting Ring \
             will open them a second time."
        ),
    };
    let _ = write!(out, "{which} Start anyway? [y/N] ");
    let _ = out.flush();
    let mut answer = String::new();
    let _ = input.read_line(&mut answer);
    let yes = matches!(answer.trim().to_lowercase().as_str(), "y" | "yes");
    if !yes {
        let _ = writeln!(out, "not started");
    }
    yes
}

fn start(env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> i32 {
    if !env.ring_herdr.exists() {
        let _ = writeln!(
            out,
            "ring: {} is missing; run `make install` in ~/dev/herdr-ring",
            env.ring_herdr.display()
        );
        return 1;
    }
    if !may_start(env, input, out) {
        return 0;
    }
    // A daemon from before the last install would go on running the old build, however often
    // the window is reopened. It keeps nothing that is not in the ledger, so it is replaced.
    if let Ok(ring) = std::env::current_exe() {
        if daemon_running(env) && outdated(&env.paths.lock, &ring) {
            stop_daemon(env);
        }
    }
    if !daemon_running(env) {
        // The daemon belongs to the session, not to this terminal: its own process group, no
        // terminal attached. It exits by itself once the session has been stopped.
        if let Ok(ring) = std::env::current_exe() {
            let _ = Process::new(ring)
                .arg("daemon")
                .env("RING_SESSION", &env.session)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn();
        }
    }
    // Replace this process with herdr's own terminal UI. `exec` only returns on failure.
    let error = ring_herdr(env).exec();
    let _ = writeln!(
        out,
        "ring: could not start {}: {error}",
        env.ring_herdr.display()
    );
    1
}

fn stop(env: &Env, out: &mut dyn Write) -> i32 {
    let stopped = ring_herdr(env)
        .args(["session", "stop", &env.session])
        .status();
    stop_daemon(env);
    match stopped {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            let _ = writeln!(
                out,
                "ring: could not run {}: {error}",
                env.ring_herdr.display()
            );
            1
        }
    }
}

/// Delete the regular files directly inside `dir`. Folders and symlinks inside it are left, and
/// nothing is deleted when `dir` itself is a symlink. Errors are ignored.
fn remove_files_in(dir: &Path) {
    let real_dir = std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir());
    if !real_dir {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `DirEntry::file_type` does not follow a symlink.
        if entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn reset(env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> i32 {
    let _ = write!(out, "Wipe Ring's saved layout and groups? [y/N] ");
    let _ = out.flush();
    let mut answer = String::new();
    let _ = input.read_line(&mut answer);
    if !matches!(answer.trim(), "y" | "Y" | "yes") {
        let _ = writeln!(out, "nothing changed");
        return 0;
    }
    let _ = ring_herdr(env)
        .args(["session", "stop", &env.session])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let deleted = ring_herdr(env)
        .args(["session", "delete", &env.session])
        .status();
    stop_daemon(env);
    let _ = std::fs::remove_file(&env.paths.ledger);
    // With the ledger gone no conversation has a `working_since`, so an old card would count
    // again.
    remove_files_in(&env.paths.cards_dir);
    remove_files_in(&env.paths.contract_dir);
    match deleted {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::hook::Ancestors;
    use crate::paths::paths_from;
    use crate::testing::{temp_dir, FakeHerdr};

    fn setup(tag: &str) -> (Env, FakeHerdr) {
        let root = temp_dir(tag);
        let paths = paths_from(Some(root.to_str().unwrap()), "/nonexistent", "test");
        let fake = FakeHerdr::start(paths.socket.clone());
        fake.spaces(json!([]));
        fake.agents(json!([
            {"pane_id": "p1", "agent_status": "working", "focused": true, "tokens": {"ring_mark": "cur"}},
            {"pane_id": "p2", "agent_status": "done", "tokens": {"ring_mark": "next", "ring_wait": "1"}},
            {"pane_id": "p3", "agent_status": "idle", "tokens": {"ring_mark": "prev", "ring_prev": "1"}}
        ]));
        let env = Env {
            session: "test".into(),
            // A path that does not exist: no test may start or stop a real herdr.
            ring_herdr: root.join("no-such-ring-herdr"),
            paths,
            hook_env: Some(HookEnv::default()),
            active_pane: None,
            // A temporary home: no test may reach the user's real Claude settings.
            home: root.join("home"),
            // No test may read the real transcripts or run the real programs.
            search: Some(crate::search::tests::env(&root.join("projects"))),
        };
        (env, fake)
    }

    /// Exit code, stdout and stderr.
    fn ring_split(env: &Env, args: &[&str], typed: &str) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run(&args, env, &mut typed.as_bytes(), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn ring(env: &Env, args: &[&str], typed: &str) -> (i32, String) {
        let (code, out, _) = ring_split(env, args, typed);
        (code, out)
    }

    #[test]
    fn next_focuses_the_pane_marked_next() {
        let (env, fake) = setup("next");
        assert_eq!(ring(&env, &["next"], "").0, 0);
        let focus = fake.requests_for("agent.focus");
        assert_eq!(focus.len(), 1);
        assert_eq!(focus[0]["params"], json!({"target": "p2"}));
    }

    #[test]
    fn next_with_nothing_waiting_does_nothing() {
        let (env, fake) = setup("nonext");
        fake.agents(
            json!([{"pane_id": "p1", "agent_status": "working", "tokens": {"ring_mark": "cur"}}]),
        );
        assert_eq!(ring(&env, &["next"], "").0, 0);
        assert!(fake.requests_for("agent.focus").is_empty());
    }

    #[test]
    fn last_finds_the_previous_session_even_when_it_is_marked_next() {
        let (env, fake) = setup("lastnext");
        fake.agents(json!([
            {"pane_id": "p1", "agent_status": "working", "focused": true, "tokens": {"ring_mark": "cur"}},
            {"pane_id": "p2", "agent_status": "done", "tokens": {"ring_mark": "next", "ring_prev": "1"}}
        ]));
        assert_eq!(ring(&env, &["last"], "").0, 0);
        assert_eq!(
            fake.requests_for("agent.focus")[0]["params"],
            json!({"target": "p2"})
        );
    }

    #[test]
    fn last_focuses_the_pane_marked_prev() {
        let (env, fake) = setup("last");
        assert_eq!(ring(&env, &["last"], "").0, 0);
        assert_eq!(
            fake.requests_for("agent.focus")[0]["params"],
            json!({"target": "p3"})
        );
    }

    #[test]
    fn skip_sets_the_skip_token_on_the_next_pane() {
        let (env, fake) = setup("skip");
        assert_eq!(ring(&env, &["skip"], "").0, 0);
        let sent = fake.requests_for("pane.report_metadata");
        assert_eq!(sent.len(), 1);
        assert_eq!(
            sent[0]["params"],
            json!({"pane_id": "p2", "source": "ring", "tokens": {"ring_skip": "1"}})
        );
    }

    #[test]
    fn commands_report_when_ring_is_not_running() {
        let (env, fake) = setup("down");
        fake.stop();
        for command in ["next", "last", "skip"] {
            let (code, text) = ring(&env, &[command], "");
            assert_eq!(code, 1, "{command}");
            assert!(text.contains("ring is not running"), "{command}: {text}");
        }
    }

    #[test]
    fn status_counts_waiting_sessions_and_reports_the_daemon() {
        let (env, fake) = setup("status");
        let (code, text) = ring(&env, &["status"], "");
        assert_eq!(code, 0);
        assert!(text.contains("3 agents, 1 waiting"), "{text}");
        assert!(text.contains("daemon not running"), "{text}");

        std::fs::create_dir_all(&env.paths.config_dir).unwrap();
        let held = std::fs::File::create(&env.paths.lock).unwrap();
        held.try_lock().unwrap();
        assert!(ring(&env, &["status"], "").1.contains("daemon running"));

        fake.stop();
        let (code, text) = ring(&env, &["status"], "");
        assert_eq!(code, 0);
        assert!(text.contains("is not running"), "{text}");
    }

    #[test]
    fn unknown_command_exits_64_with_help_on_stderr_only() {
        let (env, _fake) = setup("unknown");
        let (code, out, err) = ring_split(&env, &["nonsense"], "");
        assert_eq!(code, EXIT_USAGE);
        assert_eq!(code, 64);
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("ring next"), "{err}");
    }

    #[test]
    fn no_command_ever_exits_2() {
        let (env, _fake) = setup("never2");
        for args in [
            &["nonsense"][..],
            &["hook"],
            &["hook", "nonsense"],
            &["hook", "start"],
            &["hook", "stop"],
            &["card"],
            &["--bogus"],
            &["install-hooks"],
            &["remove-hooks"],
            &["install-hooks", "--bogus"],
        ] {
            assert_ne!(ring_split(&env, args, "").0, 2, "{args:?}");
        }
    }

    #[test]
    fn hook_with_no_subcommand_is_silent_and_exits_0() {
        let (env, _fake) = setup("hooksilent");
        for args in [&["hook"][..], &["hook", "nonsense"]] {
            assert_eq!(
                ring_split(&env, args, ""),
                (0, String::new(), String::new())
            );
        }
    }

    /// Input that notes whether anything read it.
    #[derive(Default)]
    struct WatchedInput {
        read: bool,
    }

    impl std::io::Read for WatchedInput {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            self.read = true;
            Ok(0)
        }
    }

    impl BufRead for WatchedInput {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            self.read = true;
            Ok(&[])
        }

        fn consume(&mut self, _amount: usize) {}
    }

    #[test]
    fn hooks_outside_herdr_never_read_their_input() {
        let (mut env, _fake) = setup("hooknoread");
        for herdr_env in [None, Some("0".to_string())] {
            // Everything else is as in a Ring tab.
            env.hook_env = Some(HookEnv {
                herdr_env: herdr_env.clone(),
                herdr_socket: Some(env.paths.socket.clone()),
                entrypoint: Some("cli".into()),
                ancestors: Ancestors::default(),
            });
            for which in ["start", "stop"] {
                let args = vec!["hook".to_string(), which.to_string()];
                let mut input = WatchedInput::default();
                let (mut out, mut err) = (Vec::new(), Vec::new());
                let code = run(&args, &env, &mut input, &mut out, &mut err);
                assert_eq!(
                    (code, out.as_slice(), err.as_slice()),
                    (0, &b""[..], &b""[..]),
                    "{which} {herdr_env:?}"
                );
                assert!(!input.read, "{which} {herdr_env:?} read its input");
            }
        }
    }

    #[test]
    fn hook_start_prints_only_the_json_for_a_ring_tab() {
        let (mut env, _fake) = setup("hookstart");
        env.hook_env = Some(HookEnv {
            herdr_env: Some("1".into()),
            herdr_socket: Some(env.paths.socket.clone()),
            entrypoint: Some("cli".into()),
            ancestors: Ancestors::default(),
        });
        let typed = r#"{"session_id":"s1","hook_event_name":"SessionStart","source":"startup"}"#;
        let (code, out, err) = ring_split(&env, &["hook", "start"], typed);
        assert_eq!((code, err.as_str()), (0, ""));
        let json: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["hookSpecificOutput"]["hookEventName"], "SessionStart");
        // Outside a Ring tab it says nothing.
        env.hook_env = Some(HookEnv::default());
        assert_eq!(
            ring_split(&env, &["hook", "start"], typed),
            (0, String::new(), String::new())
        );
    }

    #[test]
    fn hook_stop_prints_only_the_block_json_and_saves_the_card() {
        let (mut env, _fake) = setup("hookstop");
        env.hook_env = Some(HookEnv {
            herdr_env: Some("1".into()),
            herdr_socket: Some(env.paths.socket.clone()),
            entrypoint: Some("cli".into()),
            ancestors: Ancestors::default(),
        });
        let started = r#"{"session_id":"s1","hook_event_name":"SessionStart","source":"startup"}"#;
        ring_split(&env, &["hook", "start"], started);
        let typed = r#"{"session_id":"s1","hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"prose"}"#;
        let (code, out, err) = ring_split(&env, &["hook", "stop"], typed);
        assert_eq!((code, err.as_str()), (0, ""));
        let json: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["decision"], "block");
        assert!(hook::load_card(&env.paths, "s1").unwrap().at > 0);
        env.hook_env = Some(HookEnv::default());
        assert_eq!(
            ring_split(&env, &["hook", "stop"], typed),
            (0, String::new(), String::new())
        );
    }

    /// A focused Claude agent in tab 2 of the space `work`, with a saved card and a transcript.
    fn card_setup(tag: &str, with_card: bool) -> (Env, FakeHerdr) {
        let (env, fake) = setup(tag);
        fake.spaces(json!([{"workspace_id": "w1", "label": "work"}]));
        fake.agents(json!([{
            "pane_id": "p9", "agent": "claude", "agent_status": "done", "focused": true,
            "agent_session": {"value": "c1"}, "workspace_id": "w1", "tab_id": "w1:t2"
        }]));
        if with_card {
            let transcript = env.paths.config_dir.join("t.jsonl");
            std::fs::create_dir_all(&env.paths.config_dir).unwrap();
            std::fs::write(
                &transcript,
                "{\"type\":\"user\",\"message\":{\"content\":\"use the ledger table\"}}\n",
            )
            .unwrap();
            let saved = json!({"at": 1, "card": {"task": "Move totals", "result": "Wrote 0042",
                "state": "Needs you", "you": "Approve the migration", "last_line": null},
                "message": "m", "transcript_path": transcript});
            std::fs::create_dir_all(&env.paths.cards_dir).unwrap();
            std::fs::write(env.paths.cards_dir.join("c1.json"), saved.to_string()).unwrap();
        }
        (env, fake)
    }

    #[test]
    fn card_shows_the_saved_card_and_what_ring_saw() {
        let (env, _fake) = card_setup("card", true);
        let (code, out, err) = ring_split(&env, &["card"], "");
        assert_eq!((code, err.as_str()), (0, ""));
        for wanted in [
            "work › 2",
            "Move totals",
            "Approve the migration",
            "Last thing you typed   use the ledger table",
        ] {
            assert!(out.contains(wanted), "missing {wanted:?} in\n{out}");
        }
    }

    #[test]
    fn card_prefers_the_pane_herdr_names() {
        let (mut env, fake) = card_setup("cardpane", true);
        fake.agents(json!([
            {"pane_id": "p1", "agent": "claude", "agent_status": "done", "focused": true},
            {"pane_id": "p9", "agent": "claude", "agent_status": "done",
             "agent_session": {"value": "c1"}, "workspace_id": "w1", "tab_id": "w1:t2"}
        ]));
        env.active_pane = Some("p9".into());
        assert!(ring(&env, &["card"], "").1.contains("Move totals"));
    }

    #[test]
    fn card_without_a_saved_card_says_so() {
        let (env, _fake) = card_setup("cardnone", false);
        let (code, out) = ring(&env, &["card"], "");
        assert_eq!(code, 0);
        assert!(out.contains("No card yet for this session."), "{out}");
    }

    #[test]
    fn card_with_no_session_says_so() {
        let (env, fake) = card_setup("cardnone2", false);
        fake.agents(json!([]));
        let (code, out) = ring(&env, &["card"], "");
        assert_eq!(code, 0);
        assert!(out.contains("No Claude session in this tab."), "{out}");
    }

    #[test]
    fn card_shows_how_long_the_session_has_waited() {
        let (env, _fake) = card_setup("cardwait", true);
        let mut ledger = crate::ledger::Ledger::default();
        ledger.conversations.insert(
            "c1".into(),
            crate::ledger::Conversation {
                waiting_since: Some(1),
                ..Default::default()
            },
        );
        crate::ledger::save(&ledger, &env.paths.ledger).unwrap();
        let before = std::fs::read(&env.paths.ledger).unwrap();
        let (_, out) = ring(&env, &["card"], "");
        assert!(out.contains("waiting "), "{out}");
        assert_eq!(std::fs::read(&env.paths.ledger).unwrap(), before);
    }

    #[test]
    fn help_lists_card() {
        let (env, _fake) = setup("helpcard");
        assert!(ring(&env, &["help"], "").1.contains("ring card"));
    }

    #[test]
    fn help_goes_to_stdout_and_exits_0() {
        let (env, _fake) = setup("help");
        let (code, out, err) = ring_split(&env, &["help"], "");
        assert_eq!(code, 0);
        assert!(out.contains("ring next"), "{out}");
        assert!(err.is_empty(), "{err}");
    }

    #[test]
    fn reset_needs_a_yes() {
        let (env, _fake) = setup("reset");
        std::fs::create_dir_all(&env.paths.config_dir).unwrap();
        std::fs::write(&env.paths.ledger, "{}").unwrap();
        for answer in ["n\n", "\n", ""] {
            let (code, text) = ring(&env, &["reset"], answer);
            assert_eq!(code, 0);
            assert!(text.contains("nothing changed"), "{text}");
            assert!(env.paths.ledger.exists());
        }
    }

    #[test]
    fn reset_also_deletes_old_cards_and_markers() {
        let (env, _fake) = setup("resetcards");
        let paths = &env.paths;
        let outside = env.home.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.json"), "x").unwrap();
        std::fs::create_dir_all(paths.cards_dir.join("sub")).unwrap();
        std::fs::create_dir_all(&paths.contract_dir).unwrap();
        let old = [
            paths.cards_dir.join("c1.json"),
            paths.cards_dir.join("c2.json.tmp"),
            paths.contract_dir.join("s1"),
        ];
        let kept = [
            paths.cards_dir.join("sub").join("c3.json"),
            outside.join("keep.json"),
        ];
        for file in old.iter().chain(&kept) {
            std::fs::write(file, "x").unwrap();
        }
        let link = paths.cards_dir.join("link.json");
        std::os::unix::fs::symlink(outside.join("keep.json"), &link).unwrap();

        // Without a yes nothing goes.
        ring(&env, &["reset"], "n\n");
        assert!(old.iter().chain(&kept).all(|file| file.exists()));

        ring(&env, &["reset"], "y\n");
        for file in &old {
            assert!(!file.exists(), "{} is still there", file.display());
        }
        for file in &kept {
            assert!(file.exists(), "{} is gone", file.display());
        }
        assert!(std::fs::symlink_metadata(&link).is_ok(), "the link is gone");
    }

    #[test]
    fn reset_never_follows_a_folder_symlink_out() {
        let (env, _fake) = setup("resetlink");
        let outside = env.home.parent().unwrap().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.json"), "x").unwrap();
        std::fs::create_dir_all(&env.paths.config_dir).unwrap();
        std::os::unix::fs::symlink(&outside, &env.paths.cards_dir).unwrap();
        std::os::unix::fs::symlink(&outside, &env.paths.contract_dir).unwrap();
        ring(&env, &["reset"], "y\n");
        assert!(outside.join("keep.json").exists());
    }

    #[test]
    fn version_line_names_ring() {
        let (env, _fake) = setup("version");
        assert_eq!(
            ring(&env, &["--version"], "").1,
            format!("ring {}\n", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn reset_stops_the_daemon_before_wiping_the_ledger() {
        let (env, _fake) = setup("resetdaemon");
        std::fs::create_dir_all(&env.paths.config_dir).unwrap();
        std::fs::write(&env.paths.ledger, "{}").unwrap();
        // Stand in for a running daemon: a process that holds the lock and wrote its pid.
        let script = format!(
            "exec 9>'{}'; echo $$ >&9; exec /usr/bin/python3 -I -c 'import fcntl,time; fcntl.flock(9, fcntl.LOCK_EX); time.sleep(60)'",
            env.paths.lock.display()
        );
        let mut daemon = Process::new("/bin/sh")
            .args(["-c", &script])
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !daemon_running(&env) {
            assert!(
                std::time::Instant::now() < deadline,
                "stand-in daemon never took the lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (_, text) = ring(&env, &["reset"], "y\n");
        assert!(!text.contains("nothing changed"));
        assert!(
            !daemon_running(&env),
            "the daemon must be gone before the ledger is wiped"
        );
        assert!(!env.paths.ledger.exists());
        let _ = daemon.kill();
        let _ = daemon.wait();
    }

    #[test]
    fn a_daemon_started_before_the_program_was_last_installed_is_outdated() {
        let dir = temp_dir("outdated");
        let (lock, program) = (dir.join("lock"), dir.join("ring"));
        let at = |seconds: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let touch = |path: &Path, seconds: u64| {
            let file = std::fs::File::create(path).unwrap();
            file.set_modified(at(seconds)).unwrap();
        };
        touch(&lock, 1_000);
        touch(&program, 2_000);
        assert!(
            outdated(&lock, &program),
            "installed after the daemon began"
        );
        touch(&lock, 3_000);
        assert!(
            !outdated(&lock, &program),
            "the daemon began after the install"
        );
        // What cannot be read is never a reason to restart.
        assert!(!outdated(&dir.join("none"), &program));
        assert!(!outdated(&lock, &dir.join("none")));
    }

    #[test]
    fn start_refuses_when_rings_herdr_is_missing() {
        let (env, _fake) = setup("start");
        let (code, text) = ring(&env, &[], "");
        assert_eq!(code, 1);
        assert!(text.contains("make install"), "{text}");
    }

    /// Claude-style settings with hooks of the user's own.
    const SETTINGS: &str = r#"{
  "model": "opus",
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "say done"
          }
        ]
      }
    ]
  }
}
"#;

    /// A settings file in a folder of its own, outside the temporary home.
    fn settings_file(env: &Env, text: &str) -> PathBuf {
        let dir = env.home.parent().unwrap().join("custom");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The backups made next to `path`, in name order.
    fn backups(path: &std::path::Path) -> Vec<PathBuf> {
        let prefix = format!(
            "{}.ring-backup-",
            path.file_name().unwrap().to_str().unwrap()
        );
        let mut found: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|entry| {
                entry
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with(&prefix)
            })
            .collect();
        found.sort();
        found
    }

    fn hooks_command(
        env: &Env,
        command: &str,
        path: &std::path::Path,
        typed: &str,
    ) -> (i32, String, String) {
        ring_split(env, &[command, "--settings", path.to_str().unwrap()], typed)
    }

    #[test]
    fn install_hooks_needs_a_yes_and_backs_up_first() {
        let (env, _fake) = setup("ihyes");
        let path = settings_file(&env, SETTINGS);
        let (code, out, err) = hooks_command(&env, "install-hooks", &path, "n\n");
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(out.contains("+ "), "{out}");
        assert!(
            out.contains(&format!("Add these two hooks to {}? [y/N]", path.display())),
            "{out}"
        );
        assert!(out.contains("nothing changed"), "{out}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SETTINGS);
        assert!(backups(&path).is_empty());

        let (code, _, err) = hooks_command(&env, "install-hooks", &path, "y\n");
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            crate::settings::install(SETTINGS).unwrap()
        );
        let made = backups(&path);
        assert_eq!(made.len(), 1, "{made:?}");
        assert_eq!(std::fs::read_to_string(&made[0]).unwrap(), SETTINGS);
    }

    #[test]
    fn only_a_yes_means_yes() {
        let (env, _fake) = setup("ihanswers");
        let path = settings_file(&env, SETTINGS);
        for answer in ["", "\n", "no\n", "yep\n", "n\n"] {
            let (code, out, _) = hooks_command(&env, "install-hooks", &path, answer);
            assert_eq!(code, 0, "{answer:?}");
            assert!(out.contains("nothing changed"), "{answer:?}: {out}");
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                SETTINGS,
                "{answer:?}"
            );
        }
        assert!(backups(&path).is_empty());
        assert_eq!(hooks_command(&env, "install-hooks", &path, " YES \n").0, 0);
        assert_ne!(std::fs::read_to_string(&path).unwrap(), SETTINGS);
    }

    #[test]
    fn install_hooks_twice_changes_nothing_the_second_time() {
        let (env, _fake) = setup("ihtwice");
        let path = settings_file(&env, SETTINGS);
        assert_eq!(hooks_command(&env, "install-hooks", &path, "y\n").0, 0);
        let once = std::fs::read_to_string(&path).unwrap();
        let (code, out, err) = hooks_command(&env, "install-hooks", &path, "y\n");
        assert_eq!((code, err.as_str()), (0, ""));
        assert_eq!(out, "nothing to change\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), once);
        assert_eq!(backups(&path).len(), 1);
    }

    #[test]
    fn remove_hooks_puts_the_file_back() {
        let (env, _fake) = setup("rhback");
        let path = settings_file(&env, SETTINGS);
        assert_eq!(hooks_command(&env, "install-hooks", &path, "y\n").0, 0);
        let (code, out, err) = hooks_command(&env, "remove-hooks", &path, "y\n");
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        assert!(out.contains("- "), "{out}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SETTINGS);
        // Two writes, two backups, even within one second: the first still holds the original.
        let made = backups(&path);
        assert_eq!(made.len(), 2, "{made:?}");
        assert!(made
            .iter()
            .any(|backup| std::fs::read_to_string(backup).unwrap() == SETTINGS));
        let (code, out, _) = hooks_command(&env, "remove-hooks", &path, "y\n");
        assert_eq!((code, out.as_str()), (0, "nothing to change\n"));
    }

    #[test]
    fn install_hooks_refuses_a_file_it_does_not_understand() {
        let (env, _fake) = setup("ihrefuse");
        for (text, problem) in [
            ("[]", "not a JSON object"),
            ("{\"hooks\": []}", "hooks"),
            ("{\n  // a comment\n}\n", "not a JSON object"),
        ] {
            let path = settings_file(&env, text);
            let (code, out, err) = hooks_command(&env, "install-hooks", &path, "y\n");
            assert_eq!(code, 1, "{text}");
            assert!(err.contains(&path.display().to_string()), "{err}");
            assert!(err.contains(problem), "{text}: {err}");
            assert!(!out.contains("[y/N]"), "{out}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            assert!(backups(&path).is_empty());
        }
    }

    #[test]
    fn install_hooks_on_a_missing_file_says_so_and_creates_nothing() {
        let (env, _fake) = setup("ihmissing");
        let path = env.home.parent().unwrap().join("absent.json");
        let (code, _, err) = hooks_command(&env, "install-hooks", &path, "y\n");
        assert_eq!(code, 1);
        assert!(err.contains(&path.display().to_string()), "{err}");
        assert!(err.contains("does not exist"), "{err}");
        assert!(!path.exists());
    }

    #[test]
    fn install_hooks_defaults_to_the_settings_in_home() {
        let (env, _fake) = setup("ihhome");
        let path = env.home.join(".claude/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, SETTINGS).unwrap();
        let (code, out, err) = ring_split(&env, &["install-hooks"], "y\n");
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(out.contains(&path.display().to_string()), "{out}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            crate::settings::install(SETTINGS).unwrap()
        );
    }

    /// Answers `y`, after changing the settings file as someone else might while the diff shows.
    struct EditsTheFileFirst {
        path: PathBuf,
        answer: &'static [u8],
    }

    impl std::io::Read for EditsTheFileFirst {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let available = self.fill_buf()?;
            let count = available.len().min(buf.len());
            buf[..count].copy_from_slice(&available[..count]);
            self.consume(count);
            Ok(count)
        }
    }

    impl BufRead for EditsTheFileFirst {
        fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
            std::fs::write(&self.path, "{\"edited\": true}\n")?;
            Ok(self.answer)
        }

        fn consume(&mut self, amount: usize) {
            self.answer = &self.answer[amount..];
        }
    }

    #[test]
    fn install_hooks_stops_if_the_file_changes_before_the_yes() {
        let (env, _fake) = setup("ihraced");
        let path = settings_file(&env, SETTINGS);
        let args: Vec<String> = ["install-hooks", "--settings", path.to_str().unwrap()]
            .iter()
            .map(|arg| arg.to_string())
            .collect();
        let mut input = EditsTheFileFirst {
            path: path.clone(),
            answer: b"y\n",
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, &env, &mut input, &mut out, &mut err);
        let err = String::from_utf8(err).unwrap();
        assert_eq!(code, 1);
        assert!(err.contains("changed"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"edited\": true}\n"
        );
        assert!(backups(&path).is_empty());
    }

    #[test]
    fn install_hooks_keeps_permissions_and_writes_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let (env, _fake) = setup("ihlink");
        let target = settings_file(&env, SETTINGS);
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = env.home.parent().unwrap().join("linked.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(hooks_command(&env, "install-hooks", &link, "y\n").0, 0);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            crate::settings::install(SETTINGS).unwrap()
        );
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&target), 0o600);
        let made = backups(&link);
        assert_eq!(made.len(), 1, "{made:?}");
        assert_eq!(mode(&made[0]), 0o600);
    }

    #[test]
    fn install_hooks_changes_nothing_when_the_backup_cannot_be_written() {
        use std::os::unix::fs::PermissionsExt;
        let (env, _fake) = setup("ihnobak");
        let path = settings_file(&env, SETTINGS);
        let dir = path.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let (code, _, err) = hooks_command(&env, "install-hooks", &path, "y\n");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(code, 1);
        assert!(err.contains("backup"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SETTINGS);
        assert!(backups(&path).is_empty());
    }

    #[test]
    fn hook_commands_reject_unknown_arguments() {
        let (env, _fake) = setup("ihusage");
        for args in [
            &["install-hooks", "--bogus"][..],
            &["install-hooks", "--settings"],
            &["remove-hooks", "stray"],
            &["remove-hooks", "--settings", "a", "b"],
        ] {
            let (code, out, err) = ring_split(&env, args, "y\n");
            assert_eq!(code, EXIT_USAGE, "{args:?}");
            assert!(out.is_empty(), "{args:?}: {out}");
            assert!(err.contains("--settings"), "{args:?}: {err}");
        }
    }

    #[test]
    fn help_lists_the_hook_commands() {
        let (env, _fake) = setup("helphk");
        let help = ring(&env, &["help"], "").1;
        assert!(help.contains("ring install-hooks"), "{help}");
        assert!(help.contains("ring remove-hooks"), "{help}");
    }

    /// Ring stopped, with a saved layout holding these conversations, and a `claude` program
    /// that lists `outside` as live in `/r/billing` and leaves a marker when it is run.
    fn stopped_with(env: &mut Env, fake: &FakeHerdr, saved: &[&str], outside: &[&str]) -> PathBuf {
        fake.stop();
        let panes: serde_json::Map<String, serde_json::Value> = saved
            .iter()
            .enumerate()
            .map(|(n, id)| {
                let session = json!({"agent": "claude", "kind": "id", "value": id});
                (n.to_string(), json!({"agent_session": session}))
            })
            .collect();
        let layout = json!({"version": 1, "workspaces": [{"tabs": [{"panes": panes}]}]});
        std::fs::write(saved_layout(env), layout.to_string()).unwrap();
        let dir = env.paths.config_dir.clone();
        let marker = dir.join("claude-was-run");
        let sessions: Vec<_> = outside
            .iter()
            .map(|id| json!({"sessionId": id, "cwd": "/r/billing"}))
            .collect();
        env.search.as_mut().unwrap().claude = crate::testing::script(
            &dir,
            "claude",
            &format!("touch '{}'; echo '{}'", marker.display(), json!(sessions)),
        );
        marker
    }

    fn asked_to_start(env: &Env, typed: &str) -> (bool, String) {
        let mut out = Vec::new();
        let go = may_start(env, &mut typed.as_bytes(), &mut out);
        (go, String::from_utf8(out).unwrap())
    }

    #[test]
    fn start_warns_when_a_conversation_is_live_elsewhere() {
        let (mut env, fake) = setup("stwarn");
        stopped_with(&mut env, &fake, &["c1", "c2"], &["c1", "c9"]);
        for answer in ["n\n", "", "\n", "yes please\n"] {
            let (go, out) = asked_to_start(&env, answer);
            assert!(!go, "{answer:?}");
            assert!(out.contains("billing  c1"), "{out}");
            assert!(!out.contains("c2") && !out.contains("c9"), "{out}");
            assert!(
                out.contains(
                    "This conversation is already open in another terminal. Starting Ring \
                     will open it a second time. Start anyway? [y/N]"
                ),
                "{out}"
            );
            assert!(out.ends_with("not started\n"), "{out}");
        }
        // Through the command: nothing is started and the exit status is 0.
        std::fs::write(&env.ring_herdr, "").unwrap();
        let (code, out) = ring(&env, &[], "n\n");
        assert_eq!(code, 0);
        assert!(out.ends_with("not started\n"), "{out}");
    }

    #[test]
    fn start_counts_the_conversations_it_names() {
        let (mut env, fake) = setup("stcount");
        stopped_with(&mut env, &fake, &["c1", "c2", "c3"], &["c1", "c3"]);
        let (_, out) = asked_to_start(&env, "n\n");
        assert!(
            out.contains(
                "These 2 conversations are already open in another terminal. Starting Ring \
                 will open them a second time. Start anyway? [y/N]"
            ),
            "{out}"
        );
    }

    #[test]
    fn start_goes_ahead_on_yes() {
        let (mut env, fake) = setup("styes");
        stopped_with(&mut env, &fake, &["c1"], &["c1"]);
        for answer in ["y\n", "YES\n"] {
            let (go, out) = asked_to_start(&env, answer);
            assert!(go && !out.contains("not started"), "{out}");
        }
    }

    #[test]
    fn start_is_silent_when_nothing_is_live_elsewhere() {
        let (mut env, fake) = setup("stclear");
        let marker = stopped_with(&mut env, &fake, &["c1"], &["c9"]);
        assert_eq!(asked_to_start(&env, ""), (true, String::new()));
        assert!(marker.exists(), "the outside check ran");
    }

    #[test]
    fn start_is_silent_when_the_check_fails() {
        let (mut env, fake) = setup("stbroke");
        stopped_with(&mut env, &fake, &["c1"], &["c1"]);
        env.search.as_mut().unwrap().claude = PathBuf::from("/nonexistent/claude");
        assert_eq!(asked_to_start(&env, ""), (true, String::new()));
        // The same when the saved layout cannot be read, or is not there.
        let (mut env, fake) = setup("stnolay");
        let marker = stopped_with(&mut env, &fake, &["c1"], &["c1"]);
        std::fs::write(saved_layout(&env), "not json").unwrap();
        assert_eq!(asked_to_start(&env, ""), (true, String::new()));
        std::fs::remove_file(saved_layout(&env)).unwrap();
        assert_eq!(asked_to_start(&env, ""), (true, String::new()));
        assert!(!marker.exists(), "nothing saved, so nothing to check");
    }

    #[test]
    fn reattaching_checks_nothing() {
        let (mut env, fake) = setup("statt");
        let marker = stopped_with(&mut env, &fake, &["c1"], &["c1"]);
        // Ring's server is running again.
        let _running = FakeHerdr::start(env.paths.socket.clone());
        assert_eq!(asked_to_start(&env, ""), (true, String::new()));
        assert!(!marker.exists(), "the outside check must not run");
    }

    #[test]
    fn sweep_is_a_command() {
        let (env, fake) = setup("sweepcmd");
        // No agent carries a rank, and the test has no keyboard.
        assert_eq!(
            ring(&env, &["sweep"], ""),
            (0, "Nothing to sweep.\n".to_string())
        );
        assert!(ring(&env, &["help"], "").1.contains("ring sweep"));
        fake.stop();
        let (code, out) = ring(&env, &["sweep"], "");
        assert_eq!(code, 1);
        assert!(out.contains("ring is not running"), "{out}");
    }

    #[test]
    fn stats_reports_from_the_event_log() {
        let (env, _fake) = setup("stats");
        let log = "{\"at\":100,\"kind\":\"waiting\",\"conversation\":\"a\"}\n\
                   {\"at\":220,\"kind\":\"answered\",\"conversation\":\"a\"}\nnot json\n";
        std::fs::write(&env.paths.events, log).unwrap();
        let (code, out) = ring(&env, &["stats"], "");
        assert_eq!(code, 0);
        assert!(out.contains("1 conversations, 1 waits"), "{out}");
        assert!(out.contains("2.0 min") && out.contains("baseline"), "{out}");
    }

    #[test]
    fn stats_reads_a_log_with_a_damaged_byte() {
        let (env, _fake) = setup("statbyte");
        let mut log =
            b"{\"at\":100,\"kind\":\"waiting\",\"conversation\":\"a\"}\n\xff\xfe\n".to_vec();
        log.extend(b"{\"at\":220,\"kind\":\"answered\",\"conversation\":\"a\"}\n");
        std::fs::write(&env.paths.events, log).unwrap();
        assert!(ring(&env, &["stats"], "").1.contains("1 waits"));
    }

    #[test]
    fn stats_without_a_log_says_so() {
        let (env, _fake) = setup("nostats");
        let (code, out) = ring(&env, &["stats"], "");
        assert_eq!((code, out.as_str()), (0, "no events logged yet\n"));
        assert_ne!(ring_split(&env, &["stats", "--bogus"], "").0, 2);
        assert!(ring(&env, &["help"], "").1.contains("ring stats"));
    }

    #[test]
    fn a_second_daemon_says_so_and_exits_cleanly() {
        let (env, _fake) = setup("daemon");
        std::fs::create_dir_all(&env.paths.config_dir).unwrap();
        let held = std::fs::File::create(&env.paths.lock).unwrap();
        held.try_lock().unwrap();
        let (code, text) = ring(&env, &["daemon"], "");
        assert_eq!(code, 0);
        assert!(text.contains("already running"), "{text}");
    }
}

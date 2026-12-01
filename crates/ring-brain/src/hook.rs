//! What `ring hook …` does. Hooks run inside every Claude Code session, so they act only in
//! interactive sessions in a Ring tab and never write anywhere but Ring's own folders.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::card::{self, Card, CONTRACT};
use crate::paths::Paths;

/// How many parent processes are checked for a headless `claude` run.
const ANCESTOR_DEPTH: usize = 6;

/// Everything a hook needs to know about where it runs, so tests can supply it.
#[derive(Clone, Debug, Default)]
pub struct HookEnv {
    /// `HERDR_ENV`.
    pub herdr_env: Option<String>,
    /// `HERDR_SOCKET_PATH`.
    pub herdr_socket: Option<PathBuf>,
    /// `CLAUDE_CODE_ENTRYPOINT`.
    pub entrypoint: Option<String>,
    /// Command lines of the next parent processes, nearest first. Asked for only once every
    /// cheaper check has passed.
    pub ancestors: Ancestors,
}

/// A source of ancestor command lines that costs nothing until it is asked.
#[derive(Clone)]
pub struct Ancestors(Arc<dyn Fn() -> Vec<String> + Send + Sync>);

impl Ancestors {
    /// Walk the real process tree with `ps`.
    pub fn process() -> Self {
        Self::from_fn(ancestors)
    }

    pub fn from_fn(source: impl Fn() -> Vec<String> + Send + Sync + 'static) -> Self {
        Ancestors(Arc::new(source))
    }

    /// A fixed list, for tests.
    pub fn fixed(lines: &[&str]) -> Self {
        let lines: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
        Self::from_fn(move || lines.clone())
    }

    fn get(&self) -> Vec<String> {
        (self.0)()
    }
}

impl Default for Ancestors {
    fn default() -> Self {
        Self::fixed(&[])
    }
}

impl std::fmt::Debug for Ancestors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ancestors(..)")
    }
}

impl HookEnv {
    pub fn from_process() -> Self {
        HookEnv {
            herdr_env: std::env::var("HERDR_ENV").ok(),
            herdr_socket: std::env::var_os("HERDR_SOCKET_PATH").map(PathBuf::from),
            entrypoint: std::env::var("CLAUDE_CODE_ENTRYPOINT").ok(),
            ancestors: Ancestors::process(),
        }
    }
}

/// Walk up the parent processes with `ps`. Any failure ends the walk with what was found.
fn ancestors() -> Vec<String> {
    let mut found = Vec::new();
    // SAFETY: `getppid` takes no arguments and cannot fail.
    let mut pid = i64::from(unsafe { libc::getppid() });
    for _ in 0..ANCESTOR_DEPTH {
        if pid <= 1 {
            break;
        }
        let Ok(output) = Command::new("ps")
            .args(["-o", "ppid=,command=", "-p", &pid.to_string()])
            .output()
        else {
            break;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.trim_start();
        let Some((parent, command)) = line.split_once(char::is_whitespace) else {
            break;
        };
        let Ok(parent) = parent.parse::<i64>() else {
            break;
        };
        found.push(command.trim().to_string());
        pid = parent;
    }
    found
}

/// A command line that is `claude` run with `-p` or `--print`.
fn is_headless_claude(command_line: &str) -> bool {
    let mut words = command_line.split_whitespace();
    let program = words
        .next()
        .and_then(|word| word.rsplit('/').next())
        .unwrap_or("");
    program == "claude" && words.any(|word| word == "-p" || word == "--print")
}

/// Whether two socket paths are the same file. Canonical forms are compared when both exist.
fn same_socket(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Whether Ring's hooks act on this session at all.
pub fn applies(input: &Value, env: &HookEnv, paths: &Paths) -> bool {
    env.herdr_env.as_deref() == Some("1")
        && env
            .herdr_socket
            .as_deref()
            .is_some_and(|socket| same_socket(socket, &paths.socket))
        && input.get("agent_id").is_none()
        && matches!(env.entrypoint.as_deref(), None | Some("cli"))
        && !env
            .ancestors
            .get()
            .iter()
            .any(|line| is_headless_claude(line))
}

/// The stdout for a SessionStart hook: the contract as additionalContext, or nothing.
pub fn start(input: &str, env: &HookEnv, paths: &Paths) -> Option<String> {
    let input: Value = serde_json::from_str(input).ok()?;
    let session_id = input.get("session_id")?.as_str()?;
    if !crate::transcript::valid_id(session_id) || !applies(&input, env, paths) {
        return None;
    }
    // The marker is best effort: the contract goes out whether or not it was written.
    if std::fs::create_dir_all(&paths.contract_dir).is_ok() {
        let _ = std::fs::write(paths.contract_dir.join(session_id), "");
    }
    Some(
        json!({"hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": CONTRACT,
        }})
        .to_string(),
    )
}

/// What the stop hook saved for one conversation: `<cards dir>/<session id>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCard {
    /// Unix seconds when the turn ended.
    pub at: u64,
    pub card: Card,
    /// The turn's last message, cut to `MESSAGE_MAX` characters.
    pub message: String,
    pub transcript_path: Option<String>,
}

pub const BLOCK_REASON: &str =
    "End the turn with the Ring task card (Task, Result, State, You) and the ✅ or ⏳ last line.";

/// How many characters of a turn's last message are kept. The end is kept: the card is there.
const MESSAGE_MAX: usize = 4_000;

/// The stdout for a Stop hook: a block decision, or nothing. Saves the card as a side effect.
pub fn stop(input: &str, env: &HookEnv, paths: &Paths, now: u64) -> Option<String> {
    let input: Value = serde_json::from_str(input).ok()?;
    let session_id = input.get("session_id")?.as_str()?;
    if !crate::transcript::valid_id(session_id) || !applies(&input, env, paths) {
        return None;
    }
    let message = input.get("last_assistant_message")?.as_str()?;
    // Parse the whole message, then keep its end: the card is there.
    let card = card::parse(message);
    let skip = message.chars().count().saturating_sub(MESSAGE_MAX);
    let saved = SavedCard {
        at: now,
        message: message.chars().skip(skip).collect(),
        transcript_path: input
            .get("transcript_path")
            .and_then(Value::as_str)
            .map(str::to_string),
        card,
    };
    let has_state = saved.card.has_state_line();
    save_card(paths, session_id, &saved);
    // Send the turn back only when Claude Code says plainly that no stop hook has done so yet.
    // A missing or odd field counts as "already sent back": the turn ends.
    let first_stop = input.get("stop_hook_active") == Some(&Value::Bool(false));
    let marked = paths.contract_dir.join(session_id).exists();
    (marked && !has_state && first_stop)
        .then(|| json!({"decision": "block", "reason": BLOCK_REASON}).to_string())
}

/// Write the card file as a temporary file, then rename it. Failures are ignored: a hook must
/// never break a session.
fn save_card(paths: &Paths, session_id: &str, saved: &SavedCard) {
    let Ok(text) = serde_json::to_string(saved) else {
        return;
    };
    if std::fs::create_dir_all(&paths.cards_dir).is_err() {
        return;
    }
    let target = paths.cards_dir.join(format!("{session_id}.json"));
    let temp = paths.cards_dir.join(format!("{session_id}.json.tmp"));
    if std::fs::write(&temp, text).is_err() || std::fs::rename(&temp, &target).is_err() {
        let _ = std::fs::remove_file(&temp);
    }
}

/// The card the stop hook saved for a conversation, if any.
pub fn load_card(paths: &Paths, session_id: &str) -> Option<SavedCard> {
    if !crate::transcript::valid_id(session_id) {
        return None;
    }
    let text = std::fs::read_to_string(paths.cards_dir.join(format!("{session_id}.json"))).ok()?;
    serde_json::from_str(&text).ok()
}

/// The environment of an interactive session in a Ring tab of the session at `paths`.
#[cfg(test)]
pub(crate) fn ring_tab(paths: &Paths) -> HookEnv {
    HookEnv {
        herdr_env: Some("1".into()),
        herdr_socket: Some(paths.socket.clone()),
        entrypoint: Some("cli".into()),
        ancestors: Ancestors::fixed(&["-zsh", "ring-herdr server"]),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::card::CONTRACT;
    use crate::paths::{paths_from, Paths};
    use crate::testing::temp_dir;

    fn test_paths(tag: &str) -> Paths {
        let root = temp_dir(tag);
        paths_from(Some(root.to_str().unwrap()), "/nonexistent", "test")
    }

    fn input(session: &str, source: &str) -> String {
        format!(
            r#"{{"session_id":"{session}","hook_event_name":"SessionStart","source":"{source}"}}"#
        )
    }

    fn marker(paths: &Paths, id: &str) -> PathBuf {
        paths.contract_dir.join(id)
    }

    #[test]
    fn start_in_a_ring_tab_returns_the_contract_and_leaves_a_marker() {
        let paths = test_paths("hookstart");
        let out = start(&input("s1", "startup"), &ring_tab(&paths), &paths).unwrap();
        let json: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["hookSpecificOutput"]["hookEventName"], "SessionStart");
        assert_eq!(json["hookSpecificOutput"]["additionalContext"], CONTRACT);
        assert!(marker(&paths, "s1").exists());
    }

    #[test]
    fn start_outside_ring_does_nothing() {
        let paths = test_paths("hookoutside");
        let mut env = ring_tab(&paths);
        env.herdr_env = None;
        assert_eq!(start(&input("s1", "startup"), &env, &paths), None);
        let mut env = ring_tab(&paths);
        env.herdr_env = Some("0".into());
        assert_eq!(start(&input("s1", "startup"), &env, &paths), None);
        let mut env = ring_tab(&paths);
        env.herdr_socket = Some(PathBuf::from("/elsewhere/herdr.sock"));
        assert_eq!(start(&input("s1", "startup"), &env, &paths), None);
        env.herdr_socket = None;
        assert_eq!(start(&input("s1", "startup"), &env, &paths), None);
        assert!(!marker(&paths, "s1").exists());
    }

    #[test]
    fn start_ignores_subagents() {
        let paths = test_paths("hooksub");
        let text = r#"{"session_id":"s1","hook_event_name":"SessionStart","source":"startup","agent_id":"a1"}"#;
        assert_eq!(start(text, &ring_tab(&paths), &paths), None);
        assert!(!marker(&paths, "s1").exists());
    }

    #[test]
    fn start_ignores_headless_runs() {
        let paths = test_paths("hookheadless");
        let mut env = ring_tab(&paths);
        env.entrypoint = Some("sdk-cli".into());
        assert_eq!(start(&input("s1", "startup"), &env, &paths), None);

        for ancestor in ["claude -p \"do it\"", "/x/claude --print x"] {
            let mut env = ring_tab(&paths);
            env.ancestors = Ancestors::fixed(&["-zsh", ancestor]);
            assert_eq!(
                start(&input("s1", "startup"), &env, &paths),
                None,
                "{ancestor}"
            );
        }
        assert!(!marker(&paths, "s1").exists());

        let mut env = ring_tab(&paths);
        env.ancestors = Ancestors::fixed(&["claude", "/opt/bin/claude --resume"]);
        env.entrypoint = None;
        assert!(start(&input("s1", "startup"), &env, &paths).is_some());
    }

    #[test]
    fn the_process_tree_is_not_walked_when_a_cheap_check_fails() {
        let paths = test_paths("hooklazy");
        let walked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counting = || {
            let walked = walked.clone();
            Ancestors::from_fn(move || {
                walked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                vec![]
            })
        };
        let mut cases = Vec::new();
        let mut env = ring_tab(&paths);
        env.herdr_env = None;
        cases.push((env, input("s1", "startup")));
        let mut env = ring_tab(&paths);
        env.herdr_socket = Some(PathBuf::from("/elsewhere/herdr.sock"));
        cases.push((env, input("s1", "startup")));
        cases.push((
            ring_tab(&paths),
            r#"{"session_id":"s1","agent_id":"a1"}"#.to_string(),
        ));
        let mut env = ring_tab(&paths);
        env.entrypoint = Some("sdk-cli".into());
        cases.push((env, input("s1", "startup")));
        for (mut env, text) in cases {
            env.ancestors = counting();
            assert_eq!(start(&text, &env, &paths), None);
        }
        assert_eq!(walked.load(std::sync::atomic::Ordering::SeqCst), 0);
        // When every cheap check passes, it is consulted.
        let mut env = ring_tab(&paths);
        env.ancestors = counting();
        assert!(start(&input("s1", "startup"), &env, &paths).is_some());
        assert_eq!(walked.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn start_survives_garbage_input() {
        let paths = test_paths("hookgarbage");
        for text in ["not json", "{}", "", "[1]", r#"{"session_id":5}"#] {
            assert_eq!(start(text, &ring_tab(&paths), &paths), None, "{text}");
        }
        assert!(!paths.contract_dir.exists());
    }

    #[test]
    fn resume_clear_and_compact_also_get_the_contract() {
        let paths = test_paths("hooksources");
        for source in ["resume", "clear", "compact"] {
            let out = start(&input("s1", source), &ring_tab(&paths), &paths).unwrap();
            let json: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(
                json["hookSpecificOutput"]["additionalContext"], CONTRACT,
                "{source}"
            );
        }
    }

    #[test]
    fn session_ids_cannot_escape_the_marker_folder() {
        let paths = test_paths("hookescape");
        for id in ["../../x", "a/b", "", "a.b", &"a".repeat(129)] {
            assert_eq!(
                start(&input(id, "startup"), &ring_tab(&paths), &paths),
                None,
                "{id}"
            );
        }
        assert!(!paths.config_dir.join("x").exists());
        assert!(!paths.contract_dir.exists());
        assert!(start(
            &input(&"a".repeat(128), "startup"),
            &ring_tab(&paths),
            &paths
        )
        .is_some());
    }

    #[test]
    fn a_marker_that_cannot_be_written_still_returns_the_contract() {
        let paths = test_paths("hooknowrite");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        // A file where the folder should be.
        std::fs::write(&paths.contract_dir, "x").unwrap();
        assert!(start(&input("s1", "startup"), &ring_tab(&paths), &paths).is_some());
    }

    #[test]
    fn socket_paths_compare_by_canonical_form_when_both_exist() {
        let paths = test_paths("hookcanon");
        std::fs::create_dir_all(paths.socket.parent().unwrap()).unwrap();
        std::fs::write(&paths.socket, "").unwrap();
        let mut env = ring_tab(&paths);
        let dotted = paths.socket.parent().unwrap().join(".").join("herdr.sock");
        env.herdr_socket = Some(dotted);
        assert!(start(&input("s1", "startup"), &env, &paths).is_some());
    }

    fn stop_input(session: &str, message: Option<&str>, active: bool) -> String {
        let mut value = serde_json::json!({
            "session_id": session,
            "hook_event_name": "Stop",
            "transcript_path": "/t/x.jsonl",
            "stop_hook_active": active,
        });
        if let Some(message) = message {
            value["last_assistant_message"] = message.into();
        }
        value.to_string()
    }

    const FULL_CARD: &str = "Did it.\n\nTask:   Move totals\nResult: Wrote it.\nState:  Done\nYou:    Nothing.\n\n\u{2705} done";

    fn started(tag: &str) -> (Paths, HookEnv) {
        let paths = test_paths(tag);
        let env = ring_tab(&paths);
        start(&input("s1", "startup"), &env, &paths).unwrap();
        (paths, env)
    }

    #[test]
    fn stop_saves_the_card_and_lets_the_turn_end() {
        let (paths, env) = started("stopsave");
        let out = stop(
            &stop_input("s1", Some(FULL_CARD), false),
            &env,
            &paths,
            1234,
        );
        assert_eq!(out, None);
        let saved = load_card(&paths, "s1").unwrap();
        assert_eq!(saved.at, 1234);
        assert_eq!(saved.card, card::parse(FULL_CARD));
        assert_eq!(saved.card.state.as_deref(), Some("Done"));
        assert_eq!(saved.message, FULL_CARD);
        assert_eq!(saved.transcript_path.as_deref(), Some("/t/x.jsonl"));
    }

    #[test]
    fn stop_sends_a_turn_without_a_card_back_once() {
        let (paths, env) = started("stopblock");
        let out = stop(
            &stop_input("s1", Some("just prose"), false),
            &env,
            &paths,
            5,
        )
        .unwrap();
        let json: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(json["decision"], "block");
        assert_eq!(json["reason"], BLOCK_REASON);
        assert_eq!(load_card(&paths, "s1").unwrap().message, "just prose");
    }

    #[test]
    fn stop_never_sends_the_same_turn_back_twice() {
        let (paths, env) = started("stoptwice");
        let text = stop_input("s1", Some("just prose"), true);
        assert_eq!(stop(&text, &env, &paths, 5), None);
        assert!(load_card(&paths, "s1").is_some());
    }

    /// A Stop input for `s1` with a turn that has no card, and `stop_hook_active` set to
    /// `active` (left out when `None`).
    fn stop_input_with(active: Option<serde_json::Value>) -> String {
        let mut value = serde_json::json!({
            "session_id": "s1",
            "hook_event_name": "Stop",
            "last_assistant_message": "just prose",
        });
        if let Some(active) = active {
            value["stop_hook_active"] = active;
        }
        value.to_string()
    }

    #[test]
    fn a_missing_stop_hook_active_field_never_blocks() {
        let (paths, env) = started("stopnofield");
        assert_eq!(stop(&stop_input_with(None), &env, &paths, 5), None);
        assert_eq!(load_card(&paths, "s1").unwrap().message, "just prose");
    }

    #[test]
    fn a_non_boolean_stop_hook_active_never_blocks() {
        let (paths, env) = started("stopnotbool");
        for active in [serde_json::json!("no"), serde_json::Value::Null] {
            assert_eq!(
                stop(&stop_input_with(Some(active.clone())), &env, &paths, 5),
                None,
                "{active}"
            );
        }
        // Only an explicit false lets the hook send the turn back.
        let out = stop(
            &stop_input_with(Some(serde_json::json!(false))),
            &env,
            &paths,
            5,
        );
        assert!(out.is_some());
    }

    #[test]
    fn sessions_without_the_marker_are_never_sent_back() {
        let paths = test_paths("stopnomarker");
        let env = ring_tab(&paths);
        let text = stop_input("s2", Some("just prose"), false);
        assert_eq!(stop(&text, &env, &paths, 5), None);
        assert_eq!(load_card(&paths, "s2").unwrap().message, "just prose");
    }

    #[test]
    fn stop_outside_ring_does_nothing() {
        let (paths, env) = started("stopoutside");
        let text = stop_input("s1", Some("just prose"), false);
        let mut outside = env.clone();
        outside.herdr_env = None;
        let mut headless = env.clone();
        headless.ancestors = Ancestors::fixed(&["claude -p x"]);
        let sub = r#"{"session_id":"s1","agent_id":"a1","last_assistant_message":"x"}"#;
        assert_eq!(stop(&text, &outside, &paths, 5), None);
        assert_eq!(stop(&text, &headless, &paths, 5), None);
        assert_eq!(stop(sub, &env, &paths, 5), None);
        assert!(load_card(&paths, "s1").is_none());
        assert!(!paths.cards_dir.exists());
    }

    #[test]
    fn stop_survives_garbage_and_missing_fields() {
        let (paths, env) = started("stopgarbage");
        for text in ["not json", "{}", "", "[1]", r#"{"session_id":5}"#] {
            assert_eq!(stop(text, &env, &paths, 5), None, "{text}");
        }
        assert_eq!(stop(&stop_input("s1", None, false), &env, &paths, 5), None);
        assert!(load_card(&paths, "s1").is_none());
        assert!(!paths.cards_dir.exists());
        assert!(load_card(&paths, "../x").is_none());
    }

    #[test]
    fn a_long_message_is_cut_but_the_card_is_parsed_first() {
        let (paths, env) = started("stoplong");
        let message = format!("{}\n{FULL_CARD}", "\u{e9}".repeat(20_000));
        assert_eq!(
            stop(&stop_input("s1", Some(&message), false), &env, &paths, 5),
            None
        );
        let saved = load_card(&paths, "s1").unwrap();
        assert_eq!(saved.message.chars().count(), 4_000);
        let skip = message.chars().count() - 4_000;
        assert_eq!(
            saved.message,
            message.chars().skip(skip).collect::<String>()
        );
        assert_eq!(saved.card, card::parse(&message));
        assert_eq!(saved.card.task.as_deref(), Some("Move totals"));
    }

    #[test]
    fn the_card_file_is_replaced_atomically() {
        let (paths, env) = started("stopatomic");
        stop(&stop_input("s1", Some(FULL_CARD), false), &env, &paths, 1);
        stop(
            &stop_input("s1", Some("State: Working"), false),
            &env,
            &paths,
            2,
        );
        let names: Vec<_> = std::fs::read_dir(&paths.cards_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["s1.json".to_string()]);
        assert_eq!(load_card(&paths, "s1").unwrap().at, 2);
    }
}

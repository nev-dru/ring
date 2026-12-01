//! Whether a conversation is live, and where. One rule, used by search, by Enter and by start:
//!
//! 1. open in this Ring session (one of its agents has the conversation id);
//! 2. else open elsewhere (`claude agents --json` lists it);
//! 3. else closed.
//!
//! When the outside check fails, a conversation not open in Ring is `Unknown`, and whoever
//! acts on it asks first.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    InRing,
    Elsewhere,
    Closed,
    /// The outside check failed.
    Unknown,
}

/// How long the outside check may take.
const LIMIT: Duration = Duration::from_secs(3);

/// Each live conversation's id and folder from `claude agents --json`, or `None` when the
/// output cannot be read.
pub fn parse_folders(json: &str) -> Option<BTreeMap<String, String>> {
    let parsed: Value = serde_json::from_str(json).ok()?;
    Some(
        parsed
            .as_array()?
            .iter()
            .filter_map(|session| {
                let id = session["sessionId"].as_str().filter(|id| !id.is_empty())?;
                let folder = session["cwd"].as_str().unwrap_or("");
                Some((id.to_string(), folder.to_string()))
            })
            .collect(),
    )
}

/// The conversation ids that `claude agents --json` reports, or `None` when the output cannot
/// be read.
pub fn parse_agents(json: &str) -> Option<HashSet<String>> {
    parse_folders(json).map(|folders| folders.into_keys().collect())
}

/// The conversation ids herdr saved in its layout (`session.json`): the ones it resumes when
/// it starts. Found wherever they are in the file, so the layout's shape does not matter.
pub fn saved_sessions(layout_json: &str) -> BTreeSet<String> {
    fn walk(value: &Value, found: &mut BTreeSet<String>) {
        match value {
            Value::Object(fields) => {
                if let Some(id) = fields
                    .get("agent_session")
                    .and_then(|session| session["value"].as_str())
                    .filter(|id| !id.is_empty())
                {
                    found.insert(id.to_string());
                }
                fields.values().for_each(|inner| walk(inner, found));
            }
            Value::Array(items) => items.iter().for_each(|inner| walk(inner, found)),
            _ => {}
        }
    }
    let mut found = BTreeSet::new();
    if let Ok(layout) = serde_json::from_str::<Value>(layout_json) {
        walk(&layout, &mut found);
    }
    found
}

/// Run `<claude> agents --json` and parse it. `None` on any failure, and after `LIMIT`.
pub fn outside_sessions(claude: &Path) -> Option<HashSet<String>> {
    outside_folders(claude).map(|folders| folders.into_keys().collect())
}

/// The same, with each conversation's folder.
pub fn outside_folders(claude: &Path) -> Option<BTreeMap<String, String>> {
    let mut child = Command::new(claude)
        .args(["agents", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Read on another thread: a program that hangs, or leaves a child holding the pipe, must
    // not hold this one.
    let mut stdout = child.stdout.take()?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        let _ = send.send(text);
    });
    let deadline = Instant::now() + LIMIT;
    let text = receive.recv_timeout(LIMIT).ok();
    let finished = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    text.filter(|_| finished)
        .and_then(|text| parse_folders(&text))
}

/// The precedence at the top of this file.
pub fn state(id: &str, in_ring: &HashSet<String>, outside: Option<&HashSet<String>>) -> Live {
    if in_ring.contains(id) {
        return Live::InRing;
    }
    match outside {
        None => Live::Unknown,
        Some(listed) if listed.contains(id) => Live::Elsewhere,
        Some(_) => Live::Closed,
    }
}

/// The label a search row carries.
pub fn label(live: Live) -> &'static str {
    match live {
        Live::InRing => "open",
        Live::Elsewhere => "open elsewhere",
        Live::Closed => "chat",
        Live::Unknown => "chat?",
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::testing::{script, temp_dir};

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn parse_reads_session_ids() {
        let json = r#"[{"pid":1,"sessionId":"a","kind":"interactive"},
            {"sessionId":"b","kind":"background"},{"pid":3},{"sessionId":""}]"#;
        assert_eq!(parse_agents(json), Some(set(&["a", "b"])));
    }

    #[test]
    fn unreadable_output_is_none() {
        for bad in ["", "not json", "{}"] {
            assert_eq!(parse_agents(bad), None, "{bad:?}");
        }
        assert_eq!(parse_agents("[]"), Some(set(&[])));
    }

    #[test]
    fn open_in_ring_wins_over_elsewhere() {
        assert_eq!(state("a", &set(&["a"]), Some(&set(&["a"]))), Live::InRing);
    }

    #[test]
    fn listed_outside_only_is_elsewhere() {
        assert_eq!(state("a", &set(&[]), Some(&set(&["a"]))), Live::Elsewhere);
    }

    #[test]
    fn in_neither_is_closed() {
        assert_eq!(state("a", &set(&["b"]), Some(&set(&["c"]))), Live::Closed);
    }

    #[test]
    fn a_failed_outside_check_is_unknown_unless_open_in_ring() {
        assert_eq!(state("a", &set(&["a"]), None), Live::InRing);
        assert_eq!(state("b", &set(&["a"]), None), Live::Unknown);
    }

    #[test]
    fn labels_match_the_table() {
        let labels = [Live::InRing, Live::Elsewhere, Live::Closed, Live::Unknown].map(label);
        assert_eq!(labels, ["open", "open elsewhere", "chat", "chat?"]);
    }

    #[test]
    fn folders_come_with_the_ids() {
        let json = r#"[{"sessionId":"a","cwd":"/r/x"},{"sessionId":"b"}]"#;
        let folders = parse_folders(json).unwrap();
        assert_eq!(folders["a"], "/r/x");
        assert_eq!(folders["b"], "");
    }

    #[test]
    fn saved_sessions_are_found_wherever_they_are() {
        let layout = r#"{"version":1,"workspaces":[{"tabs":[{"panes":{
            "1":{"agent_session":{"agent":"claude","kind":"id","value":"c1"}},
            "2":{"cwd":"/x"},
            "3":{"agent_session":{"value":""}}}},
            {"panes":{"1":{"agent_session":{"value":"c2"}}}}]}]}"#;
        let found: Vec<String> = saved_sessions(layout).into_iter().collect();
        assert_eq!(found, ["c1", "c2"]);
        assert!(saved_sessions("not json").is_empty());
        assert!(saved_sessions("{}").is_empty());
    }

    #[test]
    fn a_missing_claude_program_is_none() {
        assert_eq!(outside_sessions(Path::new("/nonexistent/claude")), None);
    }

    #[test]
    fn a_working_claude_program_is_read() {
        let dir = temp_dir("live-ok");
        let claude = script(
            &dir,
            "claude",
            r#"[ "$1 $2" = "agents --json" ] && echo '[{"sessionId":"a"}]'"#,
        );
        assert_eq!(outside_sessions(&claude), Some(set(&["a"])));
        let failing = script(&dir, "failing", r#"echo '[{"sessionId":"a"}]'; exit 3"#);
        assert_eq!(outside_sessions(&failing), None);
    }

    #[test]
    fn a_slow_claude_program_is_given_up_on() {
        let claude = script(&temp_dir("live-slow"), "claude", "sleep 10");
        let started = Instant::now();
        assert_eq!(outside_sessions(&claude), None);
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}

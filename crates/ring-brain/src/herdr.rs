//! Talking to herdr over its API socket.
//!
//! The protocol is one JSON object per line: send `{"id", "method", "params"}`, read one line
//! back holding either `result` or `error`. One connection per request.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::engine::{Command, Target};
use crate::model::{AgentObs, Lane, Observation, SpaceObs, Status, Tokens};

/// The source name Ring's metadata reports carry.
pub const SOURCE: &str = "ring";

#[derive(Debug, PartialEq, Eq)]
pub enum HerdrError {
    /// No herdr is listening for this session.
    NotRunning,
    /// herdr answered, but not with something usable.
    Protocol(String),
}

pub struct Herdr {
    socket: PathBuf,
}

/// One open pane, with the names Find shows for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPane {
    pub pane_id: String,
    pub workspace_id: String,
    pub tab_id: String,
    /// The workspace's label.
    pub space: String,
    /// The tab's label.
    pub tab: String,
    /// Where the pane is working now, falling back to where it started.
    pub cwd: String,
    pub title: String,
    pub agent: Option<String>,
    pub status: Option<String>,
    pub conversation: Option<String>,
}

impl Herdr {
    pub fn new(socket: PathBuf) -> Self {
        Herdr { socket }
    }

    /// Read the agents and spaces herdr has right now. `first_seen` is left false on every
    /// row; the daemon knows which rows it has met before.
    pub fn observe(&self) -> Result<Observation, HerdrError> {
        let agents = self.request("agent.list", json!({}))?;
        let spaces = self.request("workspace.list", json!({}))?;
        // Panes that are not agents count too: they are how a restart is noticed when no
        // agent is running. A herdr that cannot list panes still works without them.
        let panes = self.request("pane.list", json!({})).unwrap_or(Value::Null);
        let terminals = panes["panes"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(list(&agents, "agents")?)
            .filter_map(|pane| {
                Some((
                    pane["pane_id"].as_str()?.to_string(),
                    pane["terminal_id"].as_str()?.to_string(),
                ))
            })
            .collect();
        Ok(Observation {
            terminals,
            agents: list(&agents, "agents")?.iter().filter_map(agent).collect(),
            spaces: list(&spaces, "workspaces")?
                .iter()
                .filter_map(space)
                .collect(),
        })
    }

    /// Send one token change.
    pub fn apply(&self, command: &Command) -> Result<(), HerdrError> {
        let (method, id_field, id) = match &command.target {
            Target::Pane(pane_id) => ("pane.report_metadata", "pane_id", pane_id),
            Target::Space(workspace_id) => {
                ("workspace.report_metadata", "workspace_id", workspace_id)
            }
        };
        self.request(
            method,
            json!({id_field: id, "source": SOURCE, "tokens": command.tokens}),
        )
        .map(|_| ())
    }

    pub fn focus_pane(&self, pane_id: &str) -> Result<(), HerdrError> {
        self.request("agent.focus", json!({"target": pane_id}))
            .map(|_| ())
    }

    /// Close one pane. Its conversation stays in Claude's transcripts.
    pub fn close_pane(&self, pane_id: &str) -> Result<(), HerdrError> {
        self.request("pane.close", json!({"pane_id": pane_id}))
            .map(|_| ())
    }

    /// Whether a herdr is listening for this session.
    pub fn is_running(&self) -> bool {
        UnixStream::connect(&self.socket).is_ok()
    }

    /// Focus any pane, agent or not, switching to its space and tab.
    pub fn focus_any_pane(&self, pane_id: &str) -> Result<(), HerdrError> {
        self.request("pane.focus", json!({"pane_id": pane_id}))
            .map(|_| ())
    }

    /// A new focused tab in `cwd`; returns its first pane's id.
    pub fn create_tab(&self, cwd: &Path, label: &str) -> Result<String, HerdrError> {
        let reply = self.request(
            "tab.create",
            json!({"cwd": cwd.to_string_lossy(), "focus": true, "label": label}),
        )?;
        reply["root_pane"]["pane_id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| HerdrError::Protocol("tab.create: the reply names no pane".to_string()))
    }

    /// Type `command` into the pane and press Enter.
    pub fn run_in_pane(&self, pane_id: &str, command: &str) -> Result<(), HerdrError> {
        self.request(
            "pane.send_input",
            json!({"pane_id": pane_id, "text": command, "keys": ["Enter"]}),
        )
        .map(|_| ())
    }

    /// Every pane, in herdr's own order: workspaces as `workspace.list` gives them, then tabs
    /// as `tab.list` gives them, then panes as `pane.list` gives them.
    pub fn open_panes(&self) -> Result<Vec<OpenPane>, HerdrError> {
        let spaces = self.request("workspace.list", json!({}))?;
        let tabs = self.request("tab.list", json!({}))?;
        let panes = self.request("pane.list", json!({}))?;
        let spaces = labels(list(&spaces, "workspaces")?, "workspace_id");
        let tabs = labels(list(&tabs, "tabs")?, "tab_id");
        let mut open: Vec<((usize, usize), OpenPane)> = list(&panes, "panes")?
            .iter()
            .filter_map(|pane| {
                let (space_at, space) = named(&spaces, text(pane, "workspace_id"));
                let (tab_at, tab) = named(&tabs, text(pane, "tab_id"));
                Some(((space_at, tab_at), open_pane(pane, space, tab)?))
            })
            .collect();
        open.sort_by_key(|(place, _)| *place);
        Ok(open.into_iter().map(|(_, pane)| pane).collect())
    }

    /// The last `lines` lines on a pane's screen, as plain text.
    pub fn screen(&self, pane_id: &str, lines: u32) -> Result<String, HerdrError> {
        let reply = self.request(
            "pane.read",
            json!({"pane_id": pane_id, "source": "recent", "lines": lines, "format": "text",
                "strip_ansi": true}),
        )?;
        Ok(text(&reply["read"], "text").to_string())
    }

    /// The last `lines` lines on a pane's screen, with the colour codes herdr holds for them.
    pub fn screen_in_colour(&self, pane_id: &str, lines: u32) -> Result<String, HerdrError> {
        let reply = self.request(
            "pane.read",
            json!({"pane_id": pane_id, "source": "recent", "lines": lines, "format": "ansi",
                "strip_ansi": false}),
        )?;
        Ok(text(&reply["read"], "text").to_string())
    }

    /// One request, one reply. Returns the reply's `result`.
    fn request(&self, method: &str, params: Value) -> Result<Value, HerdrError> {
        let stream = UnixStream::connect(&self.socket).map_err(|_| HerdrError::NotRunning)?;
        let protocol = |error: std::io::Error| HerdrError::Protocol(error.to_string());
        stream.set_read_timeout(Some(TIMEOUT)).map_err(protocol)?;
        stream.set_write_timeout(Some(TIMEOUT)).map_err(protocol)?;
        let request = json!({"id": format!("ring:{method}"), "method": method, "params": params});
        writeln!(&stream, "{request}").map_err(protocol)?;
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .map_err(protocol)?;
        let mut reply: Value = serde_json::from_str(&line)
            .map_err(|error| HerdrError::Protocol(format!("unreadable reply: {error}")))?;
        if let Some(error) = reply.get("error") {
            return Err(HerdrError::Protocol(format!("{method}: {error}")));
        }
        Ok(reply["result"].take())
    }
}

const TIMEOUT: Duration = Duration::from_secs(2);

fn list<'a>(result: &'a Value, field: &str) -> Result<&'a Vec<Value>, HerdrError> {
    result[field]
        .as_array()
        .ok_or_else(|| HerdrError::Protocol(format!("reply has no {field} list")))
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or("")
}

/// The (id, label) of each row, in the order herdr listed them.
fn labels<'a>(rows: &'a [Value], id_field: &str) -> Vec<(&'a str, &'a str)> {
    rows.iter()
        .map(|row| (text(row, id_field), text(row, "label")))
        .collect()
}

/// Where `id` is in `labels`, and its label. An id that is not listed sorts last.
fn named(labels: &[(&str, &str)], id: &str) -> (usize, String) {
    match labels.iter().position(|(listed, _)| *listed == id) {
        Some(at) => (at, labels[at].1.to_string()),
        None => (usize::MAX, String::new()),
    }
}

fn open_pane(pane: &Value, space: String, tab: String) -> Option<OpenPane> {
    let filled = |field: &str| Some(text(pane, field)).filter(|value| !value.is_empty());
    Some(OpenPane {
        pane_id: filled("pane_id")?.to_string(),
        workspace_id: text(pane, "workspace_id").to_string(),
        tab_id: text(pane, "tab_id").to_string(),
        space,
        tab,
        cwd: filled("foreground_cwd")
            .or(filled("cwd"))
            .unwrap_or_default()
            .to_string(),
        title: filled("label")
            .or(filled("title"))
            .or(filled("terminal_title_stripped"))
            .unwrap_or_default()
            .to_string(),
        agent: filled("display_agent")
            .or(filled("agent"))
            .map(str::to_string),
        status: filled("agent_status").map(str::to_string),
        conversation: Some(text(&pane["agent_session"], "value"))
            .filter(|id| !id.is_empty())
            .map(str::to_string),
    })
}

fn tokens(value: &Value) -> Tokens {
    value["tokens"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
        .collect()
}

fn agent(value: &Value) -> Option<AgentObs> {
    let status = Status::parse(value["agent_status"].as_str().unwrap_or(""));
    Some(AgentObs {
        pane_id: value["pane_id"].as_str()?.to_string(),
        workspace_id: value["workspace_id"].as_str().unwrap_or("").to_string(),
        tab_id: value["tab_id"].as_str().unwrap_or("").to_string(),
        conversation: value["agent_session"]["value"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_string),
        status,
        lane: Lane::of(status),
        focused: value["focused"].as_bool().unwrap_or(false),
        tokens: tokens(value),
        first_seen: false,
        agent: value["agent"].as_str().map(str::to_string),
        // Where the agent is working now, falling back to where its tab started.
        cwd: value["foreground_cwd"]
            .as_str()
            .or_else(|| value["cwd"].as_str())
            .filter(|cwd| !cwd.is_empty())
            .map(str::to_string),
        // herdr knows nothing of cards; the daemon reads them.
        card: None,
        last_activity: None,
        unanswered: false,
    })
}

fn space(value: &Value) -> Option<SpaceObs> {
    Some(SpaceObs {
        workspace_id: value["workspace_id"].as_str()?.to_string(),
        label: value["label"].as_str().unwrap_or("").to_string(),
        tokens: tokens(value),
        first_seen: false,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::engine::Target;
    use crate::model::{Lane, Status};
    use crate::testing::{temp_dir, FakeHerdr};

    fn fake(tag: &str) -> (FakeHerdr, Herdr) {
        let socket = temp_dir(tag).join("herdr.sock");
        let fake = FakeHerdr::start(socket.clone());
        fake.agents(json!([]));
        fake.spaces(json!([]));
        (fake, Herdr::new(socket))
    }

    #[test]
    fn observe_parses_agents_and_spaces() {
        let (fake, herdr) = fake("observe");
        fake.agents(json!([{
            "pane_id": "w1:p1", "agent": "claude", "agent_status": "blocked", "focused": true,
            "agent_session": {"agent": "claude", "kind": "id", "source": "herdr:claude", "value": "c1"},
            "tokens": {"ring_group": "demo"}, "workspace_id": "w1", "tab_id": "w1:t1",
            "cwd": "/repo", "foreground_cwd": "/repo/api"
        }]));
        fake.spaces(json!([{"workspace_id": "w1", "label": "api", "focused": true}]));
        let seen = herdr.observe().unwrap();
        assert!(!seen.agents[0].first_seen && !seen.spaces[0].first_seen);
        assert_eq!(seen.agents.len(), 1);
        let agent = &seen.agents[0];
        assert_eq!(agent.pane_id, "w1:p1");
        assert_eq!(agent.conversation.as_deref(), Some("c1"));
        assert_eq!(agent.status, Status::Blocked);
        assert_eq!(agent.lane, Lane::Quick);
        assert!(agent.focused);
        assert_eq!(agent.tokens["ring_group"], "demo");
        assert_eq!(agent.agent.as_deref(), Some("claude"));
        assert_eq!(agent.cwd.as_deref(), Some("/repo/api"));
        assert_eq!(seen.spaces.len(), 1);
        assert_eq!(seen.spaces[0].workspace_id, "w1");
        assert_eq!(seen.spaces[0].label, "api");
        assert!(seen.spaces[0].tokens.is_empty());
    }

    #[test]
    fn an_agent_without_a_session_has_no_conversation() {
        let (fake, herdr) = fake("nosession");
        fake.agents(json!([{"pane_id": "p", "agent_status": "idle", "focused": false}]));
        let seen = herdr.observe().unwrap();
        assert_eq!(seen.agents[0].conversation, None);
        assert_eq!(seen.agents[0].lane, Lane::Review);
    }

    #[test]
    fn unknown_status_strings_become_unknown() {
        let (fake, herdr) = fake("status");
        fake.agents(json!([{"pane_id": "p", "agent_status": "paused"}]));
        assert_eq!(herdr.observe().unwrap().agents[0].status, Status::Unknown);
    }

    #[test]
    fn apply_sends_set_and_clear_in_one_request() {
        let (fake, herdr) = fake("apply");
        herdr
            .apply(&Command {
                target: Target::Pane("w1:p1".into()),
                tokens: BTreeMap::from([
                    ("ring_mark".to_string(), Some("next".to_string())),
                    ("ring_step".to_string(), None),
                ]),
            })
            .unwrap();
        herdr
            .apply(&Command {
                target: Target::Space("w1".into()),
                tokens: BTreeMap::from([("ring_group".to_string(), Some("demo".to_string()))]),
            })
            .unwrap();
        let panes = fake.requests_for("pane.report_metadata");
        assert_eq!(panes.len(), 1);
        assert_eq!(
            panes[0]["params"],
            json!({"pane_id": "w1:p1", "source": "ring", "tokens": {"ring_mark": "next", "ring_step": null}})
        );
        let spaces = fake.requests_for("workspace.report_metadata");
        assert_eq!(
            spaces[0]["params"],
            json!({"workspace_id": "w1", "source": "ring", "tokens": {"ring_group": "demo"}})
        );
    }

    #[test]
    fn focus_pane_asks_herdr_to_focus_the_agent() {
        let (fake, herdr) = fake("focus");
        herdr.focus_pane("w1:p2").unwrap();
        assert_eq!(
            fake.requests_for("agent.focus")[0]["params"],
            json!({"target": "w1:p2"})
        );
    }

    #[test]
    fn no_socket_is_not_running() {
        let herdr = Herdr::new(temp_dir("gone").join("herdr.sock"));
        assert_eq!(herdr.observe().unwrap_err(), HerdrError::NotRunning);
    }

    #[test]
    fn an_error_reply_is_a_protocol_error() {
        let (fake, herdr) = fake("error");
        fake.reply(
            "agent.list",
            json!({"error": {"code": "x", "message": "boom"}}),
        );
        match herdr.observe() {
            Err(HerdrError::Protocol(message)) => assert!(message.contains("boom"), "{message}"),
            other => panic!("expected a protocol error, got {other:?}"),
        }
    }
}

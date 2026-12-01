//! What the brain sees when it looks at herdr.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::card::CardView;

/// An agent's state as herdr reports it. herdr already tells "finished and not yet looked at"
/// (`Done`) apart from "finished and looked at" (`Idle`); the brain relies on that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Idle,
    Working,
    Blocked,
    Done,
    Unknown,
}

impl Status {
    pub fn parse(text: &str) -> Self {
        match text {
            "idle" => Status::Idle,
            "working" => Status::Working,
            "blocked" => Status::Blocked,
            "done" => Status::Done,
            _ => Status::Unknown,
        }
    }
}

/// Which queue lane a waiting conversation is in: quick answers go before reviews.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Lane {
    Quick,
    Review,
    /// Waiting on someone else: not the user's turn.
    Later,
}

impl Lane {
    /// The lane of an agent with no card: only a blocked agent is a quick answer. A card's own
    /// lane, when there is one, wins.
    pub fn of(status: Status) -> Self {
        if status == Status::Blocked {
            Lane::Quick
        } else {
            Lane::Review
        }
    }
}

pub type Tokens = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentObs {
    pub pane_id: String,
    /// The space and tab the pane is in, as herdr names them (empty if herdr did not say).
    pub workspace_id: String,
    pub tab_id: String,
    /// The Claude conversation id, once herdr knows it.
    pub conversation: Option<String>,
    pub status: Status,
    pub lane: Lane,
    pub focused: bool,
    pub tokens: Tokens,
    /// Which agent program this is, as herdr names it (`claude`).
    pub agent: Option<String>,
    /// The folder the agent is working in.
    pub cwd: Option<String>,
    /// True until the daemon has seen this row carry a group token (in this tab, under this
    /// ledger key, since herdr last started). herdr forgets tokens when it restarts and a new
    /// tab starts with none, so on such a row a missing group token means "not put back yet",
    /// never "removed".
    pub first_seen: bool,
    /// What the card saved at the end of the conversation's last turn says. The daemon leaves
    /// it `None` while the agent works: the card describes the turn before.
    pub card: Option<CardView>,
    /// Unix seconds when its transcript last changed; `None` when that is not known. The
    /// daemon fills it in.
    pub last_activity: Option<u64>,
    /// The last thing said in its transcript is Claude asking the user something. The daemon
    /// fills it in.
    pub unanswered: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceObs {
    pub workspace_id: String,
    pub label: String,
    pub tokens: Tokens,
    /// As for agents: not yet seen carrying a group token since herdr last started.
    pub first_seen: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observation {
    pub agents: Vec<AgentObs>,
    pub spaces: Vec<SpaceObs>,
    /// Pane id to terminal id. herdr gives every pane a new terminal id when it restarts, so
    /// a changed id for a known pane means herdr restarted, even between two polls.
    pub terminals: BTreeMap<String, String>,
}

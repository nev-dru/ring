//! Ring's grouping rules for the sidebar.
//!
//! Everything about groups lives here: how a name is cleaned, when two names are the same group,
//! which rows a collapsed group still shows, and the keys under which collapse state is saved.
//! Nothing in this module draws; the two sidebar panels, the mouse code and the menu call it.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::state::RingHeaderHit;
use crate::api::schema::{AgentStatus, Method};

pub(super) const TOKEN_MARK: &str = "ring_mark";
pub(super) const TOKEN_WAIT: &str = "ring_wait";
pub(super) const TOKEN_GROUP: &str = "ring_group";
pub(super) const TOKEN_NOTE: &str = "ring_group_note";
pub(super) const SOURCE: &str = "ring";
/// The reserved word that means "no group" wherever a group name is typed or stored.
pub(super) const UNGROUPED_LABEL: &str = "ungrouped";
/// What the header over rows with no group shows: plain dashes, so it does not read as a
/// group's name.
pub(super) const UNGROUPED_DISPLAY: &str = "---";
pub(super) const NAME_MAX: usize = 40;
pub(super) const NOTE_MAX: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Panel {
    Spaces,
    Agents,
}

impl Panel {
    fn key_prefix(self) -> &'static str {
        match self {
            Panel::Spaces => "ring:",
            Panel::Agents => "ring-agents:",
        }
    }
}

/// Identity of a group. `Named` holds the lowercased name, so names that differ only by letter
/// case are one group. `Named` sorts before `Ungrouped`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum GroupId {
    Named(String),
    Ungrouped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    Current,
    Next,
    Previous,
}

/// One sidebar row, as the grouping rules see it.
pub(super) struct Member<'a> {
    pub tokens: &'a [(String, String)],
    pub status: AgentStatus,
    pub focused: bool,
    /// Index of the member whose group this one follows. A linked worktree child follows its
    /// parent and ignores its own group token.
    pub follows: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Section {
    pub id: GroupId,
    /// The spelling used by the group's first member, or `UNGROUPED_LABEL`.
    pub label: String,
    /// The first non-empty description among the members, on one line.
    pub note: Option<String>,
    /// Indexes into the input, in input order.
    pub members: Vec<usize>,
    /// The members to draw: all of them when open, only focused ones when collapsed.
    pub visible: Vec<usize>,
    pub collapsed: bool,
    /// The most urgent status among the members.
    pub urgent: AgentStatus,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Layout {
    /// False when no member is in a named group; the panel then looks exactly like stock herdr.
    pub show_headers: bool,
    /// Whether the panel has named groups, and whether they are shown: `None` when there are
    /// none, `Some(false)` when the agents panel hides them to show one list.
    pub groups_shown: Option<bool>,
    pub sections: Vec<Section>,
}

/// Value of a metadata token, ignoring empty values. `name` may carry a leading `$`.
pub(super) fn token<'a>(tokens: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let name = name.strip_prefix('$').unwrap_or(name);
    tokens
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.trim().is_empty())
}

fn squeeze(input: &str, max_chars: usize) -> Option<String> {
    let squeezed = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = squeezed.chars().take(max_chars).collect();
    let capped = capped.trim_end().to_string();
    (!capped.is_empty()).then_some(capped)
}

/// A group name as typed by a person: trimmed, inner whitespace squeezed, capped. `None` when it
/// is empty or the reserved word for "no group".
pub(super) fn normalize_name(input: &str) -> Option<String> {
    squeeze(input, NAME_MAX).filter(|name| !name.eq_ignore_ascii_case(UNGROUPED_LABEL))
}

/// A group description: one line, capped. `None` when empty.
pub(super) fn normalize_note(input: &str) -> Option<String> {
    squeeze(input, NOTE_MAX)
}

pub(super) fn group_id(name: Option<&str>) -> GroupId {
    match name.and_then(normalize_name) {
        Some(name) => GroupId::Named(name.to_lowercase()),
        None => GroupId::Ungrouped,
    }
}

pub(super) fn mark(tokens: &[(String, String)]) -> Option<Mark> {
    match token(tokens, TOKEN_MARK)? {
        "cur" => Some(Mark::Current),
        "next" => Some(Mark::Next),
        "prev" => Some(Mark::Previous),
        _ => None,
    }
}

/// Key under which a group's collapsed state is saved in client preferences.
pub(super) fn collapse_key(panel: Panel, id: &GroupId) -> String {
    let name = match id {
        GroupId::Named(name) => name.as_str(),
        GroupId::Ungrouped => UNGROUPED_LABEL,
    };
    format!("{}{name}", panel.key_prefix())
}

/// The group name a member belongs to, following its leader when it has one.
fn member_group<'a>(members: &'a [Member<'a>], index: usize) -> Option<&'a str> {
    let owner = members[index]
        .follows
        .filter(|leader| *leader < members.len())
        .unwrap_or(index);
    token(members[owner].tokens, TOKEN_GROUP)
}

fn more_urgent(a: AgentStatus, b: AgentStatus) -> AgentStatus {
    if super::status_priority(b) > super::status_priority(a) {
        b
    } else {
        a
    }
}

/// In the collapsed set when the agents panel hides its groups and shows one list. It is not a
/// group's key, so folding or unfolding every group leaves it alone.
pub(super) const AGENTS_FLAT_KEY: &str = "ring-flat:agents";

/// Arrange members into sections: named groups by name, then the ungrouped rest. The agents
/// panel with its groups hidden gets one section with every member, in the order given.
pub(super) fn layout(panel: Panel, members: &[Member<'_>], collapsed: &HashSet<String>) -> Layout {
    let mut sections = BTreeMap::<GroupId, Section>::new();
    for (index, member) in members.iter().enumerate() {
        let name = member_group(members, index).and_then(normalize_name);
        let id = group_id(name.as_deref());
        let section = sections.entry(id.clone()).or_insert_with(|| Section {
            id,
            label: name.unwrap_or_else(|| UNGROUPED_DISPLAY.to_string()),
            note: None,
            members: Vec::new(),
            visible: Vec::new(),
            collapsed: false,
            urgent: AgentStatus::Unknown,
        });
        section.members.push(index);
        section.urgent = more_urgent(section.urgent, member.status);
        if section.note.is_none() && section.id != GroupId::Ungrouped {
            section.note = token(member.tokens, TOKEN_NOTE).and_then(normalize_note);
        }
    }

    let named = sections.keys().any(|id| matches!(id, GroupId::Named(_)));
    let flat = named && panel == Panel::Agents && collapsed.contains(AGENTS_FLAT_KEY);
    if flat {
        let urgent = members.iter().fold(AgentStatus::Unknown, |urgent, member| {
            more_urgent(urgent, member.status)
        });
        sections = BTreeMap::from([(
            GroupId::Ungrouped,
            Section {
                id: GroupId::Ungrouped,
                label: UNGROUPED_DISPLAY.to_string(),
                note: None,
                members: (0..members.len()).collect(),
                visible: Vec::new(),
                collapsed: false,
                urgent,
            },
        )]);
    }
    let show_headers = named && !flat;
    let mut sections: Vec<Section> = sections.into_values().collect();
    for section in &mut sections {
        section.collapsed = show_headers && collapsed.contains(&collapse_key(panel, &section.id));
        section.visible = if section.collapsed {
            section
                .members
                .iter()
                .copied()
                .filter(|index| members[*index].focused)
                .collect()
        } else {
            section.members.clone()
        };
    }
    if sections.is_empty() {
        sections.push(Section {
            id: GroupId::Ungrouped,
            label: UNGROUPED_DISPLAY.to_string(),
            note: None,
            members: Vec::new(),
            visible: Vec::new(),
            collapsed: false,
            urgent: AgentStatus::Unknown,
        });
    }
    Layout {
        show_headers,
        groups_shown: named.then_some(!flat),
        sections,
    }
}

/// A sidebar row that can be put in a group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Workspace(String),
    Pane(String),
}

/// The request that puts `target` in `group` (`None` takes it out) and gives it the group's
/// description, so the description travels with the group and not with one row.
pub(super) fn group_request(target: &Target, group: Option<&str>, note: Option<&str>) -> Method {
    let group = group.and_then(normalize_name);
    // A row with no group carries no description.
    let note = group.as_ref().and_then(|_| note.and_then(normalize_note));
    report(
        target,
        HashMap::from([
            (TOKEN_GROUP.to_string(), group),
            (TOKEN_NOTE.to_string(), note),
        ]),
    )
}

/// The request that sets (`Some`) or clears (`None`) Ring's tokens on a row.
pub(super) fn report(target: &Target, tokens: HashMap<String, Option<String>>) -> Method {
    match target {
        Target::Workspace(workspace_id) => {
            Method::WorkspaceReportMetadata(crate::api::schema::WorkspaceReportMetadataParams {
                workspace_id: workspace_id.clone(),
                source: SOURCE.to_string(),
                tokens,
                seq: None,
                ttl_ms: None,
            })
        }
        Target::Pane(pane_id) => {
            Method::PaneReportMetadata(crate::api::schema::PaneReportMetadataParams {
                pane_id: pane_id.clone(),
                source: SOURCE.to_string(),
                agent: None,
                applies_to_source: None,
                title: None,
                display_agent: None,
                state_labels: HashMap::new(),
                tokens,
                clear_title: false,
                clear_display_agent: false,
                clear_state_labels: false,
                seq: None,
                ttl_ms: None,
            })
        }
    }
}

/// The group a sidebar row belongs to: the last header of that panel at or above `row`.
pub(super) fn header_at_or_above(
    hits: &[RingHeaderHit],
    panel: Panel,
    row: u16,
) -> Option<&RingHeaderHit> {
    hits.iter()
        .filter(|hit| hit.panel == panel && hit.area.y <= row)
        .max_by_key(|hit| hit.area.y)
}

/// Split the group editor's one line, `name | description`, into its two parts. `None` when the
/// name is empty or reserved, in which case the editor changes nothing.
pub(super) fn parse_group_editor_line(input: &str) -> Option<(String, Option<String>)> {
    let (name, note) = match input.split_once('|') {
        Some((name, note)) => (name, Some(note)),
        None => (input, None),
    };
    Some((normalize_name(name)?, note.and_then(normalize_note)))
}

/// The text the group editor opens with for an existing group.
pub(super) fn group_editor_line(name: &str, note: Option<&str>) -> String {
    match note {
        Some(note) => format!("{name} | {note}"),
        None => name.to_string(),
    }
}

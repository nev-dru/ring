//! The brain's rules, as one pure function.
//!
//! `step` takes what the brain remembers (the ledger), what herdr shows right now (an
//! observation) and the time. It updates the ledger and returns the token changes to send to
//! herdr. It reads no clock, touches no file and talks to nobody, so every rule here is tested
//! with plain values.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::ledger::{group_key, normalize_name, normalize_note, Conversation, GroupEntry, Ledger};
use crate::model::{AgentObs, Lane, Observation, Status};
use crate::tags::{self, TOKEN_TAGS};

pub const TOKEN_MARK: &str = "ring_mark";
pub const TOKEN_WAIT: &str = "ring_wait";
pub const TOKEN_STEP: &str = "ring_step";
pub const TOKEN_SKIP: &str = "ring_skip";
/// Set on the session the user was in before. The sidebar shows one mark per row, and "next"
/// wins over "previous" there, so `ring last` reads this token instead of the mark.
pub const TOKEN_PREV: &str = "ring_prev";
/// The agent's folder with an icon for the agent program, for the sidebar's second line.
pub const TOKEN_DIR: &str = "ring_dir";
pub const TOKEN_GROUP: &str = "ring_group";
/// On a pane: its rank in today's sweep batch, "1" upward.
pub const TOKEN_SWEEP: &str = "ring_sweep";
/// Set on a pane by `ring sweep` when the user has dealt with it; the daemon consumes it.
pub const TOKEN_SWEPT: &str = "ring_swept";
/// On the first space: what the sidebar's hint row should announce, such as "3 to sweep".
pub const TOKEN_NOTICE: &str = "ring_notice";
/// How many conversations the sweep offers in one day.
pub const SWEEP_BATCH: usize = 5;
/// How long a conversation must be untouched before the sweep offers it.
pub const SWEEP_AFTER_SECS: u64 = 86_400;
/// How many days a swept conversation is left alone.
pub const SWEEP_REST_DAYS: i64 = 7;
pub const TOKEN_NOTE: &str = "ring_group_note";
pub const STEP_QUICK: &str = "Needs your answer";
pub const STEP_REVIEW: &str = "Finished · waiting on you";

/// The time, handed in so the rules never read a clock themselves.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    /// Unix seconds.
    pub now: u64,
    /// The local calendar day, as a number that changes at local midnight.
    pub day: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target {
    Pane(String),
    Space(String),
}

/// One metadata change to send to herdr: `Some` sets a token, `None` clears it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub target: Target,
    pub tokens: BTreeMap<String, Option<String>>,
}

/// Something worth remembering for the statistics: a conversation started waiting, was
/// answered, or was skipped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Event {
    pub at: u64,
    pub kind: &'static str,
    pub conversation: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StepOutput {
    pub commands: Vec<Command>,
    pub events: Vec<Event>,
}

/// The ledger key for an agent: its conversation id, or `pane:<pane id>` until that is known.
pub fn key_of(agent: &AgentObs) -> String {
    match &agent.conversation {
        Some(conversation) => conversation.clone(),
        None => format!("pane:{}", agent.pane_id),
    }
}

/// Apply every rule to one observation.
pub fn step(ledger: &mut Ledger, obs: &Observation, clock: Clock) -> StepOutput {
    let mut events = Vec::new();
    let keys: Vec<String> = obs
        .agents
        .iter()
        .map(|agent| adopt_key(ledger, agent))
        .collect();
    // A record kept under a tab's id belongs to that tab only. Once the tab is gone it is
    // dropped, so a later tab that reuses the id does not inherit it.
    ledger
        .conversations
        .retain(|key, _| !key.starts_with("pane:") || keys.contains(key));
    // One conversation open in two tabs is tracked once, by its first tab, so the two tabs'
    // statuses cannot flip it back and forth.
    let mut tracked = std::collections::BTreeSet::new();
    for (agent, key) in obs.agents.iter().zip(&keys) {
        if tracked.insert(key) {
            track_status(ledger, agent, key, clock, &mut events);
        }
    }
    track_presence(ledger, obs, &keys, clock, &mut events);
    track_focus(ledger, obs, &keys, clock, &mut events);
    apply_skips(ledger, obs, &keys, clock, &mut events);
    apply_swept(ledger, obs, &keys, clock, &mut events);
    let next = candidates(ledger, obs, &keys, clock).into_iter().next();
    let batch = sweep_batch(ledger, obs, &keys, clock);

    // Group changes and queue changes for one row travel in one command.
    let mut changes = reconcile_groups(ledger, obs, &keys);
    for (target, row) in reconcile_tags(ledger, obs, &keys) {
        changes.entry(target).or_default().extend(row);
    }
    for (index, (agent, key)) in obs.agents.iter().zip(&keys).enumerate() {
        let mut wanted = wanted_tokens(ledger, agent, key, next == Some(index));
        wanted.insert(TOKEN_DIR, folder_line(agent));
        let rank = batch.iter().position(|member| *member == index);
        wanted.insert(TOKEN_SWEEP, rank.map(|rank| (rank + 1).to_string()));
        // A swept request is consumed the moment it is seen.
        wanted.insert(TOKEN_SWEPT, None);
        let queue = diff_tokens(&agent.tokens, &wanted);
        if !queue.is_empty() {
            changes
                .entry(Target::Pane(agent.pane_id.clone()))
                .or_default()
                .extend(queue);
        }
    }
    // The notice sits on the first space only; the sidebar draws it in its hint row.
    for (index, space) in obs.spaces.iter().enumerate() {
        let said = (index == 0 && !batch.is_empty()).then(|| format!("{} to sweep", batch.len()));
        // A swept mark left on a space is consumed the moment it is seen.
        let wanted = BTreeMap::from([(TOKEN_NOTICE, said), (TOKEN_SWEPT, None)]);
        let notice = diff_tokens(&space.tokens, &wanted);
        if !notice.is_empty() {
            changes
                .entry(Target::Space(space.workspace_id.clone()))
                .or_default()
                .extend(notice);
        }
    }
    let commands = changes
        .into_iter()
        .map(|(target, tokens)| Command { target, tokens })
        .collect();
    StepOutput { commands, events }
}

type Changes = BTreeMap<Target, BTreeMap<String, Option<String>>>;

/// The part of a ledger record that says which group a row is in.
struct Membership<'a> {
    group: &'a mut Option<String>,
    note: &'a mut Option<String>,
}

/// What a row shows right now, read from its tokens.
struct Shown {
    group: Option<String>,
    note: Option<String>,
}

impl Shown {
    fn of(tokens: &crate::model::Tokens) -> Self {
        Shown {
            group: tokens
                .get(TOKEN_GROUP)
                .and_then(|name| normalize_name(name)),
            note: tokens.get(TOKEN_NOTE).and_then(|note| normalize_note(note)),
        }
    }
}

/// Keep groups in step between the sidebar and the ledger.
///
/// The sidebar is where groups are edited, so a token that changed is an edit to learn. The
/// one exception is a row seen for the first time: herdr forgets tokens when it restarts, so a
/// missing token there means "put it back", never "it was removed".
fn reconcile_groups(ledger: &mut Ledger, obs: &Observation, keys: &[String]) -> Changes {
    let mut changes = Changes::new();
    let Ledger {
        conversations,
        spaces,
        groups,
        ..
    } = ledger;

    // First learn every description edit, so that one step is enough to bring all the other
    // members of an edited group into line.
    {
        for space in obs.spaces.iter().filter(|space| !space.first_seen) {
            if let Some(entry) = spaces.get_mut(&space.workspace_id) {
                learn_edit(
                    groups,
                    &entry.group,
                    &mut entry.note,
                    &Shown::of(&space.tokens),
                );
            }
        }
        for (agent, key) in obs.agents.iter().zip(keys) {
            if agent.first_seen {
                continue;
            }
            if let Some(entry) = conversations.get_mut(key) {
                learn_edit(
                    groups,
                    &entry.group,
                    &mut entry.note,
                    &Shown::of(&agent.tokens),
                );
            }
        }
    }

    for space in &obs.spaces {
        let entry = spaces.entry(space.workspace_id.clone()).or_default();
        // Workspace ids can be reused after a close: only a space that still carries the
        // label we remember is the one that was grouped.
        // A record with no label came from the interim ledger and is trusted as it is.
        if space.first_seen && !entry.label.is_empty() && entry.label != space.label {
            entry.group = None;
            entry.note = None;
            entry.tags = None;
        }
        entry.label = space.label.clone();
        let member = Membership {
            group: &mut entry.group,
            note: &mut entry.note,
        };
        let row = reconcile_row(groups, member, &Shown::of(&space.tokens), space.first_seen);
        if !row.is_empty() {
            changes.insert(Target::Space(space.workspace_id.clone()), row);
        }
    }
    for (agent, key) in obs.agents.iter().zip(keys) {
        let entry = conversations.entry(key.clone()).or_default();
        let member = Membership {
            group: &mut entry.group,
            note: &mut entry.note,
        };
        let row = reconcile_row(groups, member, &Shown::of(&agent.tokens), agent.first_seen);
        if !row.is_empty() {
            changes.insert(Target::Pane(agent.pane_id.clone()), row);
        }
    }

    // A group nobody belongs to any more is forgotten. Rows whose tab is closed still count.
    let used: std::collections::BTreeSet<String> = conversations
        .values()
        .filter_map(|entry| entry.group.as_deref())
        .chain(spaces.values().filter_map(|entry| entry.group.as_deref()))
        .map(group_key)
        .collect();
    groups.retain(|key, _| used.contains(key));
    changes
}

/// Keep tags in step between the sidebar and the ledger, as groups are.
///
/// A row's token that differs from what the row last showed is an edit: its names are the
/// row's tags now, and a colour in it that the row did not show before was picked by the user
/// and becomes that tag's colour everywhere. A row seen for the first time is different, for
/// herdr forgets tokens when it restarts: no token there means "put the tags back", and a
/// colour there is never a pick, though it is kept for a tag that has no colour yet.
fn reconcile_tags(ledger: &mut Ledger, obs: &Observation, keys: &[String]) -> Changes {
    let Ledger {
        conversations,
        spaces,
        tag_colours,
        ..
    } = ledger;
    // The tags some row carries now, open or not. Only their colours count as taken: a tag
    // typed once and dropped keeps its colour for when it returns, but does not hold it.
    let mut carried: Vec<String> = spaces
        .values()
        .filter_map(|entry| entry.tags.as_deref())
        .chain(
            conversations
                .values()
                .filter_map(|entry| entry.tags.as_deref()),
        )
        .flat_map(tags::parse)
        .map(|(name, _)| tags::key(&name))
        .collect();
    // Each row: where its change goes, what it shows, whether it is new, what it last showed.
    let mut rows: Vec<(Target, Option<&String>, bool, &mut Option<String>)> = Vec::new();
    for (id, entry) in spaces.iter_mut() {
        if let Some(space) = obs.spaces.iter().find(|space| &space.workspace_id == id) {
            let shown = space.tokens.get(TOKEN_TAGS);
            rows.push((
                Target::Space(id.clone()),
                shown,
                space.first_seen,
                &mut entry.tags,
            ));
        }
    }
    for (key, entry) in conversations.iter_mut() {
        let seen = obs.agents.iter().zip(keys).find(|(_, other)| *other == key);
        if let Some((agent, _)) = seen {
            let shown = agent.tokens.get(TOKEN_TAGS);
            let target = Target::Pane(agent.pane_id.clone());
            rows.push((target, shown, agent.first_seen, &mut entry.tags));
        }
    }

    // First learn every pick, so that one step brings every row with the tag into line.
    for (_, shown, fresh, recorded) in &rows {
        let Some(shown) = shown else { continue };
        if Some(*shown) == recorded.as_ref() {
            continue;
        }
        let before = tags::parse(recorded.as_deref().unwrap_or(""));
        for (name, colour) in tags::parse(shown) {
            let Some(colour) = colour else { continue };
            let key = tags::key(&name);
            if *fresh {
                // Not a pick, but for a tag with no colour yet it is the one to keep.
                tag_colours.entry(key).or_insert(colour);
                continue;
            }
            let shown_before = before
                .iter()
                .any(|(other, was)| tags::key(other) == key && *was == Some(colour));
            if !shown_before {
                tag_colours.insert(key, colour);
            }
        }
    }

    // What each row's tags are now, then a colour for every tag that has none.
    let named: Vec<Vec<String>> = rows
        .iter()
        .map(|(_, shown, fresh, recorded)| {
            match (shown, recorded.as_ref()) {
                // Tokens lost in a herdr restart: put the tags back.
                (None, Some(recorded)) if *fresh => tags::parse(recorded),
                (None, _) => Vec::new(),
                (Some(shown), _) => tags::parse(shown),
            }
            .into_iter()
            .map(|(name, _)| name)
            .collect()
        })
        .collect();
    carried.extend(named.iter().flatten().map(|name| tags::key(name)));
    let mut taken: BTreeMap<String, u8> = tag_colours
        .iter()
        .filter(|(key, _)| carried.contains(key))
        .map(|(key, colour)| (key.clone(), *colour))
        .collect();
    for name in named.iter().flatten() {
        let key = tags::key(name);
        if !tag_colours.contains_key(&key) {
            let colour = tags::next_colour(&taken);
            tag_colours.insert(key.clone(), colour);
            taken.insert(key, colour);
        }
    }

    let mut changes = Changes::new();
    for ((target, shown, _, recorded), names) in rows.into_iter().zip(named) {
        let wanted = (!names.is_empty()).then(|| tags::write(&names, tag_colours));
        if shown != wanted.as_ref() {
            changes.insert(
                target,
                BTreeMap::from([(TOKEN_TAGS.to_string(), wanted.clone())]),
            );
        }
        *recorded = wanted;
    }
    changes
}

/// A description that changed on a row which is already a member of the group it shows is an
/// edit to that group.
fn learn_edit(
    groups: &mut BTreeMap<String, GroupEntry>,
    recorded: &Option<String>,
    last_note: &mut Option<String>,
    shown: &Shown,
) {
    let (Some(recorded), Some(group)) = (recorded, &shown.group) else {
        return;
    };
    if group_key(recorded) != group_key(group) || shown.note == *last_note {
        return;
    }
    if let Some(entry) = groups.get_mut(&group_key(group)) {
        entry.note = shown.note.clone();
        *last_note = shown.note.clone();
    }
}

/// Reconcile one row. Returns the token changes that row needs.
fn reconcile_row(
    groups: &mut BTreeMap<String, GroupEntry>,
    member: Membership<'_>,
    shown: &Shown,
    fresh: bool,
) -> BTreeMap<String, Option<String>> {
    let mut row = BTreeMap::new();
    let recorded = member.group.clone();
    let group = match (&shown.group, &recorded) {
        // Tokens lost in a herdr restart: put the group back.
        (None, Some(recorded)) if fresh => {
            row.insert(TOKEN_GROUP.to_string(), Some(recorded.clone()));
            recorded.clone()
        }
        (None, _) => {
            *member.group = None;
            *member.note = None;
            return row;
        }
        (Some(shown), _) => shown.clone(),
    };
    let joined = recorded.as_deref().map(group_key) != Some(group_key(&group));
    let entry = groups
        .entry(group_key(&group))
        .or_insert_with(|| GroupEntry {
            label: group.clone(),
            note: shown.note.clone(),
        });
    // Edits by existing members were learned already. A row that just joined, or whose tokens
    // were just restored, takes the group's description; but if the group has none yet, the
    // row's own fills it in.
    if joined && entry.note.is_none() {
        entry.note = shown.note.clone();
    }
    if shown.note != entry.note || row.contains_key(TOKEN_GROUP) {
        row.insert(TOKEN_NOTE.to_string(), entry.note.clone());
    }
    *member.group = Some(group);
    *member.note = entry.note.clone();
    row
}

/// The agent's ledger key. When its conversation id has just become known, whatever was
/// recorded under its tab moves to the conversation, so nothing is duplicated or lost.
fn adopt_key(ledger: &mut Ledger, agent: &AgentObs) -> String {
    let key = key_of(agent);
    if agent.conversation.is_none() {
        return key;
    }
    let pane_key = format!("pane:{}", agent.pane_id);
    if let Some(entry) = ledger.conversations.remove(&pane_key) {
        ledger.conversations.entry(key.clone()).or_insert(entry);
        for slot in [&mut ledger.current, &mut ledger.previous] {
            if slot.as_deref() == Some(pane_key.as_str()) {
                *slot = Some(key.clone());
            }
        }
    }
    key
}

/// The lane an agent asks for: its card's when it has one, else the one its status gives.
fn lane_of(agent: &AgentObs) -> Lane {
    agent.card.as_ref().map_or(agent.lane, |card| card.lane)
}

/// Update one conversation from the status herdr reports for it.
fn track_status(
    ledger: &mut Ledger,
    agent: &AgentObs,
    key: &str,
    clock: Clock,
    events: &mut Vec<Event>,
) {
    let first_sight = !ledger.conversations.contains_key(key);
    let entry = ledger.conversations.entry(key.to_string()).or_default();
    let was_waiting = entry.waiting_since.is_some();
    let was_working = entry.last_status == Some(Status::Working);
    match agent.status {
        Status::Unknown => return,
        // Running again: it has been answered. Only its group and its tags are kept, and when this
        // run began. A run is dated by its first working step, not its last: herdr can go on
        // calling an agent working for a moment after the turn ended and its card was saved.
        Status::Working => {
            let working_since = match entry.last_status {
                Some(Status::Working) => entry.working_since.or(Some(clock.now)),
                _ => Some(clock.now),
            };
            *entry = Conversation {
                group: entry.group.take(),
                note: entry.note.take(),
                tags: entry.tags.take(),
                working_since,
                visited_at: entry.visited_at,
                present: entry.present,
                gone_since: entry.gone_since,
                ..Conversation::default()
            };
        }
        // The lane is taken again on every step, so a card that arrives late still moves it.
        // A prompt marks the wait as its own; a turn that ended hands it back to the card.
        Status::Blocked | Status::Done => {
            entry.waiting_since.get_or_insert(clock.now);
            entry.lane = Some(lane_of(agent));
            entry.prompted = agent.status == Status::Blocked;
            if agent.status == Status::Done || !was_waiting {
                entry.seen = false;
            }
        }
        // Looked at without answering: it keeps its place in the queue, marked as seen. Only a
        // card can change its lane now: an idle agent with no card says nothing new about it,
        // except that it cannot be waiting on someone else, which only a card can say.
        Status::Idle if was_waiting => {
            entry.seen = true;
            match &agent.card {
                Some(card) => entry.lane = Some(card.lane),
                None if entry.lane == Some(Lane::Later) => entry.lane = Some(agent.lane),
                None => {}
            }
        }
        // Its last message asks the user something and Ring holds no wait for it: it belongs
        // in the queue however Ring met it (idle from before Ring, or opened again later). It
        // has waited since that message.
        Status::Idle if agent.unanswered => {
            let asked = agent.last_activity.unwrap_or(clock.now).min(clock.now);
            entry.waiting_since = Some(asked);
            entry.lane = Some(agent.card.as_ref().map_or(Lane::Quick, |card| card.lane));
            entry.seen = false;
            entry.backlog = false;
        }
        // It existed before Ring watched it: the sweep owns it, not the queue.
        Status::Idle if first_sight => entry.backlog = true,
        // The turn ended and was looked at between two polls.
        Status::Idle if entry.last_status == Some(Status::Working) => {
            entry.waiting_since = Some(clock.now);
            entry.lane = Some(lane_of(agent));
            entry.seen = true;
        }
        Status::Idle => {}
    }
    entry.last_status = Some(agent.status);
    // A message to a conversation that was not waiting (a first message, or a reply to one
    // from before Ring) is the user moving it forward too. Not at first sight: that is the
    // daemon starting, not a message.
    let started = agent.status == Status::Working && !was_working && !first_sight;
    let kind = match (was_waiting, entry.waiting_since.is_some()) {
        (false, true) => "waiting",
        (true, false) => "answered",
        (false, false) if started => "answered",
        _ => return,
    };
    events.push(Event {
        at: clock.now,
        kind,
        conversation: key.to_string(),
    });
}

/// Follow which agent is in focus, remembering the one before it for the "last" key.
fn track_focus(
    ledger: &mut Ledger,
    obs: &Observation,
    keys: &[String],
    clock: Clock,
    events: &mut Vec<Event>,
) {
    let focused = obs
        .agents
        .iter()
        .position(|agent| agent.focused)
        .map(|index| keys[index].clone());
    if focused == ledger.current {
        return;
    }
    if let Some(left) = ledger.current.take() {
        ledger.previous = Some(left);
    }
    if let Some(visited) = &focused {
        if let Some(entry) = ledger.conversations.get_mut(visited) {
            entry.visited_at = Some(clock.now);
        }
        events.push(Event {
            at: clock.now,
            kind: "visited",
            conversation: visited.clone(),
        });
    }
    ledger.current = focused;
}

/// How long a conversation's tab must be missing before it counts as closed. After a restart
/// herdr brings tabs back one by one and learns their conversations a little later.
pub const CLOSED_AFTER_SECS: u64 = 300;

/// Forget how long any tab has been missing. The daemon calls this when it starts and when
/// it loses herdr: time that passed while nobody was watching proves nothing.
pub fn forget_absences(ledger: &mut Ledger) {
    for entry in ledger.conversations.values_mut() {
        entry.gone_since = None;
    }
}

/// Note which conversations have a tab open, and log the ones whose tab was closed. While
/// herdr shows nothing at all (it is stopping or starting) nothing is concluded.
fn track_presence(
    ledger: &mut Ledger,
    obs: &Observation,
    keys: &[String],
    clock: Clock,
    events: &mut Vec<Event>,
) {
    if obs.agents.is_empty() && obs.spaces.is_empty() && obs.terminals.is_empty() {
        forget_absences(ledger);
        return;
    }
    for (key, entry) in &mut ledger.conversations {
        if keys.contains(key) {
            // The first time Ring sees a conversation, and each time it is opened again.
            if !entry.present && !key.starts_with("pane:") {
                events.push(Event {
                    at: clock.now,
                    kind: "opened",
                    conversation: key.clone(),
                });
            }
            entry.present = true;
            entry.gone_since = None;
        } else if entry.present {
            let since = *entry.gone_since.get_or_insert(clock.now);
            if clock.now.saturating_sub(since) >= CLOSED_AFTER_SECS {
                entry.present = false;
                entry.gone_since = None;
                // A closed tab stops waiting: opened again later, it starts clean.
                entry.waiting_since = None;
                entry.lane = None;
                entry.seen = false;
                entry.prompted = false;
                entry.skipped_on = None;
                events.push(Event {
                    at: since,
                    kind: "closed",
                    conversation: key.clone(),
                });
            }
        }
    }
}

/// Whether a skip recorded on `entry` still hides it from "next": same day, same status.
fn skip_applies(entry: &Conversation, status: Status, clock: Clock) -> bool {
    entry.skipped_on == Some((clock.day, status))
}

/// Pick up skip requests left on agents by `ring skip`, and forget skips that have run out.
fn apply_skips(
    ledger: &mut Ledger,
    obs: &Observation,
    keys: &[String],
    clock: Clock,
    events: &mut Vec<Event>,
) {
    for (agent, key) in obs.agents.iter().zip(keys) {
        let Some(entry) = ledger.conversations.get_mut(key) else {
            continue;
        };
        if agent.tokens.contains_key(TOKEN_SKIP) {
            // The request can stay visible for a tick or two; it is one skip, logged once.
            let mark = Some((clock.day, agent.status));
            if entry.skipped_on != mark {
                entry.skipped_on = mark;
                events.push(Event {
                    at: clock.now,
                    kind: "skipped",
                    conversation: key.clone(),
                });
            }
        } else if entry.skipped_on.is_some() && !skip_applies(entry, agent.status, clock) {
            entry.skipped_on = None;
        }
    }
}

/// Pick up the marks `ring sweep` leaves on the conversations the user has dealt with.
fn apply_swept(
    ledger: &mut Ledger,
    obs: &Observation,
    keys: &[String],
    clock: Clock,
    events: &mut Vec<Event>,
) {
    // The day's list starts empty each morning.
    if ledger.swept_today.as_ref().map(|(day, _)| *day) != Some(clock.day) {
        ledger.swept_today = Some((clock.day, std::collections::BTreeSet::new()));
    }
    let mut swept: Vec<String> = Vec::new();
    for (agent, key) in obs.agents.iter().zip(keys) {
        if !agent.tokens.contains_key(TOKEN_SWEPT) {
            continue;
        }
        if let Some(entry) = ledger.conversations.get_mut(key) {
            entry.backlog = false;
            entry.swept_on = Some(clock.day);
            swept.push(key.clone());
        }
    }
    // A conversation closed from the sweep has no pane left to carry the mark, so the popup
    // leaves its id on a space.
    swept.extend(
        obs.spaces
            .iter()
            .filter_map(|space| space.tokens.get(TOKEN_SWEPT).cloned()),
    );
    let Some((_, today)) = ledger.swept_today.as_mut() else {
        return;
    };
    for conversation in swept {
        // A mark can stay visible for a tick or two; it is one sweep, counted and logged once.
        if today.insert(conversation.clone()) {
            events.push(Event {
                at: clock.now,
                kind: "swept",
                conversation,
            });
        }
    }
}

/// Indexes of the agents in today's sweep batch, the longest untouched first.
///
/// A candidate has a conversation id and a transcript, is idle or done, is not where the user
/// is, and is either backlog or untouched for `SWEEP_AFTER_SECS`. One the sweep dealt with rests for
/// `SWEEP_REST_DAYS`. The batch is what is left of `SWEEP_BATCH` after today's sweeps.
fn sweep_batch(ledger: &Ledger, obs: &Observation, keys: &[String], clock: Clock) -> Vec<usize> {
    let swept_today = match &ledger.swept_today {
        Some((day, swept)) if *day == clock.day => swept.len(),
        _ => 0,
    };
    let mut offered = std::collections::BTreeSet::new();
    let mut found: Vec<_> = obs
        .agents
        .iter()
        .zip(keys)
        .enumerate()
        .filter(|(_, (agent, key))| {
            agent.conversation.is_some()
                && matches!(agent.status, Status::Idle | Status::Done)
                && !agent.focused
                && ledger.current.as_ref() != Some(*key)
        })
        .filter_map(|(index, (agent, key))| {
            let entry = ledger.conversations.get(key)?;
            let resting = entry
                .swept_on
                .is_some_and(|day| clock.day - day < SWEEP_REST_DAYS);
            // No known activity means no transcript: a session that was only just started.
            let at = agent.last_activity?;
            let old = clock.now.saturating_sub(at) >= SWEEP_AFTER_SECS;
            // One conversation open in two tabs is offered once.
            ((entry.backlog || old) && !resting && offered.insert(key))
                .then_some(((at, key), index))
        })
        .collect();
    found.sort();
    found.truncate(SWEEP_BATCH.saturating_sub(swept_today));
    found.into_iter().map(|(_, index)| index).collect()
}

/// Indexes of the agents that could be "next", best first: quick answers before reviews,
/// unseen before seen, then the longest wait. A conversation waiting on someone else is not the
/// user's turn, so it is never one of them.
fn candidates(ledger: &Ledger, obs: &Observation, keys: &[String], clock: Clock) -> Vec<usize> {
    let mut waiting: Vec<_> = obs
        .agents
        .iter()
        .zip(keys)
        .enumerate()
        .filter(|(_, (_, key))| ledger.current.as_ref() != Some(*key))
        .filter_map(|(index, (agent, key))| {
            let entry = ledger.conversations.get(key)?;
            let since = entry.waiting_since?;
            let turn = entry.lane != Some(Lane::Later) && !skip_applies(entry, agent.status, clock);
            // Chats not yet looked at come first: quick answers before reviews, then the
            // longest wait. The ones already looked at follow, the one visited longest ago
            // first, so pressing "next" goes round them all and not back and forth between
            // the top two.
            // "Looked at" is the seen mark, or a visit since the wait began: a chat at a
            // permission prompt never turns idle, so it has no seen mark to go by.
            let lane = entry.lane.unwrap_or(Lane::Review);
            let visited = entry.visited_at.unwrap_or(0);
            let order = match entry.seen || visited >= since {
                false => (false, 0, lane, since, key),
                true => (true, visited, lane, since, key),
            };
            turn.then_some((order, index))
        })
        .collect();
    waiting.sort();
    waiting.into_iter().map(|(_, index)| index).collect()
}

/// The queue tokens an agent should carry. `None` means the token should be absent.
fn wanted_tokens(
    ledger: &Ledger,
    agent: &AgentObs,
    key: &str,
    is_next: bool,
) -> BTreeMap<&'static str, Option<String>> {
    let entry = ledger.conversations.get(key);
    let is_current = ledger.current.as_deref() == Some(key);
    let waiting = entry.is_some_and(|entry| entry.waiting_since.is_some());
    let lane = entry.and_then(|entry| entry.lane);
    // Waiting on someone else: not counted as waiting for the user, but its step always shows.
    let later = waiting && lane == Some(Lane::Later);
    let mark = if is_current {
        Some("cur")
    } else if is_next {
        Some("next")
    } else if ledger.previous.as_deref() == Some(key) {
        Some("prev")
    } else {
        None
    };
    // The card's step went through `card::step_text`, so herdr stores it unchanged and it is
    // not sent again on the next step.
    let card_step = agent.card.as_ref().and_then(|card| card.step.clone());
    let step = if later {
        card_step
    } else if is_next {
        Some(card_step.unwrap_or_else(|| {
            match lane {
                Some(Lane::Quick) => STEP_QUICK,
                _ => STEP_REVIEW,
            }
            .to_string()
        }))
    } else {
        None
    };
    BTreeMap::from([
        (TOKEN_MARK, mark.map(str::to_string)),
        (
            TOKEN_WAIT,
            (waiting && !later && !is_current).then(|| "1".to_string()),
        ),
        (TOKEN_STEP, step),
        (
            TOKEN_PREV,
            (!is_current && ledger.previous.as_deref() == Some(key)).then(|| "1".to_string()),
        ),
        // A skip request is consumed the moment it is seen.
        (TOKEN_SKIP, None),
    ])
}

/// The agent's folder for the sidebar: the last part of its working directory, behind an icon
/// for Claude or the name of any other agent program. `None` when the folder is not known.
fn folder_line(agent: &AgentObs) -> Option<String> {
    let cwd = agent.cwd.as_deref()?;
    let folder = match cwd.trim_end_matches('/').rsplit('/').next() {
        Some(name) if !name.is_empty() => name,
        _ => "/",
    };
    let who = match agent.agent.as_deref() {
        Some("claude") | None => "✳",
        Some(other) => other,
    };
    Some(format!("{who} {folder}"))
}

/// The changes that turn `have` into `wanted`, for the tokens `wanted` names.
fn diff_tokens(
    have: &crate::model::Tokens,
    wanted: &BTreeMap<&'static str, Option<String>>,
) -> BTreeMap<String, Option<String>> {
    wanted
        .iter()
        .filter(|(name, value)| have.get(**name) != value.as_ref())
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SpaceObs, Tokens};

    fn agent(pane: &str, conversation: Option<&str>, status: Status, focused: bool) -> AgentObs {
        AgentObs {
            pane_id: pane.into(),
            workspace_id: String::new(),
            tab_id: String::new(),
            conversation: conversation.map(str::to_string),
            status,
            lane: Lane::of(status),
            focused,
            tokens: Tokens::new(),
            first_seen: false,
            agent: None,
            cwd: None,
            card: None,
            last_activity: None,
            unanswered: false,
        }
    }

    /// An agent whose pane id and conversation id are both `name`.
    fn named(name: &str, status: Status, focused: bool) -> AgentObs {
        agent(name, Some(name), status, focused)
    }

    fn obs(agents: Vec<AgentObs>) -> Observation {
        Observation {
            agents,
            spaces: Vec::new(),
            terminals: BTreeMap::new(),
        }
    }

    fn at(now: u64) -> Clock {
        Clock {
            now,
            day: (now / 86_400) as i64,
        }
    }

    /// Run one step, then write the commands back into the observation's tokens, as herdr
    /// would, so the next step sees them.
    fn run(ledger: &mut Ledger, observation: &mut Observation, clock: Clock) -> StepOutput {
        let out = step(ledger, observation, clock);
        for command in &out.commands {
            let tokens = match &command.target {
                Target::Pane(pane) => observation
                    .agents
                    .iter_mut()
                    .find(|agent| &agent.pane_id == pane)
                    .map(|agent| &mut agent.tokens),
                Target::Space(space) => observation
                    .spaces
                    .iter_mut()
                    .find(|candidate| &candidate.workspace_id == space)
                    .map(|space| &mut space.tokens),
            };
            if let Some(tokens) = tokens {
                for (name, value) in &command.tokens {
                    match value {
                        Some(value) => tokens.insert(name.clone(), value.clone()),
                        None => tokens.remove(name),
                    };
                }
            }
        }
        out
    }

    fn set(observation: &mut Observation, pane: &str, change: impl FnOnce(&mut AgentObs)) {
        let agent = observation
            .agents
            .iter_mut()
            .find(|agent| agent.pane_id == pane)
            .expect("agent");
        change(agent);
        agent.lane = Lane::of(agent.status);
    }

    /// `(pane, ring_mark)` for every agent that carries a mark, sorted by pane.
    fn marks(observation: &Observation) -> Vec<(String, String)> {
        let mut marks: Vec<_> = observation
            .agents
            .iter()
            .filter_map(|agent| {
                agent
                    .tokens
                    .get(TOKEN_MARK)
                    .map(|mark| (agent.pane_id.clone(), mark.clone()))
            })
            .collect();
        marks.sort();
        marks
    }

    fn token<'a>(observation: &'a Observation, pane: &str, name: &str) -> Option<&'a str> {
        observation
            .agents
            .iter()
            .find(|agent| agent.pane_id == pane)
            .and_then(|agent| agent.tokens.get(name))
            .map(String::as_str)
    }

    fn pair(pane: &str, mark: &str) -> (String, String) {
        (pane.to_string(), mark.to_string())
    }

    #[test]
    fn blocked_at_first_sight_waits_in_the_quick_lane() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![named("b", Status::Blocked, false)]);
        let out = run(&mut ledger, &mut o, at(100));
        let entry = &ledger.conversations["b"];
        assert_eq!(entry.waiting_since, Some(100));
        assert_eq!(entry.lane, Some(Lane::Quick));
        assert_eq!(token(&o, "b", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "b", TOKEN_WAIT), Some("1"));
        assert_eq!(token(&o, "b", TOKEN_STEP), Some("Needs your answer"));
        assert_eq!(
            out.events,
            vec![
                Event {
                    at: 100,
                    kind: "waiting",
                    conversation: "b".into()
                },
                Event {
                    at: 100,
                    kind: "opened",
                    conversation: "b".into()
                },
            ]
        );
    }

    #[test]
    fn idle_at_first_sight_is_backlog_and_not_queued() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Idle, true),
            named("old", Status::Idle, false),
        ]);
        let out = run(&mut ledger, &mut o, at(100));
        assert!(ledger.conversations["old"].backlog);
        assert_eq!(ledger.conversations["old"].waiting_since, None);
        assert_eq!(marks(&o), vec![pair("a", "cur")]);
        assert_eq!(token(&o, "old", TOKEN_WAIT), None);
        // Both are logged as first seen, and the focused one as visited: nothing started
        // waiting.
        assert_eq!(kinds(&out, "visited"), ["a"]);
        assert_eq!(kinds(&out, "opened"), ["a", "old"]);
        assert_eq!(out.events.len(), 3);
    }

    #[test]
    fn quick_lane_goes_before_review_and_older_goes_first() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("r2", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(50));
        o.agents.push(named("r1", Status::Done, false));
        run(&mut ledger, &mut o, at(100));
        o.agents.push(named("q", Status::Blocked, false));
        run(&mut ledger, &mut o, at(200));
        assert_eq!(token(&o, "q", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "q", TOKEN_STEP), Some("Needs your answer"));

        set(&mut o, "q", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(210));
        assert_eq!(token(&o, "r2", TOKEN_MARK), Some("next"));
        assert_eq!(
            token(&o, "r2", TOKEN_STEP),
            Some("Finished · waiting on you")
        );
        assert_eq!(token(&o, "q", TOKEN_MARK), None);
        assert_eq!(token(&o, "q", TOKEN_STEP), None);
        // Every waiting conversation is counted, not only the next one.
        assert_eq!(token(&o, "r1", TOKEN_WAIT), Some("1"));
    }

    #[test]
    fn looking_without_answering_keeps_it_waiting_behind_unseen_ones() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        o.agents.push(named("y", Status::Done, false));
        run(&mut ledger, &mut o, at(200));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));

        // The user looked at x and left without answering: herdr now calls it idle.
        set(&mut o, "x", |agent| agent.status = Status::Idle);
        run(&mut ledger, &mut o, at(300));
        let x = &ledger.conversations["x"];
        assert_eq!(x.waiting_since, Some(100));
        assert!(x.seen);
        assert_eq!(token(&o, "y", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "x", TOKEN_WAIT), Some("1"));
    }

    #[test]
    fn answering_clears_waiting() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        set(&mut o, "x", |agent| agent.status = Status::Working);
        let out = run(&mut ledger, &mut o, at(160));
        assert_eq!(ledger.conversations["x"].waiting_since, None);
        assert_eq!(token(&o, "x", TOKEN_WAIT), None);
        assert_eq!(token(&o, "x", TOKEN_MARK), None);
        assert_eq!(
            out.events,
            vec![Event {
                at: 160,
                kind: "answered",
                conversation: "x".into()
            }]
        );
    }

    #[test]
    fn a_turn_shorter_than_one_poll_still_ends_up_waiting() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Working, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        // The turn ended and was looked at between two polls: the brain never saw "done".
        set(&mut o, "x", |agent| agent.status = Status::Idle);
        run(&mut ledger, &mut o, at(101));
        let x = &ledger.conversations["x"];
        assert_eq!(x.waiting_since, Some(101));
        assert!(x.seen);
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
    }

    #[test]
    fn restart_with_everything_resumed_and_idle_keeps_the_queue() {
        let mut ledger = Ledger::default();
        for (key, since) in [("x", 100), ("y", 50)] {
            ledger.conversations.insert(
                key.into(),
                Conversation {
                    waiting_since: Some(since),
                    lane: Some(Lane::Review),
                    last_status: Some(Status::Done),
                    ..Conversation::default()
                },
            );
        }
        let mut o = obs(vec![
            named("x", Status::Idle, false),
            named("y", Status::Idle, false),
        ]);
        for agent in &mut o.agents {
            agent.first_seen = true;
        }
        run(&mut ledger, &mut o, at(900));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
        assert_eq!(ledger.conversations["y"].waiting_since, Some(50));
        assert!(ledger.conversations["x"].seen && ledger.conversations["y"].seen);
        assert_eq!(marks(&o), vec![pair("y", "next")]);
        assert_eq!(token(&o, "x", TOKEN_WAIT), Some("1"));
    }

    #[test]
    fn skip_moves_next_along_until_the_status_changes() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        o.agents.push(named("y", Status::Done, false));
        run(&mut ledger, &mut o, at(200));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));

        set(&mut o, "x", |agent| {
            agent.tokens.insert(TOKEN_SKIP.into(), "1".into());
        });
        let out = run(&mut ledger, &mut o, at(300));
        assert_eq!(
            token(&o, "x", TOKEN_SKIP),
            None,
            "the skip request is consumed"
        );
        assert_eq!(token(&o, "y", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "x", TOKEN_WAIT), Some("1"));
        assert!(out.events.iter().any(|event| event.kind == "skipped"));
        // It stays skipped on later steps of the same day.
        run(&mut ledger, &mut o, at(400));
        assert_eq!(token(&o, "y", TOKEN_MARK), Some("next"));

        // x runs again and finishes again: the skip no longer applies.
        set(&mut o, "x", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(500));
        set(&mut o, "x", |agent| agent.status = Status::Done);
        set(&mut o, "y", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(600));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
    }

    #[test]
    fn skip_expires_the_next_day() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        let day_ten = Clock {
            now: 1_000,
            day: 10,
        };
        run(&mut ledger, &mut o, day_ten);
        set(&mut o, "x", |agent| {
            agent.tokens.insert(TOKEN_SKIP.into(), "1".into());
        });
        run(&mut ledger, &mut o, day_ten);
        assert_eq!(token(&o, "x", TOKEN_MARK), None);
        run(
            &mut ledger,
            &mut o,
            Clock {
                now: 2_000,
                day: 11,
            },
        );
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
    }

    #[test]
    fn conversation_id_arriving_later_moves_the_entry() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![agent("p1", None, Status::Done, true)]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(ledger.current.as_deref(), Some("pane:p1"));
        set(&mut o, "p1", |agent| agent.conversation = Some("c9".into()));
        run(&mut ledger, &mut o, at(101));
        assert_eq!(ledger.conversations["c9"].waiting_since, Some(100));
        assert!(!ledger.conversations.contains_key("pane:p1"));
        assert_eq!(ledger.current.as_deref(), Some("c9"));
        assert_eq!(ledger.previous, None);
    }

    #[test]
    fn current_and_previous_follow_focus() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Working, true),
            named("b", Status::Working, false),
        ]);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(marks(&o), vec![pair("a", "cur")]);

        set(&mut o, "a", |agent| agent.focused = false);
        set(&mut o, "b", |agent| agent.focused = true);
        run(&mut ledger, &mut o, at(2));
        assert_eq!(marks(&o), vec![pair("a", "prev"), pair("b", "cur")]);

        // Focus moves to a plain shell: no agent is current.
        set(&mut o, "b", |agent| agent.focused = false);
        run(&mut ledger, &mut o, at(3));
        assert_eq!(marks(&o), vec![pair("b", "prev")]);

        set(&mut o, "a", |agent| agent.focused = true);
        run(&mut ledger, &mut o, at(4));
        assert_eq!(marks(&o), vec![pair("a", "cur"), pair("b", "prev")]);
    }

    #[test]
    fn the_previous_session_is_findable_even_when_it_is_also_next() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Working, true),
            named("b", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(1));
        // Jump to b, which leaves a behind; then a finishes and becomes the next one too.
        set(&mut o, "a", |agent| {
            agent.focused = false;
            agent.status = Status::Done;
        });
        set(&mut o, "b", |agent| agent.focused = true);
        run(&mut ledger, &mut o, at(2));
        assert_eq!(
            token(&o, "a", TOKEN_MARK),
            Some("next"),
            "one glyph: next wins"
        );
        assert_eq!(
            token(&o, "a", TOKEN_PREV),
            Some("1"),
            "but `ring last` still finds it"
        );
        assert_eq!(token(&o, "b", TOKEN_PREV), None);
    }

    #[test]
    fn stale_tab_records_are_dropped_when_their_tab_is_gone() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            grouped(agent("p3", None, Status::Done, false), "billing", None),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert!(ledger.conversations.contains_key("pane:p3"));
        // The tab closes before herdr ever learned its conversation id.
        o.agents.retain(|agent| agent.pane_id != "p3");
        run(&mut ledger, &mut o, at(200));
        assert!(
            !ledger.conversations.contains_key("pane:p3"),
            "a later tab that reuses the id must not inherit this record"
        );
    }

    #[test]
    fn two_tabs_on_one_conversation_do_not_flap() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            agent("p1", Some("same"), Status::Done, false),
            agent("p2", Some("same"), Status::Working, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        let before = ledger.clone();
        let out = run(&mut ledger, &mut o, at(200));
        assert!(out.events.is_empty(), "events: {:?}", out.events);
        assert_eq!(ledger, before);
    }

    #[test]
    fn a_skip_is_logged_once() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        // The skip token stays visible for two ticks (its clearing request was lost).
        let skipped = |ledger: &mut Ledger, o: &Observation, now| {
            let mut again = o.clone();
            set(&mut again, "x", |agent| {
                agent.tokens.insert(TOKEN_SKIP.into(), "1".into());
            });
            step(ledger, &again, at(now))
                .events
                .iter()
                .filter(|event| event.kind == "skipped")
                .count()
        };
        assert_eq!(skipped(&mut ledger, &o, 200), 1);
        assert_eq!(skipped(&mut ledger, &o, 201), 0);
    }

    #[test]
    fn agents_carry_their_folder_with_an_agent_icon() {
        let mut ledger = Ledger::default();
        let mut claude = named("a", Status::Working, true);
        claude.agent = Some("claude".into());
        claude.cwd = Some("/Users/me/dev/ring".into());
        let mut other = named("b", Status::Working, false);
        other.agent = Some("codex".into());
        other.cwd = Some("/srv/api/".into());
        let mut nowhere = named("c", Status::Working, false);
        nowhere.agent = Some("claude".into());
        let mut root = named("d", Status::Working, false);
        root.agent = Some("claude".into());
        root.cwd = Some("/".into());
        let mut o = obs(vec![claude, other, nowhere, root]);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(token(&o, "a", TOKEN_DIR), Some("✳ ring"));
        assert_eq!(token(&o, "b", TOKEN_DIR), Some("codex api"));
        assert_eq!(token(&o, "c", TOKEN_DIR), None, "no folder known, no line");
        assert_eq!(token(&o, "d", TOKEN_DIR), Some("✳ /"));
        // The folder changes when the agent moves.
        set(&mut o, "a", |agent| {
            agent.cwd = Some("/Users/me/dev/herdr-ring".into())
        });
        run(&mut ledger, &mut o, at(2));
        assert_eq!(token(&o, "a", TOKEN_DIR), Some("✳ herdr-ring"));
    }

    #[test]
    fn no_commands_when_tokens_already_match() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Working, true),
            named("b", Status::Blocked, false),
        ]);
        assert!(!run(&mut ledger, &mut o, at(1)).commands.is_empty());
        let again = run(&mut ledger, &mut o, at(2));
        assert_eq!(again, StepOutput::default());
    }

    #[test]
    fn closed_tabs_keep_their_ledger_entry() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        let before = ledger.conversations["x"].clone();
        o.agents.retain(|agent| agent.pane_id != "x");
        run(&mut ledger, &mut o, at(200));
        // Kept as it was, with a note of when its tab went.
        let kept = Conversation {
            gone_since: Some(200),
            ..before
        };
        assert_eq!(ledger.conversations["x"], kept);
        assert!(marks(&o).iter().all(|(_, mark)| mark != "next"));
    }

    #[test]
    fn an_unknown_status_changes_nothing() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        set(&mut o, "x", |agent| agent.status = Status::Unknown);
        run(&mut ledger, &mut o, at(200));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
        assert_eq!(ledger.conversations["x"].last_status, Some(Status::Done));
    }

    // ---- groups ----

    use crate::ledger::{GroupEntry, SpaceEntry};

    fn space(id: &str, label: &str) -> SpaceObs {
        SpaceObs {
            workspace_id: id.into(),
            label: label.into(),
            tokens: Tokens::new(),
            first_seen: false,
        }
    }

    fn grouped(mut agent: AgentObs, group: &str, note: Option<&str>) -> AgentObs {
        agent.tokens.insert(TOKEN_GROUP.into(), group.into());
        if let Some(note) = note {
            agent.tokens.insert(TOKEN_NOTE.into(), note.into());
        }
        agent
    }

    /// A ledger that remembers conversation `c` and space `w1` (label `api`) in `billing`,
    /// described as `Q4`.
    fn billing_ledger() -> Ledger {
        let mut ledger = Ledger::default();
        ledger.conversations.insert(
            "c".into(),
            Conversation {
                group: Some("billing".into()),
                note: Some("Q4".into()),
                last_status: Some(Status::Working),
                ..Conversation::default()
            },
        );
        ledger.spaces.insert(
            "w1".into(),
            SpaceEntry {
                label: "api".into(),
                group: Some("billing".into()),
                note: Some("Q4".into()),
                ..SpaceEntry::default()
            },
        );
        ledger.groups.insert(
            "billing".into(),
            GroupEntry {
                label: "billing".into(),
                note: Some("Q4".into()),
            },
        );
        ledger
    }

    /// Conversation `c` and space `w1` with no tokens, seen for the first time or not.
    fn bare(first_seen: bool, label: &str) -> Observation {
        let mut agent = named("c", Status::Working, true);
        agent.first_seen = first_seen;
        let mut space = space("w1", label);
        space.first_seen = first_seen;
        Observation {
            agents: vec![agent],
            spaces: vec![space],
            terminals: BTreeMap::new(),
        }
    }

    fn space_token<'a>(observation: &'a Observation, id: &str, name: &str) -> Option<&'a str> {
        observation
            .spaces
            .iter()
            .find(|space| space.workspace_id == id)
            .and_then(|space| space.tokens.get(name))
            .map(String::as_str)
    }

    #[test]
    fn rows_seen_for_the_first_time_get_their_groups_and_descriptions_back() {
        let mut ledger = billing_ledger();
        let mut o = bare(true, "api");
        run(&mut ledger, &mut o, at(1));
        assert_eq!(token(&o, "c", TOKEN_GROUP), Some("billing"));
        assert_eq!(token(&o, "c", TOKEN_NOTE), Some("Q4"));
        assert_eq!(space_token(&o, "w1", TOKEN_GROUP), Some("billing"));
        assert_eq!(space_token(&o, "w1", TOKEN_NOTE), Some("Q4"));
        assert_eq!(ledger.groups, billing_ledger().groups);
    }

    /// Conversation `c` and space `w1` (label `api`), each with the tags token given.
    fn tagged(first_seen: bool, agent_tags: Option<&str>, space_tags: Option<&str>) -> Observation {
        let mut o = bare(first_seen, "api");
        if let Some(tags) = agent_tags {
            o.agents[0].tokens.insert(TOKEN_TAGS.into(), tags.into());
        }
        if let Some(tags) = space_tags {
            o.spaces[0].tokens.insert(TOKEN_TAGS.into(), tags.into());
        }
        o
    }

    #[test]
    fn typed_tags_get_colours_and_one_tag_has_one_colour_on_every_row() {
        let mut ledger = Ledger::default();
        let mut o = tagged(false, Some(" urgent, api "), Some("API,later"));
        run(&mut ledger, &mut o, at(1));
        // Spaces are read first. Each new tag takes the colour least like the ones in use.
        let taken = |tags: &[(&str, u8)]| -> BTreeMap<String, u8> {
            tags.iter()
                .map(|(name, colour)| (name.to_string(), *colour))
                .collect()
        };
        let later = tags::next_colour(&taken(&[("api", 0)]));
        let urgent = tags::next_colour(&taken(&[("api", 0), ("later", later)]));
        assert!(later != 0 && urgent != 0 && urgent != later);
        let space = format!("API#0,later#{later}");
        let agent = format!("urgent#{urgent},api#0");
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), Some(space.as_str()));
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some(agent.as_str()));
        assert_eq!(ledger.spaces["w1"].tags, Some(space));
        assert_eq!(ledger.conversations["c"].tags, Some(agent));
        assert_eq!(
            ledger.tag_colours,
            taken(&[("api", 0), ("later", later), ("urgent", urgent)])
        );
        // Nothing more to say on the next look.
        let again = step(&mut ledger, &o, at(2));
        assert!(again
            .commands
            .iter()
            .all(|c| !c.tokens.contains_key(TOKEN_TAGS)));
    }

    /// A ledger that remembers `c` and `w1` tagged `api`, in colour 1.
    fn tagged_ledger() -> Ledger {
        let mut ledger = Ledger::default();
        ledger.conversations.entry("c".into()).or_default().tags = Some("api#1".into());
        let space = ledger.spaces.entry("w1".into()).or_default();
        space.label = "api".into();
        space.tags = Some("api#1".into());
        ledger.tag_colours.insert("api".into(), 1);
        ledger
    }

    #[test]
    fn a_new_tag_takes_a_colour_no_tag_in_use_has_and_an_old_tag_takes_its_own_again() {
        let mut ledger = tagged_ledger();
        // Tags typed once and no longer on any row: they hold colours 0, 2 and 3.
        for (name, colour) in [("typo", 0), ("old", 2), ("gone", 3)] {
            ledger.tag_colours.insert(name.into(), colour);
        }
        let mut o = tagged(false, Some("api#1,fresh,Old"), Some("api#1"));
        run(&mut ledger, &mut o, at(1));
        // `old` comes back in its own colour. `fresh` is chosen against the two colours in use,
        // 1 and 2: the colours of the forgotten tags are free to take.
        let in_use = BTreeMap::from([("api".to_string(), 1), ("old".to_string(), 2)]);
        let fresh = tags::next_colour(&in_use);
        assert_eq!(
            fresh, 3,
            "the colour a forgotten tag has is not kept from a new one"
        );
        let wanted = format!("api#1,fresh#{fresh},Old#2");
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some(wanted.as_str()));
        assert_eq!(ledger.tag_colours["typo"], 0, "kept for when it returns");
        // The next new tag takes a colour that no tag in use has.
        o.spaces[0]
            .tokens
            .insert(TOKEN_TAGS.into(), "api#1,next".into());
        run(&mut ledger, &mut o, at(2));
        let next = ledger.tag_colours["next"];
        assert!(![1, 2, fresh].contains(&next), "{next}");
    }

    #[test]
    fn rows_seen_for_the_first_time_get_their_tags_back() {
        let mut ledger = tagged_ledger();
        let mut o = tagged(true, None, None);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some("api#1"));
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), Some("api#1"));
        assert_eq!(ledger.conversations["c"].tags.as_deref(), Some("api#1"));
    }

    #[test]
    fn tags_cleared_on_a_later_look_are_removed() {
        let mut ledger = tagged_ledger();
        let mut o = tagged(false, None, Some(" , "));
        run(&mut ledger, &mut o, at(1));
        assert_eq!(ledger.conversations["c"].tags, None);
        assert_eq!(ledger.spaces["w1"].tags, None);
        // A token with no tag in it is taken away.
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), None);
        // The colour is kept, so the tag looks the same when it is used again.
        assert_eq!(ledger.tag_colours["api"], 1);
    }

    #[test]
    fn a_colour_picked_on_one_row_reaches_every_row_with_the_tag() {
        let mut ledger = tagged_ledger();
        let mut o = tagged(false, Some("api#5"), Some("api#1"));
        run(&mut ledger, &mut o, at(1));
        assert_eq!(ledger.tag_colours["api"], 5);
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some("api#5"));
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), Some("api#5"));
        // The other row's old colour is not read as a pick on the next look.
        run(&mut ledger, &mut o, at(2));
        assert_eq!(ledger.tag_colours["api"], 5);
    }

    #[test]
    fn a_colour_on_a_first_sighting_is_not_a_pick() {
        let mut ledger = tagged_ledger();
        ledger.tag_colours.insert("api".into(), 7);
        let mut o = tagged(true, Some("api#1"), None);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(ledger.tag_colours["api"], 7);
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some("api#7"));
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), Some("api#7"));
    }

    #[test]
    fn a_colour_on_a_first_sighting_is_taken_when_the_tag_has_none_yet() {
        // A daemon that starts on rows the user already tagged and coloured: the ledger knows
        // nothing, so what the rows show is all there is to go by.
        let mut ledger = Ledger::default();
        let mut o = tagged(true, Some("aaa"), Some("kjhf#6,aaa#4"));
        run(&mut ledger, &mut o, at(1));
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), Some("kjhf#6,aaa#4"));
        assert_eq!(token(&o, "c", TOKEN_TAGS), Some("aaa#4"));
        assert_eq!(ledger.tag_colours["aaa"], 4);
    }

    #[test]
    fn a_space_whose_label_changed_does_not_get_the_old_tags() {
        let mut ledger = tagged_ledger();
        let mut o = tagged(true, None, None);
        o.spaces[0].label = "other".into();
        run(&mut ledger, &mut o, at(1));
        assert_eq!(space_token(&o, "w1", TOKEN_TAGS), None);
        assert_eq!(ledger.spaces["w1"].tags, None);
    }

    #[test]
    fn missing_tokens_on_a_first_sighting_are_not_removals() {
        let mut ledger = billing_ledger();
        step(&mut ledger, &bare(true, "api"), at(1));
        assert_eq!(ledger.conversations["c"].group.as_deref(), Some("billing"));
        assert_eq!(ledger.spaces["w1"].group.as_deref(), Some("billing"));
    }

    #[test]
    fn missing_token_on_a_later_observation_is_a_removal() {
        let mut ledger = billing_ledger();
        step(&mut ledger, &bare(false, "api"), at(1));
        assert_eq!(ledger.conversations["c"].group, None);
        assert_eq!(ledger.spaces["w1"].group, None);
        assert!(ledger.groups.is_empty(), "an emptied group is forgotten");
    }

    #[test]
    fn a_space_whose_label_changed_is_not_regrouped() {
        let mut ledger = billing_ledger();
        let mut o = bare(true, "scratch");
        run(&mut ledger, &mut o, at(1));
        assert_eq!(space_token(&o, "w1", TOKEN_GROUP), None);
        assert_eq!(ledger.spaces["w1"].group, None);
        assert_eq!(ledger.spaces["w1"].label, "scratch");
        // The conversation is identified by its own id, so it is still restored.
        assert_eq!(token(&o, "c", TOKEN_GROUP), Some("billing"));
    }

    #[test]
    fn a_conversation_id_arriving_later_still_gets_its_group_back() {
        // After a restart a resumed tab shows up before herdr knows its conversation id.
        let mut ledger = billing_ledger();
        let mut early = agent("p1", None, Status::Working, true);
        early.first_seen = true;
        let mut o = obs(vec![early]);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(token(&o, "p1", TOKEN_GROUP), None);
        // The id arrives: under its real key this row is being seen for the first time.
        set(&mut o, "p1", |agent| {
            agent.conversation = Some("c".into());
            agent.first_seen = true;
        });
        run(&mut ledger, &mut o, at(2));
        assert_eq!(token(&o, "p1", TOKEN_GROUP), Some("billing"));
        assert_eq!(ledger.conversations["c"].group.as_deref(), Some("billing"));
    }

    #[test]
    fn a_new_group_seen_on_a_row_is_learned_with_its_description() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![grouped(
            named("c", Status::Working, true),
            " Later ",
            Some("parked ideas"),
        )]);
        let out = run(&mut ledger, &mut o, at(1));
        assert_eq!(
            ledger.groups["later"],
            GroupEntry {
                label: "Later".into(),
                note: Some("parked ideas".into())
            }
        );
        assert_eq!(ledger.conversations["c"].group.as_deref(), Some("Later"));
        assert!(out
            .commands
            .iter()
            .all(|command| !command.tokens.contains_key(TOKEN_NOTE)));
    }

    #[test]
    fn editing_one_rows_description_updates_the_group_and_every_member() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            grouped(named("a", Status::Working, true), "billing", Some("Q4")),
            grouped(named("b", Status::Working, false), "billing", Some("Q4")),
        ]);
        run(&mut ledger, &mut o, at(1));
        // "Edit group..." reached only row b (row a was filtered out of view).
        set(&mut o, "b", |agent| {
            agent.tokens.insert(TOKEN_NOTE.into(), "Q4 rework".into());
        });
        run(&mut ledger, &mut o, at(2));
        assert_eq!(ledger.groups["billing"].note.as_deref(), Some("Q4 rework"));
        assert_eq!(token(&o, "a", TOKEN_NOTE), Some("Q4 rework"));
        assert_eq!(token(&o, "b", TOKEN_NOTE), Some("Q4 rework"));
        // And clearing the description on one row clears it for the group.
        set(&mut o, "a", |agent| {
            agent.tokens.remove(TOKEN_NOTE);
        });
        run(&mut ledger, &mut o, at(3));
        assert_eq!(ledger.groups["billing"].note, None);
        assert_eq!(token(&o, "b", TOKEN_NOTE), None);
    }

    #[test]
    fn a_row_joining_a_group_takes_the_groups_description() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            grouped(named("a", Status::Working, true), "billing", Some("Q4")),
            named("b", Status::Working, false),
        ]);
        run(&mut ledger, &mut o, at(1));
        set(&mut o, "b", |agent| {
            agent.tokens.insert(TOKEN_GROUP.into(), "billing".into());
            agent.tokens.insert(TOKEN_NOTE.into(), "mine".into());
        });
        run(&mut ledger, &mut o, at(2));
        assert_eq!(ledger.groups["billing"].note.as_deref(), Some("Q4"));
        assert_eq!(token(&o, "b", TOKEN_NOTE), Some("Q4"));
    }

    #[test]
    fn a_row_joining_a_group_with_no_description_brings_its_own() {
        // A space and an agent are put in a brand-new group in the same moment; only the agent
        // carries the description. The space is looked at first.
        let mut ledger = Ledger::default();
        let mut o = Observation {
            agents: vec![grouped(
                named("a", Status::Working, true),
                "demo",
                Some("check"),
            )],
            spaces: vec![space("w1", "api")],
            terminals: BTreeMap::new(),
        };
        o.spaces[0].tokens.insert(TOKEN_GROUP.into(), "demo".into());
        run(&mut ledger, &mut o, at(1));
        assert_eq!(ledger.groups["demo"].note.as_deref(), Some("check"));
        assert_eq!(token(&o, "a", TOKEN_NOTE), Some("check"));
        run(&mut ledger, &mut o, at(2));
        assert_eq!(space_token(&o, "w1", TOKEN_NOTE), Some("check"));
    }

    #[test]
    fn case_variants_are_one_group() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            grouped(named("a", Status::Working, true), "Tooling", None),
            grouped(named("b", Status::Working, false), "tooling", None),
        ]);
        run(&mut ledger, &mut o, at(1));
        assert_eq!(ledger.groups.keys().collect::<Vec<_>>(), ["tooling"]);
    }

    #[test]
    fn an_emptied_group_is_forgotten_but_one_with_a_closed_tab_is_kept() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            grouped(named("a", Status::Working, true), "billing", None),
            grouped(named("b", Status::Working, false), "infra", None),
        ]);
        run(&mut ledger, &mut o, at(1));
        // a leaves its group; b's tab is closed.
        set(&mut o, "a", |agent| {
            agent.tokens.remove(TOKEN_GROUP);
        });
        o.agents.retain(|agent| agent.pane_id != "b");
        run(&mut ledger, &mut o, at(2));
        assert!(!ledger.groups.contains_key("billing"));
        assert!(ledger.groups.contains_key("infra"), "b may come back");
    }

    #[test]
    fn queue_and_group_changes_for_one_pane_travel_in_one_command() {
        let mut ledger = billing_ledger();
        ledger.conversations.get_mut("c").unwrap().last_status = None;
        let mut agent = named("c", Status::Blocked, false);
        agent.first_seen = true;
        let o = obs(vec![agent]);
        let out = step(&mut ledger, &o, at(5));
        assert_eq!(out.commands.len(), 1);
        let tokens = &out.commands[0].tokens;
        assert_eq!(tokens[TOKEN_GROUP].as_deref(), Some("billing"));
        assert_eq!(tokens[TOKEN_MARK].as_deref(), Some("next"));
    }

    // ---- cards ----

    use crate::card::{Card, CardView};

    /// `agent` with a card view in `lane` whose step text is `step`.
    fn carded(mut agent: AgentObs, lane: Lane, step: Option<&str>) -> AgentObs {
        agent.card = Some(CardView {
            lane,
            step: step.map(str::to_string),
        });
        agent
    }

    /// What herdr keeps of a token value: trimmed, without control characters, cut to 80
    /// characters; a value with nothing left clears the token.
    fn kept_by_herdr(value: &str) -> Option<String> {
        let kept: String = value
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        let kept = kept.trim();
        (!kept.is_empty()).then(|| kept.to_string())
    }

    /// Like `run`, but each pane token is stored the way herdr stores it.
    fn run_in_herdr(
        ledger: &mut Ledger,
        observation: &mut Observation,
        clock: Clock,
    ) -> StepOutput {
        let out = step(ledger, observation, clock);
        for command in &out.commands {
            let Target::Pane(pane) = &command.target else {
                continue;
            };
            let Some(agent) = observation
                .agents
                .iter_mut()
                .find(|agent| &agent.pane_id == pane)
            else {
                continue;
            };
            for (name, value) in &command.tokens {
                match value.as_deref().and_then(kept_by_herdr) {
                    Some(value) => agent.tokens.insert(name.clone(), value),
                    None => agent.tokens.remove(name),
                };
            }
        }
        out
    }

    #[test]
    fn a_card_that_needs_the_user_goes_in_the_quick_lane_with_its_own_step() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("y", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        o.agents.push(carded(
            named("x", Status::Done, false),
            Lane::Quick,
            Some("Approve the migration. About 5 min."),
        ));
        run(&mut ledger, &mut o, at(200));
        assert_eq!(ledger.conversations["x"].lane, Some(Lane::Quick));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
        assert_eq!(
            token(&o, "x", TOKEN_STEP),
            Some("Approve the migration. About 5 min.")
        );
        assert_eq!(token(&o, "y", TOKEN_STEP), None);
        assert_eq!(token(&o, "y", TOKEN_WAIT), Some("1"));
    }

    #[test]
    fn a_card_arriving_a_tick_late_moves_the_conversation() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(ledger.conversations["x"].lane, Some(Lane::Review));
        assert_eq!(token(&o, "x", TOKEN_STEP), Some(STEP_REVIEW));
        set(&mut o, "x", |agent| {
            agent.card = Some(CardView {
                lane: Lane::Quick,
                step: Some("Pick one. About 2 min.".into()),
            });
        });
        let out = run(&mut ledger, &mut o, at(101));
        assert_eq!(ledger.conversations["x"].lane, Some(Lane::Quick));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
        assert_eq!(token(&o, "x", TOKEN_STEP), Some("Pick one. About 2 min."));
        assert_eq!(
            out.commands,
            vec![Command {
                target: Target::Pane("x".into()),
                tokens: BTreeMap::from([(
                    TOKEN_STEP.to_string(),
                    Some("Pick one. About 2 min.".to_string())
                )]),
            }]
        );
        assert!(out.events.is_empty(), "events: {:?}", out.events);
    }

    #[test]
    fn a_card_arriving_while_the_user_looks_still_moves_the_conversation() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        // x was looked at before its card was saved: herdr calls it idle, then the card comes.
        set(&mut o, "x", |agent| agent.status = Status::Idle);
        run(&mut ledger, &mut o, at(101));
        set(&mut o, "x", |agent| {
            agent.card = Some(CardView {
                lane: Lane::Later,
                step: Some("Waiting on Sam".into()),
            });
        });
        run(&mut ledger, &mut o, at(102));
        let x = &ledger.conversations["x"];
        assert_eq!(x.lane, Some(Lane::Later));
        assert_eq!(x.waiting_since, Some(100));
        assert_eq!(token(&o, "x", TOKEN_MARK), None);
        assert_eq!(token(&o, "x", TOKEN_STEP), Some("Waiting on Sam"));
    }

    #[test]
    fn without_a_card_looking_at_a_quick_answer_keeps_it_quick() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("b", Status::Blocked, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        set(&mut o, "b", |agent| agent.status = Status::Idle);
        run(&mut ledger, &mut o, at(200));
        assert_eq!(ledger.conversations["b"].lane, Some(Lane::Quick));
        assert_eq!(token(&o, "b", TOKEN_STEP), Some(STEP_QUICK));
    }

    #[test]
    fn waiting_on_someone_else_is_not_the_users_turn() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            carded(
                named("x", Status::Done, false),
                Lane::Later,
                Some("Waiting on Sam"),
            ),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
        assert_eq!(ledger.conversations["x"].lane, Some(Lane::Later));
        assert_eq!(token(&o, "x", TOKEN_MARK), None);
        assert_eq!(token(&o, "x", TOKEN_WAIT), None);
        assert_eq!(token(&o, "x", TOKEN_STEP), Some("Waiting on Sam"));

        // Its step stays on the row while the user is in it.
        set(&mut o, "me", |agent| agent.focused = false);
        set(&mut o, "x", |agent| {
            agent.focused = true;
            agent.status = Status::Idle;
        });
        run(&mut ledger, &mut o, at(200));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("cur"));
        assert_eq!(token(&o, "x", TOKEN_STEP), Some("Waiting on Sam"));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
    }

    #[test]
    fn a_later_conversation_rejoins_the_queue_with_its_first_wait() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            carded(
                named("x", Status::Done, false),
                Lane::Later,
                Some("Waiting on Sam"),
            ),
        ]);
        run(&mut ledger, &mut o, at(100));
        o.agents.push(named("y", Status::Done, false));
        run(&mut ledger, &mut o, at(200));
        assert_eq!(token(&o, "y", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "x", TOKEN_MARK), None);

        // x's card now asks the user for something. x has waited longer, so it goes first.
        set(&mut o, "x", |agent| {
            agent.card = Some(CardView {
                lane: Lane::Review,
                step: None,
            });
        });
        run(&mut ledger, &mut o, at(300));
        assert_eq!(ledger.conversations["x"].waiting_since, Some(100));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "x", TOKEN_WAIT), Some("1"));
        assert_eq!(token(&o, "x", TOKEN_STEP), Some(STEP_REVIEW));
        assert_eq!(token(&o, "y", TOKEN_STEP), None);
    }

    #[test]
    fn the_step_text_is_not_resent_when_it_already_matches() {
        let asks = Card {
            state: Some("Needs you".into()),
            you: Some(format!(
                "Approve the migration.\n\tThen read {}and reply.\u{7}",
                "the long diff ".repeat(8)
            )),
            ..Card::default()
        }
        .view(false);
        let waits = Card {
            state: Some(format!(
                "Waiting on Sam: reply in the {}thread",
                "the tracker ".repeat(8)
            )),
            ..Card::default()
        }
        .view(false);
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
            named("w", Status::Done, false),
        ]);
        o.agents[1].card = Some(asks.clone());
        o.agents[2].card = Some(waits.clone());
        run_in_herdr(&mut ledger, &mut o, at(1));
        assert_eq!(token(&o, "x", TOKEN_STEP), asks.step.as_deref());
        assert_eq!(token(&o, "w", TOKEN_STEP), waits.step.as_deref());
        assert_eq!(
            run_in_herdr(&mut ledger, &mut o, at(2)),
            StepOutput::default()
        );
    }

    #[test]
    fn a_later_conversation_whose_card_disappears_rejoins_the_queue() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            carded(
                named("x", Status::Done, false),
                Lane::Later,
                Some("Waiting on Sam"),
            ),
        ]);
        run(&mut ledger, &mut o, at(100));
        set(&mut o, "x", |agent| agent.status = Status::Idle);
        run(&mut ledger, &mut o, at(150));
        assert_eq!(token(&o, "x", TOKEN_MARK), None);
        // The card is gone: missing, unreadable, or left by an earlier turn.
        set(&mut o, "x", |agent| agent.card = None);
        run(&mut ledger, &mut o, at(200));
        let x = &ledger.conversations["x"];
        assert_eq!(x.lane, Some(Lane::Review));
        assert_eq!(x.waiting_since, Some(100));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
        assert_eq!(token(&o, "x", TOKEN_WAIT), Some("1"));
        assert_eq!(token(&o, "x", TOKEN_STEP), Some(STEP_REVIEW));
    }

    #[test]
    fn a_working_run_is_dated_by_its_first_working_step() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Working, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        run(&mut ledger, &mut o, at(150));
        assert_eq!(ledger.conversations["x"].working_since, Some(100));
        set(&mut o, "x", |agent| agent.status = Status::Done);
        run(&mut ledger, &mut o, at(200));
        assert_eq!(ledger.conversations["x"].working_since, Some(100));
        // Answered: a new run starts.
        set(&mut o, "x", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(300));
        run(&mut ledger, &mut o, at(350));
        assert_eq!(ledger.conversations["x"].working_since, Some(300));
    }

    #[test]
    fn a_review_card_with_nothing_to_do_uses_the_default_text() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            carded(named("x", Status::Done, false), Lane::Review, None),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(token(&o, "x", TOKEN_MARK), Some("next"));
        assert_eq!(
            token(&o, "x", TOKEN_STEP),
            Some("Finished \u{b7} waiting on you")
        );
    }
    fn kinds(out: &StepOutput, kind: &str) -> Vec<String> {
        out.events
            .iter()
            .filter(|event| event.kind == kind)
            .map(|event| event.conversation.clone())
            .collect()
    }

    #[test]
    fn moving_focus_logs_one_visit() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Idle, true),
            named("b", Status::Idle, false),
        ]);
        assert_eq!(kinds(&run(&mut ledger, &mut o, at(100)), "visited"), ["a"]);
        set(&mut o, "a", |agent| agent.focused = false);
        set(&mut o, "b", |agent| agent.focused = true);
        assert_eq!(kinds(&run(&mut ledger, &mut o, at(101)), "visited"), ["b"]);
        for now in 102..105 {
            assert!(kinds(&run(&mut ledger, &mut o, at(now)), "visited").is_empty());
        }
        // Focus on something that is not an agent is not a visit.
        set(&mut o, "b", |agent| agent.focused = false);
        assert!(kinds(&run(&mut ledger, &mut o, at(105)), "visited").is_empty());
    }

    #[test]
    fn a_closed_tab_logs_closed() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Idle, false),
            named("b", Status::Idle, true),
        ]);
        run(&mut ledger, &mut o, at(100));
        o.agents.remove(0);
        // Gone for a moment is not closed yet: tabs come back one by one after a restart.
        assert!(kinds(&run(&mut ledger, &mut o, at(101)), "closed").is_empty());
        assert!(kinds(
            &run(&mut ledger, &mut o, at(100 + CLOSED_AFTER_SECS)),
            "closed"
        )
        .is_empty());
        let out = run(&mut ledger, &mut o, at(101 + CLOSED_AFTER_SECS));
        assert_eq!(kinds(&out, "closed"), ["a"]);
        // The event is dated when the tab went, and it is logged once.
        assert_eq!(out.events[0].at, 101);
        assert!(kinds(&run(&mut ledger, &mut o, at(500)), "closed").is_empty());
    }

    #[test]
    fn a_tab_that_comes_back_was_not_closed() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Idle, false),
            named("b", Status::Idle, true),
        ]);
        run(&mut ledger, &mut o, at(100));
        let a = o.agents.remove(0);
        run(&mut ledger, &mut o, at(101));
        o.agents.push(a);
        run(&mut ledger, &mut o, at(110));
        o.agents.pop();
        // The wait starts again from the second time it went.
        assert!(kinds(
            &run(&mut ledger, &mut o, at(105 + CLOSED_AFTER_SECS)),
            "closed"
        )
        .is_empty());
    }

    #[test]
    fn an_empty_observation_logs_nothing() {
        let mut ledger = Ledger::default();
        let agents = vec![
            named("a", Status::Idle, false),
            named("b", Status::Idle, true),
        ];
        let mut o = obs(agents.clone());
        run(&mut ledger, &mut o, at(100));
        let mut empty = obs(Vec::new());
        for now in [101, 500, 5_000] {
            assert!(run(&mut ledger, &mut empty, at(now)).events.is_empty());
        }
        let mut o = obs(agents);
        assert!(kinds(&run(&mut ledger, &mut o, at(5_001)), "closed").is_empty());
    }

    #[test]
    fn a_conversation_that_changes_in_a_pane_is_not_closed_twice() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![agent("p", Some("old"), Status::Idle, true)]);
        run(&mut ledger, &mut o, at(100));
        // `/clear`: the same pane, a new conversation.
        set(&mut o, "p", |agent| agent.conversation = Some("new".into()));
        run(&mut ledger, &mut o, at(101));
        let out = run(&mut ledger, &mut o, at(101 + CLOSED_AFTER_SECS));
        assert_eq!(kinds(&out, "closed"), ["old"]);
        assert!(kinds(&run(&mut ledger, &mut o, at(900)), "closed").is_empty());
    }
    const NOW: u64 = 100 * 86_400;

    /// An idle, unfocused agent whose transcript last changed `days` days before `NOW`.
    fn old(name: &str, days: u64) -> AgentObs {
        let mut agent = named(name, Status::Idle, false);
        agent.last_activity = Some(NOW - days * 86_400);
        agent
    }

    fn plain_space(id: &str) -> SpaceObs {
        SpaceObs {
            workspace_id: id.into(),
            label: id.into(),
            tokens: Tokens::new(),
            first_seen: false,
        }
    }

    /// An observation with two spaces, a focused agent `me`, and these agents. A first step
    /// has been run on a ledger where none of them is backlog.
    fn sweeping(agents: Vec<AgentObs>) -> (Ledger, Observation) {
        let mut ledger = Ledger::default();
        let mut all = vec![named("me", Status::Working, true)];
        all.extend(agents);
        let mut o = obs(all);
        o.spaces = vec![plain_space("w1"), plain_space("w2")];
        run(&mut ledger, &mut o, at(NOW));
        for entry in ledger.conversations.values_mut() {
            entry.backlog = false;
        }
        run(&mut ledger, &mut o, at(NOW));
        (ledger, o)
    }

    /// `(pane, rank)` for every agent with a sweep rank, by rank.
    fn ranks(o: &Observation) -> Vec<(String, String)> {
        let mut ranks: Vec<_> = o
            .agents
            .iter()
            .filter_map(|agent| {
                let rank = agent.tokens.get(TOKEN_SWEEP)?;
                Some((agent.pane_id.clone(), rank.clone()))
            })
            .collect();
        ranks.sort_by(|a, b| a.1.cmp(&b.1));
        ranks
    }

    fn notice(o: &Observation, space: usize) -> Option<&str> {
        o.spaces[space].tokens.get(TOKEN_NOTICE).map(String::as_str)
    }

    #[test]
    fn old_idle_conversations_are_ranked_oldest_first() {
        let (_, o) = sweeping(vec![old("a", 3), old("b", 5), old("c", 2)]);
        assert_eq!(ranks(&o), [pair("b", "1"), pair("a", "2"), pair("c", "3")]);
        assert_eq!(notice(&o, 0), Some("3 to sweep"));
        assert_eq!(notice(&o, 1), None);
    }

    #[test]
    fn the_batch_stops_at_five() {
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let agents = names
            .iter()
            .zip(2..)
            .map(|(name, days)| old(name, days))
            .collect();
        let (_, o) = sweeping(agents);
        assert_eq!(ranks(&o).len(), SWEEP_BATCH);
        assert_eq!(ranks(&o)[0], pair("h", "1"));
        assert_eq!(notice(&o, 0), Some("5 to sweep"));
    }

    #[test]
    fn recent_conversations_are_left_alone_unless_backlog() {
        let mut recent = named("new", Status::Idle, false);
        recent.last_activity = Some(NOW - 3_600);
        let mut backlog = named("bl", Status::Idle, false);
        backlog.last_activity = Some(NOW - 3_600);
        let (mut ledger, mut o) = sweeping(vec![recent, backlog]);
        assert!(ranks(&o).is_empty());
        assert_eq!(notice(&o, 0), None);
        ledger.conversations.get_mut("bl").unwrap().backlog = true;
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o), [pair("bl", "1")]);
    }

    #[test]
    fn working_blocked_and_focused_are_never_candidates() {
        let mut working = old("w", 5);
        working.status = Status::Working;
        let mut blocked = old("b", 5);
        blocked.status = Status::Blocked;
        let mut unknown = old("u", 5);
        unknown.status = Status::Unknown;
        let mut done = old("d", 5);
        done.status = Status::Done;
        let (mut ledger, mut o) = sweeping(vec![working, blocked, unknown, done]);
        // A finished turn can be swept; the others cannot.
        assert_eq!(ranks(&o), [pair("d", "1")]);
        // The pane the user is in is never offered, however old.
        set(&mut o, "me", |agent| {
            agent.status = Status::Idle;
            agent.last_activity = Some(NOW - 9 * 86_400);
        });
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o), [pair("d", "1")]);
    }

    #[test]
    fn unknown_activity_is_never_a_candidate() {
        // A session just started has no transcript yet. It is idle at first sight, so it is
        // marked backlog, but it is not old work and must not be offered.
        let unknown = named("u", Status::Idle, false);
        let (mut ledger, mut o) = sweeping(vec![unknown, old("a", 9)]);
        ledger.conversations.get_mut("u").unwrap().backlog = true;
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o), [pair("a", "1")]);
        assert_eq!(notice(&o, 0), Some("1 to sweep"));
    }

    #[test]
    fn an_agent_with_no_conversation_id_is_never_swept() {
        let mut nameless = agent("p9", None, Status::Idle, false);
        nameless.last_activity = Some(NOW - 9 * 86_400);
        let (_, o) = sweeping(vec![nameless]);
        assert!(ranks(&o).is_empty());
    }

    #[test]
    fn a_swept_token_records_the_day_and_clears_the_backlog() {
        let (mut ledger, mut o) = sweeping(vec![old("a", 5), old("b", 4)]);
        ledger.conversations.get_mut("a").unwrap().backlog = true;
        set(&mut o, "a", |agent| {
            agent.tokens.insert(TOKEN_SWEPT.into(), "1".into());
        });
        let out = run(&mut ledger, &mut o, at(NOW));
        let entry = &ledger.conversations["a"];
        assert_eq!((entry.swept_on, entry.backlog), (Some(at(NOW).day), false));
        assert_eq!(kinds(&out, "swept"), ["a"]);
        assert_eq!(token(&o, "a", TOKEN_SWEPT), None);
        assert_eq!(ranks(&o), [pair("b", "1")]);
        assert_eq!(notice(&o, 0), Some("1 to sweep"));
        // Seen again on the next step, it is not logged twice.
        assert!(kinds(&run(&mut ledger, &mut o, at(NOW + 1)), "swept").is_empty());
    }

    #[test]
    fn swept_today_shrinks_the_batch() {
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let agents = names
            .iter()
            .zip(2..)
            .map(|(name, days)| old(name, days))
            .collect();
        let (mut ledger, mut o) = sweeping(agents);
        let mark = |o: &mut Observation, names: &[&str]| {
            for name in names {
                set(o, name, |agent| {
                    agent.tokens.insert(TOKEN_SWEPT.into(), "1".into());
                });
            }
        };
        mark(&mut o, &["h", "g"]);
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o), [pair("f", "1"), pair("e", "2"), pair("d", "3")]);
        assert_eq!(notice(&o, 0), Some("3 to sweep"));
        mark(&mut o, &["f", "e", "d"]);
        run(&mut ledger, &mut o, at(NOW));
        assert!(ranks(&o).is_empty());
        assert_eq!(notice(&o, 0), None);
    }

    #[test]
    fn a_swept_conversation_rests_for_seven_days() {
        let (mut ledger, mut o) = sweeping(vec![old("a", 5)]);
        let today = at(NOW).day;
        ledger.conversations.get_mut("a").unwrap().swept_on = Some(today - (SWEEP_REST_DAYS - 1));
        run(&mut ledger, &mut o, at(NOW));
        assert!(ranks(&o).is_empty());
        ledger.conversations.get_mut("a").unwrap().swept_on = Some(today - SWEEP_REST_DAYS);
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o), [pair("a", "1")]);
    }

    #[test]
    fn answering_a_swept_conversation_ends_its_rest() {
        let (mut ledger, mut o) = sweeping(vec![old("a", 5)]);
        ledger.conversations.get_mut("a").unwrap().swept_on = Some(at(NOW).day);
        set(&mut o, "a", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ledger.conversations["a"].swept_on, None);
    }

    #[test]
    fn the_notice_is_cleared_when_nothing_is_left() {
        let (mut ledger, mut o) = sweeping(vec![old("a", 5)]);
        assert_eq!(notice(&o, 0), Some("1 to sweep"));
        // A stale notice on another space goes too.
        o.spaces[1]
            .tokens
            .insert(TOKEN_NOTICE.into(), "9 to sweep".into());
        set(&mut o, "a", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!((notice(&o, 0), notice(&o, 1)), (None, None));
        assert!(ranks(&o).is_empty());
    }

    #[test]
    fn ranks_are_only_sent_when_they_change() {
        let (mut ledger, mut o) = sweeping(vec![old("a", 5), old("b", 4)]);
        let out = run(&mut ledger, &mut o, at(NOW + 1));
        let resent = out.commands.iter().any(|command| {
            command.tokens.contains_key(TOKEN_SWEEP) || command.tokens.contains_key(TOKEN_NOTICE)
        });
        assert!(!resent, "{:?}", out.commands);
    }
    // ---- found by the whole-branch review of plan 5 ----

    #[test]
    fn a_closed_conversation_stops_waiting() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("x", Status::Done, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert!(ledger.conversations["x"].waiting_since.is_some());
        o.agents.retain(|agent| agent.pane_id != "x");
        run(&mut ledger, &mut o, at(101));
        run(&mut ledger, &mut o, at(101 + CLOSED_AFTER_SECS));
        let entry = &ledger.conversations["x"];
        assert_eq!(
            (entry.waiting_since, entry.lane, entry.seen),
            (None, None, false)
        );
        // Reopened later, it is not waiting with its old time.
        o.agents.push(named("x", Status::Idle, false));
        let out = run(&mut ledger, &mut o, at(9_000));
        assert_eq!(ledger.conversations["x"].waiting_since, None);
        assert!(kinds(&out, "waiting").is_empty());
    }

    #[test]
    fn a_gap_in_watching_does_not_count_towards_closed() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("a", Status::Idle, false),
            named("b", Status::Idle, true),
        ]);
        run(&mut ledger, &mut o, at(100));
        let a = o.agents.remove(0);
        run(&mut ledger, &mut o, at(101));
        assert_eq!(ledger.conversations["a"].gone_since, Some(101));
        // herdr shows nothing (it is restarting): the clock is forgotten.
        run(&mut ledger, &mut obs(Vec::new()), at(102));
        assert_eq!(ledger.conversations["a"].gone_since, None);
        // Tabs come back one by one, long after: `a` is late but not closed.
        let out = run(&mut ledger, &mut o, at(50_000));
        assert!(kinds(&out, "closed").is_empty());
        o.agents.push(a);
        assert!(kinds(&run(&mut ledger, &mut o, at(50_010)), "closed").is_empty());
        // The daemon forgets the clock too when it loses herdr or starts.
        o.agents.pop();
        run(&mut ledger, &mut o, at(50_020));
        forget_absences(&mut ledger);
        assert_eq!(ledger.conversations["a"].gone_since, None);
    }

    #[test]
    fn a_first_sight_and_a_first_message_are_logged() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Idle, true),
            named("old", Status::Idle, false),
            agent("p9", None, Status::Idle, false),
        ]);
        let out = run(&mut ledger, &mut o, at(100));
        // Every conversation is logged once when Ring first sees it; a tab with no id is not.
        assert_eq!(kinds(&out, "opened"), ["me", "old"]);
        assert!(kinds(&run(&mut ledger, &mut o, at(101)), "opened").is_empty());
        // A message to a conversation that was not waiting is still the user moving it.
        set(&mut o, "old", |agent| agent.status = Status::Working);
        assert_eq!(
            kinds(&run(&mut ledger, &mut o, at(102)), "answered"),
            ["old"]
        );
        assert!(kinds(&run(&mut ledger, &mut o, at(103)), "answered").is_empty());
        // Ending the turn and answering again is one more.
        set(&mut o, "old", |agent| agent.status = Status::Done);
        run(&mut ledger, &mut o, at(104));
        set(&mut o, "old", |agent| agent.status = Status::Working);
        assert_eq!(
            kinds(&run(&mut ledger, &mut o, at(105)), "answered"),
            ["old"]
        );
    }

    #[test]
    fn the_daily_limit_counts_closed_and_answered_ones() {
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let agents = names
            .iter()
            .zip(2..)
            .map(|(name, days)| old(name, days))
            .collect();
        let (mut ledger, mut o) = sweeping(agents);
        assert_eq!(ranks(&o).len(), 5);
        // `h` is closed from the sweep: the popup leaves its id on the first space.
        o.agents.retain(|agent| agent.pane_id != "h");
        o.spaces[0].tokens.insert(TOKEN_SWEPT.into(), "h".into());
        let out = run(&mut ledger, &mut o, at(NOW));
        assert_eq!(kinds(&out, "swept"), ["h"]);
        assert!(!o.spaces[0].tokens.contains_key(TOKEN_SWEPT));
        assert_eq!(ranks(&o).len(), 4);
        assert_eq!(notice(&o, 0), Some("4 to sweep"));
        // `g` is kept, then answered: its slot is still used.
        set(&mut o, "g", |agent| {
            agent.tokens.insert(TOKEN_SWEPT.into(), "1".into());
        });
        run(&mut ledger, &mut o, at(NOW));
        set(&mut o, "g", |agent| agent.status = Status::Working);
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o).len(), 3);
        // The same id seen twice counts once, and tomorrow the count starts again.
        o.spaces[0].tokens.insert(TOKEN_SWEPT.into(), "h".into());
        run(&mut ledger, &mut o, at(NOW));
        assert_eq!(ranks(&o).len(), 3);
        run(&mut ledger, &mut o, at(NOW + 86_400));
        assert_eq!(ranks(&o).len(), 5);
    }

    #[test]
    fn a_moved_row_does_not_carry_its_old_groups_description() {
        let mut ledger = Ledger::default();
        let mut a = named("a", Status::Idle, false);
        a.tokens.insert(TOKEN_GROUP.into(), "Acme".into());
        a.tokens.insert(TOKEN_NOTE.into(), "client work".into());
        let mut o = obs(vec![named("me", Status::Working, true), a]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(ledger.groups["acme"].note.as_deref(), Some("client work"));
        // What `ring sweep` sends for a move: the new group, and no description.
        set(&mut o, "a", |agent| {
            agent.tokens.insert(TOKEN_GROUP.into(), "later".into());
            agent.tokens.remove(TOKEN_NOTE);
        });
        run(&mut ledger, &mut o, at(101));
        assert_eq!(ledger.groups["later"].note, None);
        assert_eq!(token(&o, "a", TOKEN_NOTE), None);
    }
    // ---- a chat that asks the user something is in the queue, however Ring met it ----

    /// An idle agent whose last message, at `at`, asks the user something.
    fn asking(name: &str, at: u64) -> AgentObs {
        let mut agent = named(name, Status::Idle, false);
        agent.last_activity = Some(at);
        agent.unanswered = true;
        agent
    }

    #[test]
    fn an_idle_chat_that_asks_enters_the_queue_at_first_sight() {
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            asking("q", 40),
            named("plain", Status::Idle, false),
        ]);
        let out = run(&mut ledger, &mut o, at(100));
        let entry = &ledger.conversations["q"];
        // It has waited since its question, not since Ring met it.
        assert_eq!(
            (entry.waiting_since, entry.lane),
            (Some(40), Some(Lane::Quick))
        );
        assert!(!entry.backlog && !entry.seen);
        assert_eq!(kinds(&out, "waiting"), ["q"]);
        assert_eq!(marks(&o), vec![pair("me", "cur"), pair("q", "next")]);
        assert_eq!(token(&o, "q", TOKEN_STEP), Some("Needs your answer"));
        // One that asks nothing is still left to the sweep.
        assert!(ledger.conversations["plain"].backlog);
        assert_eq!(ledger.conversations["plain"].waiting_since, None);
        // It is one wait: nothing new on the next step.
        assert!(run(&mut ledger, &mut o, at(101)).events.is_empty());
    }

    #[test]
    fn a_chat_ring_already_knows_as_backlog_enters_when_it_asks() {
        // The ledger already holds it as idle backlog (met by an earlier build).
        let mut ledger = Ledger::default();
        let mut o = obs(vec![
            named("me", Status::Working, true),
            named("q", Status::Idle, false),
        ]);
        run(&mut ledger, &mut o, at(100));
        assert!(ledger.conversations["q"].backlog);
        set(&mut o, "q", |agent| {
            agent.unanswered = true;
            agent.last_activity = Some(40);
        });
        run(&mut ledger, &mut o, at(200));
        let entry = &ledger.conversations["q"];
        assert_eq!((entry.waiting_since, entry.backlog), (Some(40), false));
        // Looked at without answering: it stays waiting, marked seen.
        set(&mut o, "me", |agent| agent.focused = false);
        set(&mut o, "q", |agent| agent.focused = true);
        run(&mut ledger, &mut o, at(201));
        run(&mut ledger, &mut o, at(202));
        let entry = &ledger.conversations["q"];
        assert_eq!((entry.waiting_since, entry.seen), (Some(40), true));
    }

    #[test]
    fn an_unknown_question_time_counts_from_now() {
        let mut ledger = Ledger::default();
        let mut q = asking("q", 0);
        q.last_activity = None;
        let mut o = obs(vec![named("me", Status::Working, true), q]);
        run(&mut ledger, &mut o, at(100));
        assert_eq!(ledger.conversations["q"].waiting_since, Some(100));
    }
    // ---- "next" goes round every chat that waits, not back and forth between two ----

    #[test]
    fn next_goes_round_all_the_chats_that_were_looked_at() {
        // Three chats wait: one in the quick lane and two for review. The user keeps pressing
        // "next" and answers nothing.
        let mut ledger = Ledger::default();
        let mut quick = named("q", Status::Blocked, false);
        quick.lane = Lane::Quick;
        let mut o = obs(vec![
            quick,
            named("r1", Status::Done, true),
            named("r2", Status::Done, false),
        ]);
        let mut now = 100;
        run(&mut ledger, &mut o, at(now));
        let mut visited = Vec::new();
        for _ in 0..9 {
            let next = marks(&o)
                .into_iter()
                .find(|(_, mark)| mark == "next")
                .map(|(pane, _)| pane)
                .expect("something is next");
            visited.push(next.clone());
            for agent in &mut o.agents {
                agent.focused = agent.pane_id == next;
                // Looked at: herdr shows a finished turn as idle once it has been seen.
                if agent.focused && agent.status == Status::Done {
                    agent.status = Status::Idle;
                }
            }
            now += 10;
            run(&mut ledger, &mut o, at(now));
        }
        // The quick one comes first, unseen ones before seen ones; after that every three
        // presses reach all three chats.
        assert_eq!(visited[0], "q");
        for window in visited.windows(3).skip(2) {
            let mut seen: Vec<&String> = window.iter().collect();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), 3, "{visited:?}");
        }
    }
}

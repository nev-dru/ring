//! The long-running part of the brain, and the only writer of the ledger.
//!
//! Twice a second it looks at herdr, runs the rules, saves the ledger if it changed and sends
//! the token changes. It holds a lock file so there is never more than one per session, and
//! it exits by itself once herdr has been gone for a while.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::engine::{forget_absences, key_of, step, Clock, StepOutput, TOKEN_GROUP};
use crate::herdr::{Herdr, HerdrError};
use crate::hook;
use crate::ledger::{self, Ledger};
use crate::model::{Observation, Status};
use crate::paths::Paths;
use crate::tags::TOKEN_TAGS;
use crate::transcript;

#[derive(Clone, Copy, Debug)]
pub struct DaemonConfig {
    /// How often to look at herdr.
    pub poll: Duration,
    /// How long herdr may stay unreachable before the daemon exits.
    pub give_up_after: Duration,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        DaemonConfig {
            poll: Duration::from_millis(500),
            give_up_after: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Exit {
    /// Another daemon already serves this session; this one wrote nothing.
    AlreadyRunning,
    /// herdr stayed unreachable for `give_up_after`.
    ServerGone,
}

/// Which rows the daemon has seen carrying a group token since herdr last started.
///
/// This is what tells "the group was removed" from "the group has not been put back yet". A
/// missing token is a removal only on a row that was seen with the token before. A row is a
/// tab plus its ledger key, so a conversation reopened in a new tab, or one whose id arrives
/// late, starts over; so does everything when herdr restarts.
#[derive(Default)]
pub struct Seen {
    carried: BTreeSet<String>,
    terminals: BTreeMap<String, String>,
    /// Where each conversation's transcript is, or that it was not found, and when that was
    /// last looked up. Kept across herdr restarts: transcripts do not move.
    transcripts: BTreeMap<String, (Option<PathBuf>, u64)>,
    /// Each conversation's last message time and whether that message asks the user
    /// something, with the file date they were read at: the transcript is read again only
    /// when its file changes.
    activity: BTreeMap<String, (u64, Option<u64>, bool)>,
}

impl Seen {
    /// Set `first_seen` on every row not yet seen carrying a group token, and update what has
    /// been seen from this observation.
    pub fn mark(&mut self, obs: &mut Observation) {
        // herdr gives each pane a new terminal id when it restarts.
        let restarted = obs.terminals.iter().any(|(pane, terminal)| {
            self.terminals
                .get(pane)
                .is_some_and(|known| known != terminal)
        });
        if restarted {
            self.carried.clear();
        }
        self.terminals.clone_from(&obs.terminals);

        let mut present = BTreeSet::new();
        for agent in &mut obs.agents {
            let row = format!("agent:{}:{}", agent.pane_id, key_of(agent));
            agent.first_seen = !self.carried.contains(&row);
            if agent.tokens.contains_key(TOKEN_GROUP) || agent.tokens.contains_key(TOKEN_TAGS) {
                self.carried.insert(row.clone());
            }
            present.insert(row);
        }
        for space in &mut obs.spaces {
            let row = format!("space:{}", space.workspace_id);
            space.first_seen = !self.carried.contains(&row);
            if space.tokens.contains_key(TOKEN_GROUP) || space.tokens.contains_key(TOKEN_TAGS) {
                self.carried.insert(row.clone());
            }
            present.insert(row);
        }
        // A row that has gone is forgotten, so it starts over if it comes back.
        self.carried.retain(|row| present.contains(row));
    }

    /// herdr went away: every row will have lost its tokens when it returns.
    pub fn forget(&mut self) {
        self.carried.clear();
        self.terminals.clear();
    }
}

/// Run until herdr has been unreachable for `give_up_after`.
pub fn run(paths: &Paths, config: DaemonConfig) -> Exit {
    // The lock is held for the life of the process, so a second daemon stops here.
    let _ = std::fs::create_dir_all(&paths.config_dir);
    let Ok(lock) = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&paths.lock)
    else {
        return Exit::AlreadyRunning;
    };
    if lock.try_lock().is_err() {
        return Exit::AlreadyRunning;
    }
    // The lock file carries this process id, so `ring stop` and `ring reset` can end it.
    let _ = lock.set_len(0);
    let _ = write!(&lock, "{}", std::process::id());

    let mut ledger = ledger::load(&paths.ledger);
    forget_absences(&mut ledger);
    import_interim(&mut ledger, paths);
    let herdr = Herdr::new(paths.socket.clone());
    let mut met = Seen::default();
    let mut unreachable_since = Some(Instant::now());
    loop {
        match tick(&herdr, &mut ledger, &mut met, paths, clock_now()) {
            Ok(_) => unreachable_since = None,
            // Whether herdr is gone or answered nonsense, treat it as a gap: when it is back,
            // every row is met afresh and gets its tokens restored.
            Err(_) => {
                met.forget();
                forget_absences(&mut ledger);
                let since = unreachable_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= config.give_up_after {
                    return Exit::ServerGone;
                }
            }
        }
        std::thread::sleep(config.poll);
    }
}

/// Bring in the interim Python driver's groups, once: the file is renamed afterwards.
fn import_interim(ledger: &mut Ledger, paths: &Paths) {
    let Ok(text) = std::fs::read_to_string(&paths.interim) else {
        return;
    };
    ledger::import_interim(ledger, &text);
    let _ = ledger::save(ledger, &paths.ledger);
    let mut name = paths.interim.file_name().unwrap_or_default().to_os_string();
    name.push(".imported");
    let _ = std::fs::rename(&paths.interim, paths.interim.with_file_name(name));
}

/// One turn of the loop: observe, run the rules, save, send, log.
pub fn tick(
    herdr: &Herdr,
    ledger: &mut Ledger,
    met: &mut Seen,
    paths: &Paths,
    clock: Clock,
) -> Result<StepOutput, HerdrError> {
    let mut obs = herdr.observe()?;
    met.mark(&mut obs);
    attach_cards(&mut obs, ledger, paths);
    attach_activity(&mut obs, paths, met, clock.now);
    let before = ledger.clone();
    let out = step(ledger, &obs, clock);
    if *ledger != before {
        let _ = ledger::save(ledger, &paths.ledger);
    }
    for command in &out.commands {
        // A change that fails to send is not retried here: the next tick sees the tokens
        // still wrong and sends it again.
        let _ = herdr.apply(command);
    }
    append_events(&out, paths);
    Ok(out)
}

/// Give each agent the card its conversation's last turn saved, as the queue reads it.
///
/// An agent in the middle of a turn gets none, because the saved card describes an earlier
/// turn. That covers an agent that is working or at a permission prompt, and a prompt that was
/// looked at but not answered. A card saved before the agent's latest working run began, such
/// as after an interrupted turn, is from an earlier turn too. A card file that cannot be read
/// counts as no card.
fn attach_cards(obs: &mut Observation, ledger: &Ledger, paths: &Paths) {
    for agent in &mut obs.agents {
        let Some(conversation) = agent.conversation.as_deref() else {
            continue;
        };
        let entry = ledger.conversations.get(conversation);
        let mid_turn = match agent.status {
            Status::Working | Status::Blocked => true,
            // The turn ended: its card has just been saved.
            Status::Done => false,
            Status::Idle | Status::Unknown => entry.is_some_and(|entry| entry.prompted),
        };
        if mid_turn {
            continue;
        }
        let since = entry.and_then(|entry| entry.working_since);
        agent.card = hook::load_card(paths, conversation)
            .filter(|saved| since.is_none_or(|since| saved.at >= since))
            .map(|saved| saved.card.view(false));
    }
}

/// How long before a transcript that was not found is looked for again.
pub const LOOK_AGAIN_SECS: u64 = 30;

/// The transcript of a conversation: the one its saved card names, else the one in Claude's
/// projects folder. Nothing under a `subagents` folder is a conversation.
pub fn transcript_of(paths: &Paths, conversation: &str) -> Option<PathBuf> {
    let named = hook::load_card(paths, conversation)
        .and_then(|saved| saved.transcript_path)
        .map(PathBuf::from)
        .filter(|path| {
            path.is_file()
                && !path
                    .components()
                    .any(|part| part.as_os_str() == "subagents")
        });
    named.or_else(|| transcript::locate(&paths.projects_dir, conversation))
}

/// Give each agent the time of the last message in its conversation (the sweep's measure of
/// "untouched") and whether that message left the user a question. The transcript is looked up once and remembered, and read again only when its
/// file changes; a missing one is looked for again every `LOOK_AGAIN_SECS`, not on every poll.
fn attach_activity(obs: &mut Observation, paths: &Paths, met: &mut Seen, now: u64) {
    for agent in &mut obs.agents {
        let Some(conversation) = agent.conversation.as_deref() else {
            continue;
        };
        let known = met.transcripts.get(conversation);
        let mut path = known.and_then(|(path, _)| path.clone());
        let mut changed = path.as_deref().and_then(transcript::modified);
        let look = match known {
            None => true,
            // The remembered file has gone: look at once.
            Some((Some(_), _)) => changed.is_none(),
            Some((None, checked)) => now.saturating_sub(*checked) >= LOOK_AGAIN_SECS,
        };
        if look {
            path = transcript_of(paths, conversation);
            changed = path.as_deref().and_then(transcript::modified);
            met.transcripts
                .insert(conversation.to_string(), (path.clone(), now));
        }
        (agent.last_activity, agent.unanswered) = match (path, changed) {
            (Some(path), Some(changed)) => match met.activity.get(conversation) {
                Some((read_at, activity, asks)) if *read_at == changed => (*activity, *asks),
                _ => {
                    let activity = transcript::last_message_at(&path);
                    // Claude spoke last, and what it said asks the user something.
                    let asks = transcript::last_said(&path).is_some_and(|said| {
                        said.role == transcript::Role::Claude && crate::card::asks(&said.text)
                    });
                    met.activity
                        .insert(conversation.to_string(), (changed, activity, asks));
                    (activity, asks)
                }
            },
            _ => (None, false),
        };
    }
}

fn append_events(out: &StepOutput, paths: &Paths) {
    if out.events.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.events)
    else {
        return;
    };
    for event in &out.events {
        if let Ok(line) = serde_json::to_string(event) {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// The local calendar day as a number that changes at local midnight.
pub fn local_day(now: u64) -> i64 {
    let time = now as libc::time_t;
    // SAFETY: `localtime_r` writes only into the `tm` passed to it, which lives on this stack
    // frame, and reads only the `time_t` passed by reference.
    let offset = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut local).is_null() {
            0
        } else {
            local.tm_gmtoff
        }
    };
    (now as i64 + offset as i64).div_euclid(86_400)
}

/// The time now, for the rules.
pub fn clock_now() -> Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    Clock {
        now,
        day: local_day(now),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::card::CardView;
    use crate::engine::Target;
    use crate::model::Lane;
    use crate::paths::paths_from;
    use crate::testing::{temp_dir, FakeHerdr};

    fn setup(tag: &str) -> (Paths, FakeHerdr) {
        let root = temp_dir(tag);
        let paths = paths_from(Some(root.to_str().unwrap()), "/nonexistent", "test");
        let fake = FakeHerdr::start(paths.socket.clone());
        fake.agents(json!([]));
        fake.spaces(json!([]));
        (paths, fake)
    }

    fn blocked_agent() -> Value {
        json!([{"pane_id": "w1:p1", "agent_status": "blocked", "focused": false,
                "agent_session": {"value": "c1"}}])
    }

    fn quick() -> DaemonConfig {
        DaemonConfig {
            poll: Duration::from_millis(20),
            give_up_after: Duration::from_millis(300),
        }
    }

    fn clock() -> Clock {
        Clock { now: 1_000, day: 3 }
    }

    /// Wait until `ready` is true, or fail after two seconds.
    fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_tick_saves_the_ledger_and_sends_the_tokens() {
        let (paths, fake) = setup("tick");
        fake.agents(blocked_agent());
        let herdr = Herdr::new(paths.socket.clone());
        let mut ledger = Ledger::default();
        tick(&herdr, &mut ledger, &mut Seen::default(), &paths, clock()).unwrap();
        let saved = ledger::load(&paths.ledger);
        assert_eq!(saved.conversations["c1"].waiting_since, Some(1_000));
        let sent = fake.requests_for("pane.report_metadata");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["params"]["pane_id"], "w1:p1");
        assert_eq!(sent[0]["params"]["tokens"]["ring_mark"], "next");
    }

    #[test]
    fn events_are_appended_one_json_object_per_line() {
        let (paths, fake) = setup("events");
        fake.agents(blocked_agent());
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut met) = (Ledger::default(), Seen::default());
        tick(&herdr, &mut ledger, &mut met, &paths, clock()).unwrap();
        let lines = |paths: &Paths| -> Vec<Value> {
            std::fs::read_to_string(&paths.events)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        assert_eq!(
            lines(&paths),
            vec![
                json!({"at": 1_000, "kind": "waiting", "conversation": "c1"}),
                json!({"at": 1_000, "kind": "opened", "conversation": "c1"}),
            ]
        );
        // herdr now shows the tokens the first tick sent; nothing new happens.
        fake.agents(
            json!([{"pane_id": "w1:p1", "agent_status": "blocked", "focused": false,
            "agent_session": {"value": "c1"},
            "tokens": {"ring_mark": "next", "ring_wait": "1", "ring_step": "Needs your answer"}}]),
        );
        let out = tick(&herdr, &mut ledger, &mut met, &paths, clock()).unwrap();
        assert_eq!(out, StepOutput::default());
        assert_eq!(lines(&paths).len(), 2);
    }

    #[test]
    fn a_second_daemon_exits_at_once_and_writes_nothing() {
        let (paths, _fake) = setup("second");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        let held = std::fs::File::create(&paths.lock).unwrap();
        held.try_lock().unwrap();
        let started = Instant::now();
        assert_eq!(run(&paths, DaemonConfig::default()), Exit::AlreadyRunning);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!paths.ledger.exists());
        assert!(!paths.events.exists());
    }

    #[test]
    fn the_daemon_gives_up_when_herdr_stays_away() {
        let (paths, fake) = setup("gone");
        fake.stop();
        let started = Instant::now();
        assert_eq!(run(&paths, quick()), Exit::ServerGone);
        assert!(started.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn rows_met_after_herdr_returns_get_their_groups_back() {
        let (paths, fake) = setup("return");
        let mut remembered = Ledger::default();
        remembered
            .conversations
            .entry("c1".into())
            .or_default()
            .group = Some("billing".into());
        remembered.groups.insert(
            "billing".into(),
            ledger::GroupEntry {
                label: "billing".into(),
                note: Some("Q4".into()),
            },
        );
        ledger::save(&remembered, &paths.ledger).unwrap();
        // The tab is there, but with no tokens: herdr has just been restarted.
        fake.agents(
            json!([{"pane_id": "w1:p1", "agent_status": "working", "focused": true,
            "agent_session": {"value": "c1"}}]),
        );
        let daemon_paths = paths.clone();
        let daemon = std::thread::spawn(move || run(&daemon_paths, quick()));
        wait_for("the group to be restored", || {
            fake.requests_for("pane.report_metadata")
                .iter()
                .any(|request| request["params"]["tokens"]["ring_group"] == "billing")
        });
        let restore = &fake.requests_for("pane.report_metadata")[0]["params"]["tokens"];
        assert_eq!(restore["ring_group_note"], "Q4");
        fake.stop();
        assert_eq!(daemon.join().unwrap(), Exit::ServerGone);
        assert_eq!(
            ledger::load(&paths.ledger).conversations["c1"]
                .group
                .as_deref(),
            Some("billing"),
            "a missing token on a first sighting is not a removal"
        );
    }

    #[test]
    fn the_interim_ledger_is_imported_once() {
        let (paths, fake) = setup("interim");
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(
            &paths.interim,
            r#"{"space:w1":{"group":"demo","note":"plan one"}}"#,
        )
        .unwrap();
        fake.stop();
        assert_eq!(run(&paths, quick()), Exit::ServerGone);
        let saved = ledger::load(&paths.ledger);
        assert_eq!(saved.spaces["w1"].group.as_deref(), Some("demo"));
        assert!(!paths.interim.exists());
        assert!(paths
            .interim
            .with_file_name("ledger-interim.json.imported")
            .exists());
    }

    fn remember_billing(paths: &Paths) -> Ledger {
        let mut ledger = Ledger::default();
        ledger.conversations.entry("c1".into()).or_default().group = Some("billing".into());
        ledger.spaces.insert(
            "w1".into(),
            ledger::SpaceEntry {
                label: "api".into(),
                group: Some("billing".into()),
                note: None,
                ..ledger::SpaceEntry::default()
            },
        );
        ledger.groups.insert(
            "billing".into(),
            ledger::GroupEntry {
                label: "billing".into(),
                note: None,
            },
        );
        ledger::save(&ledger, &paths.ledger).unwrap();
        ledger
    }

    fn group_of(ledger: &Ledger) -> (Option<&str>, Option<&str>) {
        (
            ledger.conversations["c1"].group.as_deref(),
            ledger.spaces["w1"].group.as_deref(),
        )
    }

    fn restores(fake: &FakeHerdr) -> usize {
        fake.requests()
            .iter()
            .filter(|request| request["params"]["tokens"]["ring_group"] == "billing")
            .count()
    }

    fn pane(terminal: &str, grouped: bool) -> Value {
        let mut pane = json!({"pane_id": "w1:p1", "agent_status": "working", "focused": true,
            "terminal_id": terminal, "agent_session": {"value": "c1"}});
        if grouped {
            pane["tokens"] = json!({"ring_group": "billing"});
        }
        json!([pane])
    }

    fn space_row(grouped: bool) -> Value {
        let mut space = json!({"workspace_id": "w1", "label": "api"});
        if grouped {
            space["tokens"] = json!({"ring_group": "billing"});
        }
        json!([space])
    }

    #[test]
    fn a_lost_restore_is_sent_again_and_is_not_read_as_a_removal() {
        let (paths, fake) = setup("lost");
        let mut ledger = remember_billing(&paths);
        // herdr never shows the token: the restore request keeps getting lost.
        fake.agents(pane("t1", false));
        fake.spaces(space_row(false));
        let herdr = Herdr::new(paths.socket.clone());
        let mut seen = Seen::default();
        for _ in 0..3 {
            tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        }
        assert_eq!(group_of(&ledger), (Some("billing"), Some("billing")));
        assert_eq!(
            restores(&fake),
            6,
            "both rows are restored again on every tick"
        );
    }

    #[test]
    fn a_conversation_reopened_in_a_new_tab_gets_its_group_back() {
        let (paths, fake) = setup("reopen");
        let mut ledger = remember_billing(&paths);
        let herdr = Herdr::new(paths.socket.clone());
        let mut seen = Seen::default();
        fake.agents(pane("t1", true));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        // The tab is closed...
        fake.agents(json!([]));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        // ...and the conversation is resumed in a new tab, which carries no tokens.
        fake.agents(
            json!([{"pane_id": "w1:p7", "agent_status": "working", "focused": true,
            "terminal_id": "t9", "agent_session": {"value": "c1"}}]),
        );
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        assert_eq!(ledger.conversations["c1"].group.as_deref(), Some("billing"));
        let restored = fake.requests_for("pane.report_metadata");
        assert!(restored
            .iter()
            .any(|request| request["params"]["pane_id"] == "w1:p7"
                && request["params"]["tokens"]["ring_group"] == "billing"));
    }

    #[test]
    fn a_restart_too_fast_to_notice_is_detected_by_new_terminal_ids() {
        let (paths, fake) = setup("fast");
        let mut ledger = remember_billing(&paths);
        let herdr = Herdr::new(paths.socket.clone());
        let mut seen = Seen::default();
        fake.agents(pane("t1", true));
        fake.spaces(space_row(true));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        assert_eq!(restores(&fake), 0);
        // herdr was stopped and started between two polls: same ids, new terminals, no tokens.
        fake.agents(pane("t2", false));
        fake.spaces(space_row(false));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        assert_eq!(group_of(&ledger), (Some("billing"), Some("billing")));
        assert_eq!(restores(&fake), 2);
    }

    #[test]
    fn a_group_removed_by_hand_is_still_a_removal() {
        let (paths, fake) = setup("byhand");
        let mut ledger = remember_billing(&paths);
        let herdr = Herdr::new(paths.socket.clone());
        let mut seen = Seen::default();
        fake.agents(pane("t1", true));
        fake.spaces(space_row(true));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        // Same herdr, same terminals: the tokens are gone because the user removed the group.
        fake.agents(pane("t1", false));
        fake.spaces(space_row(false));
        tick(&herdr, &mut ledger, &mut seen, &paths, clock()).unwrap();
        assert_eq!(group_of(&ledger), (None, None));
        assert_eq!(restores(&fake), 0);
    }

    /// Save a card for conversation `c1` the way the stop hook does at the end of a turn that
    /// ended at `at`.
    fn save_card(paths: &Paths, message: &str, at: u64) {
        let input = json!({"session_id": "c1", "hook_event_name": "Stop",
            "last_assistant_message": message, "stop_hook_active": false})
        .to_string();
        assert_eq!(hook::stop(&input, &hook::ring_tab(paths), paths, at), None);
        assert!(hook::load_card(paths, "c1").is_some());
    }

    const NEEDS_YOU: &str = "Task:   Move totals\nResult: Wrote migration 0042.\nState:  Needs you\nYou:    Approve the migration. About 5 min.\n\n\u{23f3} approve the migration?";
    const WAITING_ON_SAM: &str =
        "Task:   Ship it\nState:  Waiting on Sam\nYou:    Nothing.\n\n\u{2705} waiting for Sam";

    fn at(now: u64) -> Clock {
        Clock { now, day: 3 }
    }

    /// The card view `attach_cards` gives the one agent herdr shows now.
    fn attached(herdr: &Herdr, ledger: &Ledger, paths: &Paths) -> Option<CardView> {
        let mut obs = herdr.observe().unwrap();
        attach_cards(&mut obs, ledger, paths);
        obs.agents[0].card.clone()
    }

    /// The value a tick set for token `name` on the agent's pane, if it set one.
    fn sent<'a>(out: &'a StepOutput, name: &str) -> Option<&'a str> {
        out.commands
            .iter()
            .filter(|command| command.target == Target::Pane("w1:p1".into()))
            .find_map(|command| command.tokens.get(name))
            .and_then(Option::as_deref)
    }

    fn agent_c1(status: &str) -> Value {
        json!([{"pane_id": "w1:p1", "agent_status": status, "focused": false,
                "agent_session": {"value": "c1"}}])
    }

    #[test]
    fn the_daemon_reads_the_card_for_a_finished_agent() {
        let (paths, fake) = setup("card");
        save_card(&paths, NEEDS_YOU, 900);
        fake.agents(agent_c1("done"));
        let herdr = Herdr::new(paths.socket.clone());
        let mut ledger = Ledger::default();
        tick(&herdr, &mut ledger, &mut Seen::default(), &paths, clock()).unwrap();
        let sent = fake.requests_for("pane.report_metadata");
        assert_eq!(sent.len(), 1);
        let tokens = &sent[0]["params"]["tokens"];
        assert_eq!(tokens["ring_step"], "Approve the migration. About 5 min.");
        assert_eq!(tokens["ring_mark"], "next");
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
    }

    #[test]
    fn a_card_is_ignored_while_the_agent_works() {
        let (paths, fake) = setup("cardwork");
        save_card(&paths, NEEDS_YOU, 900);
        fake.agents(agent_c1("working"));
        let herdr = Herdr::new(paths.socket.clone());
        tick(
            &herdr,
            &mut Ledger::default(),
            &mut Seen::default(),
            &paths,
            clock(),
        )
        .unwrap();
        assert!(fake
            .requests_for("pane.report_metadata")
            .iter()
            .all(|request| request["params"]["tokens"].get("ring_step").is_none()));
        // The card describes the turn before, so a working agent gets none; a done one does.
        let ledger = Ledger::default();
        assert_eq!(attached(&herdr, &ledger, &paths), None);
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
    }

    #[test]
    fn a_card_from_an_earlier_turn_is_ignored_once_the_agent_has_worked_again() {
        let (paths, fake) = setup("cardold");
        save_card(&paths, NEEDS_YOU, 100);
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        // A permission prompt in the middle of the new turn: the saved card is the last turn's.
        fake.agents(agent_c1("blocked"));
        assert_eq!(attached(&herdr, &ledger, &paths), None);
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(300)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
        assert_eq!(sent(&out, "ring_mark"), Some("next"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
    }

    #[test]
    fn looking_at_a_prompt_does_not_let_an_old_waiting_card_hide_it() {
        let (paths, fake) = setup("cardhide");
        save_card(&paths, WAITING_ON_SAM, 100);
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        fake.agents(agent_c1("blocked"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(300)).unwrap();
        // The user looked at the prompt and left without answering.
        fake.agents(agent_c1("idle"));
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(400)).unwrap();
        let entry = &ledger.conversations["c1"];
        assert_eq!(entry.lane, Some(Lane::Quick));
        assert_eq!(entry.waiting_since, Some(300));
        assert_eq!(sent(&out, "ring_wait"), Some("1"));
        assert_eq!(sent(&out, "ring_mark"), Some("next"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
    }

    #[test]
    fn a_card_saved_after_the_last_working_tick_counts() {
        let (paths, fake) = setup("cardnew");
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        save_card(&paths, NEEDS_YOU, 205);
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(210)).unwrap();
        assert_eq!(
            sent(&out, "ring_step"),
            Some("Approve the migration. About 5 min.")
        );
    }

    #[test]
    fn a_card_saved_while_herdr_still_shows_working_counts() {
        // herdr can go on calling an agent working for a moment after its turn ended, so a
        // working tick can come after the card of the turn that just ended.
        let (paths, fake) = setup("cardlag");
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        save_card(&paths, NEEDS_YOU, 205);
        tick(&herdr, &mut ledger, &mut seen, &paths, at(206)).unwrap();
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(207)).unwrap();
        assert_eq!(
            sent(&out, "ring_step"),
            Some("Approve the migration. About 5 min.")
        );
    }

    #[test]
    fn a_permission_prompt_never_uses_a_card() {
        // A prompt comes in the middle of a turn, so the card on file is an earlier turn's,
        // even when nothing says how old it is.
        let (paths, fake) = setup("cardprompt");
        save_card(&paths, NEEDS_YOU, 100);
        let herdr = Herdr::new(paths.socket.clone());
        let mut ledger = Ledger::default();
        fake.agents(agent_c1("blocked"));
        assert_eq!(attached(&herdr, &ledger, &paths), None);
        let out = tick(&herdr, &mut ledger, &mut Seen::default(), &paths, at(300)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
        assert_eq!(sent(&out, "ring_mark"), Some("next"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
    }

    /// Turn A ends and turn B starts with no tick in between that is not `working`, so both
    /// are one run. Card A is saved inside that run, then turn B reaches a prompt.
    fn back_to_back_turns(tag: &str) -> (Paths, FakeHerdr, Herdr, Ledger, Seen) {
        let (paths, fake) = setup(tag);
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        save_card(&paths, WAITING_ON_SAM, 205);
        tick(&herdr, &mut ledger, &mut seen, &paths, at(206)).unwrap();
        (paths, fake, herdr, ledger, seen)
    }

    #[test]
    fn a_prompt_in_a_back_to_back_turn_ignores_the_previous_card() {
        let (paths, fake, herdr, mut ledger, mut seen) = back_to_back_turns("cardb2b");
        fake.agents(agent_c1("blocked"));
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(207)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
        assert_eq!(sent(&out, "ring_wait"), Some("1"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
        // The user looked at the prompt and left without answering.
        fake.agents(agent_c1("idle"));
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(208)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
        assert_eq!(sent(&out, "ring_wait"), Some("1"));
        assert_eq!(sent(&out, "ring_mark"), Some("next"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
    }

    #[test]
    fn a_looked_at_prompt_stays_quick_across_a_daemon_restart() {
        let (paths, fake, herdr, mut ledger, mut seen) = back_to_back_turns("cardrestart");
        fake.agents(agent_c1("blocked"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(207)).unwrap();
        fake.agents(agent_c1("idle"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(208)).unwrap();
        // The daemon restarts: it knows only what the ledger file says.
        let mut ledger = ledger::load(&paths.ledger);
        assert_eq!(attached(&herdr, &ledger, &paths), None);
        let out = tick(&herdr, &mut ledger, &mut Seen::default(), &paths, at(300)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Quick));
        assert_eq!(sent(&out, "ring_wait"), Some("1"));
        assert_eq!(sent(&out, "ring_step"), Some("Needs your answer"));
    }

    #[test]
    fn cards_apply_again_after_the_prompt_is_answered() {
        let (paths, fake) = setup("cardans");
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        fake.agents(agent_c1("blocked"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(210)).unwrap();
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(220)).unwrap();
        // The turn ends normally and saves its card.
        save_card(&paths, WAITING_ON_SAM, 230);
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(231)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Later));
        assert_eq!(sent(&out, "ring_step"), Some("Waiting on Sam"));
    }

    #[test]
    fn a_prompt_answered_between_two_polls_still_lets_the_turns_card_in() {
        // The daemon never saw it work again: the prompt was answered and the turn ended
        // between two polls.
        let (paths, fake) = setup("cardquick");
        let herdr = Herdr::new(paths.socket.clone());
        let (mut ledger, mut seen) = (Ledger::default(), Seen::default());
        fake.agents(agent_c1("working"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(200)).unwrap();
        fake.agents(agent_c1("blocked"));
        tick(&herdr, &mut ledger, &mut seen, &paths, at(210)).unwrap();
        save_card(&paths, WAITING_ON_SAM, 215);
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
        let out = tick(&herdr, &mut ledger, &mut seen, &paths, at(216)).unwrap();
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Later));
        assert_eq!(sent(&out, "ring_step"), Some("Waiting on Sam"));
    }

    #[test]
    fn a_conversation_never_seen_working_uses_its_card() {
        let (paths, fake) = setup("cardnever");
        save_card(&paths, NEEDS_YOU, 100);
        let herdr = Herdr::new(paths.socket.clone());
        let mut ledger = Ledger::default();
        fake.agents(agent_c1("done"));
        assert!(attached(&herdr, &ledger, &paths).is_some());
        let out = tick(&herdr, &mut ledger, &mut Seen::default(), &paths, at(300)).unwrap();
        assert_eq!(
            sent(&out, "ring_step"),
            Some("Approve the migration. About 5 min.")
        );
        assert_eq!(ledger.conversations["c1"].working_since, None);
    }

    #[test]
    fn an_unreadable_card_file_is_ignored() {
        let (paths, fake) = setup("cardbad");
        std::fs::create_dir_all(&paths.cards_dir).unwrap();
        std::fs::write(paths.cards_dir.join("c1.json"), "not json").unwrap();
        fake.agents(agent_c1("done"));
        let herdr = Herdr::new(paths.socket.clone());
        let mut ledger = Ledger::default();
        tick(&herdr, &mut ledger, &mut Seen::default(), &paths, clock()).unwrap();
        let sent = fake.requests_for("pane.report_metadata");
        let tokens = &sent[0]["params"]["tokens"];
        assert_eq!(tokens["ring_step"], "Finished \u{b7} waiting on you");
        assert_eq!(tokens["ring_mark"], "next");
        assert_eq!(ledger.conversations["c1"].lane, Some(Lane::Review));
    }

    #[test]
    fn a_later_lane_is_saved_and_shown_without_a_wait() {
        let (paths, fake) = setup("cardlater");
        save_card(&paths, WAITING_ON_SAM, 900);
        fake.agents(agent_c1("done"));
        let herdr = Herdr::new(paths.socket.clone());
        tick(
            &herdr,
            &mut Ledger::default(),
            &mut Seen::default(),
            &paths,
            clock(),
        )
        .unwrap();
        let saved = ledger::load(&paths.ledger);
        assert_eq!(saved.conversations["c1"].lane, Some(Lane::Later));
        assert_eq!(saved.conversations["c1"].waiting_since, Some(1_000));
        let sent = fake.requests_for("pane.report_metadata");
        let tokens = &sent[0]["params"]["tokens"];
        assert_eq!(tokens["ring_step"], "Waiting on Sam");
        assert!(tokens.get("ring_wait").is_none(), "{tokens}");
        assert!(tokens.get("ring_mark").is_none(), "{tokens}");
    }

    #[test]
    fn local_day_changes_at_local_midnight() {
        // Find the next local midnight by walking forward an hour at a time, then a second.
        let start = 1_800_000_000_u64;
        let day = local_day(start);
        let mut time = start;
        while local_day(time + 3_600) == day {
            time += 3_600;
        }
        while local_day(time + 1) == day {
            time += 1;
        }
        assert_eq!(local_day(time), day);
        assert_eq!(local_day(time + 1), day + 1);
        assert_eq!(local_day(time - 3_600), day);
    }
    /// Write a transcript whose last message was at `said` and whose file is dated `modified`.
    fn transcript(path: &std::path::Path, said: u64, modified: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // 2026-11-28T00:00:00Z plus `said` seconds, which must be under a minute.
        let line = json!({"type":"assistant","timestamp":format!("2026-11-28T00:00:{said:02}Z"),
            "message":{"content":[{"type":"text","text":"done"}]}});
        std::fs::write(path, format!("{line}\n{{\"type\":\"mode\"}}\n")).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
    }

    const MIDNIGHT: u64 = 1_795_824_000;

    /// One idle agent with conversation `c1`, and a projects folder inside the test's own.
    fn idle_agent(tag: &str) -> (Paths, FakeHerdr, Observation) {
        let (mut paths, fake) = setup(tag);
        paths.projects_dir = paths.config_dir.join("projects");
        fake.agents(json!([{"pane_id": "w1:p1", "agent_status": "idle",
            "agent_session": {"value": "c1"}}]));
        let obs = Herdr::new(paths.socket.clone()).observe().unwrap();
        (paths, fake, obs)
    }

    #[test]
    fn activity_is_the_time_of_the_last_message() {
        let (paths, _fake, mut obs) = idle_agent("act");
        let file = paths.projects_dir.join("-r-a/c1.jsonl");
        // The file itself was changed much later (a resume touches it): that is not activity.
        transcript(&file, 5, MIDNIGHT + 90_000);
        let mut met = Seen::default();
        attach_activity(&mut obs, &paths, &mut met, 5_000);
        assert_eq!(obs.agents[0].last_activity, Some(MIDNIGHT + 5));
        // A new message changes the file, and the activity follows.
        transcript(&file, 30, MIDNIGHT + 95_000);
        attach_activity(&mut obs, &paths, &mut met, 5_001);
        assert_eq!(obs.agents[0].last_activity, Some(MIDNIGHT + 30));
        // The file is found once; when it goes, it is looked for again at once.
        std::fs::remove_dir_all(paths.projects_dir.join("-r-a")).unwrap();
        transcript(&paths.projects_dir.join("-r-b/c1.jsonl"), 40, 3_000);
        attach_activity(&mut obs, &paths, &mut met, 5_002);
        assert_eq!(obs.agents[0].last_activity, Some(MIDNIGHT + 40));
    }

    #[test]
    fn a_question_left_unanswered_is_noticed() {
        let (paths, _fake, mut obs) = idle_agent("asks");
        let file = paths.projects_dir.join("-r-a/c1.jsonl");
        let write = |text: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let line = json!({"type":"assistant","timestamp":"2026-11-28T00:00:05Z",
                "message":{"content":[{"type":"text","text":text}]}});
            std::fs::write(&file, format!("{line}\n")).unwrap();
        };
        let mut met = Seen::default();
        write("Do you want me to start the full fetch?");
        attach_activity(&mut obs, &paths, &mut met, 5_000);
        assert!(obs.agents[0].unanswered);
        // The user answered and Claude finished: the file changed, and so does the answer.
        write("Done.");
        let file_time = UNIX_EPOCH + Duration::from_secs(9_000);
        let handle = std::fs::File::options().write(true).open(&file).unwrap();
        handle.set_modified(file_time).unwrap();
        attach_activity(&mut obs, &paths, &mut met, 5_001);
        assert!(!obs.agents[0].unanswered);
    }

    #[test]
    fn a_cards_transcript_path_wins() {
        let (paths, _fake, mut obs) = idle_agent("actcard");
        transcript(&paths.projects_dir.join("-r-a/c1.jsonl"), 1, 1_000);
        let named = paths.config_dir.join("elsewhere/c1.jsonl");
        transcript(&named, 2, 2_000);
        let saved = hook::SavedCard {
            at: 1,
            card: crate::card::Card::default(),
            message: String::new(),
            transcript_path: Some(named.to_string_lossy().into_owned()),
        };
        std::fs::create_dir_all(&paths.cards_dir).unwrap();
        std::fs::write(
            paths.cards_dir.join("c1.json"),
            serde_json::to_string(&saved).unwrap(),
        )
        .unwrap();
        attach_activity(&mut obs, &paths, &mut Seen::default(), 5_000);
        assert_eq!(obs.agents[0].last_activity, Some(MIDNIGHT + 2));
    }

    #[test]
    fn no_transcript_is_no_activity() {
        let (paths, _fake, mut obs) = idle_agent("actnone");
        transcript(
            &paths.projects_dir.join("-r-a/x/subagents/c1.jsonl"),
            1,
            1_000,
        );
        let mut met = Seen::default();
        attach_activity(&mut obs, &paths, &mut met, 5_000);
        assert_eq!(obs.agents[0].last_activity, None);
        // A transcript that appears later is found after a short wait, not on every poll.
        transcript(&paths.projects_dir.join("-r-a/c1.jsonl"), 7, 1_500);
        attach_activity(&mut obs, &paths, &mut met, 5_001);
        assert_eq!(obs.agents[0].last_activity, None);
        attach_activity(&mut obs, &paths, &mut met, 5_000 + LOOK_AGAIN_SECS);
        assert_eq!(obs.agents[0].last_activity, Some(MIDNIGHT + 7));
        // A transcript with no message in it yet is a session that has not started.
        std::fs::write(
            paths.projects_dir.join("-r-a/c1.jsonl"),
            "{\"type\":\"mode\"}\n",
        )
        .unwrap();
        attach_activity(&mut obs, &paths, &mut met, 6_000);
        assert_eq!(obs.agents[0].last_activity, None);
    }
}

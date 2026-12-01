//! The daily sweep: the conversations left untouched longest, one card at a time, each with
//! a choice: go to it, move it to a group, close its tab, or keep it.
//!
//! The daemon picks the batch and ranks it with the `ring_sweep` token; this popup only reads
//! those ranks. What the user decides goes back through herdr: a `ring_swept` mark the daemon
//! picks up, a group token, a focus, or a closed pane. Nothing here writes the ledger.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};

use crate::cli::{card_title, herdr, report, Env};
use crate::daemon::transcript_of;
use crate::engine::{Command, Target, TOKEN_GROUP, TOKEN_NOTE, TOKEN_SWEEP, TOKEN_SWEPT};
use crate::herdr::{Herdr, HerdrError};
use crate::hook::load_card;
use crate::ledger::{normalize_name, Ledger};
use crate::model::{AgentObs, Observation, Status};
use crate::paths::Paths;
use crate::reentry;
use crate::search::age;
use crate::transcript;

/// Clears the popup before each card.
pub(crate) const CLEAR: &str = "\u{1b}[H\u{1b}[J";
const WIDTH: usize = 60;
const KEYS: &str = "g go · m move to group · x close tab · k keep · q stop";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Go,
    Move,
    Close,
    Keep,
    Stop,
}

/// The key for each choice; `q` or Esc stops. Any other key is nothing.
pub fn choice(key: u8) -> Option<Choice> {
    match key {
        b'g' => Some(Choice::Go),
        b'm' => Some(Choice::Move),
        b'x' => Some(Choice::Close),
        b'k' => Some(Choice::Keep),
        b'q' | 27 => Some(Choice::Stop),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Done {
    Went,
    Moved(String),
    Closed,
    Kept,
    Refused(String),
}

/// Send token changes for a pane or a space; `None` clears a token.
fn report_tokens(
    herdr: &Herdr,
    target: Target,
    tokens: &[(&str, Option<&str>)],
) -> Result<(), HerdrError> {
    herdr.apply(&Command {
        target,
        tokens: tokens
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.map(str::to_string)))
            .collect::<BTreeMap<_, _>>(),
    })
}

/// Why this agent's pane may not be closed now, if it may not. Only a conversation that is
/// idle or done, and that the user is not in, is closed.
fn not_closable(agent: &AgentObs) -> Option<&'static str> {
    match agent.status {
        Status::Working | Status::Blocked => Some("it is working now; not closed"),
        Status::Unknown => Some("its state is not known; not closed"),
        Status::Idle | Status::Done if agent.focused => Some("you are in it; not closed"),
        Status::Idle | Status::Done => None,
    }
}

/// Close the pane and tell the daemon, through a space, that the sweep dealt with this
/// conversation. A close that herdr refuses (for example because it would close a whole
/// worktree group) is a refusal for this card, not an error for the sweep.
fn close(
    herdr: &Herdr,
    seen: &Observation,
    agent: &AgentObs,
    conversation: &str,
) -> Result<Done, HerdrError> {
    if let Some(why) = not_closable(agent) {
        return Ok(Done::Refused(why.to_string()));
    }
    match herdr.close_pane(&agent.pane_id) {
        Ok(()) => {}
        Err(HerdrError::Protocol(message)) => {
            let message = transcript::one_line(&message);
            return Ok(Done::Refused(format!("not closed: herdr said {message}")));
        }
        Err(error) => return Err(error),
    }
    // Closing the last pane of a space closes the space, so the mark goes on another space
    // when there is one.
    let elsewhere = seen
        .spaces
        .iter()
        .find(|space| space.workspace_id != agent.workspace_id)
        .or(seen.spaces.first());
    if let Some(space) = elsewhere {
        let target = Target::Space(space.workspace_id.clone());
        let _ = report_tokens(herdr, target, &[(TOKEN_SWEPT, Some(conversation))]);
    }
    Ok(Done::Closed)
}

/// Carry out one choice on one candidate. herdr is read again first: the pane must still hold
/// that conversation, and a conversation that is working or blocked now is never closed.
pub fn act(
    herdr: &Herdr,
    pane_id: &str,
    conversation: &str,
    choice: Choice,
    group: Option<&str>,
) -> Result<Done, HerdrError> {
    let seen = herdr.observe()?;
    let Some(agent) = seen.agents.iter().find(|agent| {
        agent.pane_id == pane_id && agent.conversation.as_deref() == Some(conversation)
    }) else {
        return Ok(Done::Refused("it is no longer open".to_string()));
    };
    let swept = (TOKEN_SWEPT, Some("1"));
    let pane = || Target::Pane(pane_id.to_string());
    Ok(match (choice, group) {
        (Choice::Go, _) => {
            report_tokens(herdr, pane(), &[swept])?;
            herdr.focus_pane(pane_id)?;
            Done::Went
        }
        (Choice::Move, Some(group)) => {
            // The old group's description is cleared, or the new group would inherit it.
            let tokens = [(TOKEN_GROUP, Some(group)), (TOKEN_NOTE, None), swept];
            report_tokens(herdr, pane(), &tokens)?;
            Done::Moved(group.to_string())
        }
        (Choice::Close, _) => close(herdr, &seen, agent, conversation)?,
        (Choice::Keep, _) => {
            report_tokens(herdr, pane(), &[swept])?;
            Done::Kept
        }
        (Choice::Move, None) | (Choice::Stop, _) => Done::Refused("nothing chosen".to_string()),
    })
}

/// Today's batch: the agents the daemon ranked, in rank order.
fn batch(seen: &Observation) -> Vec<&AgentObs> {
    let mut ranked: Vec<(u32, &AgentObs)> = seen
        .agents
        .iter()
        .filter(|agent| agent.conversation.is_some())
        .filter_map(|agent| Some((agent.tokens.get(TOKEN_SWEEP)?.parse().ok()?, agent)))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, agent)| agent).collect()
}

/// One candidate's card: what Claude said, what Ring saw, and how long it has been left.
fn card_text(paths: &Paths, agent: &AgentObs, seen: &Observation, now: u64) -> String {
    let conversation = agent.conversation.as_deref().unwrap_or_default();
    let path = transcript_of(paths, conversation);
    let left = match path.as_deref().and_then(transcript::last_message_at) {
        None => "last activity unknown".to_string(),
        Some(at) => match age(now, at).as_str() {
            "now" => "last activity now".to_string(),
            ago => format!("last activity {ago} ago"),
        },
    };
    let observed = path
        .and_then(|path| std::fs::File::open(path).ok())
        .map(|file| reentry::observe_reader(std::io::BufReader::new(file)))
        .unwrap_or_default();
    let card = reentry::render_with(
        &card_title(agent, seen),
        &left,
        load_card(paths, conversation).as_ref(),
        &observed,
        WIDTH,
    );
    // The sweep prints its own keys under the card.
    card.replace(reentry::ANY_KEY_LINE, "")
}

/// The group names in the ledger, read without changing it.
fn group_names(paths: &Paths) -> Vec<String> {
    std::fs::read_to_string(&paths.ledger)
        .ok()
        .and_then(|text| serde_json::from_str::<Ledger>(&text).ok())
        .map(|ledger| {
            ledger
                .groups
                .into_values()
                .map(|group| group.label)
                .collect()
        })
        .unwrap_or_default()
}

/// Ask which group. A number picks a listed group; other text is a new name. `None` when the
/// line is empty or there is no more input: the move is cancelled.
fn ask_group(paths: &Paths, lines: &mut dyn BufRead, out: &mut dyn Write) -> Option<String> {
    let names = group_names(paths);
    for (index, name) in names.iter().enumerate() {
        let _ = writeln!(out, "  {} {}", index + 1, transcript::one_line(name));
    }
    loop {
        let _ = write!(out, "Group (number or a new name, empty to cancel): ");
        let _ = out.flush();
        let mut line = String::new();
        if lines.read_line(&mut line).unwrap_or(0) == 0 {
            return None;
        }
        let typed = line.trim_end_matches(['\n', '\r']);
        if typed.trim().is_empty() {
            return None;
        }
        // A number always means a listed group: one that is not listed is a slip, not a name.
        if let Ok(number) = typed.trim().parse::<usize>() {
            match number.checked_sub(1).and_then(|index| names.get(index)) {
                Some(name) => return Some(name.clone()),
                None => {
                    let _ = writeln!(out, "ring: no group with that number");
                    continue;
                }
            }
        }
        match normalize_name(typed).filter(|_| !typed.chars().any(char::is_control)) {
            Some(name) => return Some(name),
            None => {
                let _ = writeln!(out, "ring: not a usable group name");
            }
        }
    }
}

/// The next choice from the keyboard; keys that mean nothing are passed over. `None` when
/// there is no keyboard.
fn next_choice(keys: &mut dyn FnMut() -> Option<u8>) -> Option<Choice> {
    loop {
        if let Some(choice) = choice(keys()?) {
            return Some(choice);
        }
    }
}

fn outcome(done: &Done) -> String {
    match done {
        Done::Went => String::new(),
        Done::Moved(group) => format!("moved to {}", transcript::one_line(group)),
        Done::Closed => "closed; search finds it again (ctrl+b s)".to_string(),
        Done::Kept => "kept".to_string(),
        Done::Refused(why) => format!("ring: {why}"),
    }
}

/// What to do after one card.
enum After {
    Next(String),
    Again,
    End,
}

/// Show one card, take one choice, carry it out.
fn one_card(
    env: &Env,
    agent: &AgentObs,
    choice: Choice,
    lines: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<After, HerdrError> {
    let group = match choice {
        Choice::Stop => return Ok(After::End),
        Choice::Move => match ask_group(&env.paths, lines, out) {
            Some(group) => Some(group),
            None => return Ok(After::Again),
        },
        _ => None,
    };
    let conversation = agent.conversation.as_deref().unwrap_or_default();
    let done = act(
        &herdr(env),
        &agent.pane_id,
        conversation,
        choice,
        group.as_deref(),
    )?;
    Ok(match done {
        Done::Went => After::End,
        done => After::Next(outcome(&done)),
    })
}

fn sweep(
    env: &Env,
    keys: &mut dyn FnMut() -> Option<u8>,
    lines: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<(), HerdrError> {
    let seen = herdr(env).observe()?;
    let candidates = batch(&seen);
    if candidates.is_empty() {
        let _ = writeln!(out, "Nothing to sweep.");
        let _ = out.flush();
        keys();
        return Ok(());
    }
    let now = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |since| since.as_secs());
    let mut said = String::new();
    let mut index = 0;
    while let Some(agent) = candidates.get(index) {
        let _ = write!(out, "{CLEAR}");
        if !said.is_empty() {
            let _ = writeln!(out, "↳ {said}");
        }
        let _ = writeln!(out, "Sweep {} of {}", index + 1, candidates.len());
        let _ = out.write_all(card_text(&env.paths, agent, &seen, now).as_bytes());
        let _ = writeln!(out, "{KEYS}");
        let _ = out.flush();
        let Some(choice) = next_choice(keys) else {
            return Ok(());
        };
        match one_card(env, agent, choice, lines, out)? {
            After::End => return Ok(()),
            After::Again => said.clear(),
            After::Next(result) => {
                said = result;
                index += 1;
            }
        }
    }
    let _ = writeln!(out, "{CLEAR}↳ {said}\nSweep done.");
    let _ = out.flush();
    // Any key closes the popup, so the last result can be read.
    keys();
    Ok(())
}

/// `ring sweep`. `keys` yields key presses; `lines` answers the group question.
pub fn run(
    env: &Env,
    keys: &mut dyn FnMut() -> Option<u8>,
    lines: &mut dyn BufRead,
    out: &mut dyn Write,
) -> i32 {
    match sweep(env, keys, lines, out) {
        Ok(()) => 0,
        Err(error) => {
            let code = report(&error, out);
            let _ = out.flush();
            keys();
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::{json, Value};

    use super::*;
    use crate::card::Card;
    use crate::hook::{HookEnv, SavedCard};
    use crate::ledger::{GroupEntry, Ledger};
    use crate::paths::paths_from;
    use crate::testing::{temp_dir, FakeHerdr};

    fn agent(pane: &str, conversation: &str, rank: Option<&str>, status: &str) -> Value {
        let mut tokens = serde_json::Map::new();
        if let Some(rank) = rank {
            tokens.insert("ring_sweep".into(), json!(rank));
        }
        json!({"pane_id": pane, "agent": "claude", "agent_status": status, "tokens": tokens,
            "workspace_id": "w1", "tab_id": format!("{pane}-tab"),
            "agent_session": {"value": conversation}})
    }

    /// Three ranked agents (`c2` first, then `c1`, then `c3`) and one that is not ranked.
    fn agents() -> Value {
        json!([
            agent("w1:p1", "c1", Some("2"), "idle"),
            agent("w1:p2", "c2", Some("1"), "idle"),
            agent("w1:p3", "c3", Some("3"), "done"),
            agent("w1:p4", "c4", None, "idle"),
        ])
    }

    fn card(paths: &Paths, id: &str, task: &str) {
        let saved = SavedCard {
            at: 1,
            card: Card {
                task: Some(task.into()),
                result: Some("Wrote it".into()),
                state: Some("Done".into()),
                you: Some("Nothing".into()),
                last_line: None,
            },
            message: String::new(),
            transcript_path: None,
        };
        std::fs::create_dir_all(&paths.cards_dir).unwrap();
        std::fs::write(
            paths.cards_dir.join(format!("{id}.json")),
            serde_json::to_string(&saved).unwrap(),
        )
        .unwrap();
    }

    fn setup(tag: &str) -> (Env, FakeHerdr) {
        let root = temp_dir(tag);
        let mut paths = paths_from(Some(root.to_str().unwrap()), "/nonexistent", "t");
        paths.projects_dir = root.join("projects");
        let fake = FakeHerdr::start(paths.socket.clone());
        fake.spaces(json!([{"workspace_id": "w1", "label": "api"}]));
        fake.agents(agents());
        card(&paths, "c2", "Second task \u{1b}[2J here");
        card(&paths, "c1", "First task");
        // `c2` has a transcript; `c1` and `c3` have none.
        let transcript = paths.projects_dir.join("-r-a/c2.jsonl");
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let said = json!({"type":"assistant","timestamp":"2026-11-20T10:00:00Z",
            "message":{"content":[{"type":"text","text":"done"}]}});
        std::fs::write(&transcript, format!("{said}\n")).unwrap();
        let mut ledger = Ledger::default();
        for (key, label) in [("acme", "Acme"), ("later", "later")] {
            ledger.groups.insert(
                key.into(),
                GroupEntry {
                    label: label.into(),
                    note: None,
                },
            );
        }
        std::fs::write(&paths.ledger, serde_json::to_string(&ledger).unwrap()).unwrap();
        let env = Env {
            session: "t".into(),
            ring_herdr: root.join("no-such-ring-herdr"),
            hook_env: Some(HookEnv::default()),
            active_pane: None,
            home: root.join("home"),
            search: Some(crate::search::tests::env(&root.join("projects"))),
            paths,
        };
        (env, fake)
    }

    /// Run the sweep with these keys and these typed lines. Exit code and output without
    /// Ring's own screen-clearing code.
    fn sweep(env: &Env, keys: &str, lines: &str) -> (i32, String) {
        let mut keys: VecDeque<u8> = keys.bytes().collect();
        let mut out = Vec::new();
        let code = run(
            env,
            &mut || keys.pop_front(),
            &mut lines.as_bytes(),
            &mut out,
        );
        (code, String::from_utf8(out).unwrap().replace(CLEAR, ""))
    }

    /// The token reports sent for `pane`, merged.
    fn reported(fake: &FakeHerdr, pane: &str) -> serde_json::Map<String, Value> {
        let mut all = serde_json::Map::new();
        for request in fake.requests_for("pane.report_metadata") {
            if request["params"]["pane_id"] == pane {
                all.extend(request["params"]["tokens"].as_object().unwrap().clone());
            }
        }
        all
    }

    fn swept(fake: &FakeHerdr) -> Vec<String> {
        fake.requests_for("pane.report_metadata")
            .iter()
            .filter(|request| request["params"]["tokens"]["ring_swept"] == "1")
            .map(|request| request["params"]["pane_id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn keys_map_to_choices() {
        let map = |key: u8| choice(key);
        assert_eq!(map(b'g'), Some(Choice::Go));
        assert_eq!(map(b'm'), Some(Choice::Move));
        assert_eq!(map(b'x'), Some(Choice::Close));
        assert_eq!(map(b'k'), Some(Choice::Keep));
        assert_eq!(
            (map(b'q'), map(27)),
            (Some(Choice::Stop), Some(Choice::Stop))
        );
        assert_eq!((map(b'z'), map(b'\r'), map(b'X')), (None, None, None));
    }

    #[test]
    fn cards_are_shown_in_rank_order() {
        let (env, fake) = setup("sw-order");
        let (code, out) = sweep(&env, "kzkk", "");
        assert_eq!(code, 0);
        let first = out.find("Sweep 1 of 3").unwrap();
        let second = out.find("Sweep 2 of 3").unwrap();
        assert!(out[first..second].contains("Second task"), "{out}");
        assert!(out[second..].contains("First task"), "{out}");
        assert!(out.contains("g go · m move to group · x close tab · k keep · q stop"));
        // The sweep has its own keys: the card's "any key" line is not shown, and every line
        // fits the 64-column popup.
        assert!(!out.contains("any key"), "{out}");
        for line in out.lines() {
            assert!(line.chars().count() <= 62, "{line:?}");
        }
        assert_eq!(swept(&fake), ["w1:p2", "w1:p1", "w1:p3"]);
        assert!(out.trim_end().ends_with("Sweep done."), "{out}");
        // The unranked agent is never shown, and an unknown key showed nothing new.
        assert!(!out.contains("of 4"), "{out}");
        assert_eq!(out.matches("Sweep 2 of 3").count(), 1, "{out}");
    }

    #[test]
    fn go_marks_focuses_and_ends() {
        let (env, fake) = setup("sw-go");
        let (code, out) = sweep(&env, "gkk", "");
        assert_eq!(code, 0);
        assert_eq!(swept(&fake), ["w1:p2"]);
        assert_eq!(
            fake.requests_for("agent.focus")[0]["params"],
            json!({"target": "w1:p2"})
        );
        assert!(!out.contains("Sweep 2 of 3"), "{out}");
    }

    #[test]
    fn move_by_number_sets_the_group() {
        let (env, fake) = setup("sw-num");
        let (_, out) = sweep(&env, "mq", "2\n");
        assert!(out.contains("1 Acme") && out.contains("2 later"), "{out}");
        let sent = reported(&fake, "w1:p2");
        assert_eq!(
            (&sent["ring_group"], &sent["ring_swept"]),
            (&json!("later"), &json!("1"))
        );
        assert!(out.contains("moved to later"), "{out}");
    }

    #[test]
    fn move_to_a_new_group_normalizes_the_name() {
        let (env, fake) = setup("sw-new");
        sweep(&env, "mq", "  side   quests \n");
        assert_eq!(reported(&fake, "w1:p2")["ring_group"], json!("side quests"));
    }

    #[test]
    fn a_bad_group_name_is_refused_and_asked_again() {
        let (env, fake) = setup("sw-bad");
        let (_, out) = sweep(&env, "mq", "ungrouped\n\u{1b}[2J\nlater\n");
        assert_eq!(out.matches("not a usable group name").count(), 2, "{out}");
        assert_eq!(reported(&fake, "w1:p2")["ring_group"], json!("later"));
        assert_eq!(fake.requests_for("pane.report_metadata").len(), 1);
    }

    #[test]
    fn an_empty_group_line_cancels_the_move() {
        let (env, fake) = setup("sw-cancel");
        let (_, out) = sweep(&env, "mk", "\n");
        assert!(!reported(&fake, "w1:p2").contains_key("ring_group"));
        assert_eq!(out.matches("Sweep 1 of 3").count(), 2, "{out}");
        assert_eq!(swept(&fake), ["w1:p2"]);
        // No more input for the group question is a cancel too.
        let (env, fake) = setup("sw-eof");
        sweep(&env, "mq", "");
        assert!(fake.requests_for("pane.report_metadata").is_empty());
    }

    #[test]
    fn close_closes_the_pane() {
        let (env, fake) = setup("sw-close");
        let (_, out) = sweep(&env, "xq", "");
        assert_eq!(
            fake.requests_for("pane.close")[0]["params"],
            json!({"pane_id": "w1:p2"})
        );
        assert!(swept(&fake).is_empty());
        assert!(
            out.contains("closed; search finds it again (ctrl+b s)"),
            "{out}"
        );
    }

    #[test]
    fn close_refuses_a_conversation_that_started_working() {
        let (env, fake) = setup("sw-busy");
        let mut keys: VecDeque<u8> = "xq".bytes().collect();
        let mut out = Vec::new();
        let mut first = true;
        let mut press = || {
            // It starts working after the card was shown, before the key.
            if std::mem::take(&mut first) {
                fake.agents(json!([agent("w1:p2", "c2", Some("1"), "working")]));
            }
            keys.pop_front()
        };
        run(&env, &mut press, &mut "".as_bytes(), &mut out);
        let out = String::from_utf8(out).unwrap();
        assert!(fake.requests_for("pane.close").is_empty());
        assert!(out.contains("it is working now; not closed"), "{out}");
    }

    #[test]
    fn a_candidate_that_vanished_is_skipped() {
        let (env, fake) = setup("sw-gone");
        let mut keys: VecDeque<u8> = "kq".bytes().collect();
        let mut out = Vec::new();
        let mut first = true;
        let mut press = || {
            if std::mem::take(&mut first) {
                // The pane now holds another conversation.
                fake.agents(json!([
                    agent("w1:p2", "other", None, "idle"),
                    agent("w1:p1", "c1", Some("1"), "idle"),
                ]));
            }
            keys.pop_front()
        };
        run(&env, &mut press, &mut "".as_bytes(), &mut out);
        let out = String::from_utf8(out).unwrap();
        assert!(swept(&fake).is_empty());
        assert!(out.contains("it is no longer open"), "{out}");
        assert!(out.contains("Sweep 2 of 3"), "{out}");
    }

    // ---- found by the whole-branch review of plan 5 ----

    #[test]
    fn close_tells_the_daemon_and_only_closes_an_idle_unfocused_pane() {
        let (env, fake) = setup("sw-idle");
        sweep(&env, "xq", "");
        // The daemon is told through the first space, because the pane will be gone.
        let told = fake.requests_for("workspace.report_metadata");
        assert_eq!(told[0]["params"]["workspace_id"], json!("w1"));
        assert_eq!(told[0]["params"]["tokens"], json!({"ring_swept": "c2"}));
        for (status, focused) in [("unknown", false), ("blocked", false), ("idle", true)] {
            let (env, fake) = setup("sw-not");
            let mut one = agent("w1:p2", "c2", Some("1"), status);
            one["focused"] = json!(focused);
            fake.agents(json!([one]));
            let (_, out) = sweep(&env, "xq", "");
            assert!(
                fake.requests_for("pane.close").is_empty(),
                "{status} {focused}"
            );
            assert!(out.contains("not closed"), "{out}");
        }
    }

    #[test]
    fn a_close_is_reported_through_a_space_that_will_still_be_there() {
        // One tab per space: closing the chat closes its space, so the report must go to
        // another one.
        let (env, fake) = setup("sw-space");
        fake.spaces(json!([{"workspace_id": "w1", "label": "api"},
            {"workspace_id": "w2", "label": "web"}]));
        sweep(&env, "xq", "");
        let told = fake.requests_for("workspace.report_metadata");
        assert_eq!(told.len(), 1);
        assert_eq!(told[0]["params"]["workspace_id"], json!("w2"));
        assert_eq!(told[0]["params"]["tokens"], json!({"ring_swept": "c2"}));
    }

    #[test]
    fn a_close_that_herdr_refuses_goes_on_to_the_next_card() {
        let (env, fake) = setup("sw-refuse");
        fake.reply(
            "pane.close",
            json!({"error": {"code": "confirmation_required",
                "message": "closing this pane would close a worktree group"}}),
        );
        let (code, out) = sweep(&env, "xk", "");
        assert_eq!(code, 0);
        assert!(
            out.contains("not closed") && out.contains("worktree group"),
            "{out}"
        );
        assert!(out.contains("Sweep 2 of 3"), "{out}");
        // Nothing was counted for the pane that stayed open.
        assert!(fake.requests_for("workspace.report_metadata").is_empty());
    }

    #[test]
    fn a_move_clears_the_old_groups_description() {
        let (env, fake) = setup("sw-note");
        sweep(
            &env, "mq", "later
",
        );
        let sent = reported(&fake, "w1:p2");
        assert_eq!(sent["ring_group"], json!("later"));
        assert_eq!(sent["ring_group_note"], Value::Null);
        assert!(sent.contains_key("ring_group_note"));
    }

    #[test]
    fn a_number_that_is_not_listed_is_not_a_group() {
        let (env, fake) = setup("sw-range");
        let (_, out) = sweep(
            &env, "mq", "3
0
1
",
        );
        assert_eq!(out.matches("no group with that number").count(), 2, "{out}");
        assert_eq!(reported(&fake, "w1:p2")["ring_group"], json!("Acme"));
    }

    #[test]
    fn nothing_to_sweep_says_so() {
        let (env, fake) = setup("sw-none");
        fake.agents(json!([agent("w1:p4", "c4", None, "idle")]));
        assert_eq!(sweep(&env, "", ""), (0, "Nothing to sweep.\n".to_string()));
    }

    #[test]
    fn stop_and_no_terminal_end_quietly() {
        let (env, fake) = setup("sw-stop");
        assert_eq!(sweep(&env, "q", "").0, 0);
        assert_eq!(sweep(&env, "", "").0, 0);
        assert!(fake.requests_for("pane.report_metadata").is_empty());
        assert!(fake.requests_for("pane.close").is_empty());
    }

    #[test]
    fn the_card_says_how_long_ago_the_last_activity_was() {
        let (env, _fake) = setup("sw-age");
        let (_, out) = sweep(&env, "kkk", "");
        let second = out.find("Sweep 2 of 3").unwrap();
        // `c2`'s last message was on 2026-11-20, days ago; `c1` has no transcript.
        let first = &out[..second];
        assert!(
            first.contains("last activity ") && first.contains("d ago"),
            "{out}"
        );
        assert!(!first.contains("unknown"), "{out}");
        assert!(out[second..].contains("last activity unknown"), "{out}");
        // `c3` has no card either.
        assert!(out.contains("No card yet for this session."), "{out}");
    }

    #[test]
    fn output_holds_no_escape_codes_from_cards() {
        let (env, _fake) = setup("sw-safe");
        let (_, out) = sweep(&env, "kkk", "");
        assert!(out.contains("Second task [2J here"), "{out}");
        assert!(!out.contains('\u{1b}'), "{out:?}");
    }

    #[test]
    fn a_stopped_ring_is_reported() {
        let (env, fake) = setup("sw-down");
        fake.stop();
        let (code, out) = sweep(&env, "k", "");
        assert_eq!(code, 1);
        assert!(out.contains("ring is not running"), "{out}");
    }
}

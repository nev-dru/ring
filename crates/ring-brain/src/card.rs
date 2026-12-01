//! The task card: the contract text a session is told, and what the queue reads from a card.
//!
//! Pure: no I/O. Hooks and the daemon call `parse`, then `Card::view`.

use serde::{Deserialize, Serialize};

use crate::model::Lane;

pub const CONTRACT: &str = r##"Ring contract (the user's session manager).

End every turn with this task card, then one status line as the very last line. Write the card in ASD-STE100 Simplified Technical English: one idea per sentence, at most 20 words a sentence, active voice, no idioms, one word for one thing.

Task:   <the task, 3 to 6 words>
Result: <what changed: files, tests, MR. 1 to 3 sentences>
State:  Done | Needs you | Waiting on <who or what> | Working
You:    <the one thing the user does next, with minutes, or "Nothing.">

The last line is "✅ <a few words>" when nothing is needed from the user, including when you wait on someone else, or "⏳ <the question or the step>" when you are waiting on the user.

Between turns:
- Keep going on choices that can be undone, and say which ones you made. Stop only for what the user must decide.
- Ask questions in one batch, each with a recommended answer.
- Give each of the user's steps a size, for example "Run the install test. About 20 min."
- Do not push. Commit on this session's branch; the user pushes.
- When you wait on a person, name them and where to look: "Waiting on Sam: reply in the review thread"."##;

/// herdr cuts a token value to this many characters.
pub const STEP_MAX: usize = 80;

const STEP_ANSWER: &str = "Needs your answer";
const STEP_FINISHED: &str = "Finished \u{b7} waiting on you";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Done,
    NeedsYou,
    Waiting,
    Working,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub task: Option<String>,
    pub result: Option<String>,
    /// The text after "State:".
    pub state: Option<String>,
    pub you: Option<String>,
    /// The last non-empty line of the message.
    pub last_line: Option<String>,
}

/// What the queue needs from a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardView {
    pub lane: Lane,
    pub step: Option<String>,
}

/// The value of a field line such as `- **Task:** x`, or `None` if the line is not that field.
fn field_value<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let line = line.trim_start_matches(|c: char| c.is_whitespace() || "-*>#".contains(c));
    let head = line.get(..name.len())?;
    if !head.eq_ignore_ascii_case(name) {
        return None;
    }
    let rest = line[name.len()..].trim_start_matches('*').trim_start();
    let rest = rest.strip_prefix(':')?;
    Some(rest.trim_start_matches('*').trim())
}

fn last_field(message: &str, name: &str) -> Option<String> {
    message
        .lines()
        .filter_map(|line| field_value(line, name))
        .rfind(|value| !value.is_empty())
        .map(str::to_string)
}

/// Whether a message leaves the user with something to answer: the contract's own signs (a
/// ⏳ last line, or a state that needs the user), or, in a message with no state at all, a
/// last line that is a question.
pub fn asks(message: &str) -> bool {
    let card = parse(message);
    if card.open() {
        return true;
    }
    match card.kind() {
        Some(Kind::NeedsYou) => true,
        Some(_) => false,
        None => card
            .last_line
            .as_deref()
            .is_some_and(|line| !line.starts_with('\u{2705}') && line.trim_end().ends_with('?')),
    }
}

pub fn parse(message: &str) -> Card {
    Card {
        task: last_field(message, "Task"),
        result: last_field(message, "Result"),
        state: last_field(message, "State"),
        you: last_field(message, "You"),
        last_line: message
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .map(str::to_string),
    }
}

/// One line, no control characters, at most `STEP_MAX` characters: herdr's own token rule.
pub fn step_text(input: &str) -> Option<String> {
    let spaced: String = input
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(STEP_MAX).collect();
    let cut = cut.trim_end();
    (!cut.is_empty()).then(|| cut.to_string())
}

fn is_nothing(text: &str) -> bool {
    text.trim()
        .trim_end_matches('.')
        .eq_ignore_ascii_case("nothing")
}

/// Whether a lower-case State such as "waiting on you" or "waiting for your review" waits on
/// the user. Punctuation is ignored and only whole words count.
fn waits_on_the_user(state: &str) -> bool {
    let words: Vec<&str> = state
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    match words.as_slice() {
        ["waiting", "on" | "for", "the", "user", ..] => true,
        ["waiting", "on" | "for", object, ..] => {
            matches!(*object, "you" | "your" | "me")
        }
        _ => false,
    }
}

impl Card {
    pub fn has_state_line(&self) -> bool {
        self.state.is_some()
    }

    pub fn kind(&self) -> Option<Kind> {
        let state = self.state.as_deref()?.to_lowercase();
        Some(if state.starts_with("done") {
            Kind::Done
        } else if state.starts_with("working") {
            Kind::Working
        } else if state.starts_with("waiting") && !waits_on_the_user(&state) {
            Kind::Waiting
        } else {
            Kind::NeedsYou
        })
    }

    /// The last line starts with the waiting mark.
    pub fn open(&self) -> bool {
        self.last_line
            .as_deref()
            .is_some_and(|line| line.starts_with('\u{23f3}'))
    }

    pub fn view(&self, blocked: bool) -> CardView {
        let you = self.you.as_deref().and_then(step_text);
        let ask = || {
            let asked = you.clone().filter(|text| !is_nothing(text));
            asked.or_else(|| Some(STEP_ANSWER.to_string()))
        };
        let (lane, step) = match self.kind() {
            _ if blocked => (Lane::Quick, ask()),
            // The ⏳ last line says the session waits on the user, whatever the State says.
            _ if self.open() => (Lane::Quick, ask()),
            Some(Kind::NeedsYou) => (Lane::Quick, ask()),
            Some(Kind::Waiting) => (Lane::Later, self.state.as_deref().and_then(step_text)),
            Some(Kind::Done | Kind::Working) => {
                let step = match &you {
                    Some(text) if !is_nothing(text) => text.clone(),
                    _ => STEP_FINISHED.to_string(),
                };
                (Lane::Review, Some(step))
            }
            None => (Lane::Review, None),
        };
        CardView { lane, step }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(text: &str, blocked: bool) -> (Lane, Option<String>) {
        let v = parse(text).view(blocked);
        (v.lane, v.step)
    }

    #[test]
    fn a_message_that_asks_the_user_is_recognised() {
        // The contract's own signs, and a plain question with no card at all.
        assert!(asks("Task: x\nState: Needs you\nYou: Approve it\n"));
        assert!(asks("Wrote it.\n\n\u{23f3} approve the migration"));
        assert!(asks(
            "The fetch is half done.\n\nDo you want me to start the full fetch?\n"
        ));
        assert!(asks("Which one?  \n\n"));
        // Finished work, a greeting, and waiting on someone else do not ask.
        assert!(!asks("Hi!"));
        assert!(!asks("Task: x\nState: Done\nYou: Nothing.\n\u{2705} done"));
        assert!(!asks("Is it right? Yes: I checked.\n\u{2705} verified"));
        assert!(!asks("State: Waiting on CI\n\u{2705} pushed"));
        assert!(!asks(""));
    }

    #[test]
    fn parses_the_four_fields_and_the_last_line() {
        let card = parse(
            "Some prose here.\n\nTask:   Move totals\nResult: Wrote migration 0042.\nState:  Needs you\nYou:    Approve the migration. About 5 min.\n\n\u{23f3} approve migration?\n",
        );
        assert_eq!(card.task.as_deref(), Some("Move totals"));
        assert_eq!(card.result.as_deref(), Some("Wrote migration 0042."));
        assert_eq!(card.state.as_deref(), Some("Needs you"));
        assert_eq!(
            card.you.as_deref(),
            Some("Approve the migration. About 5 min.")
        );
        assert_eq!(
            card.last_line.as_deref(),
            Some("\u{23f3} approve migration?")
        );
    }

    #[test]
    fn fields_can_be_indented_bold_or_in_a_list() {
        let card = parse("- **Task:** x\n  State: Done\n> You: y");
        assert_eq!(card.task.as_deref(), Some("x"));
        assert_eq!(card.state.as_deref(), Some("Done"));
        assert_eq!(card.you.as_deref(), Some("y"));
    }

    #[test]
    fn the_last_matching_line_wins() {
        let card = parse("State: Working\nquoted above\nState: Done");
        assert_eq!(card.state.as_deref(), Some("Done"));
    }

    #[test]
    fn a_message_with_no_card_has_no_state_line() {
        let card = parse("just prose\n\u{2705} done");
        assert!(!card.has_state_line());
        assert_eq!(card.last_line.as_deref(), Some("\u{2705} done"));
    }

    #[test]
    fn state_text_maps_to_a_kind() {
        let kind = |state: &str| parse(&format!("State: {state}")).kind();
        assert_eq!(kind("Done"), Some(Kind::Done));
        assert_eq!(kind("Needs you"), Some(Kind::NeedsYou));
        assert_eq!(kind("Waiting on Sam"), Some(Kind::Waiting));
        assert_eq!(kind("Working"), Some(Kind::Working));
        assert_eq!(kind("Blocked on CI"), Some(Kind::NeedsYou));
        assert_eq!(kind("DONE"), Some(Kind::Done));
        assert_eq!(parse("prose").kind(), None);
    }

    #[test]
    fn the_view_follows_the_table() {
        let some = |s: &str| Some(s.to_string());
        let with_you = "State: Done\nYou: Run the tests. About 5 min.\n\u{2705} ok";
        assert_eq!(
            view(with_you, true),
            (Lane::Quick, some("Run the tests. About 5 min."))
        );
        assert_eq!(
            view("State: Done\n\u{2705} ok", true),
            (Lane::Quick, some("Needs your answer"))
        );
        assert_eq!(
            view("State: Needs you\nYou: Pick one. About 2 min.", false),
            (Lane::Quick, some("Pick one. About 2 min."))
        );
        assert_eq!(
            view("State: Needs you", false),
            (Lane::Quick, some("Needs your answer"))
        );
        assert_eq!(view("State: Blocked on CI", false).0, Lane::Quick);
        assert_eq!(
            view("State: Done\nYou: Nothing.\n\u{23f3} ship it?", false),
            (Lane::Quick, some("Needs your answer"))
        );
        assert_eq!(
            view("State: Done\nYou: Nothing.\n\u{2705} done", false),
            (Lane::Review, some("Finished \u{b7} waiting on you"))
        );
        assert_eq!(
            view(
                "State: Done\nYou: Read the diff. About 10 min.\n\u{2705} done",
                false
            ),
            (Lane::Review, some("Read the diff. About 10 min."))
        );
        assert_eq!(
            view("State: Working\n\u{2705} done", false),
            (Lane::Review, some("Finished \u{b7} waiting on you"))
        );
        assert_eq!(
            view("State: Waiting on Sam\nYou: Nothing.", false),
            (Lane::Later, some("Waiting on Sam"))
        );
        assert_eq!(view("", false), (Lane::Review, None));
        assert_eq!(
            view("just prose", true),
            (Lane::Quick, some("Needs your answer"))
        );
    }

    #[test]
    fn an_hourglass_last_line_is_always_quick() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            view(
                "State: Waiting on Sam\nYou: Nothing.\n\u{23f3} waiting for Sam",
                false
            ),
            (Lane::Quick, some("Needs your answer"))
        );
        assert_eq!(
            view(
                "State: Waiting on Sam\nYou: Say if Sam may merge. About 2 min.\n\u{23f3} may Sam merge?",
                false
            ),
            (Lane::Quick, some("Say if Sam may merge. About 2 min."))
        );
    }

    #[test]
    fn waiting_on_the_user_is_needs_you() {
        for state in [
            "Waiting on you",
            "Waiting on the user: approve X",
            "Waiting for your review",
            "waiting on the user",
            "Waiting on me",
        ] {
            assert_eq!(
                parse(&format!("State: {state}")).kind(),
                Some(Kind::NeedsYou),
                "{state}"
            );
            for last in ["", "\n\u{2705} done"] {
                let text = format!("State: {state}\nYou: Approve X. About 5 min.{last}");
                assert_eq!(
                    view(&text, false),
                    (Lane::Quick, Some("Approve X. About 5 min.".to_string())),
                    "{text:?}"
                );
            }
        }
        // Only the whole word counts.
        for state in ["Waiting on yours truly", "Waiting on the userbase"] {
            assert_eq!(
                parse(&format!("State: {state}")).kind(),
                Some(Kind::Waiting),
                "{state}"
            );
        }
    }

    #[test]
    fn waiting_on_someone_else_with_a_check_mark_is_later() {
        let later = (Lane::Later, Some("Waiting on Sam".to_string()));
        assert_eq!(
            view(
                "State: Waiting on Sam\nYou: Nothing.\n\u{2705} waiting for Sam",
                false
            ),
            later
        );
        assert_eq!(view("State: Waiting on Sam\nYou: Nothing.", false), later);
    }

    #[test]
    fn step_text_is_one_line_of_at_most_80_characters() {
        assert_eq!(
            step_text(" Approve\tthe\nmigration "),
            Some("Approve the migration".to_string())
        );
        assert_eq!(
            step_text(&"x".repeat(200)).map(|s| s.chars().count()),
            Some(80)
        );
        assert_eq!(step_text(""), None);
        assert_eq!(step_text("  \t\n "), None);
        assert_eq!(step_text("ab\u{7}c"), Some("abc".to_string()));
    }

    #[test]
    fn the_contract_names_the_card_and_both_status_marks() {
        for needle in ["Task:", "Result:", "State:", "You:", "\u{2705}", "\u{23f3}"] {
            assert!(CONTRACT.contains(needle), "missing {needle}");
        }
        assert!(CONTRACT.contains(
            "The last line is \"\u{2705} <a few words>\" when nothing is needed from the user, including when you wait on someone else, or \"\u{23f3} <the question or the step>\" when you are waiting on the user."
        ));
        assert!(CONTRACT.chars().count() < 10_000);
    }
}

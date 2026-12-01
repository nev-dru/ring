//! The re-entry card: what Claude says about its turn, next to what Ring itself saw in the
//! transcript. `ring card` shows it in a popup.
//!
//! `observe` and `render` are pure. `observe_reader` is the streaming form the command uses,
//! because a transcript can be tens of megabytes. `wait_for_key` is the only terminal code.

use std::collections::BTreeSet;
use std::io::BufRead;

use crate::hook::SavedCard;
use crate::transcript::{one_line, Line, Message, Role};

/// What Ring saw in the transcript, independent of what Claude says about itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// The user's last message, one line.
    pub last_typed: Option<String>,
    /// Distinct files written or edited since that message.
    pub files_changed: usize,
    /// The last shell command run, one line.
    pub last_command: Option<String>,
}

/// Tools that write a file, and the input field that names it.
const WRITERS: [(&str, &str); 4] = [
    ("Edit", "file_path"),
    ("Write", "file_path"),
    ("MultiEdit", "file_path"),
    ("NotebookEdit", "notebook_path"),
];

/// The scan state while lines go by.
#[derive(Default)]
struct Scan {
    last_typed: Option<String>,
    files: BTreeSet<String>,
    last_command: Option<String>,
}

impl Scan {
    fn feed(&mut self, line: &str) {
        let Some(line) = Line::parse(line) else {
            return;
        };
        if let Some(Message {
            role: Role::Typed,
            text,
        }) = line.message()
        {
            self.last_typed = Some(one_line(&text));
            self.files.clear();
        }
        for (name, input) in line.tool_uses() {
            if name == "Bash" {
                if let Some(command) = input["command"].as_str() {
                    self.last_command = Some(one_line(command.lines().next().unwrap_or("")));
                }
            } else if let Some((_, field)) = WRITERS.iter().find(|(tool, _)| *tool == name) {
                if let Some(path) = input[*field].as_str() {
                    self.files.insert(path.to_string());
                }
            }
        }
    }

    fn finish(self) -> Observed {
        Observed {
            last_typed: self.last_typed.filter(|text| !text.is_empty()),
            files_changed: self.files.len(),
            last_command: self.last_command.filter(|text| !text.is_empty()),
        }
    }
}

pub fn observe(transcript_jsonl: &str) -> Observed {
    let mut scan = Scan::default();
    for line in transcript_jsonl.lines() {
        scan.feed(line);
    }
    scan.finish()
}

/// The same as `observe`, one line at a time: nothing but the current line is held in memory.
pub fn observe_reader(mut reader: impl BufRead) -> Observed {
    let mut scan = Scan::default();
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => break,
            Ok(_) => scan.feed(&String::from_utf8_lossy(&bytes)),
        }
    }
    scan.finish()
}

/// "waiting 2 h 10 min", or nothing when the session is not waiting.
fn waiting_text(waiting_secs: Option<u64>) -> String {
    let Some(secs) = waiting_secs else {
        return String::new();
    };
    let (minutes, hours, days) = (secs / 60, secs / 3600, secs / 86_400);
    match (days, hours, minutes) {
        (0, 0, 0) => "waiting under a minute".to_string(),
        (0, 0, m) => format!("waiting {m} min"),
        (0, h, _) => format!("waiting {h} h {} min", minutes % 60),
        (d, _, _) => format!("waiting {d} d {} h", hours % 24),
    }
}

/// `text` as one line of at most `max` characters, with `…` where it was cut.
fn cut(text: &str, max: usize) -> String {
    let text = one_line(text);
    if text.chars().count() <= max {
        return text;
    }
    let mut kept: String = text.chars().take(max.saturating_sub(1)).collect();
    kept.push('…');
    kept
}

/// `text` on at most two lines of at most `max` characters: the first breaks at the last space
/// that fits, or mid-word when there is none, and the second is cut with `…` if it still does
/// not fit.
fn two_lines(text: &str, max: usize) -> (String, Option<String>) {
    let text = one_line(text);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return (text, None);
    }
    // `one_line` leaves single spaces, so a break at a space drops exactly that space.
    let (first, rest) = match chars[..=max].iter().rposition(|c| *c == ' ') {
        Some(space) if space > 0 => (&chars[..space], &chars[space + 1..]),
        _ => chars.split_at(max),
    };
    let rest: String = rest.iter().collect();
    (first.iter().collect(), Some(cut(&rest, max)))
}

/// The start of a labelled line: `indent`, the label padded to `label_width`, then a gap.
fn label_head(indent: usize, label: &str, label_width: usize, gap: usize) -> String {
    format!(
        "{}{label:<label_width$}{}",
        " ".repeat(indent),
        " ".repeat(gap)
    )
}

/// One labelled line: the label, then the value cut to fit.
fn field(
    indent: usize,
    label: &str,
    label_width: usize,
    gap: usize,
    value: &str,
    width: usize,
) -> String {
    let head = label_head(indent, label, label_width, gap);
    let room = width.saturating_sub(head.chars().count());
    format!("{head}{}", cut(value, room))
}

/// A labelled value on up to two lines, the second aligned under the value.
fn wrapped_field(
    indent: usize,
    label: &str,
    label_width: usize,
    gap: usize,
    value: &str,
    width: usize,
) -> Vec<String> {
    let head = label_head(indent, label, label_width, gap);
    let head_width = head.chars().count();
    let (first, rest) = two_lines(value, width.saturating_sub(head_width));
    let mut lines = vec![format!("{head}{first}")];
    lines.extend(rest.map(|rest| format!("{}{rest}", " ".repeat(head_width))));
    lines
}

/// The first line: the title on the left, the waiting time on the right.
fn header(title: &str, waiting: &str, width: usize) -> String {
    let right = if waiting.is_empty() {
        String::new()
    } else {
        format!("{waiting} ")
    };
    let room = width.saturating_sub(right.chars().count() + 2);
    let left = format!(" {}", cut(title, room));
    let pad = width.saturating_sub(left.chars().count() + right.chars().count());
    format!("{left}{}{right}", " ".repeat(pad))
}

pub fn render(
    title: &str,
    waiting_secs: Option<u64>,
    card: Option<&SavedCard>,
    observed: &Observed,
    width: usize,
) -> String {
    render_with(title, &waiting_text(waiting_secs), card, observed, width)
}

/// The card's last line, with its line end.
pub const ANY_KEY_LINE: &str = " any key: close\n";

/// The card with any text at the right of its first line.
pub fn render_with(
    title: &str,
    right: &str,
    card: Option<&SavedCard>,
    observed: &Observed,
    width: usize,
) -> String {
    let rule = "─".repeat(width);
    let mut lines = vec![header(title, &one_line(right), width), rule.clone()];
    match card {
        None => lines.push(" No card yet for this session.".to_string()),
        Some(saved) => {
            let card = &saved.card;
            let value = |text: &Option<String>| text.clone().unwrap_or_default();
            lines.push(field(1, "Task", 4, 4, &value(&card.task), width));
            // The one thing the user does next: it gets two lines before it is cut.
            lines.extend(wrapped_field(1, "You", 4, 4, &value(&card.you), width));
            lines.push(String::new());
            lines.push(" Claude says".to_string());
            lines.push(field(3, "Result", 6, 2, &value(&card.result), width));
            lines.push(field(3, "State", 6, 2, &value(&card.state), width));
        }
    }
    lines.push(String::new());
    lines.push(" Ring observed".to_string());
    let typed = observed.last_typed.clone().unwrap_or_default();
    let command = observed.last_command.clone().unwrap_or_default();
    lines.push(field(3, "Last thing you typed", 20, 3, &typed, width));
    lines.push(field(
        3,
        "Files changed",
        20,
        3,
        &observed.files_changed.to_string(),
        width,
    ));
    lines.push(field(3, "Last command run", 20, 3, &command, width));
    lines.push(rule);
    lines.push(ANY_KEY_LINE.trim_end().to_string());
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Wait for one key press. Returns at once when stdin is not a terminal. The terminal mode is
/// restored on every way out, including a panic.
pub fn wait_for_key() {
    read_key();
}

/// One key press as a byte, or `None` when stdin is not a terminal or is closed. The terminal
/// is in raw mode only while this waits, and its mode is restored on every way out.
pub fn read_key() -> Option<u8> {
    // SAFETY: plain calls on file descriptor 0 with a zeroed `termios` that `tcgetattr` fills.
    unsafe {
        if libc::isatty(0) != 1 {
            return None;
        }
        let mut saved: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut saved) != 0 {
            return None;
        }
        let _restore = RestoreMode(saved);
        let mut raw = saved;
        libc::cfmakeraw(&mut raw);
        // Keys typed before this moment are thrown away: a key acts on what is on screen
        // now, never on a card that had not been drawn yet.
        if libc::tcsetattr(0, libc::TCSAFLUSH, &raw) != 0 {
            return None;
        }
        let mut byte = 0u8;
        (libc::read(0, std::ptr::addr_of_mut!(byte).cast(), 1) == 1).then_some(byte)
    }
}

/// Puts the saved terminal mode back when dropped.
struct RestoreMode(libc::termios);

impl Drop for RestoreMode {
    fn drop(&mut self) {
        // SAFETY: `tcsetattr` reads the struct this guard owns.
        unsafe {
            libc::tcsetattr(0, libc::TCSANOW, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::card::Card;

    fn user(text: &str) -> String {
        serde_json::json!({"type":"user","message":{"content":text}}).to_string()
    }

    fn tool(name: &str, input: Value) -> String {
        serde_json::json!({"type":"assistant","message":{"content":[
            {"type":"text","text":"ok"},
            {"type":"tool_use","name":name,"input":input}]}})
        .to_string()
    }

    fn edit(path: &str) -> String {
        tool("Edit", serde_json::json!({"file_path": path}))
    }

    fn bash(command: &str) -> String {
        tool("Bash", serde_json::json!({"command": command}))
    }

    fn lines(parts: &[String]) -> String {
        parts.join("\n")
    }

    fn saved() -> SavedCard {
        SavedCard {
            at: 1,
            card: Card {
                task: Some("Move invoice totals to the new ledger table".into()),
                result: Some("Wrote migration 0042 and a backfill script".into()),
                state: Some("Needs you".into()),
                you: Some("Approve the migration before it runs".into()),
                last_line: None,
            },
            message: String::new(),
            transcript_path: None,
        }
    }

    fn seen() -> Observed {
        Observed {
            last_typed: Some("use the ledger table, not a view".into()),
            files_changed: 4,
            last_command: Some("make test".into()),
        }
    }

    #[test]
    fn observe_finds_the_last_thing_typed() {
        let results = serde_json::json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t","content":"output"}]}})
        .to_string();
        let blocks = serde_json::json!({"type":"user","message":{"content":[
            {"type":"text","text":"second one"}]}})
        .to_string();
        let text = lines(&[
            user("first one"),
            edit("a.rs"),
            blocks,
            results,
            user("<system-reminder>ignore me</system-reminder>"),
            edit("b.rs"),
        ]);
        assert_eq!(observe(&text).last_typed.as_deref(), Some("second one"));
    }

    #[test]
    fn observe_counts_distinct_files_changed_since_then() {
        let text = lines(&[
            edit("z.rs"),
            user("go"),
            edit("a.rs"),
            tool("Write", serde_json::json!({"file_path": "b.rs"})),
            edit("a.rs"),
        ]);
        assert_eq!(observe(&text).files_changed, 2);
    }

    #[test]
    fn observe_reports_the_last_shell_command() {
        let text = lines(&[bash("make build"), bash("make test\necho more")]);
        assert_eq!(observe(&text).last_command.as_deref(), Some("make test"));
    }

    #[test]
    fn observe_survives_bad_lines() {
        let text = lines(&[
            String::new(),
            "not json".into(),
            r#"{"type":"user"}"#.into(),
            r#"{"type":"assistant","message":{"content":"text"}}"#.into(),
            r#"[1,2]"#.into(),
            user("real"),
            bash("ls"),
        ]);
        let seen = observe(&text);
        assert_eq!(seen.last_typed.as_deref(), Some("real"));
        assert_eq!(seen.last_command.as_deref(), Some("ls"));
        assert_eq!(observe(""), Observed::default());
    }

    #[test]
    fn the_reader_agrees_with_the_string_form_and_drops_escape_codes() {
        let text = lines(&[user("hi\u{1b}[31m red\nthere"), edit("a.rs"), bash("ls")]);
        let streamed = observe_reader(text.as_bytes());
        assert_eq!(streamed, observe(&text));
        assert_eq!(streamed.last_typed.as_deref(), Some("hi[31m red there"));
    }

    #[test]
    fn render_matches_the_layout() {
        let text = render("work › 2", Some(7800), Some(&saved()), &seen(), 60);
        for wanted in [
            "work › 2",
            "waiting 2 h 10 min",
            "Task    Move invoice totals to the new ledger table",
            "You     Approve the migration before it runs",
            "Claude says",
            "  Result  Wrote migration 0042 and a backfill script",
            "  State   Needs you",
            "Ring observed",
            "Last thing you typed   use the ledger table, not a view",
            "Files changed          4",
            "Last command run       make test",
            "any key: close",
        ] {
            assert!(text.contains(wanted), "missing {wanted:?} in\n{text}");
        }
        for line in text.lines() {
            assert!(line.chars().count() <= 60, "too wide: {line:?}");
        }
        let first = text.lines().next().unwrap();
        assert!(first.starts_with(" work › 2") && first.ends_with("waiting 2 h 10 min "));
    }

    #[test]
    fn render_without_a_card_says_so() {
        let text = render("work › 2", None, None, &Observed::default(), 60);
        assert!(text.contains("No card yet for this session."), "{text}");
        assert!(text.contains("Ring observed"), "{text}");
        assert!(
            !text.contains("Claude says") && !text.contains("waiting"),
            "{text}"
        );
    }

    /// The `You` line and the line after it.
    fn you_lines(text: &str) -> (String, String) {
        let mut lines = text.lines().skip_while(|line| !line.starts_with(" You "));
        let first = lines.next().unwrap().to_string();
        (first, lines.next().unwrap().to_string())
    }

    #[test]
    fn a_long_you_text_wraps_to_a_second_line() {
        let mut card = saved();
        card.card.task =
            Some("Move the invoice totals to the new ledger table, then drop the view".into());
        card.card.you = Some(
            "Approve the migration before it runs, then read the backfill log. About 10 min."
                .into(),
        );
        let text = render("t", None, Some(&card), &seen(), 60);
        let (first, second) = you_lines(&text);
        assert_eq!(
            first,
            " You     Approve the migration before it runs, then read the"
        );
        assert_eq!(second, "         backfill log. About 10 min.");
        // Task stays on one line.
        let lines: Vec<&str> = text.lines().collect();
        let task = lines
            .iter()
            .position(|line| line.starts_with(" Task "))
            .unwrap();
        assert!(lines[task].ends_with('…'), "{}", lines[task]);
        assert!(lines[task + 1].starts_with(" You "), "{text}");
        for line in text.lines() {
            assert!(line.chars().count() <= 60, "too wide: {line:?}");
        }
    }

    #[test]
    fn render_fits_the_popup_height() {
        // The `prefix+c` popup in ring/config.toml is 20 rows high: 18 inside its border.
        let mut card = saved();
        card.card.you = Some("word ".repeat(100));
        let text = render("t", Some(7800), Some(&card), &seen(), 60);
        // The tallest form: a card, with `You` on two lines.
        let (_, second) = you_lines(&text);
        assert!(second.starts_with("         word"), "{text}");
        // Rows used, counting the row the trailing newline leaves the cursor on.
        let rows = text.split('\n').count();
        assert!(rows <= 18, "{rows} rows:\n{text}");
    }

    #[test]
    fn render_cuts_long_values_with_an_ellipsis() {
        // Words break at a space; a text with no space breaks mid-word.
        for you in ["Approve the migration ".repeat(10), "x".repeat(300)] {
            let mut card = saved();
            card.card.you = Some(you.clone());
            let text = render("t", None, Some(&card), &seen(), 60);
            let (first, second) = you_lines(&text);
            assert!(!first.contains('…'), "{first}");
            assert_eq!(second.chars().count(), 60, "{you}");
            assert!(second.ends_with('…'), "{second}");
            // No third line.
            let after = text.lines().skip_while(|line| *line != second).nth(1);
            assert_eq!(after, Some(""), "{text}");
        }
        let mut card = saved();
        card.card.you = Some("x".repeat(300));
        let text = render("t", None, Some(&card), &seen(), 60);
        assert_eq!(you_lines(&text).0, format!(" You     {}", "x".repeat(51)));
    }

    #[test]
    fn render_keeps_escape_codes_out() {
        let mut card = saved();
        card.card.task = Some("a\u{1b}[2Jb\nc".into());
        let text = render("t", None, Some(&card), &seen(), 60);
        assert!(!text.contains('\u{1b}'), "{text:?}");
    }

    #[test]
    fn waiting_time_reads_naturally() {
        assert_eq!(waiting_text(Some(45)), "waiting under a minute");
        assert_eq!(waiting_text(Some(600)), "waiting 10 min");
        assert_eq!(waiting_text(Some(7_800)), "waiting 2 h 10 min");
        assert_eq!(waiting_text(Some(200_000)), "waiting 2 d 7 h");
        assert_eq!(waiting_text(None), "");
    }
}

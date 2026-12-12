//! The commands behind the Search and Find popups: `ring search` and `ring find` open the
//! picker; `ring rows`, `ring preview` and `ring open` are what the picker calls, and are safe
//! to run by hand.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::Path;

use crate::cli::{herdr, report, Env, EXIT_USAGE};
use crate::find;
use crate::herdr::HerdrError;
use crate::live;
use crate::open::{open_chat, Opened};
use crate::picker::{pick, PickError, Popup};
use crate::reentry;
use crate::search::{self, highlight, Hit, SearchEnv, SearchError};
use crate::transcript::one_line;

pub(crate) const GREEN: &str = "\u{1b}[32m";
pub(crate) const YELLOW: &str = "\u{1b}[33m";
pub(crate) const DIM: &str = "\u{1b}[2m";
pub(crate) const RESET: &str = "\u{1b}[0m";
pub(crate) const CYAN: &str = "\u{1b}[36m";
pub(crate) const MAGENTA: &str = "\u{1b}[35m";
pub(crate) const RED: &str = "\u{1b}[31m";
/// Around the matched term in the preview: dark on yellow, so it is found at a glance.
pub(crate) const HIT: &str = "\u{1b}[30;43m";
/// Around the matched term in a row.
pub(crate) const MARK: &str = "\u{1b}[1;4m";
pub(crate) const UNMARK: &str = "\u{1b}[22;24m";

/// Lines of a pane's screen shown in the Find preview.
pub(crate) const PREVIEW_LINES: u32 = 60;

const INSTALL: &str = "brew install ripgrep fzf";

pub(crate) fn search_env(env: &Env) -> SearchEnv {
    env.search
        .clone()
        .unwrap_or_else(|| SearchEnv::from_process(&env.home))
}

/// Whether `field` can be a row field: not empty, and nothing that could break the row.
fn safe(field: &str) -> bool {
    !field.is_empty() && !field.chars().any(char::is_control)
}

/// One row: kind, id, folder, display. A row with an unsafe id or folder is left out.
fn write_row(out: &mut dyn Write, kind: &str, id: &str, folder: &str, display: &str) {
    if safe(id) && safe(folder) {
        let _ = writeln!(out, "{kind}\t{id}\t{folder}\t{display}");
    }
}

/// A row that only says something: Enter on it does nothing.
fn note(out: &mut dyn Write, message: &str) {
    write_row(out, "note", "-", "-", message);
}

/// `ring rows search|find <term…>`.
pub(crate) fn rows(args: &[String], env: &Env, out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let term = args.get(2..).unwrap_or_default().join(" ");
    match args.get(1).map(String::as_str) {
        Some("search") => search_rows(env, &term, out),
        Some("find") => find_rows(env, &term, out),
        _ => {
            let _ = writeln!(err, "usage: ring rows <search|find> [term]");
            return EXIT_USAGE;
        }
    }
    0
}

fn search_rows(env: &Env, term: &str, out: &mut dyn Write) {
    let search = search_env(env);
    // The outside check runs once per call, beside the search.
    let (hits, outside) = std::thread::scope(|scope| {
        let outside = scope.spawn(|| live::outside_sessions(&search.claude));
        (search::hits(&search, term), outside.join().ok().flatten())
    });
    let hits = match hits {
        Ok(hits) => hits,
        Err(SearchError::RgMissing) => {
            return note(
                out,
                &format!("ripgrep (rg) is not installed. Search needs it: {INSTALL}"),
            )
        }
        Err(SearchError::RgFailed(message)) => {
            return note(out, &format!("search failed: {}", one_line(&message)))
        }
    };
    // Where each conversation is in Ring: its space and tab. With Ring not running, nothing
    // is open in it.
    let places: HashMap<String, String> = herdr(env)
        .open_panes()
        .map(|panes| {
            panes
                .into_iter()
                .filter_map(|pane| {
                    let place = format!("{} › {}", one_line(&pane.space), one_line(&pane.tab));
                    Some((pane.conversation?, place))
                })
                .collect()
        })
        .unwrap_or_default();
    let in_ring: HashSet<String> = places.keys().cloned().collect();
    if hits.is_empty() {
        return note(
            out,
            &nothing(term, "No conversations yet", "Nothing found for"),
        );
    }
    for hit in hits {
        let state = live::state(&hit.id, &in_ring, outside.as_ref());
        let place = places.get(&hit.id).map(String::as_str);
        let display = search_display(&hit, state, place, &env.home, search.now);
        write_row(out, "chat", &hit.id, &hit.folder, &display);
    }
}

/// `text` in at most `max` characters, with `…` where it was cut.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut kept: String = text.chars().take(max.saturating_sub(1)).collect();
    kept.push('…');
    kept
}

/// The folder with `~` for the home folder.
fn short_folder(home: &Path, folder: &str) -> String {
    match Path::new(folder).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => folder.to_string(),
    }
}

const TITLE_WIDTH: usize = 38;
const PLACE_WIDTH: usize = 18;

/// One Search row, in fixed columns: an icon for where the conversation is live, how many of
/// its messages hold the term, its age, its title, and where it is.
///
/// `place` is the conversation's space and tab when it is open in Ring; otherwise the row
/// shows its folder. A conversation with no title is named by its first prompt. Every piece
/// is already one safe line, so the only escape codes in the row are the colours added here.
fn search_display(
    hit: &Hit,
    state: live::Live,
    place: Option<&str>,
    home: &Path,
    now: u64,
) -> String {
    let (colour, icon) = match state {
        live::Live::InRing => (GREEN, "●"),
        live::Live::Elsewhere => (YELLOW, "◐"),
        live::Live::Closed => (DIM, "○"),
        live::Live::Unknown => (DIM, "?"),
    };
    // For a term: how many of the conversation's messages hold it.
    let count = match hit.role {
        Some(_) => format!("{:>3}×  ", hit.count),
        None => String::new(),
    };
    // In the recent list the text is the first prompt: the title when there is no other,
    // and shown after the place when there is. For a term, the match itself is in the
    // preview under the list and is not repeated here.
    let fallback = if hit.role.is_some() {
        "(untitled)"
    } else {
        &hit.text
    };
    let title = hit.title.as_deref().unwrap_or(fallback);
    let said = match hit.role {
        None if title != hit.text => hit.text.clone(),
        _ => String::new(),
    };
    let (place, place_colour) = match place {
        Some(place) => (place.to_string(), CYAN),
        None => (one_line(&short_folder(home, &hit.folder)), DIM),
    };
    let place = cut(&place, PLACE_WIDTH);
    // The place is padded only when something follows it.
    let tail = match said.is_empty() {
        true => format!("{place_colour}{place}{RESET}"),
        false => format!("{place_colour}{place:<PLACE_WIDTH$}{RESET}  {said}"),
    };
    format!(
        "{colour}{icon}{RESET} {count}{DIM}{:>3}{RESET}  {:<TITLE_WIDTH$}  {tail}",
        search::age(now, hit.modified),
        cut(title, TITLE_WIDTH),
    )
}

/// Why a list is empty, so the popup never shows a blank list with no reason.
fn nothing(term: &str, when_empty: &str, when_no_match: &str) -> String {
    let term = one_line(term);
    match (term.trim().is_empty(), search::words(&term).is_empty()) {
        (true, _) => when_empty.to_string(),
        (false, true) => "Type two or more characters".to_string(),
        (false, false) => format!("{when_no_match}: {term}"),
    }
}

fn find_rows(env: &Env, term: &str, out: &mut dyn Write) {
    match find::found(&herdr(env), &env.paths, &env.home, term) {
        Ok(rows) if rows.is_empty() => {
            note(
                out,
                &nothing(term, "Nothing is open", "Nothing open matches"),
            );
        }
        Ok(rows) => {
            for row in rows {
                let folder = if safe(&row.folder) { &row.folder } else { "-" };
                let display = find_display(&row.parts, term.trim());
                write_row(out, "tab", &row.pane_id, folder, &display);
            }
        }
        Err(HerdrError::NotRunning) => note(out, "Ring is not running"),
        Err(HerdrError::Protocol(message)) => {
            note(out, &format!("herdr said: {}", one_line(&message)));
        }
    }
}

/// A Find row in colour: the place in cyan, the agent by its status, the group in magenta, the
/// folder and labels dim, titles and matched text plain. Each piece is already one safe line.
fn find_display(parts: &[(find::Part, String)], term: &str) -> String {
    use find::Part;
    let mut line = String::new();
    for (index, (part, text)) in parts.iter().enumerate() {
        if index > 0 {
            let after_label = parts[index - 1].0 == Part::Label;
            line.push_str(if after_label { " " } else { "  " });
        }
        let colour = match part {
            Part::Place => CYAN,
            Part::Agent(status) => match status.as_str() {
                "working" => YELLOW,
                "blocked" => RED,
                "done" => GREEN,
                _ => DIM,
            },
            Part::Group => MAGENTA,
            Part::Folder | Part::Label => DIM,
            Part::Title | Part::Text => "",
        };
        // A label is never the thing that matched.
        let text = match part {
            Part::Label => text.clone(),
            // Ending the mark also ends dim, so dim is turned back on after it.
            _ if colour == DIM => highlight(text, term, MARK, &format!("{UNMARK}{DIM}")),
            _ => highlight(text, term, MARK, UNMARK),
        };
        if colour.is_empty() {
            line.push_str(&text);
        } else {
            line.push_str(&format!("{colour}{text}{RESET}"));
        }
    }
    line
}

/// The preview of a conversation: its folder, then the messages that hold the term (or, with
/// no term, the end of the conversation), each with who said it in colour, the term marked,
/// and a blank line after it.
fn chat_preview(env: &Env, id: &str, folder: &str, term: &str) -> String {
    let folder = one_line(&short_folder(&env.home, folder));
    let mut text = format!("{DIM}chat in {folder}{RESET}\n");
    for line in search::preview(&search_env(env), id, term).lines() {
        if let Some(heading) = line.strip_prefix("# ") {
            text.push_str(&format!("{YELLOW}{}{RESET}\n\n", one_line(heading)));
            continue;
        }
        let said = [("you   ", GREEN), ("claude", CYAN), ("tool  ", DIM)]
            .iter()
            .find_map(|(who, colour)| Some((who, colour, line.strip_prefix(who)?)));
        match said {
            Some((who, colour, rest)) => {
                let rest = highlight(rest, term.trim(), HIT, RESET);
                text.push_str(&format!("{colour}{who}{RESET}{rest}\n\n"));
            }
            None => text.push_str(&format!("{line}\n")),
        }
    }
    text
}

/// Screen text for the preview: its lines and its colours, and nothing else that a terminal
/// would act on. Colour codes (`ESC [ … m`) stay; every other escape sequence and control
/// character goes, whole. The colours are switched off at the end.
fn colours_only(screen: &str) -> String {
    let mut text = String::new();
    let mut chars = screen.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut code = String::from("\u{1b}[");
                    let last = chars.by_ref().find(|c| {
                        code.push(*c);
                        ('\u{40}'..='\u{7e}').contains(c)
                    });
                    let plain = code.chars().skip(1).all(|c| c.is_ascii_graphic());
                    if last == Some('m') && plain {
                        text.push_str(&code);
                    }
                }
                // A title or link: up to the bell or the string end.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                // A character-set choice takes one more character.
                Some('(' | ')' | '*' | '+') => {
                    chars.next();
                }
                _ => {}
            },
            '\n' => text.push('\n'),
            '\t' => text.push(' '),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(RESET);
    text
}

/// A coloured screen made to fit a preview of `lines` by `columns`: the newest lines that
/// fit, each cut at the width with `…`, so nothing wraps. Colour codes take no room. With a
/// `shift`, each line starts that many characters in, after a `…`.
fn fit(screen: &str, size: Option<(usize, usize)>, shift: usize) -> String {
    let Some((lines, columns)) = size else {
        return screen.to_string();
    };
    // A line as (text or colour code, whether it takes room).
    let pieces = |line: &str| -> Vec<(String, bool)> {
        let mut pieces = Vec::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                let mut code = String::from(c);
                code.extend(chars.by_ref().take_while(|c| *c != 'm'));
                code.push('m');
                pieces.push((code, false));
            } else {
                pieces.push((c.to_string(), true));
            }
        }
        pieces
    };
    let mut rows: Vec<Vec<(String, bool)>> = screen.lines().map(pieces).collect();
    let blank = |row: &Vec<(String, bool)>| {
        row.iter()
            .all(|(text, shown)| !shown || text.trim().is_empty())
    };
    while rows.last().is_some_and(blank) {
        rows.pop();
    }
    let mut text = String::new();
    for row in &rows[rows.len().saturating_sub(lines)..] {
        let length = row.iter().filter(|(_, shown)| *shown).count();
        // What is left of the width once the mark for a moved line is drawn.
        let columns = match shift > 0 && length > 0 {
            true => {
                text.push('…');
                columns.saturating_sub(1)
            }
            false => columns,
        };
        let wide = length.saturating_sub(shift) > columns;
        let mut room = if wide {
            columns.saturating_sub(1)
        } else {
            columns
        };
        let mut skip = shift;
        for (piece, shown) in row {
            if *shown && skip > 0 {
                skip -= 1;
                continue;
            }
            if *shown && room == 0 {
                break;
            }
            room -= usize::from(*shown);
            text.push_str(piece);
        }
        if wide {
            text.push_str(&format!("…{RESET}"));
        }
        text.push('\n');
    }
    text.push_str(RESET);
    text
}

/// The file that holds how far the preview is moved sideways: the picker names it.
pub(crate) const SHIFT_FILE: &str = "RING_PREVIEW_SHIFT";

/// How far the preview is moved, from the file at `path`. No file: not moved.
fn shift_at(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// Move the preview `by` characters (left when negative), never past the left edge.
fn move_shift(path: &Path, by: i64) -> usize {
    let moved = (shift_at(path) as i64).saturating_add(by).max(0) as usize;
    let _ = std::fs::write(path, moved.to_string());
    moved
}

/// `ring shift <n>`: what shift+arrow does in a popup. Silent: it runs inside the picker.
pub(crate) fn shift(args: &[String]) -> i32 {
    let by = args.get(1).and_then(|by| by.parse::<i64>().ok());
    if let (Some(by), Some(file)) = (by, std::env::var_os(SHIFT_FILE)) {
        move_shift(Path::new(&file), by);
    }
    0
}

/// The room fzf gives the preview, less `taken` lines, when fzf says.
fn preview_room(taken: usize) -> Option<(usize, usize)> {
    let number = |name: &str| std::env::var(name).ok()?.parse::<usize>().ok();
    let lines = number("FZF_PREVIEW_LINES")?.saturating_sub(taken).max(1);
    Some((lines, number("FZF_PREVIEW_COLUMNS")?.max(1)))
}

/// `ring preview <kind> <id> <folder> <term…>`: the preview pane for one row. Always 0, and
/// silent for anything it does not know: it runs inside the picker.
pub(crate) fn preview(args: &[String], env: &Env, out: &mut dyn Write) -> i32 {
    let (Some(kind), Some(id)) = (args.get(1), args.get(2)) else {
        return 0;
    };
    let term = args.get(4..).unwrap_or_default().join(" ");
    let text = match kind.as_str() {
        "chat" => chat_preview(env, id, args.get(3).map_or("", String::as_str), &term),
        "tab" => {
            let screen = herdr(env)
                .screen_in_colour(id, PREVIEW_LINES)
                .unwrap_or_default();
            format!(
                "{YELLOW}the screen of this tab now{RESET}\n\n{}",
                fit(
                    &colours_only(&screen),
                    preview_room(2),
                    std::env::var_os(SHIFT_FILE).map_or(0, |file| shift_at(Path::new(&file)))
                )
            )
        }
        _ => String::new(),
    };
    let _ = out.write_all(text.as_bytes());
    0
}

/// `ring timing [word]`: how long each thing Search and Find ask for takes, in milliseconds.
/// It prints pane ids and agent names only, so the output is safe to share.
pub(crate) fn timing(args: &[String], env: &Env, out: &mut dyn Write) -> i32 {
    let ms = |since: std::time::Instant| since.elapsed().as_millis();
    let herdr = herdr(env);
    let start = std::time::Instant::now();
    let panes = match herdr.open_panes() {
        Ok(panes) => panes,
        Err(error) => {
            let _ = writeln!(out, "ring timing: herdr did not answer: {error:?}");
            return 1;
        }
    };
    let mut text = format!("ring timing: {} panes\n", panes.len());
    text.push_str(&format!("{:<34}{} ms\n", "list the panes", ms(start)));
    // One screen at a time, to see what a single read costs.
    let start = std::time::Instant::now();
    let mut reads: Vec<(u128, String)> = panes
        .iter()
        .map(|pane| {
            let one = std::time::Instant::now();
            let result = match herdr.screen(&pane.pane_id, find::SCREEN_LINES) {
                Ok(screen) => format!("ok, {} bytes", screen.len()),
                Err(error) => format!("FAILED: {error:?}"),
            };
            let agent = pane.agent.as_deref().unwrap_or("-");
            (ms(one), format!("{} {agent} {result}", pane.pane_id))
        })
        .collect();
    let failed = reads
        .iter()
        .filter(|(_, line)| line.contains("FAILED"))
        .count();
    text.push_str(&format!(
        "{:<34}{} ms, {failed} failed\n",
        "read every screen, one by one",
        ms(start)
    ));
    reads.sort_by_key(|read| std::cmp::Reverse(read.0));
    for (took, line) in reads.iter().take(5) {
        text.push_str(&format!("  slowest: {took} ms  {line}\n"));
    }
    let word = args.get(1).map_or("zzzzqq", String::as_str);
    let start = std::time::Instant::now();
    let found = find::found(&herdr, &env.paths, &env.home, word).map(|rows| rows.len());
    text.push_str(&format!(
        "{:<34}{} ms ({found:?} rows)\n",
        format!("find \"{word}\", as the popup does"),
        ms(start)
    ));
    let start = std::time::Instant::now();
    let outside = live::outside_sessions(&search_env(env).claude).map(|ids| ids.len());
    text.push_str(&format!(
        "{:<34}{} ms ({outside:?} sessions)\n",
        "ask Claude what is open",
        ms(start)
    ));
    let start = std::time::Instant::now();
    let mut rows = Vec::new();
    search_rows(env, word, &mut rows);
    text.push_str(&format!(
        "{:<34}{} ms\n",
        format!("search \"{word}\", as the popup does"),
        ms(start)
    ));
    let _ = out.write_all(text.as_bytes());
    0
}

/// `ring open <kind> <id> <folder>`: what Enter does on a row.
pub(crate) fn open(
    args: &[String],
    env: &Env,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    match args {
        [_, kind, id, folder] if matches!(kind.as_str(), "chat" | "tab" | "note") => {
            open_row(env, kind, id, folder, input, out)
        }
        _ => {
            let _ = writeln!(err, "usage: ring open <chat|tab> <id> <folder>");
            EXIT_USAGE
        }
    }
}

fn open_row(
    env: &Env,
    kind: &str,
    id: &str,
    folder: &str,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> i32 {
    match kind {
        "chat" => open_conversation(env, id, folder, input, out),
        "tab" => match herdr(env).focus_any_pane(id) {
            Ok(()) => 0,
            Err(error) => report(&error, out),
        },
        _ => 0,
    }
}

/// Jump to the conversation or resume it, asking on the terminal when it is, or may be, live
/// somewhere else. Only `y` or `yes` means yes.
fn open_conversation(
    env: &Env,
    id: &str,
    folder: &str,
    input: &mut dyn BufRead,
    out: &mut dyn Write,
) -> i32 {
    let opened = {
        let mut ask = |question: &str| {
            let _ = write!(out, "{question} [y/N] ");
            let _ = out.flush();
            let mut answer = String::new();
            let _ = input.read_line(&mut answer);
            matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
        };
        open_chat(&herdr(env), &search_env(env), id, folder, &mut ask)
    };
    match opened {
        Ok(Opened::Jumped(_) | Opened::Resumed(_)) => 0,
        Ok(Opened::Declined) => {
            let _ = writeln!(out, "not opened");
            0
        }
        Ok(Opened::Refused(why)) => {
            let _ = writeln!(out, "ring: not opened: {why}");
            1
        }
        Err(error) => report(&error, out),
    }
}

/// `ring search` and `ring find`: run the picker, then act on the chosen row. When something
/// went wrong, wait for a key so the popup does not close before the message is read.
pub(crate) fn popup(which: Popup, env: &Env, input: &mut dyn BufRead, out: &mut dyn Write) -> i32 {
    let code = match pick(which, &search_env(env)) {
        Ok(None) => 0,
        Ok(Some((kind, id, folder))) => open_row(env, &kind, &id, &folder, input, out),
        Err(PickError::FzfMissing) => {
            let _ = writeln!(
                out,
                "ring: fzf is not installed. Search and Find need it: {INSTALL}"
            );
            1
        }
        Err(PickError::FzfFailed(message)) => {
            let _ = writeln!(out, "ring: {message}");
            1
        }
    };
    if code != 0 {
        let _ = out.flush();
        reentry::wait_for_key();
    }
    code
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::cli::{run, Env, EXIT_USAGE};
    use crate::find::tests::{open, Open};
    use crate::hook::HookEnv;
    use crate::open::tests::claude_listing;
    use crate::search::tests::{env as search_env_on, env_with_rg, projects, NOW};
    use crate::testing::FakeHerdr;
    use crate::transcript::Role;

    /// The open panes of `find::tests::open`, three transcripts (`c1` open in Ring, `c2` live
    /// elsewhere, `c3` closed) and a `claude` program that lists `c2`.
    fn setup(tag: &str) -> (Env, FakeHerdr) {
        let Open { fake, paths, .. } = open(tag);
        let folder = paths.config_dir.join("billing");
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.to_str().unwrap().to_string();
        let projects = projects(
            tag,
            &[
                (
                    &folder,
                    "c1",
                    NOW - 60,
                    &[(Role::Typed, "use the ledger table")],
                ),
                (
                    &folder,
                    "c2",
                    NOW - 7_200,
                    &[(Role::Typed, "second \u{1b}[2J one")],
                ),
                (
                    &folder,
                    "c3",
                    NOW - 200_000,
                    &[(Role::Claude, "the ledger is ready")],
                ),
            ],
        );
        fake.agents(json!([{"pane_id": "w1:p1", "agent_status": "idle",
            "agent_session": {"value": "c1"}}]));
        fake.reply(
            "tab.create",
            json!({"result": {"type": "tab_created", "root_pane": {"pane_id": "w1:p9"}}}),
        );
        let mut search = search_env_on(&projects);
        search.claude = claude_listing(&paths.config_dir, &["c2"]);
        let env = Env {
            session: "t".into(),
            ring_herdr: paths.config_dir.join("no-such-ring-herdr"),
            hook_env: Some(HookEnv::default()),
            active_pane: None,
            home: "/home/me".into(),
            search: Some(search),
            paths,
        };
        (env, fake)
    }

    fn ring(env: &Env, args: &[&str], typed: &str) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, env, &mut typed.as_bytes(), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    /// The text without the colour codes Ring itself adds.
    fn plain(text: &str) -> String {
        let mut plain = text.to_string();
        for code in [
            GREEN, YELLOW, DIM, RESET, MARK, UNMARK, CYAN, MAGENTA, RED, HIT,
        ] {
            plain = plain.replace(code, "");
        }
        plain
    }

    fn fields(line: &str) -> Vec<&str> {
        line.split('\t').collect()
    }

    fn folder(env: &Env) -> String {
        env.paths
            .config_dir
            .join("billing")
            .to_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn rows_search_prints_four_tab_separated_fields() {
        let (env, _fake) = setup("rows-fields");
        let (code, out, _) = ring(&env, &["rows", "search"], "");
        assert_eq!(code, 0);
        assert_eq!(out.lines().count(), 3, "{out}");
        for line in out.lines() {
            let fields = fields(line);
            assert_eq!(fields.len(), 4, "{line:?}");
            assert_eq!(fields[0], "chat");
            assert!(["c1", "c2", "c3"].contains(&fields[1]), "{line:?}");
            assert_eq!(fields[2], folder(&env));
            // The only escape codes in a row are Ring's own colours.
            assert!(!plain(line).contains('\u{1b}'), "{line:?}");
        }
    }

    /// A row as it should read without colour: icon, matches, age, title, where, the match.
    fn row(
        icon: &str,
        count: Option<usize>,
        age: &str,
        title: &str,
        place: &str,
        said: &str,
    ) -> String {
        let count = count
            .map(|count| format!("{count:>3}×  "))
            .unwrap_or_default();
        format!("{icon} {count}{age:>3}  {title:<38}  {place:<18}  {said}")
            .trim_end()
            .to_string()
    }

    #[test]
    fn rows_search_labels_live_state() {
        let (env, _fake) = setup("rows-live");
        let (_, out, _) = ring(&env, &["rows", "search", ""], "");
        let shown: Vec<String> = out.lines().map(|line| plain(fields(line)[3])).collect();
        let folder = cut(&folder(&env), 18);
        // An icon says where the conversation is live; a chat open in Ring shows its space and
        // tab, the others their folder. With no title, the first prompt names the chat.
        assert_eq!(
            shown,
            [
                row("●", None, "1m", "use the ledger table", "api › billing", ""),
                row("◐", None, "2h", "second [2J one", &folder, ""),
                row("○", None, "2d", "(no prompt)", &folder, ""),
            ]
        );
        assert!(out.contains(&format!("{GREEN}●")) && out.contains(&format!("{YELLOW}◐")));
    }

    #[test]
    fn rows_search_shows_who_said_the_match() {
        let (mut env, _fake) = setup("rows-term");
        let projects = env.search.as_ref().unwrap().projects_dir.clone();
        let Some(with_rg) = env_with_rg(&projects) else {
            eprintln!("skipped: rg not installed");
            return;
        };
        env.search.as_mut().unwrap().rg = with_rg.rg;
        let (_, out, _) = ring(&env, &["rows", "search", "the", "LEDGER"], "");
        let shown: Vec<String> = out.lines().map(|line| plain(fields(line)[3])).collect();
        let folder = cut(&folder(&env), 18);
        // Two words, each in one message of each conversation: 2.
        assert_eq!(
            shown,
            [
                row(
                    "●",
                    Some(2),
                    "1m",
                    "use the ledger table",
                    "api › billing",
                    ""
                ),
                row("○", Some(2), "2d", "(untitled)", &folder, ""),
            ]
        );
        // The match itself is in the preview below the list, not repeated on the row.
        assert!(!out.contains("claude:") && !out.contains(MARK), "{out:?}");
    }

    #[test]
    fn a_row_has_fixed_columns_a_title_and_a_place() {
        let hit = Hit {
            id: "c1".into(),
            folder: "/home/me/dev/billing".into(),
            modified: NOW - 60,
            role: Some(Role::Claude),
            text: "the ledger is ready".into(),
            count: 12,
            title: Some("Ledger migration".into()),
        };
        let home = Path::new("/home/me");
        let shown = |hit: &Hit, state, place| plain(&search_display(hit, state, place, home, NOW));
        // Closed: the folder, with ~ for the home folder.
        assert_eq!(
            shown(&hit, live::Live::Closed, None),
            row("○", Some(12), "1m", "Ledger migration", "~/dev/billing", "")
        );
        // Open in Ring: where it is in Ring.
        assert_eq!(
            shown(&hit, live::Live::InRing, Some("api › billing")),
            row("●", Some(12), "1m", "Ledger migration", "api › billing", "")
        );
        assert!(shown(&hit, live::Live::Unknown, None).starts_with("? "));
        // Long titles and places are cut, so the columns stay in line.
        let long = Hit {
            title: Some("A very long title that goes on and on past the column".into()),
            folder: "/srv/projects/client/billing/service".into(),
            ..hit.clone()
        };
        let text = shown(&long, live::Live::Closed, None);
        assert!(
            text.contains("A very long title that goes on and on…  "),
            "{text}"
        );
        assert!(text.ends_with("  /srv/projects/cli…"), "{text}");
        // The recent list has no count, and does not repeat a prompt that is the title.
        let recent = Hit {
            role: None,
            count: 0,
            text: "first prompt".into(),
            ..hit
        };
        assert_eq!(
            plain(&search_display(
                &recent,
                live::Live::Closed,
                None,
                home,
                NOW
            )),
            row(
                "○",
                None,
                "1m",
                "Ledger migration",
                "~/dev/billing",
                "first prompt"
            )
        );
    }

    #[test]
    fn rows_search_without_rg_says_so_in_a_row() {
        let (env, _fake) = setup("rows-norg");
        let (code, out, _) = ring(&env, &["rows", "search", "ledger"], "");
        assert_eq!(code, 0);
        assert_eq!(out.lines().count(), 1, "{out}");
        let fields = fields(out.trim_end());
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], "note");
        assert!(
            fields[3].contains("ripgrep") && fields[3].contains("brew install"),
            "{out}"
        );
    }

    #[test]
    fn rows_search_works_when_ring_is_not_running() {
        let (env, fake) = setup("rows-noring");
        fake.stop();
        let (code, out, _) = ring(&env, &["rows", "search"], "");
        assert_eq!(code, 0);
        // Nothing is open in a Ring that is not running, and the check outside lists only
        // `c2`: `c1` is closed.
        assert!(plain(&out).contains("○  1m  use the ledger table"), "{out}");
    }

    #[test]
    fn rows_find_lists_open_panes() {
        let (env, fake) = setup("rows-find");
        let (code, out, _) = ring(&env, &["rows", "find"], "");
        assert_eq!(code, 0);
        let rows: Vec<Vec<&str>> = out.lines().map(fields).collect();
        assert_eq!(rows.len(), 3, "{out}");
        assert!(
            rows.iter().all(|row| row.len() == 4 && row[0] == "tab"),
            "{out}"
        );
        assert_eq!(rows[0][1], "w1:p1");
        assert_eq!(plain(rows[2][3]), "web › main  ~/dev/web");
        let (_, out, _) = ring(&env, &["rows", "find", "missing", "token"], "");
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(
            plain(&out).contains("on screen: error: missing token"),
            "{out}"
        );
        fake.stop();
        let (code, out, _) = ring(&env, &["rows", "find"], "");
        assert_eq!((code, fields(out.trim_end())[0]), (0, "note"));
        assert!(out.contains("Ring is not running"), "{out}");
    }

    #[test]
    fn a_screen_is_cut_to_the_preview_and_not_wrapped() {
        let red = "\u{1b}[31m";
        let screen = format!("one\ntwo\n{red}abcdefghij{RESET}\nlast line\n\n\n{RESET}");
        // The newest lines that fit, each cut to the width; colour codes take no room.
        assert_eq!(
            fit(&screen, Some((2, 6)), 0),
            format!("{red}abcde…{RESET}\nlast …{RESET}\n{RESET}")
        );
        // Room for everything: nothing is cut, and the blank end is gone.
        assert_eq!(
            fit(&screen, Some((10, 40)), 0),
            format!("one\ntwo\n{red}abcdefghij{RESET}\nlast line\n{RESET}")
        );
        // No size known: as it came.
        assert_eq!(fit(&screen, None, 0), screen);
        // Moved 3 to the right: each line starts 3 further in, after a mark that says so.
        // A colour that began in the part moved past still applies.
        assert_eq!(
            fit(&screen, Some((2, 6)), 3),
            format!("…{red}defg…{RESET}\n…t li…{RESET}\n{RESET}")
        );
        assert_eq!(
            fit(&screen, Some((2, 40)), 3),
            format!("…{red}defghij{RESET}\n…t line\n{RESET}")
        );
    }

    #[test]
    fn the_preview_moves_sideways_in_steps_and_stops_at_the_left_edge() {
        let file = crate::testing::temp_dir("shift").join("shift");
        assert_eq!(shift_at(&file), 0);
        assert_eq!((move_shift(&file, 20), shift_at(&file)), (20, 20));
        assert_eq!(move_shift(&file, 20), 40);
        assert_eq!(move_shift(&file, -100), 0);
    }

    #[test]
    fn timing_reports_each_step_without_titles() {
        let (env, fake) = setup("timing");
        let (code, out, _) = ring(&env, &["timing", "ledger"], "");
        assert_eq!(code, 0, "{out}");
        for wanted in [
            "ring timing: ",
            "list the panes",
            "read every screen, one by one",
            "slowest: ",
            "find \"ledger\", as the popup does",
            "ask Claude what is open",
            "search \"ledger\", as the popup does",
        ] {
            assert!(out.contains(wanted), "{wanted}: {out}");
        }
        // Pane ids and agents only: no titles, folders or text from a screen.
        assert!(
            !out.contains("billing") && !out.contains("missing token"),
            "{out}"
        );
        drop(fake);
    }

    #[test]
    fn find_rows_are_coloured_by_part() {
        let (env, fake) = setup("rows-colour");
        let (_, out, _) = ring(&env, &["rows", "find"], "");
        let rows: Vec<Vec<&str>> = out.lines().map(fields).collect();
        // Place in cyan, the agent by its status, the group in magenta, the folder dim.
        assert_eq!(
            rows[0][3],
            format!(
                "{CYAN}api › billing{RESET}  {DIM}claude idle{RESET}  \
                 {MAGENTA}[Acme]{RESET}  {DIM}~/dev/api{RESET}"
            )
        );
        // A title has the default colour; its escape codes were removed before colouring.
        assert!(
            rows[1][3].contains(&format!("{RESET}  vim todo[2J  {MAGENTA}")),
            "{out:?}"
        );
        for (status, colour) in [("working", YELLOW), ("blocked", RED), ("done", GREEN)] {
            fake.panes(
                json!([{"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1",
                "cwd": "/x", "agent": "claude", "agent_status": status}]),
            );
            let (_, out, _) = ring(&env, &["rows", "find"], "");
            assert!(
                out.contains(&format!("{colour}claude {status}{RESET}")),
                "{out:?}"
            );
        }
        // A match row: the label dim, each matched word marked.
        fake.panes(
            json!([{"pane_id": "w2:p1", "workspace_id": "w2", "tab_id": "w2:t1",
            "cwd": "/x"}]),
        );
        let (_, out, _) = ring(&env, &["rows", "find", "missing token"], "");
        assert_eq!(
            fields(out.trim_end())[3],
            format!(
                "{CYAN}web › main{RESET}  {DIM}on screen:{RESET} \
                 error: {MARK}missing{UNMARK} {MARK}token{UNMARK}"
            )
        );
        for line in out.lines() {
            assert!(!plain(line).contains('\u{1b}'), "{line:?}");
        }
    }

    #[test]
    fn preview_shows_the_conversation_or_the_screen() {
        let (env, fake) = setup("preview");
        let (code, out, _) = ring(&env, &["preview", "chat", "c1", "/x", "ledger"], "");
        // The folder first, then each message with a blank line after it; who is in colour
        // and the term is marked.
        assert_eq!(code, 0);
        assert_eq!(
            plain(&out),
            "chat in /x\n1 message with \"ledger\", newest first\n\nyou     use the ledger table\n\n"
        );
        assert!(out.contains(&format!("{YELLOW}1 message with")), "{out:?}");
        assert!(out.contains(&format!("{GREEN}you   {RESET}")), "{out:?}");
        assert!(out.contains(&format!("{HIT}ledger{RESET}")), "{out:?}");
        let (code, out, _) = ring(&env, &["preview", "tab", "w2:p1", "/x", ""], "");
        assert_eq!(code, 0);
        assert!(out.contains("error: missing token"), "{out}");
        assert!(
            plain(&out).starts_with("the screen of this tab now\n\n"),
            "{out}"
        );
        let asked = &fake.requests_for("pane.read")[0]["params"];
        assert_eq!(asked["lines"], json!(PREVIEW_LINES));
        // In colour: herdr is asked for the screen with its colour codes.
        assert_eq!(
            (&asked["format"], &asked["strip_ansi"]),
            (&json!("ansi"), &json!(false))
        );
        assert_eq!(ring(&env, &["preview", "note", "-", "-"], "").0, 0);
    }

    #[test]
    fn an_empty_list_says_why() {
        let (mut env, fake) = setup("rows-why");
        let dir = env.paths.config_dir.clone();
        // An rg that finds nothing.
        env.search.as_mut().unwrap().rg = crate::testing::script(&dir, "rg", "exit 1");
        for (args, wanted) in [
            (&["rows", "search", "a"][..], "Type two or more characters"),
            (&["rows", "search", "zzzz"], "Nothing found for: zzzz"),
            (&["rows", "find", "a"], "Type two or more characters"),
            (&["rows", "find", "a", "b"], "Type two or more characters"),
            (&["rows", "find", "zzzz"], "Nothing open matches: zzzz"),
        ] {
            let (code, out, _) = ring(&env, args, "");
            assert_eq!(code, 0, "{args:?}");
            assert_eq!(out.lines().count(), 1, "{args:?}: {out}");
            let fields = fields(out.trim_end());
            assert_eq!((fields.len(), fields[0]), (4, "note"), "{out}");
            assert!(fields[3].contains(wanted), "{args:?}: {out}");
        }
        env.search.as_mut().unwrap().projects_dir = dir.join("no-projects");
        let (_, out, _) = ring(&env, &["rows", "search"], "");
        assert!(
            out.starts_with("note\t") && out.contains("No conversations"),
            "{out}"
        );
        drop(fake);
    }

    #[test]
    fn the_screen_preview_keeps_colours_and_no_other_control_codes() {
        let (env, fake) = setup("prev-safe");
        fake.screen(
            "w2:p1",
            "a \u{1b}[1;31mred\u{1b}[0m one\n\u{1b}[2Jline\ttwo\u{7}\u{1b}]0;title\u{7} end\u{1b}(B\n\u{1b}[",
        );
        let (_, out, _) = ring(&env, &["preview", "tab", "w2:p1", "/x", ""], "");
        let screen = out.split_once("\n\n").unwrap().1;
        assert_eq!(
            screen,
            "a \u{1b}[1;31mred\u{1b}[0m one\nline two end\n\u{1b}[0m"
        );
    }

    #[test]
    fn open_tab_focuses_the_pane() {
        let (env, fake) = setup("open-tab");
        let (code, _, _) = ring(&env, &["open", "tab", "w1:p2", "/x"], "");
        assert_eq!(code, 0);
        assert_eq!(
            fake.requests_for("pane.focus")[0]["params"],
            json!({"pane_id": "w1:p2"})
        );
    }

    #[test]
    fn open_chat_declined_changes_nothing() {
        let (env, fake) = setup("open-no");
        for answer in ["n\n", "\n", "", "maybe\n"] {
            let (code, out, _) = ring(&env, &["open", "chat", "c2", &folder(&env)], answer);
            assert_eq!(code, 0, "{answer:?}");
            assert!(
                out.contains("open in another terminal") && out.contains("[y/N]"),
                "{out}"
            );
            assert!(out.contains("not opened"), "{out}");
        }
        assert!(fake.requests_for("tab.create").is_empty());
    }

    #[test]
    fn open_chat_with_yes_resumes() {
        let (env, fake) = setup("open-yes");
        let (code, _, _) = ring(&env, &["open", "chat", "c2", &folder(&env)], "y\n");
        assert_eq!(code, 0);
        assert_eq!(fake.requests_for("tab.create").len(), 1);
        assert_eq!(
            fake.requests_for("pane.send_input")[0]["params"]["text"],
            json!("claude --resume c2")
        );
    }

    #[test]
    fn open_chat_says_why_it_refused() {
        let (env, fake) = setup("open-refused");
        let (code, out, _) = ring(&env, &["open", "chat", "c3", "/nonexistent/x"], "");
        assert_eq!(code, 1);
        assert!(
            out.contains("its folder no longer exists: /nonexistent/x"),
            "{out}"
        );
        fake.stop();
        let (code, out, _) = ring(&env, &["open", "chat", "c3", &folder(&env)], "");
        assert_eq!(code, 1);
        assert!(out.contains("ring is not running"), "{out}");
    }

    #[test]
    fn search_without_fzf_says_what_to_install() {
        let (env, _fake) = setup("nofzf");
        for command in ["search", "find"] {
            let (code, out, _) = ring(&env, &[command], "");
            assert_eq!(code, 1);
            assert!(out.contains("fzf") && out.contains("brew install"), "{out}");
        }
    }

    #[test]
    fn none_of_the_new_commands_exits_2() {
        let (env, _fake) = setup("pop-never2");
        for args in [
            &["search"][..],
            &["find"],
            &["rows"],
            &["rows", "nonsense"],
            &["preview"],
            &["preview", "nonsense", "x", "y"],
            &["open"],
            &["open", "chat"],
            &["open", "nonsense", "x", "y"],
            &["open", "chat", "../x", "/tmp"],
        ] {
            assert_ne!(ring(&env, args, "").0, 2, "{args:?}");
        }
        let (code, out, err) = ring(&env, &["open", "nonsense", "x", "y"], "");
        assert_eq!((code, out.as_str()), (EXIT_USAGE, ""));
        assert!(err.contains("ring open"), "{err}");
    }

    #[test]
    fn help_lists_search_and_find() {
        let (env, _fake) = setup("pop-help");
        let (_, out, _) = ring(&env, &["help"], "");
        for wanted in [
            "ring search",
            "ring find",
            "ring rows",
            "used by the popups",
        ] {
            assert!(out.contains(wanted), "{wanted}: {out}");
        }
    }
}

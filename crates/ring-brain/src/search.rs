//! Search over Claude transcripts: the rows for the Search popup and its preview.
//!
//! `rg` finds which transcripts hold the term; this module then reads those files and keeps
//! the messages that really hold it, so a match in a file path or other metadata is not a hit.
//! Everything outside the process comes through `SearchEnv`, so tests supply their own.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use crate::transcript::{one_line, valid_id, Line, Role};

/// Everything outside the process that search needs.
#[derive(Clone, Debug)]
pub struct SearchEnv {
    /// `~/.claude/projects`
    pub projects_dir: PathBuf,
    pub rg: PathBuf,
    pub fzf: PathBuf,
    pub claude: PathBuf,
    /// This binary, for the commands fzf calls back.
    pub exe: PathBuf,
    /// Unix seconds.
    pub now: u64,
}

impl SearchEnv {
    pub fn from_process(home: &Path) -> Self {
        SearchEnv {
            projects_dir: home.join(".claude").join("projects"),
            rg: PathBuf::from("rg"),
            fzf: PathBuf::from("fzf"),
            claude: PathBuf::from("claude"),
            exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ring")),
            now: UNIX_EPOCH.elapsed().map_or(0, |since| since.as_secs()),
        }
    }
}

/// Conversations shown per query.
pub const MAX_FILES: usize = 40;
/// Characters of text shown per row.
pub const SNIPPET: usize = 110;
/// Characters of each message shown in the preview.
const PREVIEW_WIDTH: usize = 240;
/// How many lines from the top of a transcript are read for the first prompt.
const PROMPT_WITHIN: usize = 40;

/// One row: a conversation, and for a term its best matching message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The conversation id: the transcript's file name, which is what `claude --resume` takes.
    pub id: String,
    /// The folder the conversation started in, where it must be resumed.
    pub folder: String,
    pub modified: u64,
    /// Who said the matching message; `None` in the recent list.
    pub role: Option<Role>,
    pub text: String,
    /// How many of the conversation's messages hold the term; with several words, that number
    /// for each word, added up. 0 in the recent list.
    pub count: usize,
    /// The title Claude Code gave the conversation, if any.
    pub title: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SearchError {
    RgMissing,
    RgFailed(String),
}

/// The words of a query: what is between its spaces, each once. A word of one character is
/// left out, so the list does not empty each time a new word is started.
pub fn words(term: &str) -> Vec<&str> {
    let mut words: Vec<&str> = Vec::new();
    for word in term.split_whitespace() {
        let known = words
            .iter()
            .any(|other| other.to_lowercase() == word.to_lowercase());
        if word.chars().count() > 1 && !known {
            words.push(word);
        }
    }
    words
}

/// Recent conversations when `term` is empty, else the conversations that hold every word of
/// `term`. A term with no word of two characters or more finds nothing.
pub fn hits(env: &SearchEnv, term: &str) -> Result<Vec<Hit>, SearchError> {
    let words = words(term);
    match (term.trim().is_empty(), words.is_empty()) {
        (true, _) => Ok(recent(env)),
        (false, true) => Ok(Vec::new()),
        (false, false) => matching(env, &words),
    }
}

/// A transcript file and when it last changed.
struct Transcript {
    path: PathBuf,
    id: String,
    modified: u64,
}

/// `path` as a conversation's transcript: `<projects>/<project>/<id>.jsonl` and nowhere deeper,
/// so nothing under `subagents/` counts.
fn transcript(projects_dir: &Path, path: &Path) -> Option<Transcript> {
    if path.parent()?.parent()? != projects_dir || path.extension()? != "jsonl" {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    valid_id(id).then(|| Transcript {
        path: path.to_path_buf(),
        id: id.to_string(),
        modified: modified
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    })
}

fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
}

/// Those of `paths` that are transcripts, newest first.
fn newest(projects_dir: &Path, paths: impl Iterator<Item = PathBuf>) -> Vec<Transcript> {
    let mut found: Vec<Transcript> = paths
        .filter_map(|path| transcript(projects_dir, &path))
        .collect();
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    found
}

/// Call `each` with every line of the file until it returns false.
fn read_lines(path: &Path, mut each: impl FnMut(&str) -> bool) {
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut reader = BufReader::new(file);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => return,
            Ok(_) if !each(&String::from_utf8_lossy(&bytes)) => return,
            Ok(_) => {}
        }
    }
}

/// `work` on every item, on up to 8 threads, results in the items' order.
pub(crate) fn parallel_map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = items.len().min(8);
    if threads <= 1 {
        return items.iter().map(work).collect();
    }
    let next = AtomicUsize::new(0);
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            return mine;
                        };
                        mine.push((index, work(item)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap_or_default())
            .collect()
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// The recent list: each conversation with the first thing the user typed in it.
fn recent(env: &SearchEnv) -> Vec<Hit> {
    let mut files = newest(
        &env.projects_dir,
        entries(&env.projects_dir).flat_map(|project| entries(&project)),
    );
    files.truncate(MAX_FILES);
    parallel_map(&files, first_prompt)
        .into_iter()
        .flatten()
        .collect()
}

fn first_prompt(file: &Transcript) -> Option<Hit> {
    let (mut known, mut folder, mut prompt) = (false, None, None);
    read_lines(&file.path, |line| {
        let Some(line) = Line::parse(line) else {
            return true;
        };
        let (id, cwd) = line.identity();
        known |= id.is_some();
        folder = folder.take().or(cwd);
        if prompt.is_none() {
            prompt = line
                .message()
                .filter(|message| message.role == Role::Typed)
                .map(|message| snippet(&message.text, "", SNIPPET));
        }
        !(known && folder.is_some() && prompt.is_some())
    });
    known.then(|| Hit {
        id: file.id.clone(),
        folder: folder.unwrap_or_default(),
        modified: file.modified,
        role: None,
        text: prompt.unwrap_or_else(|| "(no prompt)".to_string()),
        count: 0,
        title: crate::transcript::last_title(&file.path),
    })
}

/// One word of a search term in the forms the scan needs.
struct Needle {
    /// As typed.
    term: String,
    /// Lowercase, to compare with a message's lowercase text.
    lower: String,
    /// As it appears inside a JSON string, ASCII-lowercase: a cheap test on a raw line.
    raw: Vec<u8>,
}

impl Needle {
    fn new(term: &str) -> Self {
        Needle {
            term: term.to_string(),
            lower: term.to_lowercase(),
            raw: json_escaped(term).to_ascii_lowercase().into_bytes(),
        }
    }

    /// Whether a raw transcript line could hold the term. Never false for a line that does.
    fn may_be_in(&self, line: &str) -> bool {
        if self.term.is_ascii() {
            contains_ignoring_ascii_case(line.as_bytes(), &self.raw)
        } else {
            line.to_lowercase().contains(&self.lower)
        }
    }

    fn is_in(&self, text: &str) -> bool {
        text.to_lowercase().contains(&self.lower)
    }
}

/// `term` as it is written inside a JSON string: quotes and backslashes escaped.
fn json_escaped(term: &str) -> String {
    let quoted = serde_json::Value::from(term).to_string();
    quoted[1..quoted.len() - 1].to_string()
}

/// Whether `hay` holds `needle`, which is ASCII-lowercase, ignoring ASCII case.
fn contains_ignoring_ascii_case(hay: &[u8], needle: &[u8]) -> bool {
    let Some((first, rest)) = needle.split_first() else {
        return true;
    };
    let mut from = 0;
    while let Some(found) = hay[from..]
        .iter()
        .position(|byte| byte.to_ascii_lowercase() == *first)
    {
        from += found + 1;
        if hay
            .get(from..from + rest.len())
            .is_some_and(|next| next.eq_ignore_ascii_case(rest))
        {
            return true;
        }
    }
    false
}

/// The transcripts `rg` says hold every word: one `rg` per word, side by side.
fn files_holding_all(env: &SearchEnv, words: &[&str]) -> Result<Vec<PathBuf>, SearchError> {
    let mut lists = parallel_map(words, |word| files_holding(env, word)).into_iter();
    let mut files = lists.next().unwrap_or(Ok(Vec::new()))?;
    for list in lists {
        let list: std::collections::HashSet<PathBuf> = list?.into_iter().collect();
        files.retain(|file| list.contains(file));
    }
    Ok(files)
}

/// The transcripts `rg` says hold the word. `rg` is given the word as it is written in the
/// file (JSON-escaped), as a fixed string after `--`, so it is never an option or a pattern.
fn files_holding(env: &SearchEnv, term: &str) -> Result<Vec<PathBuf>, SearchError> {
    let output = std::process::Command::new(&env.rg)
        .args(["--no-config", "-l", "-i", "-F", "--no-ignore"])
        .args(["-g", "*.jsonl", "--"])
        .arg(json_escaped(term))
        .arg(&env.projects_dir)
        .output()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => SearchError::RgMissing,
            _ => SearchError::RgFailed(error.to_string()),
        })?;
    let listed: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(PathBuf::from)
        .collect();
    match output.status.code() {
        Some(0) => Ok(listed),
        // 1 means nothing was found.
        Some(1) => Ok(Vec::new()),
        // rg exits 2 when any file gave an error, even if others matched: a transcript that
        // a live session removed mid-search must not hide every result.
        Some(2) if !listed.is_empty() => Ok(listed),
        _ => Err(SearchError::RgFailed(one_line(&String::from_utf8_lossy(
            &output.stderr,
        )))),
    }
}

fn matching(env: &SearchEnv, words: &[&str]) -> Result<Vec<Hit>, SearchError> {
    // rg also lists files that hold a word only in metadata, so every listed file is read
    // and the limit is applied to the conversations that really matched.
    let files = newest(
        &env.projects_dir,
        files_holding_all(env, words)?.into_iter(),
    );
    let needles: Vec<Needle> = words.iter().map(|word| Needle::new(word)).collect();
    let mut found: Vec<Hit> = parallel_map(&files, |file| matches_in(file, &needles))
        .into_iter()
        .flatten()
        .collect();
    // The conversation that says it most comes first; then the newest.
    found.sort_by(|a, b| {
        (b.count, b.modified)
            .cmp(&(a.count, a.modified))
            .then_with(|| a.id.cmp(&b.id))
    });
    found.truncate(MAX_FILES);
    Ok(found)
}

/// One conversation's row for the words of a term: how many of its messages hold each word,
/// and the best message to show. Best is the one that holds the most of the words; then what
/// the user typed, then Claude, then tool output; the newest within each. `None` unless every
/// word is in some message; the words need not be in the same one.
fn matches_in(file: &Transcript, needles: &[Needle]) -> Option<Hit> {
    let (mut known, mut folder, mut title) = (false, None::<String>, None::<String>);
    // How many of the words the best message holds, who said it, and its text.
    let mut best: Option<(usize, Role, String)> = None;
    let mut counts = vec![0_usize; needles.len()];
    // What the user first typed names a conversation that has no title. It is near the top.
    let (mut prompt, mut early) = (None::<String>, PROMPT_WITHIN);
    read_lines(&file.path, |raw| {
        let wanted = needles.iter().any(|needle| needle.may_be_in(raw));
        let titled = raw.contains("\"ai-title\"");
        let opening = early > 0 && prompt.is_none();
        early = early.saturating_sub(1);
        if !wanted && !titled && !opening && known && folder.is_some() {
            return true;
        }
        let Some(line) = Line::parse(raw) else {
            return true;
        };
        let (id, cwd) = line.identity();
        known |= id.is_some();
        folder = folder.take().or(cwd);
        title = line.title().or(title.take());
        let message = line.message();
        if let Some(first) = message
            .as_ref()
            .filter(|m| opening && m.role == Role::Typed)
        {
            prompt = Some(snippet(&first.text, "", SNIPPET));
        }
        if let Some(message) = message.filter(|_| wanted) {
            let mut held = 0;
            for (count, needle) in counts.iter_mut().zip(needles) {
                if needle.is_in(&message.text) {
                    *count += 1;
                    held += 1;
                }
            }
            // A later message that is as good replaces an earlier one.
            let better = best.as_ref().is_none_or(|(most, role, _)| {
                held > *most || (held == *most && message.role <= *role)
            });
            if held > 0 && better {
                best = Some((held, message.role, message.text));
            }
        }
        true
    });
    let (_, role, text) = best.filter(|_| known && counts.iter().all(|count| *count > 0))?;
    let term = needles
        .iter()
        .map(|needle| needle.term.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    Some(Hit {
        id: file.id.clone(),
        folder: folder.unwrap_or_default(),
        modified: file.modified,
        role: Some(role),
        text: snippet(&text, &term, SNIPPET),
        count: counts.iter().sum(),
        title: title.or(prompt),
    })
}

/// Where `needle` starts in `chars`, ignoring case.
fn find_ignoring_case(chars: &[char], needle: &str) -> Option<usize> {
    let lower = |c: &char| c.to_lowercase().next().unwrap_or(*c);
    let needle: Vec<char> = needle.chars().map(|c| lower(&c)).collect();
    if needle.is_empty() {
        return None;
    }
    chars
        .windows(needle.len())
        .position(|window| window.iter().map(lower).eq(needle.iter().copied()))
}

/// The text around the first of `term`'s words in it, cut to `width`, one line. `…` in front
/// when the start was cut.
pub fn snippet(text: &str, term: &str, width: usize) -> String {
    let chars: Vec<char> = one_line(text).chars().collect();
    if chars.len() <= width {
        return chars.into_iter().collect();
    }
    let at = words(term)
        .iter()
        .filter_map(|word| find_ignoring_case(&chars, word))
        .min()
        .unwrap_or(0);
    let start = at.saturating_sub(width / 3).min(chars.len() - width);
    let body: String = chars[start..start + width].iter().collect();
    if start > 0 {
        format!("…{body}")
    } else {
        body
    }
}

/// `text` with `on` and `off` around every place one of `term`'s words is, ignoring case.
pub fn highlight(text: &str, term: &str, on: &str, off: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let words = words(term);
    let part = |range: &[char]| range.iter().collect::<String>();
    let (mut marked, mut from) = (String::new(), 0);
    loop {
        // The next place any word is; where two start together, the longer one.
        let next = words
            .iter()
            .filter_map(|word| {
                let found = find_ignoring_case(&chars[from..], word)?;
                Some((from + found, word.chars().count()))
            })
            .min_by_key(|(start, width)| (*start, std::cmp::Reverse(*width)));
        let Some((start, width)) = next else {
            break;
        };
        marked.push_str(&format!(
            "{}{on}{}{off}",
            part(&chars[from..start]),
            part(&chars[start..start + width])
        ));
        from = start + width;
    }
    marked.push_str(&part(&chars[from..]));
    marked
}

/// The words as they are named in a heading: `"a"`, or `"a" or "b"`.
fn named(words: &[&str]) -> String {
    let quoted: Vec<String> = words.iter().map(|word| format!("\"{word}\"")).collect();
    quoted.join(" or ")
}

/// "now", "5m", "3h", "2d".
pub fn age(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then);
    match secs {
        0..=59 => "now".to_string(),
        60..=3_599 => format!("{}m", secs / 60),
        3_600..=86_399 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// How many matching messages the preview shows.
const PREVIEW_MATCHES: usize = 8;

/// Whether a message is a tool call and nothing else: `[Name] {…}`, as `transcript` writes one.
fn bare_tool_call(text: &str) -> bool {
    let name = text
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] {"))
        .map_or("", |(name, _)| name);
    name.chars().any(char::is_alphabetic)
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

/// The preview of a conversation: a heading line, then the messages. For a term: the messages
/// that hold one of its words, each cut around the word; the ones that hold more of the words
/// first, the newest first within those. With no term, or when no message holds a word: the
/// end of the conversation, without tool output.
pub fn preview(env: &SearchEnv, id: &str, term: &str) -> String {
    let path = valid_id(id)
        .then(|| entries(&env.projects_dir).map(|project| project.join(format!("{id}.jsonl"))))
        .and_then(|mut paths| paths.find(|path| path.is_file()));
    let Some(path) = path else {
        return "No transcript found.\n".to_string();
    };
    let words = words(term);
    let needles: Vec<Needle> = words.iter().map(|word| Needle::new(word)).collect();
    // A matching message with how many of the words it holds.
    let (mut said, mut matching): (Vec<String>, Vec<(usize, String)>) = (Vec::new(), Vec::new());
    read_lines(&path, |raw| {
        let Some(message) = Line::parse(raw).and_then(|line| line.message()) else {
            return true;
        };
        let who = match message.role {
            Role::Typed => "you",
            Role::Claude => "claude",
            Role::Tool => "tool",
        };
        let line = format!("{who:<6}  {}", snippet(&message.text, term, PREVIEW_WIDTH));
        let held = needles
            .iter()
            .filter(|needle| needle.is_in(&message.text))
            .count();
        if held > 0 {
            matching.push((held, line));
        } else if message.role != Role::Tool && !bare_tool_call(&message.text) {
            said.push(line);
        }
        true
    });
    let count = |n: usize| format!("{n} message{}", if n == 1 { "" } else { "s" });
    let (heading, shown): (String, Vec<String>) = if matching.is_empty() {
        let shown = said.split_off(said.len().saturating_sub(6));
        let end = format!("last {}, newest at the bottom", count(shown.len()));
        match words.is_empty() {
            false => (
                format!("No message with {}. The {end}", named(&words)),
                shown,
            ),
            true => (format!("The {end}"), shown),
        }
    } else {
        let all = matching.len();
        matching.reverse();
        // A stable sort: the newest stay first among messages that hold as many words.
        matching.sort_by_key(|(held, _)| std::cmp::Reverse(*held));
        let shown: Vec<String> = matching
            .into_iter()
            .take(PREVIEW_MATCHES)
            .map(|(_, line)| line)
            .collect();
        let of = match shown.len() == all {
            true => count(all),
            false => format!("{} of {}", shown.len(), count(all)),
        };
        let order = match words.len() {
            1 => "newest first",
            _ => "the ones with the most words first",
        };
        (format!("{of} with {}, {order}", named(&words)), shown)
    };
    // The first line says what the rest is. It starts with "# " so the popup can colour it.
    let mut text = format!("# {heading}\n{}", shown.join("\n"));
    text.push('\n');
    text
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::json;

    use super::*;
    use crate::testing::temp_dir;

    pub(crate) const NOW: u64 = 2_000_000_000;

    /// One transcript line of `role` holding `text`, for conversation `id` in `folder`.
    pub(crate) fn line(role: Role, id: &str, folder: &str, text: &str) -> String {
        let (kind, content) = match role {
            Role::Typed => ("user", json!(text)),
            Role::Claude => ("assistant", json!([{"type":"text","text":text}])),
            Role::Tool => (
                "user",
                json!([{"type":"tool_result","tool_use_id":"t","content":text}]),
            ),
        };
        json!({"type":kind,"sessionId":id,"cwd":folder,"message":{"content":content}}).to_string()
    }

    /// Write one transcript and set its modified time.
    pub(crate) fn write(path: &Path, modified: u64, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(modified))
            .unwrap();
    }

    /// One transcript to write: `(folder, id, modified, messages)`.
    pub(crate) type Chat<'a> = (&'a str, &'a str, u64, &'a [(Role, &'a str)]);

    /// Transcripts under a fresh projects folder.
    pub(crate) fn projects(tag: &str, all: &[Chat]) -> PathBuf {
        let dir = temp_dir(tag).join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        for (folder, id, modified, messages) in all {
            let lines: Vec<String> = messages
                .iter()
                .map(|(role, text)| line(*role, id, folder, text))
                .collect();
            let project = folder.replace('/', "-");
            write(
                &dir.join(project).join(format!("{id}.jsonl")),
                *modified,
                &lines,
            );
        }
        dir
    }

    /// A `SearchEnv` on `dir` whose outside programs do not exist.
    pub(crate) fn env(dir: &Path) -> SearchEnv {
        let missing = PathBuf::from("/nonexistent/program");
        SearchEnv {
            projects_dir: dir.to_path_buf(),
            rg: missing.clone(),
            fzf: missing.clone(),
            claude: missing.clone(),
            exe: missing,
            now: NOW,
        }
    }

    /// The same with the real `rg`, or `None` when it is not installed.
    pub(crate) fn env_with_rg(dir: &Path) -> Option<SearchEnv> {
        let rg = PathBuf::from("rg");
        std::process::Command::new(&rg)
            .arg("--version")
            .output()
            .ok()?;
        Some(SearchEnv { rg, ..env(dir) })
    }

    macro_rules! rg_env {
        ($dir:expr) => {{
            let Some(env) = env_with_rg($dir) else {
                eprintln!("skipped: rg not installed");
                return;
            };
            env
        }};
    }

    fn ids(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.id.as_str()).collect()
    }

    #[test]
    fn an_empty_term_lists_recent_conversations_newest_first() {
        let dir = projects(
            "recent",
            &[
                (
                    "/r/a",
                    "c1",
                    100,
                    &[(Role::Typed, "first a"), (Role::Typed, "later a")],
                ),
                (
                    "/r/b",
                    "c2",
                    300,
                    &[(Role::Claude, "hello"), (Role::Typed, "first b")],
                ),
                ("/r/c", "c3", 200, &[(Role::Claude, "only claude")]),
            ],
        );
        let hits = hits(&env(&dir), "").unwrap();
        assert_eq!(ids(&hits), ["c2", "c3", "c1"]);
        assert_eq!(hits[0].text, "first b");
        assert_eq!(hits[1].text, "(no prompt)");
        assert_eq!(hits[2].text, "first a");
        assert_eq!((hits[0].folder.as_str(), hits[0].modified), ("/r/b", 300));
        assert!(hits.iter().all(|hit| hit.role.is_none()));
    }

    #[test]
    fn the_recent_list_stops_at_max_files() {
        let names: Vec<String> = (0..45).map(|n| format!("c{n}")).collect();
        let all: Vec<Chat> = names
            .iter()
            .enumerate()
            .map(|(n, id)| {
                (
                    "/r/a",
                    id.as_str(),
                    n as u64 + 1,
                    &[(Role::Typed, "hi")][..],
                )
            })
            .collect();
        let dir = projects("max", &all);
        let hits = hits(&env(&dir), "").unwrap();
        assert_eq!(hits.len(), MAX_FILES);
        assert_eq!(hits[0].id, "c44");
    }

    #[test]
    fn subagent_transcripts_are_never_listed() {
        let dir = projects("sub", &[("/r/a", "c1", 100, &[(Role::Typed, "plain")])]);
        write(
            &dir.join("-r-a/c1/subagents/agent-1.jsonl"),
            500,
            &[line(
                Role::Typed,
                "c9",
                "/r/a",
                "the ledger inside a subagent",
            )],
        );
        assert_eq!(ids(&hits(&env(&dir), "").unwrap()), ["c1"]);
        let env = rg_env!(&dir);
        assert_eq!(hits(&env, "ledger").unwrap(), vec![]);
    }

    #[test]
    fn a_file_with_no_conversation_id_gives_nothing() {
        let dir = projects("noid", &[]);
        write(
            &dir.join("-r-a/c1.jsonl"),
            100,
            &[r#"{"type":"summary"}"#.into()],
        );
        assert_eq!(hits(&env(&dir), "").unwrap(), vec![]);
    }

    #[test]
    fn a_one_character_term_finds_nothing() {
        let dir = projects("one", &[("/r/a", "c1", 100, &[(Role::Typed, "a b c")])]);
        // The rg path does not exist, so this also shows rg is not run.
        assert_eq!(hits(&env(&dir), "a"), Ok(vec![]));
    }

    #[test]
    fn a_term_finds_the_conversations_that_hold_it() {
        let dir = projects(
            "term",
            &[
                ("/r/a", "c1", 100, &[(Role::Typed, "use the ledger table")]),
                ("/r/b", "c2", 300, &[(Role::Typed, "nothing here")]),
                ("/r/c", "c3", 200, &[(Role::Claude, "the ledger is ready")]),
            ],
        );
        let env = rg_env!(&dir);
        let hits = hits(&env, "ledger").unwrap();
        assert_eq!(ids(&hits), ["c3", "c1"]);
        assert_eq!(hits[0].folder, "/r/c");
        assert_eq!(hits[1].text, "use the ledger table");
    }

    #[test]
    fn what_was_typed_ranks_above_claude_and_tools() {
        let dir = projects(
            "rank",
            &[(
                "/r/a",
                "c1",
                100,
                &[
                    (Role::Tool, "ledger from a tool"),
                    (Role::Claude, "ledger from claude"),
                    (Role::Typed, "old ledger typed"),
                    (Role::Typed, "new ledger typed"),
                ],
            )],
        );
        let env = rg_env!(&dir);
        let hits = hits(&env, "ledger").unwrap();
        // One row per conversation: its best match is the newest thing the user typed, and
        // every matching message is counted.
        let seen: Vec<_> = hits
            .iter()
            .map(|hit| (hit.role, hit.text.as_str(), hit.count))
            .collect();
        assert_eq!(seen, [(Some(Role::Typed), "new ledger typed", 4)]);
    }

    #[test]
    fn a_conversation_is_one_row_however_many_messages_match() {
        let messages = vec![(Role::Claude, "ledger again"); 10];
        let dir = projects("three", &[("/r/a", "c1", 100, &messages)]);
        let env = rg_env!(&dir);
        let hits = hits(&env, "ledger").unwrap();
        assert_eq!(
            (hits.len(), hits[0].count, hits[0].role),
            (1, 10, Some(Role::Claude))
        );
    }

    #[test]
    fn conversations_rank_by_how_many_messages_match() {
        let many: &[(Role, &str)] = &[
            (Role::Claude, "ledger"),
            (Role::Tool, "ledger"),
            (Role::Typed, "ledger"),
        ];
        let two: &[(Role, &str)] = &[(Role::Typed, "ledger"), (Role::Claude, "ledger")];
        let dir = projects(
            "byhits",
            &[
                ("/r/a", "old-many", 100, many),
                ("/r/b", "new-one", 900, &[(Role::Typed, "the ledger")]),
                ("/r/c", "mid-one", 500, &[(Role::Typed, "a ledger")]),
                ("/r/d", "mid-two", 400, two),
            ],
        );
        let env = rg_env!(&dir);
        // Most matches first; with the same number, the newest first.
        assert_eq!(
            ids(&hits(&env, "ledger").unwrap()),
            ["old-many", "mid-two", "new-one", "mid-one"]
        );
    }

    #[test]
    fn several_words_find_the_conversations_that_hold_every_one() {
        let both: &[(Role, &str)] = &[
            (Role::Typed, "the ledger first"),
            (Role::Claude, "the invoice later"),
        ];
        let together: &[(Role, &str)] = &[
            (Role::Tool, "ledger"),
            (Role::Claude, "an Invoice in the Ledger"),
            (Role::Typed, "ledger"),
            (Role::Typed, "invoice"),
        ];
        let dir = projects(
            "words",
            &[
                ("/r/a", "apart", 900, both),
                ("/r/b", "one-word", 800, &[(Role::Typed, "ledger ledger")]),
                ("/r/c", "together", 100, together),
            ],
        );
        let env = rg_env!(&dir);
        // Each word must be there, in the same message or not. The count is the messages that
        // hold each word, added up, and the larger count comes first.
        let found = hits(&env, "ledger  INVOICE").unwrap();
        let seen: Vec<_> = found
            .iter()
            .map(|hit| (hit.id.as_str(), hit.count))
            .collect();
        assert_eq!(seen, [("together", 5), ("apart", 2)]);
        // The row shows the message that holds the most of the words.
        assert_eq!(
            (found[0].role, found[0].text.as_str()),
            (Some(Role::Claude), "an Invoice in the Ledger")
        );
        // The order of the words does not matter, and a word said twice is one word.
        assert_eq!(
            ids(&hits(&env, "invoice ledger Ledger").unwrap()),
            ["together", "apart"]
        );
        // A word of one character is left out: the next word is still being typed.
        assert_eq!(
            ids(&hits(&env, "ledger i").unwrap()),
            ids(&hits(&env, "ledger").unwrap())
        );
        assert_eq!(hits(&env, "ledger zebra").unwrap(), vec![]);
        assert_eq!(hits(&env, "a b"), Ok(vec![]));
    }

    #[test]
    fn a_query_is_split_into_its_words() {
        assert_eq!(
            words("  the  Ledger\tTHE x table "),
            ["the", "Ledger", "table"]
        );
        assert_eq!(words("a"), Vec::<&str>::new());
        assert_eq!(words(""), Vec::<&str>::new());
    }

    #[test]
    fn the_title_claude_gave_the_conversation_is_read() {
        let dir = projects(
            "title",
            &[("/r/a", "c1", 100, &[(Role::Typed, "the ledger")])],
        );
        let file = dir.join("-r-a/c1.jsonl");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str("{\"type\":\"ai-title\",\"aiTitle\":\"Old name\"}\n");
        text.push_str("{\"type\":\"ai-title\",\"aiTitle\":\"Ledger\\tmigration\"}\n");
        std::fs::write(&file, text).unwrap();
        // The newest title wins, as one safe line; the recent list shows it too.
        let recent = hits(&env(&dir), "").unwrap();
        assert_eq!(recent[0].title.as_deref(), Some("Ledger migration"));
        let env = rg_env!(&dir);
        assert_eq!(
            hits(&env, "ledger").unwrap()[0].title.as_deref(),
            Some("Ledger migration")
        );
    }

    #[test]
    fn a_conversation_with_no_title_is_named_by_its_first_prompt() {
        let said: &[(Role, &str)] = &[
            (Role::Typed, "plan the migration"),
            (Role::Claude, "the ledger is next"),
        ];
        let dir = projects("untitled", &[("/r/a", "c1", 100, said)]);
        let env = rg_env!(&dir);
        let hits = hits(&env, "ledger").unwrap();
        assert_eq!(hits[0].title.as_deref(), Some("plan the migration"));
        assert_eq!(hits[0].text, "the ledger is next");
    }

    #[test]
    fn a_match_in_metadata_only_does_not_count() {
        let dir = projects(
            "meta",
            &[("/r/ledger", "c1", 100, &[(Role::Typed, "hello")])],
        );
        let env = rg_env!(&dir);
        assert_eq!(hits(&env, "ledger").unwrap(), vec![]);
    }

    #[test]
    fn the_term_is_plain_text() {
        let dir = projects(
            "plain",
            &[
                ("/r/a", "c1", 400, &[(Role::Typed, "run it with -x please")]),
                (
                    "/r/b",
                    "c2",
                    300,
                    &[(Role::Typed, "the pattern .* matches")],
                ),
                ("/r/c", "c3", 200, &[(Role::Typed, "an open [ bracket")]),
                ("/r/d", "c4", 100, &[(Role::Typed, "say \"hi\" to C:\\dir")]),
            ],
        );
        let env = rg_env!(&dir);
        for (term, id) in [
            ("-x", "c1"),
            (".*", "c2"),
            ("[ bracket", "c3"),
            ("\"hi\"", "c4"),
            ("C:\\d", "c4"),
        ] {
            assert_eq!(ids(&hits(&env, term).unwrap()), [id], "{term:?}");
        }
    }

    #[test]
    fn matching_ignores_case() {
        let dir = projects(
            "case",
            &[("/r/a", "c1", 100, &[(Role::Typed, "the ledger")])],
        );
        let env = rg_env!(&dir);
        assert_eq!(ids(&hits(&env, "LEDGER").unwrap()), ["c1"]);
    }

    #[test]
    fn snippet_centres_on_the_term_and_stays_one_line() {
        let text = format!(
            "{}\n\tthe ledger table{}",
            "word ".repeat(90),
            " end".repeat(4)
        );
        let cut = snippet(&text, "LEDGER", SNIPPET);
        assert!(cut.contains("ledger"), "{cut}");
        assert!(cut.starts_with('…'), "{cut}");
        assert!(cut.chars().count() <= SNIPPET + 1, "{cut}");
        assert!(!cut.contains('\n') && !cut.contains('\t'), "{cut:?}");
        // A short text is returned whole, and a missing term shows the start.
        assert_eq!(snippet("a  short\ttext", "short", SNIPPET), "a short text");
        let start = snippet(&"abc ".repeat(100), "zzz", 20);
        assert_eq!(start, "abc abc abc abc abc ");
    }

    #[test]
    fn highlight_marks_every_place_the_term_is() {
        assert_eq!(
            highlight("Acme docs, the acme site and ACME X", "acme", "<", ">"),
            "<Acme> docs, the <acme> site and <ACME> X"
        );
        assert_eq!(highlight("aaaa", "aa", "<", ">"), "<aa><aa>");
        // Nothing to mark: the text comes back as it was.
        assert_eq!(highlight("no match", "zzz", "<", ">"), "no match");
        assert_eq!(highlight("any text", "", "<", ">"), "any text");
        // Several words: each is marked; where two start together, the longer one.
        assert_eq!(
            highlight(
                "The ledger, then the ledgers",
                "ledger THE ledgers",
                "<",
                ">"
            ),
            "<The> <ledger>, <the>n <the> <ledgers>"
        );
    }

    #[test]
    fn rows_survive_tabs_and_escape_codes() {
        let dir = projects(
            "safe",
            &[("/r/a", "c1", 100, &[(Role::Typed, "a\tb\u{1b}[2Jc")])],
        );
        let hits = hits(&env(&dir), "").unwrap();
        assert_eq!(hits[0].text, "a b[2Jc");
    }

    #[test]
    fn age_reads_naturally() {
        let age = |secs| age(NOW, NOW - secs);
        assert_eq!(age(30), "now");
        assert_eq!(age(300), "5m");
        assert_eq!(age(7_200), "2h");
        assert_eq!(age(200_000), "2d");
        // A file dated in the future is "now", not a panic.
        assert_eq!(super::age(NOW, NOW + 50), "now");
    }

    #[test]
    fn a_missing_rg_is_reported() {
        let dir = projects(
            "norg",
            &[("/r/a", "c1", 100, &[(Role::Typed, "the ledger")])],
        );
        assert_eq!(hits(&env(&dir), "ledger"), Err(SearchError::RgMissing));
    }

    #[test]
    fn rg_errors_with_results_still_count() {
        // rg exits 2 when any file gave an error, even when it found matches in the others.
        let dir = projects(
            "rg2",
            &[("/r/a", "c1", 100, &[(Role::Typed, "the ledger")])],
        );
        let file = dir.join("-r-a/c1.jsonl");
        let mut env = env(&dir);
        let needs_no_config = "case \"$*\" in *--no-config*) ;; *) exit 3;; esac";
        env.rg = crate::testing::script(
            &dir,
            "rg-partial",
            &format!(
                "{needs_no_config}; echo '{}'; echo 'x: denied' >&2; exit 2",
                file.display()
            ),
        );
        assert_eq!(ids(&hits(&env, "ledger").unwrap()), ["c1"]);
        env.rg = crate::testing::script(&dir, "rg-broken", "echo 'bad flag' >&2; exit 2");
        assert_eq!(
            hits(&env, "ledger"),
            Err(SearchError::RgFailed("bad flag".into()))
        );
    }

    #[test]
    fn older_conversations_are_found_past_the_first_forty_files() {
        // The word is in every file's folder name, so rg lists all 45; only the oldest file
        // holds it in a message.
        let names: Vec<String> = (0..45).map(|n| format!("c{n}")).collect();
        let all: Vec<Chat> = names
            .iter()
            .enumerate()
            .map(|(n, id)| {
                let said: &[(Role, &str)] = if n == 0 {
                    &[(Role::Typed, "the ledger at last")]
                } else {
                    &[(Role::Typed, "nothing")]
                };
                ("/r/ledger", id.as_str(), n as u64 + 1, said)
            })
            .collect();
        let dir = projects("past40", &all);
        let env = rg_env!(&dir);
        assert_eq!(ids(&hits(&env, "ledger").unwrap()), ["c0"]);
    }

    #[test]
    fn the_end_of_a_conversation_leaves_out_bare_tool_calls() {
        let dir = projects(
            "prev-calls",
            &[(
                "/r/a",
                "c1",
                100,
                &[
                    (Role::Typed, "go"),
                    (Role::Claude, "[Bash] {\"command\":\"ls\"}"),
                    (Role::Claude, "[1] is the first item"),
                    (Role::Claude, "done now"),
                ],
            )],
        );
        assert_eq!(
            preview(&env(&dir), "c1", ""),
            "# The last 3 messages, newest at the bottom\nyou     go\nclaude  [1] is the first item\nclaude  done now\n"
        );
        // A search still finds what a tool was called with.
        assert!(preview(&env(&dir), "c1", "ls").contains("[Bash]"));
    }

    #[test]
    fn preview_shows_the_messages_that_match() {
        let dir = projects(
            "preview",
            &[(
                "/r/a",
                "c1",
                100,
                &[
                    (Role::Typed, "start"),
                    (Role::Claude, "the one\nbefore"),
                    (Role::Tool, "noise from a tool"),
                    (Role::Typed, "use the ledger"),
                    (Role::Claude, "after it"),
                    (Role::Tool, "the ledger again"),
                ],
            )],
        );
        // With a term: the messages that hold it, the newest first, and nothing else.
        assert_eq!(
            preview(&env(&dir), "c1", "LEDGER"),
            "# 2 messages with \"LEDGER\", newest first\ntool    the ledger again\nyou     use the ledger\n"
        );
        // Several words: the messages that hold any of them, the ones with the most first.
        assert_eq!(
            preview(&env(&dir), "c1", "ledger use tool"),
            "# 3 messages with \"ledger\" or \"use\" or \"tool\", the ones with the most words first\n\
             you     use the ledger\ntool    the ledger again\ntool    noise from a tool\n"
        );
        // A term no message holds: said so, then the end of the conversation.
        assert!(preview(&env(&dir), "c1", "zebra").starts_with(
            "# No message with \"zebra\". The last 4 messages, newest at the bottom\n"
        ),);
        // No term: the end of the conversation, without tool output.
        let end = preview(&env(&dir), "c1", "");
        assert!(
            end.starts_with("# The last 4 messages, newest at the bottom\n"),
            "{end}"
        );
        assert!(
            end.contains("claude  the one before") && !end.contains("noise"),
            "{end}"
        );
        // No term: the end of the conversation. An unknown or unsafe id: a plain message.
        assert!(preview(&env(&dir), "c1", "").contains("after it"));
        assert_eq!(preview(&env(&dir), "c9", ""), "No transcript found.\n");
        assert_eq!(preview(&env(&dir), "../c1", ""), "No transcript found.\n");
    }
}

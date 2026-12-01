//! Ring's two hooks in a Claude Code settings file: adding them, taking them out, and writing
//! the file back.
//!
//! The file is the user's and holds much else, so the edit is a text edit, never a rewrite. A
//! scanner finds where each value sits, and Ring's entry is inserted there, or cut out again,
//! in the file's own layout. Nothing else moves. Both texts are then parsed. An edit that does
//! not mean exactly "the original plus Ring's entries" (or "minus") is refused.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

pub const START_COMMAND: &str = "$HOME/.local/bin/ring hook start";
pub const STOP_COMMAND: &str = "$HOME/.local/bin/ring hook stop";

/// Why a settings text cannot be edited.
#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// Not a JSON object. Comments and trailing commas are not JSON, so they land here.
    NotAnObject,
    HooksNotAnObject,
    EventNotAnArray(String),
    /// The edit would change more than Ring's entries, or a key appears twice in one object.
    WouldChangeMeaning,
}

/// One of Ring's hooks: its event, the text that marks a command as Ring's, and the command.
struct Event {
    name: &'static str,
    marker: &'static str,
    command: &'static str,
}

const EVENTS: [Event; 2] = [
    Event {
        name: "SessionStart",
        marker: "ring hook start",
        command: START_COMMAND,
    },
    Event {
        name: "Stop",
        marker: "ring hook stop",
        command: STOP_COMMAND,
    },
];

/// The settings text with Ring's two hooks added. Idempotent.
pub fn install(text: &str) -> Result<String, EditError> {
    let root = parse(text)?;
    let tree = scan(text)?;
    let missing: Vec<&Event> = EVENTS
        .iter()
        .filter(|event| !has_ring(&root, event))
        .collect();
    if missing.is_empty() {
        return Ok(text.to_string());
    }
    let layout = Layout::of(text, &tree);
    let installed = apply(text, install_edits(text, &tree, &layout, &missing));
    confirm(installed, &with_ring(&root, &missing))
}

/// The settings text with Ring's two hooks removed. Idempotent.
pub fn remove(text: &str) -> Result<String, EditError> {
    let root = parse(text)?;
    scan(text)?;
    let count = ring_hook_count(&root);
    if count == 0 {
        return Ok(text.to_string());
    }
    let wanted = without_ring(&root);
    let mut edited = text.to_string();
    // Each pass cuts at least one of Ring's hooks, so there is one more pass than hooks.
    for _ in 0..=count {
        let tree = scan(&edited)?;
        match ring_cut(&edited, &tree) {
            Some((from, to)) => edited.replace_range(from..to, ""),
            None => return confirm(edited, &wanted),
        }
    }
    Err(EditError::WouldChangeMeaning)
}

// ---- What the file means ----

/// The parsed settings, after checking the parts Ring edits have the shape it expects.
fn parse(text: &str) -> Result<Map<String, Value>, EditError> {
    let Ok(Value::Object(root)) = serde_json::from_str(text) else {
        return Err(EditError::NotAnObject);
    };
    if let Some(hooks) = root.get("hooks") {
        let hooks = hooks.as_object().ok_or(EditError::HooksNotAnObject)?;
        for event in &EVENTS {
            if hooks
                .get(event.name)
                .is_some_and(|groups| !groups.is_array())
            {
                return Err(EditError::EventNotAnArray(event.name.to_string()));
            }
        }
    }
    Ok(root)
}

/// The edited text, if it means exactly `wanted` and has no key twice.
fn confirm(edited: String, wanted: &Value) -> Result<String, EditError> {
    match serde_json::from_str::<Value>(&edited) {
        Ok(value) if value == *wanted && scan(&edited).is_ok() => Ok(edited),
        _ => Err(EditError::WouldChangeMeaning),
    }
}

fn is_ring_hook(hook: &Value, event: &Event) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| command.contains(event.marker))
}

/// The hooks of one matcher group.
fn group_hooks(group: &Value) -> &[Value] {
    group
        .get("hooks")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The groups under `hooks.<event>`.
fn event_groups<'a>(root: &'a Map<String, Value>, event: &Event) -> &'a [Value] {
    root.get("hooks")
        .and_then(|hooks| hooks.get(event.name))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn ring_hooks_in(group: &Value, event: &Event) -> usize {
    group_hooks(group)
        .iter()
        .filter(|hook| is_ring_hook(hook, event))
        .count()
}

fn has_ring(root: &Map<String, Value>, event: &Event) -> bool {
    event_groups(root, event)
        .iter()
        .any(|group| ring_hooks_in(group, event) > 0)
}

fn ring_hook_count(root: &Map<String, Value>) -> usize {
    EVENTS
        .iter()
        .flat_map(|event| {
            event_groups(root, event)
                .iter()
                .map(|group| ring_hooks_in(group, event))
        })
        .sum()
}

fn ring_group(event: &Event) -> Value {
    json!({"hooks": [{"type": "command", "command": event.command, "timeout": 5}]})
}

/// What the settings mean once Ring's entries for `missing` are added.
fn with_ring(root: &Map<String, Value>, missing: &[&Event]) -> Value {
    let mut root = root.clone();
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    for event in missing {
        if let Some(groups) = hooks
            .as_object_mut()
            .map(|hooks| hooks.entry(event.name).or_insert_with(|| json!([])))
            .and_then(Value::as_array_mut)
        {
            groups.push(ring_group(event));
        }
    }
    Value::Object(root)
}

/// What the settings mean without Ring's hooks: a group that held only Ring's hooks goes, and
/// so does an event array or a `hooks` object that this leaves empty.
fn without_ring(root: &Map<String, Value>) -> Value {
    let mut root = root.clone();
    if let Some(Value::Object(hooks)) = root.get_mut("hooks") {
        let mut changed = false;
        for event in &EVENTS {
            changed |= strip_event(hooks, event);
        }
        if changed && hooks.is_empty() {
            root.remove("hooks");
        }
    }
    Value::Object(root)
}

/// Take Ring's hooks out of one event. True if there were any.
fn strip_event(hooks: &mut Map<String, Value>, event: &Event) -> bool {
    let Some(Value::Array(groups)) = hooks.get_mut(event.name) else {
        return false;
    };
    let mut changed = false;
    groups.retain_mut(|group| {
        let (ring, all) = (ring_hooks_in(group, event), group_hooks(group).len());
        changed |= ring > 0;
        if let Some(Value::Array(inner)) = group.get_mut("hooks") {
            inner.retain(|hook| !is_ring_hook(hook, event));
        }
        ring == 0 || ring < all
    });
    if changed && groups.is_empty() {
        hooks.remove(event.name);
    }
    changed
}

// ---- Where things are in the text ----

/// A value in the text: its byte span, and for an object or array, what it holds.
struct Node {
    start: usize,
    end: usize,
    kind: Kind,
}

enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    Other,
}

struct Member {
    key: String,
    /// Where the key's opening quote is.
    start: usize,
    value: Node,
}

impl Node {
    fn member(&self, key: &str) -> Option<&Node> {
        self.member_index(key).and_then(|index| match &self.kind {
            Kind::Object(members) => Some(&members[index].value),
            _ => None,
        })
    }

    fn member_index(&self, key: &str) -> Option<usize> {
        match &self.kind {
            Kind::Object(members) => members.iter().position(|member| member.key == key),
            _ => None,
        }
    }

    fn elements(&self) -> &[Node] {
        match &self.kind {
            Kind::Array(elements) => elements,
            _ => &[],
        }
    }

    /// The span of each member or element, a member running from its key to its value's end.
    fn items(&self) -> Vec<(usize, usize)> {
        match &self.kind {
            Kind::Object(members) => members
                .iter()
                .map(|member| (member.start, member.value.end))
                .collect(),
            Kind::Array(elements) => elements.iter().map(|node| (node.start, node.end)).collect(),
            Kind::Other => Vec::new(),
        }
    }

    /// The value as a string, if it is one.
    fn string(&self, text: &str) -> Option<String> {
        serde_json::from_str(&text[self.start..self.end]).ok()
    }
}

/// The text as a tree of spans. Refuses a key that appears twice in one object: `serde_json`
/// keeps the last one, so the scanner and the parser could disagree about what to edit.
fn scan(text: &str) -> Result<Node, EditError> {
    let mut scanner = Scanner {
        text,
        bytes: text.as_bytes(),
        at: 0,
    };
    scanner.skip_space();
    let root = scanner.value().ok_or(EditError::WouldChangeMeaning)?;
    scanner.skip_space();
    if scanner.at != text.len() || !matches!(root.kind, Kind::Object(_)) {
        return Err(EditError::WouldChangeMeaning);
    }
    Ok(root)
}

/// Walks text that `serde_json` has already accepted, tracking strings and nesting.
struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        if self.peek() != Some(byte) {
            return None;
        }
        self.at += 1;
        Some(())
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Option<Node> {
        let start = self.at;
        let kind = match self.peek()? {
            b'{' => Kind::Object(self.object()?),
            b'[' => Kind::Array(self.array()?),
            b'"' => {
                self.string()?;
                Kind::Other
            }
            _ => {
                self.scalar()?;
                Kind::Other
            }
        };
        Some(Node {
            start,
            end: self.at,
            kind,
        })
    }

    /// Past a string. Bytes of multi-byte characters are never `"` or `\`, so bytes will do.
    fn string(&mut self) -> Option<()> {
        self.eat(b'"')?;
        loop {
            match self.peek()? {
                b'\\' => self.at += 2,
                b'"' => {
                    self.at += 1;
                    return Some(());
                }
                _ => self.at += 1,
            }
        }
    }

    /// Past a number, `true`, `false` or `null`.
    fn scalar(&mut self) -> Option<()> {
        let start = self.at;
        while self
            .peek()
            .is_some_and(|byte| !matches!(byte, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.at += 1;
        }
        (self.at > start).then_some(())
    }

    /// After a member or element: `true` at the closing `close`, `false` after a comma.
    fn next_or_close(&mut self, close: u8) -> Option<bool> {
        self.skip_space();
        match self.peek()? {
            b',' => {
                self.at += 1;
                Some(false)
            }
            byte if byte == close => {
                self.at += 1;
                Some(true)
            }
            _ => None,
        }
    }

    fn object(&mut self) -> Option<Vec<Member>> {
        self.eat(b'{')?;
        let mut members: Vec<Member> = Vec::new();
        self.skip_space();
        if self.eat(b'}').is_some() {
            return Some(members);
        }
        loop {
            self.skip_space();
            let start = self.at;
            self.string()?;
            let key: String = serde_json::from_str(&self.text[start..self.at]).ok()?;
            if members.iter().any(|member| member.key == key) {
                return None;
            }
            self.skip_space();
            self.eat(b':')?;
            self.skip_space();
            let value = self.value()?;
            members.push(Member { key, start, value });
            if self.next_or_close(b'}')? {
                return Some(members);
            }
        }
    }

    fn array(&mut self) -> Option<Vec<Node>> {
        self.eat(b'[')?;
        let mut elements = Vec::new();
        self.skip_space();
        if self.eat(b']').is_some() {
            return Some(elements);
        }
        loop {
            self.skip_space();
            elements.push(self.value()?);
            if self.next_or_close(b']')? {
                return Some(elements);
            }
        }
    }
}

// ---- Adding Ring's entries ----

/// A piece of JSON that Ring writes, with its keys in the order they are written.
enum Gen {
    Object(Vec<(&'static str, Gen)>),
    Array(Vec<Gen>),
    Text(&'static str),
    Number(u64),
}

/// A new member (with a key) or a new element (without).
type Item = (Option<&'static str>, Gen);

fn ring_entry(event: &Event) -> Gen {
    Gen::Object(vec![(
        "hooks",
        Gen::Array(vec![Gen::Object(vec![
            ("type", Gen::Text("command")),
            ("command", Gen::Text(event.command)),
            ("timeout", Gen::Number(5)),
        ])]),
    )])
}

/// How the file is laid out, so Ring's text can match it.
struct Layout {
    /// The root object spans more than one line.
    pretty: bool,
    /// One level of indentation.
    unit: String,
    newline: &'static str,
}

impl Layout {
    fn of(text: &str, root: &Node) -> Self {
        Layout {
            pretty: text[root.start..root.end].contains('\n'),
            unit: indent_unit(text),
            newline: if text.contains("\r\n") { "\r\n" } else { "\n" },
        }
    }

    /// `gen` as text. With an indent, it is spread over lines, each inner line one level
    /// deeper than `indent`; the first line continues the line it is put on.
    fn render(&self, gen: &Gen, indent: Option<&str>) -> String {
        match gen {
            Gen::Text(text) => Value::from(*text).to_string(),
            Gen::Number(number) => number.to_string(),
            Gen::Object(members) => {
                let items: Vec<(Option<&str>, &Gen)> = members
                    .iter()
                    .map(|(key, value)| (Some(*key), value))
                    .collect();
                self.block(('{', '}'), &items, indent)
            }
            Gen::Array(elements) => {
                let items: Vec<(Option<&str>, &Gen)> =
                    elements.iter().map(|value| (None, value)).collect();
                self.block(('[', ']'), &items, indent)
            }
        }
    }

    fn block(
        &self,
        (open, close): (char, char),
        items: &[(Option<&str>, &Gen)],
        indent: Option<&str>,
    ) -> String {
        if items.is_empty() {
            return format!("{open}{close}");
        }
        let Some(indent) = indent else {
            let inside: Vec<String> = items
                .iter()
                .map(|(key, value)| self.item(*key, value, None))
                .collect();
            return format!("{open}{}{close}", inside.join(","));
        };
        let inner = format!("{indent}{}", self.unit);
        let inside: Vec<String> = items
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}{inner}{}",
                    self.newline,
                    self.item(*key, value, Some(&inner))
                )
            })
            .collect();
        format!("{open}{}{}{indent}{close}", inside.join(","), self.newline)
    }

    /// A member (`"key": value`) or an element.
    fn item(&self, key: Option<&str>, value: &Gen, indent: Option<&str>) -> String {
        let rendered = self.render(value, indent);
        match (key, indent) {
            (Some(key), Some(_)) => format!("{}: {rendered}", Value::from(key)),
            (Some(key), None) => format!("{}:{rendered}", Value::from(key)),
            (None, _) => rendered,
        }
    }

    /// Where and what to insert to add `items` at the end of `container`.
    ///
    /// After a last item that starts its own line, the comma goes at the end of that line and
    /// each new item starts a line at the same indentation. After one that does not, the new
    /// items follow on the same line. An empty container opens up over lines in a multi-line
    /// file and stays on one line in a one-line file.
    fn append(&self, text: &str, container: &Node, items: &[Item]) -> (usize, String) {
        let render_all = |indent: Option<&str>, separator: &str| -> String {
            let rendered: Vec<String> = items
                .iter()
                .map(|(key, value)| self.item(*key, value, indent))
                .collect();
            rendered.join(separator)
        };
        if let Some(&(last_start, last_end)) = container.items().last() {
            return match own_line_indent(text, last_start) {
                Some(indent) => {
                    let separator = format!(",{}{indent}", self.newline);
                    (
                        last_end,
                        format!("{separator}{}", render_all(Some(indent), &separator)),
                    )
                }
                None => (last_end, format!(",{}", render_all(None, ","))),
            };
        }
        let open = container.start;
        let inside = text.get(open + 1..container.end.saturating_sub(1));
        let opened_up = inside.is_some_and(|inside| inside.contains('\n'));
        if !opened_up && !self.pretty {
            return (open + 1, render_all(None, ","));
        }
        let line = line_indent(text, open);
        let inner = format!("{line}{}", self.unit);
        let separator = format!(",{}{inner}", self.newline);
        let tail = if opened_up {
            String::new()
        } else {
            format!("{}{line}", self.newline)
        };
        (
            open + 1,
            format!(
                "{}{inner}{}{tail}",
                self.newline,
                render_all(Some(&inner), &separator)
            ),
        )
    }
}

/// The indentation of the first indented line; two spaces when no line is indented.
fn indent_unit(text: &str) -> String {
    text.lines()
        .skip(1)
        .map(|line| &line[..line.len() - line.trim_start_matches([' ', '\t']).len()])
        .find(|indent| !indent.is_empty())
        .unwrap_or("  ")
        .to_string()
}

/// The indentation before `at`, if `at` is the first thing on its line.
fn own_line_indent(text: &str, at: usize) -> Option<&str> {
    let before = &text[..at];
    let line_start = before.trim_end_matches([' ', '\t']).len();
    before[..line_start]
        .ends_with('\n')
        .then(|| &before[line_start..])
}

/// The indentation of the line that `at` is on.
fn line_indent(text: &str, at: usize) -> &str {
    let line = &text[text[..at].rfind('\n').map_or(0, |newline| newline + 1)..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// The insertions that add Ring's entries for `missing`: one per place, so what Ring creates
/// whole (a `hooks` object, new event arrays) goes in as one piece.
fn install_edits(
    text: &str,
    tree: &Node,
    layout: &Layout,
    missing: &[&Event],
) -> Vec<(usize, String)> {
    let Some(hooks) = tree.member("hooks") else {
        let events = missing
            .iter()
            .map(|event| (event.name, Gen::Array(vec![ring_entry(event)])))
            .collect();
        return vec![layout.append(text, tree, &[(Some("hooks"), Gen::Object(events))])];
    };
    let mut edits = Vec::new();
    let mut new_events: Vec<Item> = Vec::new();
    for event in missing {
        match hooks.member(event.name) {
            Some(groups) => edits.push(layout.append(text, groups, &[(None, ring_entry(event))])),
            None => new_events.push((Some(event.name), Gen::Array(vec![ring_entry(event)]))),
        }
    }
    if !new_events.is_empty() {
        edits.push(layout.append(text, hooks, &new_events));
    }
    edits
}

/// `text` with each insertion made, the later ones first so earlier positions hold.
fn apply(text: &str, mut edits: Vec<(usize, String)>) -> String {
    edits.sort_by_key(|&(at, _)| std::cmp::Reverse(at));
    let mut edited = text.to_string();
    for (at, insertion) in edits {
        edited.insert_str(at, &insertion);
    }
    edited
}

// ---- Taking Ring's entries out ----

/// The span to cut for the last of Ring's hooks in the text, if there is one. A group that
/// holds only Ring's hooks goes whole; an event array or `hooks` object it empties goes too.
fn ring_cut(text: &str, tree: &Node) -> Option<(usize, usize)> {
    let hooks = tree.member("hooks")?;
    for event in EVENTS.iter().rev() {
        let Some(groups) = hooks.member(event.name) else {
            continue;
        };
        for (index, group) in groups.elements().iter().enumerate().rev() {
            let Some(inner) = group.member("hooks") else {
                continue;
            };
            let ring: Vec<usize> = inner
                .elements()
                .iter()
                .enumerate()
                .filter(|(_, hook)| is_ring_node(text, hook, event))
                .map(|(position, _)| position)
                .collect();
            let Some(&last) = ring.last() else {
                continue;
            };
            if ring.len() < inner.elements().len() {
                return Some(cut(inner, last));
            }
            return Some(cut_emptied(tree, hooks, groups, event, index));
        }
    }
    None
}

/// The cut for a whole group, widened to the event array or `hooks` object it would empty.
fn cut_emptied(
    tree: &Node,
    hooks: &Node,
    groups: &Node,
    event: &Event,
    index: usize,
) -> (usize, usize) {
    if groups.elements().len() > 1 {
        return cut(groups, index);
    }
    match hooks.member_index(event.name) {
        Some(position) if hooks.items().len() > 1 => cut(hooks, position),
        _ => cut(tree, tree.member_index("hooks").unwrap_or_default()),
    }
}

fn is_ring_node(text: &str, hook: &Node, event: &Event) -> bool {
    hook.member("command")
        .and_then(|command| command.string(text))
        .is_some_and(|command| command.contains(event.marker))
}

/// The span that removes item `index` from `container` with its separator: up to the next
/// item, or from the end of the item before, or (for the only item) from just after the
/// opening bracket. Each undoes exactly what `Layout::append` inserts.
fn cut(container: &Node, index: usize) -> (usize, usize) {
    let items = container.items();
    let (start, end) = items[index];
    if let Some(&(next, _)) = items.get(index + 1) {
        (start, next)
    } else if index > 0 {
        (items[index - 1].1, end)
    } else {
        (container.start + 1, end)
    }
}

// ---- Showing the change ----

/// Lines of unchanged text shown around each change.
const CONTEXT: usize = 2;

/// Above this many line pairs the diff stops looking for common lines in the changed middle.
const MAX_TABLE: usize = 4_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Same,
    Removed,
    Added,
}

/// The lines that differ, for showing before asking: `- old` and `+ new`, with two unchanged
/// lines around each change and `@@ line N @@` (N counted in `before`) at the top of each.
pub fn diff(before: &str, after: &str) -> String {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let steps = edit_script(&old, &new);
    let changed: Vec<usize> = (0..steps.len())
        .filter(|&index| steps[index].0 != Step::Same)
        .collect();
    let mut shown = String::new();
    let mut next = 0;
    while next < changed.len() {
        let first = changed[next];
        let mut last = first;
        while changed
            .get(next + 1)
            .is_some_and(|&index| index <= last + 2 * CONTEXT + 1)
        {
            next += 1;
            last = changed[next];
        }
        next += 1;
        let from = first.saturating_sub(CONTEXT);
        let to = (last + CONTEXT + 1).min(steps.len());
        hunk(&mut shown, &steps, from, to);
    }
    shown
}

fn hunk(shown: &mut String, steps: &[(Step, &str)], from: usize, to: usize) {
    let line = 1 + steps[..from]
        .iter()
        .filter(|(step, _)| *step != Step::Added)
        .count();
    let _ = writeln!(shown, "@@ line {line} @@");
    for (step, text) in &steps[from..to] {
        let mark = match step {
            Step::Same => ' ',
            Step::Removed => '-',
            Step::Added => '+',
        };
        let _ = writeln!(shown, "{mark} {text}");
    }
}

/// Every line of both texts in order, each marked kept, removed or added.
fn edit_script<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Step, &'a str)> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut steps: Vec<(Step, &str)> = old[..prefix]
        .iter()
        .map(|line| (Step::Same, *line))
        .collect();
    steps.extend(changed_middle(
        &old[prefix..old.len() - suffix],
        &new[prefix..new.len() - suffix],
    ));
    steps.extend(
        old[old.len() - suffix..]
            .iter()
            .map(|line| (Step::Same, *line)),
    );
    slide_down(&mut steps);
    steps
}

/// Move each run of only added (or only removed) lines down while the line after it repeats
/// its first line. The diff means the same, and a block of Ring's then starts where Ring's text
/// starts instead of part way into lines of the user's that it repeats.
fn slide_down(steps: &mut [(Step, &str)]) {
    let mut start = 0;
    while start < steps.len() {
        let kind = steps[start].0;
        let alone = start == 0 || steps[start - 1].0 == Step::Same;
        let mut end = start + 1;
        while end < steps.len() && steps[end].0 == kind {
            end += 1;
        }
        while kind != Step::Same
            && alone
            && steps
                .get(end)
                .is_some_and(|&(step, text)| step == Step::Same && text == steps[start].1)
        {
            (steps[start].0, steps[end].0) = (Step::Same, kind);
            (start, end) = (start + 1, end + 1);
        }
        start = end;
    }
}

/// The middle that differs, by longest common subsequence. Removals come before additions.
fn changed_middle<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Step, &'a str)> {
    let removed = |lines: &[&'a str]| {
        lines
            .iter()
            .map(|line| (Step::Removed, *line))
            .collect::<Vec<_>>()
    };
    let added = |lines: &[&'a str]| {
        lines
            .iter()
            .map(|line| (Step::Added, *line))
            .collect::<Vec<_>>()
    };
    if old.len().saturating_mul(new.len()) > MAX_TABLE {
        return [removed(old), added(new)].concat();
    }
    // common[i * width + j]: the longest common subsequence of old[i..] and new[j..].
    let width = new.len() + 1;
    let mut common = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i * width + j] = if old[i] == new[j] {
                common[(i + 1) * width + j + 1] + 1
            } else {
                common[(i + 1) * width + j].max(common[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut steps = Vec::new();
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            steps.push((Step::Same, old[i]));
            (i, j) = (i + 1, j + 1);
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            steps.push((Step::Removed, old[i]));
            i += 1;
        } else {
            steps.push((Step::Added, new[j]));
            j += 1;
        }
    }
    [steps, removed(&old[i..]), added(&new[j..])].concat()
}

// ---- Writing the file back ----

/// Why `save` stopped.
#[derive(Debug)]
pub enum SaveError {
    /// The file no longer holds what was read: something else edited it. Nothing written.
    Changed,
    /// The backup could not be written. Nothing else written.
    Backup(io::Error),
    /// The backup (at the path) was written; the settings file was not changed.
    Write(PathBuf, io::Error),
}

/// Replace the settings at `path` with `text`, if the file still holds `original`. First a
/// backup of `original` at `<path>.ring-backup-<now>`, never overwriting one; then `text` goes
/// to a temporary file in the same folder, which is renamed over the file. A symlink is written
/// through to its target. The new file and the backup keep the file's permissions. Returns the
/// backup's path.
pub fn save(path: &Path, original: &[u8], text: &str, now: u64) -> Result<PathBuf, SaveError> {
    let target = fs::canonicalize(path).map_err(|_| SaveError::Changed)?;
    if fs::read(&target).ok().as_deref() != Some(original) {
        return Err(SaveError::Changed);
    }
    let permissions = fs::metadata(&target)
        .map_err(SaveError::Backup)?
        .permissions();
    let backup = write_backup(path, original, &permissions, now).map_err(SaveError::Backup)?;
    replace(&target, text, &permissions)
        .map_err(|error| SaveError::Write(backup.clone(), error))?;
    Ok(backup)
}

/// A new file at `path` holding `bytes`, with `permissions`. Fails if `path` exists.
fn write_new(path: &Path, bytes: &[u8], permissions: &Permissions) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(permissions.mode() & 0o7777)
        .open(path)?;
    let written = file
        .set_permissions(permissions.clone())
        .and_then(|()| file.write_all(bytes))
        .and_then(|()| file.sync_all());
    if written.is_err() {
        let _ = fs::remove_file(path);
    }
    written
}

fn write_backup(
    path: &Path,
    original: &[u8],
    permissions: &Permissions,
    now: u64,
) -> io::Result<PathBuf> {
    let mut base = path.as_os_str().to_owned();
    base.push(format!(".ring-backup-{now}"));
    for attempt in 0..100 {
        let mut name = base.clone();
        if attempt > 0 {
            name.push(format!("-{attempt}"));
        }
        let backup = PathBuf::from(name);
        match write_new(&backup, original, permissions) {
            Ok(()) => return Ok(backup),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "too many backups in one second",
    ))
}

fn replace(target: &Path, text: &str, permissions: &Permissions) -> io::Result<()> {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = target.with_file_name(format!(".{name}.ring-{}.tmp", std::process::id()));
    write_new(&temp, text.as_bytes(), permissions)?;
    let renamed = fs::rename(&temp, target);
    if renamed.is_err() {
        let _ = fs::remove_file(&temp);
    }
    renamed
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    /// Shaped like a real Claude Code settings file: keys before and after `hooks`, two
    /// `SessionStart` groups, one `Stop` group, 2-space indentation, a final newline.
    const REAL: &str = r#"{
  "permissions": {
    "allow": [
      "Bash(git status:*)",
      "Read(~/dev/**)"
    ],
    "deny": []
  },
  "env": {
    "CLAUDE_CODE_ENABLE_TELEMETRY": "0"
  },
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "command": "~/.claude/hooks/check-bash.sh"
          }
        ]
      }
    ],
    "SessionStart": [
      {
        "matcher": "startup",
        "hooks": [
          {
            "type": "command",
            "command": "echo started"
          }
        ]
      },
      {
        "hooks": [
          {
            "type": "command",
            "command": "~/.claude/hooks/notes.sh",
            "timeout": 10
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "afplay /System/Library/Sounds/Glass.aiff"
          }
        ]
      }
    ]
  },
  "statusLine": {
    "type": "command",
    "command": "~/.claude/statusline.sh"
  }
}
"#;

    /// 4-space indentation, `Stop` missing, no final newline.
    const FOUR_SPACES: &str = r#"{
    "model": "opus",
    "hooks": {
        "SessionStart": [
            {
                "hooks": [
                    {
                        "type": "command",
                        "command": "echo hi"
                    }
                ]
            }
        ]
    },
    "includeCoAuthoredBy": false
}"#;

    /// Tab indentation, no `hooks` key.
    const TABS: &str = "{\n\t\"model\": \"sonnet\",\n\t\"permissions\": {\n\t\t\"allow\": [\"Bash(ls:*)\"]\n\t}\n}\n";

    /// `hooks` present, both events missing.
    const NO_EVENTS: &str = r#"{
  "hooks": {
    "PreToolUse": []
  }
}
"#;

    const MINIFIED: &str = r#"{"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"say done"}]}]},"x":1}"#;

    /// Strings full of brackets, braces and escaped quotes before and inside `hooks`.
    const BRACKETS: &str = r#"{
  "x": "a ] } \" [ {",
  "y": "ends with a backslash \\",
  "z": {"nested": ["]", "}", "\"{"]},
  "hooks": {
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "say \"]}\""
          }
        ]
      }
    ]
  }
}
"#;

    const MODEL: &str = r#"{"model":"x"}"#;
    const PRE: &str = r#"{"hooks":{"PreToolUse":[]}}"#;
    const EMPTY: &str = "{}";

    /// Every fixture the round-trip properties must hold for.
    fn fixtures() -> Vec<(&'static str, String)> {
        vec![
            ("real", REAL.to_string()),
            ("real without final newline", REAL.trim_end().to_string()),
            ("real with CRLF", REAL.replace('\n', "\r\n")),
            ("four spaces", FOUR_SPACES.to_string()),
            ("four spaces with CRLF", FOUR_SPACES.replace('\n', "\r\n")),
            ("tabs", TABS.to_string()),
            ("no events", NO_EVENTS.to_string()),
            ("minified", MINIFIED.to_string()),
            ("minified with final newline", format!("{MINIFIED}\n")),
            ("brackets", BRACKETS.to_string()),
            ("model", MODEL.to_string()),
            ("pre", PRE.to_string()),
            ("empty", EMPTY.to_string()),
        ]
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}:\n{text}"))
    }

    fn group(command: &str) -> Value {
        json!({"hooks": [{"type": "command", "command": command, "timeout": 5}]})
    }

    /// The original plus Ring's two entries at the end of their arrays, built from the value.
    fn with_ring(original: &Value) -> Value {
        let mut value = original.clone();
        let hooks = value
            .as_object_mut()
            .unwrap()
            .entry("hooks")
            .or_insert_with(|| json!({}));
        for (event, command) in [("SessionStart", START_COMMAND), ("Stop", STOP_COMMAND)] {
            hooks
                .as_object_mut()
                .unwrap()
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(group(command));
        }
        value
    }

    /// Each line of `before` is a whole line of `after`, in the same order, except that a line
    /// may gain a trailing comma where new text follows it.
    fn lines_kept_in_order(before: &str, after: &str) -> bool {
        let before: Vec<&str> = before.lines().collect();
        let after: Vec<&str> = after.lines().collect();
        let mut at = 0;
        for (index, line) in before.iter().enumerate() {
            let next_original = before.get(index + 1);
            let kept = |candidate: usize| {
                after[candidate] == *line
                    || (after[candidate].strip_suffix(',') == Some(line)
                        && after.get(candidate + 1) != next_original)
            };
            match (at..after.len()).find(|&candidate| kept(candidate)) {
                Some(found) => at = found + 1,
                None => return false,
            }
        }
        true
    }

    fn multi_line(text: &str) -> bool {
        text.trim_end().contains('\n')
    }

    fn check_properties(name: &str, original: &str) {
        let installed = install(original).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert_eq!(parse(&installed), with_ring(&parse(original)), "{name}");
        if multi_line(original) {
            assert!(
                lines_kept_in_order(original, &installed),
                "{name}:\n{installed}"
            );
        }
        assert_eq!(
            install(&installed).unwrap(),
            installed,
            "{name}: idempotent"
        );
        assert_eq!(remove(&installed).unwrap(), original, "{name}: round trip");
        assert_eq!(
            remove(original).unwrap(),
            original,
            "{name}: nothing to remove"
        );
    }

    #[test]
    fn every_fixture_keeps_its_properties() {
        for (name, original) in fixtures() {
            check_properties(name, &original);
        }
    }

    #[test]
    fn install_appends_to_existing_event_arrays_and_touches_nothing_else() {
        let installed = install(REAL).unwrap();
        assert!(lines_kept_in_order(REAL, &installed), "{installed}");
        let (before, after) = (parse(REAL), parse(&installed));
        for (event, command) in [("SessionStart", START_COMMAND), ("Stop", STOP_COMMAND)] {
            let mut wanted = before["hooks"][event].as_array().unwrap().clone();
            wanted.push(group(command));
            assert_eq!(after["hooks"][event], Value::Array(wanted), "{event}");
        }
        assert_eq!(after, with_ring(&before));
        assert!(only_inserts(REAL, &installed), "{installed}");
    }

    /// Whether `after` is `before` with text inserted and nothing taken away or changed.
    fn only_inserts(before: &str, after: &str) -> bool {
        let mut rest = after.chars();
        before.chars().all(|kept| rest.any(|seen| seen == kept))
    }

    #[test]
    fn install_creates_missing_events_and_a_missing_hooks_key() {
        for original in [MODEL, PRE, EMPTY] {
            let after = parse(&install(original).unwrap());
            assert_eq!(
                after["hooks"]["SessionStart"],
                json!([group(START_COMMAND)]),
                "{original}"
            );
            assert_eq!(
                after["hooks"]["Stop"],
                json!([group(STOP_COMMAND)]),
                "{original}"
            );
            assert_eq!(after, with_ring(&parse(original)), "{original}");
        }
        assert_eq!(
            parse(&install(PRE).unwrap())["hooks"]["PreToolUse"],
            json!([])
        );
        assert_eq!(parse(&install(MODEL).unwrap())["model"], "x");
    }

    /// `install(REAL)` in full: the shape the user sees.
    const REAL_STOP_INSTALLED: &str = r#"    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "afplay /System/Library/Sounds/Glass.aiff"
          }
        ]
      },
      {
        "hooks": [
          {
            "type": "command",
            "command": "$HOME/.local/bin/ring hook stop",
            "timeout": 5
          }
        ]
      }
    ]
  },
"#;

    const MODEL_INSTALLED: &str = r#"{"model":"x","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"$HOME/.local/bin/ring hook start","timeout":5}]}],"Stop":[{"hooks":[{"type":"command","command":"$HOME/.local/bin/ring hook stop","timeout":5}]}]}}"#;

    #[test]
    fn install_follows_the_file_layout() {
        assert!(install(REAL).unwrap().contains(REAL_STOP_INSTALLED));
        let tabs = install(TABS).unwrap();
        assert!(
            tabs.contains("\t},\n\t\"hooks\": {\n\t\t\"SessionStart\": [\n\t\t\t{\n"),
            "{tabs}"
        );
        let four = install(FOUR_SPACES).unwrap();
        assert!(
            four.contains("        ],\n        \"Stop\": [\n            {\n"),
            "{four}"
        );
        let crlf = install(&REAL.replace('\n', "\r\n")).unwrap();
        assert!(
            !crlf.replace("\r\n", "").contains('\n'),
            "a bare LF crept in"
        );
        assert_eq!(install(MODEL).unwrap(), MODEL_INSTALLED);
    }

    #[test]
    fn install_is_idempotent() {
        for (name, original) in fixtures() {
            let once = install(&original).unwrap();
            assert_eq!(install(&once).unwrap(), once, "{name}");
        }
        // Any command holding `ring hook start` counts as Ring's, wherever it is installed.
        let own = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/opt/bin/ring hook start --quiet"}]}]}}"#;
        let once = install(own).unwrap();
        let after = parse(&once);
        assert_eq!(
            after["hooks"]["SessionStart"],
            parse(own)["hooks"]["SessionStart"]
        );
        assert_eq!(after["hooks"]["Stop"], json!([group(STOP_COMMAND)]));
        assert_eq!(install(&once).unwrap(), once);
    }

    #[test]
    fn remove_restores_the_original_text_exactly() {
        for (name, original) in fixtures() {
            let installed = install(&original).unwrap();
            assert_eq!(remove(&installed).unwrap(), original, "{name}");
            assert_eq!(
                remove(&remove(&installed).unwrap()).unwrap(),
                original,
                "{name}"
            );
        }
    }

    /// Ring's entries first, in the middle, last, and sharing a group, in ordinary formatting.
    const MIXED: &str = r#"{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "$HOME/.local/bin/ring hook start",
            "timeout": 5
          }
        ]
      },
      {
        "hooks": [
          { "type": "command", "command": "echo one" },
          { "type": "command", "command": "/opt/ring hook start" }
        ]
      }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": "echo two" } ] },
      { "hooks": [ { "type": "command", "command": "ring hook stop" } ] },
      { "hooks": [ { "type": "command", "command": "echo three" } ] }
    ]
  }
}
"#;

    const MIXED_REMOVED: &str = r#"{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          { "type": "command", "command": "echo one" }
        ]
      }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": "echo two" } ] },
      { "hooks": [ { "type": "command", "command": "echo three" } ] }
    ]
  }
}
"#;

    #[test]
    fn remove_leaves_other_hooks_alone() {
        assert_eq!(remove(MIXED).unwrap(), MIXED_REMOVED);
        for (name, original) in fixtures() {
            assert_eq!(remove(&original).unwrap(), original, "{name}");
        }
        // Ring's hook last in a group that has others: only Ring's hook goes.
        let shared = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"a"},{"type":"command","command":"ring hook stop"}]}]}}"#;
        assert_eq!(
            remove(shared).unwrap(),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"a"}]}]}}"#
        );
    }

    #[test]
    fn remove_undoes_install_after_the_file_is_reformatted() {
        for (name, original) in fixtures() {
            if original == EMPTY {
                continue; // An emptied root keeps its line break: `{\n}` against `{}`.
            }
            let reformatted =
                serde_json::to_string_pretty(&parse(&install(&original).unwrap())).unwrap();
            let wanted = serde_json::to_string_pretty(&parse(&original)).unwrap();
            assert_eq!(remove(&reformatted).unwrap(), wanted, "{name}");
        }
    }

    #[test]
    fn strings_containing_brackets_and_escaped_quotes_do_not_confuse_the_scanner() {
        let installed = install(BRACKETS).unwrap();
        assert_eq!(parse(&installed), with_ring(&parse(BRACKETS)));
        assert_eq!(remove(&installed).unwrap(), BRACKETS);
        let keyed = r#"{"a]\"}": {"hooks": "not these"}, "hooks": {}}"#;
        assert_eq!(parse(&install(keyed).unwrap()), with_ring(&parse(keyed)));
    }

    const EMPTY_STOP: &str = "{\n  \"hooks\": {\n    \"Stop\": []\n  }\n}\n";
    const EMPTY_HOOKS: &str = "{\n  \"model\": \"x\",\n  \"hooks\": {}\n}\n";

    /// Allowed by ruling: the empty container's line changes, and it does not come back.
    #[test]
    fn empty_containers_in_a_multi_line_file_open_up_and_go_on_removal() {
        for (original, left) in [
            (EMPTY_STOP, json!({})),
            (EMPTY_HOOKS, json!({"model": "x"})),
        ] {
            let installed = install(original).unwrap();
            assert_eq!(parse(&installed), with_ring(&parse(original)), "{original}");
            assert_eq!(install(&installed).unwrap(), installed, "{original}");
            // Ring cannot tell an empty container it found from one it emptied: both go.
            assert_eq!(parse(&remove(&installed).unwrap()), left, "{original}");
        }
        let installed = install(EMPTY_STOP).unwrap();
        assert!(installed.contains("\"Stop\": [\n      {\n"), "{installed}");
        assert_eq!(remove(&installed).unwrap(), "{\n}\n");
        let installed = install(EMPTY_HOOKS).unwrap();
        assert!(
            installed.contains("\"hooks\": {\n    \"SessionStart\": [\n"),
            "{installed}"
        );
        assert_eq!(remove(&installed).unwrap(), "{\n  \"model\": \"x\"\n}\n");
    }

    /// A non-empty event array on one line inside a multi-line file.
    const ONE_LINE_STOP: &str = r#"{
  "hooks": {
    "Stop": [{"hooks": [{"type": "command", "command": "say"}]}]
  }
}
"#;

    /// Allowed by ruling: Ring's entry joins the user's line, so that line changes.
    #[test]
    fn a_one_line_event_array_takes_ring_s_entry_on_the_same_line() {
        let installed = install(ONE_LINE_STOP).unwrap();
        assert_eq!(parse(&installed), with_ring(&parse(ONE_LINE_STOP)));
        assert!(
            installed.contains(r#"    "Stop": [{"hooks": [{"type": "command", "command": "say"}]},{"hooks":[{"type":"command","command":"$HOME/.local/bin/ring hook stop","timeout":5}]}],"#),
            "{installed}"
        );
        assert_eq!(install(&installed).unwrap(), installed);
        assert_eq!(remove(&installed).unwrap(), ONE_LINE_STOP);
    }

    #[test]
    fn unexpected_shapes_are_refused() {
        for edit in [install, remove] {
            assert_eq!(edit("[]"), Err(EditError::NotAnObject));
            assert_eq!(edit(r#"{"hooks":[]}"#), Err(EditError::HooksNotAnObject));
            assert_eq!(
                edit(r#"{"hooks":{"Stop":{}}}"#),
                Err(EditError::EventNotAnArray("Stop".into()))
            );
            assert_eq!(
                edit(r#"{"hooks":{"SessionStart":"x"}}"#),
                Err(EditError::EventNotAnArray("SessionStart".into()))
            );
            assert_eq!(edit("not json"), Err(EditError::NotAnObject));
            assert_eq!(edit(""), Err(EditError::NotAnObject));
        }
    }

    #[test]
    fn comments_and_trailing_commas_are_refused() {
        for edit in [install, remove] {
            assert_eq!(
                edit("{\n  // mine\n  \"model\": \"x\"\n}\n"),
                Err(EditError::NotAnObject)
            );
            assert_eq!(edit(r#"{"model": "x",}"#), Err(EditError::NotAnObject));
        }
    }

    #[test]
    fn duplicate_keys_are_refused() {
        for edit in [install, remove] {
            for text in [
                r#"{"hooks":{"Stop":[]},"hooks":{"SessionStart":[]}}"#,
                r#"{"hooks":{"Stop":[],"Stop":[]}}"#,
                r#"{"env":{"A":"1","A":"2"}}"#,
            ] {
                assert_eq!(edit(text), Err(EditError::WouldChangeMeaning), "{text}");
            }
        }
    }

    /// The lines of a diff that start with `mark` and a space, without the mark.
    fn marked<'a>(shown: &'a str, mark: &str) -> Vec<&'a str> {
        shown
            .lines()
            .filter_map(|line| line.strip_prefix(mark)?.strip_prefix(' '))
            .collect()
    }

    /// Whether each of `lines` is in `others` with a comma added: the one change Ring makes to a
    /// line of the user's.
    fn each_with_a_comma_in(lines: &[&str], others: &[&str]) -> bool {
        lines
            .iter()
            .all(|line| others.contains(&format!("{line},").as_str()))
    }

    #[test]
    fn diff_shows_only_the_added_lines() {
        for original in [REAL, FOUR_SPACES, TABS, NO_EVENTS] {
            let shown = diff(original, &install(original).unwrap());
            let (added, removed) = (marked(&shown, "+"), marked(&shown, "-"));
            assert!(
                added.iter().any(|line| line.contains("ring hook start")),
                "{shown}"
            );
            assert!(
                added.iter().any(|line| line.contains("ring hook stop")),
                "{shown}"
            );
            assert!(each_with_a_comma_in(&removed, &added), "{shown}");
        }
        // A line that Ring's block does not repeat shows as a pair: as it was, then with a comma.
        let shown = diff(NO_EVENTS, &install(NO_EVENTS).unwrap());
        assert_eq!(marked(&shown, "-"), [r#"    "PreToolUse": []"#], "{shown}");
        assert!(marked(&shown, "+").contains(&r#"    "PreToolUse": [],"#));
        // Context shows where each block lands.
        let shown = diff(REAL, &install(REAL).unwrap());
        assert!(shown.lines().any(|line| line == "      ],"), "{shown}");
    }

    #[test]
    fn diff_of_a_removal_shows_the_removed_lines() {
        for original in [REAL, FOUR_SPACES, TABS, NO_EVENTS] {
            let shown = diff(&install(original).unwrap(), original);
            let (added, removed) = (marked(&shown, "+"), marked(&shown, "-"));
            assert!(
                removed.iter().any(|line| line.contains("ring hook stop")),
                "{shown}"
            );
            assert!(each_with_a_comma_in(&added, &removed), "{shown}");
        }
        let shown = diff(&install(NO_EVENTS).unwrap(), NO_EVENTS);
        assert_eq!(marked(&shown, "+"), [r#"    "PreToolUse": []"#], "{shown}");
        assert!(marked(&shown, "-").contains(&r#"    "PreToolUse": [],"#));
    }

    /// The first line of each run of lines marked `mark`.
    fn run_starts(shown: &str, mark: char) -> Vec<&str> {
        let lines: Vec<&str> = shown.lines().collect();
        (0..lines.len())
            .filter(|&at| {
                lines[at].starts_with(mark) && (at == 0 || !lines[at - 1].starts_with(mark))
            })
            .map(|at| lines[at][1..].trim())
            .collect()
    }

    #[test]
    fn diff_blocks_start_where_ring_s_text_starts() {
        // Not part way into the user's own lines that Ring's block happens to repeat.
        let installed = install(REAL).unwrap();
        assert_eq!(run_starts(&diff(REAL, &installed), '+'), ["},", "},"]);
        assert_eq!(run_starts(&diff(&installed, REAL), '-'), ["},", "},"]);
    }

    #[test]
    fn diff_has_a_header_and_two_lines_of_context() {
        let before = "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl\n";
        let after = "a\nb\nc\nX\nd\ne\nf\ng\nh\ni\nj\nY\nk\nl\n";
        assert_eq!(
            diff(before, after),
            "@@ line 2 @@\n  b\n  c\n+ X\n  d\n  e\n@@ line 9 @@\n  i\n  j\n+ Y\n  k\n  l\n"
        );
        // Four unchanged lines between two changes: their context meets, so they share a hunk.
        assert_eq!(
            diff("a\nb\nc\nd\ne\nf\ng\n", "a\nX\nb\nc\nd\ne\nY\nf\ng\n"),
            "@@ line 1 @@\n  a\n+ X\n  b\n  c\n  d\n  e\n+ Y\n  f\n  g\n"
        );
        assert_eq!(diff(before, before), "");
        assert_eq!(
            diff("a\r\nb\r\n", "a\r\nX\r\nb\r\n"),
            "@@ line 1 @@\n  a\n+ X\n  b\n"
        );
        assert_eq!(diff("x\n", "y\n"), "@@ line 1 @@\n- x\n+ y\n");
    }
}

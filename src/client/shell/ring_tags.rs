//! Ring's tags in the sidebar: short words on a space or an agent, each drawn as a coloured
//! chip. A row carries them in one token as `name#colour` pairs with commas between. Ring's
//! daemon owns the colours: it gives a new tag one and keeps a tag's colour the same on every
//! row. Here they are read, drawn, and edited from a row's menu.

use std::collections::HashMap;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use unicode_width::UnicodeWidthStr;

use super::ring_groups::{self, Target};
use crate::api::schema::Method;
use crate::app::state::Palette;

pub(super) const TOKEN_TAGS: &str = "ring_taglist";
pub(super) const EDITOR_TITLE: &str = "tags, with commas between";
/// How many colours there are to pick from. Ring's daemon counts the same.
pub(super) const COLOURS: u8 = 12;
/// The most tags offered under the tags box.
pub(super) const OFFERED: usize = 6;
const TAG_MAX: usize = 20;
const TAGS_MAX: usize = 8;

/// A tag and its colour, as a place in the palette. A tag just typed has none yet.
pub(super) type Tag = (String, Option<u8>);

/// The tags in a token or in what was typed: `name` or `name#colour`, commas between. An empty
/// name and a name said before, whatever its letter case, are left out.
pub(super) fn parse(value: &str) -> Vec<Tag> {
    let mut tags: Vec<Tag> = Vec::new();
    for part in value.split(',') {
        let (name, colour) = match part.rsplit_once('#') {
            Some((name, colour)) => (name, colour.trim().parse::<u8>().ok()),
            None => (part, None),
        };
        let name: String = name
            .chars()
            .filter(|c| !c.is_control() && *c != '#')
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(TAG_MAX)
            .collect();
        let known = tags
            .iter()
            .any(|(other, _)| other.to_lowercase() == name.to_lowercase());
        if name.is_empty() || known || tags.len() == TAGS_MAX {
            continue;
        }
        tags.push((name, colour.filter(|colour| *colour < COLOURS)));
    }
    tags
}

/// A row's tags, from its tokens.
pub(super) fn of(tokens: &[(String, String)]) -> Vec<Tag> {
    ring_groups::token(tokens, TOKEN_TAGS)
        .map(parse)
        .unwrap_or_default()
}

/// The tags as the editor shows them: names only.
pub(super) fn editor_line(tags: &[Tag]) -> String {
    let names: Vec<&str> = tags.iter().map(|(name, _)| name.as_str()).collect();
    names.join(", ")
}

/// What was typed in the editor, as tags. A tag the row already had keeps its colour.
pub(super) fn typed(text: &str, shown: &[Tag]) -> Vec<Tag> {
    parse(text)
        .into_iter()
        .map(|(name, _)| {
            let colour = shown
                .iter()
                .find(|(other, _)| other.to_lowercase() == name.to_lowercase())
                .and_then(|(_, colour)| *colour);
            (name, colour)
        })
        .collect()
}

/// Every tag some row of the sidebar has, each once, by name.
pub(super) fn in_use(snapshot: &super::ClientShellSnapshot) -> Vec<Tag> {
    let mut tags: Vec<Tag> = Vec::new();
    let rows = snapshot
        .workspaces
        .iter()
        .map(|workspace| &workspace.tokens)
        .chain(snapshot.agents.iter().map(|agent| &agent.tokens));
    for tag in rows.flat_map(|tokens| of(tokens)) {
        if !tags
            .iter()
            .any(|(name, _)| name.to_lowercase() == tag.0.to_lowercase())
        {
            tags.push(tag);
        }
    }
    tags.sort_by_key(|(name, _)| name.to_lowercase());
    tags
}

/// What the box has after its last comma: the tag being typed.
fn being_typed(text: &str) -> &str {
    text.rsplit(',').next().unwrap_or("").trim()
}

/// The tags to offer under the tags box: the known ones that hold what is being typed, the
/// ones that start with it first, without those already in the box. At most `OFFERED`.
pub(super) fn suggestions(rename: &super::ClientRenameOverlay) -> Vec<Tag> {
    let super::ClientRenameTarget::RingTags { known, .. } = &rename.target else {
        return Vec::new();
    };
    let text = rename.input.as_str();
    let typing = being_typed(text).to_lowercase();
    let before = text.rsplit_once(',').map_or("", |(before, _)| before);
    let listed: Vec<String> = parse(before)
        .into_iter()
        .map(|(name, _)| name.to_lowercase())
        .collect();
    let mut offered: Vec<&Tag> = known
        .iter()
        .filter(|(name, _)| {
            let name = name.to_lowercase();
            name.contains(&typing) && !listed.contains(&name) && name != typing
        })
        .collect();
    // A stable sort: by name within the ones that start with it, then within the rest.
    offered.sort_by_key(|(name, _)| !name.to_lowercase().starts_with(&typing));
    offered.into_iter().take(OFFERED).cloned().collect()
}

/// The box's text with the tag being typed replaced by `name`, ready for the next tag.
pub(super) fn taken(text: &str, name: &str) -> String {
    match text.rsplit_once(',') {
        Some((before, _)) => format!("{}, {name}, ", before.trim_end()),
        None => format!("{name}, "),
    }
}

/// The request that gives `target` these tags; none takes the token away.
pub(super) fn request(target: &Target, tags: &[Tag]) -> Method {
    let value = tags
        .iter()
        .map(|(name, colour)| match colour {
            Some(colour) => format!("{name}#{colour}"),
            None => name.clone(),
        })
        .collect::<Vec<_>>()
        .join(",");
    let value = (!value.is_empty()).then_some(value);
    ring_groups::report(target, HashMap::from([(TOKEN_TAGS.to_string(), value)]))
}

/// The colour at a place in the palette: the theme's own seven, then five more.
pub(super) fn colour(index: u8, palette: &Palette) -> Color {
    match index % COLOURS {
        0 => palette.blue,
        1 => palette.green,
        2 => palette.peach,
        3 => palette.mauve,
        4 => palette.yellow,
        5 => palette.teal,
        6 => palette.red,
        7 => Color::Rgb(245, 194, 231),
        8 => Color::Rgb(137, 220, 235),
        9 => Color::Rgb(180, 190, 254),
        10 => Color::Rgb(235, 160, 172),
        _ => Color::Rgb(116, 199, 236),
    }
}

pub(super) fn colour_name(index: u8) -> &'static str {
    match index % COLOURS {
        0 => "blue",
        1 => "green",
        2 => "peach",
        3 => "mauve",
        4 => "yellow",
        5 => "teal",
        6 => "red",
        7 => "pink",
        8 => "sky",
        9 => "lavender",
        10 => "maroon",
        _ => "sapphire",
    }
}

/// The round ends of a pill: half circles, drawn by the terminal or its font.
const CAP_LEFT: &str = "\u{e0b6}";
const CAP_RIGHT: &str = "\u{e0b4}";

/// Draw the tags as pills at the right end of `line`, over whatever is there. They take at
/// most three fifths of the line; the ones that do not fit are counted in a `+n` at the end.
pub(super) fn draw(buffer: &mut Buffer, line: Rect, tags: &[Tag], palette: &Palette) {
    if tags.is_empty() || line.width < 8 || line.height == 0 {
        return;
    }
    let budget = (line.width as usize * 3 / 5).max(6);
    // A pill's text and colour; `None` for the plain count of the tags left out.
    let mut pills: Vec<(String, Option<Color>)> = Vec::new();
    let mut used = 0;
    for (index, (name, tag_colour)) in tags.iter().enumerate() {
        let left = tags.len() - index;
        // Room kept for the count, if any tag after this one may have to go in it.
        let count_after = if left > 1 {
            format!(" +{}", left - 1).len()
        } else {
            0
        };
        // A pill is two cells wider than its name: the caps.
        let room = budget.saturating_sub(used + 2 + count_after);
        let name = match (name.width() <= room, pills.is_empty()) {
            (true, _) => name.clone(),
            // The first tag is always shown, cut if it must be.
            (false, true) => crate::ui::truncate_end(name, room.max(2)),
            (false, false) => {
                let count = format!(" +{left}");
                used += count.len();
                pills.push((count, None));
                break;
            }
        };
        used += name.width() + 2;
        // A tag Ring's daemon has not coloured yet is grey for a moment.
        let colour = tag_colour.map_or(palette.overlay0, |index| colour(index, palette));
        pills.push((name, Some(colour)));
    }
    let used = used.min(line.width as usize - 1) as u16;
    let mut x = line.right().saturating_sub(used + 1);
    // One cell of the row's own background sets the pills off from the name. A name that ran
    // on under them is cut there, and says so.
    if x > line.x {
        let cut = buffer[(x - 1, line.y)].symbol() != " " || buffer[(x, line.y)].symbol() != " ";
        buffer[(x - 1, line.y)].set_symbol(" ");
        if cut && x > line.x + 1 {
            buffer[(x - 2, line.y)].set_symbol("…");
        }
    }
    for (text, pill) in pills {
        let width = text.width() as u16 + if pill.is_some() { 2 } else { 0 };
        if x.saturating_add(width) > line.right() {
            break;
        }
        match pill {
            Some(colour) => {
                // The caps keep the row's background, so the pill's ends look round.
                let cap = Style::default().fg(colour);
                buffer[(x, line.y)].set_symbol(CAP_LEFT).set_style(cap);
                let body = Style::default().fg(palette.panel_bg).bg(colour);
                buffer.set_stringn(x + 1, line.y, &text, text.width(), body);
                buffer[(x + width - 1, line.y)]
                    .set_symbol(CAP_RIGHT)
                    .set_style(cap);
            }
            None => {
                let plain = Style::default().fg(palette.overlay0);
                buffer.set_stringn(x, line.y, &text, text.width(), plain);
            }
        }
        x += width;
    }
}

//! Tags: short words the user puts on a space or an agent in the sidebar. A row carries them
//! in one token, as `name#colour` pairs with commas between. The colour is a place in the
//! sidebar's palette, and one tag has one colour on every row.

use std::collections::BTreeMap;

/// The token a row carries its tags in.
pub const TOKEN_TAGS: &str = "ring_taglist";
/// How many colours the sidebar's palette has for tags.
pub const COLOURS: u8 = 12;
/// The longest tag, in characters, and the most tags on one row.
pub const TAG_MAX: usize = 20;
pub const TAGS_MAX: usize = 8;

/// The key a tag's colour is kept under: its name without letter case.
pub fn key(name: &str) -> String {
    name.to_lowercase()
}

/// The tags in a token or in what the user typed: `name` or `name#colour`, commas between.
/// Names are trimmed and cut to `TAG_MAX`; an empty name, a name seen before (whatever its
/// letter case) and anything past `TAGS_MAX` tags are left out. A colour that is not a place
/// in the palette is no colour.
pub fn parse(value: &str) -> Vec<(String, Option<u8>)> {
    let mut tags: Vec<(String, Option<u8>)> = Vec::new();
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
        let known = tags.iter().any(|(other, _)| key(other) == key(&name));
        if name.is_empty() || known || tags.len() == TAGS_MAX {
            continue;
        }
        tags.push((name, colour.filter(|colour| *colour < COLOURS)));
    }
    tags
}

/// The token for these tags, each with the colour `colours` holds for it.
pub fn write(names: &[String], colours: &BTreeMap<String, u8>) -> String {
    names
        .iter()
        .map(|name| match colours.get(&key(name)) {
            Some(colour) => format!("{name}#{colour}"),
            None => name.clone(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The palette as the sidebar draws it in its usual theme: red, green and blue of each place.
/// Only used to tell how alike two colours are.
const SHADES: [(i32, i32, i32); COLOURS as usize] = [
    (137, 180, 250), // blue
    (166, 227, 161), // green
    (250, 179, 135), // peach
    (203, 166, 247), // mauve
    (249, 226, 175), // yellow
    (148, 226, 213), // teal
    (243, 139, 168), // red
    (245, 194, 231), // pink
    (137, 220, 235), // sky
    (180, 190, 254), // lavender
    (235, 160, 172), // maroon
    (116, 199, 236), // sapphire
];

/// How unlike two colours of the palette look: 0 for the same one. Red and green count for
/// more than blue, as they do to the eye.
pub fn distance(a: u8, b: u8) -> i32 {
    let (a, b) = (
        SHADES[usize::from(a % COLOURS)],
        SHADES[usize::from(b % COLOURS)],
    );
    let mean_red = (a.0 + b.0) / 2;
    let (red, green, blue) = (a.0 - b.0, a.1 - b.1, a.2 - b.2);
    (((512 + mean_red) * red * red) >> 8)
        + 4 * green * green
        + (((767 - mean_red) * blue * blue) >> 8)
}

/// The colour for a tag that has none yet, given the colours of the tags in use. Among the
/// colours the fewest tags use, it is the one least like any colour in use, so tags stay easy
/// to tell apart. With nothing in use it is the first colour.
pub fn next_colour(colours: &BTreeMap<String, u8>) -> u8 {
    let uses = |colour: u8| colours.values().filter(|used| **used == colour).count();
    let fewest = (0..COLOURS).map(uses).min().unwrap_or(0);
    // How far a colour is from the nearest colour in use; the same colour counts as in use.
    let apart = |colour: u8| {
        colours
            .values()
            .map(|used| distance(colour, *used))
            .min()
            .unwrap_or(0)
    };
    (0..COLOURS)
        .filter(|colour| uses(*colour) == fewest)
        // The first of the furthest: `max_by_key` would take the last.
        .rev()
        .max_by_key(|colour| apart(*colour))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(value: &str) -> Vec<String> {
        parse(value).into_iter().map(|(name, _)| name).collect()
    }

    #[test]
    fn a_typed_list_is_split_trimmed_and_said_once() {
        assert_eq!(
            parse(" urgent ,api#3,, API , two  words\u{7}, x#99, y#"),
            [
                ("urgent".to_string(), None),
                ("api".to_string(), Some(3)),
                ("two words".to_string(), None),
                ("x".to_string(), None),
                ("y".to_string(), None),
            ]
        );
        assert_eq!(parse(""), []);
        assert_eq!(parse(" , ,"), []);
    }

    #[test]
    fn a_long_tag_is_cut_and_a_long_list_stops() {
        assert_eq!(names(&"a".repeat(50)), ["a".repeat(TAG_MAX)]);
        let many: Vec<String> = (0..20).map(|n| format!("t{n}")).collect();
        assert_eq!(names(&many.join(",")).len(), TAGS_MAX);
    }

    #[test]
    fn the_token_gives_each_tag_its_colour() {
        let colours = BTreeMap::from([("api".to_string(), 3), ("urgent".to_string(), 0)]);
        let names = ["Urgent".to_string(), "api".to_string(), "new".to_string()];
        assert_eq!(write(&names, &colours), "Urgent#0,api#3,new");
        assert_eq!(parse("Urgent#0,api#3,new").len(), 3);
    }

    #[test]
    fn a_new_tag_takes_the_colour_least_like_the_ones_in_use() {
        let mut colours = BTreeMap::new();
        let mut order = Vec::new();
        for n in 0..COLOURS {
            let colour = next_colour(&colours);
            assert!(!order.contains(&colour), "{colour} twice in {order:?}");
            // No colour still free is further from the ones in use than the one chosen.
            if !order.is_empty() {
                let apart = |candidate: u8| {
                    order
                        .iter()
                        .map(|used| distance(candidate, *used))
                        .min()
                        .unwrap()
                };
                let best = (0..COLOURS)
                    .filter(|candidate| !order.contains(candidate))
                    .map(apart)
                    .max()
                    .unwrap();
                assert_eq!(apart(colour), best, "{colour} after {order:?}");
            }
            order.push(colour);
            colours.insert(format!("t{n}"), colour);
        }
        // The first tag is blue, and the second is not one of the other blues.
        assert_eq!(order[0], 0);
        assert!(![8, 9, 11].contains(&order[1]), "{order:?}");
        // All taken: the next one shares with a colour used once, not twice.
        let again = next_colour(&colours);
        colours.insert("again".into(), again);
        assert_ne!(next_colour(&colours), again);
    }
}

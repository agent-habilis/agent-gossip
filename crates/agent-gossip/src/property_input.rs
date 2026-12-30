use arbitrary::{Result, Unstructured};
use habilis_network_property::unicode_text;

/// The fewest cases of a run that must reach the main assertion of a property that can skip it.
pub(crate) const REACH_FLOOR: u32 = 16;

/// The characters that a damaged input gets: the ones that JSON, HTTP and the sanitizers read.
const MARKS: &[char] = &[
    '"', '{', '}', '[', ']', ':', ',', '\\', '/', '\r', '\n', '\t', ' ', '+', '-', '.', '0', '9',
    'e', '\0', '\u{85}', '\u{2028}', 'é', '😀',
];

/// `valid` as it is, or with up to 4 characters changed, added or cut, or text that has nothing
/// to do with it: a parser then sees its accepted form, the forms next to it, and noise.
pub(crate) fn near(input: &mut Unstructured<'_>, valid: &str) -> Result<String> {
    match input.int_in_range(0_u8..=3)? {
        0 => Ok(valid.to_owned()),
        1 => unicode_text(input, 0..=64),
        _ => damaged(input, valid),
    }
}

fn damaged(input: &mut Unstructured<'_>, valid: &str) -> Result<String> {
    let mut characters: Vec<char> = valid.chars().collect();
    for _ in 0..input.int_in_range(1_u8..=4)? {
        let place = input.int_in_range(0..=characters.len())?;
        let mark = *input.choose(MARKS)?;
        match input.int_in_range(0_u8..=2)? {
            0 => characters.insert(place, mark),
            1 if place < characters.len() => characters[place] = mark,
            _ => characters.truncate(place),
        }
    }
    Ok(characters.into_iter().collect())
}

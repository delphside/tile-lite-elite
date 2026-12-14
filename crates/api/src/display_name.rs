//! What a display name may be and how it is processed: the one implementation,
//! used by the server and the admin tool
//! ([4.2.5 *Display names*](../../../docs/4.2.5-authentication.md#display-names)
//! is the one place the rules are written).
//!
//! Two transformations, both over what was entered:
//!
//! - **before storing**: [`map_display_name`], then [`validate_display_name`];
//!   the mapped value is stored, case preserved;
//! - **before comparing for duplicates**: [`fold_display_name`], which maps and
//!   then folds. Login, search and every other lookup by name go through it.
//!
//! The rules apply where a name is set, never to a stored name, so nothing
//! here refuses a name already in the database. The client does not call this
//! module (it holds no validation); it reads the limits and the hint from
//! [`crate::settings`].

use crate::settings::{
    DISPLAY_NAME_MAX_CODE_POINTS, DISPLAY_NAME_MAX_GRAPHEMES, DISPLAY_NAME_MIN_GRAPHEMES,
    DISPLAY_NAME_PUNCTUATION, RESERVED_DISPLAY_NAMES,
};
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};
use unicode_segmentation::UnicodeSegmentation;

/// The code points with the Unicode property `Default_Ignorable_Code_Point`
/// (UAX #44, `DerivedCoreProperties.txt`, Unicode 16.0), as inclusive ranges.
/// They are invisible, and several are letters (the Hangul fillers, category
/// `Lo`) that the general categories alone would pass. No crate in the lock
/// carries the property, so the list is written out here, the one place.
pub const DEFAULT_IGNORABLE_RANGES: [(u32, u32); 17] = [
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x061C, 0x061C),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFF8),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

/// The typographic marks the mapping replaces with the plain one a keyboard
/// types, as `(from, to)`: the curly and prime apostrophes (U+2019, U+2018,
/// U+201B, U+2032) become `'`, and the hyphen, non-breaking hyphen and en dash
/// (U+2010, U+2011, U+2013) become `-`. So `O’Brien` typed on a phone is the
/// name `O'Brien`. Ours (owner, 2026-12-14); this table is the one place to
/// change it.
pub const TYPOGRAPHIC_MARKS: [(char, char); 7] = [
    ('\u{2019}', '\''),
    ('\u{2018}', '\''),
    ('\u{201B}', '\''),
    ('\u{2032}', '\''),
    ('\u{2010}', '-'),
    ('\u{2011}', '-'),
    ('\u{2013}', '-'),
];

/// The rule a name broke, with the detail its message needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayNameRefusal {
    /// Fewer or more grapheme clusters than the settings allow.
    Length { graphemes: usize },
    /// More code points than [`DISPLAY_NAME_MAX_CODE_POINTS`], however few
    /// grapheme clusters they make (a run of combining or Hangul-joining
    /// characters is one cluster).
    CodePoints { code_points: usize },
    /// A character outside the allowed set.
    Character(char),
    /// Allowed characters only, but none is a letter or a digit.
    NoLetterOrDigit,
    /// A reserved name, compared folded.
    Reserved,
}

impl std::fmt::Display for DisplayNameRefusal {
    /// The rule broken, in words, for a log or the pre-deploy read; the message
    /// a player reads is the API's.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Length { graphemes } => write!(
                f,
                "length: {graphemes} characters, outside {DISPLAY_NAME_MIN_GRAPHEMES} to \
                 {DISPLAY_NAME_MAX_GRAPHEMES}"
            ),
            Self::CodePoints { code_points } => write!(
                f,
                "length: {code_points} code points, over {DISPLAY_NAME_MAX_CODE_POINTS}"
            ),
            Self::Character(c) => write!(f, "character not allowed: U+{:04X}", *c as u32),
            Self::NoLetterOrDigit => write!(f, "no letter or digit"),
            Self::Reserved => write!(f, "reserved name"),
        }
    }
}

/// Whether a character is invisible, so mapping removes it: a
/// [`DEFAULT_IGNORABLE_RANGES`] code point, any `Cf` (format) character, or a
/// `Cc` (control) character that is not white space.
pub fn is_invisible(c: char) -> bool {
    let code = c as u32;
    if DEFAULT_IGNORABLE_RANGES
        .iter()
        .any(|&(first, last)| (first..=last).contains(&code))
    {
        return true;
    }
    match c.general_category() {
        GeneralCategory::Format => true,
        GeneralCategory::Control => !c.is_whitespace(),
        _ => false,
    }
}

/// Mapping, before validating and storing (ours, after RFC 8266's
/// mapping of spaces):
///
/// 1. remove every invisible character ([`is_invisible`]), so a name cannot
///    hide one;
/// 2. replace each typographic mark of [`TYPOGRAPHIC_MARKS`] with its plain
///    form;
/// 3. map every Unicode `White_Space` character (tab, line feed, no-break and
///    ideographic spaces included) to an ASCII space;
/// 4. trim, and collapse each run of spaces to one.
pub fn map_display_name(entered: &str) -> String {
    let mut mapped = String::with_capacity(entered.len());
    let mut pending_space = false;
    for c in entered.chars() {
        if is_invisible(c) {
            continue;
        }
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        let c = TYPOGRAPHIC_MARKS
            .iter()
            .find(|&&(from, _)| from == c)
            .map_or(c, |&(_, to)| to);
        if pending_space && !mapped.is_empty() {
            mapped.push(' ');
        }
        pending_space = false;
        mapped.push(c);
    }
    mapped
}

/// Validating a mapped name, before it is stored (ours, on UAX #29 and the
/// Unicode general categories). Letters and digits are tested on the NFC form
/// so a precomposed letter passes; the stored value is not changed.
pub fn validate_display_name(mapped: &str) -> Result<(), DisplayNameRefusal> {
    let code_points = mapped.chars().count();
    if code_points > DISPLAY_NAME_MAX_CODE_POINTS {
        return Err(DisplayNameRefusal::CodePoints { code_points });
    }
    let graphemes = mapped.graphemes(true).count();
    if !(DISPLAY_NAME_MIN_GRAPHEMES..=DISPLAY_NAME_MAX_GRAPHEMES).contains(&graphemes) {
        return Err(DisplayNameRefusal::Length { graphemes });
    }
    let mut has_letter_or_digit = false;
    for c in mapped.nfc() {
        match c.general_category_group() {
            GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number => {
                has_letter_or_digit = true;
            }
            _ if c == ' ' || DISPLAY_NAME_PUNCTUATION.contains(&c) => {}
            _ => return Err(DisplayNameRefusal::Character(c)),
        }
    }
    if !has_letter_or_digit {
        return Err(DisplayNameRefusal::NoLetterOrDigit);
    }
    if is_reserved_display_name(mapped) {
        return Err(DisplayNameRefusal::Reserved);
    }
    Ok(())
}

/// Whether the name is one of [`RESERVED_DISPLAY_NAMES`], compared folded.
pub fn is_reserved_display_name(name: &str) -> bool {
    let folded = fold_display_name(name);
    RESERVED_DISPLAY_NAMES.contains(&folded.as_str())
}

/// Folding, before comparing for duplicates (after RFC 8266's NFKC and lower
/// case; the lower case is Rust's `to_lowercase`, not case folding): map the
/// name, NFKC-normalise it, then lower-case it. The result is stored in
/// `players.display_name_folded` (unique) and is what login, search and every
/// lookup by name compare. It maps first so that a name typed with a stray
/// space or invisible character finds the account it names.
pub fn fold_display_name(name: &str) -> String {
    map_display_name(name)
        .nfkc()
        .collect::<String>()
        .to_lowercase()
}

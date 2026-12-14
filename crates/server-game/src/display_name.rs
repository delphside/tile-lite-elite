//! What a display name may be and how it is processed: the one place the
//! rules are written ([4.2.5 *Display names*](../../../docs/4.2.5-authentication.md#display-names)).
//!
//! Two transformations, both over what was entered:
//!
//! - **before storing**: [`map_display_name`], then [`validate_display_name`];
//!   the mapped value is stored, case preserved;
//! - **before comparing for duplicates**: [`fold_display_name`], which maps and
//!   then folds. Login, search and every other lookup by name go through it.
//!
//! The rules apply where a name is set, never to a stored name, so nothing
//! here refuses a name already in the database.

use api::settings::{
    DISPLAY_NAME_MAX_GRAPHEMES, DISPLAY_NAME_MIN_GRAPHEMES, DISPLAY_NAME_PUNCTUATION,
    RESERVED_DISPLAY_NAMES,
};
use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};
use unicode_segmentation::UnicodeSegmentation;

/// The rule a name broke, with the detail its message needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayNameRefusal {
    /// Fewer or more grapheme clusters than the settings allow.
    Length { graphemes: usize },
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
            Self::Character(c) => write!(f, "character not allowed: U+{:04X}", *c as u32),
            Self::NoLetterOrDigit => write!(f, "no letter or digit"),
            Self::Reserved => write!(f, "reserved name"),
        }
    }
}

/// Mapping, before validating and storing (ours, built on RFC 8266 §2.1):
///
/// 1. remove every character of general category `Cf` (format: zero-width
///    space and joiners, bidi controls, soft hyphen, byte-order mark, word
///    joiner, tags) and every `Cc` control that is not white space; these are
///    invisible, so they are removed rather than refused (owner, 2026-12-14);
/// 2. map every Unicode `White_Space` character (tab, line feed, no-break and
///    ideographic spaces included) to an ASCII space;
/// 3. collapse each run of spaces to one (RFC 8266 §2.1 rule 2) and trim.
pub fn map_display_name(entered: &str) -> String {
    let mut mapped = String::with_capacity(entered.len());
    let mut pending_space = false;
    for c in entered.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        if matches!(
            c.general_category(),
            GeneralCategory::Format | GeneralCategory::Control
        ) {
            continue;
        }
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

/// Folding, before comparing for duplicates (RFC 8266 §2.3 chooses NFKC for
/// comparison; the lower case is Rust's `to_lowercase`, not case folding, by
/// D47): map the name, NFKC-normalise it, then lower-case it. The result is
/// stored in `players.display_name_folded` (unique) and is what login, search
/// and every lookup by name compare. It maps first so that a name typed with
/// a stray space or invisible character finds the account it names.
pub fn fold_display_name(name: &str) -> String {
    map_display_name(name)
        .nfkc()
        .collect::<String>()
        .to_lowercase()
}

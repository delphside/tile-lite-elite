//! Product settings that client and server both read, held once here.
//!
//! Each is listed in docs/4.4.1 under *Product settings held in code*.

/// The fewest seats a game may have. Below this the finish rule — one seat or
/// fewer still playing means the last one standing has won — is true before
/// anybody has left (GAME-3).
pub const MINIMUM_SEATS: usize = 2;

/// Default per-move time limit: 72 hours, chosen for async play where
/// opponents aren't expected to be online at the same time.
pub const DEFAULT_MOVE_TIME_LIMIT_SECONDS: u64 = 72 * 60 * 60;

/// Shortest per-move limit a caller may ask for.
///
/// An hour, matching what the limit is for: async play where opponents are
/// not online together. Anything shorter is a different game — see #43 on
/// chess-style time controls, considered and deferred.
///
/// The lower bound matters most at **zero**, which is not merely useless but
/// harmful: `apply_move_timeout` tests `now - turn_started_at < limit`, so a
/// limit of 0 is false immediately and every seat retires on the first sweep,
/// before anyone can move.
pub const MIN_MOVE_TIME_LIMIT_SECONDS: u64 = 60 * 60;

/// Longest per-move limit a caller may ask for.
///
/// Deliberately generous — 40 days. The requirement is only that a game times
/// out *eventually*, so an abandoned one resolves and can then be cleaned up
/// rather than sitting active forever. Without an upper bound, `u64::MAX`
/// produces exactly the never-resolving game the timeout exists to prevent.
pub const MAX_MOVE_TIME_LIMIT_SECONDS: u64 = 40 * 24 * 60 * 60;

/// Fewest grapheme clusters (UAX #29) a display name may have, after mapping.
///
/// Two, so a name is never a single mark and a roster entry is never a bare
/// letter. A product choice, not a measurement.
pub const DISPLAY_NAME_MIN_GRAPHEMES: usize = 2;

/// Most grapheme clusters a display name may have, after mapping.
///
/// Long enough for a full name with spaces, short enough that a roster and
/// the top bar lay out. A judgement, the number most likely to change.
pub const DISPLAY_NAME_MAX_GRAPHEMES: usize = 30;

/// Most code points a display name may have, after mapping, whatever the
/// grapheme count.
///
/// A cap on what a name costs to store, since a long run of combining or
/// Hangul-joining characters is one grapheme cluster (UAX #29) and so passes the
/// grapheme limit. Four times the grapheme limit: room for a name
/// whose letters each carry a few marks, with no real name near it.
pub const DISPLAY_NAME_MAX_CODE_POINTS: usize = 120;

/// The punctuation a display name may hold beside letters, digits and the
/// space: a hyphen, an apostrophe, a full stop and an underscore.
pub const DISPLAY_NAME_PUNCTUATION: [char; 4] = ['-', '\'', '.', '_'];

/// The typographic marks the mapping replaces with the plain one a keyboard
/// types, as `(from, to)`: the curly and prime apostrophes (U+2019, U+2018,
/// U+201B, U+2032) become `'`, and the hyphen, non-breaking hyphen and en dash
/// (U+2010, U+2011, U+2013) become `-`. So `O’Brien` typed on a phone is the
/// name `O'Brien`. Ours (owner, 2026-12-14).
pub const TYPOGRAPHIC_MARKS: [(char, char); 7] = [
    ('\u{2019}', '\''),
    ('\u{2018}', '\''),
    ('\u{201B}', '\''),
    ('\u{2032}', '\''),
    ('\u{2010}', '-'),
    ('\u{2011}', '-'),
    ('\u{2013}', '-'),
];

/// Names no person may register, compared after the display-name fold (so
/// `ADMIN` and full-width `ａｄｍｉｎ` are refused too).
pub const RESERVED_DISPLAY_NAMES: [&str; 7] = [
    "admin",
    "administrator",
    "root",
    "support",
    "moderator",
    "system",
    "staff",
];

/// What a display name may be, in words: the hint under the registration and
/// rename forms, built from the settings above so it cannot disagree with them.
pub fn display_name_rule_hint() -> String {
    display_name_rule_hint_for(&DISPLAY_NAME_PUNCTUATION)
}

/// [`display_name_rule_hint`] for a given list of allowed marks (the public
/// function passes the setting), so a test can change the list.
fn display_name_rule_hint_for(punctuation: &[char]) -> String {
    let marks: Vec<String> = punctuation.iter().map(char::to_string).collect();
    format!(
        "{DISPLAY_NAME_MIN_GRAPHEMES} to {DISPLAY_NAME_MAX_GRAPHEMES} characters: letters, \
         digits, spaces, and {} (at least one letter or digit)",
        marks.join(" ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_names_the_bounds_and_every_allowed_mark_from_the_settings() {
        let hint = display_name_rule_hint();
        assert!(hint.contains(&DISPLAY_NAME_MIN_GRAPHEMES.to_string()));
        assert!(hint.contains(&DISPLAY_NAME_MAX_GRAPHEMES.to_string()));
        for mark in DISPLAY_NAME_PUNCTUATION {
            assert!(hint.contains(mark), "the hint lacks {mark:?}: {hint}");
        }
    }

    #[test]
    fn the_hint_lists_whatever_marks_it_is_given_not_a_fixed_list() {
        let hint = display_name_rule_hint_for(&['~', '#']);
        assert!(hint.contains("~ #"), "{hint}");
        for mark in DISPLAY_NAME_PUNCTUATION {
            assert!(!hint.contains(mark), "a fixed list leaks {mark:?}: {hint}");
        }
    }
}

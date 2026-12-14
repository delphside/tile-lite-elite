//! The display-name pipeline's rules, in the units that hold them — #363,
//! D47 as 4.2.5 *Display names* states it, with invisible characters removed
//! rather than refused (owner, 2026-12-14).
//!
//! Written from the rules, not from the code: mapping (RFC 8266 §2.1 and our
//! removal of `Cf` and non-white-space `Cc`), validating (UAX #29 length,
//! Unicode general categories, the reserved names) and folding (NFKC then
//! lower case, RFC 8266 §2.3).

use crate::display_name::{
    DisplayNameRefusal, fold_display_name, map_display_name, validate_display_name,
};

fn valid(name: &str) -> bool {
    validate_display_name(&map_display_name(name)).is_ok()
}

fn refusal(name: &str) -> DisplayNameRefusal {
    validate_display_name(&map_display_name(name)).expect_err("the name should be refused")
}

// ---- mapping ---------------------------------------------------------------

#[test]
fn mapping_trims_and_collapses_runs_of_white_space() {
    assert_eq!(map_display_name("  a  b  "), "a b");
    assert_eq!(map_display_name("a \t\n  b"), "a b");
    assert_eq!(map_display_name("   "), "");
    assert_eq!(map_display_name("Bob"), "Bob");
}

#[test]
fn mapping_turns_non_ascii_spaces_into_one_ascii_space() {
    assert_eq!(map_display_name("John\u{00a0}Smith"), "John Smith");
    assert_eq!(map_display_name("John\u{3000}Smith"), "John Smith");
    assert_eq!(
        map_display_name("\u{00a0}\u{2003}John\u{00a0}\u{00a0}Smith\u{3000}"),
        "John Smith"
    );
}

#[test]
fn mapping_removes_invisible_characters_wherever_they_are() {
    // ZWSP, ZWNJ, ZWJ, LRM, RLO, soft hyphen, BOM, word joiner, a tag
    // character: all `Cf`.
    for invisible in [
        '\u{200b}',
        '\u{200c}',
        '\u{200d}',
        '\u{200e}',
        '\u{202e}',
        '\u{00ad}',
        '\u{feff}',
        '\u{2060}',
        '\u{2066}',
        '\u{e0041}',
    ] {
        let inside = format!("Bo{invisible}b");
        let start = format!("{invisible}Bob");
        let end = format!("Bob{invisible}");
        assert_eq!(
            map_display_name(&inside),
            "Bob",
            "inside, U+{:04X}",
            invisible as u32
        );
        assert_eq!(
            map_display_name(&start),
            "Bob",
            "at the start, U+{:04X}",
            invisible as u32
        );
        assert_eq!(
            map_display_name(&end),
            "Bob",
            "at the end, U+{:04X}",
            invisible as u32
        );
    }
    // A control that is not white space (`Cc`), BEL and NUL, goes too.
    assert_eq!(map_display_name("Bo\u{0007}b\u{0000}"), "Bob");
}

#[test]
fn removing_an_invisible_character_leaves_the_spaces_around_it_to_collapse() {
    assert_eq!(map_display_name("Bob \u{200b} Smith"), "Bob Smith");
    assert_eq!(map_display_name("\u{200b} Bob"), "Bob");
}

#[test]
fn mapping_is_idempotent() {
    for name in [
        "  Bob\u{200b}  Smith ",
        "x",
        "",
        "\u{200b}",
        "a\u{00a0}\u{00a0}b",
    ] {
        let once = map_display_name(name);
        assert_eq!(map_display_name(&once), once, "{name:?}");
    }
}

// ---- validating: length ----------------------------------------------------

#[test]
fn length_is_counted_in_graphemes_from_two_to_thirty() {
    assert_eq!(refusal("a"), DisplayNameRefusal::Length { graphemes: 1 });
    assert_eq!(refusal(""), DisplayNameRefusal::Length { graphemes: 0 });
    assert!(valid("ab"));
    assert!(valid(&"a".repeat(30)));
    assert_eq!(
        refusal(&"a".repeat(31)),
        DisplayNameRefusal::Length { graphemes: 31 }
    );
}

#[test]
fn a_multi_code_point_grapheme_counts_once() {
    // `e` + combining acute is one grapheme: thirty of them are thirty, not sixty.
    assert!(valid(&"e\u{0301}".repeat(30)));
    assert_eq!(
        refusal(&"e\u{0301}".repeat(31)),
        DisplayNameRefusal::Length { graphemes: 31 }
    );
    // And one such grapheme alone is too short, though it is two code points.
    assert_eq!(
        refusal("e\u{0301}"),
        DisplayNameRefusal::Length { graphemes: 1 }
    );
}

#[test]
fn a_name_that_is_short_once_invisible_characters_are_removed_is_refused() {
    assert_eq!(
        refusal("a\u{200b}"),
        DisplayNameRefusal::Length { graphemes: 1 }
    );
    assert_eq!(
        refusal("\u{200b}\u{200d}"),
        DisplayNameRefusal::Length { graphemes: 0 }
    );
}

// ---- validating: characters ------------------------------------------------

#[test]
fn each_allowed_punctuation_mark_is_allowed() {
    for name in ["a-b", "a'b", "a.b", "a_b", "O'Brien", "Mary-Jane", "J. R."] {
        assert!(valid(name), "{name}");
    }
}

#[test]
fn letters_and_digits_of_any_script_are_allowed() {
    for name in [
        "José",
        "Ångström",
        "Москва",
        "東京",
        "Ab12",
        "42",
        "Ｊｏｈｎ",
    ] {
        assert!(valid(name), "{name}");
    }
    // A decomposed accent passes because letters are tested on the NFC form.
    assert!(valid("Jose\u{0301}"));
}

#[test]
fn a_name_with_no_letter_or_digit_is_refused() {
    for name in ["--", "''", "...", "__", "- -", "_-_"] {
        assert_eq!(refusal(name), DisplayNameRefusal::NoLetterOrDigit, "{name}");
    }
    assert!(valid("_a"));
}

#[test]
fn characters_outside_the_allowed_set_are_refused() {
    for name in [
        "Bo😀b",
        "Bob@x",
        "Bo(b",
        "Bo[b]",
        "Bo<b>",
        "a/b",
        "a,b",
        "a:b",
        "a\\b",
        "a%b",
        "a;b",
        "a+b",
        "a!b",
        "Bob™",
        "a\u{0301}\u{0301}-@",
    ] {
        assert!(
            matches!(refusal(name), DisplayNameRefusal::Character(_)),
            "{name}"
        );
    }
}

#[test]
fn the_marks_a_script_needs_are_refused_because_d47_allows_letters_and_digits_only() {
    // Devanagari vowel signs are `Mn`/`Mc`, not `L`: a recorded consequence of
    // D47's wording, not a goal. See 4.2.5.
    assert!(matches!(refusal("हिन्दी"), DisplayNameRefusal::Character(_)));
}

// ---- validating: reserved names --------------------------------------------

#[test]
fn each_reserved_name_is_refused_in_any_case_and_width() {
    for name in [
        "admin",
        "administrator",
        "root",
        "support",
        "moderator",
        "system",
        "staff",
    ] {
        assert_eq!(refusal(name), DisplayNameRefusal::Reserved, "{name}");
        assert_eq!(refusal(&name.to_uppercase()), DisplayNameRefusal::Reserved);
    }
    assert_eq!(refusal("ADMIN"), DisplayNameRefusal::Reserved);
    assert_eq!(refusal("ａｄｍｉｎ"), DisplayNameRefusal::Reserved);
    assert_eq!(refusal("  Ad\u{200b}min "), DisplayNameRefusal::Reserved);
    // A name that merely contains one is not reserved.
    assert!(valid("admin2"));
    assert!(valid("Root Beer"));
}

// ---- folding ---------------------------------------------------------------

#[test]
fn folding_is_idempotent() {
    for name in [
        "Alice",
        "JOSÉ",
        "  Bob  ",
        "ﬁnn",
        "Ｊｏｈｎ",
        "o\u{0308}dd",
        "Straße",
    ] {
        let once = fold_display_name(name);
        assert_eq!(fold_display_name(&once), once, "{name:?}");
    }
}

#[test]
fn case_does_not_survive_the_fold_and_is_unicode_aware() {
    assert_eq!(fold_display_name("Alice"), fold_display_name("ALICE"));
    assert_eq!(fold_display_name("JOSÉ"), fold_display_name("josé"));
    assert_eq!(fold_display_name("ÅNGSTRÖM"), fold_display_name("ångström"));
}

#[test]
fn composed_and_decomposed_accents_are_one_name() {
    assert_eq!(
        fold_display_name("Jos\u{00e9}"),
        fold_display_name("Jose\u{0301}")
    );
}

#[test]
fn compatibility_forms_fold_together() {
    // R6: full-width letters and ligatures are one name with their plain forms.
    assert_eq!(fold_display_name("ｊｏｈｎ"), fold_display_name("john"));
    assert_eq!(fold_display_name("Ｊｏｈｎ"), "john");
    assert_eq!(fold_display_name("ﬁnn"), fold_display_name("finn"));
}

#[test]
fn the_fold_is_nfkc_then_lower_case_not_case_folding() {
    // D47 says lower case. `ß` has no lower-case form but itself, so `Straße`
    // and `STRASSE` stay two names; case folding would make them one.
    assert_eq!(fold_display_name("Straße"), "straße");
    assert_ne!(fold_display_name("Straße"), fold_display_name("STRASSE"));
}

#[test]
fn the_fold_maps_first_so_a_stray_space_or_invisible_character_finds_the_name() {
    assert_eq!(fold_display_name("  Bob\u{200b} "), "bob");
    assert_eq!(fold_display_name("John\u{00a0}Smith"), "john smith");
}

#[test]
fn distinct_names_stay_distinct_and_punctuation_is_kept() {
    let names = [
        "alice", "alicia", "bob", "josé", "jose", "o'brien", "obrien",
    ];
    for (i, a) in names.iter().enumerate() {
        for b in &names[i + 1..] {
            assert_ne!(fold_display_name(a), fold_display_name(b), "{a:?} {b:?}");
        }
    }
    assert_eq!(fold_display_name("O'Brien"), "o'brien");
}

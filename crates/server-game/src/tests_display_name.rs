//! The display-name pipeline's rules, in the units that hold them — #363,
//! as 4.2.5 *Display names* states them.
//!
//! Written from the rules, not from the code: mapping (after RFC 8266, and our
//! removal of invisible characters), validating (UAX #29 length,
//! Unicode general categories, the reserved names) and folding (NFKC then
//! lower case, after RFC 8266).

use crate::display_name::{
    DEFAULT_IGNORABLE_RANGES, DisplayNameRefusal, fold_display_name, is_invisible,
    map_display_name, validate_display_name,
};
use api::settings::TYPOGRAPHIC_MARKS;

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
fn the_marks_a_script_needs_are_refused_because_only_letters_and_digits_are_allowed() {
    // Devanagari vowel signs are `Mn`/`Mc`, not `L`: a recorded consequence of
    // allowing letters and digits only. See 4.2.5.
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
    // The fold is lower case, not case folding. `ß` has no lower-case form but itself, so `Straße`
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

// ---- invisible characters: the Unicode Default_Ignorable_Code_Point set -----

#[test]
fn mapping_removes_the_hangul_fillers_which_are_letters_but_invisible() {
    // U+3164, U+FFA0, U+115F and U+1160 are category `Lo`, so the general
    // categories alone pass them as letters; they are Default_Ignorable.
    for filler in ['\u{3164}', '\u{ffa0}', '\u{115f}', '\u{1160}'] {
        assert_eq!(
            map_display_name(&format!("Bo{filler}b")),
            "Bob",
            "U+{:04X}",
            filler as u32
        );
        // A name of fillers alone maps to nothing, so it is refused as empty.
        assert_eq!(map_display_name(&format!("{filler}{filler}")), "");
        assert!(!valid(&format!("{filler}{filler}")));
    }
}

#[test]
fn mapping_removes_variation_selectors_and_the_rest_of_the_ignorable_set() {
    // Combining grapheme joiner, Arabic letter mark, Khmer vowel inherent,
    // Mongolian free variation selector, variation selector 16 and 17 (U+E0100),
    // function application, tag space: all Default_Ignorable_Code_Point.
    for invisible in [
        '\u{034f}',
        '\u{061c}',
        '\u{17b4}',
        '\u{180b}',
        '\u{180e}',
        '\u{fe0f}',
        '\u{e0100}',
        '\u{2061}',
        '\u{e0020}',
        '\u{1d173}',
        '\u{1bca0}',
        '\u{fff0}',
    ] {
        assert!(is_invisible(invisible), "U+{:04X}", invisible as u32);
        assert_eq!(map_display_name(&format!("Bo{invisible}b")), "Bob");
    }
}

#[test]
fn every_range_of_the_ignorable_list_is_removed_at_both_ends() {
    for &(first, last) in &DEFAULT_IGNORABLE_RANGES {
        for code in [first, last] {
            let c = char::from_u32(code).expect("a scalar value");
            assert!(is_invisible(c), "U+{code:04X}");
        }
    }
}

#[test]
fn visible_characters_next_to_the_ignorable_ranges_are_kept() {
    // One before and one after: `¬` (U+00AC), `®` (U+00AE), `Ā`-range letters,
    // U+3163 and U+3165 (Hangul vowel and consonant), U+FFA1.
    for visible in ['\u{00ac}', '\u{3163}', '\u{3165}', '\u{ffa1}', 'a', '7'] {
        assert!(!is_invisible(visible), "U+{:04X}", visible as u32);
    }
    // White space is mapped to a space, not removed.
    assert_eq!(map_display_name("a\u{0085}b"), "a b");
}

// ---- mapping: typographic marks ---------------------------------------------

#[test]
fn a_curly_apostrophe_is_stored_as_the_plain_one() {
    // `O’Brien` typed on a phone is the name `O'Brien`.
    assert_eq!(map_display_name("O\u{2019}Brien"), "O'Brien");
    assert!(valid("O\u{2019}Brien"));
    assert_eq!(
        fold_display_name("O\u{2019}Brien"),
        fold_display_name("O'Brien")
    );
}

#[test]
fn each_typographic_mark_becomes_its_plain_form() {
    for (from, to) in [
        ('\u{2019}', '\''),
        ('\u{2018}', '\''),
        ('\u{201b}', '\''),
        ('\u{2032}', '\''),
        ('\u{2010}', '-'),
        ('\u{2011}', '-'),
        ('\u{2013}', '-'),
    ] {
        assert_eq!(
            map_display_name(&format!("Ab{from}cd")),
            format!("Ab{to}cd"),
            "U+{:04X}",
            from as u32
        );
        assert!(TYPOGRAPHIC_MARKS.contains(&(from, to)));
    }
    assert_eq!(TYPOGRAPHIC_MARKS.len(), 7);
}

#[test]
fn the_em_dash_and_the_double_quote_are_not_canonicalised() {
    // Only the table's marks change; anything else stays what it was and is
    // then refused by the character rule.
    assert_eq!(map_display_name("Ab\u{2014}cd"), "Ab\u{2014}cd");
    assert!(matches!(
        refusal("Ab\u{2014}cd"),
        DisplayNameRefusal::Character(_)
    ));
}

// ---- validating: the code-point cap ------------------------------------------

#[test]
fn a_chain_of_hangul_leading_consonants_is_one_grapheme_but_capped_by_code_points() {
    // U+1100 chains into one cluster (UAX #29 rule GB6), so the grapheme count
    // alone would let any length pass.
    let chain = "\u{1100}".repeat(5003);
    assert_eq!(map_display_name(&chain), chain);
    assert!(matches!(
        refusal(&format!("a{chain}")),
        DisplayNameRefusal::CodePoints { code_points: 5004 }
    ));
}

#[test]
fn the_code_point_cap_is_inclusive() {
    use api::settings::DISPLAY_NAME_MAX_CODE_POINTS;
    // Two letters then combining marks: two graphemes, so only the cap can
    // refuse it for length; at the cap the marks are refused as characters.
    let at_cap = format!("ab{}", "\u{0301}".repeat(DISPLAY_NAME_MAX_CODE_POINTS - 2));
    let over = format!("ab{}", "\u{0301}".repeat(DISPLAY_NAME_MAX_CODE_POINTS - 1));
    assert!(matches!(
        validate_display_name(&at_cap),
        Err(DisplayNameRefusal::Character(_))
    ));
    assert!(matches!(
        validate_display_name(&over),
        Err(DisplayNameRefusal::CodePoints { .. })
    ));
}

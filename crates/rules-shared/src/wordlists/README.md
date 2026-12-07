# The denylist and the mature list

This folder holds the lists that keep rude words from the engines and, once the
denylist holds words, slurs from the dictionaries. The denylist ships empty.

| File | Contains | A player may play it | An engine may choose it |
| --- | --- | --- | --- |
| [`denylist.txt`](denylist.txt) | empty until curated; reserved for slurs and hate speech ([why](#why-the-denylist-is-empty)) | no, once it holds words: removed from the dictionaries, so it is not a valid word | no: no engine can enumerate it |
| [`maturelist.txt`](maturelist.txt) | what `rustrict` flags as `Type::ANY` (`PROFANE`, `OFFENSIVE`, `SEXUAL`, `MEAN`, `EVASIVE` and `SPAM`), adjusted by `maturelist-stems.txt` ([how it is generated](../../../../docs/4.3.5-word-lists-and-dictionaries.md#generating-the-mature-list)) | yes: the dictionaries are unchanged | no |
| [`maturelist-stems.txt`](maturelist-stems.txt) | the stems and exclusions the generator reads, which make `maturelist.txt` reproducible | n/a: an input to the generator | no for a stem, yes for an exclusion (`!WORD`), once regenerated into `maturelist.txt` |

`is_avoided_by_engines` (`crates/rules-shared/src/wordlists.rs`) consults
`denylist.txt` and `maturelist.txt`.
[4.3.5](../../../../docs/4.3.5-word-lists-and-dictionaries.md) owns how the mature list is generated, how the denylist is curated and the
runbooks for changing them.

**Who plays a rude word decides whether it is allowed.** A player who plays a
rude word is expressing themselves; an engine that does it reads as the game
insulting the player.

**The owner keeps the denylist narrow.** Widen it towards *rude* and it refuses
words with ordinary meanings (`BITCH` is a female dog, `ASS` is a donkey), and
a player blocked from a legitimate high-scoring word blames the game. The
narrow line is the one the
[slur removals](#what-rustrict-flags-in-sowpods) drew.

## Format

`denylist.txt` and `maturelist.txt` are read the same way:

- one word per line, upper or lower case;
- blank lines, and lines starting with `#`, are ignored;
- each entry is trimmed and uppercased;
- a lookup is exact: callers pass the uppercase words the board forms.

`maturelist-stems.txt` has its own syntax, which
[4.3.5](../../../../docs/4.3.5-word-lists-and-dictionaries.md#generating-the-mature-list)
gives.

**A word is matched whole, never as a substring.** A substring match of `CUNT`
and `ASS` removes `SCUNTHORPE` and `ASSASSIN`, silently.
`matching_is_whole_word_never_substring`
(`crates/rules-shared/src/wordlists.rs`) guards it.

## Why the denylist is empty

**The denylist ships empty**: a list assembled from memory is wrong and
unaccountable, so the owner curates it, with each entry's candidates and
sources
([4.3.5](../../../../docs/4.3.5-word-lists-and-dictionaries.md#curating-the-denylist)).

### What `rustrict` flags in sowpods

The bundled dictionaries contain slurs, because `sowpods.txt` predates the slur
removals made by the North American Scrabble Players Association in 2020 and by
Collins Scrabble Words from its 2021 edition:

| Word | In `sowpods.txt` | On the denylist | On the mature list |
| --- | --- | --- | --- |
| `HONKY` | yes | no | yes |
| `WOP` | yes | no | no |

What was measured, with `rustrict` 0.7.38 over `sowpods.txt` (2026-08-11, and
again 2026-10-20):

| Check | Result |
| --- | --- |
| `Type::ANY` on the lowercased word | flags 2,431 words |
| `Type::ANY` on `NEGRO`, `NEGROES`, `NEGROID`, `SMUT`, `SMUTTY` and `MONG` | flags `NEGROES`, `NEGROID` and `SMUTTY`, but not `NEGRO` or `SMUT`; `MONG` is missed entirely |
| `Type::OFFENSIVE \| Type::SEVERE`: offensive or severe, either one | flags 938 words, including `HOLOCAUST`, `SLAVERY`, `JEW`, `ANTIRACIST`, `AUTISTIC`, `NIGGARDLY` and `QUEER` |
| `is(Type::OFFENSIVE) && is(Type::SEVERE)`: offensive at any level, and severe in any category | 185 words, including `NIGGLE`, `NIGER`, `NIQAB`, `HOAR`, `FAGOTTO` and `TAONGA` |

Why these results confine `rustrict` to the mature list is in
[4.3.5](../../../../docs/4.3.5-word-lists-and-dictionaries.md#design-notes-on-the-word-lists).

## Rejecting a denied word as not a word

A denied word produces the message every other invalid word produces. A
player told a word is *banned* has learned where the boundary is and can probe
it; a player told it is not in the dictionary has learned nothing.

## Languages

Both lists are drawn from English words, because only a reviewer who speaks a
language can review its candidates. A denied word is still removed from all four
dictionaries, German and Spanish included.

## Design notes

- **Why denied words are removed through a list file, not by hand**: the list
  stays auditable, reviewable and re-appliable after a dictionary is re-sourced
  ([4.3.5](../../../../docs/4.3.5-word-lists-and-dictionaries.md#removing-the-denied-words-from-a-list)),
  where a bare deletion from a word file shows no reason.

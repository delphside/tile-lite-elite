# Attributions

Where the third-party data in this repository, and the tool that generates the
mature list, came from, and under what licence.

The project's own code is dual-licensed under [MIT](LICENSE-MIT) and
[Apache 2.0](LICENSE-APACHE). The entries below are third-party work, except:

- the stems in `maturelist-stems.txt`, apart from the LDNOOBW section;
- the premium-square layouts.

## Word lists

Each edition's word list is compiled into every native binary from
`crates/rules-shared/src/`, and the server serves it verbatim at
`GET /dictionaries/{name}` (sign-in required). Each list is normalised on
import, so each differs from its upstream file. The rules and the test that
holds each list to them are in
[4.3.5](docs/4.3.5-word-lists-and-dictionaries.md#stage-3-normalising-a-list).

| List | Licence | Words |
| --- | --- | --- |
| `enable2k.txt` | public domain | 169,266 |
| `german.txt` | CC0 | 590,511 |
| `spanish.txt` | MIT | 635,090 |
| `sowpods.txt` | unrecorded | 267,752 |

**Every entry in this section was re-verified on 2026-08-12** by fetching the
upstream file, running it through `import-wordlist` and comparing. The
checksums are of the upstream files as fetched that day, so a later mismatch
means upstream moved.

### `enable2k.txt`

- **Upstream**: <https://github.com/BartMassey/wordlists> (`enable2k.txt.gz`),
  SHA-256 `2c1093669cd16439bdb0a693a0058626c9c9f82e59244c9b0bde89515d44d3ad`
- **Verified 2026-08-12**: 173,528 words in, 169,266 out, byte-identical to
  the committed file.
- **Licence**: ENABLE2K was placed in the public domain by its creators; the
  hosting repository is MIT. See `README-enable2k.txt` upstream for the
  original distribution's own statement.
- **Notes**: ENABLE ("Enhanced North American Benchmark LExicon"), compiled
  by Alan Beale, used here in place of the North American tournament list
  (TWL/NWL), which is copyright Merriam-Webster/Hasbro and not freely
  redistributable.

### `german.txt`

- **Upstream**: <https://github.com/enz/german-wordlist> (the `words` file),
  SHA-256 `445c8e09e0efe63e76beadc25607f521c7e09893ac68d585a822c7c6ecbebf7b`
- **Verified 2026-08-12**: 685,789 words in, 590,511 out, byte-identical to
  the committed file.
- **Licence**: CC0 (public domain dedication)
- **Notes**: built for word games, so proper nouns, abbreviations and
  archaic spellings are already excluded.

### `spanish.txt`

- **Upstream**: <https://github.com/words/an-array-of-spanish-words>
  (`index.json`), SHA-256
  `c43d6d90db76f9fa38f6885227895562bde7c4c70cd6cfe23b37f369c1f7b4a1`
- **Verified 2026-08-12**: 636,598 words in, 635,090 out, byte-identical to
  the committed file.
- **Licence**: MIT
- **Notes**: the upstream README states the list is derived from the
  Letterpress word list; that derivation is unverified.

### `sowpods.txt`

- **Upstream**: unrecorded; identified by comparison 2026-08-12 as a mirror of
  SOWPODS, the informal name for the international tournament word list,
  matched against
  <https://raw.githubusercontent.com/jesstess/Scrabble/master/scrabble/sowpods.txt>
  (267,751 words, SHA-256
  `8fa1b8384c6121b2cd16697f68c46569570b788204ca2633a79b2b61ef71886b`)
- **Verified 2026-08-12**: 267,751 words in, 267,752 out, identical after
  normalisation except for one added word (see *Modified*).
- **Licence**: unrecorded. The gap is an accepted risk, R-1 in the programme's
  [risk register](https://github.com/delphside/programme/blob/main/records/2.7-improvement-registers.md#the-risk-register).
- **Edition**: Collins Scrabble Words 2007 (CSW2007), the list the name
  SOWPODS refers to. Dated from the data:
  - 124 two-letter words, with `OK`, `EW` and `ZE` absent: before CSW2019,
    which added those three;
  - `EMOJI` and `TWERK` absent: before CSW2015;
  - `QI` and `ZA` present: CSW2007 or later;
  - 267,751 words, the count of CSW2007.
- **Modified**: one word. The committed file adds `FRACKS` and is otherwise
  identical after normalisation. It was added by hand in the original
  `scrabble` crate before this project began (`6be7eb6`, 2025-09-19).
- **Why that word**: the upstream list carries `FRACK`, `FRACKING` and
  `FRACKINGS` but not `FRACKS`.
- **Notes**: the list is published in its current form as Collins Scrabble
  Words, copyright HarperCollins. Matching a mirror establishes provenance, not
  a licence, and `jesstess/Scrabble` is itself a mirror, not an origin.

## Mature list generation

`crates/rules-shared/src/wordlists/maturelist.txt` is generated. It is the list
of words no engine will choose. Every dictionary stays as
[*Word lists*](#word-lists) gives it, so a person may play any word in it.

The stems in `maturelist-stems.txt` are the project's own judgement, drafted
against measured recall gaps in [rustrict](#rustrict) (it flags `NEGROES` but
not `NEGRO`), except one section. That section, "Sexual and vulgar base words
rustrict misses", is taken from the `en` list of LDNOOBW (List of Dirty,
Naughty, Obscene, and Otherwise Bad Words).

`denylist.txt` is empty and has no attribution to make:
[why the denylist is empty](crates/rules-shared/src/wordlists/README.md#why-the-denylist-is-empty).

### `rustrict`

- **Tool**: [`rustrict`](https://github.com/finnbear/rustrict) 0.7.38,
  pinned exactly in `crates/wordlist-tools/Cargo.toml`
- **Licence**: MIT OR Apache-2.0
- **Used as**: a dependency of `wordlist-tools`, for `generate-maturelist` only.
  It is absent from the server, the desktop client and the WebAssembly client:
  the generated list is committed as plain text and that is what ships.
- **Generated list**: 2,666 words, 0.99% of the 268,214 in `sowpods.txt` and
  `enable2k.txt`. The formula is in
  [4.3.5](docs/4.3.5-word-lists-and-dictionaries.md#generating-the-mature-list).

The version is pinned because the output is committed: a regenerated list that
silently differed would be indistinguishable from an edited one. Changing the
version follows
[4.3.5](docs/4.3.5-word-lists-and-dictionaries.md#changing-the-rustrict-version),
which records the new version and count here.

### LDNOOBW `en` list

- **Upstream**: <https://github.com/LDNOOBW/List-of-Dirty-Naughty-Obscene-and-Otherwise-Bad-Words>
  (the `en` file)
- **Licensor**: © 2012–2020 Shutterstock, Inc., per the upstream README.
- **Licence**: [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), per
  the `LICENSE` file in that repository, read 2026-11-11. The attribution is
  this entry.
- **Modified**: yes. A selection of its entries, those playable on a board, is
  written as stems into `maturelist-stems.txt`, which the generator expands to
  dictionary words.

## Rules and board

The premium-square layouts (`house_premiums()` and, for the `spicy` edition,
`spicy_premiums()` in `crates/rules-shared/src/model.rs`) are the project's own
design.

Letter values and tile distributions for the `official` (which `spicy` also
uses), `north_american` and `german` editions are the standard published sets
for those games; `spanish` follows the traditional Castilian set including its
CH/LL/RR digraph tiles. The retired `wordfeud` edition, which `model.rs` keeps
so that games created under it still resolve, takes the same kind of data.
These are functional game data rather than creative work.

Scrabble is a trademark of Hasbro in the United States and Canada and of
Mattel elsewhere. This project is not affiliated with, endorsed by or
derived from either.

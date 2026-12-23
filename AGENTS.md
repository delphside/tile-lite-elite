# Agents working in this repository

For coding agents other than Claude Code (GitHub Copilot, Codex and others that
read this file). The rules themselves are in [`CLAUDE.md`](CLAUDE.md), which
owns them; read it before changing anything. This file says only what an agent
must know to avoid breaking something on its first change.

## Before you change anything

- **Propose a change by pull request**, and never push to `main`.
- **Commit subjects start with the version stamp**, `app X.Y.Z api M.N:` and a
  space: `X.Y.Z` is the application version in `Cargo.toml`, `M.N` the API
  version in `crates/api/src/lib.rs`. CI refuses a commit without it
  ([4.3.7](docs/4.3.7-how-testing-and-release-work.md#41-check-the-commit-subject-carries-both-versions)).
- **Name the issue a commit serves** with a `Refs #N` trailer, or
  `Activity: <id>` for an activity; never `Closes #N`, because no merge closes
  an issue. Name a branch `N-short-name` for the project or work package it
  delivers.
- **Documentation has one home for each fact.** Before adding text, find where
  it already lives ([4.1.6](docs/4.1.6-document-map.md) lists every heading)
  and link to it.
- **Each numbered range covers one scope.** This application's documents are
  4.1 to 4.4 in `docs/`
  ([1.5](https://github.com/delphside/programme/blob/main/docs/1.5-writing-documents.md#each-range-covers-one-scope)).
- **A document states what is true now**, with at most a line of reason;
  history, argument and quotations go in the commit message or the issue.
  `programme/scripts/docs/doc-signals.py --list` shows lines that look like
  history.
- **`docs/4.1.6-document-map.md` is generated, so do not edit it by hand**:
  run `programme/scripts/docs/document-map.py --write` after changing a
  heading, a document's opening paragraph or a document's name, and after a
  merge of `main`, then commit the result.
- **Programme documents change by your own pull request straight to `main`**,
  never on a project branch.
  `programme/scripts/board/documents.py` classes these, among others, as
  programme documents:
  - `CLAUDE.md`, this file and `docs/README.md`
  - the roadmap, `docs/4.1.4-roadmap.md`
- **Never touch production**: never run `turpin deploy`, `turpin release` or
  `turpin rollback`, or the `scripts/deliver/deploy*.sh` and `rollback*.sh`
  scripts.

## Checking your change

These are the commands in
[4.3.7 §2](docs/4.3.7-how-testing-and-release-work.md#2-running-tests),
with the documentation check that CI's `check` job runs
([4.3.7 §3](docs/4.3.7-how-testing-and-release-work.md#3-continuous-integration)):

```bash
programme/scripts/docs/check-docs.sh                  # documentation: lint, links, placement, the map
bats scripts/tests                                    # the shell tooling
python3 -m unittest discover -s scripts -t scripts    # this repository's Python checks
cargo test --workspace                                # the application
```

## Reviewing

- **With a review brief**: the brief names what to review and holds the
  findings. It is in the programme's live checkout (`delphside/programme`,
  beside this repository or `PROGRAMME_DIR`), at:

  ```text
  applications/tile-lite-elite/3.1.7-changes/workstreams/<workstream>/<issue>-<name>/<issue>-review-brief.md
  ```

  `<issue>` is the project's issue number (its parent's, for a work package).
  Write the findings into the brief, in a pull request to `delphside/programme`
  that changes that file and no other.
- **Without a brief**: report the findings in the conversation, each with the
  file and the rule it breaks, from `CLAUDE.md` or the programme document it
  cites.

Change nothing else: the owner and Claude decide what to apply. The
`programme/` submodule here is a pinned, read-only copy.

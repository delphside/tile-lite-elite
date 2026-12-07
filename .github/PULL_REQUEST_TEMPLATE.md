<!-- markdownlint-disable-file MD041 -->
<!--
The rules for the body are in *Changes* in
[the programme's `CLAUDE.md`](https://github.com/delphside/programme/blob/main/CLAUDE.md#changes).
Who reviews, and when Claude merges, is
[1.2 §2.2](https://github.com/delphside/programme/blob/main/docs/1.2-change-lifecycle.md#22-when-to-branch-and-what-pre-approved-means).

The `Refs #N` line:

- for a project or work package, replace `N` with its number;
- for a change that serves an activity, replace the line with
  `Activity: <id>`, and add `Initiative: <id>` on a line of its own where
  there is one.

Never write `Closes #N`: no merge closes an issue.

The `Claims:` line names the files this pull request expects to change, in
the form
[1.2](https://github.com/delphside/programme/blob/main/docs/1.2-change-lifecycle.md#naming-the-files-a-change-will-touch)
gives, so that another thread's `board-overlap.py` lists it before that thread
edits one; keep it current.

*Review* says whether the owner's review is owed:

- owed: add him as reviewer at creation and ask for the review in the chat;
  keep the boxes;
- not owed: replace everything under *Review*, *Any other comments* included,
  with a first line `No review owed:` and the reason.

*Review rounds* is the review record, in the form
[1.1](https://github.com/delphside/programme/blob/main/docs/1.1-programme-tooling.md#the-review-record)
gives:

- keep `None owed:` where 1.1's *what owes none* row covers the change and no
  rounds ran;
- where one review covers two pull requests and the other holds the record,
  replace it with `Recorded on <owner>/<repo>#<N>`;
- otherwise replace it with the record.

The board tooling reads the `##` headings, the `No review owed`, `None owed` and
`Recorded on` openings and the `Claims:` line, so keep them as written
([1.6](https://github.com/delphside/programme/blob/main/docs/1.6-github-project-board.md#what-the-tooling-reads-and-would-break-on)
says what reads each).
-->

Refs #N

Claims:

## What is being requested

<!--
Which part of the project's scope this delivers, or the scope of the activity
where there is no project. Named against it, so a reviewer can tell what is now
done from what is still owed.
-->

## What is deliberately left out

<!--
Scope this pull request does not carry, and why: a later delivery, a
dependency not ready or a decision still open. Where nothing is left out, write
*Nothing*; a blank heading is not an answer.
-->

## Review

**Write anything you want changed underneath its item**, as an indented `>` note, and tick what is settled.

- [ ] **owner** — the change does what the issue or activity asks
  >
- [ ] **owner** — what is left out is deliberate, and named in *What is deliberately left out*
  >

### Any other comments

Anything outside the items, such as approval of the whole, or what nobody
thought to ask about.

>

## Review rounds

None owed:

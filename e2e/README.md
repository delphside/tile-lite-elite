# End-to-end UI tests (Playwright)

Browser tests that drive the real (Wasm) web client. Most run against a running
backend, so they catch client and server contract breaks, which the Rust tests
miss; the `stub-*` specs run against [a scripted one](#the-stub-server). The
suite is a Node project outside the cargo workspace.

## Layout

What each file holds:

| File | Holds |
| --- | --- |
| [`playwright.config.ts`](playwright.config.ts) | Chromium, `baseURL`, the projects ([*Running*](#running)), the rehearsal access cookie, starting the stub server |
| [`global-setup.ts`](global-setup.ts) | the run ID ([*Test data and cleanup*](#test-data-and-cleanup)) |
| [`global-teardown.ts`](global-teardown.ts) | best-effort call to [`scripts/develop/e2e-clean.sh`](../scripts/develop/e2e-clean.sh) for this run's accounts |
| [`naming.ts`](naming.ts) | the one definition of a test account's name |
| [`tests/helpers.ts`](tests/helpers.ts) | auth flows (register, log in, log out), `startTwoPlayerGame`, the rows that add a seat (`addSeat`, `inviteByName`) and the naming helpers |
| [`tests/smoke.spec.ts`](tests/smoke.spec.ts) | registering, logging in and out, staying logged in, a password change, a bot game's board, unread chat, the invite-by-name dropdown, cache headers (Caddy targets only) and layout at phone widths |
| [`tests/ui-state.spec.ts`](tests/ui-state.spec.ts) | the panes follow the selected game, including after **Remove Game** and **Log out** |
| [`tests/live.spec.ts`](tests/live.spec.ts) | an accepted invitation is pushed to the inviter, and a change of terms and a call-off to the other player |
| [`tests/add-seat.spec.ts`](tests/add-seat.spec.ts) | the add-seat form on a waiting game adds a seat without reloading the page |
| [`tests/client-version.spec.ts`](tests/client-version.spec.ts) | the top bar's client and, on a dev build or with a version under test, server versions; a signed-out tab that becomes visible reloading onto a new bundle |
| [`tests/bundle.spec.ts`](tests/bundle.spec.ts) | an idle tab notices a new bundle after a deploy |
| [`tests/stub.ts`](tests/stub.ts) | what a test says to the stub server, and helpers that read the board ([*The stub server*](#the-stub-server)) |
| [`tests/stub-play.spec.ts`](tests/stub-play.spec.ts) | the board, the rack and playback when states arrive late, together, twice or not at all; what the page says and keeps when the server refuses, is away or is busy; and a change of account |
| [`tests/stub-seats.spec.ts`](tests/stub-seats.spec.ts) | setting up a new game, seats, invitation links, open seats, chat after the end, the brand mark and a deleted game |
| [`tests/naming.spec.ts`](tests/naming.spec.ts) | the account-name format, with no browser or server |

## Running

The suite runs against an environment that is already up. For a local run,
start the server (`:3000`) and the web client (`:8080`) first
([4.3.2](../docs/4.3.2-development.md#quick-start-scripts)).
[The stub server](#the-stub-server) also needs port `3100` free and the Rust
toolchain. CI runs the suite against the preview stack
([4.3.7](../docs/4.3.7-how-testing-and-release-work.md#3-continuous-integration)).

```bash
cd e2e
npm install                       # first time only; a cloud session's setup runs it
npx playwright install chromium   # first time only; downloads the browser
npm test                          # the suite against http://localhost:8080
PLAYWRIGHT_BASE_URL=http://localhost:8081 npm test   # against preview
npm run test:headed               # watch it in a browser window
npm run report                    # open the last HTML report
```

The variables it reads:

| Variable | Effect |
| --- | --- |
| `PLAYWRIGHT_BASE_URL` | the environment to test, default `http://localhost:8080` |
| `PLAYWRIGHT_CHROMIUM_EXECUTABLE` | a browser binary to use in place of Playwright's own; set in a cloud session ([4.3.1](../docs/4.3.1-setup.md)) |
| `REHEARSAL_ACCESS_KEY` | rehearsal's access key; when the URL names rehearsal or its IP and this is unset, `playwright.config.ts` runs `scripts/deliver/rehearsal-key.sh` |
| `EXPECT_DEPLOY` | set to `1` to run `bundle.spec.ts`, which skips without it |
| `E2E_RUN_ID` | the run ID to use; `global-setup.ts` keeps one already set, so every worker shares it |
| `E2E_PREFIX` | the prefix `e2e-clean.sh` deletes by hand, for example `T-e2e-<run>-` |
| `E2E_TARGET` | the environment `e2e-clean.sh` cleans, else `PLAYWRIGHT_BASE_URL`, else local |

`client-version.spec.ts` works out which build it has met from `/version.txt`
([4.4.1](../docs/4.4.1-configuration.md#how-a-tab-learns-there-is-a-new-build)
says when an image has one):

| case | runs on | skips on |
| --- | --- | --- |
| the top bar with a version under test | both | neither |
| the dev top bar | the local web client (`dx serve`), which has none | a stamped image |
| the release top bar, and the three becoming-visible cases | a stamped image | the local web client |

An image built by hand without `TILE_LITE_ELITE_BUILD_ID` has no
`/version.txt`, so the spec takes it for the local web client and the dev case
fails; the `build` hook and both deploy scripts set the id.

Every run:

- **Projects**: every spec runs in two, because layout regressions show only at
  phone width:

  | Specs | Desktop Chrome | Pixel 5 |
  | --- | --- | --- |
  | `stub-*` | `stub` | `stub-mobile` |
  | the others | `chromium` | `mobile` |

  - A test that builds its own browser contexts runs in `chromium` only.
  - The rack-width tests, which set their own viewport, run in `mobile` only.
- **Workers and retries**: one worker and two retries in CI; Playwright's
  default worker count and no retries locally.

To run `bundle.spec.ts`:

1. Start the run against rehearsal, whose URL is `REHEARSAL_URL`'s default in
   [4.4.1](../docs/4.4.1-configuration.md#environment-variables):

   ```bash
   EXPECT_DEPLOY=1 PLAYWRIGHT_BASE_URL=<rehearsal URL> npx playwright test tests/bundle.spec.ts
   ```

2. In a second shell, deploy a commit other than the one rehearsal runs:
   `turpin deploy rehearsal SHA`
   ([4.3.3 §1.5.1](../docs/4.3.3-testing-ci-and-release.md#151-test-deployment-on-rehearsal)).
   The spec polls `/version.txt` for up to 20 minutes for it to change.

## The stub server

The `stub-*` specs run the client against
[`crates/stub-server`](../crates/stub-server/src/main.rs), which sends the
game states a test scripts, when the test says. They need:

- the web client on `:8080`
  ([`services.sh start`](../docs/4.3.2-development.md#quick-start-scripts)
  starts it, with a server these specs do not use);
- the Rust toolchain, as Playwright compiles the stub;
- port `3100` free.

Playwright starts the stub at the beginning of every run against an `http`
address, whichever specs it runs, and stops it at the end. Against an `https`
address, such as rehearsal's, the `stub` and `stub-mobile` projects do not run,
as the stub has no certificate for the name.

```bash
cd e2e
npx playwright test --project=stub                         # desktop
npx playwright test --project=stub-mobile -g "a reconnect" # one test, phone
```

How it works:

- **The address is the client's own.** The client keeps the server address it
  was built with, and `--host-resolver-rules` tells Chromium that the address
  is the stub's. Where one host serves both the client and the API, the stub
  fetches the client's files from it.
- **Each test has its own *world***: the accounts, games and links it scripts.
  The world's name begins every sign-in name, game ID and link ID, so tests run
  side by side against one stub.

To script a scenario, using what [`tests/stub.ts`](tests/stub.ts) offers:

1. Name the file `tests/stub-<subject>.spec.ts`: a file of any other name runs
   against the real server. Import `test` from `./stub`, which gives each test a
   `stub` of its own.
2. Put the game as it stands. Putting it again with the move added to `moves`
   and a higher `version` is a move arriving.
3. Sign in one of its players.
4. Before each message the page is to send, say how it is answered. For a
   message to a game, only `on` is needed; without `then` or `refuse` the
   message is accepted and the game stays as it is:

   | Field | Holds |
   | --- | --- |
   | `on` | the message's `kind`; `create` for a new game, which always needs `then` or `refuse`; or `accept` or `decline` for the answer to a link |
   | `then` | the game as the message leaves it, which everybody watching is sent |
   | `unlist` | `true` to take the game off the games list, as `hide` and `call_off` do |
   | `refuse` | in place of `then`, an error's `status`, `reason` and `detail` |
   | `hold` | `true` to keep the answer back until `stub.release` names the same `on` |

5. Check the page, and what it sent.

The five steps in one test:

```ts
import { expect } from '@playwright/test';
import { Game, PLAYED, stage, test } from './stub';

test('a word is played', async ({ page, stub }) => {
  const game: Game = {
    id: 'a',
    status: 'active',
    creator: 'alice',
    current_seat: 0,
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'CAT' },
      { id: 2, state: 'playing', player: 'bob', rack: 'E' },
    ],
  };
  await stub.put(game);
  await stub.signIn(page, 'alice');
  await stage(page, 7, 7, 'CAT');
  await stub.answer({
    on: 'place',
    then: {
      ...game,
      version: 2,
      current_seat: 1,
      seats: [{ ...game.seats[0], rack: '' }, game.seats[1]],
      moves: [{ seat: 0, kind: 'place', word: 'CAT', x: 7, y: 7, score: 10 }],
    },
  });
  await page.getByRole('button', { name: 'Play', exact: true }).click();
  await expect(page.locator(PLAYED)).toHaveCount(3);
  expect(await stub.said()).toEqual(['place']);
});
```

What the stub answers without a script:

| Request | Answer |
| --- | --- |
| registering, signing in and out, and checking a session | any name, as itself |
| the games list, a game's state, a link's preview, the open seats, a rating history | what the test has put there |
| a search for a player | the names given with `stub.name` |
| the bots there are | Greedy and Steady |
| the dictionary | `DICTIONARY` in `main.rs`: a few words, and any other is marked illegal |

A test fails on what it did not foresee:

| The failure says | Meaning |
| --- | --- |
| *requests the script did not foresee* | a page sent a message, asked for a new game or answered a link with no answer waiting, or a signed-in page asked for something the stub has no route for. The run's output has it too, on a line containing `stub-server:` |
| *answers scripted and never asked for* | the page did not send something the test was ready for |

`stub.log()` holds every message sent, whole. `--trace on` records the page for
[the trace viewer](https://playwright.dev/docs/trace-viewer).

## Test data and cleanup

Every account a test creates is named `T-e2e-<run>-<base>-<rand>`, so an
account's name says which run made it and what the test called it. Its parts:

| Part | Meaning |
| --- | --- |
| `T-` | a test account, by convention: a player can take a name of this shape |
| `e2e` | the suite |
| `<run>` | the *run ID*, one value for the whole run: a base36 timestamp and two random characters, timestamp first, so sorting names sorts the runs |
| `<base>` | the account within the run, as the test named it: at most eight characters, so the whole name fits `DISPLAY_NAME_MAX_GRAPHEMES` ([4.4.1](../docs/4.4.1-configuration.md#product-settings-held-in-code)) |
| `<rand>` | four random characters, because a desktop and a phone project run the same specs and `display_name` is unique |

**The name gives three prefixes**, and
[`clean-test-accounts.sh`](../scripts/deliver/clean-test-accounts.sh)
`--prefix` takes any of them:

| Prefix | Matches |
| --- | --- |
| `T-` | every account named `T-…` in the target, a player's included |
| `T-e2e-` | this suite's accounts, from every run |
| `T-e2e-<run>-` | one run's accounts |

- **The teardown deletes only its own run**, so a parallel run's accounts are
  safe.
- **A run by hand** of `e2e-clean.sh` (or `npm run clean`):
  - by default deletes every account matching `T-e2e-`, the whole suite's,
    whoever made it;
  - takes another prefix from `E2E_PREFIX`;
  - cleans `E2E_TARGET`, else `PLAYWRIGHT_BASE_URL`, else local.
- **Where the cleanup acts** depends on the target:

  | Target | Cleaned by | What it does |
  | --- | --- | --- |
  | local: `local`, `dev`, or `localhost` or `127.0.0.1` on `:8080` or `:3000` | `e2e-clean.sh`, editing the database file directly | deletes every matching account (SQL `LIKE`, so case-insensitive) and every game a matching account took part in, even one with a real player in it; prints `skipping` and exits 0 when `sqlite3` is missing |
  | any other | `clean-test-accounts.sh` | refuses production and a target it cannot identify; otherwise deletes each game whose human seats all match the prefix, signs each account out and deletes it, and reports an account that still holds a game it cannot remove |

- **A failed cleanup warns and does not fail the suite**, so a green run can
  leave accounts behind; read the `CLEANUP FAILED` line.

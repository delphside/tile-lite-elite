import { expect, Page, test as base } from '@playwright/test';
import { authTab, TEST_PASSWORD } from './helpers';

/// The test's side of `crates/stub-server`: what it may say to the stub, in
/// the stub's own words (`script.rs` and `Step` in `main.rs` define them, and
/// the stub refuses a word it does not know).

export type SeatState =
  | 'by_name'
  | 'by_email'
  | 'open'
  | 'claimed'
  | 'declined'
  | 'withdrawn'
  | 'playing'
  | 'departed';

export type Seat = {
  id: number;
  state: SeatState;
  player?: string;
  address?: string;
  rack?: string;
};

export type Move = {
  seat: number;
  kind: 'place' | 'pass' | 'exchange' | 'resign' | 'rack_adjustment';
  /// The whole word, letters already on the board included.
  word?: string;
  x?: number;
  y?: number;
  down?: boolean;
  score?: number;
};

export type Game = {
  id: string;
  variant?: string;
  status: 'waiting' | 'active' | 'finished' | 'aborted';
  version?: number;
  creator: string;
  current_seat?: number;
  winner_seat?: number;
  final_bonus?: [number, number];
  bag?: number;
  move_time_limit_seconds?: number;
  seats: Seat[];
  moves?: Move[];
  /// What players said, and the game's own entries for a change of terms.
  messages?: (
    | { player: string; body: string }
    | { edition: string }
    | { move_time_limit_seconds: number }
  )[];
};

type Answer = {
  /// The message's `kind`, `create` for a new game, or `accept` or `decline`
  /// for an invitation's link.
  on: string;
  hold?: boolean;
  refuse?: { status: number; reason: string; detail: string };
  then?: Game;
  unlist?: boolean;
};

type Log = {
  messages: {
    player: string | null;
    game?: string;
    accept?: string;
    decline?: string;
    create?: Record<string, unknown>;
    message?: Record<string, unknown>;
  }[];
  unexpected: string[];
  unused: string[];
  sockets: number;
};

export const STUB_URL = 'http://127.0.0.1:3100';

/// One test's part of the stub. Accounts, games and links are named without
/// it here, and the stub puts it in front of every id it sends.
export class Stub {
  constructor(readonly world: string) {}

  private async tell(step: Record<string, unknown>) {
    const answer = await fetch(`${STUB_URL}/stub/${this.world}`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(step),
    });
    if (!answer.ok) throw new Error(`the stub refused ${step.do}: ${await answer.text()}`);
  }

  /// The game is now this, and everybody watching is sent it.
  put = (game: Game) => this.tell({ do: 'put', game });
  /// Sends a state without its being the game's own.
  frame = (game: Game) => this.tell({ do: 'frame', game });
  /// Scripts the answer to the next message of a kind.
  answer = (answer: Answer) => this.tell({ do: 'answer', answer });
  /// Lets a held answer go.
  release = (on: string) => this.tell({ do: 'release', on });
  close = (game: string, code: number) => this.tell({ do: 'close', game, code });
  down = (is_down: boolean) => this.tell({ do: 'down', is_down });
  busyLists = (is_busy: boolean) => this.tell({ do: 'busy_lists', is_busy });
  remove = (game: string) => this.tell({ do: 'remove', game });
  openSeats = (seats: Record<string, unknown>[]) => this.tell({ do: 'open_seats', seats });
  link = (link: Record<string, unknown>) => this.tell({ do: 'link', link });
  /// What a game did to one player's rating.
  rating = (rating: { player: string; game: string; before: number; after: number }) =>
    this.tell({ do: 'rating', rating });
  name = (player: string, name: string) => this.tell({ do: 'name', player, name });

  async log(): Promise<Log> {
    return (await fetch(`${STUB_URL}/stub/${this.world}`)).json();
  }

  /// Every message sent so far, as its kind, or `create`, or `accept` or
  /// `decline` and the link.
  async said(): Promise<string[]> {
    return (await this.log()).messages.map(({ accept, decline, create, message }) => {
      if (create) return 'create';
      if (accept) return `accept ${accept}`;
      if (decline) return `decline ${decline}`;
      return String(message?.kind);
    });
  }

  async signIn(page: Page, player: string) {
    await page.goto('/');
    await this.signInHere(page, player);
  }

  /// Signs in on the page as it stands, which may have an invitation to show
  /// as soon as that is done.
  async signInHere(page: Page, player: string) {
    await authTab(page, 'Log in').click();
    const form = page.locator('form.auth-form');
    await form.getByPlaceholder('User ID').fill(`${this.world}.${player}`);
    await form.getByPlaceholder('Password', { exact: true }).fill(TEST_PASSWORD);
    await form.getByRole('button', { name: 'Log in', exact: true }).click();
    await expect(page.getByRole('button', { name: 'Log out' })).toBeVisible();
    await expect(form).toHaveCount(0);
  }

  followLink = (page: Page, link: string) => page.goto(`/invite?id=${this.world}.${link}`);
}

/// A test with its own part of the stub, which fails on a request nobody
/// scripted and on an answer nobody asked for.
export const test = base.extend<{ stub: Stub }>({
  stub: async ({}, use, info) => {
    const world = `w${info.workerIndex}x${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`;
    const stub = new Stub(world);
    await use(stub);
    const { unexpected, unused } = await stub.log();
    expect(unexpected, 'requests the script did not foresee').toEqual([]);
    expect(unused, 'answers scripted and never asked for').toEqual([]);
  },
});

// ----- the board ---------------------------------------------------------------

export const PLAYED = '.board-cell-filled';
export const STAGED = '.board-cell-staged';
export const JUST_PLAYED = '.board-cell-last-move';

export const square = (page: Page, x: number, y: number) =>
  page.locator('.board-cell').nth(y * 15 + x);

/// Stages letters from one square on, as a player types them.
export async function stage(page: Page, x: number, y: number, letters: string) {
  await square(page, x, y).click();
  for (const letter of letters) await page.keyboard.press(letter);
}

/// The rack's letters as drawn, a staged one included.
export async function rack(page: Page): Promise<string> {
  return (await page.locator('.rack-tile .tile-letter').allTextContents()).join('');
}

/// Records every different picture of the board from now on: what is played,
/// what is marked as just played, how many tiles the rack shows, whether a
/// tile may be staged, and the scores. A playback is over in a second or two,
/// so asking from here would miss some of it.
export async function record(page: Page) {
  await page.evaluate(() => {
    const seen: unknown[] = [];
    const at: number[] = [];
    Object.assign(window, { __drawn: seen, __drawnAt: at });
    const look = () => {
      const count = (selector: string) => document.querySelectorAll(selector).length;
      const now = {
        played: count('.board-cell-filled'),
        marked: count('.board-cell-last-move'),
        rack: count('.rack-tile'),
        canStage: count('.board-cell-clickable') > 0,
        scores: [...document.querySelectorAll('.rack-score-value')]
          .map((score) => score.textContent)
          .join(' '),
      };
      if (JSON.stringify(now) === JSON.stringify(seen.at(-1))) return;
      seen.push(now);
      at.push(performance.now());
    };
    look();
    new MutationObserver(look).observe(document.body, {
      subtree: true,
      childList: true,
      attributes: true,
      characterData: true,
    });
  });
}

export async function drawn(page: Page) {
  return page.evaluate(
    () =>
      (window as any).__drawn as {
        played: number;
        marked: number;
        rack: number;
        canStage: boolean;
        scores: string;
      }[],
  );
}

/// How long each recorded picture but the last was on the screen, in
/// milliseconds.
export async function holds(page: Page): Promise<number[]> {
  const at = await page.evaluate(() => (window as any).__drawnAt as number[]);
  return at.slice(1).map((time, i) => time - at[i]);
}

/// The server's own answer when it is up and cannot do a thing now, for a
/// request the stub has no step for.
export const BUSY = {
  status: 503,
  headers: { 'access-control-allow-origin': '*', 'retry-after': '1' },
  json: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
};

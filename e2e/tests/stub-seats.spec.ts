import { expect, Page } from '@playwright/test';
import { addButton, addRow, addSeat, authTab, logOut, typedIn } from './helpers';
import { BUSY, Game, PLAYED, STUB_URL, Seat, Stub, test } from './stub';

/// Seats, invitations and the games list against a scripted server (#71 WP B),
/// where the answer depends on who else has been there first. The rules are
/// docs/4.1.0's GAME and INV rules and 71-07's.

const button = (page: Page, name: string) => page.getByRole('button', { name, exact: true });
const row = (page: Page, name: string) => page.locator('.player-table tbody tr', { hasText: name });

/// Alice's game, waiting for a second player.
function waiting(over: Partial<Game> = {}): Game {
  return {
    id: 'a',
    status: 'waiting',
    creator: 'alice',
    seats: [{ id: 1, state: 'claimed', player: 'alice' }],
    ...over,
  };
}

test('a creator fills and replaces seats one by one, then starts', async ({ page, stub }) => {
  await stub.name('bob', 'Bob');
  const start = waiting();
  const [own] = start.seats;
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(row(page, 'Alice')).toBeVisible();

  const named: Game = {
    ...start,
    version: 2,
    seats: [own, { id: 2, state: 'by_name', player: 'bob' }],
  };
  await stub.answer({ on: 'seat_added', then: named });
  await typedIn(page, 'named').pressSequentially('Bob');
  await page.locator('.name-autocomplete-item', { hasText: 'Bob' }).click();
  await addButton(page, 'named').click();
  await expect(row(page, 'Bob')).toContainText('Invited');
  await expect(button(page, 'Start Game')).toBeDisabled();

  const address = 'friend@example.test';
  const emailed: Game = {
    ...named,
    version: 3,
    seats: [...named.seats, { id: 3, state: 'by_email', player: 'carol', address }],
  };
  await stub.answer({ on: 'seat_added', then: emailed });
  await addSeat(page, 'email', address);
  // The creator is told where it went, never whose account that is.
  await expect(row(page, address)).toContainText('Invited');
  await expect(row(page, 'Carol')).toHaveCount(0);

  const [, , third] = emailed.seats;
  const declined: Game = {
    ...emailed,
    version: 4,
    seats: [own, { id: 2, state: 'declined', player: 'bob' }, third],
  };
  await stub.put(declined);
  await expect(row(page, 'Bob')).toContainText('Declined');
  await expect(button(page, 'Start Game')).toBeDisabled();

  const opened: Game = {
    ...declined,
    version: 5,
    seats: [...declined.seats, { id: 4, state: 'open' }],
  };
  await stub.answer({ on: 'seat_added', then: opened });
  await addSeat(page, 'open');
  await expect(page.locator('.player-table tbody tr')).toHaveCount(4);

  const carolIn: Game = {
    ...opened,
    version: 6,
    seats: [...opened.seats.slice(0, 2), { ...third, state: 'claimed' }, opened.seats[3]],
  };
  await stub.put(carolIn);
  await expect(button(page, 'Start Game')).toBeDisabled();
  const full: Game = {
    ...carolIn,
    version: 7,
    seats: [...carolIn.seats.slice(0, 3), { id: 4, state: 'claimed', player: 'dan' }],
  };
  await stub.put(full);
  await expect(button(page, 'Start Game')).toBeEnabled();

  await stub.answer({
    on: 'start',
    then: {
      ...full,
      status: 'active',
      version: 8,
      seats: [
        { ...own, state: 'playing', rack: 'CATS' },
        { id: 3, state: 'playing', player: 'carol', rack: 'EEEE' },
        { id: 4, state: 'playing', player: 'dan', rack: 'EEEE' },
      ],
    },
  });
  await button(page, 'Start Game').click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(page.locator('.player-table tbody tr')).toHaveCount(3);
  await expect(row(page, 'Bob')).toHaveCount(0);
  const added = (await stub.log()).messages.map(({ message }) => message);
  expect(added).toEqual([
    { kind: 'seat_added', seat: { kind: 'by_name', display_name: 'Bob' } },
    { kind: 'seat_added', seat: { kind: 'by_email', email: address } },
    { kind: 'seat_added', seat: { kind: 'open' } },
    { kind: 'start' },
  ]);
});

/// Alice's game with a seat whose invitation was emailed.
const ADDRESS = 'somebody@example.test';
const emailed = (): Game =>
  waiting({
    seats: [
      { id: 1, state: 'claimed', player: 'alice' },
      { id: 2, state: 'by_email', address: ADDRESS },
    ],
  });
const accepted = (player: string): Game =>
  waiting({
    version: 2,
    seats: [
      { id: 1, state: 'claimed', player: 'alice' },
      { id: 2, state: 'claimed', player },
    ],
  });
const LINK = { id: 'link', inviter: 'alice', game: 'a', seat: 2 };
const card = (page: Page) => page.locator('.modal-card', { has: page.locator('.modal-title') });

const loginForm = (page: Page) => page.locator('form.auth-form');
const CLOSE = 'Close the invitation';

test('a used link says so at once, and opens for the account that accepted it', async ({
  page,
  stub,
}) => {
  await stub.put(accepted('bob'));
  await stub.link(LINK);
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('This invitation from Alice is no longer available');
  await expect(card(page)).not.toContainText('Bob');
  await expect(card(page)).not.toContainText(ADDRESS);
  await expect(loginForm(page)).toHaveCount(0);
  await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);

  await button(page, 'Log in').click();
  await stub.signInHere(page, 'bob');
  await expect(card(page)).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
  expect(new URL(page.url()).search).toBe('');

  await logOut(page);
  await stub.signInHere(page, 'carol');
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('This invitation from Alice is no longer available');
  await expect(card(page)).not.toContainText('Bob');
  await expect(button(page, 'Log in')).toHaveCount(0);
  await button(page, 'Close').click();
  await expect(card(page)).toHaveCount(0);
  expect(await stub.said()).toEqual([]);
});

for (const { status, why } of [
  { status: 'aborted', why: "Alice's game has been called off." },
  { status: 'active', why: "Alice's game has already started." },
] as const) {
  test(`a link to a game that is ${status} says so`, async ({ page, stub }) => {
    await stub.put({ ...emailed(), status });
    await stub.link(LINK);
    await stub.followLink(page, 'link');
    await expect(card(page)).toContainText(why);
    await expect(card(page)).not.toContainText(ADDRESS);
    await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);
    await expect(loginForm(page)).toHaveCount(0);
    await button(page, 'Close').click();
    await expect(loginForm(page)).toBeVisible();
  });
}

test('a link opens the game for the account that accepted it, once started', async ({
  page,
  stub,
}) => {
  const [alice, bob] = accepted('bob').seats;
  await stub.put({
    ...accepted('bob'),
    status: 'active',
    seats: [
      { ...alice, state: 'playing', rack: 'EEEE' },
      { ...bob, state: 'playing', rack: 'CATS' },
    ],
  });
  await stub.link(LINK);
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText("Alice's game has already started.");
  await button(page, 'Log in').click();
  await stub.signInHere(page, 'bob');
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(card(page)).toHaveCount(0);
});

test('a link opens its game, and not the latest, for the player who accepted it', async ({
  page,
  stub,
}) => {
  const latest = waiting({ id: 'b', creator: 'carol' });
  latest.seats = [
    { id: 1, state: 'claimed', player: 'carol' },
    { id: 2, state: 'claimed', player: 'bob' },
  ];
  // The list's first game is the latest, which signing in opens.
  await stub.put(latest);
  await stub.put(accepted('bob'));
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await expect(row(page, 'Carol')).toBeVisible();
  await stub.followLink(page, 'link');
  await expect(row(page, 'Alice')).toBeVisible();
  await expect(card(page)).toHaveCount(0);
  expect(new URL(page.url()).search).toBe('');
  await expect(row(page, 'Carol')).toHaveCount(0);
  expect(await stub.said()).toEqual([]);
});

test('a link whose accept is taken but not answered can be accepted again', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await stub.answer({ on: 'accept', then: accepted('bob') });
  await page.route(
    /\/accept$/,
    async (route) => {
      // Only the browser takes the server's address for the stub's.
      const { pathname } = new URL(route.request().url());
      const taken = await route.fetch({ url: `${STUB_URL}${pathname}` });
      expect(taken.status()).toBe(200);
      await route.abort();
    },
    { times: 1 },
  );
  await button(page, 'Accept as Bob').click();
  await expect(card(page).locator('.error-banner')).toBeVisible();

  // The server says the same again to whoever holds the seat.
  await stub.answer({ on: 'accept', then: accepted('bob') });
  await button(page, 'Accept as Bob').click();
  await expect(card(page)).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
  const said = { player: 'bob', accept: 'link' };
  expect((await stub.log()).messages).toEqual([said, said]);
});

for (const player of ['bob', undefined]) {
  const as = player ? 'signed in' : 'on signing in';

  test(`a link whose accept fails ${as} can be accepted again`, async ({ page, stub }) => {
    await stub.put(emailed());
    await stub.link(LINK);
    if (player) await stub.signIn(page, player);
    await stub.followLink(page, 'link');
    await stub.answer({
      on: 'accept',
      refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
    });
    if (player) {
      await button(page, 'Accept as Bob').click();
    } else {
      await button(page, 'Accept').click();
      await stub.signInHere(page, 'bob');
    }
    await expect(card(page).locator('.error-banner')).toContainText('The server is busy');

    await stub.answer({ on: 'accept', then: accepted('bob') });
    await button(page, 'Accept as Bob').click();
    await expect(card(page)).toHaveCount(0);
    await expect(row(page, 'Bob')).toContainText('(you)');
    const said = { player: 'bob', accept: 'link' };
    expect((await stub.log()).messages).toEqual([said, said]);
  });
}

test('a link read while the server is away, then busy, is read again', async ({
  page,
  stub,
}) => {
  await stub.put(
    waiting({
      seats: [
        { id: 1, state: 'claimed', player: 'alice' },
        { id: 2, state: 'by_email', address: 'x@example.test' },
      ],
    }),
  );
  await stub.link({ id: 'link', inviter: 'alice', game: 'a', seat: 2 });
  let server: 'away' | 'busy' | 'back' = 'away';
  await page.route(/\/invitations\/[^/]*\/preview$|\/health$/, (route) => {
    if (server === 'away') return route.abort();
    const is_preview = route.request().url().endsWith('/preview');
    return server === 'busy' && is_preview ? route.fulfill(BUSY) : route.continue();
  });
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('Game invitation');
  await expect(page.locator('body')).not.toContainText('Alice invited');
  server = 'busy';
  await expect(page.locator('body')).toContainText('The server is busy', { timeout: 15_000 });
  server = 'back';
  await expect(page.locator('body')).toContainText('Alice invited x@example.test to play');
});

test('a link that names no invitation says so', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.followLink(page, 'nothing');
  await expect(card(page)).toContainText('There is no such invitation.');
  await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);
  await button(page, 'Close').click();
  await expect(loginForm(page)).toBeVisible();
});

test('a link is read once, however long the server takes to say it is up', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  let answer = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  await page.route(/\/health$/, async (route) => {
    await held;
    await route.continue();
  });
  let reads = 0;
  page.on('request', (request) => {
    if (request.url().endsWith('/preview') && request.method() === 'GET') reads += 1;
  });
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept')).toBeVisible();
  const healthy = page.waitForResponse(/\/health$/);
  answer();
  await (await healthy).finished();
  await page.waitForTimeout(500);
  expect(reads).toBe(1);
});

test('one page reads a waiting link at a time', async ({ page, stub }) => {
  await stub.put(
    waiting({
      seats: [
        { id: 1, state: 'claimed', player: 'alice' },
        { id: 2, state: 'by_email', address: 'x@example.test' },
      ],
    }),
  );
  await stub.link({ id: 'link', inviter: 'alice', game: 'a', seat: 2 });
  let reads = 0;
  const wait = { ...BUSY, headers: { ...BUSY.headers, 'retry-after': '3' } };
  await page.route(/\/preview$/, (route) => {
    reads += 1;
    return route.fulfill(wait);
  });
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('The server is busy');
  await button(page, 'Close').click();
  await expect(card(page)).not.toContainText('Game invitation');
  const before = reads;
  await page.waitForTimeout(4000);
  expect(reads).toBe(before);
});

test('a Start refused late is not shown over another game', async ({ page, stub }) => {
  const seats = [
    { id: 1, state: 'claimed' as const, player: 'alice' },
    { id: 2, state: 'claimed' as const, player: 'bob' },
  ];
  await stub.put(waiting({ seats }));
  await stub.put(waiting({ id: 'b', seats: [seats[0], { ...seats[1], player: 'carol' }] }));
  await stub.signIn(page, 'alice');
  const game = (name: string) => page.locator('.game-row', { hasText: name });
  await game('Bob').click();
  await expect(row(page, 'Bob')).toBeVisible();
  await stub.answer({
    on: 'start',
    hold: true,
    refuse: { status: 400, reason: 'MOVE_REFUSED', detail: 'Not today.' },
  });
  await button(page, 'Start Game').click();
  await expect.poll(() => stub.said()).toEqual(['start']);
  await game('Carol').click();
  await expect(row(page, 'Carol')).toBeVisible();
  const refused = page.waitForResponse((response) => response.url().endsWith('.a/messages'));
  await stub.release('start');
  await (await refused).finished();
  await page.waitForTimeout(500);
  await expect(page.locator('body')).not.toContainText('Not today.');
});

test('an answer that comes after signing out opens nothing', async ({ page, stub }) => {
  await stub.openSeats([{ game: 'a', seat: 2, creator: 'alice', seats_filled: 1, seats_total: 2 }]);
  await stub.signIn(page, 'bob');
  await stub.answer({
    on: 'invitation_accepted',
    hold: true,
    then: { ...accepted('bob'), messages: [{ player: 'alice', body: 'for Bob' }] },
  });
  await page.locator('.open-seat').getByRole('button').click();
  await expect.poll(() => stub.said()).toEqual(['invitation_accepted']);
  await logOut(page);
  const answered = page.waitForResponse((answer) => answer.url().endsWith('/messages'));
  await stub.release('invitation_accepted');
  await (await answered).finished();
  // Long enough for the client to have drawn the game, had it taken it.
  await page.waitForTimeout(500);
  await expect(page.locator('body')).not.toContainText('Waiting');
  await expect(page.locator('body')).not.toContainText('for Bob');
  await stub.openSeats([]);
  await stub.signInHere(page, 'carol');
  await expect(page.locator('body')).toContainText('No games yet');
  await expect(page.locator('body')).not.toContainText('for Bob');
  await expect(page.locator('.player-table')).toHaveCount(0);
});

test('an invitation turned down closes its game without a complaint', async ({ page, stub }) => {
  const asked = waiting({
    seats: [
      { id: 1, state: 'claimed', player: 'alice' },
      { id: 2, state: 'by_name', player: 'bob' },
    ],
  });
  await stub.put(asked);
  await stub.signIn(page, 'bob');
  await expect(row(page, 'Bob')).toBeVisible();
  await stub.answer({
    on: 'invitation_declined',
    then: {
      ...asked,
      version: 2,
      seats: [asked.seats[0], { id: 2, state: 'declined', player: 'bob' }],
    },
  });
  await page.locator('.player-table').getByRole('button', { name: 'Decline' }).click();
  await expect(page.locator('.player-table')).toHaveCount(0);
  await expect(page.locator('.status-strip')).not.toContainText('Working');
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('a player who has left a game may take it off their list', async ({ page, stub }) => {
  const left: Game = {
    id: 'a',
    status: 'active',
    creator: 'alice',
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'E' },
      { id: 2, state: 'departed', player: 'bob' },
      { id: 3, state: 'playing', player: 'carol', rack: 'E' },
    ],
  };
  await stub.put(left);
  await stub.signIn(page, 'bob');
  await stub.answer({ on: 'hide', unlist: true });
  await button(page, 'Remove Game').click();
  await expect(page.locator('.game-row')).toHaveCount(0);
});

for (const player of [undefined, 'bob']) {
  const as = player ? 'signed in' : 'signed out';

  test(`a link is declined with no account named, ${as}`, async ({ page, stub }) => {
    await stub.put(emailed());
    await stub.link(LINK);
    if (player) await stub.signIn(page, player);
    await stub.followLink(page, 'link');
    await expect(card(page)).toContainText(`Alice invited ${ADDRESS} to play`);
    await stub.answer({
      on: 'decline',
      refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
    });
    await button(page, 'Decline').click();
    await expect(card(page).locator('.error-banner')).toContainText('The server is busy');

    const spent = emailed();
    spent.seats[1].state = 'declined';
    await stub.answer({ on: 'decline', then: { ...spent, version: 2 } });
    await button(page, 'Decline').click();
    await expect(card(page)).toContainText('You have declined this invitation.');
    await button(page, 'Close').click();
    await expect(card(page)).toHaveCount(player ? 0 : 1);
    await expect(loginForm(page)).toHaveCount(player ? 0 : 1);
    const said = { player: null, decline: 'link' };
    expect((await stub.log()).messages).toEqual([said, said]);
  });

  for (const close of ['Decide later', CLOSE]) {
    test(`${close} sends nothing and leaves the link as it was, ${as}`, async ({ page, stub }) => {
      await stub.put(emailed());
      await stub.link(LINK);
      if (player) await stub.signIn(page, player);
      await stub.followLink(page, 'link');
      await expect(card(page)).toContainText(`Alice invited ${ADDRESS} to play`);
      await button(page, close).click();
      await expect(page.locator('body')).not.toContainText('Game invitation');
      expect(new URL(page.url()).search).toBe('');
      if (player) {
        await button(page, 'Refresh').click();
        await expect(page.locator('.game-row')).toHaveCount(0);
      } else {
        await expect(loginForm(page)).toBeVisible();
      }

      await stub.followLink(page, 'link');
      await expect(card(page)).toContainText(`Alice invited ${ADDRESS} to play`);
      expect(await stub.said()).toEqual([]);
    });
  }
}

for (const how of ['Log in', 'Register']) {
  test(`a link opens before any login, and accepts on: ${how}`, async ({ page, stub }) => {
    await stub.put(emailed());
    await stub.link(LINK);
    await stub.followLink(page, 'link');
    await expect(card(page)).toContainText(`Alice invited ${ADDRESS} to play`);
    await expect(card(page)).toContainText('1 of 2 seats taken');
    await expect(loginForm(page)).toHaveCount(0);

    await button(page, 'Accept').click();
    await expect(card(page)).toContainText(`Alice invited ${ADDRESS} to play`);
    await expect(loginForm(page)).toBeVisible();
    expect(await stub.said()).toEqual([]);
    await stub.answer({ on: 'accept', then: accepted('bob') });
    if (how === 'Log in') {
      await stub.signInHere(page, 'bob');
    } else {
      await authTab(page, 'Register').click();
      await loginForm(page).getByPlaceholder('User ID').fill(`${stub.world}.bob`);
      await loginForm(page).getByPlaceholder('Email').fill('other@example.test');
      await loginForm(page).getByPlaceholder('Password', { exact: true }).fill('a password');
      await loginForm(page).getByRole('button', { name: 'Register', exact: true }).click();
    }
    await expect(row(page, 'Bob')).toContainText('(you)');
    await expect(card(page)).toHaveCount(0);
    expect((await stub.log()).messages).toEqual([{ player: 'bob', accept: 'link' }]);
    expect(new URL(page.url()).search).toBe('');
  });
}

test('a link is accepted as the player signed in', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await stub.answer({ on: 'accept', then: accepted('bob') });
  await button(page, 'Accept as Bob').click();
  await expect(card(page)).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
  expect((await stub.log()).messages).toEqual([{ player: 'bob', accept: 'link' }]);
});

test('a link is accepted as another account, once that has signed in', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await button(page, 'Accept as another account').click();
  await expect(loginForm(page)).toBeVisible();
  await expect(page.locator('body')).not.toContainText('Logged in as');

  // Going back finds the invitation as it is for nobody signed in.
  await button(page, 'Back to the invitation').click();
  await expect(loginForm(page)).toHaveCount(0);
  await expect(button(page, 'Decline')).toBeVisible();
  await button(page, 'Accept').click();
  expect(await stub.said()).toEqual([]);

  await stub.answer({ on: 'accept', then: accepted('carol') });
  await stub.signInHere(page, 'carol');
  await expect(row(page, 'Carol')).toContainText('(you)');
  await expect(card(page)).toHaveCount(0);
  await expect(page.locator('body')).toContainText('Logged in as Carol');
  expect((await stub.log()).messages).toEqual([{ player: 'carol', accept: 'link' }]);
});

test('the login form says that the invitation has gone meanwhile', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept as Bob')).toBeVisible();
  await stub.put(accepted('dan'));
  await button(page, 'Accept as another account').click();
  await expect(loginForm(page)).toBeVisible();
  await expect(card(page)).toContainText('This invitation from Alice is no longer available');
});

test('a link waits to know who is signed in before it offers an answer', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  let is_busy = true;
  await page.route(/\/auth\/validate$/, (route) =>
    is_busy && route.request().method() === 'POST' ? route.fulfill(BUSY) : route.continue(),
  );
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('Still checking whether you are signed in');
  await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);
  await expect(loginForm(page)).toHaveCount(0);
  is_busy = false;
  await expect(button(page, 'Accept as Bob')).toBeVisible();
});

test('an answer refused shows what was said, and then what the link has become', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept as Bob')).toBeVisible();
  await stub.answer({
    on: 'accept',
    refuse: { status: 429, reason: 'TOO_MANY_REQUESTS', detail: 'Too many requests.' },
  });
  const read_again = page.waitForResponse(/\/preview$/);
  await button(page, 'Accept as Bob').click();
  await (await read_again).finished();
  await expect(card(page).locator('.error-banner')).toContainText('Too many requests.');

  const gone = {
    status: 400,
    reason: 'INVITATION_NOT_AVAILABLE',
    detail: 'This invitation is no longer available.',
  };
  await stub.put(accepted('dan'));
  for (const answer of ['accept', 'decline']) await stub.answer({ on: answer, refuse: gone });
  await button(page, 'Accept as Bob').click();
  const used = 'This invitation from Alice is no longer available';
  await expect(card(page)).toContainText(used);
  await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);
  await button(page, 'Close').click();
  await expect(page.locator('.error-banner')).toHaveCount(0);

  await stub.put({ ...emailed(), version: 3 });
  await stub.followLink(page, 'link');
  await expect(button(page, 'Decline')).toBeVisible();
  await stub.put({ ...accepted('dan'), version: 4 });
  await button(page, 'Decline').click();
  await expect(card(page)).toContainText(used);
  const answers = ['accept link', 'accept link', 'decline link'];
  expect(await stub.said()).toEqual(answers);
});

/// What the server says to a caller who has asked too often.
const LIMITED = {
  status: 429,
  headers: { 'access-control-allow-origin': '*' },
  json: { status: 429, reason: 'TOO_MANY_REQUESTS', detail: 'Too many requests.' },
};

test('an offer stays when reading it again after a refusal fails too', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept as Bob')).toBeVisible();
  let reads = 0;
  await page.route(/\/accept$/, (route) => route.fulfill(LIMITED), { times: 1 });
  await page.route(/\/preview$/, (route) => {
    reads += 1;
    return route.fulfill({ ...LIMITED, json: { ...LIMITED.json, detail: 'Not now.' } });
  });
  await button(page, 'Accept as Bob').click();
  await expect.poll(() => reads).toBe(1);
  await page.waitForTimeout(500);
  await expect(card(page).locator('.error-banner')).toContainText('Too many requests.');
  await stub.answer({ on: 'accept', then: accepted('bob') });
  await button(page, 'Accept as Bob').click();
  await expect(card(page)).toHaveCount(0);
});

test('an offer goes when a refusal shows that its invitation has gone', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept as Bob')).toBeVisible();
  const gone = {
    ...LIMITED,
    status: 404,
    json: { status: 404, reason: 'INVITATION_NOT_FOUND', detail: 'There is no such invitation.' },
  };
  await page.route(/\/(accept|preview)$/, (route) => route.fulfill(gone));
  await button(page, 'Accept as Bob').click();
  await expect(card(page).getByRole('button', { name: /Accept|Decline/ })).toHaveCount(0);
  await expect(card(page)).toContainText('There is no such invitation.');
  await button(page, 'Close').click();
  await expect(card(page)).toHaveCount(0);
});

test('a decline taken while the link is being read again stays declined', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Decline')).toBeVisible();
  let go = () => {};
  const held = new Promise<void>((resolve) => (go = resolve));
  let reads = 0;
  await page.route(/\/accept$/, (route) => route.fulfill(LIMITED), { times: 1 });
  await page.route(/\/preview$/, async (route) => {
    reads += 1;
    await held;
    await route.continue().catch(() => {});
  });
  await button(page, 'Accept as Bob').click();
  await expect.poll(() => reads).toBe(1);
  await stub.answer({ on: 'decline' });
  await button(page, 'Decline').click();
  await expect(card(page)).toContainText('You have declined this invitation.');
  go();
  await page.waitForTimeout(500);
  await expect(card(page)).toContainText('You have declined this invitation.');
});

test('a refused answer is not still shown after going to the login form and back', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.followLink(page, 'link');
  await page.route(/\/decline$/, (route) => route.fulfill(LIMITED), { times: 1 });
  await button(page, 'Decline').click();
  await expect(card(page).locator('.error-banner')).toContainText('Too many requests.');
  await button(page, 'Accept').click();
  await button(page, 'Back to the invitation').click();
  await expect(button(page, 'Decline')).toBeVisible();
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('an answer refused after its page is closed is said on the main screen', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  let go = () => {};
  const held = new Promise<void>((resolve) => (go = resolve));
  await page.route(/\/accept$/, async (route) => {
    await held;
    await route.fulfill(LIMITED);
  });
  await button(page, 'Accept as Bob').click();
  await button(page, 'Decide later').click();
  await expect(card(page)).toHaveCount(0);
  go();
  await expect(page.locator('.error-banner')).toContainText('Too many requests.');
});

test('an accept refused because it was taken before the start opens the game', async ({
  page,
  stub,
}) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.followLink(page, 'link');
  await expect(button(page, 'Accept as Bob')).toBeVisible();
  const [alice, bob] = accepted('bob').seats;
  await stub.put({
    ...accepted('bob'),
    status: 'active',
    seats: [
      { ...alice, state: 'playing', rack: 'EEEE' },
      { ...bob, state: 'playing', rack: 'CATS' },
    ],
  });
  await stub.answer({
    on: 'accept',
    refuse: {
      status: 400,
      reason: 'GAME_NOT_WAITING',
      detail: 'An invitation can only be answered before the game starts.',
    },
  });
  await button(page, 'Accept as Bob').click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(card(page)).toHaveCount(0);
  await expect(page.locator('.error-banner')).toHaveCount(0);
  expect(await stub.said()).toEqual(['accept link']);
});

test('an open seat can be taken once and leaves the list', async ({ page, stub }) => {
  const of = (game: string, creator: string) => ({
    game,
    seat: 2,
    creator,
    seats_filled: 1,
    seats_total: 2,
  });
  const taken = accepted('bob');
  await stub.put({ ...waiting({ id: 'd', creator: 'dan' }), seats: [{ id: 1, state: 'open' }] });
  await stub.openSeats([of('d', 'dan'), of('a', 'alice')]);
  await stub.signIn(page, 'bob');
  const seats = page.locator('.open-seat');
  await expect(seats).toHaveCount(2);

  await stub.answer({
    on: 'invitation_accepted',
    refuse: {
      status: 400,
      reason: 'INVITATION_NOT_AVAILABLE',
      detail: 'That seat has been taken.',
    },
  });
  await stub.openSeats([of('a', 'alice')]);
  await seats.filter({ hasText: 'Dan' }).getByRole('button').click();
  await expect(page.locator('.error-banner')).toHaveText('That seat has been taken.');
  await expect(seats).toHaveCount(1);

  await stub.answer({ on: 'invitation_accepted', then: taken });
  await stub.openSeats([]);
  await seats.getByRole('button').click();
  await expect(seats).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
});

test('a game left with too few seats says so and cannot start', async ({ page, stub }) => {
  await stub.put(
    waiting({
      seats: [
        { id: 1, state: 'claimed', player: 'alice' },
        { id: 2, state: 'declined', player: 'bob' },
      ],
    }),
  );
  await stub.signIn(page, 'alice');
  await expect(row(page, 'Alice')).toBeVisible();
  await expect(button(page, 'Start Game')).toBeDisabled();
  await expect(page.locator('.games-panel-detail')).toContainText('A game needs at least 2 seats');
});

test('chat and a rename reach a finished game whose creator holds no seat', async ({
  page,
  stub,
}) => {
  const over: Game = {
    id: 'a',
    status: 'finished',
    creator: 'alice',
    winner_seat: 0,
    seats: [
      { id: 1, state: 'playing', player: 'bob', rack: '' },
      { id: 2, state: 'playing', player: 'carol', rack: 'E' },
    ],
    moves: [{ seat: 0, kind: 'place', word: 'CAT', x: 6, y: 7, score: 10 }],
    messages: [{ player: 'alice', body: 'good game' }],
  };
  await stub.put(over);
  await stub.signIn(page, 'bob');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  const senders = page.locator('.chat-message-sender');
  await expect(senders).toHaveText(['Alice']);
  // She may read what they say, so they are shown that she is there.
  await expect(page.locator('.game-creator')).toHaveText('Created by Alice');

  const chatted: Game = {
    ...over,
    version: 2,
    messages: [...over.messages!, { player: 'bob', body: 'thanks' }],
  };
  await stub.answer({ on: 'chat_posted', then: chatted });
  await page.locator('.chat-input').fill('thanks');
  await button(page, 'Send').click();
  // Newest first in the page.
  await expect(page.locator('.chat-message-body')).toHaveText(['thanks', 'good game']);

  await stub.name('alice', 'Alicia');
  await stub.name('carol', 'Carolina');
  await stub.put({ ...chatted, version: 3 });
  await expect(senders).toHaveText(['Bob', 'Alicia']);
  await expect(row(page, 'Carolina')).toBeVisible();
});

test('the topbar shows the brand mark', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  const mark = page.locator('.topbar-mark');
  await expect(mark).toBeVisible();
  const drawn = () =>
    mark.evaluate((image: HTMLImageElement) => ({
      natural: image.naturalWidth,
      shown: image.getBoundingClientRect().width,
    }));
  await expect.poll(async () => (await drawn()).natural).toBeGreaterThan(0);
  const { natural, shown } = await drawn();
  // Two pixels of picture to each one shown, for a phone's screen.
  expect(natural).toBeGreaterThanOrEqual(2 * shown);
  const [markBox, nameBox] = [
    await mark.boundingBox(),
    await page.locator('.topbar-kicker').boundingBox(),
  ];
  expect(nameBox!.x - (markBox!.x + markBox!.width)).toBeLessThan(24);
});

test('a deleted game is dropped and not reconnected to', async ({ page, stub }) => {
  await stub.put(waiting());
  await stub.signIn(page, 'alice');
  await expect(row(page, 'Alice')).toBeVisible();
  await expect.poll(async () => (await stub.log()).sockets).toBe(1);
  await stub.remove('a');
  await expect(page.locator('.game-row')).toHaveCount(0);
  await expect(page.locator('.error-banner')).toHaveText('That game has been deleted.');
  // Longer than the client waits before it opens a lost socket again.
  await page.waitForTimeout(4_000);
  expect((await stub.log()).sockets).toBe(1);
});

// ----- setting up a game (71-07) ------------------------------------------------

const panel = (page: Page) => page.locator('.game-builder');
const roster = (page: Page) => panel(page).locator('.player-table tbody tr');
const problem = (page: Page) => panel(page).getByRole('alert');
const edition = (page: Page) => panel(page).getByLabel('Edition');
const hours = (page: Page) => panel(page).getByLabel('Time per move');
/// A row in the games list, by a part of its text.
const listed = (page: Page, text: string) => page.locator('.game-row', { hasText: text });
const NOT_SAVED = 'Not saved';
const MAY_BE_SAVED = 'May have been saved';
const TOO_FEW = 'A game needs at least 2 seats';

const OWN = { id: 1, state: 'claimed' as const, player: 'alice' };
const BOT = { id: 2, state: 'claimed' as const, player: 'greedy' };
const BOB = { id: 3, state: 'by_name' as const, player: 'bob' };
const nameBot = (stub: Stub) => stub.name('greedy', 'greedy-v1 (bot)');
const other = (): Game => ({
  id: 'b',
  status: 'active',
  creator: 'alice',
  variant: 'german',
  seats: [
    { id: 1, state: 'playing', player: 'alice', rack: 'CATS' },
    { id: 2, state: 'playing', player: 'dan', rack: 'EEEE' },
  ],
});
const playing = (game: Game): Game => ({
  ...game,
  status: 'active',
  version: (game.version ?? 1) + 1,
  seats: game.seats.map((seat) => ({ ...seat, state: 'playing', rack: 'DOG' })),
});

/// Closes the page, opens it again and signs in, as Alice does who comes back
/// later.
async function comeBack(page: Page, stub: Stub) {
  const again = await page.context().newPage();
  await page.close();
  await stub.signIn(again, 'alice');
  await expect(button(again, 'Refresh')).toBeEnabled();
  return again;
}

/// What the server was asked to create, with each seat as its claim or `bot`,
/// and whether to start it.
async function created(stub: Stub) {
  const all = (await stub.log()).messages.flatMap(({ create }) => (create ? [create] : []));
  return all.map(({ seats, variant, move_time_limit_seconds, start }) => ({
    seats: (seats as { claim: { type: string; display_name?: string; email?: string } | null }[]).map(
      ({ claim }) => [claim?.type ?? 'bot', claim?.display_name ?? claim?.email].filter(Boolean).join(' '),
    ),
    variant,
    hours: Number(move_time_limit_seconds) / 3600,
    start,
  }));
}

test('inviting the first player creates the game in the same panel', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  // The two buttons that begin a game are the only ones.
  await expect(page.locator('.games-panel-new-game').getByRole('button')).toHaveText([
    'New Game',
    'Bot Showdown!',
  ]);
  await expect(page.locator('body')).not.toContainText('Play ');
  await button(page, 'New Game').click();
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(page)).toContainText('Alice (you)');

  await addSeat(page, 'bot');
  await expect(roster(page)).toHaveCount(2);
  await roster(page).nth(1).getByTitle('Move up').click();
  await expect(roster(page).nth(0)).toContainText('greedy-v1');
  await edition(page).selectOption('german');
  await hours(page).fill('24');
  expect(await stub.said()).toEqual([]);

  // Marks the elements, so that one drawn afresh is seen to be another.
  const mark = () =>
    panel(page).evaluate((shown) => {
      shown.setAttribute('data-same', '');
      for (const row of shown.querySelectorAll('form.add-seat')) row.setAttribute('data-same', '');
    });
  await mark();
  // Where the panel is in the list, however far the page has scrolled.
  const place = async () => {
    const list = (await page.locator('.games-panel-header').boundingBox())!;
    const { x, y, width } = (await panel(page).boundingBox())!;
    return { x: x - list.x, y: y - list.y, width };
  };
  const before = await place();

  const terms = { variant: 'german', move_time_limit_seconds: 24 * 3600 };
  const game = waiting({ ...terms, seats: [BOT, OWN, BOB] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  await expect(roster(page).nth(0)).toContainText('greedy-v1');
  await expect(roster(page).nth(1)).toContainText(/Alice.*\(you\)/);
  await expect(roster(page).nth(2)).toContainText('Bob');
  await expect(roster(page).nth(2)).toContainText('Invited');
  expect(await created(stub)).toEqual([
    { seats: ['bot', 'creator', 'named Bob'], variant: 'german', hours: 24, start: false },
  ]);
  await expect(typedIn(page, 'named')).toHaveValue('');

  await expect(edition(page)).toHaveValue('german');
  await expect(hours(page)).toHaveValue('24');
  await expect(page.locator('.game-row')).toHaveCount(0);
  const isSame = async () => {
    await expect(page.locator('.game-builder[data-same] form.add-seat[data-same]')).toHaveCount(5);
    expect(await place()).toEqual(before);
  };
  await isSame();

  const steps: [string, Seat[], () => Promise<void>][] = [
    [
      'seat_added',
      [BOT, OWN, BOB, { id: 4, state: 'by_email', address: ADDRESS }],
      () => addSeat(page, 'email', ADDRESS),
    ],
    [
      'seat_added',
      [BOT, OWN, BOB, { id: 4, state: 'by_email', address: ADDRESS }, { id: 5, state: 'open' }],
      () => addSeat(page, 'open'),
    ],
    [
      'seats_swapped',
      [OWN, BOT, BOB, { id: 4, state: 'by_email', address: ADDRESS }, { id: 5, state: 'open' }],
      () => roster(page).nth(1).getByTitle('Move up').click(),
    ],
    [
      'seat_withdrawn',
      [
        { id: 1, state: 'withdrawn' },
        BOT,
        BOB,
        { id: 4, state: 'by_email', address: ADDRESS },
        { id: 5, state: 'open' },
      ],
      async () => {
        await roster(page).nth(0).getByRole('button', { name: 'Remove' }).click();
        await button(page, 'Confirm').click();
      },
    ],
  ];
  let version = 1;
  for (const [on, seats, act] of steps) {
    version += 1;
    await stub.answer({ on, then: { ...game, version, seats } });
    await act();
    await expect(roster(page)).toHaveCount(seats.length);
    await expect.poll(async () => (await stub.said()).length).toBe(version);
    await expect(button(page, 'Refresh')).toBeEnabled();
    await isSame();
  }
  await expect(roster(page).nth(0)).toContainText('Withdrawn');
  await expect(roster(page).nth(1)).toContainText('greedy-v1');
  const sent = (await stub.log()).messages.slice(1).map(({ message }) => message);
  expect(sent).toEqual([
    { kind: 'seat_added', seat: { kind: 'by_email', email: ADDRESS } },
    { kind: 'seat_added', seat: { kind: 'open' } },
    { kind: 'seats_swapped', a: 1, b: 2 },
    { kind: 'seat_withdrawn', seat: 1 },
  ]);
});

test('a game of bots exists only once it is started', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await button(page, 'Bot Showdown!').click();
  await expect(roster(page)).toHaveCount(2);
  await expect(button(page, 'Start Game')).toBeEnabled();
  await roster(page).nth(0).getByRole('button', { name: 'Remove' }).click();
  await expect(roster(page)).toHaveCount(1);
  await expect(button(page, 'Start Game')).toBeDisabled();
  await expect(panel(page)).toContainText(TOO_FEW);
  await addSeat(page, 'bot');
  expect(await stub.said()).toEqual([]);

  const game = playing(waiting({ seats: [{ ...BOT, id: 1 }, BOT] }));
  await stub.answer({ on: 'create', then: game });
  await button(page, 'Start Game').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toContainText('greedy-v1');
  await expect(page.locator('.game-row-active')).toContainText('Playing');
  expect(await stub.said()).toEqual(['create']);
  expect(await created(stub)).toEqual([
    { seats: ['bot', 'bot'], variant: 'official', hours: 72, start: true },
  ]);

  // Leaving does not stop what was asked for, nor bring the player back.
  await button(page, 'Bot Showdown!').click();
  await stub.answer({ on: 'create', hold: true, then: { ...game, id: 'c' } });
  await button(page, 'Start Game').click();
  await expect.poll(() => stub.said()).toHaveLength(2);
  await listed(page, 'Dan').click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(listed(page, NOT_SAVED)).toHaveCount(1);
  await stub.release('create');
  await expect(listed(page, NOT_SAVED)).toHaveCount(0);
  await expect(listed(page, 'greedy-v1')).toHaveCount(2);
  await expect(page.locator('.game-row')).toHaveCount(3);
  await expect(page.locator('.game-row-active')).toContainText('Dan');
  expect(await stub.said()).toEqual(['create', 'create']);
});

test('a creator with no seat invites one player and then waits for a second', async ({
  page,
  stub,
}) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await roster(page).getByRole('button', { name: 'Remove' }).click();
  await expect(roster(page)).toHaveCount(0);

  const game = waiting({ seats: [BOB] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(1);
  expect((await created(stub))[0].seats).toEqual(['named Bob']);
  await expect(button(page, 'Start Game')).toBeDisabled();

  const bob: Seat = { ...BOB, state: 'claimed' };
  await stub.put({ ...game, version: 2, seats: [bob] });
  await expect(roster(page)).toContainText('Joined');
  await expect(button(page, 'Start Game')).toBeDisabled();
  await expect(panel(page)).toContainText(TOO_FEW);

  const carol: Seat = { id: 4, state: 'by_name', player: 'carol' };
  await stub.answer({ on: 'seat_added', then: { ...game, version: 3, seats: [bob, carol] } });
  await addSeat(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(2);
  await expect(button(page, 'Start Game')).toBeDisabled();
  const full: Game = { ...game, version: 4, seats: [bob, { ...carol, state: 'claimed' }] };
  await stub.put(full);
  await expect(button(page, 'Start Game')).toBeEnabled();
  await stub.answer({ on: 'start', then: playing(full) });
  await button(page, 'Start Game').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toContainText('Bob vs Carol');
  await expect(page.locator('.board-panel')).toBeVisible();
  await expect(page.locator('.rack-tile')).toHaveCount(0);
});

test('a first invitation that is refused creates nothing and keeps the name', async ({
  page,
  stub,
}) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const detail = "No player named 'Bpb'";
  await stub.answer({ on: 'create', refuse: { status: 404, reason: 'PLAYER_NOT_FOUND', detail } });
  await addSeat(page, 'named', 'Bpb');
  await expect(problem(page)).toHaveText(detail);
  await expect(typedIn(page, 'named')).toHaveValue('Bpb');
  await expect(roster(page)).toHaveCount(1);
  await expect(button(page, 'Remove Game')).toBeEnabled();
  await edition(page).selectOption('german');

  await stub.answer({
    on: 'create',
    then: waiting({ variant: 'german', seats: [OWN, BOB] }),
  });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);
  await expect(problem(page)).toHaveCount(0);
  expect(await created(stub)).toEqual([
    { seats: ['creator', 'named Bpb'], variant: 'official', hours: 72, start: false },
    { seats: ['creator', 'named Bob'], variant: 'german', hours: 72, start: false },
  ]);
});

test('a new game nobody is invited to goes on Remove Game, logging out and closing the page', async ({
  page,
  stub,
}) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await typedIn(page, 'named').fill('Bob');
  await button(page, 'Remove Game').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row')).toHaveCount(1);

  await button(page, 'New Game').click();
  await addSeat(page, 'bot');
  await expect(typedIn(page, 'named')).toHaveValue('');
  await expect(roster(page)).toHaveCount(2);
  await button(page, 'New Game').click();
  await expect(listed(page, NOT_SAVED)).toHaveCount(1);
  await logOut(page);
  await stub.signInHere(page, 'alice');
  await expect(page.locator('.game-row')).toHaveCount(1);
  await expect(panel(page)).toHaveCount(0);
  expect(await stub.said()).toEqual([]);

  await button(page, 'New Game').click();
  const isWaiting = async () => {
    await expect(panel(page).getByRole('button', { name: /Game$/ })).toHaveText([
      'Start Game',
      'Remove Game',
    ]);
  };
  await isWaiting();
  await expect(panel(page).locator('.chat-input')).toHaveCount(0);
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await addSeat(page, 'named', 'Bob');
  await expect(panel(page).locator('.chat-input')).toBeVisible();
  await isWaiting();

  // The game is an ordinary row once another is opened.
  await listed(page, 'Dan').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row')).toHaveCount(2);
  await listed(page, 'Bob').click();
  await expect(page.locator('.game-row-active')).toContainText('Bob');
  await expect(panel(page)).toHaveCount(0);

  await button(page, 'New Game').click();
  await addSeat(page, 'bot');
  await button(page, 'New Game').click();
  await expect(page.locator('.game-row')).toHaveCount(3);
  const again = await comeBack(page, stub);
  await expect(again.locator('.game-row')).toHaveCount(2);
  await expect(listed(again, NOT_SAVED)).toHaveCount(0);
  await expect(panel(again)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create']);
});

test('a first invitation is sent once, and answered late opens over nothing', async ({
  page,
  stub,
}) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await addSeat(page, 'bot');
  const game = waiting({ seats: [OWN, BOT, BOB] });
  await stub.answer({ on: 'create', hold: true, then: game });
  await typedIn(page, 'named').fill('Bob');
  await addButton(page, 'named').evaluate((add: HTMLButtonElement) => {
    add.click();
    add.click();
  });
  // One create, and nothing to the other game, which is still the open one.
  await expect.poll(() => stub.said()).toEqual(['create']);
  for (const row of ['named', 'email', 'open', 'bot', 'own'] as const) {
    await expect(addButton(page, row)).toBeDisabled();
  }
  await typedIn(page, 'named').press('Enter');
  await expect(button(page, 'Remove Game')).toBeDisabled();
  await expect(button(page, 'Start Game')).toBeDisabled();
  await expect(edition(page)).toBeDisabled();
  await expect(hours(page)).toBeDisabled();
  for (const act of await roster(page).getByRole('button').all()) await expect(act).toBeDisabled();
  await typedIn(page, 'named').fill('Carol');

  await page.locator('.game-row').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(listed(page, NOT_SAVED)).toHaveCount(1);
  await stub.release('create');
  await expect(listed(page, NOT_SAVED)).toHaveCount(0);
  await expect(listed(page, 'Bob')).toHaveCount(1);
  await expect(page.locator('.game-row')).toHaveCount(2);
  await expect(page.locator('.game-row-active')).toContainText('Dan');
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(panel(page)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create']);

  // What was typed while the answer was awaited is still in the game's row.
  await listed(page, 'Bob').click();
  await expect(typedIn(page, 'named')).toHaveValue('Carol');
});

test('a declined seat and a withdrawn one are told apart', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await addSeat(page, 'bot');
  await expect(roster(page).filter({ hasText: 'Joined' })).toHaveCount(2);
  const carol: Seat = { id: 4, state: 'by_name', player: 'carol' };
  const game = waiting({ seats: [OWN, BOT, BOB] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  await stub.answer({ on: 'seat_added', then: { ...game, version: 2, seats: [...game.seats, carol] } });
  await addSeat(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(4);
  await expect(button(page, 'Start Game')).toBeDisabled();

  const declined: Seat = { ...BOB, state: 'declined' };
  await stub.put({ ...game, version: 3, seats: [OWN, BOT, declined, carol] });
  await expect(roster(page).nth(2)).toContainText('Declined');
  await stub.answer({
    on: 'seat_withdrawn',
    then: { ...game, version: 4, seats: [OWN, BOT, declined, { id: 4, state: 'withdrawn' }] },
  });
  await roster(page).nth(3).getByRole('button', { name: 'Remove' }).click();
  await expect(roster(page).nth(3)).toContainText('Withdrawn');
  await expect(roster(page).nth(3)).not.toContainText('Declined');
  await expect(roster(page).nth(2)).toContainText('Declined');
  await expect(roster(page).nth(2)).not.toContainText('Withdrawn');
  await expect(roster(page).filter({ hasText: 'Joined' })).toHaveCount(2);
  await expect(button(page, 'Start Game')).toBeEnabled();
});

test('a game whose only invited player declines stays', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const bob: Seat = { ...BOB, id: 2 };
  const game = waiting({ seats: [OWN, bob] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);

  const declined: Seat = { ...bob, state: 'declined' };
  await stub.put({ ...game, version: 2, seats: [OWN, declined] });
  await expect(roster(page).nth(1)).toContainText('Declined');
  await expect(button(page, 'Start Game')).toBeDisabled();
  const carol: Seat = { id: 3, state: 'by_name', player: 'carol' };
  await stub.answer({ on: 'seat_added', then: { ...game, version: 3, seats: [OWN, declined, carol] } });
  await addSeat(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(3);
  await expect(roster(page).nth(2)).toContainText('Invited');
  expect(await stub.said()).toEqual(['create', 'seat_added']);

  await expect((await comeBack(page, stub)).locator('.game-row')).toHaveCount(1);
});

test("the creator's own name is their own seat", async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await roster(page).getByRole('button', { name: 'Remove' }).click();
  await addSeat(page, 'named', 'Alice');
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(page)).toContainText('Alice (you)');
  await expect(typedIn(page, 'named')).toHaveValue('');
  await addSeat(page, 'named', 'aLiCe');
  await expect(roster(page).filter({ hasText: '(you)' })).toHaveCount(2);
  expect(await stub.said()).toEqual([]);

  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, { ...OWN, id: 2 }, BOB] }) });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  expect((await created(stub)).map(({ seats }) => seats)).toEqual([
    ['creator', 'named Alice', 'named Bob'],
  ]);
});

/// Has the next new game asked for reach the server, and its answer be lost.
async function loseAnswer(page: Page) {
  let isTaken = false;
  await page.route(/\/games$/, async (route) => {
    if (isTaken || route.request().method() !== 'POST') return route.fallback();
    isTaken = true;
    // Only the browser takes the server's address for the stub's.
    const taken = await route.fetch({ url: `${STUB_URL}/games` });
    expect(taken.status()).toBe(200);
    await route.abort();
  });
}

test('a first invitation whose answer is lost is not sent again by itself', async ({
  page,
  stub,
}) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await loseAnswer(page);
  await addSeat(page, 'named', 'Bob');
  await expect(problem(page)).toContainText('The invitation may have been sent');
  // The server answers again, and the list with it.
  await expect(listed(page, 'Bob')).toBeVisible();
  await expect(panel(page)).toBeVisible();
  await expect(typedIn(page, 'named')).toHaveValue('Bob');
  await expect(problem(page)).toContainText('The invitation may have been sent');
  await expect(roster(page)).toHaveCount(1);

  await listed(page, 'Bob').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(listed(page, MAY_BE_SAVED)).toHaveCount(1);
  await expect(listed(page, NOT_SAVED)).toHaveCount(0);
  await listed(page, MAY_BE_SAVED).click();
  await expect(problem(page)).toContainText('The invitation may have been sent');
  await panel(page).getByRole('button', { name: 'Remove Game' }).click();
  await expect(page.locator('.game-row')).toHaveCount(1);
  expect(await stub.said()).toEqual(['create']);
});

test('a first invitation that went wrong on the server may have been sent', async ({
  page,
  stub,
}) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({
    on: 'create',
    refuse: { status: 500, reason: 'INTERNAL', detail: 'Something went wrong.' },
  });
  await addSeat(page, 'named', 'Bob');
  await expect(problem(page)).toContainText('Something went wrong.');
  await expect(problem(page)).toContainText('The invitation may have been sent');
  await expect(typedIn(page, 'named')).toHaveValue('Bob');
  await listed(page, 'Dan').click();
  await expect(listed(page, MAY_BE_SAVED)).toHaveCount(1);
});

test('a first invitation the server was too busy for can be sent again', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({
    on: 'create',
    refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
  });
  let lists = 0;
  page.on('request', (sent) => {
    if (sent.method() === 'GET' && /\/games$/.test(sent.url())) lists += 1;
  });
  await addSeat(page, 'named', 'Bob');
  await expect(problem(page)).toContainText('busy');
  await expect(problem(page)).toContainText('Try again');
  // Sooner than the list is read by itself.
  await expect.poll(() => lists, { timeout: 2_000 }).toBeGreaterThan(0);
  await expect(page.locator('.game-row')).toHaveCount(0);
  await expect(typedIn(page, 'named')).toHaveValue('Bob');

  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await addButton(page, 'named').click();
  await expect(roster(page)).toHaveCount(2);
  await expect(problem(page)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create', 'create']);
});

test('a start that fails saves nothing and can be pressed again', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  const refuse = { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' };
  const startBusy = async () => {
    await button(page, 'Bot Showdown!').click();
    await stub.answer({ on: 'create', refuse });
    await button(page, 'Start Game').click();
    await expect(problem(page)).toContainText('busy');
    await expect(problem(page)).toContainText('Try again');
    await expect(roster(page)).toHaveCount(2);
    await expect(button(page, 'Start Game')).toBeEnabled();
    await expect(page.locator('.game-row')).toHaveCount(0);
  };
  await startBusy();
  await logOut(page);
  await stub.signInHere(page, 'alice');
  await expect(button(page, 'Refresh')).toBeEnabled();
  await expect(page.locator('.game-row')).toHaveCount(0);
  await expect(panel(page)).toHaveCount(0);

  await startBusy();
  const game = playing(waiting({ seats: [{ ...BOT, id: 1 }, BOT] }));
  await stub.answer({ on: 'create', then: game });
  await button(page, 'Start Game').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toContainText('Playing');
  expect(await stub.said()).toEqual(['create', 'create', 'create']);
  expect((await created(stub)).map(({ start }) => start)).toEqual([true, true, true]);
});

test('a start whose answer is lost is not sent again by itself', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  await button(page, 'Bot Showdown!').click();
  const game = playing(waiting({ seats: [{ ...BOT, id: 1 }, BOT] }));
  await stub.answer({ on: 'create', then: game });
  await loseAnswer(page);
  await button(page, 'Start Game').click();
  await expect(problem(page)).toContainText('The game may have been started');
  await expect(listed(page, 'Playing')).toBeVisible();
  await expect(panel(page)).toBeVisible();
  await listed(page, 'Playing').click();
  await expect(listed(page, MAY_BE_SAVED)).toHaveCount(1);
  await expect(listed(page, NOT_SAVED)).toHaveCount(0);
  await listed(page, MAY_BE_SAVED).click();
  await expect(problem(page)).toContainText('The game may have been started');
  expect(await stub.said()).toEqual(['create']);
});

test('an open seat or an email can be the first to create the game', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, { id: 2, state: 'open' }] }) });
  await addSeat(page, 'open');
  await expect(roster(page).nth(1)).toContainText('Open seat');

  await button(page, 'New Game').click();
  const emailed: Seat = { id: 2, state: 'by_email', address: ADDRESS };
  await stub.answer({ on: 'create', then: waiting({ id: 'c', seats: [OWN, emailed] }) });
  await addSeat(page, 'email', ADDRESS);
  await expect(roster(page).nth(1)).toContainText(ADDRESS);
  expect((await created(stub)).map(({ seats }) => seats)).toEqual([
    ['creator', 'open'],
    ['creator', `email ${ADDRESS}`],
  ]);
});

test("a bot's name typed as a person's adds its seat and sends nothing", async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const typed = typedIn(page, 'named');
  await typed.fill('Greedy-v1 (bot)');
  // By the key: on a phone the names offered lie over the button.
  await typed.press('Enter');
  await expect(roster(page)).toHaveCount(2);
  await expect(roster(page).nth(1)).toContainText('Greedy-v1');
  await expect(roster(page).nth(1)).not.toContainText('(bot)');
  await expect(roster(page).nth(1)).toContainText('Joined');
  await expect(roster(page).nth(1).getByTitle('Bot')).toBeVisible();
  await expect(typed).toHaveValue('');
  await expect(button(page, 'Remove Game')).toBeVisible();
  expect(await stub.said()).toEqual([]);

  await stub.answer({ on: 'create', then: playing(waiting({ seats: [OWN, BOT] })) });
  await button(page, 'Start Game').click();
  await expect(page.locator('.game-row-active')).toBeVisible();
  expect(await stub.said()).toEqual(['create']);
  expect((await created(stub)).map(({ seats, start }) => [...seats, start])).toEqual([
    ['creator', 'named Greedy-v1 (bot)', true],
  ]);
});

/// Sets up two new games that differ in everything, the second in the panel.
async function setUpTwo(page: Page) {
  await button(page, 'Bot Showdown!').click();
  await edition(page).selectOption('german');
  await hours(page).fill('24');
  await typedIn(page, 'named').fill('Carol');
  await button(page, 'New Game').click();
  await hours(page).fill('48');
  await typedIn(page, 'email').fill(ADDRESS);
}
async function isFirst(page: Page) {
  await expect(roster(page)).toHaveCount(2);
  await expect(roster(page).filter({ hasText: 'greedy-v1' })).toHaveCount(2);
  await expect(edition(page)).toHaveValue('german');
  await expect(hours(page)).toHaveValue('24');
  await expect(typedIn(page, 'named')).toHaveValue('Carol');
  await expect(typedIn(page, 'email')).toHaveValue('');
}
async function isSecond(page: Page) {
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(page)).toContainText('Alice (you)');
  await expect(edition(page)).toHaveValue('official');
  await expect(hours(page)).toHaveValue('48');
  await expect(typedIn(page, 'named')).toHaveValue('');
  await expect(typedIn(page, 'email')).toHaveValue(ADDRESS);
}

test('new games stay in the list while their player is logged in', async ({ page, stub }) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await setUpTwo(page);
  await listed(page, 'Dan').click();
  await expect(panel(page)).toHaveCount(0);
  const bots = listed(page, 'greedy-v1 vs greedy-v1');
  const own = page.locator('.game-row').filter({ hasText: NOT_SAVED }).filter({ hasText: 'Alice' });
  const areListed = async () => {
    await expect(listed(page, NOT_SAVED)).toHaveCount(2);
    await expect(bots).toContainText(NOT_SAVED);
    await expect(bots).toContainText('German');
    await expect(own).toHaveCount(1);
  };
  await areListed();
  await button(page, 'Refresh').click();
  await expect(button(page, 'Refresh')).toBeEnabled();
  await areListed();
  await page.context().setOffline(true);
  await button(page, 'Refresh').click();
  await expect(page.locator('.offline-indicator')).toBeVisible();
  await areListed();
  await page.context().setOffline(false);
  await expect(page.locator('.offline-indicator')).toHaveCount(0, { timeout: 20_000 });
  await areListed();

  await bots.click();
  await isFirst(page);
  await own.click();
  await isSecond(page);
  await bots.click();
  await isFirst(page);
  expect(await stub.said()).toEqual([]);

  const carol: Seat = { id: 3, state: 'by_name', player: 'carol' };
  const seats = [{ ...BOT, id: 1 }, BOT, carol];
  await stub.answer({ on: 'create', then: waiting({ variant: 'german', seats }) });
  await typedIn(page, 'named').press('Enter');
  await expect(roster(page)).toHaveCount(3);
  await expect(listed(page, NOT_SAVED)).toHaveCount(1);
  await own.click();
  await isSecond(page);
  await expect(listed(page, 'Carol')).toHaveCount(1);
  expect(await stub.said()).toEqual(['create']);
});

test('a refused first invitation is still there to come back to', async ({ page, stub }) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const detail = "No player named 'Bpb'";
  await stub.answer({
    on: 'create',
    hold: true,
    refuse: { status: 404, reason: 'PLAYER_NOT_FOUND', detail },
  });
  await addSeat(page, 'named', 'Bpb');
  await expect.poll(() => stub.said()).toEqual(['create']);
  await listed(page, 'Dan').click();
  await stub.release('create');
  await expect(button(page, 'Refresh')).toBeEnabled();
  await listed(page, NOT_SAVED).click();
  await expect(problem(page)).toHaveText(detail);
  await expect(typedIn(page, 'named')).toHaveValue('Bpb');
  await expect(roster(page)).toHaveCount(1);
});

test('a later invitation refused while another game is open says so on return', async ({
  page,
  stub,
}) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);
  const detail = "No player named 'Crl'";
  await stub.answer({
    on: 'seat_added',
    hold: true,
    refuse: { status: 404, reason: 'PLAYER_NOT_FOUND', detail },
  });
  await addSeat(page, 'named', 'Crl');
  await expect.poll(() => stub.said()).toEqual(['create', 'seat_added']);
  await listed(page, 'Dan').click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await listed(page, 'Bob').click();
  await stub.release('seat_added');
  await expect(page.locator('.add-seat-problem')).toHaveText(detail);
  await expect(typedIn(page, 'named')).toHaveValue('Crl');
});

/// Alice's invitation to Carol, awaiting its answer in a game with Bob that has
/// since been started elsewhere.
const STARTED = 'The game has started';
const inviteAndStartElsewhere = async (page: Page, stub: Stub) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const game = waiting({ seats: [OWN, BOB] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);
  await stub.answer({
    on: 'seat_added',
    hold: true,
    refuse: { status: 400, reason: 'GAME_NOT_WAITING', detail: STARTED },
  });
  await addSeat(page, 'named', 'Carol');
  await expect.poll(() => stub.said()).toEqual(['create', 'seat_added']);
  await stub.put(playing(game));
  await expect(page.locator('.rack-tile')).toHaveCount(3);
};

test('a later invitation refused once the game has started elsewhere says so', async ({
  page,
  stub,
}) => {
  await inviteAndStartElsewhere(page, stub);
  await stub.release('seat_added');
  await expect(page.locator('.preview-banner-error')).toHaveText(STARTED);
});

test('what is refused in a game that was left is not said over one still loading', async ({
  page,
  stub,
}) => {
  // Another game's state comes by its socket or by its own request.
  let isLoading = false;
  let load = () => {};
  const loaded = new Promise<void>((resolve) => (load = resolve));
  await page.routeWebSocket(/.*/, (socket) => {
    if (!isLoading) socket.connectToServer();
  });
  await page.route(/\/games\/[^/]+$/, async (route) => {
    if (isLoading) await loaded;
    await route.continue();
  });
  await stub.put(other());
  await inviteAndStartElsewhere(page, stub);

  isLoading = true;
  await listed(page, 'Dan').click();
  await expect(page.locator('.game-row-active')).toContainText('Dan');
  const refused = page.waitForResponse((answer) => answer.status() === 400);
  await stub.release('seat_added');
  await (await refused).finished();
  await page.waitForTimeout(300);
  await expect(page.getByText(STARTED)).toHaveCount(0);
  load();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(page.getByText(STARTED)).toHaveCount(0);
});

test('new games come back after a reload, for the same player only', async ({ page, stub }) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await setUpTwo(page);
  await page.reload();
  await isSecond(page);
  await listed(page, NOT_SAVED).click();
  await isFirst(page);
  await page.reload();
  await isFirst(page);
  await listed(page, NOT_SAVED).click();
  await isSecond(page);
  await listed(page, 'Dan').click();
  await page.reload();
  await expect(listed(page, NOT_SAVED)).toHaveCount(2);
  await expect(panel(page)).toHaveCount(0);

  // The session is over by the time the page is loaded again.
  const TOKEN = 'tile_lite_elite_session_token';
  const become = (token: string) =>
    page.evaluate(([key, held]) => sessionStorage.setItem(key, held), [TOKEN, JSON.stringify(token)]);
  const none = async (games: number) => {
    await expect(button(page, 'Refresh')).toBeEnabled();
    await expect(page.locator('.game-row')).toHaveCount(games);
    await expect(panel(page)).toHaveCount(0);
  };
  await become('nobody');
  await page.reload();
  await stub.signInHere(page, 'bob');
  await none(0);
  await logOut(page);
  await stub.signInHere(page, 'alice');
  await none(1);

  // Or it is another player's, who logged in on another tab.
  await setUpTwo(page);
  await become(`${stub.world}.bob`);
  await page.reload();
  await none(0);
  await become(`${stub.world}.alice`);
  await page.reload();
  await none(1);

  await setUpTwo(page);
  const KEPT = 'tile_lite_elite_new_games';
  expect(await page.evaluate((key) => sessionStorage.getItem(key), KEPT)).toContain('Carol');
  await page.evaluate((key) => sessionStorage.setItem(key, '{"games":"?"}'), KEPT);
  await page.reload();
  await none(1);
  expect(await stub.said()).toEqual([]);
});

test('a new game reloaded before its answer may have been saved', async ({ page, stub }) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  await stub.answer({ on: 'create', hold: true, then: waiting({ seats: [OWN, BOB] }) });
  await addSeat(page, 'named', 'Bob');
  await expect.poll(() => stub.said()).toEqual(['create']);
  // A reload may give up the request first, which is an answer lost like any
  // other. Kept as it is now, the game comes back still awaiting its answer.
  const KEPT = 'tile_lite_elite_new_games';
  const kept = await page.evaluate((key) => sessionStorage.getItem(key), KEPT);
  expect(kept).toContain('Sending');
  await page.addInitScript(([key, held]) => sessionStorage.setItem(key, held), [KEPT, kept!]);
  await page.reload();
  await expect(problem(page)).toContainText('The invitation may have been sent');
  await expect(typedIn(page, 'named')).toHaveValue('Bob');
  await expect(button(page, 'Remove Game')).toBeEnabled();
  await listed(page, 'Dan').click();
  await expect(listed(page, MAY_BE_SAVED)).toHaveCount(1);
  await expect(listed(page, NOT_SAVED)).toHaveCount(0);
  await stub.release('create');
  expect(await stub.said()).toEqual(['create']);
});

test('a player on two browsers has different new games and the same saved ones', async ({
  page,
  stub,
  browser,
}) => {
  await stub.signIn(page, 'alice');
  const elsewhere = await browser.newContext();
  const second = await elsewhere.newPage();
  await stub.signIn(second, 'alice');
  await button(page, 'New Game').click();
  await button(second, 'Bot Showdown!').click();
  const refresh = async (shown: Page) => {
    await button(shown, 'Refresh').click();
    await expect(button(shown, 'Refresh')).toBeEnabled();
  };
  for (const shown of [page, second]) {
    await refresh(shown);
    await expect(shown.locator('.game-row')).toHaveCount(0);
  }
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(second)).toHaveCount(2);

  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page).nth(1)).toContainText('Bob');
  // In the panel of the one it was set up in, and nowhere else there.
  await expect(page.locator('.game-row')).toHaveCount(0);
  await refresh(second);
  await expect(second.locator('.game-row')).toHaveCount(1);
  await expect(listed(second, 'Bob')).toHaveCount(1);
  await expect(roster(second).filter({ hasText: 'greedy-v1' })).toHaveCount(2);

  await button(page, 'Bot Showdown!').click();
  await expect(roster(page).filter({ hasText: 'greedy-v1' })).toHaveCount(2);
  await expect(listed(page, 'Bob')).toHaveCount(1);
  await logOut(second);
  await stub.signInHere(second, 'alice');
  await expect(listed(second, 'Bob')).toHaveCount(1);
  await expect(second.locator('.game-row')).toHaveCount(1);
  await expect(second.getByText(NOT_SAVED)).toHaveCount(0);
  await expect(panel(second)).toHaveCount(0);
  await refresh(page);
  await expect(roster(page).filter({ hasText: 'greedy-v1' })).toHaveCount(2);
  await expect(page.locator('.game-row')).toHaveCount(1);
  expect(await stub.said()).toEqual(['create']);
  await elsewhere.close();
});

// ----- changing the terms, and calling a game off (71-07) -----------------------

/// Alice's game with Bob, who has joined.
const joined = (over: Partial<Game> = {}): Game =>
  waiting({ seats: [OWN, { ...BOB, state: 'claimed' }], ...over });
const change = (page: Page) => button(page, 'Change');
const terms = (page: Page) => ({
  edition: page.locator('.games-panel-detail').getByLabel('Edition'),
  hours: page.locator('.games-panel-detail').getByLabel('Time per move'),
});
const chat = (page: Page) => page.locator('.chat-message-body');
// Where a game that is open says how it ended.
const outcome = (page: Page) => page.locator('.game-over-banner');
const alert = (page: Page) => page.locator('.games-panel-detail').getByRole('alert');
const idle = (page: Page) => expect(button(page, 'Refresh')).toBeEnabled();
const DAY = 24 * 3600;

/// Has the next message about a game lose its answer, after the server has
/// taken it or before it reaches the server.
async function loseMessage(page: Page, is_taken: boolean) {
  await page.route(
    /\/messages$/,
    async (route) => {
      if (is_taken) {
        const { pathname } = new URL(route.request().url());
        const taken = await route.fetch({ url: `${STUB_URL}${pathname}` });
        expect(taken.status()).toBe(200);
      }
      await route.abort();
    },
    { times: 1 },
  );
}

test('a creator changes the terms of a saved game by asking for it', async ({ page, stub }) => {
  const game = joined({ move_time_limit_seconds: 3 * DAY });
  await stub.put(game);
  await stub.put({ ...other(), version: 1 });
  await stub.signIn(page, 'alice');
  await listed(page, 'Bob').click();
  const { edition, hours } = terms(page);
  await expect(edition).toHaveValue('official');
  await expect(hours).toHaveValue('72');

  const steps = [
    {
      control: edition,
      from: 'official',
      to: 'german',
      reason: 'the edition',
      message: { kind: 'edition_changed', variant: 'german' },
      then: { ...game, version: 2, variant: 'german', messages: [{ edition: 'german' }] },
      said: 'Edition changed to German',
    },
    {
      control: hours,
      from: '72',
      to: '48',
      reason: 'the time per move',
      message: { kind: 'move_time_limit_changed', move_time_limit_seconds: 2 * DAY },
      then: {
        ...game,
        version: 3,
        variant: 'german',
        move_time_limit_seconds: 2 * DAY,
        messages: [{ edition: 'german' }, { move_time_limit_seconds: 2 * DAY }],
      },
      said: 'Time limit changed to 2 days',
    },
  ];
  for (const [i, { control, from, to, reason, message, then, said }] of steps.entries()) {
    const set = (value: string) =>
      control === edition ? control.selectOption(value) : control.fill(value);
    await expect(change(page)).toHaveCount(0);
    await expect(button(page, 'Start Game')).toBeEnabled();
    await set(to);
    await expect(change(page)).toHaveCount(1);
    await expect(button(page, 'Start Game')).toBeDisabled();
    await expect(page.locator('.games-panel-detail')).toContainText(
      `Change ${reason}, or put it back, before you start`,
    );
    await set(from);
    await expect(change(page)).toHaveCount(0);
    await expect(button(page, 'Start Game')).toBeEnabled();
    expect(await stub.said()).toHaveLength(i);

    await set(to);
    await stub.answer({ on: message.kind, then });
    await change(page).click();
    await expect(change(page)).toHaveCount(0);
    await expect(control).toHaveValue(to);
    await expect(chat(page).first()).toHaveText(said);
    await expect(row(page, 'Bob')).toContainText('Joined');
    await expect(button(page, 'Start Game')).toBeEnabled();
    expect((await stub.log()).messages.map(({ message }) => message)[i]).toEqual(message);
  }
  // The game says it, and nobody else.
  await expect(page.locator('.chat-message-sender')).toHaveCount(0);
  await expect(page.locator('.chat-message-unread')).toHaveCount(0);

  await hours.fill('1');
  await expect(change(page)).toHaveCount(1);
  await listed(page, 'Dan').click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(page.locator('.game-row-unread-mail')).toHaveCount(0);
  await listed(page, 'Bob').click();
  await expect(hours).toHaveValue('48');
  await expect(change(page)).toHaveCount(0);
  expect(await stub.said()).toHaveLength(2);
});

for (const state of ['claimed', 'by_name'] as const) {
  const who = state === 'claimed' ? 'a joined player' : 'an invitee';

  test(`${who} sees the terms and each change, and changes none`, async ({ page, stub }) => {
    const game = waiting({
      seats: [OWN, { ...BOB, state }],
      move_time_limit_seconds: 5 * 3600,
    });
    const elsewhere: Game = {
      ...other(),
      creator: 'dan',
      seats: [
        { id: 1, state: 'playing', player: 'dan', rack: 'EEEE' },
        { id: 2, state: 'playing', player: 'bob', rack: 'CATS' },
      ],
    };
    await stub.put(game);
    await stub.put(elsewhere);
    await stub.signIn(page, 'bob');
    await listed(page, 'Alice').click();
    const detail = page.locator('.games-panel-detail');
    await expect(detail).toContainText('Edition: English (International)');
    await expect(detail).toContainText('Time per move: 5 hours');
    for (const control of Object.values(terms(page))) await expect(control).toHaveCount(0);
    for (const name of ['Change', 'Start Game', 'Remove Game', 'Abort Game']) {
      await expect(button(page, name)).toHaveCount(0);
    }
    await expect(page.locator('.add-seat')).toHaveCount(0);

    const german: Game = {
      ...game,
      version: 2,
      variant: 'german',
      messages: [{ edition: 'german' }],
    };
    await stub.put(german);
    await expect(detail).toContainText('Edition: German');
    await expect(chat(page)).toHaveText(['Edition changed to German']);
    await expect(page.locator('.chat-message-unread')).toHaveCount(1);

    await listed(page, 'Dan').click();
    await expect(page.locator('.rack-tile')).toHaveCount(4);
    const limited: Game = {
      ...german,
      version: 3,
      move_time_limit_seconds: DAY,
      messages: [{ edition: 'german' }, { move_time_limit_seconds: DAY }],
    };
    await stub.put(limited);
    await button(page, 'Refresh').click();
    await expect(listed(page, 'Alice').locator('.game-row-unread-mail')).toHaveCount(1);
    await listed(page, 'Alice').click();
    await expect(detail).toContainText('Time per move: 1 day');
    await expect(chat(page).first()).toHaveText('Time limit changed to 1 day');
    if (state === 'by_name') return;

    await stub.answer({
      on: 'seat_withdrawn',
      then: { ...limited, version: 4, seats: [OWN, { id: 3, state: 'withdrawn' }] },
    });
    await button(page, 'Withdraw').click();
    await button(page, 'Confirm').click();
    await expect(listed(page, 'Alice')).toHaveCount(0);
    expect(await stub.said()).toEqual(['seat_withdrawn']);
  });
}

test('a change of terms that is refused or lost shows what the game has', async ({
  page,
  stub,
}) => {
  await stub.put(joined());
  await stub.signIn(page, 'alice');
  const { edition } = terms(page);
  await expect(edition).toHaveValue('official');
  const ask = async () => {
    await edition.selectOption('german');
    await change(page).click();
  };
  const detail = 'That edition is not offered.';
  await stub.answer({
    on: 'edition_changed',
    refuse: { status: 400, reason: 'UNKNOWN_VARIANT', detail },
  });
  await ask();
  await expect(alert(page)).toHaveText(detail);
  await expect(edition).toHaveValue('official');
  await expect(change(page)).toHaveCount(0);

  // What the game has, though this page was never sent it.
  await page.routeWebSocket(/.*/, () => {});
  await page.reload();
  await expect(edition).toHaveValue('official');
  let version = 1;
  const reads = async (act: () => Promise<void>) => {
    version += 1;
    const messages = [{ player: 'bob', body: `Bob ${version}` }];
    await stub.put({ ...joined(), version, messages });
    await act();
    await expect(chat(page)).toHaveText([`Bob ${version}`]);
  };
  await reads(async () => {
    await stub.answer({
      on: 'edition_changed',
      refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
    });
    await ask();
    await expect(alert(page)).toContainText('busy');
  });
  await expect(edition).toHaveValue('official');

  await reads(async () => {
    await loseMessage(page, false);
    await ask();
    await expect(alert(page)).toBeVisible();
  });
  await expect(edition).toHaveValue('official');
  await expect(change(page)).toHaveCount(0);
  await idle(page);

  await loseMessage(page, true);
  const german = joined({ variant: 'german', version: 9, messages: [{ edition: 'german' }] });
  await stub.answer({ on: 'edition_changed', then: german });
  await ask();
  await expect(chat(page)).toHaveText(['Edition changed to German']);
  await expect(edition).toHaveValue('german');
  await expect(change(page)).toHaveCount(0);
  await expect(alert(page)).toHaveCount(0);
  await idle(page);
  expect(await stub.said()).toEqual(Array(3).fill('edition_changed'));
});

test('a change of terms sent after the game started elsewhere says so', async ({ page, stub }) => {
  await stub.put(joined());
  await page.routeWebSocket(/.*/, () => {});
  await stub.signIn(page, 'alice');
  await terms(page).edition.selectOption('german');
  // It is started in another tab, which this page is not told of.
  await stub.put(playing(joined()));
  const detail = 'The terms are fixed now.';
  await stub.answer({
    on: 'edition_changed',
    refuse: { status: 400, reason: 'GAME_NOT_WAITING', detail },
  });
  await change(page).click();
  await expect(page.locator('body')).toContainText(detail);
  await expect(button(page, 'Abort Game')).toBeEnabled();
  await expect(change(page)).toHaveCount(0);
});

test('a removed game opened by its link stays open when the connection is back', async ({
  page,
  stub,
}) => {
  const sockets: { close(how: { code: number }): Promise<void> }[] = [];
  await page.routeWebSocket(/.*/, (socket) => {
    sockets.push(socket);
  });
  await stub.put({ ...playing(accepted('bob')), status: 'aborted' });
  await stub.link(LINK);
  await stub.signIn(page, 'bob');
  await stub.answer({ on: 'hide', unlist: true });
  await button(page, 'Remove Game').click();
  await expect(page.locator('.game-row')).toHaveCount(0);
  await stub.followLink(page, 'link');
  await expect(outcome(page)).toHaveCount(1);
  await idle(page);
  const read = page.waitForResponse((response) => /\/games\/[^/]+$/.test(response.url()));
  await Promise.all(sockets.map((socket) => socket.close({ code: 1001 }).catch(() => {})));
  await (await read).finished();
  await idle(page);
  await expect(outcome(page)).toHaveCount(1);
});

for (const first of ['the reconnect', 'the list']) {
  test(`a call-off whose answer is lost with the connection closes after ${first}`, async ({
    page,
    stub,
  }) => {
    const sockets: { close(how: { code: number }): Promise<void> }[] = [];
    await page.routeWebSocket(/.*/, (socket) => {
      sockets.push(socket);
    });
    const game = joined();
    await stub.put(game);
    await stub.signIn(page, 'alice');
    await button(page, 'Remove Game').click();
    await loseMessage(page, true);
    const list = /\/games(\?.*)?$/;
    await page.route(list, (route) => route.abort());
    await stub.answer({
      on: 'call_off',
      then: { ...game, status: 'aborted', version: 2 },
      unlist: true,
    });
    await page.getByRole('dialog').getByRole('button', { name: 'Remove Game' }).click();
    await idle(page);
    await expect(outcome(page)).toHaveCount(1);
    await page.unroute(list);
    // The list is read every ten seconds, reconnected or not.
    if (first === 'the list') {
      await expect(page.locator('.game-row')).toHaveCount(0, { timeout: 15_000 });
    }
    await Promise.all(sockets.map((socket) => socket.close({ code: 1001 })));
    await expect(page.locator('.game-row')).toHaveCount(0);
    await expect(outcome(page)).toHaveCount(0);
    await expect(page.locator('.error-banner, .status-banner')).toHaveCount(0);
  });
}

for (const state of ['by_name', 'claimed'] as const) {
  const who = state === 'claimed' ? 'a player who joined' : 'nobody yet joined';

  test(`a creator calls off a saved game with ${who}, once asked`, async ({ page, stub }) => {
    const game = waiting({ seats: [OWN, { ...BOB, state }] });
    await stub.put(game);
    await stub.signIn(page, 'alice');
    await button(page, 'Remove Game').click();
    const question = page.getByRole('dialog');
    await expect(question).toContainText('called off for everyone invited');
    await expect(question).toContainText("can't be undone");
    // Over the whole page, and so on the screen however far that is scrolled.
    const covered = await page
      .locator('.modal-backdrop')
      .evaluate((shown) => shown.getBoundingClientRect().toJSON());
    const { width, height } = page.viewportSize()!;
    expect([covered.top, covered.left]).toEqual([0, 0]);
    expect([covered.width, covered.height]).toEqual([width, height]);
    await question.getByRole('button', { name: 'Cancel' }).click();
    await expect(question).toHaveCount(0);
    expect(await stub.said()).toEqual([]);

    const callOff = async () => {
      await button(page, 'Remove Game').click();
      await question.getByRole('button', { name: 'Remove Game' }).click();
    };
    await stub.answer({
      on: 'call_off',
      refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
    });
    await callOff();
    await expect(page.locator('body')).toContainText('The server is busy');
    await expect(row(page, 'Bob')).toBeVisible();
    await expect(page.locator('.game-row')).toHaveCount(1);

    const seats: Seat[] = [OWN, state === 'claimed' ? { ...BOB, state } : { id: 3, state: 'withdrawn' }];
    await stub.answer({
      on: 'call_off',
      then: { ...game, status: 'aborted', version: 2, seats },
      unlist: true,
    });
    await callOff();
    await expect(page.locator('.game-row')).toHaveCount(0);
    await expect(page.locator('.player-table')).toHaveCount(0);
    await expect(page.locator('.error-banner')).toHaveCount(0);
    await expect(outcome(page)).toHaveCount(0);
    expect(await stub.said()).toEqual(['call_off', 'call_off']);
  });

  test(`a call-off whose answer is lost is looked up, with ${who}`, async ({ page, stub }) => {
    const game = waiting({ seats: [OWN, { ...BOB, state }] });
    await stub.put(game);
    await stub.signIn(page, 'alice');
    const callOff = async () => {
      await button(page, 'Remove Game').click();
      await page.getByRole('dialog').getByRole('button', { name: 'Remove Game' }).click();
    };
    await loseMessage(page, false);
    await callOff();
    await idle(page);
    await expect(page.locator('.game-row')).toHaveCount(1);
    await expect(button(page, 'Remove Game')).toBeEnabled();
    expect(await stub.said()).toEqual([]);

    await loseMessage(page, true);
    await stub.answer({
      on: 'call_off',
      then: { ...game, status: 'aborted', version: 2 },
      unlist: true,
    });
    await callOff();
    await expect(page.locator('.game-row')).toHaveCount(0);
    await expect(outcome(page)).toHaveCount(0);
    expect(await stub.said()).toEqual(['call_off']);
  });
}

test('a call-off refused because the game has started shows it in play', async ({ page, stub }) => {
  await stub.put(joined());
  await page.routeWebSocket(/.*/, () => {});
  await stub.signIn(page, 'alice');
  await button(page, 'Remove Game').click();
  // It is started in another tab, which this page is not told of.
  await stub.put(playing(joined()));
  const detail = 'This game has already started.';
  await stub.answer({ on: 'call_off', refuse: { status: 400, reason: 'GAME_NOT_WAITING', detail } });
  await page.getByRole('dialog').getByRole('button', { name: 'Remove Game' }).click();
  await expect(page.locator('body')).toContainText(detail);
  await expect(page.locator('.rack-tile')).toHaveCount(3);
  await expect(button(page, 'Abort Game')).toBeEnabled();
  await expect(button(page, 'Remove Game')).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toContainText('Playing');
});

for (const player of ['alice', 'bob']) {
  test(`a game that never started is called off and one played is aborted, to ${player}`, async ({
    page,
    stub,
  }) => {
    const ended = (of: Game, version: number): Game => ({ ...of, status: 'aborted', version });
    const played = playing(joined());
    const left = played.seats.map((seat) => ({ ...seat, state: 'departed' as const }));
    await stub.put(joined());
    await stub.signIn(page, player);
    const badge = page.locator('.game-row .game-status-badge');
    for (const [game, label, result] of [
      [ended(joined(), 2), 'Called off', 'Game called off.'],
      [ended(played, 3), 'Aborted', 'Game aborted.'],
      [ended({ ...played, seats: left }, 4), 'Aborted', 'Game aborted.'],
      [ended(joined(), 5), 'Called off', 'Game called off.'],
    ] as const) {
      await stub.put(game);
      await expect(page.locator('body')).toContainText(result);
      await button(page, 'Refresh').click();
      await expect(badge).toHaveText(label);
      await expect(page.getByRole('button', { name: /^(Start Game|Abort Game|Accept|Withdraw)$/ })).toHaveCount(
        0,
      );
      await expect(page.locator('.add-seat')).toHaveCount(0);
    }
    await stub.answer({ on: 'hide', unlist: true });
    await button(page, 'Remove Game').click();
    await expect(page.locator('.game-row')).toHaveCount(0);
    await expect(page.getByRole('dialog')).toHaveCount(0);
    expect(await stub.said()).toEqual(['hide']);
  });
}

test('a note about a name does not move the buttons from under a press', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const note = page.getByText('No matching player');
  const [invite, open] = [addButton(page, 'named'), addButton(page, 'open')];
  await typedIn(page, 'named').fill('Crl');
  await expect(note).toBeVisible();
  const [before, below] = [await invite.boundingBox(), await open.boundingBox()];
  await typedIn(page, 'named').blur();
  await expect(note).toHaveCount(0);
  expect(await invite.boundingBox()).toEqual(before);
  expect(await open.boundingBox()).toEqual(below);
});

test('each row that adds a seat keeps its own text and refusal', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'New Game').click();
  const [name, address] = [typedIn(page, 'named'), typedIn(page, 'email')];
  await address.fill(ADDRESS);
  const game = waiting({ seats: [OWN, BOB] });
  await stub.answer({ on: 'create', then: game });
  await addSeat(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);
  await expect(name).toHaveValue('');
  await expect(address).toHaveValue(ADDRESS);

  const detail = "No player named 'Crl'";
  await stub.answer({ on: 'seat_added', refuse: { status: 404, reason: 'PLAYER_NOT_FOUND', detail } });
  await addSeat(page, 'named', 'Crl');
  await expect(addRow(page, 'named').getByRole('alert')).toHaveText(detail);
  await expect(problem(page)).toHaveCount(1);
  await expect(address).toHaveValue(ADDRESS);

  const seats: Seat[] = [...game.seats];
  let version = 1;
  const adds = async (seat: Seat, act: () => Promise<void>) => {
    seats.push(seat);
    version += 1;
    await stub.answer({ on: 'seat_added', then: { ...game, version, seats: [...seats] } });
    await act();
    await expect(roster(page)).toHaveCount(seats.length);
    await idle(page);
  };
  await adds({ id: 4, state: 'by_email', address: ADDRESS }, () => address.press('Enter'));
  await expect(address).toHaveValue('');
  await expect(name).toHaveValue('Crl');
  await expect(problem(page)).toHaveText([detail]);

  await adds({ id: 5, state: 'open' }, () => addSeat(page, 'open'));
  await addRow(page, 'bot').getByRole('combobox').selectOption({ label: 'Steady' });
  await adds({ id: 6, state: 'claimed', player: 'greedy' }, () => addSeat(page, 'bot'));
  await adds({ ...OWN, id: 7 }, () => addSeat(page, 'own'));
  const sent = (await stub.log()).messages.slice(1).map(({ message }) => message?.seat);
  expect(sent).toEqual([
    { kind: 'by_name', display_name: 'Crl' },
    { kind: 'by_email', email: ADDRESS },
    { kind: 'open' },
    { kind: 'bot', player_id: 'steady-v2' },
    { kind: 'own' },
  ]);

  // One table: each row on one line with nothing beyond the page's edge, and
  // the fields and the buttons in line from row to row.
  const table = page.getByRole('group', { name: 'Add new seat' });
  await expect(table.getByText('Add new seat')).toBeVisible();
  await expect(table.locator('.add-seat-who')).toHaveText(['Player', 'Email', 'Anyone', 'Bot', 'Yourself']);
  await expect(table.getByRole('button')).toHaveText(['Invite', 'Invite', 'Open seat', 'Add', 'Add']);
  const columns = new Set<string>();
  const fields = new Set<string>();
  for (const kind of ['named', 'email', 'open', 'bot', 'own'] as const) {
    const line = (await addRow(page, kind).boundingBox())!;
    const press = (await addButton(page, kind).boundingBox())!;
    const parts = await addRow(page, kind)
      .locator('.add-seat-who, input, select')
      .evaluateAll((all) => all.map((one) => one.getBoundingClientRect().toJSON()));
    expect(parts, kind).toHaveLength(kind === 'open' || kind === 'own' ? 1 : 2);
    const middle = (box: { y: number; height: number }) => box.y + box.height / 2;
    let from = line.x;
    for (const part of [...parts, press]) {
      expect(Math.abs(middle(part) - middle(press)), kind).toBeLessThan(4);
      expect(part.x, kind).toBeGreaterThanOrEqual(from);
      from = part.x + part.width;
    }
    expect(from, kind).toBeLessThanOrEqual(line.x + line.width);
    columns.add(`${press.x} ${press.width}`);
    if (parts[1]) fields.add(`${parts[1].x} ${parts[1].width}`);
  }
  expect([...columns]).toHaveLength(1);
  expect([...fields]).toHaveLength(1);
  const wide = await page.evaluate(() => {
    const { scrollWidth, clientWidth } = document.documentElement;
    return scrollWidth - clientWidth;
  });
  expect(wide).toBeLessThanOrEqual(0);
});

import { expect, Page } from '@playwright/test';
import { authTab, logOut } from './helpers';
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
  const kind = page.locator('.games-panel-detail select');
  const add = button(page, '+ Add seat');

  const named: Game = {
    ...start,
    version: 2,
    seats: [own, { id: 2, state: 'by_name', player: 'bob' }],
  };
  await stub.answer({ on: 'seat_added', then: named });
  await kind.selectOption('named');
  await page.getByPlaceholder('Player to invite').pressSequentially('Bob');
  await page.locator('.name-autocomplete-item', { hasText: 'Bob' }).click();
  await add.click();
  await expect(row(page, 'Bob')).toContainText('Invited');
  await expect(button(page, 'Start')).toBeDisabled();

  const address = 'friend@example.test';
  const emailed: Game = {
    ...named,
    version: 3,
    seats: [...named.seats, { id: 3, state: 'by_email', player: 'carol', address }],
  };
  await stub.answer({ on: 'seat_added', then: emailed });
  await kind.selectOption('email');
  await page.getByPlaceholder('Email to invite').fill(address);
  await add.click();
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
  await expect(button(page, 'Start')).toBeDisabled();

  const opened: Game = {
    ...declined,
    version: 5,
    seats: [...declined.seats, { id: 4, state: 'open' }],
  };
  await stub.answer({ on: 'seat_added', then: opened });
  await kind.selectOption('open');
  await add.click();
  await expect(page.locator('.player-table tbody tr')).toHaveCount(4);

  const carolIn: Game = {
    ...opened,
    version: 6,
    seats: [...opened.seats.slice(0, 2), { ...third, state: 'claimed' }, opened.seats[3]],
  };
  await stub.put(carolIn);
  await expect(button(page, 'Start')).toBeDisabled();
  const full: Game = {
    ...carolIn,
    version: 7,
    seats: [...carolIn.seats.slice(0, 3), { id: 4, state: 'claimed', player: 'dan' }],
  };
  await stub.put(full);
  await expect(button(page, 'Start')).toBeEnabled();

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
  await button(page, 'Start').click();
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
  await button(page, 'Start').click();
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
  await page.locator('.player-table').getByRole('button', { name: 'Reject' }).click();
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
  await page.locator('.games-panel-detail').getByRole('button', { name: 'Remove' }).click();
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
  await expect(button(page, 'Start')).toBeDisabled();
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
const line = (page: Page) => panel(page).locator('form');
const problem = (page: Page) => line(page).getByRole('alert');
const edition = (page: Page) => panel(page).getByLabel('Edition');
const hours = (page: Page) => panel(page).getByLabel('Time per move');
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

/// Asks for a seat for somebody on the panel's line.
async function invite(page: Page, kind: 'named' | 'email' | 'open', who?: string) {
  await line(page).locator('select').selectOption(kind);
  if (who) await line(page).getByRole('textbox').fill(who);
  await line(page).getByRole('button').last().click();
}
const addKind = async (page: Page, kind: 'engine' | 'own') => {
  await line(page).locator('select').selectOption(kind);
  await button(page, '+ Add seat').click();
};
/// What the server was asked to create, with each seat as its claim or `bot`.
async function created(stub: Stub) {
  const all = (await stub.log()).messages.flatMap(({ create }) => (create ? [create] : []));
  return all.map(({ seats, variant, move_time_limit_seconds }) => ({
    seats: (seats as { claim: { type: string; display_name?: string; email?: string } | null }[]).map(
      ({ claim }) => [claim?.type ?? 'bot', claim?.display_name ?? claim?.email].filter(Boolean).join(' '),
    ),
    variant,
    hours: Number(move_time_limit_seconds) / 3600,
  }));
}

test('inviting the first player creates the game in the same panel', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(page)).toContainText('Alice (you)');
  await expect(panel(page).getByRole('button', { name: 'Invite', exact: true })).toHaveCount(0);

  await addKind(page, 'engine');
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
      shown.querySelector('form')!.setAttribute('data-same', '');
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
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  await expect(roster(page).nth(0)).toContainText('greedy-v1');
  await expect(roster(page).nth(1)).toContainText(/Alice.*\(you\)/);
  await expect(roster(page).nth(2)).toContainText('Bob');
  await expect(roster(page).nth(2)).toContainText('Invited');
  expect(await created(stub)).toEqual([
    { seats: ['bot', 'creator', 'named Bob'], variant: 'german', hours: 24 },
  ]);
  await expect(line(page).getByRole('textbox')).toHaveValue('');

  await expect(edition(page)).toHaveCount(0);
  await expect(hours(page)).toHaveCount(0);
  await expect(panel(page)).toContainText('Edition: German');
  await expect(panel(page)).toContainText('Time per move: 24 hours');
  await expect(page.locator('.game-row')).toHaveCount(0);
  const isSame = async () => {
    await expect(page.locator('.game-builder[data-same] form[data-same]')).toHaveCount(1);
    expect(await place()).toEqual(before);
  };
  await isSame();

  const steps: [string, Seat[], () => Promise<void>][] = [
    [
      'seat_added',
      [BOT, OWN, BOB, { id: 4, state: 'by_email', address: ADDRESS }],
      () => invite(page, 'email', ADDRESS),
    ],
    [
      'seat_added',
      [BOT, OWN, BOB, { id: 4, state: 'by_email', address: ADDRESS }, { id: 5, state: 'open' }],
      () => invite(page, 'open'),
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
  await expect(button(page, 'Start')).toBeEnabled();
  await roster(page).nth(0).getByRole('button', { name: 'Remove' }).click();
  await expect(roster(page)).toHaveCount(1);
  await expect(button(page, 'Start')).toBeDisabled();
  await expect(panel(page)).toContainText(TOO_FEW);
  await addKind(page, 'engine');
  expect(await stub.said()).toEqual([]);

  const game = waiting({ seats: [{ ...BOT, id: 1 }, BOT] });
  await stub.answer({ on: 'create', then: game });
  await stub.answer({ on: 'start', then: playing(game) });
  await button(page, 'Start').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toContainText('greedy-v1');
  expect(await stub.said()).toEqual(['create', 'start']);
  expect((await created(stub))[0].seats).toEqual(['bot', 'bot']);

  // Leaving does not stop what was asked for, nor bring the player back.
  await button(page, 'Bot Showdown!').click();
  const second = { ...game, id: 'c' };
  await stub.answer({ on: 'create', hold: true, then: second });
  await stub.answer({ on: 'start', then: playing(second) });
  await button(page, 'Start').click();
  await expect.poll(() => stub.said()).toHaveLength(3);
  await page.locator('.game-row', { hasText: 'Dan' }).click();
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await stub.release('create');
  await expect.poll(() => stub.said()).toEqual(['create', 'start', 'create', 'start']);
  await expect(page.locator('.game-row')).toHaveCount(3);
  await expect(page.locator('.game-row-active')).toContainText('Dan');
});

test('a creator with no seat invites one player and then waits for a second', async ({
  page,
  stub,
}) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await roster(page).getByRole('button', { name: 'Remove' }).click();
  await expect(roster(page)).toHaveCount(0);

  const game = waiting({ seats: [BOB] });
  await stub.answer({ on: 'create', then: game });
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(1);
  expect((await created(stub))[0].seats).toEqual(['named Bob']);
  await expect(button(page, 'Start')).toBeDisabled();

  const bob: Seat = { ...BOB, state: 'claimed' };
  await stub.put({ ...game, version: 2, seats: [bob] });
  await expect(roster(page)).toContainText('Joined');
  await expect(button(page, 'Start')).toBeDisabled();
  await expect(panel(page)).toContainText(TOO_FEW);

  const carol: Seat = { id: 4, state: 'by_name', player: 'carol' };
  await stub.answer({ on: 'seat_added', then: { ...game, version: 3, seats: [bob, carol] } });
  await invite(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(2);
  await expect(button(page, 'Start')).toBeDisabled();
  const full: Game = { ...game, version: 4, seats: [bob, { ...carol, state: 'claimed' }] };
  await stub.put(full);
  await expect(button(page, 'Start')).toBeEnabled();
  await stub.answer({ on: 'start', then: playing(full) });
  await button(page, 'Start').click();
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
  await button(page, 'New Custom Game...').click();
  const detail = "No player named 'Bpb'";
  await stub.answer({ on: 'create', refuse: { status: 404, reason: 'PLAYER_NOT_FOUND', detail } });
  await invite(page, 'named', 'Bpb');
  await expect(problem(page)).toHaveText(detail);
  await expect(line(page).getByRole('textbox')).toHaveValue('Bpb');
  await expect(roster(page)).toHaveCount(1);
  await expect(button(page, 'Cancel')).toBeEnabled();
  await edition(page).selectOption('german');

  await stub.answer({
    on: 'create',
    then: waiting({ variant: 'german', seats: [OWN, BOB] }),
  });
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);
  await expect(problem(page)).toHaveCount(0);
  expect(await created(stub)).toEqual([
    { seats: ['creator', 'named Bpb'], variant: 'official', hours: 72 },
    { seats: ['creator', 'named Bob'], variant: 'german', hours: 72 },
  ]);
});

test('a new game nobody is invited to is dropped', async ({ page, stub }) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await line(page).getByRole('textbox').fill('Bob');
  await button(page, 'Cancel').click();
  await expect(panel(page)).toHaveCount(0);

  await button(page, 'Play Greedy Bot').click();
  await expect(line(page).getByRole('textbox')).toHaveValue('');
  await expect(roster(page)).toHaveCount(2);
  await page.locator('.game-row').click();
  await expect(panel(page)).toHaveCount(0);
  expect(await stub.said()).toEqual([]);

  await button(page, 'Play Friend').click();
  await expect(panel(page).getByRole('button', { name: 'Abort game' })).toHaveCount(0);
  await expect(panel(page).locator('.chat-input')).toHaveCount(0);
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await invite(page, 'named', 'Bob');
  await expect(panel(page).getByRole('button', { name: 'Abort game' })).toBeVisible();
  await expect(panel(page).locator('.chat-input')).toBeVisible();
  await expect(button(page, 'Cancel')).toHaveCount(0);

  // The game is an ordinary row once another is opened, and after a reload.
  await page.locator('.game-row').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row')).toHaveCount(2);
  await page.locator('.game-row', { hasText: 'Bob' }).click();
  await expect(page.locator('.game-row-active')).toContainText('Bob');
  await expect(panel(page)).toHaveCount(0);

  await button(page, 'Play Greedy Bot').click();
  await expect(roster(page)).toHaveCount(2);
  const again = await comeBack(page, stub);
  await expect(again.locator('.game-row')).toHaveCount(2);
  await expect(panel(again)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create']);
});

test('a first invitation is sent once, and answered late opens over nothing', async ({
  page,
  stub,
}) => {
  await stub.put(other());
  await stub.signIn(page, 'alice');
  await button(page, 'Play Greedy Bot').click();
  const game = waiting({ seats: [OWN, BOT, BOB] });
  await stub.answer({ on: 'create', hold: true, then: game });
  await line(page).getByRole('textbox').fill('Bob');
  await button(page, '+ Add seat').evaluate((add: HTMLButtonElement) => {
    add.click();
    add.click();
  });
  // One create, and nothing to the other game, which is still the open one.
  await expect.poll(() => stub.said()).toEqual(['create']);
  await expect(button(page, '+ Add seat')).toBeDisabled();
  await line(page).getByRole('textbox').press('Enter');
  await expect(button(page, 'Cancel')).toBeDisabled();
  await expect(button(page, 'Start')).toBeDisabled();
  await expect(edition(page)).toBeDisabled();
  await expect(hours(page)).toBeDisabled();
  for (const act of await roster(page).getByRole('button').all()) await expect(act).toBeDisabled();

  await page.locator('.game-row').click();
  await expect(panel(page)).toHaveCount(0);
  await stub.release('create');
  await expect(page.locator('.game-row')).toHaveCount(2);
  await expect(page.locator('.game-row-active')).toContainText('Dan');
  await expect(page.locator('.rack-tile')).toHaveCount(4);
  await expect(panel(page)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create']);
});

test('a declined seat and a withdrawn one are told apart', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Greedy Bot').click();
  await expect(roster(page).filter({ hasText: 'Joined' })).toHaveCount(2);
  const carol: Seat = { id: 4, state: 'by_name', player: 'carol' };
  const game = waiting({ seats: [OWN, BOT, BOB] });
  await stub.answer({ on: 'create', then: game });
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  await stub.answer({ on: 'seat_added', then: { ...game, version: 2, seats: [...game.seats, carol] } });
  await invite(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(4);
  await expect(button(page, 'Start')).toBeDisabled();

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
  await expect(button(page, 'Start')).toBeEnabled();
});

test('a game whose only invited player declines stays', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  const bob: Seat = { ...BOB, id: 2 };
  const game = waiting({ seats: [OWN, bob] });
  await stub.answer({ on: 'create', then: game });
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(2);

  const declined: Seat = { ...bob, state: 'declined' };
  await stub.put({ ...game, version: 2, seats: [OWN, declined] });
  await expect(roster(page).nth(1)).toContainText('Declined');
  await expect(button(page, 'Start')).toBeDisabled();
  const carol: Seat = { id: 3, state: 'by_name', player: 'carol' };
  await stub.answer({ on: 'seat_added', then: { ...game, version: 3, seats: [OWN, declined, carol] } });
  await invite(page, 'named', 'Carol');
  await expect(roster(page)).toHaveCount(3);
  await expect(roster(page).nth(2)).toContainText('Invited');
  expect(await stub.said()).toEqual(['create', 'seat_added']);

  await expect((await comeBack(page, stub)).locator('.game-row')).toHaveCount(1);
});

test("the creator's own name is their own seat", async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await roster(page).getByRole('button', { name: 'Remove' }).click();
  await invite(page, 'named', 'Alice');
  await expect(roster(page)).toHaveCount(1);
  await expect(roster(page)).toContainText('Alice (you)');
  await expect(line(page).getByRole('textbox')).toHaveValue('');
  await invite(page, 'named', 'aLiCe');
  await expect(roster(page).filter({ hasText: '(you)' })).toHaveCount(2);
  expect(await stub.said()).toEqual([]);

  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, { ...OWN, id: 2 }, BOB] }) });
  await invite(page, 'named', 'Bob');
  await expect(roster(page)).toHaveCount(3);
  expect((await created(stub)).map(({ seats }) => seats)).toEqual([
    ['creator', 'named Alice', 'named Bob'],
  ]);
});

test('a first invitation whose answer is lost is not sent again by itself', async ({
  page,
  stub,
}) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await page.route(
    /\/games$/,
    async (route) => {
      // Only the browser takes the server's address for the stub's.
      const taken = await route.fetch({ url: `${STUB_URL}/games` });
      expect(taken.status()).toBe(200);
      await route.abort();
    },
    { times: 1 },
  );
  await invite(page, 'named', 'Bob');
  await expect(problem(page)).toContainText('The invitation may have been sent');
  // The server answers again, and the list with it.
  await expect(page.locator('.game-row', { hasText: 'Bob' })).toBeVisible();
  await expect(panel(page)).toBeVisible();
  await expect(line(page).getByRole('textbox')).toHaveValue('Bob');
  await expect(problem(page)).toContainText('The invitation may have been sent');
  await expect(roster(page)).toHaveCount(1);
  expect(await stub.said()).toEqual(['create']);
});

test('a first invitation the server was too busy for can be sent again', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  await stub.answer({
    on: 'create',
    refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
  });
  let lists = 0;
  page.on('request', (sent) => {
    if (sent.method() === 'GET' && /\/games$/.test(sent.url())) lists += 1;
  });
  await invite(page, 'named', 'Bob');
  await expect(problem(page)).toContainText('busy');
  await expect(problem(page)).toContainText('Try again');
  // Sooner than the list is read by itself.
  await expect.poll(() => lists, { timeout: 2_000 }).toBeGreaterThan(0);
  await expect(page.locator('.game-row')).toHaveCount(0);
  await expect(line(page).getByRole('textbox')).toHaveValue('Bob');

  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, BOB] }) });
  await button(page, '+ Add seat').click();
  await expect(roster(page)).toHaveCount(2);
  await expect(problem(page)).toHaveCount(0);
  expect(await stub.said()).toEqual(['create', 'create']);
});

test('a game created but not started is started by the next press', async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  await button(page, 'Bot Showdown!').click();
  const game = waiting({ seats: [{ ...BOT, id: 1 }, BOT] });
  await stub.answer({ on: 'create', then: game });
  await stub.answer({
    on: 'start',
    refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
  });
  await button(page, 'Start').click();
  await expect(page.locator('.error-banner')).toContainText('busy');
  await expect(panel(page).getByRole('button', { name: 'Abort game' })).toBeVisible();
  await expect(button(page, 'Start')).toBeEnabled();

  await stub.answer({ on: 'start', then: playing(game) });
  await button(page, 'Start').click();
  await expect(panel(page)).toHaveCount(0);
  await expect(page.locator('.game-row-active')).toBeVisible();
  expect(await stub.said()).toEqual(['create', 'start', 'start']);
});

test('an open seat or an email can be the first to create the game', async ({ page, stub }) => {
  await stub.signIn(page, 'alice');
  await button(page, 'Play Stranger').click();
  await stub.answer({ on: 'create', then: waiting({ seats: [OWN, { id: 2, state: 'open' }] }) });
  await button(page, '+ Add seat').click();
  await expect(roster(page).nth(1)).toContainText('Open seat');

  await button(page, 'Play Friend').click();
  const emailed: Seat = { id: 2, state: 'by_email', address: ADDRESS };
  await stub.answer({ on: 'create', then: waiting({ id: 'c', seats: [OWN, emailed] }) });
  await invite(page, 'email', ADDRESS);
  await expect(roster(page).nth(1)).toContainText(ADDRESS);
  expect((await created(stub)).map(({ seats }) => seats)).toEqual([
    ['creator', 'open'],
    ['creator', `email ${ADDRESS}`],
  ]);
});

test("a bot's name typed as a person's adds its seat and sends nothing", async ({ page, stub }) => {
  await nameBot(stub);
  await stub.signIn(page, 'alice');
  await button(page, 'Play Friend').click();
  const typed = line(page).getByRole('textbox');
  await typed.fill('Greedy-v1 (bot)');
  // By the key: on a phone the names offered lie over the button.
  await typed.press('Enter');
  await expect(roster(page)).toHaveCount(2);
  await expect(roster(page).nth(1)).toContainText('Greedy-v1');
  await expect(roster(page).nth(1)).not.toContainText('(bot)');
  await expect(roster(page).nth(1)).toContainText('Joined');
  await expect(roster(page).nth(1).getByTitle('Bot')).toBeVisible();
  await expect(typed).toHaveValue('');
  await expect(button(page, 'Cancel')).toBeVisible();
  expect(await stub.said()).toEqual([]);

  const game = waiting({ seats: [OWN, BOT] });
  await stub.answer({ on: 'create', then: game });
  await stub.answer({ on: 'start', then: playing(game) });
  await button(page, 'Start').click();
  await expect(page.locator('.game-row-active')).toBeVisible();
  expect(await stub.said()).toEqual(['create', 'start']);
  expect((await created(stub)).map(({ seats }) => seats)).toEqual([
    ['creator', 'named Greedy-v1 (bot)'],
  ]);
});

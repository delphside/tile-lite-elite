import { expect, Page } from '@playwright/test';
import { logOut } from './helpers';
import { BUSY, Game, PLAYED, test } from './stub';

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

/// Alice's game with a seat whose invitation was emailed, and is one account's
/// once that has claimed its link.
const emailed = (player?: string): Game =>
  waiting({
    version: player ? 2 : 1,
    seats: [
      { id: 1, state: 'claimed', player: 'alice' },
      { id: 2, state: 'by_email', player, address: 'somebody@example.test' },
    ],
  });
const accepted = (player: string): Game =>
  waiting({
    version: 3,
    seats: [
      { id: 1, state: 'claimed', player: 'alice' },
      { id: 2, state: 'claimed', player },
    ],
  });
const LINK = { id: 'link', inviter: 'alice', game: 'a', seat: 2 };
const card = (page: Page) => page.locator('.modal-card', { has: page.locator('.modal-title') });

test('a used link is unavailable to others and opens for its own account', async ({
  page,
  stub,
}) => {
  await stub.put(emailed('bob'));
  await stub.link(LINK);
  await stub.signIn(page, 'carol');
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('This invitation from Alice is no longer available');
  await expect(card(page)).not.toContainText('Bob');
  await expect(button(page, 'Accept')).toHaveCount(0);
  await button(page, 'Dismiss').click();
  expect(await stub.said()).toEqual([]);

  await logOut(page);
  await stub.followLink(page, 'link');
  await stub.signInHere(page, 'bob');
  await expect(card(page)).toContainText('Alice invited you to play');
  await expect(card(page)).toContainText('1 of 2 seats taken');
  // It is his already, so there is nothing to put off.
  await expect(button(page, 'Decide later')).toHaveCount(0);
  await stub.answer({ on: 'invitation_accepted', then: accepted('bob') });
  await card(page).getByRole('button', { name: 'Accept' }).click();
  await expect(card(page)).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
  expect(await stub.said()).toEqual(['invitation_accepted']);

  // The email clicked again, once he has the seat, opens the game.
  await stub.followLink(page, 'link');
  await expect(card(page)).toContainText('You have already accepted this invitation.');
  await expect(button(page, 'Accept')).toHaveCount(0);
  await button(page, 'Open the game').click();
  await expect(card(page)).toHaveCount(0);
  await expect(row(page, 'Bob')).toContainText('(you)');
});

for (const { status, why } of [
  { status: 'aborted', why: "Alice's game has been called off." },
  { status: 'active', why: "Alice's game has already started." },
] as const) {
  test(`a link to a game that is ${status} says so`, async ({ page, stub }) => {
    await stub.put({ ...emailed(), status });
    await stub.link(LINK);
    await stub.followLink(page, 'link');
    await expect(page.locator('.auth-panel')).toContainText(why);
    await stub.signInHere(page, 'bob');
    await expect(card(page)).toContainText(why);
    await button(page, 'Dismiss').click();
    await expect(card(page)).toHaveCount(0);
  });
}

test('a link answers its own seat, and answers again where the first try failed', async ({
  page,
  stub,
}) => {
  // Bob is asked twice into one game: by name, and by the link he follows.
  const twice = (player?: string): Game =>
    waiting({
      version: player ? 2 : 1,
      seats: [
        { id: 1, state: 'claimed', player: 'alice' },
        { id: 2, state: 'by_name', player: 'bob' },
        { id: 3, state: 'by_email', player },
      ],
    });
  await stub.put(twice());
  await stub.link({ ...LINK, seat: 3 });
  await stub.followLink(page, 'link');
  await stub.signInHere(page, 'bob');
  await stub.answer({ on: 'claim', then: twice('bob') });
  await stub.answer({
    on: 'invitation_declined',
    refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
  });
  await button(page, 'Decline').click();
  await expect(card(page).locator('.error-banner')).toContainText('The server is busy');
  await expect(button(page, 'Decide later')).toHaveCount(0);
  const [alice, named, linked] = twice('bob').seats;
  const spent = { ...linked, state: 'declined' as const };
  await stub.answer({
    on: 'invitation_declined',
    then: { ...twice('bob'), version: 3, seats: [alice, named, spent] },
  });
  await button(page, 'Decline').click();
  await expect(card(page)).toHaveCount(0);
  const { messages } = await stub.log();
  expect(messages.map(({ claim, message }) => claim ?? message)).toEqual([
    'link',
    { kind: 'invitation_declined', seat: 3 },
    { kind: 'invitation_declined', seat: 3 },
  ]);
});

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
  await expect(page.locator('.auth-form')).toBeVisible();
  await expect(page.locator('body')).not.toContainText('Alice invited you');
  server = 'busy';
  await expect(page.locator('body')).toContainText('The server is busy', { timeout: 15_000 });
  server = 'back';
  await expect(page.locator('body')).toContainText('Alice invited you to play');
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
  await expect(page.locator('body')).toContainText('The server is busy');
  await stub.signInHere(page, 'bob');
  await expect(card(page)).toContainText('The server is busy');
  await button(page, 'Dismiss').click();
  await expect(card(page)).toHaveCount(0);
  // The visit signed out, and Bob's, which was put away, are both over.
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

for (const { answer, sends } of [
  { answer: 'Accept', sends: ['claim link', 'invitation_accepted'] },
  { answer: 'Decline', sends: ['claim link', 'invitation_declined'] },
  { answer: 'Decide later', sends: ['claim link'] },
  { answer: 'Close without answering', sends: [] },
]) {
  test(`a link is claimed only by an answer: ${answer}`, async ({ page, stub }) => {
    await stub.put(emailed());
    await stub.link(LINK);
    await stub.followLink(page, 'link');
    // What it is, before anybody has signed in.
    await expect(page.locator('.auth-panel')).toContainText('Alice invited you');
    await stub.signInHere(page, 'bob');
    await expect(card(page)).toContainText('Alice invited you to play');
    await expect(card(page)).toContainText('1 of 2 seats taken');
    expect(await stub.said()).toEqual([]);

    if (sends.length > 0) await stub.answer({ on: 'claim', then: emailed('bob') });
    if (answer === 'Accept') {
      await stub.answer({ on: 'invitation_accepted', then: accepted('bob') });
    } else if (answer === 'Decline') {
      const spent = accepted('bob');
      spent.seats[1].state = 'declined';
      await stub.answer({ on: 'invitation_declined', then: spent });
    }
    await card(page).getByRole('button', { name: answer }).click();
    await expect(card(page)).toHaveCount(0);
    expect(await stub.said()).toEqual(sends);
    expect(new URL(page.url()).search).toBe('');

    if (answer === 'Accept') {
      await expect(row(page, 'Bob')).toContainText('(you)');
    } else {
      // Put off, it waits in the list; otherwise nothing does.
      await button(page, 'Refresh').click();
      await expect(page.locator('.game-row-invite-actions')).toHaveCount(
        answer === 'Decide later' ? 1 : 0,
      );
    }
  });
}

test('a link somebody else claims first is refused in words', async ({ page, stub }) => {
  await stub.put(emailed());
  await stub.link(LINK);
  await stub.followLink(page, 'link');
  await stub.signInHere(page, 'bob');
  await stub.answer({
    on: 'claim',
    refuse: {
      status: 400,
      reason: 'INVITATION_NOT_AVAILABLE',
      detail: 'This invitation is no longer available.',
    },
  });
  await card(page).getByRole('button', { name: 'Accept' }).click();
  await expect(card(page).locator('.error-banner')).toHaveText(
    'This invitation is no longer available.',
  );
  expect(await stub.said()).toEqual(['claim link']);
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

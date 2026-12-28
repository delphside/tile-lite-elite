import { expect } from '@playwright/test';
import { logOut } from './helpers';
import {
  BUSY,
  drawn,
  Game,
  holds,
  JUST_PLAYED,
  Move,
  PLAYED,
  rack,
  record,
  square,
  stage,
  STAGED,
  test,
} from './stub';

/// The board, the rack and playback against a scripted server (#71 WP B): what
/// the client draws when states arrive late, together, twice or not at all,
/// which a real server cannot be made to do on cue. The rules are 71-07's.

const CAT: Move = { seat: 0, kind: 'place', word: 'CAT', x: 6, y: 7, score: 10 };
const CATS: Move = { seat: 1, kind: 'place', word: 'CATS', x: 6, y: 7, score: 6 };
const DOGS: Move = { seat: 0, kind: 'place', word: 'DOGS', x: 9, y: 4, down: true, score: 8 };
const TO: Move = { seat: 1, kind: 'place', word: 'TO', x: 8, y: 7, down: true, score: 2 };
const FAR_DOG: Move = { seat: 1, kind: 'place', word: 'DOG', x: 1, y: 1, score: 5 };

/// Alice against Bob, in play, with Alice on turn.
function game(over: Partial<Game> = {}): Game {
  return {
    id: 'a',
    status: 'active',
    creator: 'alice',
    current_seat: 0,
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'DOATSEG' },
      { id: 2, state: 'playing', player: 'bob', rack: 'EEEEEEE' },
    ],
    moves: [],
    ...over,
  };
}

/// Every move is held for 600 ms, less what drawing it may eat.
const HOLD_AT_LEAST = 500;

const play = (page: any) => page.getByRole('button', { name: 'Play', exact: true });
const banner = (page: any) => page.locator('.preview-banner');

test('a half-built word waits in its own game while another is open', async ({ page, stub }) => {
  const a = game({ moves: [CAT, CATS] });
  const b = game({
    id: 'b',
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'TOE' },
      { id: 2, state: 'playing', player: 'carol', rack: 'EE' },
    ],
  });
  await stub.put(a);
  await stub.put(b);
  await stub.signIn(page, 'alice');
  const row = (name: string) => page.locator('.game-row', { hasText: name });
  await row('Bob').click();
  await expect(page.locator(PLAYED)).toHaveCount(4);
  await stage(page, 9, 8, 'O');
  await expect(page.locator(STAGED)).toHaveCount(1);

  const said = { ...a, version: 2, messages: [{ player: 'alice', body: 'hello' }] };
  await stub.answer({ on: 'chat_posted', hold: true, then: said });
  await page.locator('.chat-input').fill('hello');
  await page.locator('.chat-input').press('Enter');
  await expect.poll(() => stub.said()).toEqual(['chat_posted']);

  await row('Carol').click();
  await expect(page.locator(PLAYED)).toHaveCount(0);
  await expect(page.locator(STAGED)).toHaveCount(0);
  expect(await rack(page)).toBe('EOT');

  // The answer about the first game comes while the second is open.
  await record(page);
  const answered = page.waitForResponse((response) => response.url().endsWith('.a/messages'));
  await stub.release('chat_posted');
  await (await answered).finished();
  await stub.put({ ...b, version: 2, messages: [{ player: 'carol', body: 'still here' }] });
  await expect(page.locator('.chat-message-body')).toHaveText(['still here']);
  expect((await drawn(page)).map(({ played, rack }) => ({ played, rack }))).toEqual([
    { played: 0, rack: 3 },
  ]);

  await row('Bob').click();
  await expect(square(page, 9, 8)).toHaveClass(/board-cell-staged/);
  await expect(page.locator('.chat-message-body')).toHaveText(['hello']);
});

test('a word staged while waiting survives other turns and can then be played', async ({
  page,
  stub,
}) => {
  const seats: Game['seats'] = [
    { id: 1, state: 'playing', player: 'alice', rack: 'DOATSEG' },
    { id: 2, state: 'playing', player: 'bob', rack: 'EEEEEEE' },
    { id: 3, state: 'playing', player: 'carol', rack: 'EEEEEEE' },
  ];
  const waiting = game({ seats, moves: [CAT], current_seat: 1 });
  await stub.put(waiting);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);

  const before = await rack(page);
  const tiles = page.locator('.rack-tile');
  await tiles.first().dragTo(tiles.nth(4));
  const order = await rack(page);
  expect(order).not.toBe(before);
  await stage(page, 9, 7, 'S');
  await expect(banner(page)).toContainText('CATS for');
  await expect(play(page)).toBeDisabled();

  const chatted = { ...waiting, version: 2, messages: [{ player: 'bob', body: 'thinking' }] };
  await stub.put(chatted);
  await expect(page.locator('.chat-message-body')).toHaveText(['thinking']);
  const passed: Game = {
    ...chatted,
    version: 3,
    current_seat: 2,
    moves: [CAT, { seat: 1, kind: 'pass' }],
  };
  await stub.put(passed);
  await expect(page.locator('.rack-score-active')).toContainText('C');
  const onTurn: Game = {
    ...passed,
    version: 4,
    current_seat: 0,
    moves: [...passed.moves!, { ...FAR_DOG, seat: 2 }],
  };
  await stub.put(onTurn);
  await expect(page.locator(PLAYED)).toHaveCount(6);
  await expect(square(page, 9, 7)).toHaveClass(/board-cell-staged/);
  expect(await rack(page)).toBe(order);
  await expect(play(page)).toBeEnabled();

  const played: Game = {
    ...onTurn,
    version: 5,
    current_seat: 1,
    seats: [{ ...seats[0], rack: 'DOATEG' }, seats[1], seats[2]],
    moves: [...onTurn.moves!, { ...CATS, seat: 0 }],
  };
  await stub.answer({ on: 'place', then: played });
  await record(page);
  await play(page).click();
  await expect(page.locator(JUST_PLAYED)).toHaveCount(1);
  // The socket says the same again, and then something else, so that the
  // repeat is known to have been read.
  await stub.frame(played);
  await stub.put({
    ...played,
    version: 6,
    messages: [...played.messages!, { player: 'bob', body: 'nice' }],
  });
  await expect(page.locator('.chat-message-body')).toHaveCount(2);
  await expect(page.locator(PLAYED)).toHaveCount(7);
  await expect(page.locator(STAGED)).toHaveCount(0);
  await expect(square(page, 9, 7)).toHaveClass(/board-cell-last-move/);
  const counts = (await drawn(page)).map((picture) => picture.played);
  expect(counts.filter((count, i) => count !== counts[i - 1])).toEqual([6, 7]);
});

test('a staged word is marked when illegal and returned when its cell is taken', async ({
  page,
  stub,
}) => {
  const start = game({ moves: [CAT], current_seat: 1 });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  const order = await rack(page);
  await stage(page, 9, 7, 'S');
  await square(page, 9, 8).click();
  await page.keyboard.press('O');
  await expect(page.locator(STAGED)).toHaveCount(2);
  await expect(page.locator('.preview-banner:not(.preview-banner-error)')).toContainText('SO for');

  // Bob plays under it, and it now runs into his word.
  const under: Game = {
    ...start,
    version: 2,
    moves: [CAT, { seat: 1, kind: 'place', word: 'DOG', x: 9, y: 9, down: true, score: 5 }],
  };
  await stub.put(under);
  await expect(page.locator('.preview-banner-error')).toBeVisible();
  await expect(page.locator(STAGED)).toHaveCount(2);

  // Then a play takes one of its squares.
  await stub.put({ ...under, version: 3, moves: [...under.moves!, CATS] });
  await expect(page.locator(PLAYED)).toHaveCount(7);
  await expect(page.locator(STAGED)).toHaveCount(0);
  await expect(page.locator('.rack-tile-used')).toHaveCount(0);
  expect(await rack(page)).toBe(order);
});

test('a refused play keeps the word and is sent once', async ({ page, stub }) => {
  const start = game({ moves: [CAT] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 9, 7, 'S');
  await stub.answer({
    on: 'place',
    hold: true,
    refuse: { status: 400, reason: 'MOVE_REFUSED', detail: 'CATS is not to be played today.' },
  });
  await play(page).click();
  await expect(play(page)).toBeDisabled();
  await play(page).click({ force: true });
  // Enter plays too, and by the same rule.
  await page.locator('.workspace-main').press('Enter');
  await stub.release('place');
  await expect(banner(page)).toContainText('CATS is not to be played today.');
  expect(await stub.said()).toEqual(['place']);
  await expect(square(page, 9, 7)).toHaveClass(/board-cell-staged/);

  // Changing the word puts the refusal away.
  await square(page, 9, 8).click();
  await page.keyboard.press('O');
  await expect(banner(page)).toContainText('SO for');
  await stub.answer({
    on: 'place',
    then: {
      ...start,
      version: 2,
      current_seat: 1,
      seats: [{ ...start.seats[0], rack: 'DATEG' }, start.seats[1]],
      moves: [CAT, { seat: 0, kind: 'place', word: 'SO', x: 9, y: 7, down: true, score: 9 }],
    },
  });
  await play(page).click();
  await expect(page.locator(PLAYED)).toHaveCount(5);
  await expect(page.locator(STAGED)).toHaveCount(0);
  expect(await stub.said()).toEqual(['place', 'place']);
});

test('a reconnect shows every missed move at once and ignores a late older state', async ({
  page,
  stub,
}) => {
  const start = game({ moves: [CAT] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await record(page);

  await stub.down(true);
  await stub.close('a', 1001);
  const missed = { ...start, version: 5, moves: [CAT, CATS, DOGS, TO] };
  await stub.put(missed);
  await stub.down(false);
  await expect(page.locator(PLAYED)).toHaveCount(8, { timeout: 15_000 });
  // The game may have been read again before the socket was opened again, and
  // the late state is to come down the socket.
  await expect.poll(async () => (await stub.log()).sockets, { timeout: 15_000 }).toBe(2);

  await stub.frame({ ...start, version: 3, moves: [CAT, CATS] });
  await stub.put({ ...missed, version: 6, messages: [{ player: 'bob', body: 'back?' }] });
  await expect(page.locator('.chat-message-body')).toHaveText(['back?']);
  await expect(page.locator(PLAYED)).toHaveCount(8);
  const counts = (await drawn(page)).map((picture) => picture.played);
  expect(counts.filter((count, i) => count !== counts[i - 1])).toEqual([3, 8]);
});

test('moves arriving together are shown one at a time before staging is allowed', async ({
  page,
  stub,
}) => {
  const start = game({ moves: [CAT, CATS] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  // A game just opened is drawn whole.
  await expect(page.locator(PLAYED)).toHaveCount(4);
  await record(page);
  await stub.put({
    ...start,
    version: 2,
    moves: [CAT, CATS, { ...DOGS, seat: 1 }, TO, FAR_DOG],
  });
  await expect(page.locator(PLAYED)).toHaveCount(11);
  await expect(page.locator('.board-cell-clickable').first()).toBeVisible();

  expect(await drawn(page)).toEqual([
    { played: 4, marked: 1, rack: 7, canStage: true, scores: '10 6' },
    { played: 7, marked: 3, rack: 7, canStage: false, scores: '10 14' },
    { played: 8, marked: 1, rack: 7, canStage: false, scores: '10 16' },
    { played: 11, marked: 3, rack: 7, canStage: true, scores: '10 21' },
  ]);
  for (const hold of (await holds(page)).slice(1)) expect(hold).toBeGreaterThan(HOLD_AT_LEAST);
  await stage(page, 9, 8, 'O');
  await expect(page.locator(STAGED)).toHaveCount(1);
});

test('a game that ends is played out to its final scores', async ({ page, stub }) => {
  const start = game({ moves: [CAT], current_seat: 1 });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 6, 8, 'O');
  await expect(page.locator(STAGED)).toHaveCount(1);
  await stub.rating({ player: 'alice', game: 'other', before: 1400, after: 1500 });
  await stub.rating({ player: 'alice', game: 'a', before: 1500, after: 1488 });
  await record(page);
  await stub.put({
    ...start,
    status: 'finished',
    version: 2,
    winner_seat: 1,
    final_bonus: [1, 9],
    bag: 0,
    seats: [start.seats[0], { ...start.seats[1], rack: '' }],
    moves: [
      CAT,
      CATS,
      { ...FAR_DOG, seat: 1 },
      { seat: 0, kind: 'rack_adjustment', score: -9 },
      { seat: 1, kind: 'rack_adjustment', score: 9 },
    ],
  });
  await expect(page.locator('.game-over-banner')).toContainText('Bob won');
  await expect(page.locator('.game-over-banner')).toContainText('9-point bonus');
  await expect(page.locator('.rating-delta-down')).toHaveText('Your rating: 1500 → 1488 (-12)');
  await expect(page.locator(STAGED)).toHaveCount(0);

  const pictures = await drawn(page);
  const scores = pictures.map((picture) => picture.scores);
  expect(scores.filter((score, i) => score !== scores[i - 1])).toEqual([
    '10 0',
    '10 6',
    '10 11',
    '1 11',
    '1 20',
  ]);
  // The mark stays on the last play: counting tiles is not a turn.
  expect(pictures.at(-1)).toMatchObject({ played: 7, marked: 3 });
  await expect(square(page, 1, 1)).toHaveClass(/board-cell-last-move/);
});

test('a player with two seats sees both racks and which seat is on turn', async ({
  page,
  stub,
}) => {
  await stub.name('greedy', 'Greedy (bot)');
  const start = game({
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'CATS' },
      { id: 2, state: 'playing', player: 'greedy', rack: 'EEEEE' },
      { id: 3, state: 'playing', player: 'alice', rack: 'DOG' },
    ],
  });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(banner(page)).toContainText('Your turn, as Alice 1');
  await expect(page.locator('.rack-owner')).toHaveText('Alice 1');
  expect((await rack(page)).split('').sort().join('')).toBe('ACST');
  await expect(page.locator('.other-rack')).toHaveCount(1);
  await expect(page.locator('.other-rack-name')).toHaveText('Alice 3');
  await expect(page.locator('.other-rack-tile')).toHaveText(['D', 'G', 'O']);
  await expect(page.locator('.player-table-tiles')).toHaveText(['4 tiles', '5 tiles', '3 tiles']);

  await stage(page, 6, 7, 'CAT');
  const played: Game = {
    ...start,
    version: 2,
    current_seat: 1,
    seats: [{ ...start.seats[0], rack: 'S' }, start.seats[1], start.seats[2]],
    moves: [CAT],
  };
  await stub.answer({ on: 'place', then: played });
  await play(page).click();
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stub.put({
    ...played,
    version: 3,
    current_seat: 2,
    moves: [CAT, { ...FAR_DOG, seat: 1 }],
  });
  await expect(banner(page)).toContainText('Your turn, as Alice 3');
  await expect(page.locator('.rack-owner')).toHaveText('Alice 3');
  expect((await rack(page)).split('').sort().join('')).toBe('DGO');
  await expect(page.locator('.other-rack-name')).toHaveText('Alice 1');
});

test("the player's own move is held as long as any, whatever was being shown", async ({
  page,
  stub,
}) => {
  const start = game({ current_seat: 1 });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator('.board-cell-clickable').first()).toBeVisible();
  await record(page);
  await stub.put({ ...start, version: 2, moves: [FAR_DOG] });
  await expect(page.locator(PLAYED)).toHaveCount(3);
  // Part way through that move's hold, her own arrives with the reply to it.
  await page.waitForTimeout(400);
  await stub.put({
    ...start,
    version: 4,
    moves: [FAR_DOG, CAT, { ...CATS, seat: 1 }],
  });
  await expect(page.locator(PLAYED)).toHaveCount(7);
  expect((await drawn(page)).map((picture) => picture.played)).toEqual([0, 3, 6, 7]);
  const [, , own] = await holds(page);
  expect(own).toBeGreaterThan(HOLD_AT_LEAST);
});

test('a word started before the last one is answered is kept', async ({ page, stub }) => {
  const start = game({ moves: [CAT] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 9, 7, 'S');
  await stub.answer({ on: 'place', hold: true });
  await play(page).click();
  await expect.poll(() => stub.said()).toEqual(['place']);
  // The socket is quicker than the answer.
  const played: Game = {
    ...start,
    version: 2,
    current_seat: 1,
    seats: [{ ...start.seats[0], rack: 'DOATEG' }, start.seats[1]],
    moves: [CAT, { ...CATS, seat: 0 }],
  };
  await stub.put(played);
  await expect(page.locator(PLAYED)).toHaveCount(4);
  await expect(page.locator(STAGED)).toHaveCount(0);
  await stage(page, 9, 8, 'O');
  await expect(page.locator(STAGED)).toHaveCount(1);
  await stub.release('place');
  await expect(page.locator('.status-strip')).not.toContainText('Working');
  await expect(page.locator(STAGED)).toHaveCount(1);
});

test('a pass keeps the word on the board and an exchange ends the choice', async ({
  page,
  stub,
}) => {
  const start = game({ moves: [CAT] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 9, 7, 'S');
  const pass: Move = { seat: 0, kind: 'pass' };
  const passed: Game = { ...start, version: 2, current_seat: 1, moves: [CAT, pass] };
  await stub.answer({ on: 'pass', then: passed });
  const button = (name: string | RegExp) => page.getByRole('button', { name, exact: true });
  await button('Pass').click();
  await expect(page.locator('.rack-score-active')).toContainText('B');
  await expect(page.locator('.status-strip')).not.toContainText('Working');
  await expect(square(page, 9, 7)).toHaveClass(/board-cell-staged/);

  const back: Game = {
    ...passed,
    version: 3,
    current_seat: 0,
    moves: [...passed.moves!, { ...pass, seat: 1 }],
  };
  await stub.put(back);
  await button('Exchange').click();
  await page.locator('.rack-tile').first().click();
  // The tiles drawn are the letters given back, so the rack is as it was.
  await stub.answer({
    on: 'exchange',
    then: {
      ...back,
      version: 4,
      current_seat: 1,
      moves: [...back.moves!, { seat: 0, kind: 'exchange' }],
    },
  });
  await button('Confirm Exchange (1)').click();
  await expect(button('Pass')).toBeVisible();
  await expect(button('Cancel')).toHaveCount(0);
});

test('a word that ended does not come back with the same letters', async ({ page, stub }) => {
  const start = game({ moves: [CAT], current_seat: 1 });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 9, 7, 'S');
  await expect(page.locator(STAGED)).toHaveCount(1);
  const without = { ...start.seats[0], rack: 'DOATEG' };
  await stub.put({ ...start, version: 2, seats: [without, start.seats[1]] });
  await expect(page.locator(STAGED)).toHaveCount(0);
  await expect(page.locator('.rack-tile')).toHaveCount(6);
  await stub.put({ ...start, version: 3 });
  await expect(page.locator('.rack-tile')).toHaveCount(7);
  await expect(page.locator(STAGED)).toHaveCount(0);
});

test('a play stands when the list cannot be read after it', async ({ page, stub }) => {
  const start = game({ moves: [CAT] });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await stage(page, 9, 7, 'S');
  await stub.busyLists(true);
  await stub.answer({
    on: 'place',
    then: { ...start, version: 2, current_seat: 1, moves: [CAT, { ...CATS, seat: 0 }] },
  });
  const listed = page.waitForResponse((answer) => answer.url().endsWith('/games'));
  await play(page).click();
  expect((await listed).status()).toBe(503);
  await expect(page.locator('.status-strip')).not.toContainText('Working');
  await expect(page.locator(PLAYED)).toHaveCount(4);
  await expect(page.locator('body')).not.toContainText('The server is busy');
});

test('a game the server is too busy to send again stays open', async ({ page, stub }) => {
  await stub.put(game({ moves: [CAT] }));
  await stub.signIn(page, 'alice');
  await expect(page.locator(PLAYED)).toHaveCount(3);
  await page.route(/\/games\/[^/]+$/, (route) =>
    route.fulfill({
      status: 429,
      headers: { 'access-control-allow-origin': '*' },
      contentType: 'application/json',
      body: JSON.stringify({ status: 429, detail: 'Too many requests.', reason: 'RATE_LIMITED' }),
    }),
  );
  await page.locator('.game-row').click();
  await expect(page.locator('body')).toContainText('Too many requests.');
  await expect(page.locator(PLAYED)).toHaveCount(3);
});

test('resigning gives up the seat it was asked for, whatever moves meanwhile', async ({
  page,
  stub,
}) => {
  const start = game({
    current_seat: 1,
    seats: [
      { id: 1, state: 'playing', player: 'alice', rack: 'CATS' },
      { id: 2, state: 'playing', player: 'bob', rack: 'EEEEE' },
      { id: 3, state: 'playing', player: 'alice', rack: 'DOG' },
    ],
  });
  await stub.put(start);
  await stub.signIn(page, 'alice');
  // Her third seat plays next, so it is the one shown until she picks the first.
  await page.locator('.other-rack').click();
  await page.getByRole('button', { name: 'Resign', exact: true }).click();
  const dialog = page.locator('.modal-card');
  await expect(dialog).toContainText('Alice 1 leaves the game');

  await stub.put({ ...start, version: 2, current_seat: 2, moves: [{ seat: 1, kind: 'pass' }] });
  await expect(page.locator('.rack-owner')).toHaveText('Alice 3');
  await expect(dialog).toContainText('Alice 1 leaves the game');
  await stub.answer({ on: 'resign', hold: true });
  await dialog.getByRole('button', { name: 'Yes, resign' }).click();
  await expect.poll(async () => (await stub.log()).messages.map((sent) => sent.message)).toEqual([
    { kind: 'resign', seat: 0 },
  ]);
});

test('Enter presses the button it is on rather than playing the word', async ({ page, stub }) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  await stage(page, 7, 7, 'DO');
  await page.getByRole('button', { name: 'Resign', exact: true }).click();
  const dialog = page.locator('.modal-card');
  // The dialog opens with Cancel ready, so Enter alone does no harm.
  await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
  // Nor do the keys reach the word behind it from anywhere else in the dialog.
  await dialog.locator('.modal-copy').click();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Backspace');
  await dialog.getByRole('button', { name: 'Cancel' }).focus();
  await page.keyboard.press('Enter');
  await expect(dialog).toHaveCount(0);
  expect(await stub.said()).toEqual([]);
  await expect(page.locator(STAGED)).toHaveCount(2);

  await page.getByRole('button', { name: 'Clear', exact: true }).focus();
  await page.keyboard.press('Enter');
  await expect(page.locator(STAGED)).toHaveCount(0);

  await stage(page, 7, 7, 'DO');
  await stub.answer({ on: 'pass', hold: true });
  await page.getByRole('button', { name: 'Pass', exact: true }).focus();
  await page.keyboard.press('Enter');
  await expect.poll(() => stub.said()).toEqual(['pass']);
});

test('the next account finds nothing of the last one, nor waits for it', async ({ page, stub }) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  await page.getByRole('button', { name: 'Play Friend' }).click();
  await page.locator('.game-builder form select').selectOption('email');
  await page.getByPlaceholder('Email to invite').fill('friend@example.test');
  await page.locator('.chat-input').fill('half a message');
  await stage(page, 7, 7, 'DO');
  await stub.answer({ on: 'place', hold: true });
  await play(page).click();
  await expect.poll(() => stub.said()).toEqual(['place']);

  await page.getByRole('button', { name: 'Log out' }).click();
  await stub.signInHere(page, 'bob');
  await expect(page.locator('.rack-tile')).toHaveCount(7);
  await expect(page.locator('.game-builder')).toHaveCount(0);
  await expect(page.locator('.chat-input')).toHaveValue('');
  // Alice's play is still unanswered.
  const friend = page.getByRole('button', { name: 'Play Friend' });
  await expect(friend).toBeEnabled({ timeout: 2000 });
  await friend.click();
  await page.locator('.game-builder form select').selectOption('email');
  await expect(page.getByPlaceholder('Email to invite')).toHaveValue('');
});

test('the latest game opens though the open seats cannot be read', async ({ page, stub }) => {
  await stub.put(game());
  await page.route(/\/open-seats$/, (route) =>
    route.fulfill({
      status: 503,
      headers: { 'access-control-allow-origin': '*' },
      json: { title: 'Busy', detail: 'Busy', status: 503, reason: 'SERVICE_BUSY' },
    }),
  );
  await stub.signIn(page, 'alice');
  await expect(page.locator('.rack-tile')).toHaveCount(7);
  await expect(banner(page)).toContainText('busy');
});

test("Enter on the other rack or a blank's letter does that and plays nothing", async ({
  page,
  stub,
}) => {
  await stub.put(
    game({
      seats: [
        { id: 1, state: 'playing', player: 'alice', rack: 'CAT?' },
        { id: 2, state: 'playing', player: 'bob', rack: 'EEEEE' },
        { id: 3, state: 'playing', player: 'alice', rack: 'DOG' },
      ],
    }),
  );
  await stub.signIn(page, 'alice');
  await square(page, 6, 7).click();
  await page.locator('.rack-tile', { hasText: '?' }).click();
  await page.locator('.blank-letter-button', { hasText: 'C' }).focus();
  await page.keyboard.press('Enter');
  await expect(page.locator('.blank-picker')).toHaveCount(0);
  await expect(page.locator(STAGED)).toHaveText(/c/);

  await page.locator('.other-rack').focus();
  await page.keyboard.press('Enter');
  await expect(page.locator('.rack-owner')).toHaveText('Alice 3');
  expect(await stub.said()).toEqual([]);
});

test('a refusal that comes late is not shown over another game', async ({ page, stub }) => {
  await stub.put(game());
  await stub.put(
    game({
      id: 'b',
      seats: [
        { id: 1, state: 'playing', player: 'alice', rack: 'TOE' },
        { id: 2, state: 'playing', player: 'carol', rack: 'EE' },
      ],
    }),
  );
  await stub.signIn(page, 'alice');
  const row = (name: string) => page.locator('.game-row', { hasText: name });
  await row('Bob').click();
  await stage(page, 7, 7, 'DO');
  await stub.answer({
    on: 'place',
    hold: true,
    refuse: { status: 400, reason: 'MOVE_REFUSED', detail: 'Not today.' },
  });
  await play(page).click();
  await expect.poll(() => stub.said()).toEqual(['place']);
  await row('Carol').click();
  await expect(page.locator(STAGED)).toHaveCount(0);

  const refused = page.waitForResponse((response) => response.url().endsWith('.a/messages'));
  await stub.release('place');
  await (await refused).finished();
  // Its work is over once nothing is being waited for.
  await expect(page.locator('.status-strip')).not.toContainText('Working');
  await expect(banner(page)).not.toContainText('Not today.');
  // The word is still there to be changed.
  await row('Bob').click();
  await expect(page.locator(STAGED)).toHaveCount(2);
});

test('chat the server refuses is there to send again, in its own game', async ({ page, stub }) => {
  const other = { id: 2, state: 'playing' as const, player: 'carol', rack: 'EE' };
  await stub.put(game());
  await stub.put(game({ id: 'b', seats: [game().seats[0], other] }));
  await stub.signIn(page, 'alice');
  const row = (name: string) => page.locator('.game-row', { hasText: name });
  const box = page.locator('.chat-input');
  await row('Bob').click();
  await box.fill('hello Bob');
  await stub.answer({
    on: 'chat_posted',
    hold: true,
    refuse: { status: 503, reason: 'SERVICE_BUSY', detail: 'Busy.' },
  });
  await box.press('Enter');
  await expect(box).toHaveValue('');
  await expect.poll(() => stub.said()).toEqual(['chat_posted']);
  // What is typed about one game is not said in another.
  await box.fill('and');
  await row('Carol').click();
  await expect(box).toHaveValue('');
  await box.fill('hello Carol');

  const refused = page.waitForResponse((response) => response.url().endsWith('.a/messages'));
  await stub.release('chat_posted');
  await (await refused).finished();
  await row('Bob').click();
  await expect(box).toHaveValue('hello Bob and');
  await row('Carol').click();
  await expect(box).toHaveValue('hello Carol');
});

test('a reset link that could not be asked for is not promised', async ({ page, stub }) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  await logOut(page);
  let is_busy = true;
  await page.route(/\/auth\/forgot-password$/, (route) =>
    is_busy ? route.fulfill(BUSY) : route.fulfill({ ...BUSY, status: 204, json: undefined }),
  );
  const form = page.locator('.modal-backdrop').last();
  await page.getByRole('button', { name: 'Forgot password?' }).click();
  await form.getByPlaceholder(/email/i).last().fill('alice@example.test');
  await form.getByRole('button', { name: 'Send reset link' }).click();
  await expect(form).toContainText('The server is busy');
  await expect(form).not.toContainText('on its way');
  is_busy = false;
  await form.getByRole('button', { name: 'Send reset link' }).click();
  await expect(form).toContainText('a reset link is on its way');
});

test('the Resign dialog goes when the game ends', async ({ page, stub }) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  await page.getByRole('button', { name: 'Resign', exact: true }).click();
  await expect(page.locator('.modal-card')).toBeVisible();
  await stub.put(
    game({
      version: 2,
      status: 'finished',
      winner_seat: 0,
      moves: [{ seat: 1, kind: 'resign' }],
      seats: [
        { id: 1, state: 'playing', player: 'alice', rack: 'DOATSEG' },
        { id: 2, state: 'departed', player: 'bob' },
      ],
    }),
  );
  await expect(page.locator('.modal-card')).toHaveCount(0);
});

test('a stored session answered late leaves whoever has signed in alone', async ({
  page,
  stub,
}) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route(/\/auth\/validate$/, async (route) => {
    if (route.request().method() === 'POST') await held;
    await route.continue();
  });
  await page.reload();
  await stub.signInHere(page, 'bob');
  const validated = page.waitForResponse(/\/auth\/validate$/);
  release();
  await (await validated).finished();
  await page.waitForTimeout(500);
  await expect(page.locator('body')).toContainText('Logged in as Bob');

  // Nor does it sign anybody in once they have signed out again.
  const again = new Promise<void>((resolve) => (release = resolve));
  await page.unroute(/\/auth\/validate$/);
  await page.route(/\/auth\/validate$/, async (route) => {
    if (route.request().method() === 'POST') await again;
    await route.continue();
  });
  await page.reload();
  await stub.signInHere(page, 'alice');
  await logOut(page);
  const answered = page.waitForResponse(/\/auth\/validate$/);
  release();
  await (await answered).finished();
  await page.waitForTimeout(500);
  await expect(page.locator('.auth-form')).toBeVisible();
  await expect(page.locator('body')).not.toContainText('Logged in as');
});

test('a stored session outlasts a server that is away, then busy', async ({ page, stub }) => {
  await stub.put(game());
  await stub.signIn(page, 'alice');
  const said: string[] = [];
  await page.route(/\/auth\/validate$/, async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    if (said.length === 0) {
      said.push('away');
      return route.abort();
    }
    if (said.length === 1) {
      said.push('busy');
      return route.fulfill(BUSY);
    }
    return route.continue();
  });
  await page.reload();
  const checking = page.locator('.auth-panel', { hasText: 'Still checking whether you are' });
  await expect(checking).toBeVisible();
  await expect(page.locator('body')).toContainText('Logged in as Alice', { timeout: 15_000 });
  await expect(checking).toHaveCount(0);
  expect(said).toEqual(['away', 'busy']);
});

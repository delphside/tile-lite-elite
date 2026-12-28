import { test, expect } from '@playwright/test';
import { logIn, register, uniqueName } from './helpers';

/// The add-seat form on a game that exists but has not started: a real
/// `<form>`, so a seat is added by submitting it. dioxus 0.7 suppresses a
/// form's native submit only where the handler asks (`prevent_default`), and
/// without that call the browser reloads the page and drops the request's
/// continuation: the click appears to do nothing, or signs the player out.
///
/// So this asserts both halves of what the handler owes: the seat appears, and
/// the page it appears on is the same page, not one that has been reloaded.
///
/// The seat it adds is a bot, and the game's other seat is a named invitation
/// to an account of its own. An open seat would be simpler, but a game with one
/// is offered to every other player, including the other tests running beside
/// this one.
test('the add-seat form adds a seat without reloading the page', async ({ browser }, testInfo) => {
  test.skip(testInfo.project.name !== 'chromium', 'builds its own contexts');

  const guestContext = await browser.newContext();
  const hostContext = await browser.newContext();
  const guest = await guestContext.newPage();
  const host = await hostContext.newPage();

  const guestName = uniqueName('seatgst');
  await register(guest, guestName);
  const hostName = uniqueName('seathost');
  await register(host, hostName);

  // A waiting game with one seat: the host, who has none, has invited the guest,
  // who has not accepted.
  await host.getByRole('button', { name: 'Play Friend' }).click();
  await host.locator('.game-builder').getByRole('button', { name: 'Remove' }).click();
  const field = host.locator('.name-autocomplete input').first();
  await field.click();
  await field.type(guestName, { delay: 20 });
  const suggestion = host.locator('.name-autocomplete-item', { hasText: guestName });
  await expect(suggestion).toBeVisible();
  await suggestion.click();
  await host.getByRole('button', { name: '+ Add seat' }).click();
  await expect(host.getByRole('button', { name: 'Abort game' })).toBeVisible();

  const form = host.locator('form.game-builder-add-row');
  await expect(form).toBeVisible();
  const seats = host.locator('.games-panel-detail .player-table tbody tr');
  const before = await seats.count();
  expect(before).toBe(1);

  // Survives only if the document does: a reload clears it.
  await host.evaluate(() => {
    (window as unknown as { __sameDocument: boolean }).__sameDocument = true;
  });

  await form.locator('select').selectOption('engine');
  await form.getByRole('button', { name: '+ Add seat' }).click();

  await expect(seats).toHaveCount(before + 1);
  const sameDocument = await host.evaluate(
    () => (window as unknown as { __sameDocument?: boolean }).__sameDocument === true,
  );
  expect(sameDocument, 'adding a seat must not reload the page').toBe(true);

  // GAME-3: the game is saved, though its only invitation is unanswered.
  const again = await hostContext.newPage();
  await host.close();
  await again.goto('/');
  await logIn(again, hostName);
  await expect(again.locator('.game-row')).toHaveCount(1);
  await expect(again.locator('.game-row')).toContainText(guestName);

  await hostContext.close();
  await guestContext.close();
});

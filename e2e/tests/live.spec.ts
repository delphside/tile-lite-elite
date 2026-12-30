import { test, expect } from '@playwright/test';
import { inviteByName, register, uniqueName } from './helpers';

/// Accepting an invitation must be *pushed* to the inviter (#149).
///
/// **The four-second window is the test.** The games list polls every ten
/// seconds, so a generous timeout is satisfied by the poll whether the push
/// works or not — an earlier draft used twenty-five and proved nothing. This
/// window is short enough that only a push can meet it.
///
/// Written after the owner reported acceptances not reaching the inviter until
/// he refreshed. It passes, which is itself the finding: the mechanism works on
/// a sound connection, and the reports track an unreliable wifi rather than the
/// code. Kept because it is the guard that was missing — nothing else in the
/// suite would notice if this stopped being pushed, and `startTwoPlayerGame`
/// deliberately refreshes its way past this step so it cannot.
test('an accepted invitation is pushed to the inviter', async ({ browser }, testInfo) => {
  test.skip(testInfo.project.name !== 'chromium', 'builds its own contexts');
  test.slow();

  const hostContext = await browser.newContext();
  const guestContext = await browser.newContext();
  const host = await hostContext.newPage();
  const guest = await guestContext.newPage();

  const guestName = uniqueName('guest');
  await register(guest, guestName);
  await register(host, uniqueName('host'));

  await host.getByRole('button', { name: 'New Game' }).click();
  await inviteByName(host, guestName);

  // Reaching the guest is a separate question; refreshing here keeps this test
  // about the reply.
  await expect(async () => {
    await guest.getByRole('button', { name: 'Refresh' }).click();
    await expect(guest.getByRole('button', { name: 'Accept', exact: true })).toBeVisible({
      timeout: 2_000,
    });
  }).toPass({ timeout: 30_000 });
  await guest.getByRole('button', { name: 'Accept', exact: true }).click();

  await expect(
    host.getByRole('button', { name: 'Start Game', exact: true }),
    'the inviter must be pushed the acceptance, not left for the ten-second poll',
  ).toBeEnabled({ timeout: 4_000 });

  await hostContext.close();
  await guestContext.close();
});

/// Everything a creator does to a game before its start reaches the player
/// invited as it is done (S75). As above, the short window is the test.
test('a change of terms and a call-off reach the other player at once', async ({
  browser,
}, testInfo) => {
  test.skip(testInfo.project.name !== 'chromium', 'builds its own contexts');
  test.slow();
  const pushed = { timeout: 4_000 };

  const hostContext = await browser.newContext();
  const guestContext = await browser.newContext();
  const host = await hostContext.newPage();
  const guest = await guestContext.newPage();
  const guestName = uniqueName('guest');
  await register(guest, guestName);
  const hostName = uniqueName('host');
  await register(host, hostName);
  const button = (page: typeof host, name: string) =>
    page.getByRole('button', { name, exact: true });
  const detail = guest.locator('.games-panel-detail');

  const inviteGuest = async () => {
    await button(host, 'New Game').click();
    await inviteByName(host, guestName);
    await expect(button(host, 'Start Game')).toBeDisabled();
    await expect(host.locator('.game-builder .player-table tbody tr')).toHaveCount(2);
    await expect(async () => {
      await button(guest, 'Refresh').click();
      await expect(guest.locator('.game-row', { hasText: hostName }).first()).toBeVisible({
        timeout: 2_000,
      });
    }).toPass({ timeout: 30_000 });
  };
  const callOff = async () => {
    await button(host, 'Remove Game').click();
    await host.getByRole('dialog').getByRole('button', { name: 'Remove Game' }).click();
    await expect(host.locator('.game-row')).toHaveCount(0);
    await expect(host.locator('.player-table')).toHaveCount(0);
  };

  await inviteGuest();
  await button(guest, 'Accept').click();
  await expect(button(guest, 'Withdraw')).toBeVisible();
  await host.getByLabel('Edition').selectOption('german');
  await button(host, 'Change').click();
  await expect(detail).toContainText('Edition: German', pushed);
  await expect(guest.locator('.chat-message-body').first()).toHaveText(
    'Edition changed to German',
    pushed,
  );
  await host.getByLabel('Time per move').fill('48');
  await button(host, 'Change').click();
  await expect(detail).toContainText('Time per move: 2 days', pushed);
  await expect(guest.locator('.chat-message-body').first()).toHaveText(
    'Time limit changed to 2 days',
    pushed,
  );
  await expect(button(guest, 'Withdraw')).toBeVisible();

  await callOff();
  await expect(guest.locator('body')).toContainText('Game called off.', pushed);
  await host.reload();
  await expect(button(host, 'Refresh')).toBeEnabled();
  await expect(host.locator('.game-row')).toHaveCount(0);
  await button(guest, 'Refresh').click();
  await expect(guest.locator('.game-row')).toContainText('Called off');
  await button(guest, 'Remove Game').click();
  await expect(guest.locator('.game-row')).toHaveCount(0);

  // Again, with the invitation unanswered and its game open.
  await inviteGuest();
  await guest.locator('.game-row').first().click();
  await expect(button(guest, 'Decline').first()).toBeVisible();
  await callOff();
  await expect(guest.locator('.game-row')).toHaveCount(0, pushed);
  await expect(guest.locator('.player-table')).toHaveCount(0);
  await expect(guest.locator('.error-banner')).toHaveCount(0);

  await hostContext.close();
  await guestContext.close();
});

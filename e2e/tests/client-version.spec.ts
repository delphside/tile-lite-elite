import { test, expect, APIRequestContext, Page } from '@playwright/test';

/// What the top bar says about versions (R5), and a tab noticing a new bundle
/// when it becomes visible again (R6). Both run signed out, which is the case
/// R6 is for: a signed-out tab makes no requests of its own to notice with.
///
/// **Which build the page is.** The two halves of R5 are different on a dev
/// build (`dx serve`) and a release one, so each case works out which it has
/// met and skips the other. A release bundle comes from an image that stamps
/// its build id into `/version.txt`; `dx serve` has no such file, and its SPA
/// fallback answers the path with HTML. R6 needs the stamp as well, since a
/// client with no compiled-in build id never reloads.

/// Same shape as the check the client makes of the file.
const BUILD_ID = /^[0-9a-f]{7,64}$/;

/// The `/version.txt` of the origin under test, when it serves a build id.
async function servedBuildId(request: APIRequestContext): Promise<string | null> {
  const response = await request.get('/version.txt');
  if (!response.ok()) return null;
  const body = (await response.text()).trim();
  return BUILD_ID.test(body) ? body : null;
}

/// `/health` as the server answers it now, with `change` applied.
async function stubHealth(
  page: Page,
  change: (health: Record<string, unknown>) => Record<string, unknown>,
  headers: Record<string, string> = {},
) {
  await page.route('**/health', async (route) => {
    const response = await route.fetch();
    const health = change(await response.json());
    await route.fulfill({
      response,
      body: JSON.stringify(health),
      headers: { ...response.headers(), ...headers },
    });
  });
}

/// Make the page hidden, then visible, as a backgrounded tab coming forward
/// does. Playwright cannot change a page's visibility, so this overrides what
/// the document reports and dispatches the event the browser would.
async function hideThenShow(page: Page) {
  const set = (state: 'hidden' | 'visible') =>
    page.evaluate((visibility) => {
      Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => visibility });
      Object.defineProperty(document, 'hidden', { configurable: true, get: () => visibility === 'hidden' });
      document.dispatchEvent(new Event('visibilitychange'));
    }, state);
  await set('hidden');
  await set('visible');
}

/// A server version that is not the client's, with the same api version so no
/// compatibility notice gets in the way.
const STUB_SERVER_APP = '9.9.9+stubbed';

/// As `STUB_SERVER_APP`'s server answers when no version is under test, whatever
/// the one these run against was told.
const unnamed = ({ test_version, ...health }: Record<string, unknown>) => ({
  ...health,
  app_version: STUB_SERVER_APP,
});

test.describe('R5: the top bar says whose version it is', () => {
  test('a version under test is named, with the server\'s versions beside the client\'s', async ({ page }) => {
    await stubHealth(page, (health) => ({ ...unnamed(health), test_version: '#71 WP B-3' }));
    await page.goto('/');

    const line = page.locator('.topbar-version');
    await expect(line).toHaveText(
      /^#71 WP B-3 · client app \S+ · api \d+\.\d+ · server app 9\.9\.9\+stubbed · api \d+\.\d+$/,
    );
    // All of it can be read, on a phone too.
    const { overflow, right, page: width } = await line.evaluate((shown) => {
      const text = document.createRange();
      text.selectNodeContents(shown);
      return {
        overflow: shown.scrollWidth - shown.clientWidth,
        right: text.getBoundingClientRect().right,
        page: document.documentElement.clientWidth,
      };
    });
    expect(overflow).toBeLessThanOrEqual(0);
    expect(right).toBeLessThanOrEqual(width);
  });

  test('a dev build shows the server\'s version as well as the client\'s', async ({ page, request }) => {
    test.skip(
      (await servedBuildId(request)) !== null,
      'a release bundle shows no server part; its case is below',
    );
    await stubHealth(page, unnamed);
    await page.goto('/');

    const line = page.locator('.topbar-version');
    await expect(line).toContainText(/^client app \S+ · api \d+\.\d+/);
    await expect(line).toContainText(`server app ${STUB_SERVER_APP} · api `);
  });

  test('a release build shows only the client\'s version', async ({ page, request }) => {
    test.skip(
      (await servedBuildId(request)) === null,
      'a dev build shows the server too; its case is above',
    );
    // Whatever the server says about itself, a release top bar is the client's.
    await stubHealth(page, unnamed);
    await page.goto('/');

    const line = page.locator('.topbar-version');
    await expect(line).toHaveText(/^client app \S+ · api \d+\.\d+$/);
    await expect(line).not.toContainText('server');
    await expect(line).not.toContainText(STUB_SERVER_APP);
  });
});

test.describe('R6: a tab that becomes visible notices a new bundle', () => {
  const OTHER_BUILD = 'feedbee';

  /// Open the page, wait for it to finish loading, then stub what a deploy
  /// changes. The stubs go in afterwards so the first load is untouched.
  async function openThenStub(
    page: Page,
    request: APIRequestContext,
    versionTxt: (ours: string) => string,
    serverBuild: (ours: string) => string,
  ) {
    const ours = (await servedBuildId(request))!;
    // A signed-out tab learns the server's build from its first load alone, so
    // that load must carry one: the tab then holds it, as one left open across
    // a deploy does, and only a fresh `/health` can correct it.
    await stubHealth(page, (health) => health, { 'x-build-id': ours });
    await page.goto('/');
    await expect(page.locator('.auth-panel')).toBeVisible();
    // What a deploy changes: the bundle's `/version.txt` and the build id the
    // server stamps on its responses, which `/health` carries.
    await page.route('**/version.txt', (route) =>
      route.fulfill({ status: 200, contentType: 'text/plain', body: versionTxt(ours) }),
    );
    await stubHealth(page, (health) => health, { 'x-build-id': serverBuild(ours) });
    return ours;
  }

  test.beforeEach(async ({ request }) => {
    test.skip(
      (await servedBuildId(request)) === null,
      'needs a bundle with a build id: a release image, not `dx serve`',
    );
  });

  test('reloads when the bundle and the server both moved to the same new build', async ({ page, request }) => {
    await openThenStub(page, request, () => OTHER_BUILD, () => OTHER_BUILD);
    const reloaded = page.waitForEvent('load', { timeout: 20_000 });
    await hideThenShow(page);
    await reloaded;
    // The stubs would keep the reloaded page reloading; end it.
    await page.unrouteAll({ behavior: 'ignoreErrors' });
  });

  test('does not reload when the build has not changed', async ({ page, request }) => {
    await openThenStub(page, request, (ours) => ours, (ours) => ours);
    let loads = 0;
    page.on('load', () => loads++);
    const asked = page.waitForRequest('**/version.txt');
    await hideThenShow(page);
    await asked;
    await page.waitForTimeout(5_000);
    expect(loads, 'the same build is served, so there is nothing to reload into').toBe(0);
  });

  test('does not reload while the server and the bundle disagree (a deploy in progress)', async ({ page, request }) => {
    await openThenStub(page, request, () => OTHER_BUILD, () => 'c0ffee1');
    let loads = 0;
    page.on('load', () => loads++);
    const asked = page.waitForRequest('**/version.txt');
    await hideThenShow(page);
    await asked;
    // Long enough for the watcher's first look and its second, three seconds on.
    await page.waitForTimeout(5_000);
    expect(loads, 'a half-deployed pair must be waited out, not reloaded into').toBe(0);
  });
});

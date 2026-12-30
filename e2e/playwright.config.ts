import { defineConfig, devices } from '@playwright/test';
import { execSync } from 'node:child_process';

// The suite runs against an ALREADY-RUNNING dev environment — runbook step 2
// (`services.sh restart-server` / `restart`) starts server (:3000) and web
// (:8080), and step 3 runs these tests against it. Point elsewhere (e.g.
// preview on :8081) with PLAYWRIGHT_BASE_URL. This suite does not own the
// app's lifecycle: the only thing it starts is its own stub server, below.
const baseURL = process.env.PLAYWRIGHT_BASE_URL || 'http://localhost:8080';

// Rehearsal is closed by the Caddyfile (#240): everything but `/health`
// answers 403 before the request reaches the application, so a suite pointed at
// it fails every test at the door — and a closed gate and a broken application
// refuse identically. #371.
//
// The key comes from `scripts/deliver/rehearsal-key.sh`, which is the one place that
// knows how to get it; set `REHEARSAL_ACCESS_KEY` to skip the ssh.
//
// **The cookie jar, not a header, and that distinction is the whole of #396.**
// This first used `extraHTTPHeaders: { Cookie: ... }`, which works for every
// request Playwright makes — and not for the one the *page* makes. The client
// opens `wss://…/games/{id}/events` itself, and a browser-initiated WebSocket
// handshake carries the cookie jar, never Playwright's extra headers. So the
// gate answered 403 to the socket while every HTTP call sailed through, the
// client lost its live updates, and the suite failed one assertion per run on
// rehearsal and none on preview.
//
// Measured 2026-09-20, the same upgrade request both ways:
//
//     no cookie    -> 403   (the gate)
//     with cookie  -> 400   (through it; the app rejecting a fabricated id)
//
// A `storageState` cookie is carried by both, which is why it is this and not
// the header.
function gateState() {
  if (!/rehearsal|84\.183/.test(baseURL)) return undefined;
  const fromEnv = process.env.REHEARSAL_ACCESS_KEY;
  const key =
    fromEnv ??
    execSync(`${__dirname}/../scripts/deliver/rehearsal-key.sh`, { encoding: 'utf8' }).trim();
  if (!key) throw new Error('rehearsal is gated and no access key could be obtained');
  return {
    cookies: [{
      name: 'rehearsal',
      value: key,
      domain: new URL(baseURL).hostname,
      path: '/',
      expires: -1,
      httpOnly: false,
      secure: true,
      sameSite: 'Lax' as const,
    }],
    origins: [],
  };
}

const executablePath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;

// The `stub` specs meet a scripted stand-in for the server (crates/stub-server,
// #71 WP B), on real HTTP and WebSockets. The client keeps the server address
// it was built with, and the browser is told that the address is the stub's.
// Not over https, where the stub has no certificate for the name.
const STUB_PORT = 3100;
const hasStub = baseURL.startsWith('http://');
const { host } = new URL(baseURL);
// The local web client is served apart from the server; elsewhere one host
// serves both, and the stub fetches the client's files from it.
const serverHost = host === 'localhost:8080' ? '127.0.0.1:3000' : host;
const stub = {
  testMatch: /stub-.*\.spec\.ts/,
  launchOptions: {
    ...(executablePath ? { executablePath } : {}),
    args: [`--host-resolver-rules=MAP ${serverHost} 127.0.0.1:${STUB_PORT}`],
  },
};

export default defineConfig({
  testDir: './tests',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers: process.env.CI ? 1 : undefined,
  reporter: [['list'], ['html', { open: 'never' }]],
  // Computes this run's identifier before any worker starts (#252 R1). It must
  // be one value shared by every worker, and `fullyParallel` means there are
  // several — so it cannot be a module-level constant in the helpers.
  globalSetup: './global-setup.ts',
  // Best-effort removal of the test users/games this run created.
  globalTeardown: './global-teardown.ts',
  use: {
    baseURL,
    trace: 'on-first-retry',
    screenshot: 'only-on-failure',
    // The wasm client takes a moment to boot and hydrate on first load.
    actionTimeout: 15_000,
    navigationTimeout: 30_000,
    storageState: gateState(),
    // A cloud session cannot download Playwright's browser, so
    // .claude/cloud-setup.sh points this at the one its image already has.
    // Unset everywhere else, where Playwright uses its own.
    launchOptions: executablePath ? { executablePath } : {},
  },
  // Two form factors. Layout regressions are invisible to the desktop run —
  // the board, the games panel and the top bar all reflow at phone width —
  // and CI minutes are free on a public repo, so the whole suite runs twice
  // rather than a hand-picked subset that would drift out of date.
  projects: [
    { name: 'chromium', testIgnore: stub.testMatch, use: { ...devices['Desktop Chrome'] } },
    { name: 'mobile', testIgnore: stub.testMatch, use: { ...devices['Pixel 5'] } },
    ...(hasStub
      ? [
          {
            name: 'stub',
            testMatch: stub.testMatch,
            use: { ...devices['Desktop Chrome'], launchOptions: stub.launchOptions },
          },
          {
            name: 'stub-mobile',
            testMatch: stub.testMatch,
            use: { ...devices['Pixel 5'], launchOptions: stub.launchOptions },
          },
        ]
      : []),
  ],
  webServer: hasStub
    ? {
        command: `cargo run --quiet -p stub-server -- --port ${STUB_PORT} --web ${baseURL}`,
        cwd: `${__dirname}/..`,
        url: `http://127.0.0.1:${STUB_PORT}/health`,
        // The first run compiles it.
        timeout: 300_000,
        reuseExistingServer: false,
      }
    : undefined,
});

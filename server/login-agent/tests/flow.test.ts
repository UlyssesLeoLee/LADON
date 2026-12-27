import { test } from 'node:test';
import assert from 'node:assert/strict';
import { finishSignIn, startSignIn, type FlowDeps } from '../lib/flow';
import { toBase64Url, randomBytes, utf8 } from '../lib/encoding';
import { s256Challenge, TOKEN_ENDPOINT } from '../lib/google';
import { generateDeviceKeys, openForDevice, type DeviceKeys } from './helpers/device-client';

const NOW = 1_800_000_000;
const DEVICE_STATE = 'device-state-0123456789';
const REFRESH = '1//refresh-fixture-value';
const SCOPE_FILE = 'https://www.googleapis.com/auth/drive.file';

function env(overrides: Record<string, string | undefined> = {}): Record<string, string | undefined> {
  return {
    GOOGLE_CLIENT_ID: 'test-client.apps.googleusercontent.com',
    GOOGLE_CLIENT_SECRET: 'test-client-secret',
    LOGIN_PUBLIC_BASE_URL: 'https://login.example.test',
    LOGIN_STATE_SECRET: toBase64Url(randomBytes(32)),
    ...overrides,
  };
}

function deps(e: Record<string, string | undefined>, fetchFn: typeof fetch, now = NOW): FlowDeps {
  return { env: e, now, fetch: fetchFn };
}

function tokenResponse(body: unknown, status = 200): typeof fetch {
  return async () => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
}

async function startFor(device: DeviceKeys, e: Record<string, string | undefined>, mode = 'drive_file') {
  const url =
    `https://login.example.test/api/v1/login/start?port=51234&pk=${device.publicText}` +
    `&state=${DEVICE_STATE}&mode=${mode}`;
  const response = await startSignIn(new Request(url), deps(e, tokenResponse({})));
  assert.equal(response.status, 302);
  return new URL(response.headers.get('location') ?? '');
}

test('start redirects to Google with PKCE, offline access and no client secret', async () => {
  const device = await generateDeviceKeys();
  const location = await startFor(device, env());

  assert.equal(`${location.origin}${location.pathname}`, 'https://accounts.google.com/o/oauth2/v2/auth');
  assert.equal(location.searchParams.get('client_id'), 'test-client.apps.googleusercontent.com');
  assert.equal(location.searchParams.get('redirect_uri'), 'https://login.example.test/api/v1/login/callback');
  assert.equal(location.searchParams.get('scope'), SCOPE_FILE);
  assert.equal(location.searchParams.get('access_type'), 'offline');
  assert.equal(location.searchParams.get('prompt'), 'consent');
  assert.equal(location.searchParams.get('code_challenge_method'), 'S256');
  assert.ok(location.searchParams.get('state'));
  assert.equal(location.search.includes('test-client-secret'), false);
});

test('full round trip: tokens reach the device sealed, and never appear in a URL in plaintext', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const blob = location.searchParams.get('state') ?? '';
  const challenge = location.searchParams.get('code_challenge') ?? '';

  let sentBody = '';
  const fetchFn: typeof fetch = async (input, init) => {
    assert.equal(String(input), TOKEN_ENDPOINT);
    sentBody = String(init?.body ?? '');
    return tokenResponse({ refresh_token: REFRESH, scope: SCOPE_FILE, access_token: 'a-value' })(input, init);
  };

  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'auth-code-fixture');
  callback.searchParams.set('state', blob);
  const response = await finishSignIn(new Request(callback), deps(e, fetchFn));

  assert.equal(response.status, 302);
  const target = new URL(response.headers.get('location') ?? '');
  assert.equal(target.origin, 'http://127.0.0.1:51234');
  assert.equal(target.searchParams.get('state'), DEVICE_STATE);
  assert.equal(target.searchParams.get('error'), null);
  assert.equal(target.toString().includes(REFRESH), false, 'refresh token must not be in the URL');

  // The server proved PKCE to Google with the verifier that matches the challenge it sent.
  const sent = new URLSearchParams(sentBody);
  assert.equal(await s256Challenge(sent.get('code_verifier') ?? ''), challenge);
  assert.equal(sent.get('client_secret'), 'test-client-secret');
  assert.equal(sent.get('grant_type'), 'authorization_code');

  const plaintext = await openForDevice(device, DEVICE_STATE, target.searchParams.get('epk') ?? '', target.searchParams.get('sealed') ?? '');
  const payload = JSON.parse(new TextDecoder().decode(plaintext));
  assert.deepEqual(payload, { v: 1, mode: 'drive_file', scope: SCOPE_FILE, refresh_token: REFRESH });
});

test('drive_appdata mode requests the appdata scope', async () => {
  const device = await generateDeviceKeys();
  const location = await startFor(device, env(), 'drive_appdata');
  assert.equal(location.searchParams.get('scope'), 'https://www.googleapis.com/auth/drive.appdata');
});

test('start rejects bad ports, states, modes and device keys without redirecting', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const cases = [
    `port=80&pk=${device.publicText}&state=${DEVICE_STATE}`,
    `port=99999&pk=${device.publicText}&state=${DEVICE_STATE}`,
    `port=51234&pk=${device.publicText}&state=short`,
    `port=51234&pk=${device.publicText}&state=${DEVICE_STATE}&mode=drive_all`,
    `port=51234&pk=AAAA&state=${DEVICE_STATE}`,
    `port=51234&state=${DEVICE_STATE}`,
  ];
  for (const query of cases) {
    const response = await startSignIn(
      new Request(`https://login.example.test/api/v1/login/start?${query}`),
      deps(e, tokenResponse({})),
    );
    assert.equal(response.status, 400, query);
    assert.equal(response.headers.get('location'), null, query);
  }
});

test('an unconfigured deployment refuses every request', async () => {
  const device = await generateDeviceKeys();
  const url = `https://login.example.test/api/v1/login/start?port=51234&pk=${device.publicText}&state=${DEVICE_STATE}`;
  const missingSecret = env({ GOOGLE_CLIENT_SECRET: undefined });
  const response = await startSignIn(new Request(url), deps(missingSecret, tokenResponse({})));
  assert.equal(response.status, 503);

  const insecureBase = env({ LOGIN_PUBLIC_BASE_URL: 'http://login.example.test' });
  assert.equal((await startSignIn(new Request(url), deps(insecureBase, tokenResponse({})))).status, 503);

  const shortKey = env({ LOGIN_STATE_SECRET: toBase64Url(randomBytes(16)) });
  assert.equal((await startSignIn(new Request(url), deps(shortKey, tokenResponse({})))).status, 503);
});

test('a forged or altered state is rejected with no redirect target', async () => {
  const e = env();
  const forged = new URL('https://login.example.test/api/v1/login/callback');
  forged.searchParams.set('code', 'x');
  forged.searchParams.set('state', toBase64Url(utf8('{"port":1}')));
  const response = await finishSignIn(new Request(forged), deps(e, tokenResponse({})));
  assert.equal(response.status, 400);
  assert.equal(response.headers.get('location'), null);
});

test('a state sealed by another deployment key is rejected', async () => {
  const device = await generateDeviceKeys();
  const location = await startFor(device, env());
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'x');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const response = await finishSignIn(new Request(callback), deps(env(), tokenResponse({})));
  assert.equal(response.status, 400);
});

test('Google denial reaches the device as a fixed error code', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('error', 'access_denied');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const response = await finishSignIn(new Request(callback), deps(e, tokenResponse({})));
  const target = new URL(response.headers.get('location') ?? '');
  assert.equal(target.searchParams.get('error'), 'access_denied');
  assert.equal(target.searchParams.get('state'), DEVICE_STATE);
});

test('expired transactions are reported to the device, not silently dropped', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'x');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const response = await finishSignIn(new Request(callback), deps(e, tokenResponse({}), NOW + 700));
  assert.equal(new URL(response.headers.get('location') ?? '').searchParams.get('error'), 'expired');
});

test('a token response without a refresh token is reported as no_refresh_token', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'x');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const response = await finishSignIn(new Request(callback), deps(e, tokenResponse({ access_token: 'a' })));
  assert.equal(new URL(response.headers.get('location') ?? '').searchParams.get('error'), 'no_refresh_token');
});

test('a grant without the requested scope is reported as insufficient_scope', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'x');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const response = await finishSignIn(
    new Request(callback),
    deps(e, tokenResponse({ refresh_token: REFRESH, scope: 'https://www.googleapis.com/auth/drive.appdata' })),
  );
  assert.equal(new URL(response.headers.get('location') ?? '').searchParams.get('error'), 'insufficient_scope');
});

test('a failed token exchange never leaks Google response text to the device', async () => {
  const device = await generateDeviceKeys();
  const e = env();
  const location = await startFor(device, e);
  const callback = new URL('https://login.example.test/api/v1/login/callback');
  callback.searchParams.set('code', 'x');
  callback.searchParams.set('state', location.searchParams.get('state') ?? '');
  const failing: typeof fetch = async () => new Response('{"error":"invalid_client","detail":"secret-echo"}', { status: 401 });
  const response = await finishSignIn(new Request(callback), deps(e, failing));
  const target = new URL(response.headers.get('location') ?? '');
  assert.equal(target.searchParams.get('error'), 'token_exchange_failed');
  assert.equal(target.toString().includes('secret-echo'), false);
});

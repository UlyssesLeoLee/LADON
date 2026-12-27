import { test } from 'node:test';
import assert from 'node:assert/strict';
import { refreshSignIn } from '../lib/refresh';
import { TOKEN_ENDPOINT } from '../lib/google';
import { toBase64Url, randomBytes } from '../lib/encoding';

const REFRESH = '1//refresh-fixture-value-0123';
const SECRET = 'test-client-secret-fixture';
const ACCESS = 'ya29.access-fixture-value';

function env(overrides: Record<string, string | undefined> = {}): Record<string, string | undefined> {
  return {
    GOOGLE_CLIENT_ID: 'test-client.apps.googleusercontent.com',
    GOOGLE_CLIENT_SECRET: SECRET,
    LOGIN_PUBLIC_BASE_URL: 'https://login.example.test',
    LOGIN_STATE_SECRET: toBase64Url(randomBytes(32)),
    ...overrides,
  };
}

function refreshRequest(body: unknown): Request {
  const text = typeof body === 'string' ? body : JSON.stringify(body);
  return new Request('https://login.example.test/api/v1/token/refresh', { method: 'POST', body: text });
}

function googleReply(body: unknown, status = 200): { fetch: typeof fetch; sent: { url: string; body: string }[] } {
  const sent: { url: string; body: string }[] = [];
  const fetchFn: typeof fetch = async (input, init) => {
    sent.push({ url: String(input), body: String(init?.body ?? '') });
    return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
  };
  return { fetch: fetchFn, sent };
}

test('refresh returns only the access token, its lifetime and scope', async () => {
  const google = googleReply({ access_token: ACCESS, expires_in: 3599, scope: 'https://www.googleapis.com/auth/drive.file', token_type: 'Bearer' });
  const response = await refreshSignIn(refreshRequest({ refresh_token: REFRESH }), { env: env(), fetch: google.fetch });

  assert.equal(response.status, 200);
  assert.equal(response.headers.get('cache-control'), 'no-store');
  const reply = (await response.json()) as Record<string, unknown>;
  assert.deepEqual(reply, { v: 1, access_token: ACCESS, expires_in: 3599, scope: 'https://www.googleapis.com/auth/drive.file' });

  const text = JSON.stringify(reply);
  assert.equal(text.includes(REFRESH), false, 'refresh token must not be returned');
  assert.equal(text.includes(SECRET), false, 'client secret must not be returned');

  assert.equal(google.sent.length, 1);
  assert.equal(google.sent[0].url, TOKEN_ENDPOINT);
  const sent = new URLSearchParams(google.sent[0].body);
  assert.equal(sent.get('grant_type'), 'refresh_token');
  assert.equal(sent.get('refresh_token'), REFRESH);
  assert.equal(sent.get('client_secret'), SECRET);
});

test('a refused refresh token maps to 401 with a fixed code and no provider text', async () => {
  const google = googleReply({ error: 'invalid_grant', error_description: 'Token has been expired or revoked.' }, 400);
  const response = await refreshSignIn(refreshRequest({ refresh_token: REFRESH }), { env: env(), fetch: google.fetch });

  assert.equal(response.status, 401);
  const text = await response.text();
  assert.deepEqual(JSON.parse(text), { error: 'refresh_failed' });
  assert.equal(text.includes('revoked'), false);
});

test('an upstream outage maps to 502 and a network error is not reported in detail', async () => {
  const failing: typeof fetch = async () => {
    throw new TypeError('fetch failed with secret-fragment');
  };
  const response = await refreshSignIn(refreshRequest({ refresh_token: REFRESH }), { env: env(), fetch: failing });
  assert.equal(response.status, 502);
  const text = await response.text();
  assert.deepEqual(JSON.parse(text), { error: 'upstream_failed' });
  assert.equal(text.includes('secret-fragment'), false);
});

test('a success reply without an access token is an upstream failure', async () => {
  const google = googleReply({ expires_in: 3599 });
  const response = await refreshSignIn(refreshRequest({ refresh_token: REFRESH }), { env: env(), fetch: google.fetch });
  assert.equal(response.status, 502);
});

test('malformed or oversized input is refused before anything is sent to Google', async () => {
  const google = googleReply({ access_token: ACCESS });
  const cases: unknown[] = ['not json', {}, { refresh_token: 42 }, { refresh_token: 'short' }, { refresh_token: 'has space in value 0123' }, { refresh_token: 'x'.repeat(3000) }];
  for (const body of cases) {
    const response = await refreshSignIn(refreshRequest(body), { env: env(), fetch: google.fetch });
    assert.equal(response.status, 400, JSON.stringify(body).slice(0, 40));
  }
  const empty = await refreshSignIn(new Request('https://login.example.test/api/v1/token/refresh', { method: 'POST' }), {
    env: env(),
    fetch: google.fetch,
  });
  assert.equal(empty.status, 400);
  assert.equal(google.sent.length, 0);
});

test('refresh refuses to run when the deployment is not configured', async () => {
  const google = googleReply({ access_token: ACCESS });
  const response = await refreshSignIn(refreshRequest({ refresh_token: REFRESH }), {
    env: env({ GOOGLE_CLIENT_SECRET: undefined }),
    fetch: google.fetch,
  });
  assert.equal(response.status, 503);
  assert.equal(google.sent.length, 0);
});

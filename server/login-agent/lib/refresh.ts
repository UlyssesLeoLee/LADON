import { readConfig, type Env, type LoginConfig } from './config';
import { TOKEN_ENDPOINT } from './google';
import { jsonResponse } from './respond';

export interface RefreshDeps {
  env: Env;
  fetch: typeof fetch;
}

const MAX_BODY_CHARS = 8192;
const REFRESH_TOKEN_PATTERN = /^[\x21-\x7e]{16,2048}$/;

/**
 * POST /api/v1/token/refresh  {"refresh_token":"…"}
 * Renews an access token with the server's client secret, so the device never holds it.
 * Nothing is stored or logged. The reply carries only the access token, its lifetime and its scope.
 */
export async function refreshSignIn(request: Request, deps: RefreshDeps): Promise<Response> {
  let cfg: LoginConfig;
  try {
    cfg = readConfig(deps.env);
  } catch {
    return jsonResponse(503, { error: 'server_misconfigured' });
  }

  const text = await request.text().catch(() => '');
  if (text === '' || text.length > MAX_BODY_CHARS) return jsonResponse(400, { error: 'invalid_request' });

  let refreshToken: unknown;
  try {
    const parsed: unknown = JSON.parse(text);
    refreshToken = parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>).refresh_token : undefined;
  } catch {
    return jsonResponse(400, { error: 'invalid_request' });
  }
  if (typeof refreshToken !== 'string' || !REFRESH_TOKEN_PATTERN.test(refreshToken)) {
    return jsonResponse(400, { error: 'invalid_request' });
  }

  const reply = await requestAccessToken(cfg, refreshToken, deps.fetch);
  if (reply === 'refused') return jsonResponse(401, { error: 'refresh_failed' });
  if (reply === 'failed') return jsonResponse(502, { error: 'upstream_failed' });
  return jsonResponse(200, { v: 1, access_token: reply.accessToken, expires_in: reply.expiresIn, scope: reply.scope });
}

interface AccessReply {
  accessToken: string;
  expiresIn: number;
  scope: string;
}

/** Calls Google's token endpoint. Provider text is dropped: only the outcome leaves this function. */
async function requestAccessToken(
  cfg: LoginConfig,
  refreshToken: string,
  fetchFn: typeof fetch,
): Promise<AccessReply | 'refused' | 'failed'> {
  const body = new URLSearchParams({
    grant_type: 'refresh_token',
    refresh_token: refreshToken,
    client_id: cfg.clientId,
    client_secret: cfg.clientSecret,
  });
  let response: Response;
  try {
    response = await fetchFn(TOKEN_ENDPOINT, {
      method: 'POST',
      headers: { 'content-type': 'application/x-www-form-urlencoded' },
      body,
      signal: AbortSignal.timeout(15_000),
    });
  } catch {
    return 'failed';
  }
  // Google answers 400 invalid_grant for a revoked or expired refresh token.
  if (response.status === 400 || response.status === 401) return 'refused';
  if (!response.ok) return 'failed';

  const json: unknown = await response.json().catch(() => null);
  const data = json && typeof json === 'object' ? (json as Record<string, unknown>) : {};
  if (typeof data.access_token !== 'string' || data.access_token === '') return 'failed';
  return {
    accessToken: data.access_token,
    expiresIn: typeof data.expires_in === 'number' && Number.isFinite(data.expires_in) ? data.expires_in : 0,
    scope: typeof data.scope === 'string' ? data.scope : '',
  };
}

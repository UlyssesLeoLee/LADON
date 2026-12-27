import { LoginError, type LoginConfig } from './config';
import { sha256 } from './crypto';
import { randomBytes, toBase64Url, utf8 } from './encoding';
import type { Mode } from './txn';

export const AUTH_ENDPOINT = 'https://accounts.google.com/o/oauth2/v2/auth';
export const TOKEN_ENDPOINT = 'https://oauth2.googleapis.com/token';

/** One scope per mode, the least privilege that matches the local storage choice. */
export const SCOPE_BY_MODE: Record<Mode, string> = {
  drive_file: 'https://www.googleapis.com/auth/drive.file',
  drive_appdata: 'https://www.googleapis.com/auth/drive.appdata',
};

export function newVerifier(): string {
  return toBase64Url(randomBytes(32));
}

export async function s256Challenge(verifier: string): Promise<string> {
  return toBase64Url(await sha256(utf8(verifier)));
}

export function buildAuthorizationUrl(cfg: LoginConfig, mode: Mode, state: string, challenge: string): string {
  const url = new URL(AUTH_ENDPOINT);
  url.search = new URLSearchParams({
    client_id: cfg.clientId,
    redirect_uri: cfg.redirectUri,
    response_type: 'code',
    scope: SCOPE_BY_MODE[mode],
    access_type: 'offline',
    prompt: 'consent',
    code_challenge: challenge,
    code_challenge_method: 'S256',
    state,
  }).toString();
  return url.toString();
}

export interface GrantedRefresh {
  refreshToken: string;
  scope: string;
}

/**
 * Exchanges the authorization code at Google's token endpoint, as a confidential client.
 * Failures carry only fixed codes; Google's response body is never returned or logged.
 */
export async function exchangeCode(
  cfg: LoginConfig,
  code: string,
  verifier: string,
  mode: Mode,
  fetchFn: typeof fetch,
): Promise<GrantedRefresh> {
  const body = new URLSearchParams({
    grant_type: 'authorization_code',
    code,
    code_verifier: verifier,
    client_id: cfg.clientId,
    client_secret: cfg.clientSecret,
    redirect_uri: cfg.redirectUri,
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
    throw new LoginError('token_exchange_failed');
  }
  if (!response.ok) throw new LoginError('token_exchange_failed');

  const json: unknown = await response.json().catch(() => null);
  const data = json && typeof json === 'object' ? (json as Record<string, unknown>) : {};
  if (typeof data.refresh_token !== 'string' || data.refresh_token === '') {
    throw new LoginError('no_refresh_token');
  }
  const scope = typeof data.scope === 'string' ? data.scope : '';
  // Google may omit `scope`; when it reports one, it must include what we asked for.
  if (scope !== '' && !scope.split(' ').includes(SCOPE_BY_MODE[mode])) {
    throw new LoginError('insufficient_scope');
  }
  return { refreshToken: data.refresh_token, scope };
}

import { fromBase64Url } from './encoding';

export type LoginErrorCode =
  | 'access_denied'
  | 'authorization_failed'
  | 'invalid_request'
  | 'expired'
  | 'insufficient_scope'
  | 'token_exchange_failed'
  | 'no_refresh_token'
  | 'server_misconfigured';

/** Errors whose code is safe to hand back to the device. Never carries provider text. */
export class LoginError extends Error {
  constructor(readonly code: LoginErrorCode) {
    super(code);
    this.name = 'LoginError';
  }
}

export interface LoginConfig {
  clientId: string;
  clientSecret: string;
  redirectUri: string;
  /** 32+ bytes. Seals the sign-in transaction carried in Google's `state`. */
  stateKey: Uint8Array;
}

export type Env = Record<string, string | undefined>;

/**
 * Reads deployment settings. Throws LoginError('server_misconfigured') when anything is missing,
 * so no request ever proceeds with a partial configuration.
 */
export function readConfig(env: Env): LoginConfig {
  const clientId = env.GOOGLE_CLIENT_ID?.trim();
  const clientSecret = env.GOOGLE_CLIENT_SECRET?.trim();
  const publicBase = env.LOGIN_PUBLIC_BASE_URL?.trim();
  const stateSecret = env.LOGIN_STATE_SECRET?.trim();
  if (!clientId || !clientSecret || !publicBase || !stateSecret) {
    throw new LoginError('server_misconfigured');
  }
  return {
    clientId,
    clientSecret,
    redirectUri: `${parsePublicBase(publicBase)}/api/v1/login/callback`,
    stateKey: decodeStateKey(stateSecret),
  };
}

function parsePublicBase(text: string): string {
  let url: URL;
  try {
    url = new URL(text);
  } catch {
    throw new LoginError('server_misconfigured');
  }
  const local = url.hostname === 'localhost' || url.hostname === '127.0.0.1';
  const secure = url.protocol === 'https:' || (url.protocol === 'http:' && local);
  const plainOrigin = (url.pathname === '' || url.pathname === '/') && url.search === '' && url.hash === '';
  if (!secure || !plainOrigin) throw new LoginError('server_misconfigured');
  return url.origin;
}

function decodeStateKey(text: string): Uint8Array {
  let key: Uint8Array;
  try {
    key = fromBase64Url(text);
  } catch {
    throw new LoginError('server_misconfigured');
  }
  if (key.length < 32) throw new LoginError('server_misconfigured');
  return key;
}

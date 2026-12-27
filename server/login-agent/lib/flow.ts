import { LoginError, readConfig, type Env, type LoginConfig, type LoginErrorCode } from './config';
import { parseDevicePublicKey, sealForDevice } from './device';
import { utf8 } from './encoding';
import { htmlResponse, redirectResponse } from './respond';
import { buildAuthorizationUrl, exchangeCode, newVerifier, s256Challenge, SCOPE_BY_MODE } from './google';
import { isExpired, openTransaction, sealTransaction, type Mode, type Transaction } from './txn';

export interface FlowDeps {
  env: Env;
  /** Unix seconds. */
  now: number;
  fetch: typeof fetch;
}

export function liveDeps(): FlowDeps {
  return {
    env: process.env,
    now: Math.floor(Date.now() / 1000),
    fetch: (input, init) => globalThis.fetch(input, init),
  };
}

const STATE_PATTERN = /^[A-Za-z0-9_-]{16,128}$/;
const MODES = Object.keys(SCOPE_BY_MODE) as Mode[];
const MSG_NOT_CONFIGURED = '登录服务尚未完成配置，请联系管理员。';
const MSG_INVALID_START = '登录请求参数无效，请回到 LADON 重新发起登录。';
const MSG_INVALID_LINK = '此登录链接无效或已失效，请回到 LADON 重新发起登录。';

/**
 * GET /api/v1/login/start?port=&pk=&state=&mode=
 * Validates the device request, seals the transaction, and redirects the browser to Google.
 */
export async function startSignIn(request: Request, deps: FlowDeps): Promise<Response> {
  let cfg: LoginConfig;
  try {
    cfg = readConfig(deps.env);
  } catch {
    return htmlResponse(503, MSG_NOT_CONFIGURED);
  }

  const params = new URL(request.url).searchParams;
  const port = parsePort(params.get('port'));
  const state = params.get('state') ?? '';
  const modeText = params.get('mode') ?? 'drive_file';
  const pk = params.get('pk') ?? '';
  if (port === null || !STATE_PATTERN.test(state) || !MODES.includes(modeText as Mode)) {
    return htmlResponse(400, MSG_INVALID_START);
  }
  try {
    await parseDevicePublicKey(pk);
  } catch {
    return htmlResponse(400, MSG_INVALID_START);
  }

  const mode = modeText as Mode;
  const verifier = newVerifier();
  const txn: Transaction = { pk, port, st: state, mode, sv: verifier, iat: deps.now };
  const blob = await sealTransaction(cfg.stateKey, txn);
  const challenge = await s256Challenge(verifier);
  return redirectResponse(buildAuthorizationUrl(cfg, mode, blob, challenge));
}

/**
 * GET /api/v1/login/callback?code=&state=  (Google redirects here.)
 * On success, the refresh token is sealed to the device and returned to its loopback listener.
 * Only a transaction that authenticates can name a port, so the redirect cannot be pointed elsewhere.
 */
export async function finishSignIn(request: Request, deps: FlowDeps): Promise<Response> {
  let cfg: LoginConfig;
  try {
    cfg = readConfig(deps.env);
  } catch {
    return htmlResponse(503, MSG_NOT_CONFIGURED);
  }

  const params = new URL(request.url).searchParams;
  const blob = params.get('state') ?? '';
  if (blob === '' || blob.length > 2048) return htmlResponse(400, MSG_INVALID_LINK);

  let txn: Transaction;
  try {
    txn = await openTransaction(cfg.stateKey, blob);
  } catch {
    return htmlResponse(400, MSG_INVALID_LINK);
  }

  // The transaction authenticated, so its port belongs to the device that started it.
  if (isExpired(txn, deps.now)) return handoffError(txn, 'expired');

  const googleError = params.get('error');
  if (googleError) {
    return handoffError(txn, googleError === 'access_denied' ? 'access_denied' : 'authorization_failed');
  }

  const code = params.get('code') ?? '';
  if (code === '' || code.length > 4096) return handoffError(txn, 'invalid_request');

  try {
    const granted = await exchangeCode(cfg, code, txn.sv, txn.mode, deps.fetch);
    const device = await parseDevicePublicKey(txn.pk);
    const payload = utf8(
      JSON.stringify({ v: 1, mode: txn.mode, scope: granted.scope, refresh_token: granted.refreshToken }),
    );
    const sealed = await sealForDevice(device, txn.st, payload);
    return handoff(txn, { state: txn.st, epk: sealed.epk, sealed: sealed.sealed });
  } catch (error) {
    // Log the error class only. Messages and provider bodies can contain sensitive values.
    console.error('login callback failed:', error instanceof Error ? error.name : 'unknown');
    return handoffError(txn, error instanceof LoginError ? error.code : 'token_exchange_failed');
  }
}

function parsePort(text: string | null): number | null {
  if (text === null || !/^\d{4,5}$/.test(text)) return null;
  const port = Number(text);
  return port >= 1024 && port <= 65535 ? port : null;
}

function handoff(txn: Transaction, params: Record<string, string>): Response {
  const target = new URL(`http://127.0.0.1:${txn.port}/`);
  target.search = new URLSearchParams(params).toString();
  return redirectResponse(target.toString());
}

function handoffError(txn: Transaction, code: LoginErrorCode): Response {
  return handoff(txn, { state: txn.st, error: code });
}

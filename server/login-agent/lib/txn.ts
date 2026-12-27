import { deriveAesKey, openAes, sealAes } from './crypto';
import { fromBase64Url, fromUtf8, toBase64Url, utf8 } from './encoding';

export const TXN_TTL_SECONDS = 600;
const CLOCK_SKEW_SECONDS = 60;
const TXN_INFO = 'ladon-login-txn-v1';
const TXN_AAD = utf8(TXN_INFO);

export type Mode = 'drive_file' | 'drive_appdata';

/**
 * One sign-in in flight. It travels inside Google's `state` parameter, sealed with the server
 * key, so the service keeps no per-login storage and cannot be tricked into a different port.
 */
export interface Transaction {
  /** Device P-256 public key, base64url, 65 bytes uncompressed. */
  pk: string;
  /** Device loopback port on 127.0.0.1. */
  port: number;
  /** Device-chosen state nonce, echoed back to the device. */
  st: string;
  mode: Mode;
  /** Server-side PKCE verifier. Never leaves the server. */
  sv: string;
  /** Issued-at, unix seconds. */
  iat: number;
}

export async function sealTransaction(stateKey: Uint8Array, txn: Transaction): Promise<string> {
  const key = await deriveAesKey(stateKey, new Uint8Array(0), TXN_INFO);
  return toBase64Url(await sealAes(key, utf8(JSON.stringify(txn)), TXN_AAD));
}

/** Throws when the blob was not sealed by this deployment's key, or was altered. */
export async function openTransaction(stateKey: Uint8Array, blob: string): Promise<Transaction> {
  const key = await deriveAesKey(stateKey, new Uint8Array(0), TXN_INFO);
  const plaintext = fromUtf8(await openAes(key, fromBase64Url(blob), TXN_AAD));
  const value: unknown = JSON.parse(plaintext);
  if (!isTransaction(value)) throw new Error('malformed transaction');
  return value;
}

export function isExpired(txn: Transaction, nowSeconds: number): boolean {
  return nowSeconds - txn.iat > TXN_TTL_SECONDS || txn.iat - nowSeconds > CLOCK_SKEW_SECONDS;
}

function isTransaction(value: unknown): value is Transaction {
  if (!value || typeof value !== 'object') return false;
  const t = value as Record<string, unknown>;
  return (
    typeof t.pk === 'string' &&
    Number.isInteger(t.port) &&
    typeof t.st === 'string' &&
    (t.mode === 'drive_file' || t.mode === 'drive_appdata') &&
    typeof t.sv === 'string' &&
    Number.isInteger(t.iat)
  );
}

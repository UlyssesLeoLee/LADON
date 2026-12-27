const encoder = new TextEncoder();
const decoder = new TextDecoder();

const BASE64URL = /^[A-Za-z0-9_-]*$/;

export function toBase64Url(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString('base64url');
}

/** Strict decoder: rejects anything outside the base64url alphabet. */
export function fromBase64Url(text: string): Uint8Array {
  if (!BASE64URL.test(text)) throw new Error('invalid base64url');
  return new Uint8Array(Buffer.from(text, 'base64url'));
}

/**
 * WebCrypto accepts only ArrayBuffer-backed views. This copies a view into one,
 * which also keeps SharedArrayBuffer-backed input out of the crypto calls.
 */
export function asBuf(bytes: Uint8Array): Uint8Array<ArrayBuffer> {
  return new Uint8Array(bytes);
}

export function randomBytes(length: number): Uint8Array<ArrayBuffer> {
  return crypto.getRandomValues(new Uint8Array(length));
}

export function utf8(text: string): Uint8Array<ArrayBuffer> {
  return new Uint8Array(encoder.encode(text));
}

export function fromUtf8(bytes: Uint8Array): string {
  return decoder.decode(bytes);
}

export function concatBytes(...parts: Uint8Array[]): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(parts.reduce((total, part) => total + part.length, 0));
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}

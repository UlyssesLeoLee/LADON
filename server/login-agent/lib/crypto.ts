import { asBuf, concatBytes, randomBytes, utf8 } from './encoding';

const IV_BYTES = 12;
const TAG_BYTES = 16;

export async function sha256(data: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
  return new Uint8Array(await crypto.subtle.digest('SHA-256', asBuf(data)));
}

/** HKDF-SHA256 into a 256-bit AES-GCM key. `info` separates the purposes. */
export async function deriveAesKey(ikm: Uint8Array, salt: Uint8Array, info: string): Promise<CryptoKey> {
  const base = await crypto.subtle.importKey('raw', asBuf(ikm), 'HKDF', false, ['deriveKey']);
  return crypto.subtle.deriveKey(
    { name: 'HKDF', hash: 'SHA-256', salt: asBuf(salt), info: utf8(info) },
    base,
    { name: 'AES-GCM', length: 256 },
    false,
    ['encrypt', 'decrypt'],
  );
}

/** Output layout: 12-byte random IV, then ciphertext followed by the 16-byte GCM tag. */
export async function sealAes(key: CryptoKey, plaintext: Uint8Array, aad: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
  const iv = randomBytes(IV_BYTES);
  const ciphertext = new Uint8Array(
    await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: asBuf(aad) }, key, asBuf(plaintext)),
  );
  return concatBytes(iv, ciphertext);
}

export async function openAes(key: CryptoKey, sealed: Uint8Array, aad: Uint8Array): Promise<Uint8Array<ArrayBuffer>> {
  if (sealed.length < IV_BYTES + TAG_BYTES) throw new Error('sealed data too short');
  const iv = asBuf(sealed.subarray(0, IV_BYTES));
  const ciphertext = asBuf(sealed.subarray(IV_BYTES));
  return new Uint8Array(
    await crypto.subtle.decrypt({ name: 'AES-GCM', iv, additionalData: asBuf(aad) }, key, ciphertext),
  );
}

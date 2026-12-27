import { deriveAesKey, sealAes } from './crypto';
import { asBuf, concatBytes, fromBase64Url, toBase64Url, utf8 } from './encoding';

/** Key-derivation label for the device payload. The device side must use the same value. */
export const DEVICE_INFO = 'ladon-login-v1 device-payload';

export interface DevicePublicKey {
  raw: Uint8Array;
  key: CryptoKey;
}

/** Accepts only a 65-byte uncompressed P-256 point that lies on the curve. */
export async function parseDevicePublicKey(text: string): Promise<DevicePublicKey> {
  const raw = fromBase64Url(text);
  if (raw.length !== 65 || raw[0] !== 0x04) {
    throw new Error('device key must be an uncompressed P-256 point');
  }
  const key = await crypto.subtle.importKey('raw', asBuf(raw), { name: 'ECDH', namedCurve: 'P-256' }, false, []);
  return { raw, key };
}

/** Binds the ciphertext to this sign-in, so it cannot be replayed into another one. */
export function deviceAad(state: string): Uint8Array {
  return utf8(`ladon-login-v1|${state}`);
}

/**
 * ECIES-style sealing to the device: an ephemeral P-256 key agrees a secret with the device key,
 * HKDF turns it into an AES-256-GCM key, and only the device's private key can open the result.
 */
export async function sealForDevice(
  device: DevicePublicKey,
  state: string,
  plaintext: Uint8Array,
): Promise<{ epk: string; sealed: string }> {
  const ephemeral = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
  const epkRaw = new Uint8Array(await crypto.subtle.exportKey('raw', ephemeral.publicKey));
  const shared = new Uint8Array(
    await crypto.subtle.deriveBits({ name: 'ECDH', public: device.key }, ephemeral.privateKey, 256),
  );
  const key = await deriveAesKey(shared, concatBytes(epkRaw, device.raw), DEVICE_INFO);
  const sealed = await sealAes(key, plaintext, deviceAad(state));
  return { epk: toBase64Url(epkRaw), sealed: toBase64Url(sealed) };
}

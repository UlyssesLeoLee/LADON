// Reference implementation of the device side of the sign-in protocol. The LADON client must match it.
import { DEVICE_INFO, deviceAad } from '../../lib/device';
import { deriveAesKey, openAes } from '../../lib/crypto';
import { asBuf, concatBytes, fromBase64Url, toBase64Url } from '../../lib/encoding';

export interface DeviceKeys {
  privateKey: CryptoKey;
  publicRaw: Uint8Array;
  publicText: string;
}

export async function generateDeviceKeys(): Promise<DeviceKeys> {
  const pair = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, ['deriveBits']);
  const publicRaw = new Uint8Array(await crypto.subtle.exportKey('raw', pair.publicKey));
  return { privateKey: pair.privateKey, publicRaw, publicText: toBase64Url(publicRaw) };
}

export async function openForDevice(
  keys: DeviceKeys,
  state: string,
  epkText: string,
  sealedText: string,
): Promise<Uint8Array> {
  const epkRaw = fromBase64Url(epkText);
  const epk = await crypto.subtle.importKey('raw', asBuf(epkRaw), { name: 'ECDH', namedCurve: 'P-256' }, false, []);
  const shared = new Uint8Array(await crypto.subtle.deriveBits({ name: 'ECDH', public: epk }, keys.privateKey, 256));
  const key = await deriveAesKey(shared, concatBytes(epkRaw, keys.publicRaw), DEVICE_INFO);
  return openAes(key, fromBase64Url(sealedText), deviceAad(state));
}

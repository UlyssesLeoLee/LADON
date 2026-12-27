import { test } from 'node:test';
import assert from 'node:assert/strict';
import { openAes, sealAes, deriveAesKey } from '../lib/crypto';
import { fromBase64Url, randomBytes, toBase64Url, utf8, fromUtf8 } from '../lib/encoding';
import { parseDevicePublicKey } from '../lib/device';
import { generateDeviceKeys } from './helpers/device-client';

test('base64url round-trips and rejects foreign alphabets', () => {
  const bytes = randomBytes(40);
  assert.deepEqual(fromBase64Url(toBase64Url(bytes)), bytes);
  assert.throws(() => fromBase64Url('abc+def'));
  assert.throws(() => fromBase64Url('abc=='));
});

test('AES-GCM seal/open round-trips and fails on wrong AAD or tampering', async () => {
  const key = await deriveAesKey(randomBytes(32), new Uint8Array(0), 'test');
  const sealed = await sealAes(key, utf8('secret refresh token'), utf8('aad-1'));
  assert.equal(fromUtf8(await openAes(key, sealed, utf8('aad-1'))), 'secret refresh token');

  await assert.rejects(openAes(key, sealed, utf8('aad-2')));

  const tampered = new Uint8Array(sealed);
  tampered[tampered.length - 1] ^= 0x01;
  await assert.rejects(openAes(key, tampered, utf8('aad-1')));
});

test('HKDF labels separate keys derived from the same secret', async () => {
  const ikm = randomBytes(32);
  const a = await deriveAesKey(ikm, new Uint8Array(0), 'purpose-a');
  const b = await deriveAesKey(ikm, new Uint8Array(0), 'purpose-b');
  const sealed = await sealAes(a, utf8('x'), utf8('aad'));
  await assert.rejects(openAes(b, sealed, utf8('aad')));
});

test('device public key: accepts a real P-256 point, rejects bad length, prefix and off-curve bytes', async () => {
  const device = await generateDeviceKeys();
  const parsed = await parseDevicePublicKey(device.publicText);
  assert.equal(parsed.raw.length, 65);

  await assert.rejects(parseDevicePublicKey(toBase64Url(device.publicRaw.subarray(0, 64))));

  const wrongPrefix = new Uint8Array(device.publicRaw);
  wrongPrefix[0] = 0x02;
  await assert.rejects(parseDevicePublicKey(toBase64Url(wrongPrefix)));

  const offCurve = new Uint8Array(device.publicRaw);
  offCurve[64] ^= 0xff; // changes y, so the point no longer satisfies the curve equation
  await assert.rejects(parseDevicePublicKey(toBase64Url(offCurve)));
});

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parseDevicePublicKey, sealForDevice } from '../lib/device';
import { utf8, fromUtf8 } from '../lib/encoding';
import { generateDeviceKeys, openForDevice } from './helpers/device-client';

const STATE = 'device-state-0123456789';

test('payload sealed to a device opens only with that device and that state', async () => {
  const device = await generateDeviceKeys();
  const other = await generateDeviceKeys();
  const parsed = await parseDevicePublicKey(device.publicText);

  const { epk, sealed } = await sealForDevice(parsed, STATE, utf8('{"refresh_token":"r"}'));
  assert.equal(fromUtf8(await openForDevice(device, STATE, epk, sealed)), '{"refresh_token":"r"}');

  await assert.rejects(openForDevice(other, STATE, epk, sealed), 'a different device must not open it');
  await assert.rejects(openForDevice(device, 'another-state-0123456', epk, sealed), 'the state binds the payload');
});

test('each sealing uses a fresh ephemeral key', async () => {
  const device = await generateDeviceKeys();
  const parsed = await parseDevicePublicKey(device.publicText);
  const a = await sealForDevice(parsed, STATE, utf8('same'));
  const b = await sealForDevice(parsed, STATE, utf8('same'));
  assert.notEqual(a.epk, b.epk);
  assert.notEqual(a.sealed, b.sealed);
});

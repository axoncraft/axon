import test from 'node:test';
import assert from 'node:assert/strict';
import { isVersionSkipped } from '../src/components/mobileUpdate.ts';

function sampleCheck(overrides = {}) {
  return {
    current: '0.0.8',
    latest: 'v0.0.9',
    update_available: true,
    release_url: 'https://example.invalid/releases/v0.0.9',
    download_url: 'https://example.invalid/axon-0.0.9-aarch64.apk',
    published_at: '2026-12-08T00:00:00Z',
    error: '',
    hint: '',
    ...overrides,
  };
}

test('移动端跳过版本判断忽略 v 前缀差异', () => {
  assert.equal(isVersionSkipped(sampleCheck(), null), false);
  assert.equal(isVersionSkipped(sampleCheck(), '0.0.9'), true);
  assert.equal(isVersionSkipped(sampleCheck(), 'v0.0.9'), true);
  assert.equal(isVersionSkipped(sampleCheck(), '0.0.8'), false);
  assert.equal(isVersionSkipped(sampleCheck({ update_available: false }), '0.0.9'), false);
});

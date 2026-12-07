import test from 'node:test';
import assert from 'node:assert/strict';
import { decodeQrPixels } from '../src/components/qrDecode.ts';

/** 构造一个最小可用的像素输入。 */
function pixels(width = 4, height = 4) {
  return { data: new Uint8ClampedArray(width * height * 4), width, height };
}

test('解码结果去掉首尾空白，空内容视为没扫到', () => {
  const hit = decodeQrPixels(pixels(), () => ({ data: '   axon://pair/v1?payload=abc   ' }));
  assert.equal(hit, 'axon://pair/v1?payload=abc');

  const blank = decodeQrPixels(pixels(), () => ({ data: '   ' }));
  assert.equal(blank, null);
});

test('解码器返回空结果时得到 null，而不是异常', () => {
  const miss = decodeQrPixels(pixels(), () => null);
  assert.equal(miss, null);
});

test('尺寸或像素为空时不调用解码器', () => {
  let called = 0;
  const spy = () => {
    called += 1;
    return { data: 'should-not-run' };
  };
  assert.equal(decodeQrPixels({ data: new Uint8ClampedArray(0), width: 0, height: 4 }, spy), null);
  assert.equal(decodeQrPixels({ data: new Uint8ClampedArray(0), width: 4, height: 4 }, spy), null);
  assert.equal(called, 0);
});

test('向解码器透传 attemptBoth，保证反色二维码也能识别', () => {
  let seen = null;
  decodeQrPixels(pixels(), (_data, _width, _height, options) => {
    seen = options;
    return null;
  });
  assert.deepEqual(seen, { inversionAttempts: 'attemptBoth' });
});

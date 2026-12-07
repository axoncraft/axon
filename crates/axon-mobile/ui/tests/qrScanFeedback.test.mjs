import test from 'node:test';
import assert from 'node:assert/strict';
import {
  CAMERA_STALL_FAILURE_THRESHOLD,
  albumQrFailureMessage,
  cameraStallMessage,
} from '../src/components/qrScanFeedback.ts';

test('相册失败三类原因文案互不相同，且只有真的没扫到才让人去换图', () => {
  const unavailable = albumQrFailureMessage('decoder-unavailable');
  const failed = albumQrFailureMessage('decoder-failed');
  const noCode = albumQrFailureMessage('no-code-found');

  assert.equal(new Set([unavailable, failed, noCode]).size, 3);

  // 解码器不可用的两种情形必须直接指向粘贴链接，不能诱导用户反复换截图。
  assert.match(unavailable, /粘贴配对链接/);
  assert.match(failed, /粘贴配对链接/);
  assert.doesNotMatch(failed, /清晰/);

  // 只有解码器正常工作但图里没有码时，才把责任落到图片上。
  assert.match(noCode, /图片/);
});

test('相机未达失败阈值保持沉默，达到阈值才提示环境不可用', () => {
  assert.equal(cameraStallMessage(0), null);
  assert.equal(cameraStallMessage(CAMERA_STALL_FAILURE_THRESHOLD - 1), null);

  const reached = cameraStallMessage(CAMERA_STALL_FAILURE_THRESHOLD);
  assert.ok(reached !== null);
  assert.match(reached, /粘贴配对链接/);
});

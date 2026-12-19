import test from 'node:test';
import assert from 'node:assert/strict';
import {
  dispatchAppBackground,
  dispatchMobileBack,
  dispatchNewIntent,
  exceededLongPressMove,
  registerBackHandler,
  registerBackgroundHandler,
  registerNewIntentHandler,
  resolveImageSaveName,
  shouldSuppressContextMenu,
  snapshotSaveableImage,
} from '../src/layout/nativeBridge.ts';

test('长按移动容差保留小幅抖动，滚动超过阈值即取消保存', () => {
  assert.equal(exceededLongPressMove(0, 0), false);
  assert.equal(exceededLongPressMove(6, 8), false);
  assert.equal(exceededLongPressMove(7, 8), true);
});

test('相册文件名剥离路径与查询串，并按 MIME 补齐扩展名', () => {
  assert.equal(resolveImageSaveName('E:\\docs\\axon-logo.png?x=1', 'image/png'), 'axon-logo.png');
  assert.equal(
    resolveImageSaveName('https://example.com/a/b/photo.jpg', 'image/jpeg'),
    'photo.jpg',
  );
  assert.equal(resolveImageSaveName('无扩展名说明', 'image/webp'), '无扩展名说明.webp');
  assert.equal(resolveImageSaveName('', 'image/gif'), 'axon-image.gif');
});

test('长按快照保留图片地址与文件名提示，确认下载时不再依赖 DOM', () => {
  const snapshot = snapshotSaveableImage({
    currentSrc: '',
    src: 'blob:axon-image-1',
    alt: '备用说明',
    getAttribute: (name) => (name === 'data-axon-save-image' ? 'E:\\docs\\axon-logo.png' : null),
  });
  assert.deepEqual(snapshot, { src: 'blob:axon-image-1', nameHint: 'E:\\docs\\axon-logo.png' });

  const fallback = snapshotSaveableImage({
    currentSrc: 'blob:axon-image-2',
    src: 'blob:ignored',
    alt: '图片说明',
    getAttribute: () => null,
  });
  assert.deepEqual(fallback, { src: 'blob:axon-image-2', nameHint: '图片说明' });
});

test('非文本控件与壳层禁止长按右键菜单，输入框与可选正文保留系统选区菜单', () => {
  assert.equal(shouldSuppressContextMenu('BUTTON', false), true);
  assert.equal(shouldSuppressContextMenu('DIV', false), true);
  assert.equal(shouldSuppressContextMenu('IMG', false), true);
  assert.equal(shouldSuppressContextMenu('INPUT', false), false);
  assert.equal(shouldSuppressContextMenu('textarea', false), false);
  assert.equal(shouldSuppressContextMenu('SPAN', true), false);
  assert.equal(shouldSuppressContextMenu('PRE', true), false);
});

test('已划出文字选区时任意元素都放行原生复制与全选菜单', () => {
  assert.equal(shouldSuppressContextMenu('BUTTON', false, true), false);
  assert.equal(shouldSuppressContextMenu('DIV', false, true), false);
  assert.equal(shouldSuppressContextMenu('IMG', false, true), false);
  assert.equal(shouldSuppressContextMenu('SPAN', false, true), false);
});

test('系统返回拦截栈按后进先出执行，全部注销后返回 false 交由原生退后台', () => {
  assert.equal(dispatchMobileBack(), false);

  const trace = [];
  const offBase = registerBackHandler(() => {
    trace.push('base');
    return true;
  });
  const offSheet = registerBackHandler(() => {
    trace.push('sheet');
    return true;
  });

  assert.equal(dispatchMobileBack(), true);
  assert.deepEqual(trace, ['sheet']);

  offSheet();
  assert.equal(dispatchMobileBack(), true);
  assert.deepEqual(trace, ['sheet', 'base']);

  offBase();
  assert.equal(dispatchMobileBack(), false);
});

test('切后台回调在系统触发时实时执行并可准确注销', () => {
  let count = 0;
  const off = registerBackgroundHandler(() => {
    count += 1;
  });
  dispatchAppBackground();
  assert.equal(count, 1);
  off();
  dispatchAppBackground();
  assert.equal(count, 1);
});

test('前台新 Intent 回调可准确触发并注销', () => {
  let count = 0;
  const off = registerNewIntentHandler(() => {
    count += 1;
  });
  dispatchNewIntent();
  assert.equal(count, 1);
  off();
  dispatchNewIntent();
  assert.equal(count, 1);
});

import test from 'node:test';
import assert from 'node:assert/strict';
import { classifyWindow, resolveViewportState } from '../src/layout/windowClass.ts';

test('竖屏手机宽度一律归入 compact', () => {
  assert.equal(classifyWindow(375, 667), 'compact');
  assert.equal(classifyWindow(412, 915), 'compact');
  assert.equal(classifyWindow(599, 900), 'compact');
});

test('大屏手机横屏高度不足 480 时强制归入 compact 防止多栏压扁正文', () => {
  assert.equal(classifyWindow(915, 412), 'compact');
  assert.equal(classifyWindow(844, 390), 'compact');
  assert.equal(classifyWindow(760, 479), 'compact');
});

test('折叠屏与 iPad 竖屏归入 medium', () => {
  assert.equal(classifyWindow(600, 480), 'medium');
  assert.equal(classifyWindow(768, 1024), 'medium');
  assert.equal(classifyWindow(839, 900), 'medium');
});

test('iPad 横屏与宽分屏归入 expanded', () => {
  assert.equal(classifyWindow(840, 480), 'expanded');
  assert.equal(classifyWindow(1024, 768), 'expanded');
  assert.equal(classifyWindow(1366, 1024), 'expanded');
});

test('五态视口解析：超窄折叠外屏与 Slide Over 启用 ultraCompact', () => {
  const slideOver = resolveViewportState({ width: 320, height: 1024 });
  assert.equal(slideOver.windowClass, 'compact');
  assert.equal(slideOver.ultraCompact, true);
  assert.equal(slideOver.shortViewport, false);
  assert.equal(slideOver.orientation, 'portrait');

  const smallPhone = resolveViewportState({ width: 360, height: 780 });
  assert.equal(smallPhone.windowClass, 'compact');
  assert.equal(smallPhone.ultraCompact, true);
  assert.equal(smallPhone.pointerModality, 'coarse');
  assert.equal(smallPhone.hasPhysicalKeyboard, false);
});

test('五态视口解析：手机横屏触发 shortViewport 且不为 ultraCompact', () => {
  const landscapePhone = resolveViewportState({ width: 844, height: 390 });
  assert.equal(landscapePhone.windowClass, 'compact');
  assert.equal(landscapePhone.ultraCompact, false);
  assert.equal(landscapePhone.shortViewport, true);
  assert.equal(landscapePhone.orientation, 'landscape');
});

test('五态视口解析：平板竖屏、横屏及外设键鼠模态动态切换', () => {
  const ipadPortrait = resolveViewportState({ width: 834, height: 1194 });
  assert.equal(ipadPortrait.windowClass, 'medium');
  assert.equal(ipadPortrait.orientation, 'portrait');
  assert.equal(ipadPortrait.ultraCompact, false);
  assert.equal(ipadPortrait.shortViewport, false);

  const ipadLandscapeTouch = resolveViewportState({
    width: 1194,
    height: 834,
    pointerFine: false,
    nativeHardwareKeyboard: false,
  });
  assert.equal(ipadLandscapeTouch.windowClass, 'expanded');
  assert.equal(ipadLandscapeTouch.pointerModality, 'coarse');
  assert.equal(ipadLandscapeTouch.hasPhysicalKeyboard, false);

  const ipadLandscapeKeyboard = resolveViewportState({
    width: 1194,
    height: 834,
    pointerFine: false,
    nativeHardwareKeyboard: true,
  });
  assert.equal(ipadLandscapeKeyboard.hasPhysicalKeyboard, true);

  const desktopPointer = resolveViewportState({
    width: 1366,
    height: 1024,
    pointerFine: true,
    nativeHardwareKeyboard: false,
  });
  assert.equal(desktopPointer.pointerModality, 'fine');
  assert.equal(desktopPointer.hasPhysicalKeyboard, true);
});

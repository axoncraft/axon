import test from 'node:test';
import assert from 'node:assert/strict';
import {
  clampInspectorWidth,
  INSPECTOR_DOCK_MIN_WIDTH,
  resolveInspectorPlacement,
} from '../src/layout/inspectorPlacement.ts';

test('对话主区宽度达到 760px 时切为右侧停靠面板，低于阈值回落 Sheet', () => {
  assert.equal(resolveInspectorPlacement(INSPECTOR_DOCK_MIN_WIDTH - 1), 'sheet');
  assert.equal(resolveInspectorPlacement(INSPECTOR_DOCK_MIN_WIDTH), 'dock');
  assert.equal(resolveInspectorPlacement(1024), 'dock');
  assert.equal(resolveInspectorPlacement(412), 'sheet');
  assert.equal(resolveInspectorPlacement(Number.NaN), 'sheet');
});

test('停靠面板宽度夹取保证对话区至少留足 400px 且不越出安全上下限', () => {
  assert.equal(clampInspectorWidth(760, 420), 360);
  assert.equal(clampInspectorWidth(760, 340), 340);
  assert.equal(clampInspectorWidth(760, 500), 360);
  assert.equal(clampInspectorWidth(1200, 620), 540);
});

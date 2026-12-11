import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MAX_DEVICE_FACT_CHARS,
  buildDeviceFactsPatch,
  countFactChars,
  describeSaveOutcome,
  isFactDirty,
  validateFactDraft,
} from '../src/components/deviceFactsForm.ts';

const nameField = (draft, baseline = '') => ({ draft, baseline, label: '设备名称' });
const tagField = (draft, baseline = '') => ({ draft, baseline, label: '设备标签' });

test('字符数按 Unicode 码点计，与后端 chars().count() 同口径', () => {
  assert.equal(countFactChars('𠀀'), 1);
  assert.equal('𠀀'.length, 2);
  const maxEmoji = '😀'.repeat(MAX_DEVICE_FACT_CHARS);
  assert.equal(validateFactDraft(nameField(maxEmoji)), null);
  const tooLong = '😀'.repeat(MAX_DEVICE_FACT_CHARS + 1);
  assert.match(validateFactDraft(nameField(tooLong)), /不能超过 64 个字符（当前 65）/);
});

test('拒绝换行与控制字符，接受中文、emoji 与内部空格', () => {
  assert.match(validateFactDraft(nameField('书房\n平板')), /不能包含换行或控制字符/);
  assert.match(validateFactDraft(tagField('书房\t平板')), /不能包含换行或控制字符/);
  assert.match(validateFactDraft(tagField('书房\u007F平板')), /不能包含换行或控制字符/);
  assert.match(validateFactDraft(tagField('书房\u009F平板')), /不能包含换行或控制字符/);
  assert.equal(validateFactDraft(nameField('书房的 😀 平板')), null);
  assert.equal(validateFactDraft(tagField('客厅 平板')), null);
});

test('纯空白等价于清除覆盖，不报「不能为空」', () => {
  assert.equal(validateFactDraft(nameField('   ')), null);
  assert.equal(validateFactDraft(tagField('\t\n')), null);
});

test('仅两端空白差异不算 dirty，内部字符变化才算', () => {
  assert.equal(isFactDirty(nameField('  书房平板 ', '书房平板')), false);
  assert.equal(isFactDirty(nameField('书房 平板', '书房平板')), true);
  assert.equal(isFactDirty(nameField('', '书房平板')), true);
});

test('补丁三态：null 保持现状、空串清除、非空写入 trim 后的值', () => {
  const onlyName = buildDeviceFactsPatch(nameField('书房平板', '旧名字'), tagField('标签', '标签'));
  assert.deepEqual(onlyName, { name: '书房平板', tag: null });

  const clearTag = buildDeviceFactsPatch(nameField('名字', '名字'), tagField('', '旧标签'));
  assert.deepEqual(clearTag, { name: null, tag: '' });

  const untouched = buildDeviceFactsPatch(nameField('名字', '名字'), tagField('标签', '标签'));
  assert.deepEqual(untouched, { name: null, tag: null });

  const invalid = buildDeviceFactsPatch(nameField('名\n字', '名字'), tagField('标签', '标签'));
  assert.match(invalid.error, /不能包含换行或控制字符/);
});

test('保存结果描述如实回述回落值，避免清空后看起来没变', () => {
  const fallbackName = describeSaveOutcome(
    { name: '', tag: null },
    { name: 'Honor-Magic5-Pro', tag: 'phone-pgt-an00', model: 'PGT-AN00' },
  );
  assert.ok(fallbackName.some((line) => line.includes('已回到系统设备名：Honor-Magic5-Pro')));

  const clearedName = describeSaveOutcome(
    { name: '', tag: null },
    { name: null, tag: null, model: null },
  );
  assert.ok(clearedName.some((line) => line.includes('已清除设备名')));

  const derivedTag = describeSaveOutcome(
    { name: null, tag: '' },
    { name: null, tag: 'phone-pgt-an00', model: 'PGT-AN00' },
  );
  assert.ok(derivedTag.some((line) => line.includes('已回到按型号派生的标签：phone-pgt-an00')));

  const untouched = describeSaveOutcome(
    { name: null, tag: null },
    { name: '名字', tag: '标签', model: null },
  );
  assert.ok(untouched.some((line) => line.includes('设备信息没有变化')));
  assert.ok(untouched.some((line) => line.includes('下次与主机配对或新增主机时上报')));
});

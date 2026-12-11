/** 设备三事实表单的纯逻辑：码点计数、字段校验、三态补丁与保存结果描述。 */

/** 与后端 `MAX_FACT_CHARS` 同口径：按 Unicode 码点计。 */
export const MAX_DEVICE_FACT_CHARS = 64;

export function countFactChars(value: string): number {
  return Array.from(value).length;
}

/** Rust `char::is_control` 对应 Unicode Cc（含换行、制表符与 DEL）。 */
export function hasControlChar(value: string): boolean {
  return /[\u0000-\u001F\u007F-\u009F]/.test(value);
}

export interface FactDraft {
  draft: string;
  baseline: string;
  label: '设备名称' | '设备标签';
}

/** 返回字段级错误文案；null 表示通过（空白等价于清除覆盖，不报错）。 */
export function validateFactDraft({ draft, label }: FactDraft): string | null {
  const trimmed = draft.trim();
  if (trimmed === '') return null;
  if (hasControlChar(trimmed)) return `${label}不能包含换行或控制字符`;
  const count = countFactChars(trimmed);
  if (count > MAX_DEVICE_FACT_CHARS) {
    return `${label}不能超过 ${MAX_DEVICE_FACT_CHARS} 个字符（当前 ${count}）`;
  }
  return null;
}

export const isFactDirty = (draft: FactDraft): boolean =>
  draft.draft.trim() !== draft.baseline.trim();

/** 三态：null=保持现状；''=清除覆盖；其余=写入 trim 后的值。 */
export function factPatchValue(draft: FactDraft): string | null {
  if (!isFactDirty(draft)) return null;
  const trimmed = draft.draft.trim();
  return trimmed === '' ? '' : trimmed;
}

export interface DeviceFactsPatch {
  name: string | null;
  tag: string | null;
}

export function buildDeviceFactsPatch(
  name: FactDraft,
  tag: FactDraft,
): { error: string } | DeviceFactsPatch {
  const error = validateFactDraft(name) ?? validateFactDraft(tag);
  if (error !== null) return { error };
  return { name: factPatchValue(name), tag: factPatchValue(tag) };
}

/** 描述保存后的实际结果，避免「清空后看起来什么都没变」。 */
export function describeSaveOutcome(
  patch: DeviceFactsPatch,
  after: { name: string | null; tag: string | null; model: string | null },
): string[] {
  const details: string[] = [];
  if (patch.name === '') {
    details.push(after.name === null ? '已清除设备名' : `已回到系统设备名：${after.name}`);
  } else if (patch.name !== null) {
    details.push(`设备名已更新为：${after.name ?? patch.name}`);
  }
  if (patch.tag === '') {
    details.push(after.tag === null ? '已清除设备标签' : `已回到按型号派生的标签：${after.tag}`);
  } else if (patch.tag !== null) {
    details.push(`设备标签已更新为：${after.tag ?? patch.tag}`);
  }
  if (details.length === 0) {
    details.push('设备信息没有变化');
  }
  details.push('下次与主机配对或新增主机时上报。');
  return details;
}

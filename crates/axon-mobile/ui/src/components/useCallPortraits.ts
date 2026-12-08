import { useEffect, useState } from 'react';

import * as ipc from '@axon/ui-core/ipc';
import type { PersonaSummary } from '@axon/ui-core/personaTypes';
import type { WorkspaceItem } from '@axon/ui-core/types';

/*
 * 通话页的人格身份与头像读取。
 *
 * 1. 名称优先从网关 `/persona/summary` 读取（`soul.identity.name` / `address`），
 *    未就绪时分别兜底为「Axon」与「我」；
 * 2. AI 头像优先调用 `ipc.personaPortrait()`，不强依赖 `.axon` 工作区是否已挂载，
 *    失败后再回退到 `.axon` 工作区候选路径；
 * 3. 用户头像从 `.axon` 工作区 `identity/` 目录下常见文件名按序读取，读不到由视图画首字头像。
 */

const PORTRAIT_CANDIDATES = [
  'persona/art-halfbody.png',
  'persona/image-01.png',
  'persona/art-fullbody.png',
] as const;

const AVATAR_CANDIDATES = [
  'identity/avatar.png',
  'identity/image-01.png',
  'identity/avatar.jpg',
  'identity/avatar.jpeg',
  'identity/avatar.webp',
] as const;

const DEFAULT_PERSONA_NAME = 'Axon';
const DEFAULT_USER_NAME = '我';

/** 从人格摘要解析通话展示名与用户称呼；字段缺失或空白时回落安全默认值。 */
export function resolveCallNames(summary: PersonaSummary | null): {
  personaName: string;
  userName: string;
} {
  const personaName = summary?.soul?.identity?.name?.trim() || DEFAULT_PERSONA_NAME;
  const userName = summary?.soul?.identity?.address?.trim() || DEFAULT_USER_NAME;
  return { personaName, userName };
}

/** 安全提取姓名首字符（按 Unicode 码点切片，避免代理对截断）。 */
export function initialOf(name: string, fallback: string): string {
  const trimmed = name.trim();
  if (trimmed.length === 0) return fallback;
  return Array.from(trimmed)[0] ?? fallback;
}

/** 第一张读得出来的图；全都读不到时返回 null。 */
async function firstReadable(
  workspacePath: string,
  candidates: readonly string[],
  isCancelled: () => boolean,
): Promise<string | null> {
  for (const relativePath of candidates) {
    try {
      const file = await ipc.readWorkspaceBytes(workspacePath, relativePath);
      if (isCancelled()) return null;
      return `data:${file.mime};base64,${file.data_base64}`;
    } catch {
      // 换下一个候选；都不行就交给调用方画默认外观。
    }
  }
  return null;
}

export interface CallPortraitsOptions {
  workspaces: readonly WorkspaceItem[];
  isConnected?: boolean;
  profileKey?: string;
  refreshKey?: number;
}

export interface CallPortraits {
  /** 人格名称：来自 SOUL.md identity.name。 */
  personaName: string;
  /** 用户称呼：来自 SOUL.md identity.address。 */
  userName: string;
  /** 通话页 AI 头像 / 形象照 data URL。 */
  portraitUrl: string | null;
  /** 通话页用户头像 data URL。 */
  userAvatarUrl: string | null;
}

export function useCallPortraits({
  workspaces,
  isConnected = true,
  profileKey = '',
  refreshKey = 0,
}: CallPortraitsOptions): CallPortraits {
  const [personaName, setPersonaName] = useState(DEFAULT_PERSONA_NAME);
  const [userName, setUserName] = useState(DEFAULT_USER_NAME);
  const [portraitUrl, setPortraitUrl] = useState<string | null>(null);
  const [userAvatarUrl, setUserAvatarUrl] = useState<string | null>(null);

  const axonWorkspace = workspaces.find(
    (ws) => ws.name === '.axon' || ws.path.endsWith('.axon'),
  );
  const workspacePath = axonWorkspace?.path ?? null;

  // 切换主机档案时先清掉上一台主机的名称与头像，防止串台。
  useEffect(() => {
    setPersonaName(DEFAULT_PERSONA_NAME);
    setUserName(DEFAULT_USER_NAME);
    setPortraitUrl(null);
    setUserAvatarUrl(null);
  }, [profileKey]);

  useEffect(() => {
    if (!isConnected) return undefined;
    let cancelled = false;
    void ipc
      .personaSummary()
      .then((summary) => {
        if (cancelled) return;
        const resolved = resolveCallNames(summary);
        setPersonaName(resolved.personaName);
        setUserName(resolved.userName);
      })
      .catch(() => {});

    void (async () => {
      try {
        const portrait = await ipc.personaPortrait();
        if (!cancelled && portrait.base64.length > 0) {
          const mime = portrait.mime || 'image/png';
          setPortraitUrl(`data:${mime};base64,${portrait.base64}`);
          return;
        }
      } catch {
        // 网关未放置默认半身像时，交由下方工作区兜底 effect 尝试读取。
      }
      if (!cancelled) setPortraitUrl(null);
    })();

    return () => {
      cancelled = true;
    };
  }, [isConnected, profileKey, refreshKey]);

  useEffect(() => {
    if (!isConnected || workspacePath === null || portraitUrl !== null) return undefined;
    let cancelled = false;
    void firstReadable(workspacePath, PORTRAIT_CANDIDATES, () => cancelled).then((fallbackUrl) => {
      if (!cancelled && fallbackUrl !== null) setPortraitUrl(fallbackUrl);
    });
    return () => {
      cancelled = true;
    };
  }, [isConnected, profileKey, refreshKey, workspacePath, portraitUrl]);

  useEffect(() => {
    if (!isConnected || workspacePath === null) return undefined;
    let cancelled = false;
    void firstReadable(workspacePath, AVATAR_CANDIDATES, () => cancelled).then((url) => {
      if (!cancelled) setUserAvatarUrl(url);
    });
    return () => {
      cancelled = true;
    };
  }, [isConnected, profileKey, refreshKey, workspacePath]);

  return { personaName, userName, portraitUrl, userAvatarUrl };
}

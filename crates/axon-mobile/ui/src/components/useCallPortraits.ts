import { useEffect, useMemo, useRef, useState } from 'react';

import * as ipc from '@axon/ui-core/ipc';
import {
  ensurePersonaProfileLoaded,
  invalidatePersonaProfileCache,
  usePersonaProfile,
  type PersonaVisualBundle,
} from '@axon/ui-core/personaAssets';
import type { PersonaSummary } from '@axon/ui-core/personaTypes';
import type { WorkspaceItem } from '@axon/ui-core/types';

/*
 * 移动端人格身份、L2 活态视觉图层与用户头像读取。
 *
 * 1. 人格名称、角色定位与 L2 差分图层统一复用共享 `usePersonaProfile()`，
 *    避免与首屏迎候台、输入坞声学舞台重复抓取大图，并自动拥有自然眨眼与口型同步；
 * 2. 切换远端主机档案（profileKey）或人设配置变更（refreshKey）时立即失效并重刷缓存，
 *    防止跨主机串台；
 * 3. 旧版宿主机尚未暴露 `/persona/assets` 且无默认半身像时，继续回退 `.axon` 工作区候选图；
 * 4. 用户头像从 `.axon` 工作区 `identity/` 目录下常见文件名按序读取，读不到由视图画首字头像。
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
  /** 人格角色一句话定位：来自 SOUL.md identity.role。 */
  personaRole: string;
  /** 是否配置了有效人格内核。 */
  personaReady: boolean;
  /** 用户称呼：来自 SOUL.md identity.address。 */
  userName: string;
  /** 通话页 AI 头像 / 形象照 data URL。 */
  portraitUrl: string | null;
  /** 共享 L2 活态头像图层包（缺差分图时自动无感降级 L1 / 首字徽章）。 */
  visuals: PersonaVisualBundle;
  /** 通话页用户头像 data URL。 */
  userAvatarUrl: string | null;
}

export function useCallPortraits({
  workspaces,
  isConnected = true,
  profileKey = '',
  refreshKey = 0,
}: CallPortraitsOptions): CallPortraits {
  const persona = usePersonaProfile(isConnected);
  const [fallbackPortraitUrl, setFallbackPortraitUrl] = useState<string | null>(null);
  const [userAvatarUrl, setUserAvatarUrl] = useState<string | null>(null);
  const lastCacheKeyRef = useRef<string>('');
  const lastProfileKeyRef = useRef<string>('');

  const axonWorkspace = workspaces.find(
    (ws) => ws.name === '.axon' || ws.path.endsWith('.axon'),
  );
  const workspacePath = axonWorkspace?.path ?? null;

  // 切换主机档案或人设更新时立即失效共享人格缓存，杜绝跨主机串台。
  useEffect(() => {
    const cacheKey = `${profileKey}:${refreshKey}`;
    if (lastCacheKeyRef.current === cacheKey) return;
    const hadPrevious = lastCacheKeyRef.current.length > 0;
    const profileChanged =
      lastProfileKeyRef.current.length > 0 && lastProfileKeyRef.current !== profileKey;
    lastCacheKeyRef.current = cacheKey;
    lastProfileKeyRef.current = profileKey;
    setFallbackPortraitUrl(null);
    setUserAvatarUrl(null);
    if (hadPrevious) {
      invalidatePersonaProfileCache({ reset: profileChanged });
    }
    if (isConnected) {
      void ensurePersonaProfileLoaded(hadPrevious);
    }
  }, [isConnected, profileKey, refreshKey]);

  useEffect(() => {
    if (!isConnected || workspacePath === null || persona.visuals.baseUrl !== null) {
      return undefined;
    }
    let cancelled = false;
    void firstReadable(workspacePath, PORTRAIT_CANDIDATES, () => cancelled).then((fallbackUrl) => {
      if (!cancelled && fallbackUrl !== null) setFallbackPortraitUrl(fallbackUrl);
    });
    return () => {
      cancelled = true;
    };
  }, [isConnected, profileKey, refreshKey, workspacePath, persona.visuals.baseUrl]);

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

  const visuals = useMemo<PersonaVisualBundle>(() => {
    if (persona.visuals.baseUrl !== null || fallbackPortraitUrl === null) {
      return persona.visuals;
    }
    return {
      baseUrl: fallbackPortraitUrl,
      eyeHalfUrl: null,
      eyeClosedUrl: null,
      mouthMidUrl: null,
      mouthOpenUrl: null,
      hasL2Overlays: false,
    };
  }, [persona.visuals, fallbackPortraitUrl]);

  return {
    personaName: persona.name || DEFAULT_PERSONA_NAME,
    personaRole: persona.role,
    personaReady: persona.ready,
    userName: persona.address || DEFAULT_USER_NAME,
    portraitUrl: visuals.baseUrl,
    visuals,
    userAvatarUrl,
  };
}

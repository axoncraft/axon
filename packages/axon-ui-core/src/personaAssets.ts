import React from 'react';
import * as ipc from './ipc';
import type { PersonaPortrait, PersonaSummary } from './personaTypes';

/*
 * 动态形象资产发现与共享缓存。
 *
 * 所有人格资料与立绘都经网关 `/api/v1/persona/summary`、`/api/v1/persona/assets`
 * 与 `/api/v1/persona/portrait/<file>` 读取，严禁写死本机路径。
 * 同一窗口生命周期内共享一份加载结果，避免首屏、输入坞与侧栏重复请求大图。
 */

/** 解析完成后的 L2 活态头像图层组（缺失图层自动为 null，由渲染层无感降级）。 */
export interface PersonaVisualBundle {
  /** 主人像底图（Data URL）。 */
  baseUrl: string | null;
  /** 半闭眼差分图层（L2 眨眼中间帧）。 */
  eyeHalfUrl: string | null;
  /** 闭眼差分图层（L2 眨眼峰值帧）。 */
  eyeClosedUrl: string | null;
  /** 半张口差分图层（L2 说话中电平帧）。 */
  mouthMidUrl: string | null;
  /** 张口差分图层（L2 说话高电平帧）。 */
  mouthOpenUrl: string | null;
  /** 是否具备完整 L2 差分图层。 */
  hasL2Overlays: boolean;
}

/** 供工作台首屏、输入坞、侧栏与灵动岛共用的聚合人格档案。 */
export interface PersonaProfileSnapshot {
  /** 是否已完成首次拉取（含失败降级）。 */
  loaded: boolean;
  /** 是否配置了有效的人格内核（SOUL.md 就绪）。 */
  ready: boolean;
  /** 人格名称；未配置时为空字符串。 */
  name: string;
  /** 对用户的称呼（如「先生」）；未配置时为空字符串。 */
  address: string;
  /** 角色定位一句话；未配置时为空字符串。 */
  role: string;
  /** 视觉图层集合。 */
  visuals: PersonaVisualBundle;
}

const EMPTY_VISUALS: PersonaVisualBundle = {
  baseUrl: null,
  eyeHalfUrl: null,
  eyeClosedUrl: null,
  mouthMidUrl: null,
  mouthOpenUrl: null,
  hasL2Overlays: false,
};

const INITIAL_SNAPSHOT: PersonaProfileSnapshot = {
  loaded: false,
  ready: false,
  name: '',
  address: '',
  role: '',
  visuals: EMPTY_VISUALS,
};

/** 主人像底图的优先级顺序；未命中时回退到目录内第一张非差分图。 */
const BASE_CANDIDATE_PREFIXES = [
  'avatar-base.',
  'image-01.',
  'art-halfbody.',
  'portrait.',
  'art-fullbody.',
] as const;

let cachedSnapshot: PersonaProfileSnapshot | null = null;
let inflightLoad: Promise<PersonaProfileSnapshot> | null = null;
let loadGeneration = 0;
const subscribers = new Set<(snapshot: PersonaProfileSnapshot) => void>();

/** 把网关返回的 Base64 载荷转为可直接喂给 `<img>` 的 Data URL。 */
export function portraitToDataUrl(portrait: PersonaPortrait | null | undefined): string | null {
  if (portrait === null || portrait === undefined) return null;
  const base64 = (portrait.base64 ?? '').trim();
  if (base64.length === 0) return null;
  const mime = (portrait.mime ?? 'image/png').trim() || 'image/png';
  return `data:${mime};base64,${base64}`;
}

/** 按优先级从文件清单里挑出底图与 L2 差分图层文件名（纯函数，便于单测）。 */
export function pickPersonaAssetFiles(files: readonly string[]): {
  base: string | null;
  eyeHalf: string | null;
  eyeClosed: string | null;
  mouthMid: string | null;
  mouthOpen: string | null;
} {
  const normalized = files.map((file) => ({ raw: file, lower: file.toLowerCase() }));
  const findByStem = (stem: string): string | null => {
    const webp = normalized.find((item) => item.lower === `${stem}.webp`);
    if (webp !== undefined) return webp.raw;
    const png = normalized.find((item) => item.lower === `${stem}.png`);
    return png?.raw ?? null;
  };

  let base: string | null = null;
  for (const prefix of BASE_CANDIDATE_PREFIXES) {
    const match = normalized.find((item) => item.lower.startsWith(prefix));
    if (match !== undefined) {
      base = match.raw;
      break;
    }
  }
  if (base === null) {
    const firstNonOverlay = normalized.find(
      (item) =>
        !item.lower.startsWith('overlay-') &&
        (item.lower.endsWith('.webp') || item.lower.endsWith('.png')),
    );
    base = firstNonOverlay?.raw ?? null;
  }

  return {
    base,
    eyeHalf: findByStem('overlay-eye-half'),
    eyeClosed: findByStem('overlay-eye-closed'),
    mouthMid: findByStem('overlay-mouth-mid'),
    mouthOpen: findByStem('overlay-mouth-open'),
  };
}

/** 根据本地时间返回克制的中文时段问候语。 */
export function timeOfDayGreeting(now: Date = new Date()): string {
  const hour = now.getHours();
  if (hour < 6) return '夜深了';
  if (hour < 11) return '早上好';
  if (hour < 14) return '中午好';
  if (hour < 18) return '下午好';
  return '晚上好';
}

/** 构造首屏主问候标题（带称呼与不带称呼两档自然过渡）。 */
export function buildHeroGreeting(address: string, now: Date = new Date()): string {
  const period = timeOfDayGreeting(now);
  const cleanAddress = address.trim();
  return cleanAddress.length > 0 ? `${period}，${cleanAddress}。` : `${period}。`;
}

/** 构造首字母/单字降级徽章文字。 */
export function personaMonogram(name: string): string {
  const trimmed = name.trim();
  if (trimmed.length === 0) return 'A';
  return trimmed.slice(0, 1).toUpperCase();
}

async function fetchPortraitSafe(file: string | null): Promise<string | null> {
  if (file === null) return null;
  try {
    const payload = await ipc.personaPortraitFile(file);
    return portraitToDataUrl(payload);
  } catch {
    return null;
  }
}

async function loadBundleFromGateway(): Promise<PersonaProfileSnapshot> {
  let summary: PersonaSummary | null = null;
  try {
    summary = await ipc.personaSummary();
  } catch {
    summary = null;
  }

  const ready = summary?.soul?.ready === true;
  const name = (summary?.soul?.identity?.name ?? '').trim();
  const address = (summary?.soul?.identity?.address ?? '').trim();
  const role = (summary?.soul?.identity?.role ?? '').trim();

  let files: string[] = [];
  let assetsRouteAvailable = true;
  try {
    const response = await ipc.personaAssets();
    files = Array.isArray(response?.files) ? response.files : [];
  } catch {
    assetsRouteAvailable = false;
  }

  let visuals: PersonaVisualBundle = EMPTY_VISUALS;
  if (assetsRouteAvailable && files.length > 0) {
    const picked = pickPersonaAssetFiles(files);
    const [baseUrl, eyeHalfUrl, eyeClosedUrl, mouthMidUrl, mouthOpenUrl] = await Promise.all([
      fetchPortraitSafe(picked.base),
      fetchPortraitSafe(picked.eyeHalf),
      fetchPortraitSafe(picked.eyeClosed),
      fetchPortraitSafe(picked.mouthMid),
      fetchPortraitSafe(picked.mouthOpen),
    ]);
    visuals = {
      baseUrl,
      eyeHalfUrl,
      eyeClosedUrl,
      mouthMidUrl,
      mouthOpenUrl,
      hasL2Overlays:
        baseUrl !== null &&
        (eyeClosedUrl !== null || mouthMidUrl !== null || mouthOpenUrl !== null),
    };
  } else if (!assetsRouteAvailable) {
    // 兼容旧版守护进程尚未暴露 `/persona/assets` 时的单一半身像回退。
    try {
      const legacy = await ipc.personaPortrait();
      const baseUrl = portraitToDataUrl(legacy);
      if (baseUrl !== null) {
        visuals = { ...EMPTY_VISUALS, baseUrl };
      }
    } catch {
      // 无立绘时按纯徽章无感降级。
    }
  }

  return {
    loaded: true,
    ready,
    name,
    address,
    role,
    visuals,
  };
}

function publish(snapshot: PersonaProfileSnapshot): void {
  cachedSnapshot = snapshot;
  subscribers.forEach((listener) => listener(snapshot));
}

/** 触发一次人格档案读取（并发合并、成功后复用缓存）。 */
export function ensurePersonaProfileLoaded(force = false): Promise<PersonaProfileSnapshot> {
  if (!force && cachedSnapshot !== null) {
    return Promise.resolve(cachedSnapshot);
  }
  if (!force && inflightLoad !== null) {
    return inflightLoad;
  }
  if (force) {
    loadGeneration += 1;
  }
  const generation = loadGeneration;
  const promise = loadBundleFromGateway()
    .then((snapshot) => {
      if (generation !== loadGeneration) {
        return cachedSnapshot ?? INITIAL_SNAPSHOT;
      }
      publish(snapshot);
      return snapshot;
    })
    .finally(() => {
      if (inflightLoad === promise) inflightLoad = null;
    });
  inflightLoad = promise;
  return promise;
}

/**
 * 清空人格资产缓存并在下次读取时刷新（例如修改人设或切换连接档案后）。
 *
 * 传入 `{ reset: true }` 时立刻把已订阅视图复位到空态，避免跨主机切档期间短暂展示旧主机的立绘与名称。
 */
export function invalidatePersonaProfileCache(options?: { reset?: boolean }): void {
  loadGeneration += 1;
  cachedSnapshot = null;
  inflightLoad = null;
  if (options?.reset === true) {
    subscribers.forEach((listener) => listener(INITIAL_SNAPSHOT));
  }
}

/** React Hook：共享订阅网关动态加载的人格档案与 L2 视觉图层。 */
export function usePersonaProfile(enabled = true): PersonaProfileSnapshot {
  const [snapshot, setSnapshot] = React.useState<PersonaProfileSnapshot>(
    () => cachedSnapshot ?? INITIAL_SNAPSHOT,
  );

  React.useEffect(() => {
    subscribers.add(setSnapshot);
    if (enabled) {
      void ensurePersonaProfileLoaded();
    }
    return () => {
      subscribers.delete(setSnapshot);
    };
  }, [enabled]);

  return snapshot;
}

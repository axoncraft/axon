import { call, isDesktopHost } from './backend';

const UI_STATUS_CACHE_TTL_MS = 5 * 60 * 1_000;
const UI_STATUS_DISABLED_TTL_MS = 15 * 60 * 1_000;
const MOBILE_WEB_L1_TTL_MS = 10 * 60 * 1_000;
const MOBILE_WEB_RETRY_INTERVAL_MS = 5 * 60 * 1_000;
const MOBILE_WEB_SUBMIT_BOUND_MS = 1_800;

let cachedDaemonStatus: { value: DaemonLocationStatus; fetchedAtMs: number } | null = null;
let webLocationCapturePromise: Promise<void> | null = null;
let lastWebLocationAttemptMs = 0;

/** 网关地理位置总状态与当前服务商配置。 */
export interface DaemonLocationStatus {
  enabled: boolean;
  provider: string;
  apiKeyEnv: string;
  apiKeyConfigured: boolean;
  /** 腾讯签名密钥（SK）环境变量名；旧网关不返回。 */
  secretKeyEnv?: string;
  secretKeyConfigured?: boolean;
  daemonAddress?: string | null;
  daemonUpdatedAtMs?: number | null;
  daemonStatus: string;
  l2CacheEntries: number;
}

/** 本机客户端位置状态只读视图。 */
export interface ClientLocationStateView {
  address?: string | null;
  source?: string | null;
  accuracyMeters?: number | null;
  updatedAtMs?: number | null;
  status: string;
  available: boolean;
  provider?: string | null;
}

/** 地图服务商密钥连通性与逆地理测试结果。 */
export interface LocationTestResult {
  ok: boolean;
  provider: string;
  address?: string | null;
  message: string;
  latencyMs: number;
}

/** 使前端网关位置开关软缓存失效（切换配置、厂商、档案或密钥后调用）。 */
export function invalidateLocationStatusCache(): void {
  cachedDaemonStatus = null;
  lastWebLocationAttemptMs = 0;
}

/** 在异步写配置/密钥操作成功后自动失效前端位置软缓存。 */
export async function withLocationCacheInvalidation<T>(task: Promise<T>): Promise<T> {
  const result = await task;
  invalidateLocationStatusCache();
  return result;
}

/** 读取网关地理位置总开关、厂商与网关当前街道位置。 */
export const locationStatus = async (): Promise<DaemonLocationStatus> => {
  const status = await call<DaemonLocationStatus>('location_status');
  cachedDaemonStatus = { value: status, fetchedAtMs: Date.now() };
  return status;
};

/** 强制刷新网关所在机器的硬件位置并解析街道文本。 */
export const locationRefreshDaemon = (): Promise<DaemonLocationStatus> =>
  call('location_refresh_daemon');

/** 测试高德开放平台或腾讯位置服务逆地理编码连通性。 */
export const locationTestProvider = (provider?: string): Promise<LocationTestResult> =>
  call('location_test_provider', provider ? { provider } : {});

/** 读取本机客户端已缓存的街道位置状态。 */
export const clientLocationState = (): Promise<ClientLocationStateView> =>
  call('client_location_state');

/** 上报网页端获取的硬件坐标（iOS WebView 回退通道）。 */
export const mobileSetClientLocationSample = (
  latitude: number,
  longitude: number,
  accuracyMeters?: number,
  source = 'unknown',
  resolveNow = true,
): Promise<ClientLocationStateView> =>
  call('mobile_set_client_location_sample', {
    latitude,
    longitude,
    accuracyMeters,
    source,
    resolveNow,
  });

function isMobileWebGeolocationHost(): boolean {
  if (isDesktopHost() || typeof navigator === 'undefined') {
    return false;
  }
  return !/Android/i.test(navigator.userAgent) && navigator.geolocation !== undefined;
}

function readWebGeolocation(): Promise<GeolocationPosition> {
  return new Promise((resolve, reject) => {
    if (typeof navigator === 'undefined' || navigator.geolocation === undefined) {
      reject(new Error('当前宿主环境不支持浏览器定位'));
      return;
    }
    navigator.geolocation.getCurrentPosition(resolve, (err) => reject(new Error(err.message)), {
      enableHighAccuracy: true,
      timeout: 3000,
      maximumAge: 60_000,
    });
  });
}

async function readCachedLocationStatus(): Promise<DaemonLocationStatus | null> {
  const now = Date.now();
  if (cachedDaemonStatus !== null) {
    const ttl = cachedDaemonStatus.value.enabled
      ? UI_STATUS_CACHE_TTL_MS
      : UI_STATUS_DISABLED_TTL_MS;
    if (now - cachedDaemonStatus.fetchedAtMs > ttl) {
      void locationStatus().catch(() => {});
    }
    return cachedDaemonStatus.value;
  }
  try {
    return await locationStatus();
  } catch {
    return null;
  }
}

/** 网关健康探测后预热移动端网页宿主的位置开关软缓存，减少首条消息等待。 */
export function prewarmMobileWebLocationStatus(): void {
  if (!isMobileWebGeolocationHost() || cachedDaemonStatus !== null) {
    return;
  }
  void readCachedLocationStatus();
}

/**
 * 移动端非 Android 宿主（如 iOS WKWebView）发消息前有界等待位置写入 L1 缓存。
 *
 * 桌面端与 Android 均由 Rust 原生通道完成采集，此处零开销返回；超时（1.8s）或失败均放行提交。
 */
export async function ensureMobileWebLocationFreshBeforeSubmit(): Promise<void> {
  if (!isMobileWebGeolocationHost()) {
    return;
  }
  if (cachedDaemonStatus !== null && !cachedDaemonStatus.value.enabled) {
    return;
  }
  if (webLocationCapturePromise === null) {
    webLocationCapturePromise = (async () => {
      try {
        const status = await readCachedLocationStatus();
        if (status === null || !status.enabled || !status.apiKeyConfigured) {
          return;
        }
        const current = await clientLocationState();
        const updatedAt = current.updatedAtMs ?? 0;
        const providerMatches = !current.provider || current.provider === status.provider;
        if (
          updatedAt > 0 &&
          Date.now() - updatedAt <= MOBILE_WEB_L1_TTL_MS &&
          providerMatches
        ) {
          return;
        }
        const now = Date.now();
        if (now - lastWebLocationAttemptMs < MOBILE_WEB_RETRY_INTERVAL_MS) {
          return;
        }
        lastWebLocationAttemptMs = now;
        const position = await readWebGeolocation();
        await mobileSetClientLocationSample(
          position.coords.latitude,
          position.coords.longitude,
          Number.isFinite(position.coords.accuracy) ? position.coords.accuracy : undefined,
          'unknown',
          false,
        );
      } catch {
        // 发消息旁路静默采集，失败不影响消息提交，也不重复打扰用户。
      } finally {
        webLocationCapturePromise = null;
      }
    })();
  }
  await Promise.race([
    webLocationCapturePromise,
    new Promise<void>((resolve) => {
      setTimeout(resolve, MOBILE_WEB_SUBMIT_BOUND_MS);
    }),
  ]);
}

/** 立即刷新本机客户端位置；若在 iOS WebView 环境则自动回退浏览器定位 API。 */
export async function clientRefreshLocation(): Promise<ClientLocationStateView> {
  try {
    return await call('client_refresh_location');
  } catch (failure) {
    const message = failure instanceof Error ? failure.message : String(failure ?? '');
    if (!isDesktopHost() && message.includes('USE_WEB_GEOLOCATION')) {
      const position = await readWebGeolocation();
      return mobileSetClientLocationSample(
        position.coords.latitude,
        position.coords.longitude,
        Number.isFinite(position.coords.accuracy) ? position.coords.accuracy : undefined,
        'unknown',
      );
    }
    throw failure;
  }
}

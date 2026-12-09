import { call, isDesktopHost } from './backend';

const UI_STATUS_CACHE_TTL_MS = 5 * 60 * 1_000;
const MOBILE_WEB_L1_TTL_MS = 10 * 60 * 1_000;
const MOBILE_WEB_RETRY_INTERVAL_MS = 5 * 60 * 1_000;

let cachedDaemonStatus: { value: DaemonLocationStatus; fetchedAtMs: number } | null = null;
let webLocationRefreshInFlight = false;
let lastWebLocationAttemptMs = 0;

/** 网关地理位置总状态与当前服务商配置。 */
export interface DaemonLocationStatus {
  enabled: boolean;
  provider: string;
  apiKeyEnv: string;
  apiKeyConfigured: boolean;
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
): Promise<ClientLocationStateView> =>
  call('mobile_set_client_location_sample', {
    latitude,
    longitude,
    accuracyMeters,
    source,
  });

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
  if (
    cachedDaemonStatus !== null &&
    now - cachedDaemonStatus.fetchedAtMs <= UI_STATUS_CACHE_TTL_MS
  ) {
    return cachedDaemonStatus.value;
  }
  try {
    return await locationStatus();
  } catch {
    return cachedDaemonStatus?.value ?? null;
  }
}

/**
 * 移动端非 Android 宿主（如 iOS WKWebView）发消息前触发异步位置刷新（不阻塞消息发送）。
 *
 * 桌面端与 Android 均由 Rust 原生通道完成采集，此处直接零开销返回。
 */
export function triggerMobileWebLocationRefreshIfStale(): void {
  if (isDesktopHost() || typeof navigator === 'undefined') {
    return;
  }
  if (/Android/i.test(navigator.userAgent) || navigator.geolocation === undefined) {
    return;
  }
  const now = Date.now();
  if (webLocationRefreshInFlight || now - lastWebLocationAttemptMs < MOBILE_WEB_RETRY_INTERVAL_MS) {
    return;
  }
  if (cachedDaemonStatus !== null && !cachedDaemonStatus.value.enabled) {
    return;
  }
  webLocationRefreshInFlight = true;
  lastWebLocationAttemptMs = now;
  void (async () => {
    try {
      const status = await readCachedLocationStatus();
      if (status === null || !status.enabled || !status.apiKeyConfigured) {
        return;
      }
      const current = await clientLocationState();
      const updatedAt = current.updatedAtMs ?? 0;
      if (current.address && Date.now() - updatedAt <= MOBILE_WEB_L1_TTL_MS) {
        return;
      }
      const position = await readWebGeolocation();
      await mobileSetClientLocationSample(
        position.coords.latitude,
        position.coords.longitude,
        Number.isFinite(position.coords.accuracy) ? position.coords.accuracy : undefined,
        'unknown',
      );
    } catch {
      // 发消息旁路静默刷新，失败不影响消息提交，也不重复打扰用户。
    } finally {
      webLocationRefreshInFlight = false;
    }
  })();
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

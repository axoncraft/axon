import React, { useCallback, useEffect, useState } from 'react';
import { AlertCircleIcon, CheckIcon, KeyIcon, RefreshIcon } from '../../icons';
import * as ipc from '../../ipc';
import type {
  ClientLocationStateView,
  ConfigReadResult,
  DaemonLocationStatus,
  LocationTestResult,
} from '../../types';
import { Button, Input, Switch } from '../ui/controls';
import { Select } from '../ui/overlays';
import {
  Banner,
  Chip,
  FormField,
  HairlineStack,
  LoadingState,
  Panel,
  SectionHeading,
  Text,
  ToggleField,
} from '../ui/surfaces';
import { SecretDialog } from './SecretDialog';

const PROVIDER_OPTIONS = [
  { value: 'tencent', label: '腾讯' },
  { value: 'amap', label: '高德' },
];

export interface LocationSettingsProps {
  /** 配置保存或密钥更新后的外层刷新回调。 */
  onChanged?: () => void;
  /** 窄屏紧凑排布：控件占满整行并垂直堆叠。 */
  compact?: boolean;
}

function formatLocationTime(timestampMs?: number | null): string {
  if (timestampMs === null || timestampMs === undefined || !Number.isFinite(timestampMs)) {
    return '未更新';
  }
  const date = new Date(timestampMs);
  const mm = String(date.getMonth() + 1).padStart(2, '0');
  const dd = String(date.getDate()).padStart(2, '0');
  const hh = String(date.getHours()).padStart(2, '0');
  const min = String(date.getMinutes()).padStart(2, '0');
  return `${mm}-${dd} ${hh}:${min}`;
}

export const LocationSettings: React.FC<LocationSettingsProps> = ({
  onChanged,
  compact = false,
}) => {
  const [config, setConfig] = useState<ConfigReadResult | null>(null);
  const [status, setStatus] = useState<DaemonLocationStatus | null>(null);
  const [clientState, setClientState] = useState<ClientLocationStateView | null>(null);
  const [envDraft, setEnvDraft] = useState('TENCENT_MAP_API_KEY');
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [refreshingDaemon, setRefreshingDaemon] = useState(false);
  const [refreshingClient, setRefreshingClient] = useState(false);
  const [secretOpen, setSecretOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [testResult, setTestResult] = useState<LocationTestResult | null>(null);

  const loadAll = useCallback(async () => {
    try {
      const [cfg, daemonStatus, localState] = await Promise.all([
        ipc.readConfig(),
        ipc.locationStatus(),
        ipc.clientLocationState().catch(() => null),
      ]);
      setConfig(cfg);
      setStatus(daemonStatus);
      setClientState(localState);
      const selectedProvider =
        typeof cfg.flat_values['location.provider'] === 'string'
          ? cfg.flat_values['location.provider']
          : daemonStatus.provider;
      const envKeyName =
        selectedProvider === 'amap'
          ? (cfg.flat_values['location.amap_api_key_env'] as string | undefined) ?? 'AMAP_API_KEY'
          : (cfg.flat_values['location.tencent_api_key_env'] as string | undefined) ??
            'TENCENT_MAP_API_KEY';
      setEnvDraft(envKeyName);
      setError(null);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '读取失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const enabled =
    typeof config?.flat_values['location.enabled'] === 'boolean'
      ? config.flat_values['location.enabled']
      : (status?.enabled ?? false);
  const provider =
    typeof config?.flat_values['location.provider'] === 'string'
      ? config.flat_values['location.provider']
      : (status?.provider ?? 'tencent');
  const envConfigKey =
    provider === 'amap' ? 'location.amap_api_key_env' : 'location.tencent_api_key_env';
  const persistedEnvName =
    typeof config?.flat_values[envConfigKey] === 'string'
      ? (config.flat_values[envConfigKey] as string)
      : (status?.apiKeyEnv ?? (provider === 'amap' ? 'AMAP_API_KEY' : 'TENCENT_MAP_API_KEY'));
  const clientMatchesProvider =
    clientState?.provider === undefined ||
    clientState.provider === null ||
    clientState.provider === provider;
  const visibleClientAddress = clientMatchesProvider ? clientState?.address : null;
  const visibleClientAccuracy = clientMatchesProvider ? clientState?.accuracyMeters : null;
  const visibleClientUpdatedAt = clientMatchesProvider ? clientState?.updatedAtMs : null;
  const visibleClientStatus = clientMatchesProvider ? (clientState?.status ?? '未获取') : '未获取';

  const applyConfig = async (updates: Record<string, string>) => {
    setBusy(true);
    setError(null);
    setTestResult(null);
    try {
      await ipc.applyConfigValues(updates);
      await loadAll();
      onChanged?.();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '保存失败');
    } finally {
      setBusy(false);
    }
  };

  const commitEnvName = () => {
    const trimmed = envDraft.trim();
    if (trimmed.length === 0 || trimmed === persistedEnvName) {
      setEnvDraft(persistedEnvName);
      return;
    }
    void applyConfig({ [envConfigKey]: trimmed });
  };

  const runTest = async () => {
    setTesting(true);
    setError(null);
    setTestResult(null);
    try {
      const trimmed = envDraft.trim();
      if (trimmed.length === 0) {
        setEnvDraft(persistedEnvName);
      } else if (trimmed !== persistedEnvName) {
        await ipc.applyConfigValues({ [envConfigKey]: trimmed });
        await loadAll();
        onChanged?.();
      }
      const result = await ipc.locationTestProvider(provider);
      setTestResult(result);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '测试失败');
    } finally {
      setTesting(false);
    }
  };

  const refreshDaemon = async () => {
    setRefreshingDaemon(true);
    setError(null);
    try {
      const daemonRes = await ipc.locationRefreshDaemon();
      setStatus(daemonRes);
    } catch (failure) {
      setError(
        `网关刷新失败：${failure instanceof Error ? failure.message : String(failure)}`,
      );
    } finally {
      setRefreshingDaemon(false);
    }
  };

  const refreshClient = async () => {
    setRefreshingClient(true);
    setError(null);
    try {
      const clientRes = await ipc.clientRefreshLocation();
      setClientState(clientRes);
    } catch (failure) {
      setError(
        `本机刷新失败：${failure instanceof Error ? failure.message : String(failure)}`,
      );
    } finally {
      setRefreshingClient(false);
    }
  };

  if (loading) {
    return <LoadingState label="加载位置配置" />;
  }

  return (
    <div className="space-y-4">
      {error !== null && (
        <Banner
          tone="danger"
          icon={<AlertCircleIcon size={14} />}
          title={error}
          action={
            <Button variant="ghost" size="sm" onClick={() => setError(null)}>
              知道了
            </Button>
          }
        />
      )}

      <Panel clip className="p-4 space-y-4">
        <SectionHeading title="位置服务" description="发消息时附带当前位置" />

        <HairlineStack>
          <div className="py-3 first:pt-0">
            <ToggleField
              label="启用位置"
              description="仅发消息时获取，关闭后不采集"
              control={
                <Switch
                  checked={enabled}
                  disabled={busy}
                  label="启用位置"
                  onChange={(next) => void applyConfig({ 'location.enabled': String(next) })}
                />
              }
            />
          </div>

          <div className="py-3">
            <FormField label="地图服务">
              <div className={compact ? 'w-full' : 'w-64'}>
                <Select
                  label="地图服务"
                  value={provider}
                  disabled={busy}
                  options={PROVIDER_OPTIONS}
                  className="w-full"
                  onChange={(next) => void applyConfig({ 'location.provider': next })}
                />
              </div>
            </FormField>
          </div>

          <div className="py-3 last:pb-0 space-y-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2 min-w-0">
                <Text size="xs" tone="secondary">
                  密钥变量
                </Text>
                <Chip tone={status?.apiKeyConfigured ? 'ok' : 'warning'}>
                  {status?.apiKeyConfigured ? '已配置' : '未配置'}
                </Chip>
              </div>
              <div className="flex items-center gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  disabled={busy || testing}
                  onClick={() => void runTest()}
                >
                  {testing ? '测试中' : '测试'}
                </Button>
                <Button
                  variant="outline"
                  size="sm"
                  disabled={busy}
                  onClick={() => setSecretOpen(true)}
                >
                  <KeyIcon size={13} />
                  配置密钥
                </Button>
              </div>
            </div>

            <div className="space-y-1.5">
              <div className={compact ? 'w-full' : 'w-64'}>
                <Input
                  aria-label="密钥变量"
                  value={envDraft}
                  disabled={busy}
                  onChange={(event) => setEnvDraft(event.target.value)}
                  onBlur={commitEnvName}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') event.currentTarget.blur();
                  }}
                />
              </div>
              <Text tone="tertiary" size="xs" className="block">
                仅使用操作系统硬件定位（GPS / Wi-Fi / 基站），不走公网 IP 以防代理误判；相同坐标按 500
                米网格长期缓存以节省逆地理额度，本机桌面端与网关同机时直接复用网关硬件采样。
              </Text>
            </div>

            {testResult !== null && (
              <Banner
                tone={testResult.ok ? 'success' : 'danger'}
                icon={testResult.ok ? <CheckIcon size={14} /> : <AlertCircleIcon size={14} />}
                title={`${testResult.message}${
                  testResult.latencyMs > 0 ? `（${testResult.latencyMs}ms）` : ''
                }`}
                details={testResult.address ? [testResult.address] : undefined}
              />
            )}
          </div>
        </HairlineStack>
      </Panel>

      <Panel clip className="p-4 space-y-3">
        <SectionHeading title="当前位置" description="网关与本机最近缓存的地址" />

        {!enabled && (
          <Text tone="tertiary" size="xs" className="block">
            已关闭，发消息不附带位置
          </Text>
        )}

        <HairlineStack>
          <div className="py-2.5 flex flex-wrap items-center justify-between gap-2">
            <div className="min-w-0 space-y-0.5">
              <Text size="sm">网关</Text>
              <Text tone="secondary" size="xs" className="block">
                {status?.daemonAddress ?? status?.daemonStatus ?? '未获取'}
              </Text>
            </div>
            <div className="flex items-center gap-2">
              <Text tone="tertiary" size="xs" mono>
                {formatLocationTime(status?.daemonUpdatedAtMs)}
              </Text>
              <Button
                variant="outline"
                size="sm"
                aria-label="刷新网关位置"
                disabled={refreshingDaemon || !status?.apiKeyConfigured}
                onClick={() => void refreshDaemon()}
              >
                <RefreshIcon size={13} />
                {refreshingDaemon ? '刷新中' : '刷新'}
              </Button>
            </div>
          </div>

          <div className="py-2.5 flex flex-wrap items-center justify-between gap-2">
            <div className="min-w-0 space-y-0.5">
              <Text size="sm">本机</Text>
              <Text tone="secondary" size="xs" className="block">
                {visibleClientAddress ?? visibleClientStatus}
                {visibleClientAccuracy !== null && visibleClientAccuracy !== undefined
                  ? `（约 ${Math.round(visibleClientAccuracy)} 米）`
                  : ''}
              </Text>
            </div>
            <div className="flex items-center gap-2">
              <Text tone="tertiary" size="xs" mono>
                {formatLocationTime(visibleClientUpdatedAt)}
              </Text>
              <Button
                variant="outline"
                size="sm"
                aria-label="刷新本机位置"
                disabled={refreshingClient || !status?.apiKeyConfigured}
                onClick={() => void refreshClient()}
              >
                <RefreshIcon size={13} />
                {refreshingClient ? '刷新中' : '刷新'}
              </Button>
            </div>
          </div>
        </HairlineStack>
      </Panel>

      <SecretDialog
        open={secretOpen}
        envKey={persistedEnvName}
        onClose={() => setSecretOpen(false)}
        onChanged={() => {
          void loadAll();
          onChanged?.();
        }}
      />
    </div>
  );
};

import React, { useState } from 'react';
import {
  AlertCircleIcon,
  AxonLogo,
  CheckIcon,
  ChevronLeftIcon,
  GlobeIcon,
  KeyIcon,
  SearchIcon,
} from '@axon/ui-core/icons';
import { MobileQrScannerSheet } from './MobileQrScannerSheet';
import type { ConnectionTestResult } from '@axon/ui-core/connectionTypes';
import {
  completeOnboarding,
  mobileDeviceFacts,
  pairFromQr,
  saveProfile,
  skipOnboarding,
  testConnection,
} from '@axon/ui-core/connectionState';
import type { SegmentedOption } from '@axon/ui-core/components/ui/controls';
import { Button, Input, SegmentedControl } from '@axon/ui-core/components/ui/controls';
import { Banner, FormField, Panel, Text } from '@axon/ui-core/components/ui/surfaces';

type ConnectTab = 'direct' | 'pair';

const TAB_OPTIONS: readonly SegmentedOption<ConnectTab>[] = [
  { value: 'direct', label: '直连地址' },
  { value: 'pair', label: '配对链接' },
];

export interface MobileConnectPanelProps {
  /** 首次无档案独占引导模式（支持跳过）或工作台内新增档案模式（支持返回）。 */
  onboardingMode: boolean;
  /** 连接完成或取消后的回调。 */
  onDone: () => void;
  /** 非引导态点击返回的回调。 */
  onCancel?: () => void;
}

const errorMessage = (caught: unknown, fallback: string): string =>
  caught instanceof Error ? caught.message : fallback;

/** 移动端远端主机建档卡片：支持局域网/域名直连测试与配对链接兑换。 */
export const MobileConnectPanel: React.FC<MobileConnectPanelProps> = ({
  onboardingMode,
  onDone,
  onCancel,
}) => {
  const [tab, setTab] = useState<ConnectTab>('direct');
  const [label, setLabel] = useState('');
  const [address, setAddress] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [testing, setTesting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testResult, setTestResult] = useState<ConnectionTestResult | null>(null);

  const [qrInput, setQrInput] = useState('');
  const [pairLabel, setPairLabel] = useState('');
  const [pairing, setPairing] = useState(false);
  const [scannerOpen, setScannerOpen] = useState(false);

  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const canSaveDirect =
    testResult !== null &&
    testResult.conclusion === 'ok' &&
    testResult.wsConclusion === 'ok';

  const handleTest = async (): Promise<void> => {
    setError(null);
    setNotice(null);
    setTesting(true);
    try {
      const result = await testConnection({
        address,
        apiKey: apiKey.trim().length > 0 ? apiKey : undefined,
      });
      setTestResult(result);
    } catch (caught: unknown) {
      setError(errorMessage(caught, '探测远端主机失败'));
    } finally {
      setTesting(false);
    }
  };

  const handleSaveDirect = async (): Promise<void> => {
    setError(null);
    setNotice(null);
    setSaving(true);
    try {
      await saveProfile(label.trim(), address);
      if (onboardingMode) {
        await completeOnboarding();
      }
      setNotice('已保存远端主机并完成连接准备。');
      onDone();
    } catch (caught: unknown) {
      setError(errorMessage(caught, '保存连接档案失败'));
    } finally {
      setSaving(false);
    }
  };

  const handleRedeemPair = async (overrideRaw?: string): Promise<void> => {
    const payload = (overrideRaw ?? qrInput).trim();
    if (payload.length === 0) return;
    setError(null);
    setNotice(null);
    setPairing(true);
    try {
      // 设备三事实与配对上报共用一份来源：名称取系统设备名（可覆盖），标签缺省时由型号
      // 派生可读小标签，型号是硬件事实；三者互不回填。读取失败不阻断配对，主机端按
      // 「未上报」处理，事后可从密钥列表的设备字段定位缺口。
      const facts = await mobileDeviceFacts().catch(() => null);
      await pairFromQr(
        payload,
        facts?.name ?? undefined,
        pairLabel.trim().length > 0 ? pairLabel.trim() : undefined,
        facts?.tag ?? undefined,
        facts?.model ?? undefined,
      );
      if (onboardingMode) {
        await completeOnboarding();
      }
      setNotice('配对兑换成功，已自动建立远端档案。');
      onDone();
    } catch (caught: unknown) {
      setError(errorMessage(caught, '兑换配对码失败'));
    } finally {
      setPairing(false);
    }
  };

  const handleSkip = async (): Promise<void> => {
    setError(null);
    try {
      await skipOnboarding();
      onDone();
    } catch (caught: unknown) {
      setError(errorMessage(caught, '跳过引导失败'));
    }
  };

  return (
    <div
      className="flex-1 min-h-0 overflow-y-auto scroll-visible"
      style={{
        paddingTop: 'var(--safe-top)',
        paddingBottom: 'var(--effective-safe-bottom, var(--safe-bottom))',
        paddingLeft: 'var(--safe-left)',
        paddingRight: 'var(--safe-right)',
      }}
    >
      <div className="min-h-full flex flex-col items-center justify-center px-4 py-6">
        <div className="w-full max-w-md space-y-4">
          <div className="flex items-center justify-between gap-2">
            {!onboardingMode && onCancel !== undefined ? (
              <Button
                variant="ghost"
                size="md"
                className="min-h-[44px]"
                onClick={onCancel}
              >
                <ChevronLeftIcon size={16} />
                返回工作台
              </Button>
            ) : (
              <span className="inline-flex items-center gap-2.5">
                <AxonLogo size={36} className="shrink-0 rounded-md" />
                <span className="text-body font-semibold text-text-primary">连接 Axon</span>
              </span>
            )}
          </div>

          <Text tone="secondary" size="meta" className="block">
            输入地址或扫码配对，随时连接你的电脑工作台。
          </Text>

          <SegmentedControl
            label="连接方式"
            options={TAB_OPTIONS}
            value={tab}
            onChange={(next) => {
              setTab(next);
              setError(null);
              setNotice(null);
            }}
            className="w-full"
          />

          {error !== null && (
            <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
          )}

          {notice !== null && (
            <Banner tone="success" icon={<CheckIcon size={14} />} title={notice} />
          )}

          <Panel clip className="p-4 space-y-3">
            {tab === 'direct' ? (
              <>
                <FormField label="档案名称（可选）">
                  <Input
                    value={label}
                    onChange={(event) => setLabel(event.target.value)}
                    placeholder="例如：家里主机"
                    className="min-h-[44px]"
                  />
                </FormField>

                <FormField label="网关地址">
                  <Input
                    icon={<GlobeIcon size={14} />}
                    value={address}
                    onChange={(event) => {
                      setAddress(event.target.value);
                      setTestResult(null);
                    }}
                    placeholder="http://192.168.x.x:3143 或 https://axon.example.com"
                    className="min-h-[44px]"
                  />
                </FormField>

                <FormField label="访问密钥">
                  <Input
                    type="password"
                    icon={<KeyIcon size={14} />}
                    value={apiKey}
                    onChange={(event) => {
                      setApiKey(event.target.value);
                      setTestResult(null);
                    }}
                    placeholder="输入普通设备 Key 或网关访问密钥"
                    className="min-h-[44px]"
                  />
                </FormField>

                {testResult !== null && (
                  <div className="space-y-2 pt-1">
                    <Banner
                      tone={canSaveDirect ? 'success' : 'danger'}
                      icon={canSaveDirect ? <CheckIcon size={14} /> : <AlertCircleIcon size={14} />}
                      title={canSaveDirect ? 'HTTP 与事件流均已连通' : testResult.message}
                      details={
                        canSaveDirect
                          ? [
                              `延迟：${testResult.latencyMs ?? 0} 毫秒`,
                              `事件流：${testResult.wsMessage}`,
                            ]
                          : [testResult.wsMessage]
                      }
                    />
                  </div>
                )}

                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <Button
                    variant="outline"
                    size="md"
                    disabled={testing || address.trim().length === 0}
                    onClick={() => void handleTest()}
                    className="min-h-[44px] flex-1"
                  >
                    {testing ? '正在探测' : '测试连接'}
                  </Button>
                  <Button
                    variant="primary"
                    size="md"
                    disabled={saving || !canSaveDirect}
                    onClick={() => void handleSaveDirect()}
                    className="min-h-[44px] flex-1"
                  >
                    {saving ? '正在保存' : '保存并连接'}
                  </Button>
                </div>
              </>
            ) : (
              <>
                <FormField label="档案名称（可选）">
                  <Input
                    value={pairLabel}
                    onChange={(event) => setPairLabel(event.target.value)}
                    placeholder="留空则使用主机名称"
                    className="min-h-[44px]"
                  />
                </FormField>

                <FormField label="配对链接或载荷">
                  <Input
                    value={qrInput}
                    onChange={(event) => setQrInput(event.target.value)}
                    placeholder="粘贴 axon://pair/v1?payload=... 内容"
                    className="min-h-[44px]"
                  />
                </FormField>

                <Text tone="tertiary" size="xs" className="block">
                  主机端可通过「设置 · 连接 · 生成配对二维码」或命令行配对入口生成一次性链接。
                </Text>

                <div className="space-y-2">
                  <Button
                    variant="outline"
                    size="md"
                    disabled={pairing}
                    onClick={() => setScannerOpen(true)}
                    className="min-h-[48px] w-full mobile-pressable"
                  >
                    <SearchIcon size={15} />
                    摄像头扫码配对
                  </Button>
                  <Button
                    variant="primary"
                    size="md"
                    disabled={pairing || qrInput.trim().length === 0}
                    onClick={() => void handleRedeemPair()}
                    className="min-h-[48px] w-full mobile-pressable"
                  >
                    {pairing ? '正在兑换并探测' : '兑换配对码并建档'}
                  </Button>
                </div>
              </>
            )}
          </Panel>

          <MobileQrScannerSheet
            open={scannerOpen}
            onClose={() => setScannerOpen(false)}
            onDetected={(raw) => {
              setTab('pair');
              setQrInput(raw);
              void handleRedeemPair(raw);
            }}
          />

          {onboardingMode && (
            <div className="text-center pt-1">
              <Button
                variant="ghost"
                size="sm"
                className="min-h-[44px]"
                onClick={() => void handleSkip()}
              >
                暂不连接，先进入工作台
              </Button>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};

import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { AlertCircleIcon, CloseIcon } from '@axon/ui-core/icons';
import type { ConfigReadResult, SettingsSection } from '@axon/ui-core/types';
import { selectableChatModels, selectableEmbeddingModels } from '@axon/ui-core/modelCatalog';
import * as ipc from '@axon/ui-core/ipc';
import { Modal } from '@axon/ui-core/components/ui/overlays';
import { Button, IconButton } from '@axon/ui-core/components/ui/controls';
import { Banner, EmptyState, HairlineStack, LoadingState, Text } from '@axon/ui-core/components/ui/surfaces';
import { ConfigFieldRow } from '@axon/ui-core/components/settings/ConfigFieldRow';
import { ModelsSettings } from '@axon/ui-core/components/settings/ProviderProfileCard';
import { ConnectionSettings } from './settings/ConnectionSettings';
import { McpSettings } from '@axon/ui-core/components/settings/McpSettings';
import { SkillsSettings } from '@axon/ui-core/components/settings/SkillsSettings';
import { PersonaStatusPanel } from '@axon/ui-core/components/settings/PersonaStatusPanel';
import { DocumentEditor } from '@axon/ui-core/components/settings/DocumentEditor';
import { SystemInfoSettings } from './settings/SystemInfoSettings';
import { SystemSettings } from './settings/SystemSettings';
import { UsageStatistics } from './settings/UsageStatistics';
import { PricingSettings } from '@axon/ui-core/components/settings/PricingSettings';
import { HeaderDocumentAction } from './settings/HeaderDocumentAction';
import { SettingsHeaderProvider } from '@axon/ui-core/components/settings/SettingsHeaderSlot';
import {
  PREFIX_SETTINGS_SECTIONS,
  SETTINGS_SECTIONS,
  filterSectionConfigSpecs,
  toEditableConfigString,
} from '@axon/ui-core/components/settings/settingsSections';
import { VoiceSettings } from '@axon/ui-core/components/settings/VoiceSettings';
import { LocationSettings } from '@axon/ui-core/components/settings/LocationSettings';

/*
 * 设置弹窗：左侧二级分区，右侧正文。
 * 没有校验与保存按钮：每个配置项一经改动就立即写入权威配置，
 * 失败时就地给出错误条，并回滚显示。
 *
 * 所有分区共用一套面板尺寸与一条底部状态行：
 * 切换分区时窗口不跳动，短分区的空区也有明确的下沿。
 */

interface BasicSettingsPanelProps {
  /** 是否打开。 */
  open: boolean;
  /** 关闭。 */
  onClose: () => void;
  /** 打开时定位到的分区。 */
  initialSection?: SettingsSection;
  /**
   * 有一次配置真的落盘。
   *
   * 输入坞的模型与思考强度读的是同一份配置，因此这里每写成功一次就要求外层复读，
   * 而不是等到关闭设置面板才刷新：面板收起之前那次写入在会话视图里也算既成事实，
   * 拖到关闭再刷新会让「停用供应商之后选择器还列着它」的窗口一直开着。
   */
  onConfigChanged?: () => void;
}

/** 设置分区目录（只含标识与文案）：命令面板直接读这一份，不再维护第二份分区名册。 */
export const SETTINGS_SECTION_LABELS: readonly { id: SettingsSection; label: string }[] =
  SETTINGS_SECTIONS.map((spec) => ({ id: spec.id, label: spec.label }));

export const BasicSettingsPanel: React.FC<BasicSettingsPanelProps> = ({
  open,
  onClose,
  initialSection = 'general',
  onConfigChanged,
}) => {
  const [config, setConfig] = useState<ConfigReadResult | null>(null);
  const [section, setSection] = useState<SettingsSection>('general');
  const [loading, setLoading] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [actionSlot, setActionSlot] = useState<HTMLElement | null>(null);
  const [statusSlot, setStatusSlot] = useState<HTMLElement | null>(null);
  const [soulRefreshToken, setSoulRefreshToken] = useState(0);
  const scrollRef = useRef<HTMLDivElement>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setConfig(await ipc.readConfig());
      setError(null);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '读取配置失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    if (open) void load();
  }, [open, load]);

  // 打开时按调用方要求定位分区，从状态入口进来会直接落在系统信息。
  useEffect(() => {
    if (open) setSection(initialSection);
  }, [open, initialSection]);

  // 切分区回到顶部：从长分区切到短分区时，沿用旧滚动位置会先看到一片空白。
  useEffect(() => {
    scrollRef.current?.scrollTo({ top: 0 });
  }, [section]);

  const spec = SETTINGS_SECTIONS.find((item) => item.id === section) ?? SETTINGS_SECTIONS[0];

  /** 当前分区对应的配置键。 */
  const fields = useMemo(() => {
    if (config === null) return [];
    return filterSectionConfigSpecs(config.specs, spec);
  }, [config, spec]);

  /** 支持向量检索的模型；向量模型键只能从中选择。 */
  const embeddingModelNames = useMemo(
    () =>
      selectableEmbeddingModels(config?.models ?? [], config?.providers ?? null)
        .map((model) => model.name),
    [config],
  );
  const modelNames = useMemo(
    () =>
      selectableChatModels(config?.models ?? [], config?.providers ?? null)
        .map((model) => model.name),
    [config],
  );

  /** 单项立即生效：写入成功后重读，保证界面永远显示磁盘真值。 */
  const applyValue = async (key: string, value: string) => {
    setBusyKey(key);
    setError(null);
    try {
      await ipc.applyConfigValues({ [key]: value });
      /* 先告诉外层「配置变了」，再复读本面板：本面板这次复读失败不该拖住输入坞的刷新。 */
      onConfigChanged?.();
      await load();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : '写入配置失败');
    } finally {
      setBusyKey(null);
    }
  };

  /*
   * 用量看板与模型定价比其余分区宽：一张时序图或一张价格表挤在 720px 里读不出信息，
   * 因此这两个分区铺满正文列并铺下沉底板；表单分区仍收在 720px 的内容列里。
   * 面板本身只有一套尺寸，切换分区不会让窗口左右跳。
   */
  const dashboard = section === 'usage' || section === 'pricing';
  /** 只写一件东西的分区：正文给满高度，编辑器因此能吃掉余下的空白。 */
  /*
   * 只有「行为」这一屏是纯文档编辑：正文给满高度，编辑框才能吃掉余下的空白。
   * 人设页在编辑器之上还有状态面板与音色，整页必须保持可滚动，因此不走这一档。
   */
  const fillSection = section === 'agents';
  /*
   * 关于页没有表单列：整块内容在正文区里居中，而不是缩在左侧 720px 里。
   * 连接分区同理：它是一屏卡片清单加一组读数，收在 720px 表单列里会把档案卡挤成单列。
   */
  const wideContent =
    dashboard ||
    section === 'connection' ||
    section === 'about' ||
    section === 'soul' ||
    section === 'agents';
  const needsConfig = PREFIX_SETTINGS_SECTIONS.has(section) || section === 'models';

  const configBody = needsConfig && config === null;

  const prefixedFields = (
    <HairlineStack>
      {fields.map((item) => (
        <ConfigFieldRow
          key={item.key}
          spec={item}
          value={toEditableConfigString(config?.flat_values[item.key])}
          modelNames={modelNames}
          embeddingModelNames={embeddingModelNames}
          busy={busyKey !== null}
          onChange={(next) => void applyValue(item.key, next)}
        />
      ))}
    </HairlineStack>
  );

  return (
    <Modal
      open={open}
      onClose={onClose}
      title="设置"
      variant="headless"
      panelClassName="w-full max-w-[960px] h-[calc(100vh-64px)] max-h-[720px]"
    >
      {/* 二级分区导航 */}
      <nav
        aria-label="设置分区"
        className="w-[152px] shrink-0 p-1.5 space-y-0.5 bg-surface-sunken overflow-y-auto scroll-visible hairline-r border-border-hairline"
      >
        {SETTINGS_SECTIONS.map((item) => {
          const Icon = item.icon;
          const active = item.id === section;
          return (
            <button
              key={item.id}
              type="button"
              aria-current={active ? 'page' : undefined}
              onClick={() => setSection(item.id)}
              className={`w-full flex items-center gap-2.5 h-8 px-2.5 rounded-sm text-left transition-colors duration-100 ${
                active
                  ? 'bg-surface shadow-lift hairline border-border text-text-primary font-medium'
                  : 'text-text-secondary hover:text-text-primary hover:bg-hover'
              }`}
            >
              <Icon size={15} className="shrink-0" />
              <Text size="row" truncate className="min-w-0">
                {item.label}
              </Text>
            </button>
          );
        })}
      </nav>

      {/* 正文：顶部固定分区头（含对称动作与关闭按钮）+ 中部全高度对称滚动区 + 底部固定状态行 */}
      <div className="flex-1 min-w-0 min-h-0 flex flex-col bg-surface">
        <header className="shrink-0 px-6 pt-3.5 pb-3 bg-surface hairline-b border-border-hairline">
          <div className="flex items-center justify-between gap-4">
            <Text size="base" strong truncate className="min-w-0">
              {spec.label}
            </Text>
            <div className="shrink-0 flex items-center gap-2">
              <HeaderDocumentAction section={section} />
              <div ref={setActionSlot} className="flex items-center gap-2" />
              <IconButton label="关闭" onClick={onClose} className="ml-1">
                <CloseIcon size={14} />
              </IconButton>
            </div>
          </div>
          <div className="mt-0.5 flex items-center justify-between gap-3">
            <Text tone="secondary" size="xs" className="min-w-0">
              {spec.description}
            </Text>
            <div ref={setStatusSlot} className="shrink-0 flex items-center gap-2" />
          </div>
        </header>

        <div
          ref={scrollRef}
          className={`flex-1 min-h-0 scroll-visible ${
            fillSection ? 'overflow-clip' : 'overflow-y-auto'
          } ${
            dashboard ? 'bg-surface-sunken' : 'bg-surface'
          }`}
        >
          <div
            className={`${
              wideContent ? 'max-w-none' : 'max-w-[720px]'
            } ${
              fillSection ? 'flex h-full min-h-0 flex-col' : 'min-h-full flex flex-col'
            } px-6 py-4`}
          >
            {error !== null && (
              <div className="mb-3">
                <Banner
                  tone="danger"
                  icon={<AlertCircleIcon size={13} />}
                  title={`配置操作失败：${error}`}
                  action={
                    <Button variant="ghost" size="sm" onClick={() => setError(null)}>
                      知道了
                    </Button>
                  }
                />
              </div>
            )}

            <div className="flex-1 flex flex-col">
              <SettingsHeaderProvider actionSlot={actionSlot} statusSlot={statusSlot}>
                {configBody ? (
                  loading ? (
                    <LoadingState label="正在读取配置" />
                  ) : (
                    <EmptyState
                      title="无法读取配置"
                      description={error ?? '配置暂时不可用，请稍后重试'}
                    />
                  )
                ) : (
                  <>
                    {section === 'models' && config !== null && (
                      <ModelsSettings
                        providers={config.providers}
                        models={config.models}
                        protocols={config.provider_protocols}
                        wireTransports={config.provider_wire_transports}
                        onChanged={() => {
                          void load();
                          onConfigChanged?.();
                        }}
                      />
                    )}

                    {section === 'connection' && <ConnectionSettings />}

                    {section === 'voice' && <VoiceSettings onChanged={onConfigChanged} />}

                    {section === 'location' && <LocationSettings onChanged={onConfigChanged} />}

                    {section === 'mcp' && <McpSettings />}

                    {section === 'skills' && <SkillsSettings />}

                      {section === 'soul' && (
                        <div className="space-y-3">
                          <PersonaStatusPanel refreshToken={soulRefreshToken} />
                          <DocumentEditor
                            documentId="soul"
                            placeholder="写下 Axon 的人设与长期偏好"
                            onSaved={() => {
                              setSoulRefreshToken((value) => value + 1);
                              onConfigChanged?.();
                            }}
                          />
                        </div>
                      )}

                    {section === 'agents' && (
                      <DocumentEditor
                        documentId="agents"
                        placeholder="写下必须遵守的行为约束与工程规范"
                      />
                    )}

                    {section === 'system' && <SystemSettings />}

                    {section === 'usage' && <UsageStatistics />}

                    {section === 'pricing' && <PricingSettings />}

                    {section === 'about' && <SystemInfoSettings />}

                    {PREFIX_SETTINGS_SECTIONS.has(section) && (
                      <>
                        {fields.length === 0 ? (
                          <EmptyState
                            title="该分区下没有可配置项"
                            description="配置文件里没有与这个分区匹配的键"
                          />
                        ) : (
                          prefixedFields
                        )}
                      </>
                    )}
                  </>
                )}
              </SettingsHeaderProvider>
            </div>
          </div>
        </div>

        {/* 底部状态行：与内容无关，永远停在面板底部；没有状态文案时整条不出现。 */}
        {spec.footer.length > 0 && (
          <footer className="shrink-0 h-8 px-6 flex items-center bg-surface hairline-t border-border-hairline">
            <Text tone="tertiary" size="xs" className="min-w-0 truncate">
              {spec.footer}
            </Text>
          </footer>
        )}
      </div>
    </Modal>
  );
};

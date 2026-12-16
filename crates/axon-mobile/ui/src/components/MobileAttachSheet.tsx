import React, { useEffect, useState } from 'react';
import * as ipc from '@axon/ui-core/ipc';
import { Text } from '@axon/ui-core/components/ui/surfaces';
import { CameraIcon, CopyIcon, FileIcon, ImageIcon } from '@axon/ui-core/icons';
import { PhoneHandsetIcon } from './MobileIncomingCall';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';

export interface MobileAttachSheetProps {
  open: boolean;
  onClose: () => void;
  onCamera: () => void;
  onAlbum: () => void;
  onFile: () => void;
  onStartVoice: () => void;
  onClipboardText?: (text: string) => void;
}

/**
 * 移动端附件入口：相机、相册、文件、剪贴板与连续语音。
 *
 * 这一块只依赖五个回调，从会话视图里拆出来，主视图的渲染树因此少一段。
 */
export const MobileAttachSheet: React.FC<MobileAttachSheetProps> = ({
  open,
  onClose,
  onCamera,
  onAlbum,
  onFile,
  onStartVoice,
  onClipboardText,
}) => {
  const [clipboardNotice, setClipboardNotice] = useState<string | null>(null);
  const [readingClipboard, setReadingClipboard] = useState(false);

  useEffect(() => {
    if (!open) {
      setClipboardNotice(null);
      setReadingClipboard(false);
    }
  }, [open]);

  const handleReadClipboard = async (): Promise<void> => {
    if (readingClipboard) return;
    setReadingClipboard(true);
    setClipboardNotice(null);
    try {
      const raw = await ipc.clipboardReadText();
      const trimmed = raw.trim();
      if (trimmed.length === 0) {
        setClipboardNotice('剪贴板暂无文本内容');
        return;
      }
      onClose();
      onClipboardText?.(trimmed);
    } catch {
      setClipboardNotice('无法读取系统剪贴板，请直接在输入框长按粘贴');
    } finally {
      setReadingClipboard(false);
    }
  };

  const items: Array<{ key: string; label: string; action: () => void; stayOpen?: boolean }> = [
    { key: 'camera', label: '相机', action: onCamera },
    { key: 'album', label: '相册', action: onAlbum },
    { key: 'file', label: '文件', action: onFile },
    ...(onClipboardText !== undefined
      ? [
          {
            key: 'clipboard',
            label: readingClipboard ? '读取中…' : '剪贴板',
            action: () => {
              void handleReadClipboard();
            },
            stayOpen: true,
          },
        ]
      : []),
    {
      key: 'call',
      label: '打电话',
      action: () => {
        onClose();
        onStartVoice();
      },
      stayOpen: true,
    },
  ];

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="添加附件">
      <div className="grid grid-cols-3 sm:grid-cols-5 gap-2 pb-2">
        {items.map((item) => (
          <button
            key={item.key}
            type="button"
            disabled={item.key === 'clipboard' && readingClipboard}
            className="flex flex-col items-center justify-center gap-1.5 rounded-xl bg-surface-sunken py-3 min-h-[76px] text-xs text-text-secondary mobile-pressable disabled:opacity-50"
            onClick={() => {
              triggerHaptic('selection');
              if (!item.stayOpen) onClose();
              item.action();
            }}
          >
            <span className="flex h-9 w-9 items-center justify-center rounded-full bg-surface hairline border-border-hairline text-text-primary">
              {item.key === 'camera' && <CameraIcon size={16} />}
              {item.key === 'album' && <ImageIcon size={16} />}
              {item.key === 'file' && <FileIcon size={16} />}
              {item.key === 'clipboard' && <CopyIcon size={16} />}
              {item.key === 'call' && <PhoneHandsetIcon size={16} />}
            </span>
            <span>{item.label}</span>
          </button>
        ))}
      </div>
      {clipboardNotice !== null && (
        <Text tone="secondary" size="micro" className="block pb-1.5">
          {clipboardNotice}
        </Text>
      )}
      <Text tone="tertiary" size="micro" className="block pb-1">
        打电话会用连续语音对话：可以随时打断，也可以收成顶部微岛边聊边查看其他页面。
      </Text>
    </MobileBottomSheet>
  );
};

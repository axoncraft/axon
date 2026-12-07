import { useCallback, useEffect, useRef, useState } from 'react';
import type { AttachmentRef } from '@axon/ui-core/conversation/transcript';
import { useExpiringNotice } from '@axon/ui-core/components/conversation/composerNotice';
import * as ipc from '@axon/ui-core/ipc';
import { fileToBase64, MAX_MOBILE_UPLOAD_BYTES } from './mobileUpload';

export interface UseMobileAttachmentsArgs {
  sessionKey: string | null;
  incomingShareAttachment: AttachmentRef | null;
  onClearIncomingShareAttachment?: () => void;
}

/** 管理移动端对话中的拍照、相册、文件上传及系统分享附件暂存状态。 */
export function useMobileAttachments({
  sessionKey,
  incomingShareAttachment,
  onClearIncomingShareAttachment,
}: UseMobileAttachmentsArgs) {
  const [stagedAttachments, setStagedAttachments] = useState<AttachmentRef[]>([]);
  const [uploadNotice, setUploadNotice] = useState<string | null>(null);
  const [attachSheetOpen, setAttachSheetOpen] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const cameraInputRef = useRef<HTMLInputElement | null>(null);
  const docInputRef = useRef<HTMLInputElement | null>(null);

  useExpiringNotice(uploadNotice, () => setUploadNotice(null));

  useEffect(() => {
    setStagedAttachments([]);
  }, [sessionKey]);

  useEffect(() => {
    if (incomingShareAttachment !== null) {
      setStagedAttachments((prev) =>
        prev.some((item) => item.path === incomingShareAttachment.path)
          ? prev
          : [...prev, incomingShareAttachment],
      );
      onClearIncomingShareAttachment?.();
    }
  }, [incomingShareAttachment, onClearIncomingShareAttachment]);

  const handleFilesSelected = useCallback(async (event: React.ChangeEvent<HTMLInputElement>) => {
    const picked = Array.from(event.target.files ?? []);
    event.target.value = '';
    if (picked.length === 0) return;

    const uploaded: AttachmentRef[] = [];
    for (const file of picked) {
      if (file.size > MAX_MOBILE_UPLOAD_BYTES) {
        setUploadNotice(`图片 ${file.name} 超过 10MB 限制`);
        continue;
      }
      try {
        const b64 = await fileToBase64(file);
        const staged = await ipc.attachmentStage(file.name, b64);
        uploaded.push(staged);
      } catch (caught: unknown) {
        setUploadNotice(caught instanceof Error ? caught.message : `暂存 ${file.name} 失败`);
      }
    }
    if (uploaded.length > 0) {
      setStagedAttachments((prev) => [...prev, ...uploaded]);
    }
  }, []);

  const removeStagedAttachment = useCallback((path: string) => {
    setStagedAttachments((prev) => prev.filter((item) => item.path !== path));
  }, []);

  const consumeMergedAttachments = useCallback(
    (inlineAttachments: AttachmentRef[]) => {
      const merged = [...stagedAttachments, ...inlineAttachments];
      setStagedAttachments([]);
      return merged;
    },
    [stagedAttachments],
  );

  return {
    stagedAttachments,
    uploadNotice,
    attachSheetOpen,
    setAttachSheetOpen,
    fileInputRef,
    cameraInputRef,
    docInputRef,
    handleFilesSelected,
    removeStagedAttachment,
    consumeMergedAttachments,
  };
}

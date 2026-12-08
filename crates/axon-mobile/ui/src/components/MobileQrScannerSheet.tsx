import React, { useEffect, useRef, useState } from 'react';
import { Button } from '@axon/ui-core/components/ui/controls';
import { Banner, Text } from '@axon/ui-core/components/ui/surfaces';
import { AlertCircleIcon, SearchIcon } from '@axon/ui-core/icons';
import { triggerHaptic } from '../layout/nativeBridge';
import { MobileBottomSheet } from './MobileBottomSheet';
import { QR_ALBUM_MAX_SIDE, createQrFrameDecoder } from './qrDecode';
import { albumQrFailureMessage, cameraStallMessage } from './qrScanFeedback';

export interface MobileQrScannerSheetProps {
  open: boolean;
  onClose: () => void;
  onDetected: (rawValue: string) => void;
}

/** 原生摄像头扫码配对与相册二维码识别底部表单（WBS 6.1.3）。 */
export const MobileQrScannerSheet: React.FC<MobileQrScannerSheetProps> = ({
  open,
  onClose,
  onDetected,
}) => {
  const videoRef = useRef<HTMLVideoElement | null>(null);
  const albumInputRef = useRef<HTMLInputElement | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [scanning, setScanning] = useState(false);

  // 回调走 ref：父组件传进来的是内联箭头函数，每次渲染都是新引用。若把它们放进 effect
  // 依赖，父级任何一次重渲染都会停掉摄像头再重新 getUserMedia，取景框会一直停在刚打开
  // 的那一帧，用户看到的就是「对着二维码毫无反应」。
  const onDetectedRef = useRef(onDetected);
  const onCloseRef = useRef(onClose);
  useEffect(() => {
    onDetectedRef.current = onDetected;
    onCloseRef.current = onClose;
  }, [onDetected, onClose]);

  useEffect(() => {
    if (!open) {
      return;
    }
    let active = true;
    let stream: MediaStream | null = null;
    let timerId: number | null = null;
    let decodeFailures = 0;
    setError(null);
    setScanning(false);

    const stopAll = (): void => {
      if (timerId !== null) {
        window.clearInterval(timerId);
        timerId = null;
      }
      if (stream !== null) {
        for (const track of stream.getTracks()) {
          track.stop();
        }
        stream = null;
      }
    };

    const startCamera = async (): Promise<void> => {
      if (typeof navigator.mediaDevices?.getUserMedia !== 'function') {
        setError('当前宿主环境暂不支持摄像头采集，请改用从相册识别或直接粘贴配对链接');
        return;
      }
      try {
        stream = await navigator.mediaDevices.getUserMedia({
          video: { facingMode: { ideal: 'environment' } },
          audio: false,
        });
        if (!active) {
          stopAll();
          return;
        }
        const video = videoRef.current;
        if (video !== null) {
          video.srcObject = stream;
          await video.play().catch(() => {});
        }
        const decoder = createQrFrameDecoder();
        setScanning(true);
        timerId = window.setInterval(() => {
          const el = videoRef.current;
          if (!active || el === null || el.readyState < 2) return;
          try {
            const value = decoder.decode(el, el.videoWidth, el.videoHeight);
            if (value === null || !active) {
              return;
            }
            active = false;
            stopAll();
            triggerHaptic('confirm');
            onDetectedRef.current(value);
            onCloseRef.current();
          } catch {
            if (!active) {
              return;
            }
            decodeFailures += 1;
            const stalled = cameraStallMessage(decodeFailures);
            if (stalled === null) {
              return;
            }
            // 连续异常到阈值说明解码链路本身坏了，而不是没对准，必须显式说出来。
            active = false;
            stopAll();
            setScanning(false);
            setError(stalled);
          }
        }, 220);
      } catch (caught: unknown) {
        const msg =
          caught instanceof Error && caught.message.length > 0
            ? caught.message
            : '摄像头权限被拒绝或设备不可用';
        setError(`无法启动摄像头扫码：${msg}`);
      }
    };

    void startCamera();

    return () => {
      active = false;
      stopAll();
    };
  }, [open]);

  const handleAlbumPick = async (event: React.ChangeEvent<HTMLInputElement>): Promise<void> => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (file === undefined) return;
    if (typeof createImageBitmap !== 'function') {
      setError(albumQrFailureMessage('decoder-unavailable'));
      return;
    }

    let bitmap: ImageBitmap;
    try {
      bitmap = await createImageBitmap(file);
    } catch {
      // 文件本身不是可解码的图片，与应用无关。
      setError(albumQrFailureMessage('decoder-failed'));
      return;
    }

    try {
      const value = createQrFrameDecoder(QR_ALBUM_MAX_SIDE).decode(bitmap, bitmap.width, bitmap.height);
      if (value === null) {
        setError(albumQrFailureMessage('no-code-found'));
        return;
      }
      triggerHaptic('confirm');
      onDetectedRef.current(value);
      onCloseRef.current();
    } catch {
      setError(albumQrFailureMessage('decoder-failed'));
    } finally {
      bitmap.close();
    }
  };

  return (
    <MobileBottomSheet open={open} onClose={onClose} title="扫描配对二维码">
      <div className="space-y-3 pb-2">
        {error !== null && (
          <Banner tone="danger" icon={<AlertCircleIcon size={14} />} title={error} />
        )}

        <div className="relative mx-auto w-full max-w-[300px] aspect-square rounded-2xl overflow-hidden bg-surface-sunken hairline border-border-hairline flex items-center justify-center">
          <video ref={videoRef} playsInline muted autoPlay className="w-full h-full object-cover" />
          <div
            aria-hidden="true"
            className="pointer-events-none absolute inset-8 rounded-xl border-2 border-focus/75"
          />
        </div>

        <Text tone="secondary" size="xs" className="block text-center">
          {scanning ? '请将主机端展示的配对二维码置于取景框内' : '支持后置摄像头实时扫码或相册截图识别'}
        </Text>

        <input
          ref={albumInputRef}
          type="file"
          accept="image/*"
          className="hidden"
          onChange={(event) => void handleAlbumPick(event)}
        />
        <Button
          variant="outline"
          size="md"
          className="w-full min-h-[48px] mobile-pressable"
          onClick={() => albumInputRef.current?.click()}
        >
          <SearchIcon size={15} />
          从相册截图识别二维码
        </Button>
      </div>
    </MobileBottomSheet>
  );
};

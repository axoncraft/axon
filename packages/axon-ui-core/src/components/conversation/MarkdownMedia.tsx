import React from 'react';
import { isDesktopHost, isNativeHost } from '../../backend';
import { attachmentMediaUrl } from '../../ipc';
import { isAbsoluteMediaPath, type MediaKind } from './media';

/*
 * 正文里的一段音频或视频。
 *
 * 桌面本机路径走 `axon-attachment` 自定义协议；云档案与移动端先向宿主要媒体地址
 * （网关直连或本地回环），由播放器自己发 Range。地址拿不到时明确失败，不退回 data URL。
 *
 * 三条硬约束：
 * 1) 进视野才读字节，长会话不把整段媒体常驻在堆里；
 * 2) 不自动播放，`preload="metadata"` 只取时长与首帧信息；
 * 3) 同屏单活，开始播放时暂停页面里其他媒体。
 */

/** 提前多远开始读取：与视口差一屏时就读，滚动到位不再等一次 IPC。 */
const READ_AHEAD_MARGIN = '400px';

/** 视频展示高度上限；再大就把正文挤成播放器。 */
const MAX_VIDEO_HEIGHT = 420;

/** 播放一个媒体时暂停页面里其他媒体。 */
function pauseOtherMedia(current: HTMLMediaElement): void {
  for (const node of document.querySelectorAll<HTMLMediaElement>('audio, video')) {
    if (node !== current && !node.paused) node.pause();
  }
}

export const MarkdownMedia: React.FC<{
  /** 音频或视频。 */
  kind: MediaKind;
  /** 本地路径或 HTTP(S) 地址。 */
  destination: string;
  /** 本地路径的候选写法；远程媒体为空数组。 */
  candidates: string[];
  /** Markdown 里的说明文字，用作无障碍标签。 */
  alt: string;
}> = ({ kind, destination, candidates, alt }) => {
  const anchor = React.useRef<HTMLSpanElement>(null);
  const [visible, setVisible] = React.useState(false);
  const [source, setSource] = React.useState<string | null>(null);
  const [failed, setFailed] = React.useState(false);
  /** 重试计数：变化时重新走一遍媒体地址解析。 */
  const [retry, setRetry] = React.useState(0);

  /*
   * 候选数组按内容定身份：调用方每次渲染都会现算一个新数组，直接当依赖会让读取
   * effect 在「读媒体、setState、重渲染」之间无限重跑。
   */
  const candidateKey = candidates.join('\u0000');
  const candidatesRef = React.useRef(candidates);
  candidatesRef.current = candidates;

  React.useEffect(() => {
    const node = anchor.current;
    if (node === null) return undefined;
    if (typeof IntersectionObserver !== 'function') {
      setVisible(true);
      return undefined;
    }
    const observer = new IntersectionObserver(
      (entries) => {
        setVisible(entries.some((entry) => entry.isIntersecting));
      },
      { rootMargin: READ_AHEAD_MARGIN },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  React.useEffect(() => {
    if (!visible) {
      setSource(null);
      setFailed(false);
      return undefined;
    }
    let disposed = false;
    setSource(null);
    setFailed(false);
    const current = candidatesRef.current;
    // 远程媒体交给 webview 自己取：这里只负责本地媒体的字节通道。
    if (current.length === 0) {
      setSource(destination);
      return undefined;
    }
    const first = current[0];
    /*
     * 桌面宿主 + 本机绝对路径：把地址交给自定义协议，由 webview 按 Range 拉取。
     * 这条路不经过 data URL，长视频的内存占用与文件大小解耦。
     */
    if (first !== undefined && isDesktopHost() && isAbsoluteMediaPath(first)) {
      void attachmentMediaUrl(first).then(
        (url) => {
          if (disposed) return;
          if (url !== null) {
            setSource(url);
            return;
          }
          void import('@tauri-apps/api/core').then(
            ({ convertFileSrc }) => {
              if (!disposed) setSource(convertFileSrc(first, 'axon-attachment'));
            },
            () => {
              if (!disposed) setFailed(true);
            },
          );
        },
        () => {
          if (!disposed) setFailed(true);
        },
      );
      return () => {
        disposed = true;
      };
    }
    /*
     * 移动端云档案：向宿主要一个带查询串凭据的媒体 URL，播放器自己发 Range。
     * 本机档案没有网关地址，宿主管线返回 null，明确失败并允许重试。
     */
    if (first !== undefined && isNativeHost() && isAbsoluteMediaPath(first)) {
      void attachmentMediaUrl(first).then(
        (url) => {
          if (disposed) return;
          if (url === null) {
            setFailed(true);
          } else {
            setSource(url);
          }
        },
        () => {
          if (!disposed) setFailed(true);
        },
      );
      return () => {
        disposed = true;
      };
    }
    setFailed(true);
    return () => {
      disposed = true;
    };
  }, [candidateKey, destination, retry, visible]);

  const label = alt.length > 0 ? alt : kind === 'audio' ? '音频' : '视频';
  /** 媒体元素加载失败时进入失败态，由用户点重试再走一遍地址解析。 */
  const handleMediaError = () => {
    setFailed(true);
  };

  if (failed) {
    return (
      <span ref={anchor} className="my-3 flex max-w-full flex-col items-start gap-1">
        <span
          role="img"
          aria-label={`${kind === 'audio' ? '音频' : '视频'}无法播放：${label}`}
          className="flex min-h-12 w-full max-w-[520px] items-center rounded-md bg-surface-sunken hairline border-border-hairline px-3 text-meta text-text-tertiary"
        >
          {kind === 'audio' ? '音频无法播放' : '视频无法播放'}
        </span>
        <button
          type="button"
          onClick={() => {
            setFailed(false);
            setRetry((count) => count + 1);
          }}
          className="rounded-md border border-border-hairline px-3 py-1 text-meta text-text-secondary hover:bg-surface-sunken"
        >
          重试
        </button>
        <span className="break-all font-mono text-meta text-text-tertiary">
          {alt.length > 0 ? `${alt}：${destination}` : destination}
        </span>
      </span>
    );
  }

  if (source === null) {
    return (
      <span
        ref={anchor}
        role="status"
        style={{ aspectRatio: kind === 'audio' ? undefined : '16 / 9' }}
        className="my-3 flex min-h-12 w-full max-w-[520px] items-center rounded-md bg-surface-sunken px-3 text-meta text-text-tertiary"
      >
        {kind === 'audio' ? '音频加载中' : '视频加载中'}
      </span>
    );
  }

  if (kind === 'audio') {
    return (
      <span ref={anchor} className="my-3 block min-h-14 max-w-full">
        <audio
          controls
          preload="metadata"
          src={source}
          aria-label={label}
          tabIndex={0}
          onPlay={(event) => pauseOtherMedia(event.currentTarget)}
          onError={handleMediaError}
          className="h-14 w-full max-w-[520px]"
        />
      </span>
    );
  }

  return (
    <span ref={anchor} className="my-3 block max-w-full">
      <video
        controls
        preload="metadata"
        playsInline
        src={source}
        aria-label={label}
        tabIndex={0}
        onPlay={(event) => pauseOtherMedia(event.currentTarget)}
        onError={handleMediaError}
        style={{ maxHeight: MAX_VIDEO_HEIGHT, aspectRatio: '16 / 9' }}
        className="w-full rounded-xl bg-surface-sunken object-contain hairline border-border-hairline"
      />
    </span>
  );
};

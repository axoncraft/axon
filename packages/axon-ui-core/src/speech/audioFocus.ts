/*
 * Android 宿主的语音播报音频焦点代办。
 *
 * WebView 的 Web Audio 不向 Android 申请音频焦点（Chromium issue 429192），
 * 播报时硬件音量键会落到铃声流，媒体音量调不动。宿主代为申请 USAGE_MEDIA
 * 焦点后，音量键与音量面板回到 STREAM_MUSIC。桌面端与 iOS 一律跳过。
 */

const ACQUIRE_COMMAND = 'voice_audio_focus_acquire';
const RELEASE_COMMAND = 'voice_audio_focus_release';

/** 当前是否已由前端声明持有焦点，避免重复申请与重复释放。 */
let held = false;
/** 串行队列：保证申请/释放严格按调用顺序落到原生侧。 */
let chain: Promise<void> = Promise.resolve();

/** 只有真正跑在 Android 宿主 WebView 里才需要代办焦点。 */
function needsHostFocus(): boolean {
  if (typeof navigator === 'undefined' || typeof window === 'undefined') return false;
  if (!(window as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return false;
  return /Android/i.test(navigator.userAgent);
}

async function invokeFocus(command: string): Promise<void> {
  try {
    const { invoke } = await import('@tauri-apps/api/core');
    await invoke(command);
  } catch {
    // 焦点代办属于增强项：任何失败都不能影响播报本身。
  }
}

function enqueue(command: string): void {
  chain = chain.then(() => invokeFocus(command)).catch(() => undefined);
}

/** 播报开始：申请媒体音频焦点；重复调用无副作用。 */
export function acquireVoiceAudioFocus(): void {
  if (held || !needsHostFocus()) return;
  held = true;
  enqueue(ACQUIRE_COMMAND);
}

/** 播报收口：释放媒体音频焦点；重复调用无副作用。 */
export function releaseVoiceAudioFocus(): void {
  if (!held) return;
  held = false;
  enqueue(RELEASE_COMMAND);
}

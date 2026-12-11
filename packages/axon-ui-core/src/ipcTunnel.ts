import { call } from './backend';
import type {
  ConnectionSnapshot,
  CreatePairingInput,
  PairingSessionView,
  TunnelStatusView,
} from './connectionTypes';

/** 读取当前连接后端的零配置内网穿透运行态。 */
export const connectionTunnelStatus = (): Promise<TunnelStatusView> =>
  call('connection_tunnel_status');

/** 由超管生成一次性移动端扫码配对会话（含矢量二维码路径与可选穿透参数）。 */
export const connectionKeysCreatePair = (
  input?: CreatePairingInput,
): Promise<PairingSessionView> => call('connection_keys_create_pair', { input: input ?? null });

/** 本机设备三事实；`null` 表示本机没有这项事实，互不回填。 */
export interface MobileDeviceFacts {
  name: string | null;
  tag: string | null;
  model: string | null;
}

/** 读取本机设备名、设备标签与设备型号（与配对上报使用同一份事实）。 */
export const mobileDeviceFacts = (): Promise<MobileDeviceFacts> => call('mobile_device_facts');

/** 移动端解析并兑换一次性配对二维码，完成建档并返回最新连接快照。 */
export const connectionPairFromQr = (
  qrRaw: string,
  deviceName?: string,
  profileLabel?: string,
  deviceTag?: string,
  deviceModel?: string,
): Promise<ConnectionSnapshot> =>
  call('connection_pair_from_qr', {
    qrRaw,
    deviceName: deviceName ?? null,
    profileLabel: profileLabel ?? null,
    deviceTag: deviceTag ?? null,
    deviceModel: deviceModel ?? null,
  });

/** 写入设备名/设备标签覆盖值；`null` 表示保持现状，空串表示清除覆盖。 */
export const mobileSetDeviceFacts = (
  name: string | null,
  tag: string | null,
): Promise<MobileDeviceFacts> => call('mobile_set_device_facts', { name, tag });

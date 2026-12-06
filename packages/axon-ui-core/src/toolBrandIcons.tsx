/*
 * 编程 CLI 的品牌标识。
 *
 * 工作台线性图标集见 icons.tsx；这三枚是品牌 mark 的几何还原，单独成文件，
 * 避免把通用图标集撑过单文件行数上限。只用于通知坞辨识「哪条消息由哪个 CLI 发出」，
 * 统一 16 视窗、1px 描边、单色轮廓，不引入第二套图标体系，也不带品牌色。
 */

import React from 'react';

import type { IconProps } from './icons';

// 六边形结：正六边形加中心三条放射线
export const CodexIcon: React.FC<IconProps> = ({ size = 16, className = '', ...props }) => (
  <svg width={size} height={size} viewBox="0 0 16 16" fill="none" strokeWidth="1" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" className={className} {...props}>
    <path d="M8 1.75 13.4 4.87v6.26L8 14.25 2.6 11.13V4.87z" stroke="currentColor" />
    <path d="M8 5.2v5.6M5.1 6.9l5.8 3.2M10.9 6.9l-5.8 3.2" stroke="currentColor" />
  </svg>
);

// 终端提示符：方框内一个 > 与一段下划线
export const OpenCodeIcon: React.FC<IconProps> = ({ size = 16, className = '', ...props }) => (
  <svg width={size} height={size} viewBox="0 0 16 16" fill="none" strokeWidth="1" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true" className={className} {...props}>
    <path d="M2.5 3.5h11a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1z" stroke="currentColor" />
    <path d="M4.7 6.6 6.7 8.5 4.7 10.4M8.7 10.4h3" stroke="currentColor" />
  </svg>
);

// 放射花瓣：中心向八个方向发散
export const ClaudeIcon: React.FC<IconProps> = ({ size = 16, className = '', ...props }) => (
  <svg width={size} height={size} viewBox="0 0 16 16" fill="none" strokeWidth="1" strokeLinecap="round" aria-hidden="true" className={className} {...props}>
    <path d="M8 2.3v3M8 10.7v3M2.3 8h3M10.7 8h3M3.9 3.9l2.1 2.1M10 10l2.1 2.1M12.1 3.9 10 6M6 10l-2.1 2.1" stroke="currentColor" />
  </svg>
);

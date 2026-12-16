import React from 'react';
import type { IconProps } from '@axon/ui-core/icons';

/*
 * 移动端专用 16px 线性图标补充（1px 描边、圆头圆角，与 @axon/ui-core/icons 口径一致）。
 */

/** 麦克风静音图标：麦克风轮廓叠加斜杠。 */
export const MicrophoneOffIcon: React.FC<IconProps> = ({
  size = 14,
  className = '',
  ...props
}) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 16 16"
    fill="none"
    strokeWidth="1.1"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
    className={className}
    {...props}
  >
    <path d="M8 12.667V14.667" stroke="currentColor" />
    <path d="M12.667 6.667V8a4.667 4.667 0 0 1-1.08 2.98" stroke="currentColor" />
    <path d="M4.6 10.65A4.65 4.65 0 0 1 3.333 8V6.667" stroke="currentColor" />
    <path d="M6 4.2V3.333a2 2 0 1 1 4 0v3.9" stroke="currentColor" />
    <path d="M6 7.4V8a2 2 0 0 0 3.16 1.62" stroke="currentColor" />
    <path d="M2 2L14 14" stroke="currentColor" />
  </svg>
);

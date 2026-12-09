import React from 'react';
import type { IconProps } from './icons';

/** 位置导航图标：线性地图定位针，沿用全站 16x16 1px 描边风格。 */
export const MapPinIcon: React.FC<IconProps> = ({ size = 16, className = '', ...props }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 16 16"
    fill="none"
    strokeWidth="1"
    strokeLinecap="round"
    strokeLinejoin="round"
    aria-hidden="true"
    className={className}
    {...props}
  >
    <path
      d="M8 14.2C8 14.2 12.8 10.35 12.8 6.4C12.8 3.74903 10.651 1.6 8 1.6C5.34903 1.6 3.2 3.74903 3.2 6.4C3.2 10.35 8 14.2 8 14.2Z"
      stroke="currentColor"
    />
    <circle cx="8" cy="6.4" r="1.75" stroke="currentColor" />
  </svg>
);

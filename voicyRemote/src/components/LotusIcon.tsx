import React from 'react';

interface LotusIconProps {
  size?: number;
  className?: string;
}

export const LotusIcon: React.FC<LotusIconProps> = ({ size = 14, className = '' }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    strokeWidth="1.8"
    strokeLinecap="round"
    strokeLinejoin="round"
    className={className}
    aria-hidden="true"
  >
    <path d="M12 3c2.2 3.1 2.8 6.4 0 11-2.8-4.6-2.2-7.9 0-11Z" fill="currentColor" fillOpacity="0.22" />
    <path d="M12 14C9.2 12.2 7.1 9.5 6.8 6c3 .9 4.8 3.2 5.2 8Z" />
    <path d="M12 14c2.8-1.8 4.9-4.5 5.2-8-3 .9-4.8 3.2-5.2 8Z" />
    <path d="M12 15.5C8.1 15.4 5 13.7 3 10.5c3.2-.2 5.9 1.1 9 5Z" />
    <path d="M12 15.5c3.9-.1 7-1.8 9-5-3.2-.2-5.9 1.1-9 5Z" />
    <path d="M6 19.2c3.8 1 8.2 1 12 0" />
  </svg>
);

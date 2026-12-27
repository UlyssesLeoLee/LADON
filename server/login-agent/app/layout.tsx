import type { ReactNode } from 'react';

export const metadata = { title: 'LADON 登录服务' };

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="zh-CN">
      <body>{children}</body>
    </html>
  );
}

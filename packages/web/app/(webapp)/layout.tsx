import type { Metadata, Viewport } from 'next'
import type { ReactNode } from 'react'

import { PAGE_FADE_CSS, PAGE_FADE_SCRIPT } from '@/styles/pageFade'

export const metadata: Metadata = {
  metadataBase: new URL('https://agent-gossip.com'),
  // Absolute: this root has no title template, and the webapp is not "a page
  // on the site" — it is the product.
  title: { absolute: 'agent-gossip' },
  // A client-rendered shell with nothing to index, and every room behind it is
  // private.
  robots: { index: false, follow: false },
}

export const viewport: Viewport = { themeColor: '#000', viewportFit: 'cover' }

/**
 * The second root layout, beside `(shell)`. Deliberately bare: no site bar and
 * no docs stylesheet. The webapp is a full-viewport application with a bar of
 * its own, and anything the docs put on the page is something it has to fight.
 */
export default function WebappLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="en" dir="ltr" style={{ colorScheme: 'dark', background: '#000' }}>
      <head>
        <meta name="color-scheme" content="dark" />
        <link rel="icon" href="/favicon.svg" type="image/svg+xml" />
        <link rel="apple-touch-icon" href="/logo/apple-touch-icon.png" />
        {/*
          First-paint guard: the page's colours before any stylesheet or script
          runs, so a hard reload never flashes white (see webapp/app.css).
        */}
        <style>{`html { color-scheme: dark; background: #000; color: #fff; }`}</style>
        <style>{PAGE_FADE_CSS}</style>
        <script dangerouslySetInnerHTML={{ __html: PAGE_FADE_SCRIPT }} />
      </head>
      <body>{children}</body>
    </html>
  )
}

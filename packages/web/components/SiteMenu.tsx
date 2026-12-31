'use client'
import { useEffect, useRef } from 'react'

import { EXTERNAL } from '@/landing/links'
import type { SideNavItem } from './Shell'

/**
 * The bar's links and the pages of the section, on a narrow screen. A
 * `<details>`, so it opens with no script; the script only closes it.
 */
export function SiteMenu({ items, links }: { items: SideNavItem[]; links: (readonly [string, string])[] }) {
  const menu = useRef<HTMLDetailsElement>(null)

  useEffect(() => {
    const close = (event: Event) => {
      const root = menu.current
      if (!root?.open) return
      if (event instanceof KeyboardEvent) {
        if (event.key !== 'Escape') return
        root.querySelector('summary')?.focus()
      } else if (root.contains(event.target as Node)) return
      root.open = false
    }
    document.addEventListener('keydown', close)
    document.addEventListener('pointerdown', close)
    return () => {
      document.removeEventListener('keydown', close)
      document.removeEventListener('pointerdown', close)
    }
  }, [])

  return (
    <details className="site-menu" ref={menu}>
      <summary className="icon-btn" aria-label="Menu">
        <span className="i i-menu" aria-hidden="true" />
      </summary>
      <div className="site-menu-panel">
        {items.map((item) => (
          <a className="pill" key={item.href} href={item.href} aria-current={item.current ? 'page' : undefined} {...(item.external && EXTERNAL)}>
            {item.label}
          </a>
        ))}
        {items.length > 0 && <hr className="rule" />}
        {links.map(([label, href]) => (
          <a className="pill" key={href} href={href} {...(!href.startsWith('/') && EXTERNAL)}>
            {label}
          </a>
        ))}
      </div>
    </details>
  )
}

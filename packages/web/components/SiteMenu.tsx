'use client'
import { useEffect, useRef } from 'react'

import { DOC_PAGES, HOME } from '@/landing/links'
import { closeOnLeave } from '@/landing/menu'

/** The whole menu of a narrow screen: home, and the pages of the docs. */
export function SiteMenu({ page }: { page?: string }) {
  const menu = useRef<HTMLDetailsElement>(null)
  useEffect(() => (menu.current ? closeOnLeave(menu.current) : undefined), [])

  return (
    <details className="site-menu" ref={menu}>
      <summary className="icon-btn" aria-label="Menu">
        <span className="i i-menu" aria-hidden="true" />
      </summary>
      <div className="site-menu-panel glass">
        <a className="pill" href={HOME}>
          Home
        </a>
        <hr className="rule" />
        <span className="eyebrow">Docs</span>
        {DOC_PAGES.map(({ href, title }) => (
          <a className="pill" key={href} href={href} aria-current={href === page ? 'page' : undefined}>
            {title}
          </a>
        ))}
      </div>
    </details>
  )
}

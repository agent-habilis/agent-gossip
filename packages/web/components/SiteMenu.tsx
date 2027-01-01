'use client'
import { useEffect, useRef } from 'react'

import { DOC_PAGES, DOCS, HOME } from '@/landing/links'

import { closeOnLeave } from './closeOnLeave'

/** The whole menu of a narrow screen: home, the docs, and under them their pages. */
export function SiteMenu({ page }: { page: string }) {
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
        {/* Not marked as open: the page in the list is, and one mark is enough. */}
        <a className="pill" href={DOCS}>
          Docs
        </a>
        <div className="site-menu-group" role="group" aria-label="Docs">
          {DOC_PAGES.map(({ href, title }) => (
            <a className="pill" key={href} href={href} aria-current={href === page ? 'page' : undefined}>
              {title}
            </a>
          ))}
        </div>
      </div>
    </details>
  )
}

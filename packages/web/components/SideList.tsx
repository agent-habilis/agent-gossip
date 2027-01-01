'use client'
import { useEffect, useRef } from 'react'

import type { SideNavItem } from './Shell'

/** The list beside the text, which scrolls by itself when it is longer than the window. */
export function SideList({ title, items }: { title: string; items: SideNavItem[] }) {
  const nav = useRef<HTMLElement>(null)
  useEffect(() => {
    const list = nav.current
    const open = list?.querySelector<HTMLElement>('[aria-current]')
    if (!list || !open) return
    // Not scrollIntoView: it can scroll the page too.
    const below = open.getBoundingClientRect().bottom - list.getBoundingClientRect().bottom
    if (below > 0) list.scrollTop += below
  }, [])

  return (
    <nav className="sidebar" aria-label={title} ref={nav}>
      <ul>
        {items.map(({ href, label, current }) => (
          <li key={href}>
            <a href={href} aria-current={current ? 'page' : undefined}>
              {label}
            </a>
          </li>
        ))}
      </ul>
    </nav>
  )
}

/** @jsxImportSource react */
import { expect, test } from 'bun:test'
import type { ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { DOC_PAGES } from '../landing/links'
import { SideNav } from './Shell'
import { SiteMenu } from './SiteMenu'

const OUTSIDE = [
  ['GitHub', 'https://github.com/agent-habilis/agent-gossip'],
  ['Changelog', 'https://github.com/agent-habilis/agent-gossip/releases'],
  ['Discord', 'https://discord.gg/Y88YJwEeuZ'],
]

function links(menu: ReactNode) {
  const root = document.createElement('div')
  root.innerHTML = renderToStaticMarkup(menu)
  return [...root.querySelectorAll('a')]
}

const inDocs: [string, ReactNode][] = [
  ['side menu', <SideNav title="Docs" items={DOC_PAGES.map(({ href, title }) => ({ href, label: title }))} docs />],
  ['hamburger', <SiteMenu page="/docs/" />],
]

test.each(inDocs)('the %s of the docs ends with the outside links', (_, menu) => {
  const last = links(menu).slice(-OUTSIDE.length)
  expect(last.map((link) => [link.textContent, link.getAttribute('href')])).toEqual(OUTSIDE)
  for (const link of last) {
    expect(link.getAttribute('target')).toBe('_blank')
    expect(link.getAttribute('rel')).toBe('noopener noreferrer')
    expect(link.hasAttribute('aria-current')).toBe(false)
    expect(link.querySelector('.i-arrow-up-right')).not.toBeNull()
  }
})

const elsewhere: [string, ReactNode][] = [
  ['side menu', <SideNav title="Blog" items={[]} />],
  ['hamburger', <SiteMenu />],
]

test.each(elsewhere)('the %s of another page has no outside link', (_, menu) => {
  expect(links(menu).filter((link) => link.target === '_blank')).toEqual([])
})

import { expect, test } from 'bun:test'
import { render } from 'visage-dom'

import { SiteBar } from './components/site-bar.tsx'

test('the bar of the landing page has the name, Home and Docs, and no menu', () => {
  const root = document.createElement('div')
  render(<SiteBar home />, root)
  const links = [...root.querySelectorAll('a')].map((link) => [link.textContent, link.getAttribute('href')])
  expect(links).toEqual([
    ['agent-gossip', '/'],
    ['Home', '/'],
    ['Docs', '/docs/'],
  ])
  expect(root.querySelector('a[aria-current="page"]')?.textContent).toBe('Home')
  expect(root.querySelector('details, summary, button')).toBeNull()
})

import { expect, test } from 'bun:test'
import { render } from 'visage-dom'

import { SiteBar } from './components/site-bar.tsx'

test('the bar of the landing page and its menu lead only to pages of the site', () => {
  const root = document.createElement('div')
  render(<SiteBar home />, root)
  const targets = [...root.querySelectorAll('a')].map((link) => link.getAttribute('href') ?? '')
  expect(targets).toContain('/docs/')
  expect(targets.at(-1)).toBe('/docs/links/')
  expect(targets.filter((href) => !href.startsWith('/'))).toEqual([])
})

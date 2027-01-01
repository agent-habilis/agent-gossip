/** @jsxImportSource react */
import { describe, expect, test } from 'bun:test'
import { renderToStaticMarkup } from 'react-dom/server'

import { Blockquote } from './Notice'

describe('Blockquote', () => {
  test.each([
    ['NOTE', 'note', 'Note'],
    ['WARNING', 'warning', 'Warning'],
    ['DANGER', 'danger', 'Danger'],
  ])('a notice of the kind %s has its class and its title', (mark, kind, title) => {
    const html = renderToStaticMarkup(
      <Blockquote>
        {'\n'}
        <p>
          {`[!${mark}]\nWith `}
          <code>code</code>.
        </p>
        {'\n'}
      </Blockquote>,
    )
    expect(html).toBe(
      `<div class="callout callout--${kind}" role="note"><p class="callout-title">${title}</p><p>With <code>code</code>.</p></div>`,
    )
  })

  test('a notice of another kind stops the build', () => {
    expect(() =>
      renderToStaticMarkup(
        <Blockquote>
          <p>[!TIP] Words.</p>
        </Blockquote>,
      ),
    ).toThrow('the kind TIP')
  })

  test('a quote stays a quote', () => {
    expect(
      renderToStaticMarkup(
        <Blockquote>
          <p>Words.</p>
        </Blockquote>,
      ),
    ).toBe('<blockquote><p>Words.</p></blockquote>')
  })
})

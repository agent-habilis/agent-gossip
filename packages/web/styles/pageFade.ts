/**
 * From page to page, a cross-fade of the whole page, as on the other sites. Each link loads a
 * document, so the browser does it. Both documents need the rule, and it is inline in their
 * head: Chrome reads it before the first paint, when a linked sheet is often not applied yet,
 * and then there is no fade.
 */
export const PAGE_FADE_CSS =
  '@media (prefers-reduced-motion: no-preference) { @view-transition { navigation: auto; } } ' +
  '::view-transition-old(root), ::view-transition-new(root) { animation-duration: 0.25s; }'

/**
 * While the fade runs, the browser gives every click to the root of the document. So a click
 * ends the fade, and then goes to the link or button under it, with its keys: one for a new
 * tab opens one. Inline in the head too, as `pagereveal` comes before any other script runs.
 */
export const PAGE_FADE_SCRIPT = `addEventListener('pagereveal', ({ viewTransition: fade }) => {
  if (!fade) return
  const pass = async (click) => {
    if (click.target !== document.documentElement) return
    fade.skipTransition()
    await fade.finished
    const under = document.elementFromPoint(click.clientX, click.clientY)
    under?.closest('a, button, summary')?.dispatchEvent(new MouseEvent('click', click))
  }
  document.addEventListener('click', pass)
  fade.finished.finally(() => document.removeEventListener('click', pass))
})`

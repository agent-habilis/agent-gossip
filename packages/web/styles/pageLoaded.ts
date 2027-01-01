/**
 * Transitions start only when the page has loaded (site.css). Measured first, so that our
 * colours are in place before the transitions are, and nothing moves. Inline in the head.
 */
export const PAGE_LOADED_SCRIPT = `addEventListener('load', () => {
  document.body.getBoundingClientRect()
  document.documentElement.dataset.loaded = ''
})`

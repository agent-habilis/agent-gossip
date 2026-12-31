/**
 * Closes the menu of the bar on Escape and on a press outside it. The menu is a
 * `<details>`, so it opens with no script. Returns what stops the listening.
 */
export function closeOnLeave(menu: HTMLDetailsElement): () => void {
  const close = (event: Event) => {
    if (!menu.open) return
    if (event instanceof KeyboardEvent) {
      if (event.key !== 'Escape') return
      menu.querySelector('summary')?.focus()
    } else if (menu.contains(event.target as Node)) return
    menu.open = false
  }
  document.addEventListener('keydown', close)
  document.addEventListener('pointerdown', close)
  return () => {
    document.removeEventListener('keydown', close)
    document.removeEventListener('pointerdown', close)
  }
}

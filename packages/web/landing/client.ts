import { closeOnLeave } from './menu.ts'

const menu = document.querySelector<HTMLDetailsElement>('.site-menu')
if (menu) {
  closeOnLeave(menu)
  // The bar can rest at the bottom of the screen, where the menu would open out of sight.
  menu.addEventListener('toggle', () => {
    if (menu.open) menu.querySelector('.site-menu-panel')?.scrollIntoView({ block: 'nearest' })
  })
}

const announce = document.querySelector('#copy-status')

for (const button of document.querySelectorAll<HTMLButtonElement>('button[data-copy]')) {
  const label = button.querySelector('.copy-label')
  let reset: ReturnType<typeof setTimeout> | undefined
  // Hidden in the HTML, as it does nothing without this script.
  button.hidden = false
  button.addEventListener('click', async () => {
    let said = 'Copied'
    try {
      await navigator.clipboard.writeText(button.dataset['copy'] ?? '')
    } catch {
      // No clipboard on plain HTTP: leave the command selected to copy by hand.
      const command = document.querySelector('#command')
      if (command) getSelection()?.selectAllChildren(command)
      said = 'Selected'
    }
    if (label) label.textContent = said
    if (announce) announce.textContent = `${said}: the install command`
    clearTimeout(reset)
    reset = setTimeout(() => {
      if (label) label.textContent = 'Copy'
      if (announce) announce.textContent = ''
    }, 2000)
  })
}

const video = document.querySelector<HTMLVideoElement>('#demo-video')
if (video && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
  // Once: a reader who pauses it is not overruled on the next scroll.
  const seen = new IntersectionObserver(
    (entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return
      seen.disconnect()
      video.muted = true
      void video.play().catch(() => {})
    },
    { threshold: 0.5 },
  )
  seen.observe(video)
}

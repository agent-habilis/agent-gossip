import { afterEach, expect, spyOn, test } from 'bun:test'

import { PAGE_FADE_SCRIPT } from './pageFade.ts'

/** Opens a page with `viewTransition`, as the browser does, with a button under the pointer. */
function reveal(viewTransition: object | null) {
  new Function('addEventListener', PAGE_FADE_SCRIPT)((_type: string, listener: (event: object) => void) =>
    listener({ viewTransition }),
  )
  document.body.innerHTML = '<button><span>Go</span></button>'
  const clicks: MouseEvent[] = []
  document.querySelector('button')?.addEventListener('click', (event) => clicks.push(event))
  const under = spyOn(document, 'elementFromPoint').mockReturnValue(document.querySelector('span'))
  return { clicks, under }
}

/** A click during a fade: the browser gives it to the root. */
function clickRoot(): void {
  document.documentElement.dispatchEvent(
    new MouseEvent('click', { bubbles: true, clientX: 5, clientY: 7, metaKey: true }),
  )
}

afterEach(() => {
  document.body.innerHTML = ''
})

test('a click in the fade ends it and goes to the button under it, with its keys', async () => {
  const fade = Promise.withResolvers<void>()
  const skipTransition = () => fade.resolve()
  const { clicks, under } = reveal({ skipTransition, finished: fade.promise })
  clickRoot()
  await Bun.sleep(0)
  expect(under).toHaveBeenCalledWith(5, 7)
  expect(clicks.map((click) => click.metaKey)).toEqual([true])
  // The fade is over: a click on the root is only that.
  clickRoot()
  await Bun.sleep(0)
  expect(clicks.length).toBe(1)
  under.mockRestore()
})

test('a page that opens with no fade leaves clicks alone', async () => {
  const { clicks, under } = reveal(null)
  clickRoot()
  await Bun.sleep(0)
  expect(clicks.length).toBe(0)
  expect(under).not.toHaveBeenCalled()
  under.mockRestore()
})

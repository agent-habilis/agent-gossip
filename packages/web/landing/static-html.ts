import { GlobalRegistrator } from '@happy-dom/global-registrator'
import type { ComponentFn } from 'visage-dom'

/**
 * A component as HTML. visage-dom here has no server renderer, so it is drawn
 * into a happy-dom document and serialised, and nothing hydrates.
 */
export async function staticHtml(view: ComponentFn<object>): Promise<string> {
  GlobalRegistrator.register()
  try {
    const { render } = await import('visage-dom')
    const root = document.createElement('div')
    render(view({}), root)
    // The comments hold the places of components, which only a live page needs.
    return root.innerHTML.replaceAll('<!---->', '')
  } finally {
    await GlobalRegistrator.unregister()
  }
}

/**
 * Takes the pages that are not public yet out of `out/`, so a built site does
 * not serve them. Their sources stay, and `next dev` still shows them.
 *
 * `WITH_UNPUBLISHED=1` keeps them: the browser suite drives the web app.
 * To publish a page, delete its line here.
 */
import { rm } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const UNPUBLISHED = ['app', 'blog']

export async function leaveOut(root: string): Promise<void> {
  for (const page of UNPUBLISHED) await rm(join(root, page), { recursive: true, force: true })
}

if (import.meta.main && !Bun.env['WITH_UNPUBLISHED']) {
  await leaveOut(fileURLToPath(new URL('../out/', import.meta.url)))
  console.log(`left out of the site: ${UNPUBLISHED.map((page) => `/${page}/`).join(', ')}`)
}

import { expect, test } from 'bun:test'
import { mkdtemp, readdir, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { leaveOut } from './leave-out.ts'

test('takes the web app and the blog out of a built site, and nothing else', async () => {
  const root = await mkdtemp(join(tmpdir(), 'leave-out-'))
  try {
    for (const file of ['index.html', 'docs/index.html', 'app/index.html', 'app/main.js', 'blog/index.html']) {
      await Bun.write(join(root, file), '')
    }
    await leaveOut(root)
    expect((await readdir(root)).sort()).toEqual(['docs', 'index.html'])
    // A second run finds nothing to remove, and does not fail.
    await leaveOut(root)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

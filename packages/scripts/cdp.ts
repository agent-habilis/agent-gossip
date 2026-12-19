/**
 * A Chrome tab driven over the DevTools protocol, with no dependency: the
 * stock Chrome of the machine, one WebSocket, the few calls a browser test needs.
 */
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const CHROME = Bun.env['E2E_CHROME'] ?? defaultChrome()

function defaultChrome(): string {
  return process.platform === 'darwin'
    ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
    : 'google-chrome'
}

const running = new Set<Bun.Subprocess>()
// A run that ends early must not leave a browser behind.
process.on('exit', () => {
  for (const child of running) child.kill()
})

export class Tab {
  /** Every console line and uncaught exception since the tab opened. */
  readonly console: string[] = []

  private readonly pending = new Map<number, (message: CdpMessage) => void>()
  private nextId = 0

  private constructor(
    private readonly socket: WebSocket,
    private readonly chrome: Bun.Subprocess,
    private readonly profile: string,
  ) {
    socket.onmessage = (event) => this.receive(JSON.parse(String(event.data)) as CdpMessage)
  }

  /**
   * Opens a Chrome of its own, with a profile of its own, on `url`. The
   * console is listened to before the first navigation, so a panic during
   * start-up is not missed.
   */
  static async open(url: string, options: { headless: boolean; beforeLoad?: string }): Promise<Tab> {
    const profile = await mkdtemp(join(tmpdir(), 'e2e-chrome-'))
    const chrome = Bun.spawn(
      [
        CHROME,
        // A runner has no user namespace for the sandbox; a person on a laptop has one.
        ...(options.headless ? ['--headless=new', '--no-sandbox'] : []),
        '--remote-debugging-port=0',
        `--user-data-dir=${profile}`,
        // WebMCP is off by default in stock Chrome; the page registers its tools only when it is on.
        '--enable-features=WebMCP',
        '--no-first-run',
        '--no-default-browser-check',
        'about:blank',
      ],
      { stdout: 'ignore', stderr: 'pipe' },
    )
    running.add(chrome)
    const port = await debuggingPort(chrome)
    const targets = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()) as {
      type: string
      webSocketDebuggerUrl: string
    }[]
    const target = targets.find((candidate) => candidate.type === 'page')
    if (!target) throw new Error('Chrome opened no page')
    const socket = new WebSocket(target.webSocketDebuggerUrl)
    await new Promise((resolve, reject) => {
      socket.onopen = resolve
      socket.onerror = reject
    })
    const tab = new Tab(socket, chrome, profile)
    await tab.send('Runtime.enable')
    await tab.send('Page.enable')
    // Runs in every document before its own scripts, so a hook sees the first call.
    if (options.beforeLoad) await tab.send('Page.addScriptToEvaluateOnNewDocument', { source: options.beforeLoad })
    await tab.navigate(url)
    return tab
  }

  send(method: string, params: object = {}): Promise<CdpResult> {
    const id = (this.nextId += 1)
    return new Promise((resolve, reject) => {
      this.pending.set(id, (message) =>
        message.error ? reject(new Error(`${method}: ${message.error.message}`)) : resolve(message.result ?? {}),
      )
      this.socket.send(JSON.stringify({ id, method, params }))
    })
  }

  async navigate(url: string): Promise<void> {
    await this.send('Page.navigate', { url })
  }

  /** Evaluates an expression in the page and returns its value. */
  async evaluate(expression: string): Promise<unknown> {
    const { result, exceptionDetails } = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    })
    if (exceptionDetails) {
      const { text, exception } = exceptionDetails
      throw new Error(exception?.description ?? result?.description ?? text)
    }
    return result?.value
  }

  /** True once the selector matches, false after `timeoutMs`. */
  async waitFor(selector: string, timeoutMs: number): Promise<boolean> {
    const expression = `Boolean(document.querySelector(${JSON.stringify(selector)}))`
    for (const end = Date.now() + timeoutMs; Date.now() < end; await Bun.sleep(100)) {
      // A navigation destroys the context for a moment; the next poll finds the new one.
      if (await this.evaluate(expression).catch(() => false)) return true
    }
    return false
  }

  async bringToFront(): Promise<void> {
    await this.send('Page.bringToFront')
  }

  async close(): Promise<void> {
    this.socket.close()
    this.chrome.kill()
    await this.chrome.exited
    running.delete(this.chrome)
    await rm(this.profile, { recursive: true, force: true })
  }

  private receive(message: CdpMessage): void {
    if (message.id !== undefined) {
      this.pending.get(message.id)?.(message)
      this.pending.delete(message.id)
    } else if (message.method === 'Runtime.consoleAPICalled') {
      const params = message.params as { type: string; args: { value?: unknown; description?: string }[] }
      const text = params.args.map((arg) => String(arg.value ?? arg.description ?? '')).join(' ')
      this.console.push(`${params.type}: ${text}`)
    } else if (message.method === 'Runtime.exceptionThrown') {
      const details = (message.params as { exceptionDetails: { text: string; exception?: { description?: string } } })
        .exceptionDetails
      this.console.push(`pageerror: ${details.exception?.description ?? details.text}`)
    }
  }
}

interface CdpResult {
  result?: { value?: unknown; description?: string }
  exceptionDetails?: { text: string; exception?: { description?: string } }
}

interface CdpMessage {
  id?: number
  method?: string
  params?: unknown
  result?: CdpResult
  error?: { message: string }
}

/** Chrome prints the port it chose on stderr, as `DevTools listening on ws://…`. */
async function debuggingPort(chrome: Bun.Subprocess<'ignore', 'ignore', 'pipe'> | Bun.Subprocess): Promise<string> {
  const reader = (chrome.stderr as ReadableStream<Uint8Array>).getReader()
  const decoder = new TextDecoder()
  let seen = ''
  for (const end = Date.now() + 30_000; Date.now() < end; ) {
    const { value, done } = await reader.read()
    if (done) break
    seen += decoder.decode(value)
    const found = seen.match(/ws:\/\/127\.0\.0\.1:(\d+)\//)
    if (found?.[1]) {
      reader.releaseLock()
      return found[1]
    }
  }
  throw new Error('Chrome did not report a DevTools port')
}

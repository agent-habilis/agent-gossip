/**
 * A headless Chrome with its own profile, driven over the DevTools protocol with Bun's own
 * WebSocket, so the suite needs no test library and no download.
 */
import { existsSync, mkdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

/** `CHROME`, or else the usual place of Chrome on this platform. */
function findChrome(): string {
  const named = Bun.env['CHROME']
  if (named) {
    if (!existsSync(named)) throw new Error(`CHROME names no file: ${named}`)
    return named
  }
  const usual =
    process.platform === 'darwin'
      ? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
      : process.platform === 'linux'
        ? Bun.which('google-chrome')
        : null
  if (usual && existsSync(usual)) return usual
  throw new Error(`no Chrome found on ${process.platform}: set CHROME to a Chrome binary`)
}

/** Poll `probe` until it returns a truthy value, and return that value. */
export async function until<T>(
  what: string,
  probe: () => Promise<T | null | undefined | false> | T | null | undefined | false,
  timeoutMs = 20_000,
): Promise<T> {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const value = await probe()
    if (value) return value
    if (Date.now() > deadline) throw new Error(`timed out after ${timeoutMs} ms: ${what}`)
    await Bun.sleep(200)
  }
}

type RemoteObject = { value?: unknown; description?: string }

type ExceptionDetails = { text: string; exception?: RemoteObject }

/** One message from the browser: the reply to a command (`id`), or an event (`method`). */
type Message = {
  id?: number
  method?: string
  error?: { message: string }
  result?: { result?: RemoteObject; exceptionDetails?: ExceptionDetails }
  params?: { type?: string; args?: RemoteObject[]; exceptionDetails?: ExceptionDetails }
}

const thrown = (details: ExceptionDetails): string => details.exception?.description ?? details.text

export class Browser {
  /** Console errors and uncaught exceptions since the last `goto`. */
  readonly errors: string[] = []
  /** Every panic message since the browser opened: a `goto` does not clear it, and a panic shows 24-30 s in. */
  readonly panics: string[] = []
  private nextId = 1
  private readonly pending = new Map<number, (message: Message) => void>()

  private constructor(
    private readonly proc: Bun.Subprocess,
    private readonly socket: WebSocket,
  ) {
    socket.onmessage = (event) => this.receive(JSON.parse(String(event.data)) as Message)
  }

  static async launch(profile: string, beforeLoad?: string): Promise<Browser> {
    const chrome = findChrome()
    mkdirSync(profile, { recursive: true })
    const proc = Bun.spawn(
      [
        chrome,
        '--headless=new',
        '--remote-debugging-port=0',
        `--user-data-dir=${profile}`,
        '--no-first-run',
        // The page publishes its agent tools only where Chrome has WebMCP.
        '--enable-features=WebMCP',
        'about:blank',
      ],
      { stdout: 'ignore', stderr: 'ignore' },
    )
    try {
      const file = join(profile, 'DevToolsActivePort')
      const port = await until('the DevTools port', () => {
        return existsSync(file) && readFileSync(file, 'utf8').split('\n')[0]
      })
      const target = await until('a tab', async () => {
        const list = await fetch(`http://127.0.0.1:${port}/json/list`)
        const targets = (await list.json()) as { type: string; webSocketDebuggerUrl: string }[]
        return targets.find((each) => each.type === 'page')
      })
      const socket = new WebSocket(target.webSocketDebuggerUrl)
      await new Promise((resolve, reject) => {
        socket.onopen = resolve
        socket.onerror = reject
      })
      const browser = new Browser(proc, socket)
      await browser.send('Runtime.enable')
      if (beforeLoad) {
        await browser.send('Page.enable')
        await browser.send('Page.addScriptToEvaluateOnNewDocument', { source: beforeLoad })
      }
      return browser
    } catch (error) {
      proc.kill()
      throw error
    }
  }

  private receive(message: Message): void {
    const { method, params } = message
    if (method === 'Runtime.consoleAPICalled' && params?.type === 'error') {
      this.record((params.args ?? []).map((arg) => arg.value ?? arg.description).join(' '))
    }
    if (method === 'Runtime.exceptionThrown' && params?.exceptionDetails) {
      this.record(thrown(params.exceptionDetails))
    }
    if (message.id === undefined) return
    this.pending.get(message.id)?.(message)
    this.pending.delete(message.id)
  }

  private record(line: string): void {
    this.errors.push(line)
    if (line.includes('panicked at')) this.panics.push(line)
  }

  private send(method: string, params: object = {}): Promise<Message['result']> {
    return new Promise((resolve, reject) => {
      const id = this.nextId++
      this.pending.set(id, (message) => {
        if (message.error) reject(new Error(message.error.message))
        else resolve(message.result)
      })
      this.socket.send(JSON.stringify({ id, method, params }))
    })
  }

  async goto(url: string): Promise<void> {
    // Through a blank page, so that a wait right after this cannot match the page before it.
    await this.send('Page.navigate', { url: 'about:blank' })
    await until('a blank page', () => this.evaluate<boolean>(`location.href === 'about:blank'`))
    this.errors.length = 0
    await this.send('Page.navigate', { url })
  }

  /** Evaluate `expression` in the page, await a promise it returns, and return its value. */
  async evaluate<T>(expression: string): Promise<T> {
    const reply = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    })
    if (reply?.exceptionDetails) throw new Error(thrown(reply.exceptionDetails))
    return reply?.result?.value as T
  }

  /** Wait until an element matches `selector`. */
  async see(selector: string, timeoutMs?: number): Promise<void> {
    const found = `document.querySelector(${JSON.stringify(selector)}) !== null`
    await until(selector, () => this.evaluate<boolean>(found), timeoutMs)
  }

  async click(selector: string): Promise<void> {
    await this.see(selector)
    await this.evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`)
  }

  /** Type `text` in place of what a field holds, as a person does: React does not see a value that a script sets. */
  async type(selector: string, text: string): Promise<void> {
    await this.see(selector)
    await this.evaluate(`document.querySelector(${JSON.stringify(selector)}).select()`)
    await this.send('Input.insertText', { text })
  }

  async resize(width: number, height: number): Promise<void> {
    await this.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false })
  }

  /** Put `text` in a field and press Enter. */
  async enter(selector: string, text: string): Promise<void> {
    await this.see(selector)
    await this.evaluate(`(() => {
      const field = document.querySelector(${JSON.stringify(selector)})
      field.value = ${JSON.stringify(text)}
      field.dispatchEvent(new Event('input', { bubbles: true }))
      field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    })()`)
  }

  async close(): Promise<void> {
    this.socket.close()
    this.proc.kill()
    await this.proc.exited
  }
}

// `bun scripts/cloudflare.ts plan [--zone <name>]`
// `bun scripts/cloudflare.ts apply --zone <name> [--yes]`
// `bun scripts/cloudflare.ts smoke --zone <name>`
//
// Compares cloudflare/zone.ts with what Cloudflare has, through the `cf` CLI.
// `plan` only reads. `apply` works on one zone per run: it prints the plan,
// and with --yes validates every differing phase, saves the live rules, replaces
// each phase, edits each differing setting, and then smoke-tests the zone. Before
// any write it runs the allowlist test against the out/ on disk. Only
// the phases and settings that zone.ts lists are touched. `smoke` runs the same
// checks without writing.
//
// Exit codes: 0 nothing differs (or applied clean, or the smoke test passed),
// 1 it differs, 2 an error, 3 a smoke check failed.
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { diffPhase, diffSettings, type RuleChange, type SettingChange } from '../cloudflare/diff.ts'
import { ZONES, type Zone } from '../cloudflare/zone.ts'

export const USAGE = `usage: bun scripts/cloudflare.ts plan [--zone <name>]
       bun scripts/cloudflare.ts apply --zone <name> [--yes]
       bun scripts/cloudflare.ts smoke --zone <name>`

export type Args = { command: 'plan' | 'apply' | 'smoke'; zone: string | undefined; yes: boolean }

export function parseArgs(argv: readonly string[]): { ok: true; args: Args } | { ok: false; error: string } {
  const [command, ...rest] = argv
  if (command !== 'plan' && command !== 'apply' && command !== 'smoke') {
    return { ok: false, error: command === undefined ? 'missing command' : `unknown command: ${command}` }
  }
  let zone: string | undefined
  let yes = false
  let zoneSeen = false
  for (let i = 0; i < rest.length; i++) {
    const arg = rest[i]!
    if (arg === '--yes') yes = true
    else if (arg === '--zone') {
      if (zoneSeen) return { ok: false, error: '--zone given twice' }
      zoneSeen = true
      const value = rest[i + 1]
      if (value === undefined || value.startsWith('--')) return { ok: false, error: '--zone needs a value' }
      zone = value
      i++
    } else if (arg.startsWith('--')) return { ok: false, error: `unknown flag: ${arg}` }
    else return { ok: false, error: `unexpected argument: ${arg}` }
  }
  if (command !== 'apply' && yes) return { ok: false, error: '--yes only goes with apply' }
  if (command !== 'plan' && zone === undefined) {
    return { ok: false, error: `${command} needs --zone <name>: one zone per run` }
  }
  return { ok: true, args: { command, zone, yes } }
}

// The order the phases are written in. The blocking rules go last, so that
// the rest of the zone is in place by the time they start to refuse requests.
export const APPLY_ORDER = [
  'http_request_transform',
  'http_request_dynamic_redirect',
  'http_response_headers_transform',
  'http_request_cache_settings',
  'http_ratelimit',
  'http_request_firewall_custom',
]

// The allowlist has to match the out/ on disk before the firewall goes live, or
// it blocks a page the site serves. REQUIRE_OUT makes a missing out/ fail the
// test instead of skipping it. It proves nothing about what is deployed.
export const ALLOWLIST_TEST = ['bun', 'test', 'cloudflare'] as const
export const ALLOWLIST_TEST_TIMEOUT_MS = 120_000

async function allowlistMatchesBuild(): Promise<boolean> {
  console.log(`running REQUIRE_OUT=1 ${ALLOWLIST_TEST.join(' ')} before any write`)
  const proc = Bun.spawn([...ALLOWLIST_TEST], {
    cwd: REPO,
    env: { ...process.env, REQUIRE_OUT: '1' },
    stdout: 'inherit',
    stderr: 'inherit',
  })
  let timedOut = false
  const timer = setTimeout(() => {
    timedOut = true
    proc.kill()
  }, ALLOWLIST_TEST_TIMEOUT_MS)
  try {
    const code = await proc.exited
    if (timedOut) console.error(`the allowlist test timed out after ${ALLOWLIST_TEST_TIMEOUT_MS / 1000} s and was killed`)
    return code === 0 && !timedOut
  } finally {
    clearTimeout(timer)
  }
}

/** The phases in the order they are applied: the known ones first, then the others in the order given. */
export function orderPhases(phases: readonly string[]): string[] {
  const rank = (phase: string): number => {
    const i = APPLY_ORDER.indexOf(phase)
    return i < 0 ? APPLY_ORDER.length : i
  }
  return phases.map((phase, i) => ({ phase, i })).sort((a, b) => rank(a.phase) - rank(b.phase) || a.i - b.i).map((x) => x.phase)
}

/** Only the error of a phase that has no entrypoint ruleset yet: any other failure is a real one. */
export function isMissingEntrypoint(stderr: string): boolean {
  return /\[10003\]/.test(stderr) && /could not find entrypoint ruleset/i.test(stderr)
}

// Backups are written under the repo, wherever the script is run from.
const REPO = join(import.meta.dir, '..')

/** `cloudflare/backups/<zone>/<phase>.<UTC timestamp>.json`, the timestamp safe in a file name. */
export function backupPath(zone: string, phase: string, now: Date): string {
  const stamp = now.toISOString().replace(/\.\d+Z$/, 'Z').replace(/:/g, '-')
  return `cloudflare/backups/${zone}/${phase}.${stamp}.json`
}

export type Check = {
  url: string
  /** The status it must have, or the statuses it may have. */
  status: number | readonly number[]
  /** A header it must have, and the value it must have if one is given. */
  header?: string
  headerValue?: string
}

export type SmokePlan = {
  /** Set when there is nothing to check where there should be: that is a failure. */
  error: string | null
  /** Blocked requests: once these are refused the rules have propagated. */
  canary: Check[]
  /** Requests that must still go through. */
  allow: Check[]
}

const SITE_URL = 'https://agent-gossip.com'

/**
 * The built files to check on the live site: the first `/_next/static/` URL in
 * a `src` or `href` of the home page, plus the app's entry script and pagefind's
 * (no page references it: it is loaded by a script). The first comes from the
 * live page, not from out/, so it is a file that is deployed.
 */
export function liveAssets(html: string): { paths: string[]; problems: string[] } {
  const next = /(?:src|href)=["'](\/_next\/static\/[^"'?#]+)/.exec(html)?.[1]
  const paths = [...(next === undefined ? [] : [next]), '/app/main.js', '/_pagefind/pagefind.js']
  const problems = next === undefined ? ['the home page references no /_next/static/ file to check'] : []
  return { paths, problems }
}

/**
 * The URLs on `host` that the head of the page links as an image or an icon:
 * `og:image`, `twitter:image` and `<link rel="icon">`, as paths with their query.
 * A URL on another host is not ours to check. A value that is not a URL is
 * skipped with a note, and so is a kind that the page does not have.
 */
export function linkedImages(html: string, host: string): { paths: string[]; notes: string[] } {
  const attributes = (tag: string): Record<string, string> =>
    Object.fromEntries([...tag.matchAll(/([a-zA-Z:-]+)=["']([^"']*)["']/g)].map((match) => [match[1]!.toLowerCase(), match[2]!]))
  const paths: string[] = []
  const notes: string[] = []
  const seen = new Set<string>()
  for (const [tag, name] of html.matchAll(/<(meta|link)\b[^>]*>/gi)) {
    const attrs = attributes(tag)
    const meta = (attrs['property'] ?? attrs['name'] ?? '').toLowerCase()
    const kind =
      name.toLowerCase() === 'meta'
        ? ['og:image', 'twitter:image'].includes(meta)
          ? meta
          : undefined
        : (attrs['rel'] ?? '').toLowerCase().split(/\s+/).includes('icon')
          ? 'icon'
          : undefined
    if (kind === undefined) continue
    seen.add(kind)
    const value = kind === 'icon' ? attrs['href'] : attrs['content']
    try {
      const url = new URL(value ?? '', `https://${host}/`)
      if (url.host === host) paths.push(`${url.pathname}${url.search}`)
    } catch {
      notes.push(`skipped a malformed ${kind}: ${value}`)
    }
  }
  for (const kind of ['og:image', 'twitter:image', 'icon']) {
    if (!seen.has(kind)) notes.push(`the home page has no ${kind}`)
  }
  return { paths: [...new Set(paths)], notes }
}

/**
 * What the home page gives the smoke test: the files to check, the problems
 * (each a failed check) and the notes. A page that cannot be read is one
 * problem and nothing more, since what it would have linked is not known.
 */
export function homeFindings(
  home: { html: string; problem: string | null },
  host: string,
): { paths: string[]; problems: string[]; notes: string[] } {
  const assets = liveAssets(home.html)
  if (home.problem !== null) return { paths: assets.paths, problems: [home.problem], notes: [] }
  const linked = linkedImages(home.html, host)
  return { paths: [...new Set([...assets.paths, ...linked.paths])], problems: assets.problems, notes: linked.notes }
}

export function smokeChecks(zone: string, assetPaths: readonly string[] = []): SmokePlan {
  const plan: SmokePlan = { error: null, canary: [], allow: [] }
  if (zone === 'agent-gossip.com') {
    plan.canary.push({ url: `${SITE_URL}/.env`, status: 403 })
    // /app/?mesh=abc is a room, and /cdn-cgi/trace is Cloudflare's own endpoint.
    for (const path of ['/', '/docs/', '/app/?mesh=abc', '/cdn-cgi/trace', ...assetPaths]) {
      plan.allow.push({ url: `${SITE_URL}${path}`, status: 200 })
    }
    // A deployed build links /og.png and a clean build redirects it to the
    // current image. The page's own link is checked as a 200 when it is there.
    if (!assetPaths.includes('/og.png')) plan.allow.push({ url: `${SITE_URL}/og.png`, status: [200, 301] })
    // The unslashed /app is redirected by server.ts, and its query has to
    // reach it: the strip rule must not touch it. Plain HTTP goes to HTTPS
    // with the query kept.
    plan.allow.push(
      { url: `${SITE_URL}/app?mesh=abc`, status: 308, header: 'location', headerValue: '/app/?mesh=abc' },
      { url: 'http://agent-gossip.com/app?mesh=abc', status: 301, header: 'location', headerValue: `${SITE_URL}/app?mesh=abc` },
    )
  }
  if (plan.canary.length === 0 || plan.allow.length === 0) plan.error = `nothing to check on ${zone}`
  return plan
}

/** The statuses a check accepts. */
export const statusesOf = (check: Check): readonly number[] => (typeof check.status === 'number' ? [check.status] : check.status)

export async function runCheck(check: Check, fetcher: typeof fetch = fetch): Promise<string | null> {
  try {
    const res = await fetcher(check.url, { redirect: 'manual', signal: AbortSignal.timeout(10_000) })
    const expected = statusesOf(check)
    if (!expected.includes(res.status)) return `${check.url}: got ${res.status}, expected ${expected.join(' or ')}`
    if (check.header !== undefined) {
      const value = res.headers.get(check.header)
      if (value === null) return `${check.url}: no ${check.header} header`
      if (check.headerValue !== undefined && value !== check.headerValue) {
        return `${check.url}: ${check.header} is "${value}", expected "${check.headerValue}"`
      }
    }
    return null
  } catch (error) {
    return `${check.url}: ${error instanceof Error ? error.message : String(error)}`
  }
}

type Clock = { sleep: (ms: number) => Promise<void>; now: () => number }

const failuresOf = async (checks: readonly Check[], run: (check: Check) => Promise<string | null>): Promise<string[]> =>
  // An arrow, not `map(run)`: map's index would arrive as runCheck's `fetcher`.
  (await Promise.all(checks.map((check) => run(check)))).filter((f): f is string => f !== null)

/** Runs the checks every `intervalMs` until all pass or `limitMs` of wall-clock time has gone by; returns the failures of the last run. */
export async function pollChecks(
  checks: readonly Check[],
  run: (check: Check) => Promise<string | null>,
  clock: Clock,
  intervalMs = 5_000,
  limitMs = 120_000,
): Promise<string[]> {
  const start = clock.now()
  for (;;) {
    const failures = await failuresOf(checks, run)
    if (failures.length === 0 || clock.now() - start >= limitMs) return failures
    await clock.sleep(intervalMs)
  }
}

/**
 * The smoke test of a plan: waits up to `canaryLimitMs` for the canaries, runs
 * the allow checks whatever the canaries said, and, when asked and the canaries
 * passed, repeats the allow checks every 10 s for 60 s (a rule that was only
 * replaced can start to refuse a request some seconds after it is written).
 */
export async function runSmoke(
  plan: SmokePlan,
  run: (check: Check) => Promise<string | null>,
  clock: Clock,
  repeatAllow: boolean,
  canaryLimitMs = 120_000,
): Promise<string[]> {
  if (plan.error !== null) return [plan.error]
  const rounds = repeatAllow ? 1 + REPEAT_ROUNDS : 1
  const label = (round: number): string => (repeatAllow ? `round ${round}/${rounds}: ` : '')
  const canary = (await pollChecks(plan.canary, run, clock, 5_000, canaryLimitMs)).map((failure) => `canary: ${failure}`)
  const failures = [...canary, ...(await failuresOf(plan.allow, run)).map((failure) => `${label(1)}${failure}`)]
  if (repeatAllow && canary.length === 0) {
    for (let round = 2; round <= rounds; round++) {
      await clock.sleep(10_000)
      failures.push(...(await failuresOf(plan.allow, run)).map((failure) => `${label(round)}${failure}`))
    }
  }
  return failures
}

const REPEAT_ROUNDS = 6

/** A string as one shell word, whatever it holds. */
export function shellQuote(value: string): string {
  return `'${value.replaceAll("'", `'\\''`)}'`
}

/**
 * The lines that put a phase of a zone back: from its backup (an absolute path)
 * if there is one, else empty. From a backup, `cf` runs only if `jq` succeeded,
 * so a failed read cannot send an empty body.
 */
export function restoreLines(zone: string, phase: string, backup: string | undefined, hasJq: boolean): string[] {
  const base = `cf rulesets entrypoint replace ${phase} --zone ${zone}`
  const empty = `${base} --body '{"rules":[]}'`
  if (backup === undefined) return [empty]
  if (!hasJq) {
    return [`restoring from ${backup} needs jq, which is not installed (brew install jq); or empty the phase:`, empty]
  }
  const rules = `'{rules: [(.rules // [])[] | del(.id, .version, .last_updated)]}'`
  return [`body=$(jq -c ${rules} ${shellQuote(backup)}) && ${base} --body "$body"`]
}

type Plan = {
  zone: string
  phases: { phase: string; changes: RuleChange[]; live: unknown }[]
  settings: SettingChange[]
}

const CF_TIMEOUT_MS = 60_000

async function cf(args: string[]): Promise<{ ok: boolean; stdout: string; stderr: string }> {
  const proc = Bun.spawn(['cf', ...args, '-q'], { stdout: 'pipe', stderr: 'pipe' })
  let timedOut = false
  const timer = setTimeout(() => {
    timedOut = true
    proc.kill()
  }, CF_TIMEOUT_MS)
  try {
    const [stdout, stderr] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text()])
    const code = await proc.exited
    if (timedOut) return { ok: false, stdout: stdout.trim(), stderr: `timed out after ${CF_TIMEOUT_MS / 1000} s and was killed` }
    return { ok: code === 0, stdout: stdout.trim(), stderr: stderr.trim() }
  } finally {
    clearTimeout(timer)
  }
}

// Only stdout is parsed: stderr is for the error message. A leading non-JSON
// line is tolerated: parsing starts at the first line that opens an object or
// an array.
function parse(stdout: string): any {
  const lines = stdout.split('\n')
  const start = lines.findIndex((l) => /^[{[]/.test(l))
  if (start < 0) throw new Error(`no JSON in the output of cf: ${stdout.slice(0, 300)}`)
  return JSON.parse(lines.slice(start).join('\n'))
}

function fail(args: string[], res: { stdout: string; stderr: string }): Error {
  return new Error(`cf ${args.join(' ')}\n${res.stderr || res.stdout}`)
}

async function liveRuleset(zone: string, phase: string): Promise<any | null> {
  const args = ['rulesets', 'entrypoint', 'get', phase, '--zone', zone]
  const res = await cf(args)
  if (!res.ok) {
    // A phase nobody has configured has no entrypoint yet.
    if (isMissingEntrypoint(res.stderr)) return null
    throw fail(args, res)
  }
  const data = parse(res.stdout)
  return data.result ?? data
}

async function liveSetting(zone: string, key: string): Promise<unknown> {
  const args = ['zones', 'settings', 'get', key, '--zone', zone]
  const res = await cf(args)
  if (!res.ok) throw fail(args, res)
  const data = parse(res.stdout)
  return (data.result ?? data).value
}

async function liveSmartTieredCache(zone: string): Promise<boolean> {
  const args = ['cache', 'settings', 'smart-tiered-cache', 'get', '--zone', zone]
  const res = await cf(args)
  if (!res.ok) throw fail(args, res)
  const data = parse(res.stdout)
  return (data.result ?? data).value === 'on'
}

async function planZone(name: string, zone: Zone): Promise<Plan> {
  const phases: Plan['phases'] = []
  for (const [phase, rules] of Object.entries(zone.phases)) {
    const live = await liveRuleset(name, phase)
    phases.push({ phase, changes: diffPhase(rules.map((r) => ({ ...r })), live?.rules ?? []), live })
  }

  const live: Record<string, unknown> = {}
  for (const key of Object.keys(zone.settings)) live[key] = await liveSetting(name, key)
  const desired: Record<string, unknown> = { ...zone.settings }
  if (zone.smartTieredCache !== undefined) {
    desired['smartTieredCache'] = zone.smartTieredCache
    live['smartTieredCache'] = await liveSmartTieredCache(name)
  }
  if (zone.urlNormalization !== undefined) {
    desired['urlNormalization'] = zone.urlNormalization
    live['urlNormalization'] = await liveUrlNormalization(name)
  }
  return { zone: name, phases, settings: diffSettings(desired, live) }
}

async function liveUrlNormalization(zone: string): Promise<unknown> {
  const args = ['url-normalization', 'get', '--zone', zone]
  const res = await cf(args)
  if (!res.ok) throw fail(args, res)
  const data = parse(res.stdout)
  const { scope, type } = data.result ?? data
  return { scope, type }
}

const show = (value: unknown): string => (value === undefined ? '(none)' : JSON.stringify(value))

function print(plans: Plan[]): void {
  for (const plan of plans) {
    console.log(`\n${plan.zone}`)
    for (const { phase, changes } of plan.phases) {
      if (changes.length === 0) {
        console.log(`  ${phase}: no changes`)
        continue
      }
      console.log(`  ${phase}:`)
      for (const change of changes) {
        if (change.kind === 'changed') {
          console.log(`    ~ ${change.ref}`)
          for (const f of change.fields) console.log(`        ${f.field}: ${show(f.live)} -> ${show(f.desired)}`)
        } else {
          const sign = change.kind === 'added' ? '+' : change.kind === 'removed' ? '-' : '↕'
          console.log(`    ${sign} ${change.ref}${change.kind === 'reordered' ? ' (order)' : ''}`)
        }
      }
    }
    if (plan.settings.length === 0) console.log('  settings: no changes')
    else {
      console.log('  settings:')
      for (const s of plan.settings) console.log(`    ${s.key}: ${show(s.live)} -> ${show(s.desired)}`)
    }
  }
}

const differs = (plans: Plan[]): boolean =>
  plans.some((p) => p.settings.length > 0 || p.phases.some((ph) => ph.changes.length > 0))

async function planAll(zones: [string, Zone][]): Promise<Plan[]> {
  const plans: Plan[] = []
  for (const [name, zone] of zones) plans.push(await planZone(name, zone))
  return plans
}

async function write(args: string[]): Promise<void> {
  const res = await cf(args)
  if (!res.ok) throw fail(args, res)
}

/** The `cf` arguments that set one setting of a zone. */
export function settingArgs(zone: string, key: string, value: unknown): string[] {
  if (key === 'smartTieredCache') {
    return ['cache', 'settings', 'smart-tiered-cache', 'edit', '--zone', zone, '--body', JSON.stringify({ value: value ? 'on' : 'off' })]
  }
  if (key === 'urlNormalization') return ['url-normalization', 'update', '--zone', zone, '--body', JSON.stringify(value)]
  return ['zones', 'settings', 'edit', key, '--zone', zone, '--body', JSON.stringify({ value })]
}

/** The command that sets a setting back to its live value; settings have no backup file. */
export function restoreSettingCommand(zone: string, key: string, live: unknown): string {
  const args = settingArgs(zone, key, live)
  return `cf ${args.slice(0, -2).join(' ')} --body '${args.at(-1)}'`
}

const FIREWALL = 'http_request_firewall_custom'

export type ApplyState = {
  /** Set right before the first write is attempted. */
  wrote: boolean
  /** The phases and settings this run tried to write. */
  phases: string[]
  settings: SettingChange[]
  /** The absolute path of the backup of each phase that had a live ruleset. */
  backups: Map<string, string>
}

export const newState = (): ApplyState => ({ wrote: false, phases: [], settings: [], backups: new Map() })

/** The setting with its live value read now: what a restore has to put back is what is there just before the write. */
export async function freshSetting(change: SettingChange, read: (key: string) => Promise<unknown>): Promise<SettingChange> {
  return { ...change, live: await read(change.key) }
}

function liveValue(zone: string, key: string): Promise<unknown> {
  if (key === 'smartTieredCache') return liveSmartTieredCache(zone)
  if (key === 'urlNormalization') return liveUrlNormalization(zone)
  return liveSetting(zone, key)
}

async function applyPlan(plan: Plan, state: ApplyState): Promise<void> {
  const zone = ZONES[plan.zone]!
  const differing = plan.phases.filter((p) => p.changes.length > 0)
  const ordered = orderPhases(differing.map((p) => p.phase))
  const body = (phase: string): string => JSON.stringify({ rules: zone.phases[phase] })

  // Nothing is written until every phase has passed validation.
  for (const phase of ordered) {
    console.log(`validating ${phase} on ${plan.zone}`)
    await write(['rulesets', 'entrypoint', 'replace', phase, '--zone', plan.zone, '--body', body(phase), '--validate-only'])
  }

  // The allowlist is only safe with URL normalization on, so that goes first,
  // then the phases, then the other settings.
  const urlNormalization = plan.settings.filter((x) => x.key === 'urlNormalization')
  const otherSettings = plan.settings.filter((x) => x.key !== 'urlNormalization')

  // The live value of a setting, and the live rules of a phase, are read right
  // before each write: the plan is older, and a dashboard edit in between would
  // otherwise be missing from the backup and from the restore command.
  const setting = async (planned: SettingChange): Promise<void> => {
    const x = await freshSetting(planned, (key) => liveValue(plan.zone, key))
    state.wrote = true
    state.settings.push(x)
    console.log(x.live === undefined ? `# ${x.key}: no live value known` : `to put ${x.key} back: ${restoreSettingCommand(plan.zone, x.key, x.live)}`)
    console.log(`setting ${x.key} on ${plan.zone}`)
    await write(settingArgs(plan.zone, x.key, x.desired))
  }

  for (const x of urlNormalization) await setting(x)

  for (const phase of ordered) {
    const live = await liveRuleset(plan.zone, phase)
    if (live === null) console.log(`${phase} has no live ruleset: nothing to back up`)
    else {
      const path = join(REPO, backupPath(plan.zone, phase, new Date()))
      await mkdir(join(path, '..'), { recursive: true })
      await Bun.write(path, `${JSON.stringify(live, null, 2)}\n`)
      state.backups.set(phase, path)
      console.log(`saved the live ${phase} to ${path}`)
    }
    state.wrote = true
    state.phases.push(phase)
    console.log(`replacing ${phase} on ${plan.zone}`)
    await write(['rulesets', 'entrypoint', 'replace', phase, '--zone', plan.zone, '--body', body(phase)])
  }

  for (const x of otherSettings) await setting(x)
}

/**
 * What to tell the user to run after a failed smoke test, each with its restore
 * command: the settings first (a 5xx on the home page points at one of them,
 * most likely ssl), then the firewall if this run wrote that phase, then every
 * other phase it wrote (from its backup, or empty when it had none). It starts
 * with the advice to look again.
 */
export function rollbackLines(zone: string, state: ApplyState, hasJq: boolean): string[] {
  // One slow answer can fail a round, so look again before restoring.
  const lines: string[] = [
    `one slow answer can fail a round: run \`bun run cf:smoke --zone ${zone}\` again before restoring anything`,
  ]
  const restore = (phase: string): string[] => restoreLines(zone, phase, state.backups.get(phase), hasJq).map((line) => `  ${line}`)
  if (state.settings.length > 0) {
    lines.push('settings (a 5xx on the home page points at one of these, most likely ssl):')
    for (const x of state.settings) {
      lines.push(
        x.live === undefined ? `  ${x.key}: no live value known` : `  ${x.key}: ${restoreSettingCommand(zone, x.key, x.live)}`,
      )
    }
  }
  if (state.phases.includes(FIREWALL)) lines.push('to put the firewall rules back:', ...restore(FIREWALL))
  else lines.push('this run did not write the firewall rules')
  for (const phase of state.phases.filter((candidate) => candidate !== FIREWALL)) {
    lines.push(
      state.backups.has(phase) ? `to put ${phase} back:` : `to put ${phase} back (it had no live ruleset, so this empties it):`,
      ...restore(phase),
    )
  }
  if (state.phases.length === 0 && state.settings.length === 0) lines.push('nothing was written yet')
  return lines
}

const clock: Clock = { sleep: (ms) => new Promise((resolve) => setTimeout(resolve, ms)), now: () => Date.now() }

// The home page of the zone, for the files it references. A failure to read it
// is a failed check, not a throw.
async function homePage(zone: string): Promise<{ html: string; problem: string | null }> {
  const url = `https://${zone}/`
  try {
    const res = await fetch(url, { redirect: 'manual', signal: AbortSignal.timeout(10_000) })
    if (res.status !== 200) return { html: '', problem: `${url}: got ${res.status}, expected 200` }
    return { html: await res.text(), problem: null }
  } catch (error) {
    return { html: '', problem: `${url}: ${error instanceof Error ? error.message : String(error)}` }
  }
}

/** Reads the home page, trying again `retries` times, `delayMs` apart, while it cannot be read. */
export async function homePageWithRetry(
  read: () => Promise<{ html: string; problem: string | null }>,
  clock: Clock,
  retries = 3,
  delayMs = 5_000,
): Promise<{ html: string; problem: string | null }> {
  let home = await read()
  for (let retry = 0; retry < retries && home.problem !== null; retry++) {
    await clock.sleep(delayMs)
    home = await read()
  }
  return home
}

/**
 * Keeps what a check came to, for the report. A canary keeps its last result:
 * it fails until the rules have spread, and passing later is what counts. An
 * allow check keeps any failure, even when a later round passes.
 */
export function record(plan: SmokePlan, results: Map<string, string | null>, check: Check, failure: string | null): void {
  const isCanary = plan.canary.some((candidate) => candidate.url === check.url)
  if (isCanary || results.get(check.url) === undefined || failure !== null) results.set(check.url, failure)
}

/**
 * The lines that tell how each check went, and how many passed. A check with no
 * result says it did not run, and a problem reading the home page counts as a
 * failed check.
 */
export function smokeReport(
  plan: SmokePlan,
  results: ReadonlyMap<string, string | null>,
  problems: readonly string[] = [],
): { lines: string[]; passed: number; total: number } {
  const checks = [...plan.canary, ...plan.allow]
  const lines = checks.map((check) => {
    const failure = results.get(check.url)
    if (failure === undefined) return `  not run  ${check.url}`
    return failure === null ? `  ok    ${statusesOf(check).join('/')} ${check.url}` : `  FAIL  ${failure}`
  })
  lines.push(...problems.map((problem) => `  FAIL  ${problem}`))
  const passed = checks.filter((check) => results.get(check.url) === null).length
  return { lines, passed, total: checks.length + problems.length }
}

/** `wrote` is whether this run wrote anything: only then are the canaries waited for and the allow checks repeated. */
async function smoke(zone: string, wrote: boolean): Promise<string[]> {
  const home = await homePageWithRetry(() => homePage(zone), clock)
  const { paths, problems, notes } = homeFindings(home, zone)
  for (const note of notes) console.log(`note: ${note}`)
  const plan = smokeChecks(zone, paths)

  if (wrote) {
    console.log(`waiting up to 120 s (wall clock) for the block rules of ${zone} to take effect`)
    console.log('this run wrote, so the allow checks also repeat every 10 s for 60 s')
  }
  const results = new Map<string, string | null>()
  const recording = async (check: Check): Promise<string | null> => {
    const failure = await runCheck(check)
    record(plan, results, check, failure)
    return failure
  }
  const failures = [...problems, ...(await runSmoke(plan, recording, clock, wrote, wrote ? 120_000 : 0))]
  const report = smokeReport(plan, results, problems)
  console.log(`smoke checks on ${zone}:`)
  for (const line of report.lines) console.log(line)
  console.log(`${report.passed}/${report.total} passed`)
  return failures
}

async function main(): Promise<number> {
  const parsed = parseArgs(process.argv.slice(2))
  if (!parsed.ok) {
    console.error(`${parsed.error}\n${USAGE}`)
    return 2
  }
  const { command, zone: only, yes } = parsed.args

  const zones = Object.entries(ZONES).filter(([name]) => only === undefined || name === only)
  if (zones.length === 0) {
    console.error(`unknown zone: ${only}. Known: ${Object.keys(ZONES).join(', ')}`)
    return 2
  }

  if (command === 'smoke') {
    const failures = await smoke(zones[0]![0], false)
    if (failures.length === 0) return 0
    console.error(`\nsmoke checks failed:\n${failures.map((f) => `  ${f}`).join('\n')}`)
    return 3
  }

  const plans = await planAll(zones)
  print(plans)
  if (!differs(plans)) {
    console.log('\nno changes')
    return 0
  }
  if (command === 'plan') return 1
  if (!yes) {
    console.log('\nre-run with --yes to apply')
    return 1
  }

  if (!(await allowlistMatchesBuild())) {
    console.error('the allowlist test failed or timed out: build the site (bun run build in packages/) and fix cloudflare/allowlist.ts first')
    return 2
  }

  const [name, zone] = zones[0]!
  const state = newState()
  let code = 0
  try {
    await applyPlan(plans[0]!, state)
    const after = await planAll([[name, zone]])
    if (differs(after)) {
      console.error('\nstill differs after apply:')
      print(after)
      code = 1
    }
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error))
    code = 2
  } finally {
    // Once something has been written, the zone is checked whatever went wrong.
    if (state.wrote) {
      let failures: string[]
      try {
        failures = await smoke(name, true)
      } catch (error) {
        failures = [error instanceof Error ? error.message : String(error)]
      }
      if (failures.length > 0) {
        console.error(`\nsmoke checks failed:\n${failures.map((f) => `  ${f}`).join('\n')}\n`)
        console.error(rollbackLines(name, state, Bun.which('jq') !== null).join('\n'))
        code = 3
      }
    }
  }
  if (code === 0) console.log('\napplied, no changes left')
  return code
}

if (import.meta.main) {
  try {
    process.exit(await main())
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error))
    process.exit(2)
  }
}

// ── Session bundles: open a saved session on another machine ──────────────────
// A bundle is one file (`<name>.orqsession`, JSON) holding a saved snapshot,
// its scrollback, and the Claude transcript of every claude pane — the
// `~/.claude/projects/<slug>/<conversationId>.jsonl` that `--resume` needs.
// Import writes those transcripts back under the folder each pane will run in
// on the new machine, then stores the snapshot locally like any other.
//
// Transcripts and scrollback hold whatever passed through the terminal, keys
// included, so everything text-like is run through redactSecrets() before it
// goes into the file, and the file is only ever written on an explicit click.
//
// Pure: no Tauri, no storage. The IPC side is lib/sessionTransfer.ts.

import type { SnapshotState } from './snapshots'

export const BUNDLE_FORMAT = 'orquesta-session-bundle'
export const BUNDLE_VERSION = 1
export const BUNDLE_EXTENSION = 'orqsession'
/** Mirrors transcripts::MAX_BUNDLE_BYTES on the Rust side. */
export const MAX_BUNDLE_BYTES = 80 * 1024 * 1024

export interface BundleTranscript {
  conversationId: string
  /** Folder claude ran in on the exporting machine (the transcript's own `cwd`). */
  cwd: string
  /** The redacted .jsonl. */
  content: string
}

export interface SessionBundle<S extends SnapshotState = SnapshotState> {
  format: typeof BUNDLE_FORMAT
  version: number
  exportedAt: number
  /** Home folder of the exporting machine — lets import map it to this one's. */
  home?: string
  snapshot: { name: string; createdAt: number; state: S }
  /** Pane id → serialized (redacted) buffer. */
  scrollback: Record<string, string>
  transcripts: BundleTranscript[]
  /** Secrets replaced while building the bundle. */
  redactions: number
}

// ── Redaction ─────────────────────────────────────────────────────────────────

interface Rule {
  kind: string
  re: RegExp
  /** Capture groups kept in front of / behind the secret (default none). */
  keep?: (m: string[]) => [string, string]
}

const keepPrefix = (m: string[]): [string, string] => [m[1], '']

// Order matters: specific formats first, so a key inside an assignment is
// labelled by what it is. A replaced value starts with `[`, which no rule's
// secret part matches, so nothing is redacted twice. The marker has no quote
// or backslash, so a redacted .jsonl line stays valid JSON.
const RULES: Rule[] = [
  { kind: 'private-key', re: /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]{0,20000}?-----END [A-Z0-9 ]*PRIVATE KEY-----/g },
  { kind: 'anthropic', re: /\bsk-ant-[A-Za-z0-9_-]{20,}/g },
  { kind: 'openai', re: /\bsk-(?:proj-|svcacct-)?[A-Za-z0-9_-]{20,}/g },
  { kind: 'github', re: /\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})/g },
  { kind: 'gitlab', re: /\bglpat-[A-Za-z0-9_-]{20,}/g },
  { kind: 'aws', re: /\b(?:AKIA|ASIA)[A-Z0-9]{16}\b/g },
  { kind: 'slack', re: /\bxox[abposr]-[A-Za-z0-9-]{10,}/g },
  { kind: 'stripe', re: /\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}/g },
  { kind: 'google', re: /\bAIza[0-9A-Za-z_-]{35}/g },
  { kind: 'npm', re: /\bnpm_[A-Za-z0-9]{36}/g },
  { kind: 'orquesta', re: /\b(?:oat|oclt|oak|ott|omt)_[A-Za-z0-9_-]{16,}/g },
  { kind: 'jwt', re: /\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}/g },
  { kind: 'bearer', re: /(\bBearer\s+)[A-Za-z0-9._~+/=-]{16,}/g, keep: keepPrefix },
  {
    kind: 'url-password',
    re: /(\b[a-z][a-z0-9+.-]*:\/\/[^\s:/@"'\\]+:)[^\s@/"'\\]{3,}(@)/gi,
    keep: (m) => [m[1], m[2]],
  },
  {
    // SOME_API_KEY=value / DB_PASSWORD: "value" (env files, shell exports).
    kind: 'assignment',
    re: /(\b[A-Z0-9_]*(?:SECRET|TOKEN|PASSWORD|PASSWD|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|CREDENTIALS?)[A-Z0-9_]*\s*[=:]\s*(?:\\?["'])?)[^\s"'\\,;[]{6,}/g,
    keep: keepPrefix,
  },
  {
    // "password": "value", api_key='value' — including JSON escaped inside a
    // .jsonl string (\"password\":\"value\").
    kind: 'field',
    re: /((?:\\?["'])?\b(?:password|passwd|secret|client_?secret|api_?key|apikey|access_?token|refresh_?token|auth_?token|private_?key)(?:\\?["'])?\s*[:=]\s*\\?["'])[^"'\\\s[]{6,}/gi,
    keep: keepPrefix,
  },
]

/** Replace anything that looks like a credential with `[REDACTED:<kind>]`. */
export function redactSecrets(text: string): { text: string; count: number } {
  let count = 0
  let out = text
  for (const rule of RULES) {
    out = out.replace(rule.re, (...args) => {
      const m = args.slice(0, -2).filter((x) => typeof x === 'string' || x === undefined) as string[]
      count++
      const [pre, post] = rule.keep ? rule.keep(m.map((x) => x ?? '')) : ['', '']
      return `${pre}[REDACTED:${rule.kind}]${post}`
    })
  }
  return { text: out, count }
}

// ── Paths ─────────────────────────────────────────────────────────────────────

function sepOf(path: string): '/' | '\\' {
  return path.includes('\\') && !path.includes('/') ? '\\' : '/'
}

/**
 * Where a folder from the exporting machine most likely lives here: anything
 * under the old home moves under this home (separators converted), anything
 * else keeps its path.
 */
export function defaultCwdTarget(from: string, exportHome: string | undefined, localHome: string | undefined): string {
  if (!exportHome || !localHome) return from
  const oldSep = sepOf(exportHome)
  const home = exportHome.replace(/[\\/]+$/, '')
  if (from !== home && !from.startsWith(home + oldSep)) return from
  const rest = from.slice(home.length).split(/[\\/]+/).filter(Boolean)
  const newSep = sepOf(localHome)
  const base = localHome.replace(/[\\/]+$/, '')
  return rest.length ? base + newSep + rest.join(newSep) : base
}

/**
 * Point a transcript at its new folder: every `"cwd"` equal to `from`, or
 * inside it, is rewritten to `to`. Other mentions of the old path (tool
 * output, file names in messages) are history and stay as they were.
 */
export function rewriteTranscriptCwd(jsonl: string, from: string, to: string): string {
  if (!from || from === to) return jsonl
  const esc = (s: string) => JSON.stringify(s).slice(1, -1)
  const oldEsc = esc(from)
  const newEsc = esc(to)
  const reEsc = oldEsc.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  // A sub-folder continues with an (escaped) separator; anything else ends the value.
  const re = new RegExp(`("cwd"\\s*:\\s*")${reEsc}(?=")|("cwd"\\s*:\\s*")${reEsc}((?:/|\\\\\\\\)[^"]*")`, 'g')
  const newSep = sepOf(to) === '\\' ? '\\\\' : '/'
  return jsonl.replace(re, (_m, p1, p2, tail) => {
    if (p1 !== undefined) return p1 + newEsc
    const rest = (tail as string).replace(/^(?:\/|\\\\)/, '').replace(/\/|\\\\/g, newSep)
    return p2 + newEsc + newSep + rest
  })
}

// ── Bundle ────────────────────────────────────────────────────────────────────

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

interface CellLike {
  id: string
  cliType?: string
  cwd?: string
  resumeId?: string
  worktree?: unknown
}

/** The claude panes whose conversation a bundle should carry. */
export function claudeConversations(state: SnapshotState): Array<{ cellId: string; conversationId: string; cwd?: string }> {
  const seen = new Set<string>()
  const out: Array<{ cellId: string; conversationId: string; cwd?: string }> = []
  for (const c of state.cells as CellLike[]) {
    if (c.cliType !== 'claude' || !c.resumeId || !UUID_RE.test(c.resumeId) || seen.has(c.resumeId)) continue
    seen.add(c.resumeId)
    out.push({ cellId: c.id, conversationId: c.resumeId, cwd: c.cwd })
  }
  return out
}

export function buildBundle<S extends SnapshotState>(input: {
  name: string
  createdAt: number
  state: S
  scrollback: Record<string, string>
  transcripts: BundleTranscript[]
  home?: string
  now?: number
}): { bundle: SessionBundle<S>; json: string } {
  let redactions = 0
  const scrollback: Record<string, string> = {}
  for (const [id, text] of Object.entries(input.scrollback)) {
    if (!text) continue
    const r = redactSecrets(text)
    redactions += r.count
    scrollback[id] = r.text
  }
  const transcripts = input.transcripts.map((t) => {
    const r = redactSecrets(t.content)
    redactions += r.count
    return { ...t, content: r.text }
  })
  const bundle: SessionBundle<S> = {
    format: BUNDLE_FORMAT,
    version: BUNDLE_VERSION,
    exportedAt: input.now ?? Date.now(),
    home: input.home,
    snapshot: { name: input.name, createdAt: input.createdAt, state: input.state },
    scrollback,
    transcripts,
    redactions,
  }
  const json = JSON.stringify(bundle)
  if (new TextEncoder().encode(json).length > MAX_BUNDLE_BYTES) {
    throw new Error(`Bundle is larger than ${MAX_BUNDLE_BYTES / 1024 / 1024} MB`)
  }
  return { bundle, json }
}

/** Parse and validate a bundle file. Throws with a user-facing message. */
export function parseBundle(text: string): SessionBundle {
  let v: unknown
  try { v = JSON.parse(text) } catch { throw new Error('Not a session file (invalid JSON)') }
  const b = v as Partial<SessionBundle> | null
  if (!b || typeof b !== 'object' || b.format !== BUNDLE_FORMAT) throw new Error('Not an Orquesta session file')
  if (typeof b.version !== 'number' || b.version > BUNDLE_VERSION) {
    throw new Error('This session file needs a newer Orquesta Terminal')
  }
  const snap = b.snapshot
  if (!snap || typeof snap.name !== 'string' || !snap.state || !Array.isArray(snap.state.cells)) {
    throw new Error('Session file has no panes')
  }
  const cells = snap.state.cells.filter((c) => c && typeof (c as { id?: unknown }).id === 'string')
  const scrollback: Record<string, string> = {}
  if (b.scrollback && typeof b.scrollback === 'object') {
    for (const [k, t] of Object.entries(b.scrollback)) if (typeof t === 'string') scrollback[k] = t
  }
  const transcripts = (Array.isArray(b.transcripts) ? b.transcripts : []).filter(
    (t): t is BundleTranscript =>
      !!t && typeof t.conversationId === 'string' && UUID_RE.test(t.conversationId)
      && typeof t.cwd === 'string' && typeof t.content === 'string',
  )
  return {
    format: BUNDLE_FORMAT,
    version: b.version,
    exportedAt: typeof b.exportedAt === 'number' ? b.exportedAt : 0,
    home: typeof b.home === 'string' ? b.home : undefined,
    snapshot: {
      name: snap.name,
      createdAt: typeof snap.createdAt === 'number' ? snap.createdAt : 0,
      state: { ...snap.state, cells },
    },
    scrollback,
    transcripts,
    redactions: typeof b.redactions === 'number' ? b.redactions : 0,
  }
}

/** Every folder the bundle refers to (panes and transcripts), sorted. */
export function bundleFolders(bundle: SessionBundle): string[] {
  const set = new Set<string>()
  for (const c of bundle.snapshot.state.cells as CellLike[]) if (c.cwd) set.add(c.cwd)
  for (const t of bundle.transcripts) set.add(t.cwd)
  return [...set].sort()
}

/**
 * Apply the user's folder map. Panes move to their new folder (a worktree
 * link is dropped when its folder moved: that checkout does not exist here);
 * each transcript gets the folder its pane will run in, and its `cwd` lines
 * rewritten to match. `target` undefined = the home folder.
 */
export function applyFolderMap<S extends SnapshotState>(
  bundle: SessionBundle<S>,
  map: Record<string, string>,
): { state: S; transcripts: Array<{ conversationId: string; target?: string; content: string }> } {
  const move = (p: string) => (map[p] && map[p].trim() ? map[p].trim() : p)
  const cells = (bundle.snapshot.state.cells as CellLike[]).map((c) => {
    if (!c.cwd) return c
    const cwd = move(c.cwd)
    return cwd === c.cwd ? c : { ...c, cwd, worktree: undefined }
  })
  const paneCwd = new Map<string, string | undefined>()
  for (const c of cells) if (c.cliType === 'claude' && c.resumeId) paneCwd.set(c.resumeId, c.cwd)
  const transcripts = bundle.transcripts.map((t) => {
    // Resume looks in the folder of the pane's cwd; without a pane, the
    // transcript's own (mapped) folder.
    const target = paneCwd.has(t.conversationId) ? paneCwd.get(t.conversationId) : move(t.cwd)
    const to = target ?? move(t.cwd)
    return { conversationId: t.conversationId, target, content: rewriteTranscriptCwd(t.content, t.cwd, to) }
  })
  return { state: { ...bundle.snapshot.state, cells } as S, transcripts }
}

/** `My session` → `my-session.orqsession`. */
export function bundleFileName(name: string): string {
  const base = name.trim().toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60)
  return `${base || 'session'}.${BUNDLE_EXTENSION}`
}

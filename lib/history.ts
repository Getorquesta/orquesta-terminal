// ── Session history: what the list shows, and which sessions look unfinished ──
// Pure: no Tauri, no storage. The index itself is built by
// src-tauri/src/history.rs; nothing here calls a model.

export interface HistorySession {
  /** `<cli>:<id>` */
  key: string
  cli: string
  id: string
  cwd: string
  /** Repository root of `cwd`. */
  project: string
  title: string
  firstPrompt: string
  lastPrompt: string
  lastAnswer: string
  recap: string
  recapAt: number
  startedAt: number
  lastActivity: number
  automated: boolean
  prUrl: string
  /** False once the CLI deleted the session and no copy was kept. */
  available: boolean
  mark: 'pending' | 'done' | null
  markAt: number
  summary: string
  summaryAt: number
  /** Set on sessions synced from another computer. */
  device?: string
  /** Next step computed on that computer. */
  syncedNext?: string | null
}

export type HistoryStatus = 'pending' | 'done' | 'none'

// ── Recap ─────────────────────────────────────────────────────────────────────

/** The newest summary of the session; `stale` when work went on after it. */
export function bestRecap(s: HistorySession): { text: string; stale: boolean } | null {
  const own = s.summary && s.summaryAt >= s.recapAt
  const text = own ? s.summary : s.recap
  if (!text) return null
  return { text, stale: s.lastActivity > (own ? s.summaryAt : s.recapAt) }
}

const NEXT_STEP =
  /\b(?:lo (?:siguiente|pr[oó]ximo|que sigue)|s[oó]lo (?:te )?queda|(?:el )?(?:siguiente|pr[oó]ximo) paso|sigue pendiente|pendientes?|falta(?:n|r[ií]a)?|quedan?(?: por|:)|ahora te toca|te toca|next(?: steps?)?(?: is|:|,)|remaining|still (?:need|have)s? to|left to do|waiting (?:for|on) you|your turn)\b|\bnext(?: steps?)?:|^(?:next|ahora),?\s|^siguiente:/i
const NOTHING_LEFT =
  /\b(?:no (?:queda|falta|hay)n? (?:nada|pendientes?|ning[uú]n)|nada (?:m[aá]s )?(?:pendiente|por hacer)|sin pendientes|nothing (?:is |else )?(?:left|pending|remaining|remains)|no (?:pending|remaining|next) (?:work|steps?|tasks?|items?)|all done)\b/i
/** "Next: close this session" is a finished session. */
const ONLY_CLOSING = /\b(?:cerrar (?:esta|la) sesi[oó]n|clos(?:e|ing) (?:this|the) session)\b/i

const sentences = (text: string) =>
  text.split(/(?<=[.!?])\s+|;\s+|\n+/).map((s) => s.trim()).filter(Boolean)

/** The sentence of a recap that says what is left, if there is one. */
export function nextStep(text: string): string | null {
  const found = sentences(text).filter((s) => NEXT_STEP.test(s)).pop()
  if (!found || NOTHING_LEFT.test(found) || ONLY_CLOSING.test(found)) return null
  return found.charAt(0).toUpperCase() + found.slice(1)
}

/** The question a session was left on, when the agent spoke last. */
export function openQuestion(s: HistorySession): string | null {
  return lastQuestion(s.lastAnswer)
}

function lastQuestion(text: string): string | null {
  const last = sentences(text).pop()?.replace(/[*_`]+$/, '')
  return last?.endsWith('?') ? last.replace(/^[-*>\s]+/, '') : null
}

/** What is left to do, read from the recap or the last answer. */
export function suggestedNext(s: HistorySession): string | null {
  if (s.syncedNext !== undefined) return s.syncedNext
  const recap = bestRecap(s)
  if (recap && !recap.stale) return nextStep(recap.text) ?? lastQuestion(recap.text)
  return openQuestion(s)
}

/** Suggestions fade: a question from two months ago is not a to-do list. */
const SUGGEST_FOR_MS = 30 * 24 * 60 * 60 * 1000

export function statusOf(s: HistorySession, now = Date.now()): HistoryStatus {
  if (s.mark === 'pending') return 'pending'
  // "Done" covers the session as it was: working on it again reopens the case.
  if (s.mark === 'done' && s.markAt >= s.lastActivity) return 'done'
  if (s.automated || now - s.lastActivity > SUGGEST_FOR_MS) return 'none'
  return suggestedNext(s) ? 'pending' : 'none'
}

// ── Lists ─────────────────────────────────────────────────────────────────────

export interface HistoryFilter {
  project: string | null
  pendingOnly: boolean
  automated: boolean
  query: string
}

const fold = (text: string) => text.normalize('NFD').replace(/[̀-ͯ]/g, '').toLowerCase()

export function filterSessions(all: HistorySession[], f: HistoryFilter, now = Date.now()): HistorySession[] {
  const words = fold(f.query).split(/\s+/).filter(Boolean)
  return all.filter((s) => {
    if (!f.automated && s.automated) return false
    if (f.project !== null && s.project !== f.project) return false
    if (f.pendingOnly && statusOf(s, now) !== 'pending') return false
    if (!words.length) return true
    const text = fold([
      s.title, s.recap, s.summary, s.firstPrompt, s.lastPrompt, s.lastAnswer, s.cwd, s.cli, s.device ?? '',
    ].join('\n'))
    return words.every((w) => text.includes(w))
  })
}

export interface DayGroup { label: string; sessions: HistorySession[] }

/** Today / Yesterday / This week / Earlier, by local calendar day. */
export function groupByDay(sessions: HistorySession[], now = Date.now()): DayGroup[] {
  // Via setDate, so a daylight-saving change does not shift a day.
  const startOf = (daysAgo: number) => {
    const d = new Date(now)
    d.setHours(0, 0, 0, 0)
    d.setDate(d.getDate() - daysAgo)
    return d.getTime()
  }
  const buckets: Array<[string, number]> = [
    ['Today', startOf(0)], ['Yesterday', startOf(1)], ['Last 7 days', startOf(6)], ['Earlier', -Infinity],
  ]
  const groups = buckets.map(([label]): DayGroup => ({ label, sessions: [] }))
  for (const s of [...sessions].sort((a, b) => b.lastActivity - a.lastActivity)) {
    groups[buckets.findIndex(([, from]) => s.lastActivity >= from)].sessions.push(s)
  }
  return groups.filter((g) => g.sessions.length)
}

export interface HistoryProject { path: string; name: string; count: number; pending: number; lastActivity: number }

export function projectName(path: string): string {
  return path.split(/[/\\]/).filter(Boolean).pop() || path || 'No folder'
}

/** Projects by latest activity. Two folders with one name get their parent. */
export function listProjects(sessions: HistorySession[], now = Date.now()): HistoryProject[] {
  const byPath = new Map<string, HistoryProject>()
  for (const s of sessions) {
    const p = byPath.get(s.project)
      ?? { path: s.project, name: projectName(s.project), count: 0, pending: 0, lastActivity: 0 }
    p.count++
    if (statusOf(s, now) === 'pending') p.pending++
    p.lastActivity = Math.max(p.lastActivity, s.lastActivity)
    byPath.set(s.project, p)
  }
  const list = [...byPath.values()]
  const names = new Map<string, number>()
  for (const p of list) names.set(p.name, (names.get(p.name) ?? 0) + 1)
  for (const p of list) {
    if (names.get(p.name)! > 1) p.name = p.path.split(/[/\\]/).filter(Boolean).slice(-2).join('/') || p.name
  }
  return list.sort((a, b) => b.lastActivity - a.lastActivity)
}

/** orquesta-cli can only continue its latest conversation, not one by id. */
export function canResume(s: HistorySession): boolean {
  return !s.device && s.available && s.cli !== 'orquesta'
}

/** Markdown without its bold, code and heading marks, for a plain-text card. */
export function plainText(markdown: string): string {
  return markdown.replace(/\*\*(.+?)\*\*/g, '$1').replace(/`([^`\n]+)`/g, '$1').replace(/^#{1,6} /gm, '')
}

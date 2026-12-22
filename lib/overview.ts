/**
 * The overview: every open session sorted by who has to move next. Pure, so
 * the title bar badge, the status bar and the overview itself always agree.
 */
import type { QueueEntry } from './agentQueue'

export interface OverviewPane {
  id: string
  name: string
  cliType: string
  status: 'running' | 'idle'
  queue?: QueueEntry
}

export interface Overview<P extends OverviewPane> {
  /** Asking you something, then finished and not looked at yet. */
  needsYou: P[]
  working: P[]
  quiet: P[]
}

export function buildOverview<P extends OverviewPane>(panes: P[]): Overview<P> {
  const out: Overview<P> = { needsYou: [], working: [], quiet: [] }
  for (const p of panes) {
    const state = p.queue?.state
    if (state === 'blocked' || state === 'done') out.needsYou.push(p)
    else if (state === 'working') out.working.push(p)
    else out.quiet.push(p)
  }
  const since = (p: P) => p.queue?.since ?? 0
  const rank = (p: P) => (p.queue?.state === 'blocked' ? 0 : 1)
  // Whoever has waited longest goes first; the newest turn leads the working ones.
  out.needsYou.sort((a, b) => rank(a) - rank(b) || since(a) - since(b))
  out.working.sort((a, b) => since(b) - since(a))
  return out
}

/** The end of a pane's screen, without the blank rows below the prompt. */
export function screenTail(tail: string, lines = 16): string {
  return tail.replace(/\s+$/, '').split('\n').slice(-lines).map((l) => l.trimEnd()).join('\n')
}

/** Same entry, for deciding whether the host page has to re-render. */
export function sameQueue(a: QueueEntry | undefined, b: QueueEntry | undefined): boolean {
  return a === b || (a?.state === b?.state && a?.since === b?.since && a?.note === b?.note)
}

export function ago(since: number, now: number): string {
  const m = Math.floor(Math.max(0, now - since) / 60_000)
  if (m < 1) return 'just now'
  if (m < 60) return `${m} min`
  const h = Math.floor(m / 60)
  return h < 24 ? `${h} h` : `${Math.floor(h / 24)} d`
}

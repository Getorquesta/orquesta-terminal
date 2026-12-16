// ── Session history on the user's other computers ─────────────────────────────
// Opt-in. Only a card's worth of text leaves the machine (title, recap, next
// step, folder), with known secret formats redacted first. Prompts, answers and
// transcripts never do. The server returns a user's rows to that user only.

import { bestRecap, statusOf, suggestedNext, type HistorySession } from './history'
import { redactSecrets } from './sessionBundle'

/** Newest sessions kept in the cloud per computer. */
export const MAX_SYNCED = 300
/** Rows per request; mirrored by the server. */
export const SYNC_BATCH = 100

export interface SyncRow {
  key: string
  cli: string
  project: string
  cwd: string
  title: string
  recap: string
  next_step: string | null
  status: 'pending' | 'done' | 'none'
  started_at: number
  last_activity: number
}

export interface RemoteRow extends SyncRow { device_id: string; device_name: string }

const clean = (text: string, max: number) => redactSecrets(text).text.slice(0, max)

export function toSyncRows(sessions: HistorySession[], now = Date.now()): SyncRow[] {
  return sessions
    .filter((s) => !s.automated && !s.device)
    .sort((a, b) => b.lastActivity - a.lastActivity)
    .slice(0, MAX_SYNCED)
    .map((s) => {
      const next = suggestedNext(s)
      return {
        key: s.key,
        cli: s.cli,
        project: s.project,
        cwd: s.cwd,
        title: clean(s.title, 200),
        recap: clean(bestRecap(s)?.text ?? '', 1500),
        next_step: next && clean(next, 500),
        status: statusOf(s, now),
        started_at: s.startedAt,
        last_activity: s.lastActivity,
      }
    })
}

/** Rows that differ from what `sent` says the server already has. */
export function changedRows(rows: SyncRow[], sent: Map<string, string>): SyncRow[] {
  return rows.filter((r) => sent.get(r.key) !== JSON.stringify(r))
}

export function fromRemoteRow(r: RemoteRow): HistorySession {
  return {
    key: `${r.device_id}/${r.key}`,
    cli: r.cli,
    id: '',
    cwd: r.cwd,
    project: r.project,
    title: r.title,
    firstPrompt: '', lastPrompt: '', lastAnswer: '',
    recap: r.recap,
    recapAt: r.last_activity,
    startedAt: r.started_at,
    lastActivity: r.last_activity,
    automated: false,
    prUrl: '',
    available: false,
    mark: r.status === 'none' ? null : r.status,
    markAt: r.last_activity,
    summary: '', summaryAt: 0,
    device: r.device_name || 'Another computer',
    syncedNext: r.next_step,
  }
}

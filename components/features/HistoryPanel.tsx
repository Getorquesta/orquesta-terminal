'use client'

/**
 * History — every AI CLI session on this machine, by project and day, with what
 * it was for, where it ended and what is left, and a button to pick it up again.
 *
 * Reads the index kept by src-tauri/src/history.rs. No model runs unless the
 * user clicks Summarize.
 */

import { useDeferredValue, useEffect, useMemo, useState } from 'react'
import {
  AlertCircle, ArrowRight, Check, ChevronDown, CircleDot, Cloud, Folder, GitPullRequest, History, Loader2, RefreshCw,
  RotateCcw, Search, Sparkles, X,
} from 'lucide-react'
import {
  bestRecap, canResume, filterSessions, groupByDay, listProjects, plainText, projectName, statusOf, suggestedNext,
  type HistorySession,
} from '@/lib/history'
import type { SessionHistory } from '@/hooks/useSessionHistory'

const CLI_LABEL: Record<string, string> = {
  claude: 'Claude', codex: 'Codex', gemini: 'Gemini', kimi: 'Kimi', opencode: 'OpenCode', orquesta: 'Orquesta',
}
/** Cards rendered before "Show more". */
const PAGE = 60

function when(ts: number): string {
  const d = new Date(ts)
  const time = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  if (d.toDateString() === new Date().toDateString()) return time
  return `${d.toLocaleDateString([], { weekday: 'short', day: 'numeric', month: 'short' })}, ${time}`
}

export default function HistoryPanel({
  history, openPanes, onReopen, onFocusPane, onClose,
}: {
  history: SessionHistory
  /** Session key → id of the pane already running it. */
  openPanes: Map<string, string>
  onReopen: (s: HistorySession) => void
  onFocusPane: (paneId: string) => void
  onClose: () => void
}) {
  const { sessions, loaded, loading, error, refresh, sync } = history
  const [project, setProject] = useState<string | null>(null)
  const [pendingOnly, setPendingOnly] = useState(false)
  const [automated, setAutomated] = useState(false)
  const [query, setQuery] = useState('')
  const search = useDeferredValue(query)
  const [shown, setShown] = useState(PAGE)

  useEffect(() => { refresh() }, [refresh])
  useEffect(() => { setShown(PAGE) }, [project, pendingOnly, automated, search])
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  const visible = useMemo(() => sessions.filter((s) => automated || !s.automated), [sessions, automated])
  const projects = useMemo(() => listProjects(visible), [visible])
  const pendingCount = useMemo(() => projects.reduce((n, p) => n + p.pending, 0), [projects])
  const matches = useMemo(
    () => filterSessions(sessions, { project, pendingOnly, automated, query: search })
      .sort((a, b) => b.lastActivity - a.lastActivity),
    [sessions, project, pendingOnly, automated, search],
  )
  const groups = useMemo(() => groupByDay(matches.slice(0, shown)), [matches, shown])
  const hiddenAutomated = useMemo(() => sessions.filter((s) => s.automated).length, [sessions])

  const railItem = (active: boolean) =>
    `flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs transition-colors ${
      active ? 'bg-white/10 text-white' : 'text-zinc-400 hover:bg-white/5 hover:text-zinc-200'}`

  return (
    <div data-testid="history-panel" className="flex h-full flex-col">
      <header className="flex items-center gap-3 border-b border-white/10 px-4 py-2.5">
        <History className="h-4 w-4 text-amber-300" />
        <h2 className="text-sm font-medium text-white">History</h2>
        <div className="relative ml-2 max-w-md flex-1">
          <Search className="pointer-events-none absolute left-2 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
          <input
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search titles, recaps, prompts…"
            aria-label="Search sessions"
            className="w-full rounded-lg border border-white/10 bg-white/5 py-1.5 pl-7 pr-2 text-xs text-zinc-200 outline-none placeholder:text-zinc-500 focus:border-white/25"
          />
        </div>
        <div className="ml-auto flex items-center gap-1">
          <button
            onClick={() => refresh()}
            disabled={loading}
            title="Refresh"
            className="rounded-md p-1.5 text-zinc-400 hover:bg-white/10 hover:text-white"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
          </button>
          <button onClick={onClose} title="Close (Esc)" className="rounded-md p-1.5 text-zinc-400 hover:bg-white/10 hover:text-white">
            <X className="h-4 w-4" />
          </button>
        </div>
      </header>

      <div className="flex min-h-0 flex-1">
        <nav aria-label="Projects" className="flex w-56 shrink-0 flex-col border-r border-white/10">
          <div className="min-h-0 flex-1 space-y-0.5 overflow-y-auto p-2">
            <button onClick={() => { setProject(null); setPendingOnly(false) }} className={railItem(project === null && !pendingOnly)}>
              <History className="h-3.5 w-3.5 shrink-0" />
              <span className="flex-1">All sessions</span>
              <span className="tabular-nums text-zinc-500">{visible.length}</span>
            </button>
            <button
              data-testid="history-pending"
              onClick={() => { setProject(null); setPendingOnly(true) }}
              className={railItem(project === null && pendingOnly)}
            >
              <CircleDot className="h-3.5 w-3.5 shrink-0 text-amber-300" />
              <span className="flex-1">Pending</span>
              <span className="tabular-nums text-amber-300">{pendingCount}</span>
            </button>
            <p className="px-2 pb-1 pt-3 text-[11px] text-zinc-500">Projects</p>
            {projects.map((p) => (
              <button key={p.path} title={p.path} onClick={() => { setProject(p.path); setPendingOnly(false) }} className={railItem(project === p.path)}>
                <Folder className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                <span className="min-w-0 flex-1 truncate">{p.name}</span>
                {p.pending > 0 && <span className="h-1.5 w-1.5 rounded-full bg-amber-400" title={`${p.pending} pending`} />}
                <span className="tabular-nums text-zinc-500">{p.count}</span>
              </button>
            ))}
          </div>
          <div className="space-y-2 border-t border-white/10 p-3 text-[11px] text-zinc-400">
            <label className="flex cursor-pointer items-center gap-2" title="Runs started by scripts, agents or in temporary folders">
              <input type="checkbox" checked={automated} onChange={(e) => setAutomated(e.target.checked)} className="accent-amber-400" />
              Show automated ({hiddenAutomated})
            </label>
            {sync.available && (
              <label
                className="flex cursor-pointer items-center gap-2"
                title="Uploads titles, recaps, next steps and folder names to your Orquesta account so you can see them from your other computers. Prompts and transcripts stay here. Turning it off deletes the uploaded copy."
              >
                <input type="checkbox" checked={sync.on} onChange={(e) => sync.set(e.target.checked)} className="accent-amber-400" />
                <Cloud className="h-3 w-3" /> Sync recaps to cloud
              </label>
            )}
            {sync.error && <p role="alert" className="text-red-300">Cloud sync: {sync.error}</p>}
          </div>
        </nav>

        <div className="min-w-0 flex-1 overflow-y-auto px-5 py-4">
          {error && (
            <p role="alert" className="mb-3 flex items-center gap-2 text-xs text-red-300">
              <AlertCircle className="h-3.5 w-3.5" /> {error}
            </p>
          )}
          {!loaded && !error && (
            <p className="flex items-center gap-2 text-xs text-zinc-400">
              <Loader2 className="h-3.5 w-3.5 animate-spin" /> Reading your sessions. The first time can take a minute.
            </p>
          )}
          {loaded && !matches.length && (
            <p className="text-xs text-zinc-400">
              {search ? 'No session matches that search.' : pendingOnly ? 'Nothing pending.' : 'No sessions yet.'}
            </p>
          )}
          {groups.map((g) => (
            <section key={g.label} className="mb-6 max-w-4xl">
              <h3 className="mb-2 text-xs font-medium text-zinc-400">{g.label}</h3>
              <ul className="space-y-2">
                {g.sessions.map((s) => (
                  <SessionCard
                    key={s.key}
                    session={s}
                    history={history}
                    paneId={openPanes.get(s.key)}
                    showProject={project === null}
                    onReopen={onReopen}
                    onFocusPane={onFocusPane}
                  />
                ))}
              </ul>
            </section>
          ))}
          {matches.length > shown && (
            <button onClick={() => setShown((n) => n + PAGE)} className="rounded-lg border border-white/10 px-3 py-1.5 text-xs text-zinc-300 hover:bg-white/10">
              Show more ({matches.length - shown})
            </button>
          )}
        </div>
      </div>
    </div>
  )
}

function SessionCard({
  session: s, history, paneId, showProject, onReopen, onFocusPane,
}: {
  session: HistorySession
  history: SessionHistory
  paneId?: string
  showProject: boolean
  onReopen: (s: HistorySession) => void
  onFocusPane: (paneId: string) => void
}) {
  const [busy, setBusy] = useState<'reopen' | 'summarize' | 'mark' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [expanded, setExpanded] = useState(false)
  const status = statusOf(s)
  const recap = bestRecap(s)
  const current = recap && !recap.stale
  const next = suggestedNext(s)

  const run = async (kind: NonNullable<typeof busy>, fn: () => Promise<unknown>) => {
    setBusy(kind)
    setError(null)
    try { await fn() } catch (e) { setError(e instanceof Error ? e.message : String(e)) } finally { setBusy(null) }
  }

  const action = 'flex items-center gap-1.5 rounded-md border border-white/10 px-2 py-1 text-[11px] text-zinc-300 transition-colors hover:bg-white/10 hover:text-white disabled:opacity-50'

  return (
    <li data-testid="history-card" className="rounded-lg border border-white/10 bg-white/[0.03] p-3">
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h4 className="truncate text-sm text-zinc-100" title={s.title}>{s.title}</h4>
            {paneId && <span className="shrink-0 rounded bg-emerald-500/15 px-1.5 py-0.5 text-[10px] text-emerald-300">Open</span>}
            {status === 'pending' && <span className="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] text-amber-300">Pending</span>}
            {status === 'done' && <span className="shrink-0 rounded bg-white/10 px-1.5 py-0.5 text-[10px] text-zinc-400">Done</span>}
          </div>
          <p className="mt-0.5 truncate text-[11px] text-zinc-500" title={s.cwd}>
            {when(s.lastActivity)} · {CLI_LABEL[s.cli] ?? s.cli}
            {showProject && ` · ${projectName(s.project)}`}
            {s.device && ` · on ${s.device}`}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {!s.device && (
            <button
              disabled={busy !== null}
              onClick={() => run('mark', () => history.mark(s.key, status === 'pending' ? 'done' : 'pending'))}
              className={action}
            >
              {status === 'pending' ? <><Check className="h-3 w-3" /> Mark done</> : <><CircleDot className="h-3 w-3" /> Mark pending</>}
            </button>
          )}
          {paneId ? (
            <button onClick={() => onFocusPane(paneId)} className={action}><ArrowRight className="h-3 w-3" /> Go to pane</button>
          ) : canResume(s) && (
            <button
              disabled={busy !== null}
              onClick={() => run('reopen', async () => { await history.prepare(s.key); onReopen(s) })}
              className="flex items-center gap-1.5 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2 py-1 text-[11px] text-emerald-300 transition-colors hover:bg-emerald-500/20 disabled:opacity-50"
            >
              {busy === 'reopen' ? <Loader2 className="h-3 w-3 animate-spin" /> : <RotateCcw className="h-3 w-3" />} Reopen
            </button>
          )}
        </div>
      </div>

      {current ? (
        <p className="mt-2 whitespace-pre-line text-xs leading-relaxed text-zinc-300">{recap.text}</p>
      ) : !s.device && (
        <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-2 gap-y-1 text-xs leading-relaxed">
          <dt className="text-zinc-500">You</dt><dd className="line-clamp-2 text-zinc-300">{s.lastPrompt}</dd>
          {s.lastAnswer && <><dt className="text-zinc-500">Agent</dt><dd className="line-clamp-3 text-zinc-300">{plainText(s.lastAnswer)}</dd></>}
        </dl>
      )}
      {status === 'pending' && next && (
        <p className="mt-2 flex gap-1.5 text-xs text-amber-200">
          <ArrowRight className="mt-0.5 h-3 w-3 shrink-0" /> <span>{next}</span>
        </p>
      )}

      {expanded && (
        <dl className="mt-2 space-y-2 border-t border-white/10 pt-2 text-xs leading-relaxed">
          <div><dt className="text-zinc-500">First request</dt><dd className="whitespace-pre-line break-words text-zinc-300">{s.firstPrompt}</dd></div>
          {recap?.stale && <div><dt className="text-zinc-500">Earlier recap</dt><dd className="text-zinc-300">{recap.text}</dd></div>}
          <div><dt className="text-zinc-500">Last request</dt><dd className="whitespace-pre-line break-words text-zinc-300">{s.lastPrompt}</dd></div>
          {s.lastAnswer && <div><dt className="text-zinc-500">Last answer</dt><dd className="whitespace-pre-line break-words text-zinc-300">{plainText(s.lastAnswer)}</dd></div>}
          <div><dt className="text-zinc-500">Folder</dt><dd className="break-all font-mono text-[11px] text-zinc-400">{s.cwd}</dd></div>
        </dl>
      )}

      {!s.device && (
        <div className="mt-2 flex flex-wrap items-center gap-3 text-[11px] text-zinc-500">
          <button onClick={() => setExpanded((v) => !v)} aria-expanded={expanded} className="flex items-center gap-1 hover:text-zinc-200">
            <ChevronDown className={`h-3 w-3 transition-transform ${expanded ? 'rotate-180' : ''}`} /> {expanded ? 'Less' : 'Details'}
          </button>
          {!current && (
            <button
              disabled={busy !== null}
              onClick={() => run('summarize', () => history.summarize(s.key))}
              title="Sends the latest turns to Claude Haiku through your own claude login"
              className="flex items-center gap-1 hover:text-zinc-200 disabled:opacity-50"
            >
              {busy === 'summarize' ? <Loader2 className="h-3 w-3 animate-spin" /> : <Sparkles className="h-3 w-3" />} Summarize
            </button>
          )}
          {s.prUrl.startsWith('https://') && (
            <a href={s.prUrl} target="_blank" rel="noreferrer" className="flex items-center gap-1 hover:text-zinc-200">
              <GitPullRequest className="h-3 w-3" /> Pull request
            </a>
          )}
          {!s.available && <span>The CLI deleted this conversation, so only its summary is left</span>}
          {s.available && s.cli === 'orquesta' && <span>Orquesta CLI can’t reopen a specific session</span>}
        </div>
      )}
      {error && <p role="alert" className="mt-2 text-[11px] text-red-300">{error}</p>}
    </li>
  )
}

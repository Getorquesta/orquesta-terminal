'use client'

/**
 * Overview — every open session as a card, sorted by who has to move next. The
 * picture on each card is the session's own screen, cropped to its last lines;
 * one click goes to the terminal.
 *
 * Nothing here animates on a loop: on WebKitGTK a looping animation repaints
 * the whole window (see globals.css).
 */

import { useEffect, useMemo, useState } from 'react'
import { LayoutGrid, X } from 'lucide-react'
import type { PaneInfo } from './AgentGrid'
import { ago, buildOverview, screenTail } from '@/lib/overview'

const SAMPLE_MS = 2000

const STATE_TEXT: Record<string, { label: string; dot: string; text: string }> = {
  blocked: { label: 'Asking you', dot: 'bg-amber-300', text: 'text-amber-200' },
  done: { label: 'Finished', dot: 'bg-amber-300', text: 'text-amber-200' },
  working: { label: 'Working', dot: 'bg-green-400', text: 'text-green-300' },
  idle: { label: 'Quiet', dot: 'bg-zinc-600', text: 'text-zinc-400' },
}

export function AgentOverview({ panes, readPaneTail, onFocusPane, onClose }: {
  panes: PaneInfo[]
  readPaneTail: (paneId: string) => string
  onFocusPane: (paneId: string) => void
  onClose: () => void
}) {
  const [tails, setTails] = useState<Record<string, string>>({})
  const [now, setNow] = useState(() => Date.now())

  useEffect(() => {
    const sample = () => {
      const next = Object.fromEntries(panes.map((p) => [p.id, screenTail(readPaneTail(p.id))]))
      // Same screens = no render: an idle window stays idle.
      setTails((prev) => (Object.keys(prev).length === panes.length && panes.every((p) => prev[p.id] === next[p.id]) ? prev : next))
    }
    sample()
    const screens = setInterval(sample, SAMPLE_MS)
    const clock = setInterval(() => setNow(Date.now()), 30_000)
    return () => { clearInterval(screens); clearInterval(clock) }
  }, [panes, readPaneTail])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  const o = useMemo(() => buildOverview(panes), [panes])
  const section = (id: string, title: string, hint: string, list: PaneInfo[]) => list.length > 0 && (
    <section key={id} data-testid={`overview-${id}`} className="mt-12 first:mt-10">
      <div className="flex flex-wrap items-baseline justify-between gap-x-6 gap-y-1 border-b border-white/10 pb-4">
        <h2 className="text-xl font-semibold tracking-tight text-zinc-100">
          {title} <span className={`ml-1 text-sm font-normal tabular-nums ${id === 'needs' ? 'text-amber-300' : 'text-zinc-500'}`}>{list.length}</span>
        </h2>
        <p className="text-sm text-zinc-500">{hint}</p>
      </div>
      <ul className="mt-6 grid gap-x-6 gap-y-10 sm:grid-cols-2 xl:grid-cols-3">
        {list.map((p) => <OverviewCard key={p.id} pane={p} tail={tails[p.id] ?? ''} now={now} onOpen={() => onFocusPane(p.id)} />)}
      </ul>
    </section>
  )

  return (
    <div className="h-full overflow-y-auto" data-testid="agent-overview">
      <div className="mx-auto max-w-[1320px] px-6 pb-16 pt-10">
        <header className="flex items-start gap-4">
          <h1 className="flex-1 text-4xl font-medium leading-tight tracking-[-0.04em] text-zinc-50">
            {o.working.length} working.{' '}
            <span className="text-zinc-500">{o.needsYou.length === 0 ? 'Nothing needs you.' : o.needsYou.length === 1 ? '1 needs you.' : `${o.needsYou.length} need you.`}</span>
          </h1>
          <button onClick={onClose} data-testid="overview-close" title="Close (Esc)" aria-label="Close overview"
            className="rounded-lg p-2 text-zinc-500 transition-colors hover:bg-white/10 hover:text-zinc-100">
            <X className="h-4 w-4" />
          </button>
        </header>
        {panes.length === 0 ? (
          <div className="mt-16 flex flex-col items-center gap-2 text-center text-zinc-500">
            <LayoutGrid className="h-7 w-7 text-zinc-700" strokeWidth={1.5} />
            <p className="text-sm">No terminals open yet. Add one and it shows up here.</p>
          </div>
        ) : (
          <>
            {section('needs', 'Needs you', 'A question, or work you have not looked at yet.', o.needsYou)}
            {section('working', 'Working now', 'On a turn. You can leave them alone.', o.working)}
            {section('quiet', 'Quiet', 'Open, with nothing running.', o.quiet)}
          </>
        )}
      </div>
    </div>
  )
}

function OverviewCard({ pane, tail, now, onOpen }: { pane: PaneInfo; tail: string; now: number; onOpen: () => void }) {
  const state = pane.queue?.state ?? 'idle'
  const s = STATE_TEXT[state]
  const needs = state === 'blocked' || state === 'done'
  return (
    <li className="min-w-0">
      <button onClick={onOpen} data-testid="overview-card" data-state={state} title={`Go to ${pane.name}`}
        className="group block w-full rounded-2xl text-left outline-none focus-visible:ring-2 focus-visible:ring-green-500">
        <span className={`relative block aspect-[16/10] overflow-hidden rounded-2xl bg-[#131315] ring-1 ring-inset transition-shadow ${
          needs ? 'ring-amber-400/40 group-hover:ring-amber-300/70' : 'ring-white/[0.12] group-hover:ring-white/30'}`}>
          {tail
            ? <span className="absolute inset-x-0 bottom-0 block whitespace-pre px-4 pb-4 font-mono text-[10.5px] leading-[1.55] text-zinc-400" data-testid="overview-screen">{tail}</span>
            : <span className="absolute inset-0 flex items-center justify-center text-xs text-zinc-600">Nothing on screen yet</span>}
          <span aria-hidden className="absolute inset-x-px top-px h-10 rounded-t-2xl bg-gradient-to-b from-[#131315] to-transparent" />
        </span>
        <span className="mt-4 flex items-center gap-2 text-[13px] text-zinc-500">
          <span aria-hidden className={`h-1.5 w-1.5 shrink-0 rounded-full ${s.dot}`} />
          <span className={s.text}>{s.label}</span>
          {pane.queue && state !== 'idle' && <><span aria-hidden>·</span><span className="tabular-nums">{ago(pane.queue.since, now)}</span></>}
          <span aria-hidden>·</span><span className="truncate">{pane.cliType}</span>
        </span>
        <span className="mt-1.5 line-clamp-2 break-words text-lg font-semibold leading-snug tracking-tight text-zinc-100">{pane.name}</span>
        {pane.queue?.note && <span className="mt-1 line-clamp-2 text-sm text-zinc-400">{pane.queue.note}</span>}
      </button>
    </li>
  )
}

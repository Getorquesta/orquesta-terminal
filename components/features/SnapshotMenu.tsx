'use client'

// ── SnapshotMenu ──────────────────────────────────────────────────────────────
// Toolbar dropdown for saved sessions: save the open panes under a name, and
// restore / rename / delete earlier snapshots. Storage lives in lib/snapshots.ts;
// the grid does the actual save (it owns the panes) and restore.

import { useEffect, useRef, useState } from 'react'
import { Bookmark, ChevronDown, Pencil, Trash2, RotateCcw, Check, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { listSnapshots, renameSnapshot, deleteSnapshot, type SavedSnapshot } from '@/lib/snapshots'

function when(ts: number): string {
  try {
    return new Date(ts).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  } catch {
    return ''
  }
}

export function SnapshotMenu({
  openPanes, onSave, onRestore, onOpenChange,
}: {
  /** Panes open right now — restoring replaces them, so the menu asks first. */
  openPanes: number
  /** Save the current workspace. Returns a one-line status for the menu. */
  onSave: (name: string, includeScrollback: boolean) => string
  onRestore: (snapshot: SavedSnapshot) => void
  /** Lets the toolbar close its other menus when this one opens. */
  onOpenChange?: (open: boolean) => void
}) {
  const [open, setOpen] = useState(false)
  const [list, setList] = useState<SavedSnapshot[]>([])
  const [name, setName] = useState('')
  const [withScrollback, setWithScrollback] = useState(true)
  const [status, setStatus] = useState<string | null>(null)
  const [renaming, setRenaming] = useState<{ id: string; draft: string } | null>(null)
  // Two-click confirm for the destructive actions (a native confirm() is not
  // reliable inside every Tauri webview).
  const [confirm, setConfirm] = useState<{ id: string; kind: 'restore' | 'delete' } | null>(null)
  const nameRef = useRef<HTMLInputElement>(null)

  const refresh = () => setList(listSnapshots())

  useEffect(() => {
    if (!open) return
    refresh()
    setStatus(null)
    setConfirm(null)
    setRenaming(null)
    setTimeout(() => nameRef.current?.focus(), 0)
  }, [open])

  const toggle = (v: boolean) => { setOpen(v); onOpenChange?.(v) }

  const save = () => {
    try {
      setStatus(onSave(name, withScrollback))
      setName('')
    } catch (e) {
      setStatus(`Could not save: ${e instanceof Error ? e.message : String(e)}`)
    }
    refresh()
  }

  const restore = (s: SavedSnapshot) => {
    if (openPanes > 0 && !(confirm?.id === s.id && confirm.kind === 'restore')) {
      setConfirm({ id: s.id, kind: 'restore' })
      return
    }
    onRestore(s)
    toggle(false)
  }

  const remove = (s: SavedSnapshot) => {
    if (!(confirm?.id === s.id && confirm.kind === 'delete')) {
      setConfirm({ id: s.id, kind: 'delete' })
      return
    }
    deleteSnapshot(s.id)
    setConfirm(null)
    refresh()
  }

  const commitRename = () => {
    if (renaming) renameSnapshot(renaming.id, renaming.draft)
    setRenaming(null)
    refresh()
  }

  return (
    <div className="relative">
      <Button onClick={() => toggle(!open)} size="sm" variant="outline" title="Saved sessions">
        <Bookmark className="h-4 w-4" /> Sessions
        <ChevronDown className="h-3.5 w-3.5 opacity-70" />
      </Button>
      {open && (
        <>
          <div className="fixed inset-0 z-40" onClick={() => toggle(false)} />
          <div className="absolute right-0 top-full z-50 mt-1 w-80 max-w-[calc(100vw-1rem)] overflow-hidden rounded-lg border border-white/10 bg-zinc-900/95 shadow-2xl backdrop-blur">
            <div className="border-b border-white/10 p-2">
              <div className="flex items-center gap-1.5">
                <input
                  ref={nameRef}
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  onKeyDown={(e) => { if (e.key === 'Enter') save(); if (e.key === 'Escape') toggle(false) }}
                  placeholder="Name this session…"
                  className="min-w-0 flex-1 rounded border border-white/10 bg-black/40 px-2 py-1 text-xs text-zinc-100 outline-none placeholder:text-zinc-500 focus:border-emerald-500/50"
                />
                <Button size="sm" onClick={save} disabled={openPanes === 0} title="Save all open terminals">
                  Save
                </Button>
              </div>
              <label className="mt-1.5 flex items-center gap-1.5 text-[11px] text-zinc-400">
                <input type="checkbox" checked={withScrollback} onChange={(e) => setWithScrollback(e.target.checked)} />
                Include scrollback (what is on screen now)
              </label>
              {status && <div className="mt-1.5 text-[11px] text-emerald-300">{status}</div>}
            </div>
            <div className="max-h-72 overflow-y-auto py-1">
              {list.length === 0 && (
                <div className="px-3 py-2 text-xs text-zinc-500">No saved sessions yet.</div>
              )}
              {list.map((s) => {
                const confirming = confirm?.id === s.id ? confirm.kind : null
                return (
                  <div key={s.id} className="group flex items-center gap-1.5 px-2 py-1 text-xs hover:bg-white/5">
                    {renaming?.id === s.id ? (
                      <>
                        <input
                          autoFocus
                          value={renaming.draft}
                          onChange={(e) => setRenaming({ id: s.id, draft: e.target.value })}
                          onKeyDown={(e) => { if (e.key === 'Enter') commitRename(); if (e.key === 'Escape') setRenaming(null) }}
                          className="min-w-0 flex-1 rounded border border-white/10 bg-black/40 px-1.5 py-0.5 text-xs text-zinc-100 outline-none"
                        />
                        <button onClick={commitRename} className="text-zinc-400 hover:text-emerald-300" title="Rename"><Check className="h-3.5 w-3.5" /></button>
                        <button onClick={() => setRenaming(null)} className="text-zinc-400 hover:text-zinc-200" title="Cancel"><X className="h-3.5 w-3.5" /></button>
                      </>
                    ) : (
                      <>
                        <button onClick={() => restore(s)} className="min-w-0 flex-1 text-left" title="Restore this session">
                          <div className="truncate text-zinc-100">{s.name}</div>
                          <div className="truncate text-[10px] text-zinc-500">
                            {confirming === 'restore'
                              ? <span className="text-amber-300">Click again to replace {openPanes} open pane{openPanes === 1 ? '' : 's'}</span>
                              : <>{when(s.createdAt)} · {s.paneCount} pane{s.paneCount === 1 ? '' : 's'}{s.scrollbackPanes ? ' · scrollback' : ''}</>}
                          </div>
                        </button>
                        <button onClick={() => restore(s)} className="text-zinc-400 hover:text-emerald-300" title="Restore"><RotateCcw className="h-3.5 w-3.5" /></button>
                        <button onClick={() => { setConfirm(null); setRenaming({ id: s.id, draft: s.name }) }} className="text-zinc-400 hover:text-zinc-200" title="Rename"><Pencil className="h-3.5 w-3.5" /></button>
                        <button
                          onClick={() => remove(s)}
                          className={confirming === 'delete' ? 'text-red-400' : 'text-zinc-400 hover:text-red-400'}
                          title={confirming === 'delete' ? 'Click again to delete' : 'Delete'}
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      </>
                    )}
                  </div>
                )
              })}
            </div>
          </div>
        </>
      )}
    </div>
  )
}

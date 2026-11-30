'use client'

// ── SnapshotMenu ──────────────────────────────────────────────────────────────
// Toolbar dropdown for saved sessions: save the open panes under a name, and
// restore / rename / delete earlier snapshots. Storage lives in lib/snapshots.ts;
// the grid does the actual save (it owns the panes) and restore.
//
// Export / Import move a snapshot to another computer as one file, carrying
// each claude pane's conversation so it resumes there (lib/sessionTransfer.ts).
// Export is always an explicit click on a panel that says what goes in the
// file; secrets are redacted before it is written.

import { useEffect, useRef, useState } from 'react'
import { Bookmark, ChevronDown, Pencil, Trash2, RotateCcw, Check, X, Upload, Download, ShieldAlert } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { listSnapshots, renameSnapshot, deleteSnapshot, type SavedSnapshot } from '@/lib/snapshots'
import { exportPreview, exportSnapshot, openBundle, importBundle, pathsInfo, type ImportDraft } from '@/lib/sessionTransfer'

function when(ts: number): string {
  try {
    return new Date(ts).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })
  } catch {
    return ''
  }
}

const errText = (e: unknown) => (e instanceof Error ? e.message : String(e))
const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? '' : 's'}`

export function SnapshotMenu({
  openPanes, storageKey, onSave, onRestore, onOpenChange,
}: {
  /** Panes open right now — restoring replaces them, so the menu asks first. */
  openPanes: number
  /** Grid storage key imported snapshots are filed under. */
  storageKey: string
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
  // Export / import panels replace the list while open.
  const [exporting, setExporting] = useState<{ snap: SavedSnapshot; withTranscripts: boolean } | null>(null)
  const [importing, setImporting] = useState<ImportDraft | null>(null)
  const [busy, setBusy] = useState(false)

  const refresh = () => setList(listSnapshots())

  useEffect(() => {
    if (!open) return
    refresh()
    setStatus(null)
    setConfirm(null)
    setRenaming(null)
    setExporting(null)
    setImporting(null)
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

  const startExport = (s: SavedSnapshot) => {
    setConfirm(null)
    setStatus(null)
    setExporting({ snap: s, withTranscripts: true })
  }

  const runExport = async () => {
    if (!exporting) return
    setBusy(true)
    try {
      const r = await exportSnapshot(exporting.snap, exporting.withTranscripts)
      if (r.cancelled) { setBusy(false); return }
      const parts = [`Exported to ${r.path}`]
      if (r.transcripts) parts.push(plural(r.transcripts, 'conversation'))
      if (r.redactions) parts.push(`${plural(r.redactions, 'secret')} redacted`)
      if (r.missing) parts.push(`${r.missing} not started yet (no transcript)`)
      if (r.tooLarge) parts.push(`${r.tooLarge} too large, left out`)
      setStatus(parts.join(' · '))
      setExporting(null)
    } catch (e) {
      setStatus(`Could not export: ${errText(e)}`)
    }
    setBusy(false)
  }

  const startImport = async () => {
    setConfirm(null)
    setStatus(null)
    setBusy(true)
    try {
      const draft = await openBundle()
      if (draft) { setExporting(null); setImporting(draft) }
    } catch (e) {
      setStatus(`Could not open: ${errText(e)}`)
    }
    setBusy(false)
  }

  const setFolder = (i: number, to: string) => {
    setImporting((d) => d && { ...d, folders: d.folders.map((f, j) => (j === i ? { ...f, to } : f)) })
  }

  const recheckFolders = async () => {
    if (!importing) return
    try {
      const { exists } = await pathsInfo(importing.folders.map((f) => f.to))
      setImporting((d) => d && { ...d, folders: d.folders.map((f, j) => ({ ...f, exists: !!exists[j] })) })
    } catch {}
  }

  const runImport = async () => {
    if (!importing) return
    setBusy(true)
    try {
      const r = await importBundle(importing, storageKey)
      const parts = [`Imported "${r.snapshot.name}" — restore it below`]
      if (r.written) parts.push(`${plural(r.written, 'conversation')} added`)
      if (r.existed) parts.push(`${r.existed} already here (kept local copy)`)
      if (r.failed.length) parts.push(`failed: ${r.failed.join('; ')}`)
      setStatus(parts.join(' · '))
      setImporting(null)
      refresh()
    } catch (e) {
      setStatus(`Could not import: ${errText(e)}`)
    }
    setBusy(false)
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
              <button
                onClick={startImport}
                disabled={busy}
                className="mt-1.5 flex items-center gap-1 text-[11px] text-zinc-400 hover:text-emerald-300 disabled:opacity-40"
                title="Open a session exported on another computer"
              >
                <Download className="h-3 w-3" /> Import from file…
              </button>
              {status && <div className="mt-1.5 text-[11px] text-emerald-300">{status}</div>}
            </div>
            {exporting && (() => {
              const pv = exportPreview(exporting.snap)
              return (
                <div className="space-y-2 p-2 text-xs text-zinc-300">
                  <div className="font-medium text-zinc-100">Export “{exporting.snap.name}” to a file</div>
                  <div className="text-[11px] text-zinc-400">
                    {plural(exporting.snap.paneCount, 'pane')}
                    {pv.scrollbackPanes ? ` · scrollback of ${pv.scrollbackPanes}` : ''}
                    {pv.conversations ? ` · ${plural(pv.conversations, 'Claude conversation')}` : ''}.
                    {' '}Open it on the other computer with Sessions → Import from file.
                  </div>
                  {pv.conversations > 0 && (
                    <label className="flex items-center gap-1.5 text-[11px] text-zinc-300">
                      <input
                        type="checkbox"
                        checked={exporting.withTranscripts}
                        onChange={(e) => setExporting({ ...exporting, withTranscripts: e.target.checked })}
                      />
                      Include the Claude conversations (so they resume there)
                    </label>
                  )}
                  <div className="flex gap-1.5 rounded border border-amber-500/30 bg-amber-500/10 p-1.5 text-[11px] text-amber-200">
                    <ShieldAlert className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                    <span>
                      API keys, tokens, private keys and passwords in known formats are replaced with [REDACTED].
                      A conversation can still hold private code or data — keep the file to yourself.
                    </span>
                  </div>
                  <div className="flex justify-end gap-1.5">
                    <Button size="sm" variant="outline" onClick={() => setExporting(null)} disabled={busy}>Cancel</Button>
                    <Button size="sm" onClick={runExport} disabled={busy}>{busy ? 'Exporting…' : 'Export file…'}</Button>
                  </div>
                </div>
              )
            })()}
            {importing && (
              <div className="space-y-2 p-2 text-xs text-zinc-300">
                <div className="font-medium text-zinc-100">Import “{importing.bundle.snapshot.name}”</div>
                <div className="text-[11px] text-zinc-400">
                  {plural(importing.bundle.snapshot.state.cells.length, 'pane')}
                  {importing.bundle.transcripts.length ? ` · ${plural(importing.bundle.transcripts.length, 'Claude conversation')}` : ''}
                  {importing.bundle.redactions ? ` · ${plural(importing.bundle.redactions, 'secret')} were redacted on export` : ''}
                </div>
                {importing.folders.length > 0 && (
                  <div className="space-y-1">
                    <div className="text-[11px] text-zinc-400">Folders on this computer:</div>
                    {importing.folders.map((f, i) => (
                      <div key={f.from}>
                        <div className="truncate text-[10px] text-zinc-500" title={f.from}>{f.from}</div>
                        <div className="flex items-center gap-1">
                          <input
                            value={f.to}
                            onChange={(e) => setFolder(i, e.target.value)}
                            onBlur={recheckFolders}
                            className="min-w-0 flex-1 rounded border border-white/10 bg-black/40 px-1.5 py-0.5 text-[11px] text-zinc-100 outline-none focus:border-emerald-500/50"
                          />
                          <span className={f.exists ? 'text-emerald-400' : 'text-amber-300'} title={f.exists ? 'Folder exists' : 'Folder not found here'}>
                            {f.exists ? <Check className="h-3.5 w-3.5" /> : '!'}
                          </span>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
                <div className="flex justify-end gap-1.5">
                  <Button size="sm" variant="outline" onClick={() => setImporting(null)} disabled={busy}>Cancel</Button>
                  <Button size="sm" onClick={runImport} disabled={busy}>{busy ? 'Importing…' : 'Import'}</Button>
                </div>
              </div>
            )}
            <div className={`max-h-72 overflow-y-auto py-1 ${exporting || importing ? 'hidden' : ''}`}>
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
                        <button onClick={() => startExport(s)} className="text-zinc-400 hover:text-emerald-300" title="Export to a file (open on another computer)"><Upload className="h-3.5 w-3.5" /></button>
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

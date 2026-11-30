// ── Export / import a saved session as a file (IPC side) ──────────────────────
// Pure format + redaction live in lib/sessionBundle.ts; the Rust commands are
// in src-tauri/src/transcripts.rs.

import { invoke } from '@tauri-apps/api/core'
import {
  buildBundle, parseBundle, claudeConversations, bundleFolders, defaultCwdTarget, applyFolderMap, bundleFileName,
  type BundleTranscript, type SessionBundle,
} from './sessionBundle'
import { loadScrollback, saveSnapshot, type SavedSnapshot } from './snapshots'

const hasTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

function call<T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> {
  if (!hasTauri()) return Promise.reject(new Error('Only available in the desktop app'))
  return invoke<T>(cmd, args)
}

interface TranscriptRead { found: boolean; tooLarge?: boolean; bytes?: number; cwd?: string | null; content?: string }
interface PathsInfo { home: string | null; exists: boolean[] }

export async function pathsInfo(paths: string[]): Promise<PathsInfo> {
  return call<PathsInfo>('session_paths_info', { paths })
}

/** What an export of `snap` would carry — shown before the user confirms. */
export function exportPreview(snap: SavedSnapshot): { conversations: number; scrollbackPanes: number } {
  return { conversations: claudeConversations(snap.state).length, scrollbackPanes: snap.scrollbackPanes }
}

export interface ExportResult {
  cancelled?: boolean
  path?: string
  transcripts: number
  missing: number
  tooLarge: number
  redactions: number
}

/** Build a redacted bundle for `snap` and ask the user where to save it. */
export async function exportSnapshot(snap: SavedSnapshot, includeTranscripts: boolean): Promise<ExportResult> {
  const transcripts: BundleTranscript[] = []
  let missing = 0
  let tooLarge = 0
  if (includeTranscripts) {
    for (const c of claudeConversations(snap.state)) {
      const r = await call<TranscriptRead>('claude_transcript_read', { conversationId: c.conversationId })
      if (!r.found) { missing++; continue }
      if (r.tooLarge || typeof r.content !== 'string') { tooLarge++; continue }
      const cwd = r.cwd || c.cwd
      if (!cwd) { missing++; continue }
      transcripts.push({ conversationId: c.conversationId, cwd, content: r.content })
    }
  }
  const { home } = await pathsInfo([])
  const { bundle, json } = buildBundle({
    name: snap.name,
    createdAt: snap.createdAt,
    state: snap.state,
    scrollback: loadScrollback(snap.id),
    transcripts,
    home: home ?? undefined,
  })
  const saved = await call<{ ok: boolean; cancelled?: boolean; path?: string }>('session_bundle_save', {
    fileName: bundleFileName(snap.name),
    content: json,
  })
  const base = { transcripts: transcripts.length, missing, tooLarge, redactions: bundle.redactions }
  if (!saved.ok) return { ...base, cancelled: true }
  return { ...base, path: saved.path }
}

export interface ImportDraft {
  bundle: SessionBundle
  path: string
  /** Folder on the exporting machine → suggested folder here. */
  folders: Array<{ from: string; to: string; exists: boolean }>
}

/** Ask for a bundle file and prepare the folder map. Null when cancelled. */
export async function openBundle(): Promise<ImportDraft | null> {
  const r = await call<{ ok: boolean; content?: string; path?: string }>('session_bundle_open')
  if (!r.ok || typeof r.content !== 'string') return null
  const bundle = parseBundle(r.content)
  const froms = bundleFolders(bundle)
  const { home } = await pathsInfo([])
  const tos = froms.map((f) => defaultCwdTarget(f, bundle.home, home ?? undefined))
  const { exists } = await pathsInfo(tos)
  return {
    bundle,
    path: r.path ?? '',
    folders: froms.map((from, i) => ({ from, to: tos[i], exists: !!exists[i] })),
  }
}

export interface ImportResult {
  snapshot: SavedSnapshot
  written: number
  existed: number
  failed: string[]
}

/** Write the transcripts where their panes will run, then save the snapshot here. */
export async function importBundle(draft: ImportDraft, storageKey: string): Promise<ImportResult> {
  const map = Object.fromEntries(draft.folders.map((f) => [f.from, f.to]))
  const { state, transcripts } = applyFolderMap(draft.bundle, map)
  let written = 0
  let existed = 0
  const failed: string[] = []
  for (const t of transcripts) {
    try {
      const r = await call<{ ok: boolean; existed?: boolean }>('claude_transcript_write', {
        conversationId: t.conversationId,
        cwd: t.target ?? null,
        content: t.content,
      })
      if (r.existed) existed++
      else written++
    } catch (e) {
      failed.push(`${t.conversationId.slice(0, 8)}: ${e instanceof Error ? e.message : String(e)}`)
    }
  }
  const { snapshot } = saveSnapshot(draft.bundle.snapshot.name, storageKey, state, draft.bundle.scrollback)
  return { snapshot, written, existed, failed }
}

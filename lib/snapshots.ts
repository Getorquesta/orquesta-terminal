// ── Saved sessions (named snapshots of the workspace) ─────────────────────────
// The grid already autosaves its live state per project; a snapshot is a NAMED
// copy of that state the user can come back to: every pane (CLI, folder, name,
// claude conversation id…), the layout, and optionally each pane's scrollback.
//
// Two kinds of localStorage keys, so listing stays cheap:
//   orq-snapshots              → SavedSnapshot[] (no scrollback)
//   orq-snapshot-sb:<id>       → Record<cellId, serialized terminal buffer>
//
// Scrollback is exactly what the pane had on screen (xterm's own buffer,
// serialized), capped per pane and per snapshot. Nothing is captured that the
// terminal was not already showing.

export const SNAPSHOTS_KEY = 'orq-snapshots'
export const SCROLLBACK_KEY_PREFIX = 'orq-snapshot-sb:'

/** Lines of history serialized per pane (fewer are tried if it is too big). */
export const SCROLLBACK_LINES = 2000
/** A pane whose serialized buffer is still larger than this is left out. */
export const MAX_PANE_BYTES = 200_000
/** Total scrollback kept per snapshot; panes past it are left out. */
export const MAX_SNAPSHOT_BYTES = 2_000_000

/** The parts of the grid's PersistShape a snapshot needs to know about. */
export interface SnapshotState {
  cells: Array<{ id: string; remote?: unknown; desktop?: unknown }>
  /** Breakpoint → layout items (`i` = pane id). */
  layouts: object
  /** Pane id → overlay-mode geometry. */
  floatGeom?: object
}

type Layouts = Record<string, Array<{ i: string }> | undefined>
type Geoms = Record<string, unknown>

export interface SavedSnapshot<S extends SnapshotState = SnapshotState> {
  id: string
  name: string
  createdAt: number
  /** The grid storage key (project) it was taken from. */
  storageKey: string
  paneCount: number
  /** How many panes had their scrollback stored. */
  scrollbackPanes: number
  state: S
}

export interface SaveResult<S extends SnapshotState> {
  snapshot: SavedSnapshot<S>
  /** Panes whose scrollback was left out because of the caps. */
  skipped: number
  /** True when storage was full and the snapshot was kept without scrollback. */
  scrollbackDropped: boolean
}

function storage(): Storage | null {
  try { return typeof window !== 'undefined' ? window.localStorage : null } catch { return null }
}

export function byteSize(s: string): number {
  return new TextEncoder().encode(s).length
}

export function listSnapshots<S extends SnapshotState = SnapshotState>(): SavedSnapshot<S>[] {
  try {
    const raw = storage()?.getItem(SNAPSHOTS_KEY)
    const list = raw ? JSON.parse(raw) : []
    if (!Array.isArray(list)) return []
    return list
      .filter((s) => s && typeof s.id === 'string' && s.state && Array.isArray(s.state.cells))
      .sort((a, b) => (b.createdAt ?? 0) - (a.createdAt ?? 0))
  } catch {
    return []
  }
}

function writeList(list: SavedSnapshot[]): void {
  storage()?.setItem(SNAPSHOTS_KEY, JSON.stringify(list))
}

/**
 * Keep scrollback within the caps: panes over MAX_PANE_BYTES are dropped, then
 * panes are taken in order until MAX_SNAPSHOT_BYTES is reached.
 */
export function capScrollback(
  buffers: Record<string, string>,
  maxPane = MAX_PANE_BYTES,
  maxTotal = MAX_SNAPSHOT_BYTES,
): { kept: Record<string, string>; skipped: number } {
  const kept: Record<string, string> = {}
  let total = 0
  let skipped = 0
  for (const [id, text] of Object.entries(buffers)) {
    if (!text) continue
    const size = byteSize(text)
    if (size > maxPane || total + size > maxTotal) { skipped++; continue }
    kept[id] = text
    total += size
  }
  return { kept, skipped }
}

/** Drop pane kinds that can't be restored (cloud PTYs, remote desktops). */
export function restorableState<S extends SnapshotState>(state: S): S {
  const cells = state.cells.filter((c) => !c.remote && !c.desktop)
  const ids = new Set(cells.map((c) => c.id))
  const layouts: Layouts = {}
  for (const [bp, items] of Object.entries((state.layouts || {}) as Layouts)) {
    if (Array.isArray(items)) layouts[bp] = items.filter((l) => ids.has(l.i))
  }
  const floatGeom: Geoms = {}
  for (const [id, g] of Object.entries((state.floatGeom || {}) as Geoms)) if (ids.has(id)) floatGeom[id] = g
  return { ...state, cells, layouts, floatGeom } as S
}

export function saveSnapshot<S extends SnapshotState>(
  name: string,
  storageKey: string,
  state: S,
  scrollback: Record<string, string> = {},
): SaveResult<S> {
  const clean = restorableState(state)
  const id = `snap-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`
  const { kept, skipped } = capScrollback(scrollback)
  const snapshot: SavedSnapshot<S> = {
    id,
    name: name.trim() || `Session ${new Date().toLocaleString()}`,
    createdAt: Date.now(),
    storageKey,
    paneCount: clean.cells.length,
    scrollbackPanes: Object.keys(kept).length,
    state: clean,
  }
  const store = storage()
  if (!store) throw new Error('Storage is unavailable')
  // The list first: a snapshot without scrollback is still worth having.
  writeList([snapshot as SavedSnapshot, ...listSnapshots()])
  let scrollbackDropped = false
  if (snapshot.scrollbackPanes > 0) {
    try {
      store.setItem(SCROLLBACK_KEY_PREFIX + id, JSON.stringify(kept))
    } catch {
      // Quota: keep the snapshot, say it has no scrollback.
      scrollbackDropped = true
      snapshot.scrollbackPanes = 0
      writeList(listSnapshots().map((s) => (s.id === id ? { ...s, scrollbackPanes: 0 } : s)))
    }
  }
  return { snapshot, skipped, scrollbackDropped }
}

export function loadScrollback(id: string): Record<string, string> {
  try {
    const raw = storage()?.getItem(SCROLLBACK_KEY_PREFIX + id)
    const v = raw ? JSON.parse(raw) : {}
    return v && typeof v === 'object' ? v : {}
  } catch {
    return {}
  }
}

export function renameSnapshot(id: string, name: string): void {
  const n = name.trim()
  if (!n) return
  try { writeList(listSnapshots().map((s) => (s.id === id ? { ...s, name: n } : s))) } catch {}
}

export function deleteSnapshot(id: string): void {
  try {
    writeList(listSnapshots().filter((s) => s.id !== id))
    storage()?.removeItem(SCROLLBACK_KEY_PREFIX + id)
  } catch {}
}

/**
 * Give every pane of a snapshot a fresh id (and carry layouts/geometry over),
 * so restoring never collides with a pane that is open right now and every
 * restored pane mounts — and starts its PTY — from scratch.
 */
export function remapPaneIds<S extends SnapshotState>(
  state: S,
  newId: () => string,
): { state: S; idMap: Map<string, string> } {
  const idMap = new Map<string, string>()
  const cells = state.cells.map((c) => {
    const id = newId()
    idMap.set(c.id, id)
    return { ...c, id }
  })
  const layouts: Layouts = {}
  for (const [bp, items] of Object.entries((state.layouts || {}) as Layouts)) {
    if (!Array.isArray(items)) continue
    layouts[bp] = items.filter((l) => idMap.has(l.i)).map((l) => ({ ...l, i: idMap.get(l.i)! }))
  }
  const floatGeom: Geoms = {}
  for (const [id, g] of Object.entries((state.floatGeom || {}) as Geoms)) {
    const nid = idMap.get(id)
    if (nid) floatGeom[nid] = g
  }
  return { state: { ...state, cells, layouts, floatGeom } as S, idMap }
}

/** RFC 4122 v4 uuid — what `claude --session-id` requires. */
export function newConversationId(): string {
  const c = (globalThis as { crypto?: Crypto }).crypto
  if (c?.randomUUID) return c.randomUUID()
  const b = new Uint8Array(16)
  if (c?.getRandomValues) c.getRandomValues(b)
  else for (let i = 0; i < 16; i++) b[i] = Math.floor(Math.random() * 256)
  b[6] = (b[6] & 0x0f) | 0x40
  b[8] = (b[8] & 0x3f) | 0x80
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('')
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`
}

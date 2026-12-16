'use client'

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { statusOf, type HistorySession } from '@/lib/history'
import { changedRows, fromRemoteRow, SYNC_BATCH, toSyncRows, type RemoteRow } from '@/lib/historySync'
import { redactSecrets } from '@/lib/sessionBundle'
import { hostedFetch } from '@/lib/tauri-proxy'
import type { HostedAuth } from '@/hooks/useHostedAuth'

const SYNC_KEY = 'orquesta-history-sync'
const DEVICE_KEY = 'orquesta-history-device'
/** Let the panes boot before reading gigabytes of transcripts. */
const FIRST_SCAN_MS = 8_000
/** CLIs delete old transcripts whether or not the panel is ever opened. */
const RESCAN_MS = 10 * 60_000

const hasTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
const message = (e: unknown) => (e instanceof Error ? e.message : String(e))

function deviceId(): string {
  let id = localStorage.getItem(DEVICE_KEY)
  if (!id) {
    id = crypto.randomUUID()
    localStorage.setItem(DEVICE_KEY, id)
  }
  return id
}

export function useSessionHistory(auth: HostedAuth | null) {
  const [local, setLocal] = useState<HistorySession[]>([])
  const [remote, setRemote] = useState<HistorySession[]>([])
  const [loaded, setLoaded] = useState(false)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [syncOn, setSyncOn] = useState(false)
  const [syncError, setSyncError] = useState<string | null>(null)
  const host = useRef('')
  const busy = useRef(false)
  /** What the cloud already has, per session, since this launch. */
  const sent = useRef(new Map<string, string>())

  useEffect(() => { setSyncOn(localStorage.getItem(SYNC_KEY) === '1') }, [])

  const refresh = useCallback(async () => {
    if (!hasTauri() || busy.current) return
    busy.current = true
    setLoading(true)
    try {
      const res = await invoke<{ sessions?: HistorySession[]; host?: string; warning?: string | null } | null>('session_history_list')
      const sessions = res?.sessions ?? []
      host.current = res?.host ?? ''
      setLocal(sessions)
      setLoaded(true)
      setError(res?.warning ?? null)
      const keys = sessions.filter((s) => statusOf(s) === 'pending').map((s) => s.key)
      invoke('session_history_archive', { keys }).catch((e) => console.warn('[history] archive failed:', e))
    } catch (e) {
      setError(message(e))
    } finally {
      busy.current = false
      setLoading(false)
    }
  }, [])

  useEffect(() => {
    const first = setTimeout(refresh, FIRST_SCAN_MS)
    const timer = setInterval(refresh, RESCAN_MS)
    return () => { clearTimeout(first); clearInterval(timer) }
  }, [refresh])

  const patch = useCallback((key: string, change: Partial<HistorySession>) => {
    setLocal((prev) => prev.map((s) => (s.key === key ? { ...s, ...change } : s)))
  }, [])

  const mark = useCallback(async (key: string, status: 'pending' | 'done' | null) => {
    await invoke('session_history_mark', { key, status })
    patch(key, { mark: status, markAt: Date.now() })
  }, [patch])

  const prepare = useCallback((key: string) => invoke<void>('session_history_prepare', { key }), [])

  const summarize = useCallback(async (key: string) => {
    const excerpt = await invoke<string>('session_history_excerpt', { key })
    const res = await invoke<{ summary: string; summaryAt: number }>('session_history_summarize', {
      key, text: redactSecrets(excerpt).text,
    })
    patch(key, res)
  }, [patch])

  // ── Cloud sync (opt-in) ─────────────────────────────────────────────────────

  const apiUrl = auth?.apiUrl
  const token = auth?.token
  const url = apiUrl ? `${apiUrl}/api/orquesta-cli/session-history` : null

  useEffect(() => { sent.current.clear(); setRemote([]) }, [url, token])

  useEffect(() => {
    if (!syncOn || !url || !token || !loaded) return
    let stopped = false
    const run = async () => {
      try {
        const rows = changedRows(toSyncRows(local), sent.current)
        for (let i = 0; i < rows.length && !stopped; i += SYNC_BATCH) {
          const batch = rows.slice(i, i + SYNC_BATCH)
          await hostedFetch({
            url, token, method: 'POST',
            body: { device_id: deviceId(), device_name: host.current, sessions: batch },
          })
          for (const r of batch) sent.current.set(r.key, JSON.stringify(r))
        }
        if (stopped) return
        const res = await hostedFetch<{ sessions?: RemoteRow[] }>({ url: `${url}?exclude=${deviceId()}`, token })
        if (stopped) return
        setRemote((res?.sessions ?? []).map(fromRemoteRow))
        setSyncError(null)
      } catch (e) {
        if (!stopped) setSyncError(message(e))
      }
    }
    // Debounced: marking five cards in a row is one request.
    const timer = setTimeout(run, 1_500)
    return () => { stopped = true; clearTimeout(timer) }
  }, [syncOn, url, token, loaded, local])

  /** Turning sync off also deletes what this computer had uploaded. */
  const setSync = useCallback(async (on: boolean) => {
    setSyncError(null)
    if (!on) {
      setSyncOn(false)
      localStorage.removeItem(SYNC_KEY)
      setRemote([])
      sent.current.clear()
      if (url && token) {
        try {
          await hostedFetch({ url: `${url}?device=${deviceId()}`, token, method: 'DELETE' })
        } catch (e) {
          setSyncError(`Sync is off, but the cloud copy was not deleted: ${message(e)}`)
        }
      }
      return
    }
    localStorage.setItem(SYNC_KEY, '1')
    setSyncOn(true)
  }, [url, token])

  const sessions = useMemo(() => [...local, ...remote], [local, remote])
  return {
    sessions, loaded, loading, error, refresh, mark, prepare, summarize,
    sync: { available: !!url, on: syncOn, error: syncError, set: setSync },
  }
}

export type SessionHistory = ReturnType<typeof useSessionHistory>

'use client'

import { Component, type ErrorInfo, type ReactNode } from 'react'

/**
 * Contains a render failure to the panel it happened in.
 *
 * Without one, any throw while rendering unmounts the entire React tree — and
 * with it every live terminal. Change `resetKey` (e.g. the selected project) to
 * try again automatically when the data behind the panel changes.
 */
export class ErrorBoundary extends Component<
  { label: string; resetKey?: string; children: ReactNode },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null }

  static getDerivedStateFromError(error: Error) {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`[${this.props.label}] render failed:`, error, info.componentStack)
  }

  componentDidUpdate(prev: { resetKey?: string }) {
    if (this.state.error && prev.resetKey !== this.props.resetKey) this.setState({ error: null })
  }

  render() {
    const { error } = this.state
    if (!error) return this.props.children
    return (
      <div role="alert" className="flex h-full min-h-32 w-full flex-col items-center justify-center gap-2 p-4 text-center">
        <p className="text-sm text-zinc-200">{this.props.label} could not be displayed.</p>
        <p className="max-w-md break-words font-mono text-[11px] text-zinc-500">{error.message}</p>
        <button
          onClick={() => this.setState({ error: null })}
          className="rounded-md border border-white/10 bg-white/5 px-3 py-1 text-xs text-zinc-200 hover:bg-white/10"
        >
          Try again
        </button>
      </div>
    )
  }
}

'use client'

/** Last resort: names the error instead of Next's blank "client-side exception". */
export default function AppError({ error, reset }: { error: Error; reset: () => void }) {
  return (
    <div className="fixed inset-0 flex flex-col items-center justify-center gap-3 bg-zinc-950 p-6 text-center">
      <p className="text-sm text-zinc-100">Orquesta Terminal hit an error it could not recover from.</p>
      <p className="max-w-xl break-words font-mono text-xs text-zinc-500">{error.message}</p>
      <button
        onClick={reset}
        className="rounded-md border border-white/10 bg-white/5 px-3 py-1.5 text-xs text-zinc-200 hover:bg-white/10"
      >
        Reopen the workspace
      </button>
    </div>
  )
}

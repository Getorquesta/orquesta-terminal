// Is the webview painting on the CPU? See src-tauri/src/render_guard.rs.

let softwareMode: Promise<boolean> | null = null

/** Asked once: the answer is fixed for the life of the process. */
export function isSoftwareRendering(): Promise<boolean> {
  softwareMode ??= (async () => {
    if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return false
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      const d = await invoke<{ software?: boolean } | null>('render_diagnostics')
      return d?.software === true
    } catch {
      return false
    }
  })()
  return softwareMode
}

/** Mark the document so globals.css can drop looping animations. */
export async function markSoftwareRendering(): Promise<void> {
  if ('__TAURI_INTERNALS__' in window && /Linux/.test(navigator.userAgent)) {
    document.documentElement.dataset.linuxWebview = ''
  }
  if (await isSoftwareRendering()) document.documentElement.dataset.softwareRendering = ''
}

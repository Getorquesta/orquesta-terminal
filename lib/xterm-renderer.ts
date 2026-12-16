import type { Terminal } from '@xterm/xterm'
import { isSoftwareRendering } from './software-rendering'

/**
 * Which painter xterm.js uses for a pane.
 *
 * Without an addon xterm falls back to its DOM renderer, which builds a
 * `<span>` per styled run per row on every repaint. That is fine for a shell
 * echoing lines, and expensive for a TUI agent (claude, orquesta) that redraws
 * its whole frame several times a second — times however many panes the grid
 * has open. On this app it showed up as the webview process pinning a core
 * while the Rust side sat near idle.
 *
 * With a GPU, WebGL is the fastest of the three and canvas the middle ground
 * when there is no GL context to be had.
 *
 * Software rendering (Linux, src-tauri/src/render_guard.rs) inverts that order.
 * llvmpipe still hands out a WebGL2 context, so nothing throws, but every frame
 * is rasterized on the CPU and copied back. Measured in WebKitGTK with two panes
 * redrawing a TUI frame at 12 Hz: webgl 294% CPU and 187 ms p95 echo, canvas
 * 90% / 155 ms, dom 48% / 68 ms. So there the DOM renderer is the right one.
 */
export type TerminalRenderer = 'webgl' | 'canvas' | 'dom'

/**
 * Escape hatch: `localStorage.setItem('orquesta-renderer', 'canvas')` pins a
 * painter without a rebuild. Useful when a driver reports a GL context it then
 * fails to draw with — the symptom is blank panes rather than an exception, so
 * automatic detection can't catch it.
 */
const OVERRIDE_KEY = 'orquesta-renderer'

function readOverride(): TerminalRenderer | null {
  try {
    const v = localStorage.getItem(OVERRIDE_KEY)
    if (v === 'webgl' || v === 'canvas' || v === 'dom') return v
  } catch {}
  return null
}

async function attachCanvas(term: Terminal): Promise<TerminalRenderer> {
  try {
    const { CanvasAddon } = await import('@xterm/addon-canvas')
    term.loadAddon(new CanvasAddon())
    return 'canvas'
  } catch {
    return 'dom'
  }
}

/**
 * Load the best available renderer addon onto an already-`open()`ed terminal.
 *
 * Must run after `term.open()` — both addons need the element to attach their
 * canvas to. Failures are never fatal: every path ends with a working pane,
 * just a slower one. The addons are disposed along with the terminal, so
 * callers don't need to unwind anything.
 */
export async function attachRenderer(term: Terminal): Promise<TerminalRenderer> {
  const forced = readOverride()
  if (forced === 'dom') return 'dom'
  if (forced === 'canvas') return attachCanvas(term)
  if (!forced && (await isSoftwareRendering())) return 'dom'

  try {
    const { WebglAddon } = await import('@xterm/addon-webgl')
    const webgl = new WebglAddon()
    // Throws synchronously when there's no WebGL2 context to be had.
    term.loadAddon(webgl)
    // A lost context (GPU reset, driver update, the tab being backgrounded on
    // some drivers) leaves the pane frozen mid-frame. Drop to canvas rather
    // than trying to restore it, which xterm's addon deliberately doesn't do.
    webgl.onContextLoss(() => {
      try { webgl.dispose() } catch {}
      void attachCanvas(term)
    })
    return 'webgl'
  } catch {
    return attachCanvas(term)
  }
}

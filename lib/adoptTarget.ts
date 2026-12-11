/**
 * "Make agent" can keep the session on this machine (the local daemon) or move
 * it elsewhere through `orquesta-agent adopt`: the Orquesta microVM, or the
 * machine where another project's agent runs. This turns the modal's choice
 * into the `daemon:adopt` call, or says why it can't be made yet.
 */

export type AgentWhere = 'here' | 'microvm' | 'host'

/** The CLIs adopt knows; a pane's other CLIs travel as `other` (summary only). */
const ADOPT_CLIS = new Set(['claude', 'codex', 'gemini', 'kimi', 'cursor', 'kiro', 'orquesta'])

export interface AdoptForm {
  where: AgentWhere
  hostProjectId?: string
  name: string
  summary: string
}

export interface AdoptPane {
  cwd?: string
  cliType: string
  resumeId?: string
}

export interface AdoptCall {
  cwd: string
  target: string
  name?: string
  summary?: string
  cli: string
  sessionId?: string
}

/** The project name adopt would pick: the pane's folder. */
export function defaultAdoptName(cwd?: string): string {
  if (!cwd) return ''
  const parts = cwd.split(/[\\/]+/).filter(Boolean)
  return parts[parts.length - 1] || ''
}

export function buildAdoptCall(form: AdoptForm, pane: AdoptPane): { ok: true; call: AdoptCall } | { ok: false; error: string } {
  if (form.where === 'here') return { ok: false, error: 'this machine uses the local agent, not adopt' }
  if (!pane.cwd) return { ok: false, error: 'Open this pane in the project folder first: adopt moves the code of a git repo.' }
  let target: string
  if (form.where === 'microvm') target = 'microvm'
  else {
    if (!form.hostProjectId) return { ok: false, error: 'Pick the project whose machine should run it.' }
    target = `host:${form.hostProjectId}`
  }
  const summary = form.summary.trim()
  if (form.where === 'microvm' && !summary) {
    return { ok: false, error: 'The microVM starts a fresh session: write a few lines on where the work is and what comes next.' }
  }
  const cli = ADOPT_CLIS.has(pane.cliType) ? pane.cliType : 'other'
  return {
    ok: true,
    call: {
      cwd: pane.cwd,
      target,
      ...(form.name.trim() ? { name: form.name.trim() } : {}),
      ...(summary ? { summary } : {}),
      cli,
      ...(cli === 'claude' && pane.resumeId ? { sessionId: pane.resumeId } : {}),
    },
  }
}

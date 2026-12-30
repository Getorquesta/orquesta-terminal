/**
 * What every Rust command accepts, read from its signature in src-tauri/src.
 *
 * Tauri rejects a call when a required argument is missing or has the wrong
 * type, and silently ignores one it doesn't know. Neither shows up in tsc, in
 * cargo or in a mock that answers without looking — the file upload shipped
 * broken that way. `lib/ipcContract.test.ts` checks every call site against
 * this, and `tauri-mock.ts` rejects the calls the real shell would.
 */
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

export type ArgKind = 'string' | 'number' | 'boolean' | 'string[]' | 'json'
export interface ArgSpec { kind: ArgKind; optional: boolean }
export type Contract = Record<string, Record<string, ArgSpec>>

/** Filled in by Tauri, never sent by the frontend. */
const INJECTED = /^(tauri::)?(ipc::)?(AppHandle|State|Window|Webview|WebviewWindow)\b/

const camel = (name: string) => name.replace(/_(\w)/g, (_, c: string) => c.toUpperCase())

function kindOf(rust: string, where: string): ArgKind {
  if (rust === 'String') return 'string'
  if (rust === 'bool') return 'boolean'
  if (/^([ui](8|16|32|64|size)|f32|f64)$/.test(rust)) return 'number'
  if (rust === 'Vec<String>') return 'string[]'
  if (rust === 'Value') return 'json'
  throw new Error(`${where}: teach ipc-contract.ts the type ${rust}`)
}

/** Split on commas that are not inside <…>. */
function splitParams(params: string): string[] {
  const out: string[] = []
  let depth = 0
  let current = ''
  for (const c of params) {
    if (c === '<') depth++
    if (c === '>') depth--
    if (c === ',' && depth === 0) { out.push(current); current = '' } else current += c
  }
  return [...out, current].map((p) => p.trim()).filter(Boolean)
}

export function readContract(root: string): Contract {
  const dir = join(root, 'src-tauri/src')
  const sources = new Map(
    readdirSync(dir).filter((f) => f.endsWith('.rs')).map((f) => [f.slice(0, -3), readFileSync(join(dir, f), 'utf8')]),
  )
  const handler = sources.get('lib')?.match(/generate_handler!\[([\s\S]*?)\]/)?.[1]
  if (!handler) throw new Error('generate_handler! not found')

  const contract: Contract = {}
  for (const [, mod, cmd] of handler.matchAll(/^\s*(\w+)::(\w+),?\s*$/gm)) {
    const params = sources.get(mod)?.match(
      new RegExp(`#\\[tauri::command\\][^{}]*?\\bfn ${cmd}\\(([\\s\\S]*?)\\)\\s*(?:->|\\{)`),
    )?.[1]
    if (params === undefined) throw new Error(`${mod}::${cmd}: signature not found`)
    contract[cmd] = {}
    for (const param of splitParams(params)) {
      const [, name, type] = param.match(/^(\w+)\s*:\s*([\s\S]+)$/) ?? []
      if (!name) throw new Error(`${mod}::${cmd}: cannot read "${param}"`)
      if (INJECTED.test(type)) continue
      const inner = type.match(/^Option<([\s\S]+)>$/)?.[1]
      contract[cmd][camel(name)] = { kind: kindOf(inner ?? type, `${mod}::${cmd}`), optional: !!inner }
    }
  }
  return contract
}

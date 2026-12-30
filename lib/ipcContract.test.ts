import test from 'node:test'
import assert from 'node:assert/strict'
import { join, relative } from 'node:path'
import ts from 'typescript'
import { readContract, type ArgKind } from '../e2e/ipc-contract'

const ROOT = join(__dirname, '..')
const contract = readContract(ROOT)

/** Functions that hand their first argument to invoke() as the command. */
const BY_COMMAND = new Set(['invoke', 'call'])
/** …and those that take the event name, `a:b-c` for the command `a_b_c`. */
const BY_EVENT = new Set(['emit', 'emitWithAck'])
/** Not for Rust: useTauri reads it back from the call to label the answer. */
const LABELS = ['daemon_adopt.projectId']
/** Registered in Rust, but nothing in the UI calls them. */
const UNUSED = ['session_end', 'hook_status']
/** The bodies of those wrappers: the command is a variable there. */
const WRAPPERS = ['hooks/useTauri.ts', 'lib/git.ts', 'lib/sessionTransfer.ts']

function fits(checker: ts.TypeChecker, type: ts.Type, kind: ArgKind): boolean {
  if (type.flags & ts.TypeFlags.Any || kind === 'json') return true
  if (type.isUnion()) return type.types.every((t) => fits(checker, t, kind))
  if (kind === 'string') return !!(type.flags & ts.TypeFlags.StringLike)
  if (kind === 'number') return !!(type.flags & ts.TypeFlags.NumberLike)
  if (kind === 'boolean') return !!(type.flags & ts.TypeFlags.BooleanLike)
  const item = checker.getIndexTypeOfType(type, ts.IndexKind.Number)
  return !!item && fits(checker, item, 'string')
}

/** Every IPC call in `files`, and what the real shell would refuse about it. */
function check(files: string[], overrides: Record<string, string> = {}) {
  const config = ts.readConfigFile(join(ROOT, 'tsconfig.json'), ts.sys.readFile).config
  const { options } = ts.convertCompilerOptionsFromJson(config.compilerOptions, ROOT)
  const host = ts.createCompilerHost(options)
  const { readFile, fileExists } = host
  host.readFile = (f) => overrides[f] ?? readFile(f)
  host.fileExists = (f) => f in overrides || fileExists(f)
  const getSourceFile = host.getSourceFile
  host.getSourceFile = (f, target, ...rest) =>
    f in overrides ? ts.createSourceFile(f, overrides[f], target, true) : getSourceFile(f, target, ...rest)
  const program = ts.createProgram(files, options, host)
  const checker = program.getTypeChecker()
  const used = new Set<string>()
  const problems: string[] = []

  const visit = (node: ts.Node, source: ts.SourceFile, path: string): void => {
    ts.forEachChild(node, (n) => visit(n, source, path))
    if (!ts.isCallExpression(node)) return
    const callee = ts.isPropertyAccessExpression(node.expression) ? node.expression.name : node.expression
    if (!ts.isIdentifier(callee)) return
    const byEvent = BY_EVENT.has(callee.text)
    if (!byEvent && !BY_COMMAND.has(callee.text)) return

    const [name, args] = node.arguments
    const line = source.getLineAndCharacterOfPosition(node.getStart()).line + 1
    const report = (text: string) => problems.push(`${path}:${line} ${text}`)
    if (!name || !ts.isStringLiteral(name)) {
      if (!WRAPPERS.includes(path)) report(`${callee.text}: the command is not a literal`)
      return
    }
    const cmd = byEvent ? name.text.replace(/[:-]/g, '_') : name.text
    const spec = contract[cmd]
    if (!spec) return void report(`${cmd}: no such command`)
    used.add(cmd)

    // `cond ? { pin } : {}` is two calls; so is any other union.
    const type = args && checker.getTypeAtLocation(args)
    for (const shape of !type ? [undefined] : type.isUnion() ? type.types : [type]) {
      const sent = new Map((shape?.getProperties() ?? []).map((p) => [p.name, p]))
      for (const key of sent.keys()) if (!spec[key] && !LABELS.includes(`${cmd}.${key}`)) report(`${cmd}: unknown argument ${key}`)
      for (const [key, { kind, optional }] of Object.entries(spec)) {
        const prop = sent.get(key)
        if (!prop) {
          if (!optional) report(`${cmd}: missing ${key}`)
          continue
        }
        const value = checker.getTypeOfSymbolAtLocation(prop, args)
        const empty = ts.TypeFlags.Undefined | ts.TypeFlags.Null
        const parts = value.isUnion() ? value.types : [value]
        const canBeEmpty = !!(prop.flags & ts.SymbolFlags.Optional) || parts.some((t) => t.flags & empty)
        if (canBeEmpty && !optional) report(`${cmd}: ${key} is required but may be empty`)
        if (!parts.filter((t) => !(t.flags & empty)).every((t) => fits(checker, t, kind))) {
          report(`${cmd}: ${key} must be ${kind}, not ${checker.typeToString(value)}`)
        }
      }
    }
  }

  for (const file of files) {
    const source = program.getSourceFile(file)
    assert.ok(source, file)
    visit(source, source, relative(ROOT, file).replace(/\\/g, '/'))
  }
  return { used, problems }
}

test('every IPC call sends what its Rust command accepts', () => {
  const files = ['app', 'components', 'hooks', 'lib'].flatMap((d) =>
    ts.sys.readDirectory(join(ROOT, d), ['.ts', '.tsx'], ['**/*.test.ts']))
  const { used, problems } = check(files)
  assert.deepEqual(problems, [])
  // A pattern that stopped matching would pass by finding nothing.
  assert.deepEqual(Object.keys(contract).filter((c) => !used.has(c)), UNUSED)
})

test('a mismatched call is caught', () => {
  const file = join(ROOT, 'lib/__mismatch.ts').replace(/\\/g, '/')
  const { problems } = check([file], {
    [file]: `
      declare function invoke(cmd: string, args?: unknown): void
      declare const socket: { emit(event: string, data?: unknown): void }
      declare const maybe: string | null
      invoke('hosted_upload', { url: '', token: '', fileName: 'a', fileType: 'b', fileBytes: [1] })
      invoke('hosted_upload', { url: '', token: '', data: [1, 2] })
      socket.emit('session:input', { sessionId: maybe, data: 'x' })
      socket.emit('session:nope', {})
      invoke('git_diff', { cwd: '', base: undefined })
    `,
  })
  assert.deepEqual(problems.map((p) => p.replace(/^\S+ /, '')), [
    'hosted_upload: unknown argument fileName',
    'hosted_upload: unknown argument fileType',
    'hosted_upload: unknown argument fileBytes',
    'hosted_upload: missing data',
    'hosted_upload: data must be string, not number[]',
    'session_input: sessionId is required but may be empty',
    'session_nope: no such command',
  ])
})

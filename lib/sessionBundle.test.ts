// Run with `npm test` (node:test via tsx). Fake credentials are assembled from
// pieces so no secret-shaped literal sits in the repo.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  redactSecrets, defaultCwdTarget, rewriteTranscriptCwd, claudeConversations,
  buildBundle, parseBundle, bundleFolders, applyFolderMap, bundleFileName, BUNDLE_FORMAT,
} from './sessionBundle'

const x = (n: number) => 'a1B2c3D4e5'.repeat(Math.ceil(n / 10)).slice(0, n)
const ID1 = '1cfc4cef-d375-433e-bb66-3d4542211c57'
const ID2 = '3f2b8c1e-9a4d-4e7b-8c2a-1d5e6f7a8b9c'

test('redacts known credential formats', () => {
  const secrets: Array<[string, string]> = [
    ['sk-' + 'ant-api03-' + x(40), 'anthropic'],
    ['sk-' + 'proj-' + x(40), 'openai'],
    ['gh' + 'p_' + x(36), 'github'],
    ['github' + '_pat_' + x(50), 'github'],
    ['AK' + 'IA' + 'ABCDEFGHIJKLMNOP', 'aws'],
    ['xo' + 'xb-' + x(30), 'slack'],
    ['sk' + '_live_' + x(24), 'stripe'],
    ['AI' + 'za' + x(35), 'google'],
    ['np' + 'm_' + x(36), 'npm'],
    ['oa' + 't_' + x(32), 'orquesta'],
    ['ocl' + 't_' + x(32), 'orquesta'],
    ['ey' + 'J' + x(20) + '.ey' + 'J' + x(20) + '.' + x(20), 'jwt'],
  ]
  for (const [s, kind] of secrets) {
    const r = redactSecrets(`before ${s} after`)
    assert.equal(r.text, `before [REDACTED:${kind}] after`, kind)
    assert.equal(r.count, 1, kind)
  }
})

test('redacts private keys, bearer headers, url passwords, assignments', () => {
  const pem = '-----BEGIN OPENSSH ' + 'PRIVATE KEY-----\\nabc\\ndef\\n-----END OPENSSH ' + 'PRIVATE KEY-----'
  assert.equal(redactSecrets(`k=${pem};`).text, 'k=[REDACTED:private-key];')
  assert.equal(redactSecrets('Authorization: Bearer ' + x(30)).text, 'Authorization: Bearer [REDACTED:bearer]')
  assert.equal(
    redactSecrets('postgres://app:' + 'hunter2pass' + '@db:5432/x').text,
    'postgres://app:[REDACTED:url-password]@db:5432/x',
  )
  assert.equal(redactSecrets('export DB_PASSWORD=' + 'correcthorse').text, 'export DB_PASSWORD=[REDACTED:assignment]')
  assert.equal(redactSecrets('MY_API_KEY="' + 'abcdef123"').text, 'MY_API_KEY="[REDACTED:assignment]"')
  // JSON-escaped inside a .jsonl string.
  assert.equal(
    redactSecrets('{"text":"{\\"password\\":\\"' + 'hunter22' + '\\"}"}').text,
    '{"text":"{\\"password\\":\\"[REDACTED:field]\\"}"}',
  )
})

test('redaction keeps jsonl valid and leaves ordinary text alone', () => {
  const line = JSON.stringify({ message: { content: 'use token ' + 'gh' + 'o_' + x(36) + ' and TOKEN=' + 'abcdefgh' } })
  const r = redactSecrets(line)
  assert.equal(r.count, 2)
  assert.doesNotThrow(() => JSON.parse(r.text))
  const plain = 'git commit -m "task-1234 fix"; MAX_TOKENS=4096; see https://example.com/a@b'
  assert.deepEqual(redactSecrets(plain), { text: plain, count: 0 })
  // Never redacted twice.
  assert.equal(redactSecrets(r.text).count, 0)
})

test('maps folders under the old home to this home', () => {
  assert.equal(defaultCwdTarget('/home/kai/repo/app', '/home/kai', '/Users/oscar'), '/Users/oscar/repo/app')
  assert.equal(defaultCwdTarget('/home/kai', '/home/kai', '/Users/oscar'), '/Users/oscar')
  assert.equal(defaultCwdTarget('/home/kai/r', '/home/kai', 'C:\\Users\\oscar'), 'C:\\Users\\oscar\\r')
  assert.equal(defaultCwdTarget('C:\\Users\\o\\r\\x', 'C:\\Users\\o', '/home/k'), '/home/k/r/x')
  assert.equal(defaultCwdTarget('/home/kaiser/r', '/home/kai', '/h'), '/home/kaiser/r')
  assert.equal(defaultCwdTarget('/srv/app', '/home/kai', '/h'), '/srv/app')
  assert.equal(defaultCwdTarget('/srv/app', undefined, '/h'), '/srv/app')
})

test('rewrites transcript cwd fields, including sub-folders', () => {
  const lines = [
    { type: 'user', cwd: '/home/kai/repo', message: 'cd /home/kai/repo' },
    { type: 'user', cwd: '/home/kai/repo/sub/dir' },
    { type: 'user', cwd: '/home/kai/repo2' },
  ].map((l) => JSON.stringify(l)).join('\n')
  const out = rewriteTranscriptCwd(lines, '/home/kai/repo', '/Users/o/repo').split('\n').map((l) => JSON.parse(l))
  assert.equal(out[0].cwd, '/Users/o/repo')
  assert.equal(out[0].message, 'cd /home/kai/repo')
  assert.equal(out[1].cwd, '/Users/o/repo/sub/dir')
  assert.equal(out[2].cwd, '/home/kai/repo2')
  const win = rewriteTranscriptCwd(lines, '/home/kai/repo', 'C:\\r').split('\n').map((l) => JSON.parse(l))
  assert.equal(win[0].cwd, 'C:\\r')
  assert.equal(win[1].cwd, 'C:\\r\\sub\\dir')
})

const state = {
  cells: [
    { id: 'c1', cliType: 'claude', cwd: '/home/kai/repo', resumeId: ID1, worktree: { path: '/home/kai/repo' } },
    { id: 'c2', cliType: 'shell', cwd: '/srv/app' },
    { id: 'c3', cliType: 'claude', resumeId: ID2 },
    { id: 'c4', cliType: 'claude', resumeId: 'not-a-uuid' },
  ],
  layouts: { lg: [] },
}

test('picks the claude conversations to carry', () => {
  assert.deepEqual(claudeConversations(state).map((c) => c.conversationId), [ID1, ID2])
})

test('bundle round trip: redacted, validated, folder-mapped', () => {
  const secret = 'sk-' + 'ant-' + x(30)
  const { json, bundle } = buildBundle({
    name: 'qa', createdAt: 1, state, home: '/home/kai', now: 5,
    scrollback: { c2: `$ echo ${secret}` },
    transcripts: [
      { conversationId: ID1, cwd: '/home/kai/repo', content: JSON.stringify({ cwd: '/home/kai/repo', t: secret }) },
      { conversationId: ID2, cwd: '/home/kai', content: JSON.stringify({ cwd: '/home/kai' }) },
    ],
  })
  assert.equal(bundle.redactions, 2)
  assert.ok(!json.includes(secret))

  const parsed = parseBundle(json)
  assert.equal(parsed.format, BUNDLE_FORMAT)
  assert.deepEqual(bundleFolders(parsed), ['/home/kai', '/home/kai/repo', '/srv/app'])

  const map = Object.fromEntries(bundleFolders(parsed).map((f) => [f, defaultCwdTarget(f, parsed.home, '/Users/o')]))
  const { state: next, transcripts } = applyFolderMap(parsed, map)
  const cells = next.cells as Array<{ id: string; cwd?: string; worktree?: unknown }>
  assert.equal(cells[0].cwd, '/Users/o/repo')
  assert.equal(cells[0].worktree, undefined)
  assert.equal(cells[1].cwd, '/srv/app')
  assert.equal(cells[2].cwd, undefined)
  assert.equal(transcripts[0].target, '/Users/o/repo')
  assert.equal(JSON.parse(transcripts[0].content).cwd, '/Users/o/repo')
  // A pane with no folder runs in home: target left to the backend (home).
  assert.equal(transcripts[1].target, undefined)
  assert.equal(JSON.parse(transcripts[1].content).cwd, '/Users/o')
})

test('rejects files that are not bundles', () => {
  assert.throws(() => parseBundle('nope'), /invalid JSON/)
  assert.throws(() => parseBundle('{"format":"x"}'), /Not an Orquesta/)
  assert.throws(() => parseBundle(JSON.stringify({ format: BUNDLE_FORMAT, version: 99 })), /newer/)
  assert.throws(() => parseBundle(JSON.stringify({ format: BUNDLE_FORMAT, version: 1, snapshot: {} })), /no panes/)
  const bad = parseBundle(JSON.stringify({
    format: BUNDLE_FORMAT, version: 1,
    snapshot: { name: 'n', state: { cells: [{ id: 'a' }, null], layouts: {} } },
    transcripts: [{ conversationId: '../../x', cwd: '/', content: '' }, { conversationId: ID1, cwd: '/', content: '{}' }],
  }))
  assert.equal(bad.snapshot.state.cells.length, 1)
  assert.deepEqual(bad.transcripts.map((t) => t.conversationId), [ID1])
})

test('file name', () => {
  assert.equal(bundleFileName('My Session #2'), 'my-session-2.orqsession')
  assert.equal(bundleFileName('  '), 'session.orqsession')
})

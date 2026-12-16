import assert from 'node:assert/strict'
import { test } from 'node:test'
import { plainText,
  bestRecap, canResume, filterSessions, groupByDay, listProjects, nextStep, statusOf, type HistorySession,
} from './history'
import { changedRows, fromRemoteRow, toSyncRows } from './historySync'

const NOW = new Date(2026, 11, 16, 15, 0).getTime()
const HOUR = 3_600_000

function session(over: Partial<HistorySession> = {}): HistorySession {
  const key = over.key ?? 'claude:a'
  return {
    key, cli: 'claude', id: key.split(':')[1], cwd: '/srv/app', project: '/srv/app', title: 'Login fix',
    firstPrompt: 'Fix the login', lastPrompt: 'Fix the login', lastAnswer: 'Fixed.', recap: '', recapAt: 0,
    startedAt: NOW - 2 * HOUR, lastActivity: NOW - HOUR, automated: false, prUrl: '', available: true,
    mark: null, markAt: 0, summary: '', summaryAt: 0, ...over,
  }
}

test('finds the next step in recaps, in Spanish and English', () => {
  assert.equal(nextStep('Ya está en local. Siguiente paso: decide si lo subo.'), 'Siguiente paso: decide si lo subo.')
  assert.equal(nextStep('Los menús están listos. Falta que me digas si los subo.'), 'Falta que me digas si los subo.')
  assert.equal(nextStep('It is live. Next, try it in the app.'), 'Next, try it in the app.')
  assert.equal(nextStep('Ya funciona. Ahora cancela las dos reservas.'), 'Ahora cancela las dos reservas.')
  assert.equal(nextStep('Tests pass. Next step: your OK to push.'), 'Next step: your OK to push.')
  assert.equal(nextStep('Login works; next: deploy it.'), 'Next: deploy it.')
})

test('a finished recap has no next step', () => {
  for (const text of [
    'Todo desplegado y verificado.', 'Se arregló el login. No queda nada pendiente.', 'Shipped. Nothing left to do.',
    'Ya está subido. Lo siguiente es cerrar esta sesión.', 'Added pagination with a next button.',
  ]) assert.equal(nextStep(text), null, text)
})

test('a recap older than the last work is stale and stops suggesting', () => {
  const s = session({ recap: 'Done. Next: deploy.', recapAt: NOW - 2 * HOUR })
  assert.equal(bestRecap(s)?.stale, true)
  assert.equal(statusOf(s, NOW), 'none')
  assert.equal(statusOf({ ...s, recapAt: NOW }, NOW), 'pending')
  // A newer on-demand summary wins over the recap.
  assert.equal(bestRecap({ ...s, summary: 'All shipped.', summaryAt: NOW })?.text, 'All shipped.')
})

test('a session left on a question is pending, until it is marked done', () => {
  const s = session({ lastAnswer: 'Listo en local. ¿Lo subo a producción?' })
  assert.equal(statusOf(s, NOW), 'pending')
  const done = { ...s, mark: 'done' as const, markAt: NOW }
  assert.equal(statusOf(done, NOW), 'done')
  assert.equal(statusOf({ ...done, lastActivity: NOW + HOUR }, NOW + HOUR), 'pending')
  assert.equal(statusOf({ ...s, automated: true }, NOW), 'none')
  assert.equal(statusOf(s, NOW + 60 * 24 * HOUR), 'none')
})

test('groups by calendar day', () => {
  const at = (day: number, hour: number) => new Date(2026, 11, day, hour).getTime()
  const groups = groupByDay([
    session({ key: 'c:old', lastActivity: at(1, 12) }), session({ key: 'c:today', lastActivity: at(16, 0) }),
    session({ key: 'c:yesterday', lastActivity: at(15, 23) }), session({ key: 'c:week', lastActivity: at(10, 9) }),
  ], NOW)
  assert.deepEqual(groups.map((g) => [g.label, g.sessions.map((s) => s.id)]), [
    ['Today', ['today']], ['Yesterday', ['yesterday']], ['Last 7 days', ['week']], ['Earlier', ['old']],
  ])
})

test('filters by project, words without accents, and hides automated runs', () => {
  const all = [
    session({ key: 'c:1', title: 'Sesión de facturación' }),
    session({ key: 'c:2', project: '/srv/other' }),
    session({ key: 'c:3', automated: true }),
  ]
  const ids = (f: object) => filterSessions(
    all, { project: null, pendingOnly: false, automated: false, query: '', ...f }, NOW).map((s) => s.id)
  assert.deepEqual(ids({}), ['1', '2'])
  assert.deepEqual(ids({ automated: true }), ['1', '2', '3'])
  assert.deepEqual(ids({ project: '/srv/other' }), ['2'])
  assert.deepEqual(ids({ query: 'FACTURACION sesion' }), ['1'])
})

test('projects that share a name show their parent', () => {
  const names = listProjects([
    session({ key: 'c:1', project: '/a/web' }), session({ key: 'c:2', project: '/b/web' }), session({ key: 'c:3', project: '/b/api' }),
  ], NOW).map((p) => p.name).sort()
  assert.deepEqual(names, ['a/web', 'api', 'b/web'])
})

test('sync sends a card, redacted, and never prompts, answers or automated runs', () => {
  const key = 'sk-ant-' + 'a'.repeat(40)
  const rows = toSyncRows([
    session({ recap: `Rotated ${key}. Next: deploy.`, recapAt: NOW, firstPrompt: 'PROMPT', lastPrompt: 'PROMPT', lastAnswer: 'ANSWER' }),
    session({ key: 'c:auto', automated: true }),
  ], NOW)
  assert.equal(rows.length, 1)
  assert.doesNotMatch(JSON.stringify(rows), /sk-ant-a|PROMPT|ANSWER/)
  assert.equal(rows[0].next_step, 'Next: deploy.')
  assert.equal(changedRows(rows, new Map([[rows[0].key, JSON.stringify(rows[0])]])).length, 0)

  const remote = fromRemoteRow({ ...rows[0], device_id: 'd', device_name: 'Laptop' })
  assert.equal(statusOf(remote, NOW), 'pending')
  assert.equal(canResume(remote), false)
})

test('plainText drops markdown marks and leaves globs alone', () => {
  assert.equal(plainText('## Done\n**Own user:** `kai` runs src/**'), 'Done\nOwn user: kai runs src/**')
})

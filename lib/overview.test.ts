import { test } from 'node:test'
import assert from 'node:assert/strict'
import { ago, buildOverview, sameQueue, screenTail, type OverviewPane } from './overview'
import type { QueueState } from './agentQueue'

const pane = (id: string, state?: QueueState, since = 0): OverviewPane => ({
  id, name: id, cliType: 'claude', status: 'idle', queue: state ? { state, since } : undefined,
})

test('sorts sessions by who has to move next', () => {
  const o = buildOverview([pane('q'), pane('d', 'done', 1), pane('w1', 'working', 1), pane('b', 'blocked', 9), pane('w2', 'working', 5), pane('i', 'idle')])
  assert.deepEqual(o.needsYou.map((p) => p.id), ['b', 'd'])
  assert.deepEqual(o.working.map((p) => p.id), ['w2', 'w1'])
  assert.deepEqual(o.quiet.map((p) => p.id), ['q', 'i'])
})

test('the one waiting longest comes first', () => {
  const o = buildOverview([pane('new', 'blocked', 9), pane('old', 'blocked', 2)])
  assert.deepEqual(o.needsYou.map((p) => p.id), ['old', 'new'])
})

test('screenTail drops the blank rows and keeps the end', () => {
  assert.equal(screenTail('a\nb  \nc\n\n   \n', 2), 'b\nc')
  assert.equal(screenTail('   \n'), '')
})

test('sameQueue compares by value', () => {
  assert.ok(sameQueue({ state: 'done', since: 1 }, { state: 'done', since: 1 }))
  assert.ok(sameQueue(undefined, undefined))
  assert.ok(!sameQueue({ state: 'done', since: 1 }, { state: 'done', since: 1, note: 'x' }))
})

test('ago', () => {
  assert.equal(ago(0, 30_000), 'just now')
  assert.equal(ago(0, 5 * 60_000), '5 min')
  assert.equal(ago(0, 3 * 3_600_000), '3 h')
  assert.equal(ago(0, 50 * 3_600_000), '2 d')
})

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { buildAdoptCall, defaultAdoptName } from './adoptTarget'

const pane = { cwd: '/home/me/code/shop', cliType: 'claude', resumeId: '0b6f8c1e-1111-4222-8333-944455556666' }

test('default name is the folder', () => {
  assert.equal(defaultAdoptName('/home/me/code/shop/'), 'shop')
  assert.equal(defaultAdoptName('C:\\Users\\me\\shop'), 'shop')
  assert.equal(defaultAdoptName(undefined), '')
})

test('microVM needs a summary', () => {
  const r = buildAdoptCall({ where: 'microvm', name: 'shop', summary: '  ' }, pane)
  assert.equal(r.ok, false)
})

test('microVM call carries the claude session', () => {
  const r = buildAdoptCall({ where: 'microvm', name: ' shop ', summary: 'Checkout half done' }, pane)
  assert.ok(r.ok)
  if (r.ok) assert.deepEqual(r.call, { cwd: pane.cwd, target: 'microvm', name: 'shop', summary: 'Checkout half done', cli: 'claude', sessionId: pane.resumeId })
})

test('another machine needs a project and no summary', () => {
  assert.equal(buildAdoptCall({ where: 'host', name: '', summary: '' }, pane).ok, false)
  const r = buildAdoptCall({ where: 'host', hostProjectId: 'p-1', name: '', summary: '' }, pane)
  assert.ok(r.ok)
  if (r.ok) assert.deepEqual(r.call, { cwd: pane.cwd, target: 'host:p-1', cli: 'claude', sessionId: pane.resumeId })
})

test('a shell pane travels as other, without a session id', () => {
  const r = buildAdoptCall({ where: 'host', hostProjectId: 'p-1', name: '', summary: 'x' }, { ...pane, cliType: 'shell' })
  assert.ok(r.ok)
  if (r.ok) { assert.equal(r.call.cli, 'other'); assert.equal(r.call.sessionId, undefined) }
})

test('no folder, no adopt; here is not adopt', () => {
  assert.equal(buildAdoptCall({ where: 'microvm', name: '', summary: 'x' }, { cliType: 'claude' }).ok, false)
  assert.equal(buildAdoptCall({ where: 'here', name: '', summary: '' }, pane).ok, false)
})

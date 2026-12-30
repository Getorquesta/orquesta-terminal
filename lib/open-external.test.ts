import { test } from 'node:test'
import assert from 'node:assert/strict'
import { isScriptHref } from './open-external'

test('script links are recognised however they are spelled', () => {
  for (const href of ['javascript:void 0', 'JavaScript:void 0', ' javascript:void 0', 'java\nscript:void 0', 'data:text/html,x', 'vbscript:x']) {
    assert.equal(isScriptHref(href), true, JSON.stringify(href))
  }
  for (const href of ['https://example.com/?q=javascript:x', 'mailto:a@example.com', '/dashboard', '#top', '', 'http://[bad']) {
    assert.equal(isScriptHref(href), false, JSON.stringify(href))
  }
})

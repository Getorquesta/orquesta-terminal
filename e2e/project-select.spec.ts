import { test, expect, type Page } from '@playwright/test'
import { TAURI_MOCK_SCRIPT } from './tauri-mock'

/**
 * Picking a project in a pane's panel took the whole app down ("Application
 * error: a client-side exception has occurred"): the cloud answers tasks with
 * `source: 'ticket'`, which the panel had no style for, and team-chat messages
 * written by an agent carry `author_id: null` by design.
 */

const AUTH = {
  apiUrl: 'https://cloud.test',
  token: 'test-token',
  organizationName: 'Test',
  userId: 'u1',
  projects: [{ id: 'p1', name: 'Alpha' }, { id: 'p2', name: 'Beta' }],
}

const HOSTED = {
  tasks: [
    { id: 't1', source: 'ticket', title: 'A support ticket' },
    { id: 't2', source: 'from-the-future', title: 'A source this build never heard of' },
  ],
  messages: [
    {
      id: 'm1', author_id: null, author_kind: 'agent', content: 'Hello from the agent',
      created_at: '2026-12-01T10:00:00Z', author: { id: null, full_name: 'orquesta', email: null },
    },
  ],
  channels: [],
  prompts: [],
}

async function boot(page: Page): Promise<string[]> {
  const errors: string[] = []
  page.on('pageerror', (e) => errors.push(e.message))
  await page.addInitScript(TAURI_MOCK_SCRIPT)
  await page.addInitScript(([auth, hosted]) => {
    localStorage.setItem('orquesta-hosted-auth', JSON.stringify(auth))
    ;(window as unknown as { __tauriSet: (c: string, v: unknown) => void }).__tauriSet('hosted_proxy', hosted)
  }, [AUTH, HOSTED] as const)
  await page.goto('/')
  await page.waitForSelector('header', { state: 'visible' })
  await page.locator('button', { hasText: 'Add' }).first().click()
  return errors
}

test('picking a project with ticket tasks keeps the app alive', async ({ page }) => {
  const errors = await boot(page)
  await page.locator('[title^="Panel: tasks"]').first().click()
  await page.locator('button', { hasText: 'Alpha' }).first().click()

  await expect(page.getByText('A support ticket')).toBeVisible()
  await expect(page.getByText('A source this build never heard of')).toBeVisible()
  expect(errors).toEqual([])
})

test('a chat message written by an agent renders', async ({ page }) => {
  const errors = await boot(page)
  await page.locator('[title^="Panel: tasks"]').first().click()
  await page.locator('button', { hasText: 'Alpha' }).first().click()
  await page.getByRole('button', { name: 'Chat', exact: true }).click()

  await expect(page.getByText('Hello from the agent')).toBeVisible()
  expect(errors).toEqual([])
})

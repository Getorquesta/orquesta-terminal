import { test, expect, type Page } from '@playwright/test'
import { TAURI_MOCK_SCRIPT } from './tauri-mock'

type Win = { __tauriSet: (c: string, v: unknown) => void; __tauriCalls: Array<{ cmd: string; args: Record<string, unknown> }> }

const HOUR = 3_600_000
const ID = '1cfc4cef-d375-433e-bb66-3d4542211c57'

function sessions() {
  const now = Date.now()
  const base = {
    cli: 'claude', cwd: '/srv/app', project: '/srv/app', firstPrompt: 'Fix the login', lastPrompt: 'Fix the login',
    lastAnswer: 'Fixed.', recap: '', recapAt: 0, startedAt: now, lastActivity: now, automated: false, prUrl: '',
    available: true, mark: null, markAt: 0, summary: '', summaryAt: 0,
  }
  return [
    { ...base, key: `claude:${ID}`, id: ID, title: 'Login fix', recap: 'Login works. Next: deploy it.', recapAt: now },
    { ...base, key: 'codex:cx1', cli: 'codex', id: 'cx1', title: 'Review billing', cwd: '/srv/billing', project: '/srv/billing', lastActivity: now - 24 * HOUR },
    { ...base, key: 'claude:gone', id: 'gone', title: 'Deleted one', available: false, lastActivity: now - 20 * 24 * HOUR },
    { ...base, key: 'claude:bot', id: 'bot', title: 'Nightly job', automated: true },
  ]
}

async function open(page: Page, auth = false) {
  await page.addInitScript(TAURI_MOCK_SCRIPT)
  await page.addInitScript(([list, signedIn]) => {
    (window as unknown as Win).__tauriSet('session_history_list', { sessions: list, host: 'desk' })
    if (signedIn) {
      localStorage.setItem('orquesta-hosted-auth', JSON.stringify({
        apiUrl: 'https://cloud.test', token: 'test-token', projects: [{ id: 'p1', name: 'Alpha' }],
      }))
    }
  }, [sessions(), auth] as const)
  await page.goto('/')
  await page.getByTestId('history-toggle').click()
  await expect(page.getByTestId('history-card')).toHaveCount(3)
}

const calls = (page: Page, cmd: string) =>
  page.evaluate((c) => (window as unknown as Win).__tauriCalls.filter((x) => x.cmd === c).map((x) => x.args), cmd)
const card = (page: Page, title: string) => page.getByTestId('history-card').filter({ hasText: title })

test('groups by day, filters by project, pending and search', async ({ page }) => {
  await open(page)
  await expect(page.getByTestId('history-panel').locator('h3')).toHaveText(['Today', 'Yesterday', 'Earlier'])

  await page.getByRole('navigation', { name: 'Projects' }).getByText('billing').click()
  await expect(page.getByTestId('history-card')).toHaveCount(1)

  await page.getByTestId('history-pending').click()
  await expect(page.getByTestId('history-card')).toHaveCount(1)
  await expect(card(page, 'Login fix')).toContainText('Next: deploy it.')

  await page.getByText('All sessions').click()
  await page.getByLabel('Search sessions').fill('billing')
  await expect(page.getByTestId('history-card')).toHaveCount(1)
  await page.getByLabel('Search sessions').fill('')
  await page.getByText('Show automated').click()
  await expect(page.getByTestId('history-card')).toHaveCount(4)
})

test('marks a pending session as done', async ({ page }) => {
  await open(page)
  await card(page, 'Login fix').getByRole('button', { name: 'Mark done' }).click()
  await expect(page.getByTestId('history-pending')).toContainText('0')
  expect(await calls(page, 'session_history_mark')).toEqual([{ key: `claude:${ID}`, status: 'done' }])
})

test('reopens a session in its folder, then points at the open pane', async ({ page }) => {
  await open(page)
  await expect(card(page, 'Deleted one').getByRole('button', { name: 'Reopen' })).toHaveCount(0)
  await card(page, 'Review billing').getByRole('button', { name: 'Reopen' }).click()
  await expect(page.getByTestId('history-panel')).toHaveCount(0)
  await expect.poll(async () => JSON.stringify(await calls(page, 'session_start'))).toContain('cx1')
  const start = JSON.stringify(await calls(page, 'session_start'))
  expect(start).toContain('codex')
  expect(start).toContain('/srv/billing')

  await page.getByTestId('history-toggle').click()
  await card(page, 'Review billing').getByRole('button', { name: 'Go to pane' }).click()
  await expect(page.getByTestId('history-panel')).toHaveCount(0)
})

test('summarizes only on click', async ({ page }) => {
  await open(page)
  expect(await calls(page, 'session_history_summarize')).toHaveLength(0)
  await page.evaluate(() => {
    const w = window as unknown as Win
    w.__tauriSet('session_history_excerpt', 'key sk-ant-' + 'a'.repeat(40))
    w.__tauriSet('session_history_summarize', { summary: 'Billing reviewed. Nothing left.', summaryAt: Date.now() })
  })
  await card(page, 'Review billing').getByRole('button', { name: 'Summarize' }).click()
  await expect(card(page, 'Review billing')).toContainText('Billing reviewed. Nothing left.')
  expect(JSON.stringify(await calls(page, 'session_history_summarize'))).toContain('REDACTED')
})

test('cloud sync is off until asked for, and shows other computers', async ({ page }) => {
  await open(page, true)
  const history = async () => (await calls(page, 'hosted_proxy')).filter((c) => String(c.url).includes('session-history'))
  expect(await history()).toHaveLength(0)
  await page.evaluate(() => (window as unknown as Win).__tauriSet('hosted_proxy', {
    sessions: [{
      device_id: 'd2', device_name: 'laptop', key: 'claude:z', cli: 'claude', project: '/home/me/site', cwd: '/home/me/site',
      title: 'From the laptop', recap: 'Done there.', next_step: null, status: 'none', started_at: Date.now(), last_activity: Date.now(),
    }],
  }))
  await page.getByText('Sync recaps to cloud').click()
  await expect(card(page, 'From the laptop')).toContainText('on laptop')
  await expect(card(page, 'From the laptop').getByRole('button', { name: 'Reopen' })).toHaveCount(0)
  const post = (await history()).find((c) => c.method === 'POST')
  expect(JSON.stringify(post)).toContain('Login fix')
  expect(JSON.stringify(post)).not.toContain('Nightly job')

  await page.getByText('Sync recaps to cloud').click()
  await expect(card(page, 'From the laptop')).toHaveCount(0)
  await expect.poll(async () => (await history()).some((c) => c.method === 'DELETE')).toBe(true)
})

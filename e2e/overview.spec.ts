import { test, expect, type Page } from '@playwright/test'
import { TAURI_MOCK_SCRIPT } from './tauri-mock'

type W = Window & {
  __tauriCalls: { cmd: string; args: Record<string, unknown> }[]
  __tauriEmit: (event: string, payload: unknown) => void
}

test.beforeEach(async ({ page }) => {
  await page.addInitScript(TAURI_MOCK_SCRIPT)
  await page.goto('/')
})

async function openPane(page: Page, n: number) {
  await page.locator('button', { hasText: 'Add Terminal' }).first().click()
  await expect.poll(() => sessionIds(page).then((s) => s.length), { timeout: 15_000 }).toBe(n)
}

const sessionIds = (page: Page) => page.evaluate(() => [...new Set(
  ((window as unknown as W).__tauriCalls || []).filter((c) => c.cmd === 'session_start')
    .map((c) => JSON.stringify(c.args).match(/"sessionId":"([^"]+)"/)?.[1] ?? ''))])

const say = (page: Page, sessionId: string, data: string) => page.evaluate(([id, d]) =>
  (window as unknown as W).__tauriEmit('session:output', { sessionId: id, data: d }), [sessionId, data] as const)

test('an empty workspace says so', async ({ page }) => {
  await page.getByTestId('overview-toggle').click()
  await expect(page.getByText('No terminals open yet.')).toBeVisible()
  await expect(page.getByTestId('status-sessions')).toHaveCount(0)
})

test('sorts sessions by who has to move next and shows their real screen', async ({ page }) => {
  await openPane(page, 1)
  await openPane(page, 2)
  await openPane(page, 3)
  const [a, b, c] = await sessionIds(page)
  // OSC 7501 is how a program reports its own turn.
  await say(page, a, '\x1b]7501;state=blocked:msg=RGVwbG95IHRvIHN0YWdpbmc/\x07Ready to deploy. Continue? (y/n)\r\n')
  await say(page, b, '\x1b]7501;state=working\x07Running the test suite\r\n')
  await say(page, c, 'plain shell output\r\n')

  await expect(page.getByTestId('status-sessions')).toContainText('1 working')
  await expect(page.getByTestId('status-sessions')).toContainText('1 needs you')

  await page.getByTestId('status-sessions').click()
  const needs = page.getByTestId('overview-needs')
  await expect(needs.getByTestId('overview-card')).toHaveCount(1)
  await expect(needs).toContainText('Ready to deploy. Continue? (y/n)')
  await expect(needs).toContainText('Deploy to staging?')
  await expect(page.getByTestId('overview-working')).toContainText('Running the test suite')
  await expect(page.getByTestId('overview-quiet')).toContainText('plain shell output')
  if (process.env.SHOT) await page.screenshot({ path: process.env.SHOT })

  // The panes behind it are never torn down, and a card leads to its terminal.
  await expect(page.locator('.xterm')).toHaveCount(3)
  await needs.getByTestId('overview-card').click()
  await expect(page.getByTestId('agent-overview')).toHaveCount(0)
  expect((await sessionIds(page)).length).toBe(3)
})

test('Escape closes it, and it replaces the board instead of opening under it', async ({ page }) => {
  await page.getByTestId('board-toggle').click()
  await page.getByTestId('overview-toggle').click()
  await expect(page.getByTestId('agent-overview')).toBeVisible()
  await expect(page.getByTestId('board-toggle')).toHaveAttribute('aria-pressed', 'false')
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('agent-overview')).toHaveCount(0)
})

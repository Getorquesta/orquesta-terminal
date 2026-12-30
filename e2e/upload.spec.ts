import { test, expect, type Page } from '@playwright/test'
import { TAURI_MOCK_SCRIPT } from './tauri-mock'

/** Uploading to a project's files failed on every file: the call named its arguments differently from Rust. */

const AUTH = {
  apiUrl: 'https://cloud.test', token: 'test-token', organizationName: 'Test', userId: 'u1',
  projects: [{ id: 'p1', name: 'Alpha' }, { id: 'p2', name: 'Beta' }],
}

type Win = {
  __tauriSet: (cmd: string, value: unknown) => void
  __tauriCalls: Array<{ cmd: string; args: Record<string, unknown> }>
  __TAURI_INTERNALS__: { invoke: (cmd: string, args: unknown) => Promise<unknown> }
}

async function openFiles(page: Page) {
  await page.addInitScript(TAURI_MOCK_SCRIPT)
  await page.addInitScript((auth) => {
    localStorage.setItem('orquesta-hosted-auth', JSON.stringify(auth))
    ;(window as unknown as Win).__tauriSet('hosted_proxy', { attachments: [] })
    ;(window as unknown as Win).__tauriSet('hosted_upload', {
      attachment: { id: 'a1', file_name: 'from-server.png', file_size: 264, file_url: 'https://cloud.test/a1', created_at: new Date().toISOString() },
    })
  }, AUTH)
  await page.goto('/')
  await page.waitForSelector('header', { state: 'visible' })
  await page.locator('button', { hasText: 'Add' }).first().click()
  await page.locator('[title^="Panel: tasks"]').first().click()
  await page.locator('button', { hasText: 'Alpha' }).first().click()
  await page.getByRole('button', { name: 'Files', exact: true }).click()
}

const uploads = (page: Page) => page.evaluate(() =>
  (window as unknown as Win).__tauriCalls.filter((c) => c.cmd === 'hosted_upload').map((c) => c.args))

test('a binary file is sent whole', async ({ page }) => {
  await openFiles(page)
  const png = Buffer.concat([Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'), Buffer.from(Array.from({ length: 256 }, (_, i) => i))])
  await page.locator('input[type="file"]').last().setInputFiles({ name: 'año.png', mimeType: 'image/png', buffer: png })

  await expect(page.getByText('from-server.png')).toBeVisible()
  expect(await uploads(page)).toEqual([{
    url: 'https://cloud.test/api/orquesta-cli/projects/p1/attachments',
    token: 'test-token', data: png.toString('base64'), filename: 'año.png', contentType: 'image/png',
  }])
})

test('a file over the limit is refused before it is read', async ({ page }) => {
  await openFiles(page)
  await page.locator('input[type="file"]').last().setInputFiles({
    name: 'big.bin', mimeType: 'application/octet-stream', buffer: Buffer.alloc(20 * 1024 * 1024 + 1),
  })
  await expect(page.getByText('File is larger than 20 MB')).toBeVisible()
  expect(await uploads(page)).toEqual([])
})

test('the mock refuses what the shell would', async ({ page }) => {
  await openFiles(page)
  const answer = await page.evaluate(() => (window as unknown as Win).__TAURI_INTERNALS__
    .invoke('hosted_upload', { url: '', token: '', fileName: 'a', fileBytes: [1] }).then(() => 'accepted', String))
  expect(answer).toContain('missing required key data')
})

import { invoke } from '@tauri-apps/api/core'

/** The server's limit; `hosted_upload` in src-tauri/src/ipc.rs enforces it too. */
export const MAX_UPLOAD_MB = 20

/** The file's bytes as base64, encoded by the browser without a copy in JS. */
function readBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result).split(',', 2)[1] ?? '')
    reader.onerror = () => reject(reader.error ?? new Error('Could not read the file'))
    reader.readAsDataURL(file)
  })
}

/**
 * Multipart upload through the Rust side; hostedFetch only carries JSON.
 * IPC arguments are JSON, so the bytes travel as base64: a plain string would
 * mangle anything that isn't text.
 */
export async function hostedUpload<T>(url: string, token: string, file: File): Promise<T> {
  // Before reading it: a huge file would otherwise be loaded just to be refused.
  if (file.size > MAX_UPLOAD_MB * 1024 * 1024) throw new Error(`File is larger than ${MAX_UPLOAD_MB} MB`)
  return invoke<T>('hosted_upload', {
    url,
    token,
    data: await readBase64(file),
    filename: file.name,
    contentType: file.type || null,
  })
}

# Resume a saved session on another machine

Shipped in 0.1.44 as an **export/import file**. A cloud sync needs a backend
change; its contract is specced below and nothing on the terminal side depends
on it yet.

## What ships (no backend)

Sessions menu → a saved session's **Export** button → a panel that lists what
goes in the file and warns about secrets → **Export file…** → save dialog.
On the other computer: Sessions → **Import from file…** → folder map → **Import**.
The imported session lands in the list; restoring it resumes each claude pane
with `--resume <conversationId>`.

Bundle file `<name>.orqsession` (JSON, `lib/sessionBundle.ts`):

```jsonc
{
  "format": "orquesta-session-bundle",
  "version": 1,
  "exportedAt": 1764460800000,
  "home": "/home/kai",                    // exporting machine's home, for the folder map
  "snapshot": { "name": "…", "createdAt": 0, "state": { "cells": [], "layouts": {}, "floatGeom": {} } },
  "scrollback": { "<paneId>": "<serialized buffer, redacted>" },
  "transcripts": [
    { "conversationId": "<uuid>", "cwd": "/home/kai/repo", "content": "<the .jsonl, redacted>" }
  ],
  "redactions": 12
}
```

Rules:

- **Redaction** (`redactSecrets`) runs over every transcript and scrollback
  before the file is built: private keys, Anthropic/OpenAI/GitHub/GitLab/AWS/
  Slack/Stripe/Google/npm keys, Orquesta `oat_/oclt_/oak_/ott_/omt_` tokens, JWTs,
  `Bearer …`, passwords in URLs, `*_TOKEN=`/`*_SECRET=`/`*_PASSWORD=`-style
  assignments and `"password": "…"`-style fields (also JSON-escaped). Values become
  `[REDACTED:<kind>]`; every .jsonl line stays valid JSON. It is pattern-based, so
  the export panel tells the user the file can still hold private code or data.
- The file is written only from the explicit **Export file…** click, with mode 0600.
- **Import** maps every folder the bundle mentions: anything under the exporter's
  home moves under this machine's home (separators converted); the user can edit
  each target. A transcript is written to
  `~/.claude/projects/<slug(target)>/<id>.jsonl` (slug = every non-alphanumeric
  character → `-`, Claude Code's rule), with its `"cwd"` fields rewritten. Rust
  (`src-tauri/src/transcripts.rs`) refuses non-uuid ids and non-JSON-object lines
  and **never overwrites**: a conversation already on this machine keeps its copy.
- A pane that ran in a git worktree loses the worktree link when its folder moved
  (that checkout does not exist on the other machine).
- Caps: 25 MB per transcript (bigger ones are left out and reported), 80 MB per file.

Known limits: Claude Code hashes very long project paths (>200 chars) into the
slug, which this does not reproduce; sub-agent transcripts
(`<id>/subagents/*.jsonl`) are not carried; other CLIs' conversations are not
carried (their panes restore fresh).

## Cloud sync (proposed backend contract — not implemented)

The existing `GET/PUT/DELETE /api/projects/[projectId]/interactive/bookmarks`
stores only metadata (`conversationId`, `name`, `subAgentId`, `cliType`) under a
dashboard cookie session, so it cannot carry a transcript and the terminal (which
authenticates with an `oclt_` token) cannot call it. A sync needs:

### Table `session_bundles`

| column | type | notes |
|---|---|---|
| `id` | uuid pk | |
| `org_id` | uuid | from the `oclt_` token |
| `user_id` | uuid not null | owner; only the owner can list/read |
| `name` | text | snapshot name |
| `size_bytes` | int | |
| `conversation_ids` | uuid[] | for the bookmarks link |
| `storage_path` | text | private bucket object, see below |
| `sha256` | text | of the uploaded body |
| `created_at` | timestamptz | |
| `expires_at` | timestamptz | default now() + 30 days |

RLS on, owner-only policies. Body in a **private** storage bucket
(`session-bundles`, 80 MB limit), same pattern as `application-attachments`.

### Endpoints (all `Authorization: Bearer oclt_…`, scoped to the token's user)

- `POST /api/terminal/session-bundles` — body = the bundle JSON exactly as the
  export builds it (already redacted client-side). The server **re-runs the same
  redaction** as defense in depth and rejects (`422 credential_file`) if it still
  finds a match. Returns `{ id, expiresAt }`. 10 uploads/hour/user.
- `GET /api/terminal/session-bundles` — `{ bundles: [{ id, name, sizeBytes, createdAt, expiresAt }] }`.
- `GET /api/terminal/session-bundles/:id` — 302 to a 5-minute signed URL of the body.
- `DELETE /api/terminal/session-bundles/:id` — removes row and object.

### Terminal side (once the endpoints exist)

`lib/sessionTransfer.ts` keeps one builder: **Upload to Orquesta** in the export
panel sends the same `json` that **Export file…** writes (same panel, same
warning, same explicit click); **Import from Orquesta** lists bundles and feeds
the downloaded body into the existing `parseBundle` → folder map → `importBundle`
path. Nothing is uploaded automatically or in the background.

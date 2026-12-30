import { join } from 'node:path'
import { readContract } from './ipc-contract'

/**
 * Injected via page.addInitScript before every test.
 * Mocks window.__TAURI_INTERNALS__ so @tauri-apps/api/core's invoke() works
 * in a plain browser without a Tauri shell. A call the real shell would reject
 * for its arguments is rejected here too.
 */
export const TAURI_MOCK_SCRIPT = `
(function() {
  const contract = ${JSON.stringify(readContract(join(__dirname, '..')))};

  const responses = {
    'session_start':              { ok: true },
    'session_end':                null,
    'session_force_end':          null,
    'session_input':              null,
    'session_resize':             null,
    'fs_list_dir':                { entries: [], current: '/home', home: '/home' },
    'fs_native_pick':             { ok: false, path: null, available: true },
    // A browser has no repo behind it; specs that need one stand in their own.
    'git_info':                   { isRepo: false, folder: '' },
    'git_diff':                   { ok: true, diff: '', base: 'HEAD', truncated: false },
    'hook_status':                { configured: false, cwd: '/home' },
    'hook_init_project':          { ok: true, claudeHooked: false },
    'daemon_preflight':           { agentAvailable: false },
    'daemon_start':               { ok: true },
    'daemon_stop':                { ok: true },
    'daemon_status_request':      { daemons: [] },
    'sessions_external_list':     { sessions: [] },
    'session_history_list':       { sessions: [], host: 'test' },
    'session_history_mark':       null,
    'session_history_archive':    0,
    'session_history_prepare':    null,
    'session_history_excerpt':    '',
    'session_history_summarize':  { summary: '', summaryAt: 0 },
    'sessions_external_attach':   null,
    'sessions_external_detach':   null,
    'terminal_share':             { ok: true, sessionId: '', channel: '', projectId: '' },
    'terminal_unshare':           null,
    'terminal_share_control':     null,
    'terminal_cursor':            null,
    'remote_list_agents':         { agents: [] },
    'remote_start':               { ok: true, sessionId: 'mock-remote' },
    'remote_input':               null,
    'remote_resize':              null,
    'remote_detach':              null,
    'remote_end':                 null,
    'hosted_proxy':               {},
    'hosted_upload':              { attachment: { id: 'mock', file_name: 'mock', file_size: 0, file_url: '', created_at: new Date().toISOString() } },
    'open_external_url':          null,
    'check_for_update':           { updateAvailable: false, current: '0.0.0', latest: null, url: '', notes: null, publishedAt: null },
    // A browser is never an AppImage/NSIS/.app install, so the update dialog
    // takes the "report only" path and never touches the updater plugin.
    'can_self_update':            false,
    // plugins
    'plugin:clipboard-manager|write_text': null,
    'plugin:clipboard-manager|read_text':  '',
  };

  // Every IPC call is recorded so tests can assert what the UI actually sent
  // (e.g. that a Kanban card dispatch really wrote the prompt + Enter to a PTY).
  window.__tauriCalls = [];

  // Lets a test stand in a different backend answer — e.g. a machine with 300
  // Claude transcripts on disk — before the UI asks for it.
  window.__tauriSet = function (cmd, value) { responses[cmd] = value; };

  // ── Event bus ────────────────────────────────────────────────────────────
  // @tauri-apps/api's listen() goes through transformCallback + the
  // 'plugin:event|listen' command; without them every listen() threw and NO
  // backend→frontend event could ever be delivered in tests. With this in
  // place a test can push PTY output with window.__tauriEmit('session:output',
  // { sessionId, data }) and drive the real busy/idle machinery.
  var nextCallbackId = 0;
  var subscriptions = [];   // { event, handlerId }

  function transformCallback(callback, once) {
    var id = ++nextCallbackId;
    Object.defineProperty(window, '_' + id, {
      value: function (result) {
        if (once) { Reflect.deleteProperty(window, '_' + id); }
        return callback && callback(result);
      },
      writable: false,
      configurable: true,
    });
    return id;
  }

  window.__tauriEmit = function (event, payload) {
    subscriptions
      .filter(function (s) { return s.event === event; })
      .forEach(function (s) {
        var fn = window['_' + s.handlerId];
        if (fn) fn({ event: event, id: s.handlerId, payload: payload });
      });
  };

  function refuse(cmd, args) {
    var spec = contract[cmd] || {};
    // What crosses the bridge is JSON: undefined goes missing, NaN is null.
    var sent = JSON.parse(JSON.stringify(args || {}));
    for (var key in spec) {
      var value = sent[key];
      var kind = spec[key].kind;
      if (value === undefined || value === null) {
        if (spec[key].optional || (kind === 'json' && value === null)) continue;
        return 'invalid args \`' + key + '\` for command \`' + cmd + '\`: missing required key ' + key;
      }
      var ok = kind === 'json' ? true
        : kind === 'string[]' ? Array.isArray(value) && value.every(function (v) { return typeof v === 'string'; })
        : typeof value === kind;
      if (!ok) return 'invalid args \`' + key + '\` for command \`' + cmd + '\`: expected ' + kind;
    }
    return null;
  }

  async function mockInvoke(cmd, args) {
    try { window.__tauriCalls.push({ cmd: cmd, args: args }); } catch (e) {}
    if (cmd === 'plugin:event|listen') {
      subscriptions.push({ event: args.event, handlerId: args.handler });
      return args.handler;
    }
    if (cmd === 'plugin:event|unlisten') {
      subscriptions = subscriptions.filter(function (s) { return s.handlerId !== args.eventId; });
      return null;
    }
    await new Promise(r => setTimeout(r, 0));
    var refusal = refuse(cmd, args);
    if (refusal) {
      console.error('[tauri-mock]', refusal);
      throw refusal;
    }
    if (Object.prototype.hasOwnProperty.call(responses, cmd)) {
      return responses[cmd];
    }
    console.warn('[tauri-mock] unmocked command:', cmd, args);
    return null;
  }

  Object.defineProperty(window, '__TAURI_INTERNALS__', {
    value: { invoke: mockInvoke, transformCallback: transformCallback },
    writable: false,
    configurable: true,
  });
})();
`

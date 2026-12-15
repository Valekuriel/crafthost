(() => {
  'use strict';

  const state = {
    csrf: '',
    user: null,
    servers: [],
    selectedId: null,
    tab: 'console',
    consoleTimer: null,
    consoleToken: 0,
    consoleCursor: 0,
    consoleLastSeq: 0,
    filesPath: '',
    editor: null,
    noticeTimer: null,
  };

  const $ = (id) => document.getElementById(id);

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function formatBytes(bytes) {
    const value = Number(bytes) || 0;
    if (value < 1024) return `${value} B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KiB`;
    return `${(value / (1024 * 1024)).toFixed(1)} MiB`;
  }

  function formatTime(unixSeconds) {
    if (!unixSeconds) return '—';
    const date = new Date(Number(unixSeconds) * 1000);
    return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString();
  }

  function formatBackupTime(created) {
    if (!created) return '—';
    return String(created).replace('T', ' ').slice(0, 19);
  }

  async function api(path, options = {}) {
    const method = options.method || 'GET';
    const init = { method, headers: {}, credentials: 'same-origin' };
    if (options.body !== undefined) {
      init.body = JSON.stringify(options.body);
      init.headers['Content-Type'] = 'application/json';
    }
    if (method !== 'GET' && state.csrf) {
      init.headers['X-CSRF-Token'] = state.csrf;
    }
    const response = await fetch(path, init);
    const text = await response.text();
    let data = null;
    if (text) {
      try { data = JSON.parse(text); } catch (_) { data = null; }
    }
    if (!response.ok) {
      if (response.status === 401 && path !== '/api/login') showLogin();
      const message = (data && data.error) || `Request failed (${response.status}).`;
      const error = new Error(message);
      error.status = response.status;
      throw error;
    }
    return data;
  }

  function showNotice(message, isError = false) {
    const notice = $('notice');
    notice.textContent = message;
    notice.className = isError ? 'notice error' : 'notice';
    notice.hidden = false;
    if (state.noticeTimer) clearTimeout(state.noticeTimer);
    state.noticeTimer = setTimeout(() => { notice.hidden = true; }, isError ? 7000 : 3500);
  }

  function showLoginError(message) {
    const box = $('login-error');
    box.textContent = message;
    box.hidden = !message;
  }

  function showLogin() {
    stopConsole();
    state.csrf = '';
    state.user = null;
    $('app-view').hidden = true;
    $('login-view').hidden = false;
    $('login-password').value = '';
  }

  function showApp() {
    $('login-view').hidden = true;
    $('app-view').hidden = false;
    $('who').textContent = `${state.user.username} · ${state.user.role}`;
  }

  async function checkSession() {
    try {
      const response = await fetch('/api/session', { credentials: 'same-origin' });
      if (!response.ok) { showLogin(); return; }
      const data = await response.json();
      state.csrf = data.csrf_token || '';
      state.user = data.user;
      showApp();
      await loadServers();
    } catch (_) {
      showLogin();
    }
  }

  $('login-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showLoginError('');
    const button = $('login-submit');
    button.disabled = true;
    try {
      const data = await api('/api/login', {
        method: 'POST',
        body: { username: $('login-user').value, password: $('login-password').value },
      });
      state.csrf = data.csrf_token || '';
      state.user = data.user;
      showApp();
      await loadServers();
    } catch (error) {
      showLoginError(error.message);
    } finally {
      button.disabled = false;
    }
  });

  $('logout-button').addEventListener('click', async () => {
    try {
      await api('/api/logout', { method: 'POST', body: {} });
    } catch (_) {
      // The session is already unusable; show sign-in either way.
    }
    showLogin();
    showLoginError('');
  });

  async function loadServers() {
    try {
      const data = await api('/api/servers');
      state.servers = data.servers || [];
    } catch (error) {
      if (error.status === 401) return;
      showNotice(error.message, true);
      return;
    }
    if (state.selectedId && !state.servers.some((server) => server.id === state.selectedId)) {
      state.selectedId = null;
    }
    renderServers();
    if (!state.selectedId && state.servers.length > 0) {
      selectServer(state.servers[0].id);
    } else if (state.selectedId) {
      renderServerHeader();
    } else {
      $('server-view').hidden = true;
      $('no-server').hidden = false;
    }
  }

  function renderServers() {
    const rows = $('server-rows');
    rows.replaceChildren();
    for (const server of state.servers) {
      const row = el('tr', 'clickable');
      if (server.id === state.selectedId) row.classList.add('selected');
      row.addEventListener('click', () => selectServer(server.id));

      const nameCell = el('td');
      nameCell.append(el('button', 'link-button', server.name));
      row.append(nameCell);

      const statusCell = el('td');
      const status = server.error ? 'error' : server.status;
      statusCell.append(el('span', `badge ${status}`, server.status_label || server.status));
      row.append(statusCell);

      const software = [server.software, server.version].filter(Boolean).join(' ');
      row.append(el('td', '', software || '—'));
      row.append(el('td', '', server.access));
      rows.append(row);
    }
    $('server-empty').hidden = state.servers.length > 0;
  }

  function selectServer(id) {
    if (state.selectedId === id) return;
    stopConsole();
    state.selectedId = id;
    state.filesPath = '';
    state.editor = null;
    $('files-panel').hidden = true;
    $('editor-wrap').hidden = true;
    $('no-server').hidden = true;
    $('server-view').hidden = false;
    renderServers();
    renderServerHeader();
    renderFiles([]);
    $('backup-rows').replaceChildren();
    $('backups-empty').hidden = true;
    switchTab('console');
  }

  function currentServer() {
    return state.servers.find((server) => server.id === state.selectedId) || null;
  }

  function renderServerHeader() {
    const server = currentServer();
    if (!server) return;
    $('server-title').textContent = server.name;
    const meta = [server.software, server.version, server.status_label].filter(Boolean).join(' · ');
    $('server-meta').textContent = server.error ? `${meta} · ${server.error}` : meta;
    const actions = $('server-actions');
    actions.replaceChildren();
    if (server.can_control) {
      const start = el('button', 'btn small primary', 'Start');
      start.type = 'button';
      start.disabled = !!(server.active || server.status === 'starting' || server.status === 'stopping');
      start.addEventListener('click', () => serverAction('start'));
      const stop = el('button', 'btn small', 'Stop');
      stop.type = 'button';
      stop.disabled = !server.active;
      stop.addEventListener('click', () => serverAction('stop'));
      actions.append(start, stop);
    } else {
      actions.append(el('span', 'badge', 'View only'));
    }
  }

  async function serverAction(action) {
    const server = currentServer();
    if (!server) return;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/${action}`, { method: 'POST', body: {} });
      showNotice(result.message || 'Request sent.');
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
    await loadServers();
  }

  // Console
  function stopConsole() {
    state.consoleToken += 1;
    if (state.consoleTimer) {
      clearTimeout(state.consoleTimer);
      state.consoleTimer = null;
    }
  }

  function startConsole() {
    stopConsole();
    $('console').replaceChildren();
    state.consoleCursor = 0;
    state.consoleLastSeq = 0;
    const token = state.consoleToken;
    pollConsole(token);
  }

  function appendConsoleLine(line) {
    const kind = String(line.kind || 'Info').toLowerCase();
    const allowed = ['info', 'warn', 'error', 'system', 'command'];
    const box = $('console');
    const follow = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
    const row = el('div', `console-line kind-${allowed.includes(kind) ? kind : 'info'}`, line.text);
    box.append(row);
    while (box.childElementCount > 2000) box.firstElementChild.remove();
    if (follow) box.scrollTop = box.scrollHeight;
  }

  async function pollConsole(token) {
    if (token !== state.consoleToken || !state.selectedId || state.tab !== 'console') return;
    const id = state.selectedId;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(id)}/console?after=${state.consoleCursor}`);
      if (token !== state.consoleToken) return;
      if (data.reset) {
        $('console').replaceChildren();
        state.consoleLastSeq = 0;
      }
      for (const line of data.lines || []) {
        if (line.seq > state.consoleLastSeq) {
          appendConsoleLine(line);
          state.consoleLastSeq = line.seq;
        }
      }
      if (data.cursor > state.consoleCursor) state.consoleCursor = data.cursor;
      updateStatusFromConsole(id, data);
    } catch (error) {
      if (error.status === 401) return;
      showNotice(error.message, true);
    }
    if (token === state.consoleToken && state.selectedId === id && state.tab === 'console') {
      state.consoleTimer = setTimeout(() => pollConsole(token), 1500);
    }
  }

  function updateStatusFromConsole(id, data) {
    const server = state.servers.find((item) => item.id === id);
    if (!server) return;
    if (server.status !== data.status || server.active !== data.active) {
      server.status = data.status;
      server.status_label = data.status_label;
      server.running = data.running;
      server.active = data.active;
      renderServers();
      if (state.selectedId === id) renderServerHeader();
    }
  }

  // Tabs
  for (const tab of document.querySelectorAll('.tab')) {
    tab.addEventListener('click', () => switchTab(tab.dataset.tab));
  }

  function switchTab(tab) {
    state.tab = tab;
    stopConsole();
    for (const button of document.querySelectorAll('.tab')) {
      button.classList.toggle('active', button.dataset.tab === tab);
    }
    $('console-panel').hidden = tab !== 'console';
    $('files-panel').hidden = tab !== 'files';
    $('backups-panel').hidden = tab !== 'backups';
    if (tab === 'console') startConsole();
    if (tab === 'files') loadFiles(state.filesPath);
    if (tab === 'backups') loadBackups();
  }

  // Files
  async function loadFiles(path) {
    const server = currentServer();
    if (!server) return;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/files?path=${encodeURIComponent(path || '')}`);
      state.filesPath = data.path || '';
      renderFiles(data.entries || []);
      $('files-path').textContent = `/${state.filesPath}`;
      $('files-up').disabled = !state.filesPath;
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  function renderFiles(entries) {
    const rows = $('file-rows');
    rows.replaceChildren();
    for (const entry of entries) {
      const row = el('tr', 'clickable');
      row.addEventListener('click', () => {
        if (entry.is_dir) {
          closeEditor();
          loadFiles(entry.path);
        } else {
          openFile(entry.path);
        }
      });
      const name = entry.is_dir ? `${entry.name}/` : entry.name;
      row.append(el('td', entry.is_dir ? 'folder' : '', name));
      row.append(el('td', '', entry.is_dir ? '—' : formatBytes(entry.size)));
      row.append(el('td', '', formatTime(entry.modified)));
      rows.append(row);
    }
    $('files-empty').hidden = entries.length > 0;
  }

  $('files-up').addEventListener('click', () => {
    if (!state.filesPath) return;
    const parts = state.filesPath.split('/');
    parts.pop();
    closeEditor();
    loadFiles(parts.join('/'));
  });
  $('files-refresh').addEventListener('click', () => loadFiles(state.filesPath));

  async function openFile(path) {
    const server = currentServer();
    if (!server) return;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/file?path=${encodeURIComponent(path)}`);
      state.editor = { path: data.path, original: data.text };
      $('editor-wrap').hidden = false;
      $('editor-path').textContent = data.path;
      $('editor-text').value = data.text;
      $('editor-hint').textContent = `${data.text.length} characters · max 1 MiB`;
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  function closeEditor() {
    state.editor = null;
    $('editor-wrap').hidden = true;
    $('editor-text').value = '';
  }

  $('editor-close').addEventListener('click', closeEditor);
  $('editor-save').addEventListener('click', async () => {
    const server = currentServer();
    if (!server || !state.editor) return;
    const button = $('editor-save');
    button.disabled = true;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/file`, {
        method: 'POST',
        body: { path: state.editor.path, expected: state.editor.original, text: $('editor-text').value },
      });
      state.editor.original = data.text;
      $('editor-hint').textContent = `${data.text.length} characters · Saved.`;
      showNotice(`Saved ${data.path}.`);
      loadFiles(state.filesPath);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });

  // Backups
  async function loadBackups() {
    const server = currentServer();
    if (!server) return;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/backups`);
      renderBackups(data.backups || []);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  function renderBackups(backups) {
    const rows = $('backup-rows');
    rows.replaceChildren();
    for (const backup of backups) {
      const row = el('tr');
      row.append(el('td', '', backup.name));
      row.append(el('td', '', formatBackupTime(backup.created)));
      row.append(el('td', '', formatBytes(backup.size)));
      row.append(el('td', '', backup.reason));
      const actions = el('td');
      const server = currentServer();
      if (server && server.can_control) {
        const remove = el('button', 'btn small danger', 'Delete');
        remove.type = 'button';
        remove.addEventListener('click', async () => {
          if (!window.confirm(`Delete backup ${backup.name}?`)) return;
          remove.disabled = true;
          try {
            await api(`/api/servers/${encodeURIComponent(server.id)}/backups/delete`, {
              method: 'POST',
              body: { name: backup.name },
            });
            showNotice(`Deleted ${backup.name}.`);
            await loadBackups();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            remove.disabled = false;
          }
        });
        actions.append(remove);
      }
      row.append(actions);
      rows.append(row);
    }
    $('backups-empty').hidden = backups.length > 0;
  }

  $('backup-refresh').addEventListener('click', loadBackups);
  $('backup-create').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const button = $('backup-create');
    button.disabled = true;
    try {
      const backup = await api(`/api/servers/${encodeURIComponent(server.id)}/backups`, { method: 'POST', body: {} });
      showNotice(`Created ${backup.name}.`);
      await loadBackups();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });

  $('refresh-servers').addEventListener('click', loadServers);

  checkSession();
})();

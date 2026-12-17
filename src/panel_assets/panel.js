(() => {
  'use strict';

  const state = {
    csrf: '',
    user: null,
    servers: [],
    nodes: [],
    selectedId: null,
    tab: 'console',
    consoleTimer: null,
    consoleToken: 0,
    consoleCursor: 0,
    consoleLastSeq: 0,
    filesPath: '',
    editor: null,
    noticeTimer: null,
    mobileView: 'dashboard',
    nodesLoaded: false,
    feedbackSending: false,
    accounts: [],
    account: null,
    roles: {},
    apiKeys: [],
    totpSetup: null,
    auditEntries: [],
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
    if (value < 1024 * 1024 * 1024) return `${(value / (1024 * 1024)).toFixed(1)} MiB`;
    if (value < 1024 * 1024 * 1024 * 1024) return `${(value / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
    return `${(value / (1024 * 1024 * 1024 * 1024)).toFixed(1)} TiB`;
  }

  function formatOptionalBytes(bytes) {
    return bytes === null || bytes === undefined ? 'n/a' : formatBytes(bytes);
  }

  function bytesToBase64(bytes) {
    let binary = '';
    const step = 0x8000;
    for (let index = 0; index < bytes.length; index += step) {
      binary += String.fromCharCode.apply(null, bytes.subarray(index, index + step));
    }
    return btoa(binary);
  }

  function base64ToBytes(text) {
    const binary = atob(text || '');
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) {
      bytes[index] = binary.charCodeAt(index);
    }
    return bytes;
  }

  function randomUploadId() {
    const bytes = new Uint8Array(16);
    if (window.crypto && window.crypto.getRandomValues) {
      window.crypto.getRandomValues(bytes);
    } else {
      for (let index = 0; index < bytes.length; index += 1) bytes[index] = Math.floor(Math.random() * 256);
    }
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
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
    for (const notice of document.querySelectorAll('.notice')) {
      notice.textContent = message;
      notice.className = isError ? 'notice error' : 'notice';
      notice.hidden = false;
    }
    if (state.noticeTimer) clearTimeout(state.noticeTimer);
    state.noticeTimer = setTimeout(() => {
      for (const notice of document.querySelectorAll('.notice')) notice.hidden = true;
    }, isError ? 7000 : 3500);
  }

  function showLoginError(message) {
    const box = $('login-error');
    box.textContent = message;
    box.hidden = !message;
  }

  function showLogin() {
    stopConsole();
    closeFeedback(true, false);
    state.csrf = '';
    state.user = null;
    state.accounts = [];
    state.account = null;
    $('app-view').hidden = true;
    $('login-view').hidden = false;
    $('login-password').value = '';
    $('login-code').value = '';
  }

  function canSeeAccounts() {
    return !!state.user && ['Owner', 'Admin'].includes(state.user.role);
  }

  function showApp() {
    $('login-view').hidden = true;
    $('app-view').hidden = false;
    $('who').textContent = `${state.user.username} · ${state.user.role}`;
    const allowed = canSeeAccounts();
    $('accounts-button').hidden = !allowed;
    $('mobile-accounts').hidden = !allowed;
    $('audit-button').hidden = !allowed;
    $('mobile-audit').hidden = !allowed;
    const path = window.location.pathname;
    let view = 'dashboard';
    if (path === '/accounts' && allowed) view = 'accounts';
    else if (path === '/audit' && allowed) view = 'audit';
    else if (path === '/account') view = 'account';
    setMobileView(view);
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
      await loadNodes();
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
        body: { username: $('login-user').value, password: $('login-password').value, code: $('login-code').value },

      });
      state.csrf = data.csrf_token || '';
      state.user = data.user;
      showApp();
      await loadServers();
      await loadNodes();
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
    const noServer = $('no-server');
    noServer.textContent = state.servers.length === 0
      ? 'No servers are available to this account.'
      : 'Select a server to open its console, files and backups.';
    if (!state.selectedId && state.servers.length > 0) {
      selectServer(state.servers[0].id);
    } else if (state.selectedId) {
      renderServerHeader();
    } else {
      $('server-view').hidden = true;
      noServer.hidden = false;
    }
    renderMobileDashboard();
    populateMobileServerSelect();
  }

  // Nodes
  async function loadNodes() {
    try {
      const data = await api('/api/nodes');
      state.nodes = data.nodes || [];
    } catch (error) {
      if (error.status === 401) return;
      state.nodes = [];
      if (error.status !== 403) showNotice(error.message, true);
    }
    state.nodesLoaded = true;
    renderNodes();
  }

  function renderNodes() {
    const rows = $('node-rows');
    rows.replaceChildren();
    for (const node of state.nodes) {
      const row = el('tr');
      const name = node.local ? `${node.name} (local)` : node.name;
      row.append(el('td', '', name));
      row.lastElementChild.dataset.label = 'Node';
      row.append(el('td', '', node.status));
      row.lastElementChild.dataset.label = 'Status';
      const stats = node.stats || {};
      const cpu = stats.cpu_percent === null || stats.cpu_percent === undefined
        ? 'n/a'
        : `${Math.round(stats.cpu_percent)}%`;
      const memory = stats.memory_used_bytes === null || stats.memory_used_bytes === undefined
        ? `? / ${formatOptionalBytes(stats.memory_total_bytes)}`
        : `${formatBytes(stats.memory_used_bytes)} / ${formatOptionalBytes(stats.memory_total_bytes)}`;
      row.append(el('td', '', cpu));
      row.lastElementChild.dataset.label = 'CPU';
      row.append(el('td', '', memory));
      row.lastElementChild.dataset.label = 'Memory';
      row.append(el('td', '', formatOptionalBytes(stats.disk_free_bytes)));
      row.lastElementChild.dataset.label = 'Disk free';
      rows.append(row);
    }
    const canManage = state.nodes.length > 0;
    $('nodes-section').hidden = !canManage;
    $('create-server-box').hidden = !canManage;
    for (const view of ['nodes', 'create']) {
      const button = document.querySelector(`.mobile-nav-button[data-view="${view}"]`);
      if (button) button.hidden = !canManage;
    }
    if (!canManage && (state.mobileView === 'nodes' || state.mobileView === 'create')) {
      setMobileView('dashboard');
    }
    const select = $('create-node');
    const previous = select.value;
    select.replaceChildren();
    for (const node of state.nodes) {
      if (node.status === 'disabled') continue;
      const option = el('option', '', node.local ? `${node.name} (local)` : node.name);
      option.value = node.id;
      option.disabled = node.status === 'offline';
      select.append(option);
    }
    if (previous && Array.from(select.options).some((option) => option.value === previous)) {
      select.value = previous;
    }
  }

  $('refresh-nodes').addEventListener('click', loadNodes);

  $('create-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const button = $('create-submit');
    const progress = $('create-progress');
    button.disabled = true;
    progress.hidden = false;
    progress.textContent = 'Creating the server on the node...';
    try {
      const result = await api('/api/servers', {
        method: 'POST',
        body: {
          node_id: $('create-node').value,
          name: $('create-name').value,
          software: $('create-software').value,
          version: $('create-version').value,
          port: Number($('create-port').value),
          memory_mb: Number($('create-memory').value),
          folder: $('create-folder').value,
        },
      });
      const steps = (result.progress || []).join(' · ');
      progress.textContent = steps || 'Server created.';
      showNotice(`Created ${result.name} on its node.`);
      $('create-name').value = '';
      $('create-folder').value = '';
      await loadServers();
      await loadNodes();
    } catch (error) {
      progress.hidden = true;
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });

  // Mobile navigation and Dashboard
  function setMobileView(view) {
    if ((view === 'accounts' || view === 'audit') && !canSeeAccounts()) view = 'dashboard';
    if (!['dashboard', 'servers', 'nodes', 'create', 'accounts', 'audit', 'account'].includes(view)) view = 'dashboard';
    state.mobileView = view;
    const app = $('app-view');
    app.dataset.mobileView = view;
    for (const button of document.querySelectorAll('.mobile-nav-button')) {
      const active = button.dataset.view === view;
      button.classList.toggle('active', active);
      if (active) button.setAttribute('aria-current', 'page');
      else button.removeAttribute('aria-current');
    }
    $('mobile-dashboard').hidden = view !== 'dashboard';
    $('mobile-server-bar').hidden = view !== 'servers' || state.servers.length === 0;
    $('accounts-view').hidden = view !== 'accounts';
    $('audit-view').hidden = view !== 'audit';
    $('account-view').hidden = view !== 'account';
    if (view === 'dashboard') renderMobileDashboard();
    if (view === 'servers') populateMobileServerSelect();
    if (view === 'create') $('create-server-box').open = true;
    if ((view === 'nodes' || view === 'create') && !state.nodesLoaded) loadNodes();
    if (view === 'accounts') loadAccounts();
    if (view === 'audit') loadAudit();
    if (view === 'account') loadAccount();
  }

  function serverStatusLine(server) {
    const label = server.status_label || server.status || '';
    if (server.status === 'running') {
      const players = server.players_online;
      if (players === null || players === undefined) return label;
      return `${label} · ${players} player${players === 1 ? '' : 's'} online`;
    }
    if (server.status === 'stopped') return 'Stopped · no Java process is running.';
    return label;
  }

  function playButton(label, onClick) {
    const button = el('button', 'btn primary play-button');
    button.type = 'button';
    button.append(el('span', 'play-icon'));
    button.append(document.createTextNode(label));
    button.addEventListener('click', onClick);
    return button;
  }

  function openServerConsole(id) {
    selectServer(id);
    setMobileView('servers');
    switchTab('console');
  }

  function renderMobileDashboard() {
    const cards = $('dashboard-cards');
    cards.replaceChildren();
    const summary = $('library-summary');
    const count = state.servers.length;
    if (summary) {
      if (count === 0) {
        summary.textContent = 'No servers yet. Create one to manage its console, files and backups.';
      } else {
        const states = state.servers
          .map((server) => `${server.name} is ${String(server.status_label || server.status || 'unknown').toLowerCase()}`)
          .join('; ');
        summary.textContent = `${count} server${count === 1 ? '' : 's'} available. ${states}. Open a server to see its console, players, files and backups.`;
      }
    }
    for (const server of state.servers) {
      const online = server.status === 'running';
      const pending = server.status === 'starting' || server.status === 'stopping';
      const card = el('article', `library-card ${online ? 'is-online' : 'is-offline'}`);
      const thumb = el('div', 'library-thumb');
      const image = el('img');
      image.src = '/assets/hero.jpg';
      image.alt = '';
      image.loading = 'lazy';
      thumb.append(image);
      const pill = el('span', `library-status ${online ? 'online' : pending ? 'pending' : 'offline'}`);
      pill.append(el('i'));
      pill.append(document.createTextNode(server.status_label || server.status || 'Unknown'));
      thumb.append(pill);
      card.append(thumb);
      const body = el('div', 'library-body');
      const badges = el('div', 'chip-row library-badges');
      if (server.software) badges.append(el('span', 'chip chip-blue', server.software));
      if (server.version) badges.append(el('span', 'chip', `Minecraft ${server.version}`));
      if (server.port) badges.append(el('span', 'chip chip-muted', `port ${server.port}`));
      if (!server.can_control) {
        badges.append(el('span', 'chip chip-muted', server.access ? `access ${server.access}` : 'view only'));
      }
      body.append(badges);
      body.append(el('h3', 'library-name', server.name));
      if (server.folder) body.append(el('p', 'library-path', server.folder));
      const stats = el('div', 'library-stats');
      let players = '—';
      if (server.players_online !== null && server.players_online !== undefined) {
        players = server.players_max !== null && server.players_max !== undefined
          ? `${server.players_online} / ${server.players_max}`
          : String(server.players_online);
      }
      const rows = [
        ['Players', players],
        ['Uptime', '—'],
        ['Memory', server.memory_mb ? `${server.memory_mb} MB` : '—'],
        ['Java', server.java_major ? String(server.java_major) : '—'],
      ];
      for (const [label, value] of rows) {
        const item = el('div');
        item.append(el('span', '', label));
        item.append(el('strong', '', value));
        stats.append(item);
      }
      body.append(stats);
      const actions = el('div', 'library-actions');
      if (server.can_control) {
        if (server.active) {
          actions.append(playButton('Play', () => openServerConsole(server.id)));
        } else {
          const start = playButton('Start', () => serverAction('start', server.id));
          start.disabled = pending;
          actions.append(start);
        }
      }
      const open = el('button', 'btn', 'Open console');
      open.type = 'button';
      open.addEventListener('click', () => openServerConsole(server.id));
      actions.append(open);
      if (server.can_control) {
        const stop = el('button', 'btn', 'Stop');
        stop.type = 'button';
        stop.disabled = !server.active;
        stop.addEventListener('click', () => serverAction('stop', server.id));
        actions.append(stop);
      }
      actions.append(el('span', server.error ? 'library-state error' : 'library-state muted small', server.error || serverStatusLine(server)));
      body.append(actions);
      card.append(body);
      cards.append(card);
    }
    $('dashboard-empty').hidden = state.servers.length > 0;
  }

  function populateMobileServerSelect() {
    const select = $('mobile-server-select');
    select.replaceChildren();
    for (const server of state.servers) {
      const option = el('option', '', `${server.name} · ${server.status_label || server.status}`);
      option.value = server.id;
      select.append(option);
    }
    if (state.selectedId) select.value = state.selectedId;
    $('mobile-server-bar').hidden = state.mobileView !== 'servers' || state.servers.length === 0;
  }

  for (const button of document.querySelectorAll('.mobile-nav-button[data-view]')) {
    button.addEventListener('click', () => setMobileView(button.dataset.view));
  }
  $('mobile-dashboard-refresh').addEventListener('click', async () => {
    await loadServers();
    if (state.nodesLoaded) await loadNodes();
  });
  $('mobile-new-server').addEventListener('click', () => setMobileView('create'));
  $('mobile-server-select').addEventListener('change', (event) => {
    selectServer(event.target.value);
  });

  function renderServers() {
    const rows = $('server-rows');
    rows.replaceChildren();
    for (const server of state.servers) {
      const row = el('tr', 'clickable');
      if (server.id === state.selectedId) row.classList.add('selected');
      row.addEventListener('click', () => selectServer(server.id));

      const nameCell = el('td');
      nameCell.dataset.label = 'Name';
      nameCell.append(el('button', 'link-button', server.name));
      row.append(nameCell);

      const statusCell = el('td');
      statusCell.dataset.label = 'Status';
      const status = server.error ? 'error' : server.status;
      statusCell.append(el('span', `badge ${status}`, server.status_label || server.status));
      row.append(statusCell);

      const software = [server.software, server.version].filter(Boolean).join(' ');
      const softwareCell = el('td', '', software || '—');
      softwareCell.dataset.label = 'Software';
      row.append(softwareCell);
      const accessCell = el('td', '', server.access);
      accessCell.dataset.label = 'Access';
      row.append(accessCell);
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
    const mobileSelect = $('mobile-server-select');
    if (mobileSelect) mobileSelect.value = id;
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

  async function serverAction(action, serverId) {
    const server = currentServer();
    const id = serverId || (server && server.id);
    if (!id) return;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(id)}/${action}`, { method: 'POST', body: {} });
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
      renderMobileDashboard();
      populateMobileServerSelect();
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
      const nameCell = el('td', entry.is_dir ? 'folder' : '', name);
      nameCell.dataset.label = 'Name';
      row.append(nameCell);
      const sizeCell = el('td', '', entry.is_dir ? '—' : formatBytes(entry.size));
      sizeCell.dataset.label = 'Size';
      row.append(sizeCell);
      const modifiedCell = el('td', '', formatTime(entry.modified));
      modifiedCell.dataset.label = 'Modified';
      row.append(modifiedCell);
      const actions = el('td', 'row-actions');
      if (!entry.is_dir) {
        const download = el('button', 'btn small', 'Download');
        download.type = 'button';
        download.addEventListener('click', (clickEvent) => {
          clickEvent.stopPropagation();
          downloadFile(entry.path, download);
        });
        actions.append(download);
      }
      row.append(actions);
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

  $('files-upload-button').addEventListener('click', () => $('files-upload').click());
  $('files-upload').addEventListener('change', async () => {
    const input = $('files-upload');
    const file = input.files && input.files[0];
    input.value = '';
    if (!file) return;
    const server = currentServer();
    if (!server) return;
    const relative = state.filesPath ? `${state.filesPath}/${file.name}` : file.name;
    const uploadId = randomUploadId();
    const chunkSize = 512 * 1024;
    const total = file.size;
    let offset = 0;
    try {
      if (total === 0) {
        await api(`/api/servers/${encodeURIComponent(server.id)}/file/upload`, {
          method: 'POST',
          body: { path: relative, upload_id: uploadId, offset: 0, total: 0, data: '', last: true },
        });
      } else {
        while (offset < total) {
          const end = Math.min(offset + chunkSize, total);
          const buffer = await file.slice(offset, end).arrayBuffer();
          const data = bytesToBase64(new Uint8Array(buffer));
          showNotice(`Uploading ${file.name}: ${Math.round((offset / total) * 100)}%`);
          await api(`/api/servers/${encodeURIComponent(server.id)}/file/upload`, {
            method: 'POST',
            body: {
              path: relative,
              upload_id: uploadId,
              offset,
              total,
              data,
              last: end >= total,
            },
          });
          offset = end;
        }
      }
      showNotice(`Uploaded ${relative}.`);
      await loadFiles(state.filesPath);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  });

  async function downloadFile(path, button) {
    const server = currentServer();
    if (!server) return;
    if (button) button.disabled = true;
    try {
      const parts = [];
      let offset = 0;
      let total = 0;
      for (;;) {
        const chunk = await api(`/api/servers/${encodeURIComponent(server.id)}/file/download?path=${encodeURIComponent(path)}&offset=${offset}`);
        const bytes = base64ToBytes(chunk.data);
        parts.push(bytes);
        total = chunk.total;
        offset = chunk.offset + bytes.length;
        if (chunk.eof || bytes.length === 0) break;
      }
      const blob = new Blob(parts);
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download = path.split('/').pop() || 'download';
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      showNotice(`Downloaded ${path} (${formatBytes(total)}).`);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      if (button) button.disabled = false;
    }
  }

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
      const nameCell = el('td', '', backup.name);
      nameCell.dataset.label = 'Backup';
      row.append(nameCell);
      const createdCell = el('td', '', formatBackupTime(backup.created));
      createdCell.dataset.label = 'Created';
      row.append(createdCell);
      const sizeCell = el('td', '', formatBytes(backup.size));
      sizeCell.dataset.label = 'Size';
      row.append(sizeCell);
      const reasonCell = el('td', '', backup.reason);
      reasonCell.dataset.label = 'Reason';
      row.append(reasonCell);
      const actions = el('td', 'row-actions');
      const server = currentServer();
      if (server && server.can_control) {
        const restore = el('button', 'btn small', 'Restore');
        restore.type = 'button';
        restore.addEventListener('click', async () => {
          if (!window.confirm(`Restore backup ${backup.name}? The server must be stopped. A before-restore copy is kept on the node.`)) return;
          restore.disabled = true;
          try {
            const result = await api(`/api/servers/${encodeURIComponent(server.id)}/backups/restore`, {
              method: 'POST',
              body: { name: backup.name },
            });
            const worlds = (result.worlds || []).join(', ');
            const before = result.before ? ` Undo copy: ${result.before}.` : '';
            const steps = (result.progress || []).join(' · ');
            showNotice(`Restored ${backup.name}${worlds ? ` (${worlds})` : ''}.${before}${steps ? ` ${steps}` : ''}`);
            await loadBackups();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            restore.disabled = false;
          }
        });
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
        actions.append(restore, remove);
      }
      row.append(actions);
      rows.append(row);
    }
    $('backups-empty').hidden = backups.length > 0;
  }

  $('backup-refresh').addEventListener('click', loadBackups);
  $('backup-prune').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const keep = Number($('backup-keep').value);
    const days = Number($('backup-days').value);
    if (!window.confirm(`Remove automatic backups beyond ${keep} kept and ${days} days? Manual and before-restore backups are kept.`)) return;
    const button = $('backup-prune');
    button.disabled = true;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/backups/prune`, {
        method: 'POST',
        body: { keep, days },
      });
      const cleanup = result.cleanup_error ? ` Cleanup note: ${result.cleanup_error}` : '';
      showNotice(`Retention removed ${result.removed} automatic backup(s).${cleanup}`);
      await loadBackups();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });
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

  // Feedback
  function feedbackMessageUnits(text) {
    // JavaScript string length counts UTF-16 code units, the same count the
    // site's worker uses after trimming.
    return text.trim().length;
  }

  function updateFeedbackCount() {
    const units = feedbackMessageUnits($('feedback-message').value);
    $('feedback-count').textContent = `${units} / 2000 characters`;
  }

  function showFeedbackError(message) {
    const box = $('feedback-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function setFeedbackBusy(busy) {
    const form = $('feedback-form');
    form.setAttribute('aria-busy', busy ? 'true' : 'false');
    for (const control of form.querySelectorAll('input, textarea, button')) {
      control.disabled = busy;
    }
    $('feedback-close').disabled = busy;
    $('feedback-submit').textContent = busy ? 'Sending…' : 'Send feedback';
  }

  function resetFeedbackForm() {
    $('feedback-form').reset();
    $('feedback-form').hidden = false;
    $('feedback-success').hidden = true;
    showFeedbackError('');
    setFeedbackBusy(false);
    updateFeedbackCount();
  }

  function openFeedback() {
    if (!state.user) return;
    resetFeedbackForm();
    $('feedback-modal').hidden = false;
    document.body.classList.add('modal-open');
    $('app-view').inert = true;
    const first = document.querySelector('input[name="feedback-category"]:checked');
    if (first) first.focus();
  }

  function closeFeedback(force = false, restoreFocus = true) {
    if (state.feedbackSending && !force) return;
    $('feedback-modal').hidden = true;
    document.body.classList.remove('modal-open');
    $('app-view').inert = false;
    resetFeedbackForm();
    if (restoreFocus && state.user) $('feedback-button').focus();
  }

  function feedbackFocusable() {
    return Array.from(document.querySelectorAll('#feedback-modal button, #feedback-modal input, #feedback-modal textarea'))
      .filter((node) => !node.disabled && node.offsetParent !== null);
  }

  $('feedback-button').addEventListener('click', openFeedback);
  $('mobile-feedback').addEventListener('click', openFeedback);
  $('feedback-close').addEventListener('click', () => closeFeedback());
  $('feedback-cancel').addEventListener('click', () => closeFeedback());
  $('feedback-done').addEventListener('click', () => closeFeedback());
  $('feedback-modal').addEventListener('click', (event) => {
    if (event.target === $('feedback-modal')) closeFeedback();
  });
  $('feedback-form').addEventListener('input', () => {
    updateFeedbackCount();
    if (!state.feedbackSending) showFeedbackError('');
  });
  $('feedback-form').addEventListener('change', () => {
    if (!state.feedbackSending) showFeedbackError('');
  });
  document.addEventListener('keydown', (event) => {
    if ($('feedback-modal').hidden) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      closeFeedback();
      return;
    }
    if (event.key !== 'Tab') return;
    const items = feedbackFocusable();
    if (!items.length) return;
    const index = items.indexOf(document.activeElement);
    if (event.shiftKey && index <= 0) {
      event.preventDefault();
      items[items.length - 1].focus();
    } else if (!event.shiftKey && (index === -1 || index === items.length - 1)) {
      event.preventDefault();
      items[0].focus();
    }
  });

  $('feedback-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (state.feedbackSending) return;
    const category = document.querySelector('input[name="feedback-category"]:checked');
    const rating = document.querySelector('input[name="feedback-rating"]:checked');
    const message = $('feedback-message').value;
    const units = feedbackMessageUnits(message);
    if (!category || !['bug', 'idea', 'praise'].includes(category.value)) {
      showFeedbackError('Choose bug, idea or praise.');
      return;
    }
    if (!rating) {
      showFeedbackError('Choose a rating from 1 to 5 stars.');
      return;
    }
    if (units < 10) {
      showFeedbackError('Write at least 10 characters.');
      return;
    }
    if (units > 2000) {
      showFeedbackError('Write at most 2000 characters.');
      return;
    }
    showFeedbackError('');
    state.feedbackSending = true;
    setFeedbackBusy(true);
    try {
      const result = await api('/api/feedback', {
        method: 'POST',
        body: {
          category: category.value,
          rating: Number(rating.value),
          message,
        },
      });
      if (!result || result.ok !== true) {
        throw new Error('The feedback could not be confirmed. Try again.');
      }
      $('feedback-message').value = '';
      updateFeedbackCount();
      $('feedback-form').hidden = true;
      $('feedback-success').hidden = false;
      $('feedback-done').focus();
    } catch (error) {
      if (error.status !== 401) {
        showFeedbackError(error.message || 'Could not send feedback. Try again.');
      }
    } finally {
      state.feedbackSending = false;
      setFeedbackBusy(false);
    }
  });

  // Accounts and own account
  function renderRoleHelp(container, roles) {
    if (!container) return;
    container.replaceChildren();
    for (const role of ['Owner', 'Admin', 'User']) {
      const item = el('span');
      item.append(el('strong', '', role));
      item.append(document.createTextNode(`: ${(roles && roles[role]) || ''}`));
      container.append(item);
    }
  }

  async function loadAccounts() {
    try {
      const data = await api('/api/accounts');
      state.accounts = data.accounts || [];
      state.roles = data.roles || {};
    } catch (error) {
      if (error.status === 401) return;
      if (error.status === 403) {
        showNotice(error.message, true);
        setMobileView('dashboard');
        return;
      }
      showNotice(error.message, true);
      return;
    }
    renderAccounts();
  }

  function renderAccounts() {
    renderRoleHelp($('accounts-role-help'), state.roles);
    const rows = $('account-rows');
    rows.replaceChildren();
    for (const account of state.accounts) {
      const row = el('tr');
      const userCell = el('td', '', account.username);
      userCell.dataset.label = 'User';
      row.append(userCell);
      const roleCell = el('td', '', account.role);
      roleCell.dataset.label = 'Role';
      roleCell.title = (state.roles && state.roles[account.role]) || '';
      row.append(roleCell);
      const createdCell = el('td', '', formatTime(account.created_at));
      createdCell.dataset.label = 'Created';
      row.append(createdCell);
      const seenCell = el('td', '', account.last_seen_at ? formatTime(account.last_seen_at) : 'Never');
      seenCell.dataset.label = 'Last seen';
      row.append(seenCell);
      const statusCell = el('td');
      statusCell.dataset.label = 'Status';
      statusCell.append(el('span', `badge ${account.enabled ? 'running' : 'error'}`, account.enabled ? 'Enabled' : 'Disabled'));
      row.append(statusCell);
      const passwordCell = el('td', '', account.password_set ? 'Set' : 'Not set');
      passwordCell.dataset.label = 'Password';
      row.append(passwordCell);
      const actionCell = el('td');
      actionCell.dataset.label = 'Action';
      if (state.user && account.id !== state.user.id) {
        const toggle = el('button', 'btn small', account.enabled ? 'Disable' : 'Enable');
        toggle.type = 'button';
        toggle.addEventListener('click', async () => {
          toggle.disabled = true;
          try {
            await api('/api/accounts/disable', {
              method: 'POST',
              body: { id: account.id, disabled: account.enabled },
            });
            await loadAccounts();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            toggle.disabled = false;
          }
        });
        actionCell.append(toggle);
      }
      row.append(actionCell);
      rows.append(row);
    }
    $('accounts-empty').hidden = state.accounts.length > 0;
  }

  async function loadAccount() {
    try {
      const data = await api('/api/account');
      state.account = data.account;
      state.roles = data.roles || state.roles;
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      return;
    }
    renderAccount();
    await loadApiKeys();
  }

  function renderAccount() {
    const account = state.account;
    if (!account) return;
    $('account-username').value = account.username;
    $('account-summary').textContent = `${account.username} · ${account.role} · created ${formatTime(account.created_at)} · last seen ${account.last_seen_at ? formatTime(account.last_seen_at) : 'never'}`;
    renderRoleHelp($('account-role-help'), state.roles);
    $('account-current-hint').textContent = account.password_set
      ? 'Enter your current password to change it.'
      : 'No password is set yet. Leave this empty and choose a new password.';
    const status = $('account-totp-status');
    $('account-totp-start').hidden = true;
    $('account-totp-setup').hidden = true;
    $('account-totp-enabled').hidden = true;
    if (account.two_factor) {
      status.textContent = 'Two-factor sign-in is on. Sign-in requires a code from your authenticator app.';
      $('account-totp-enabled').hidden = false;
    } else if (state.totpSetup) {
      status.textContent = 'Two-factor sign-in is off. Finish setup below to turn it on.';
      $('account-totp-secret').textContent = state.totpSetup.secret;
      $('account-totp-uri').textContent = state.totpSetup.uri;
      $('account-totp-setup').hidden = false;
    } else {
      status.textContent = 'Two-factor sign-in is off.';
      $('account-totp-start').hidden = false;
    }
  }

  async function loadApiKeys() {
    try {
      const data = await api('/api/keys');
      state.apiKeys = data.keys || [];
    } catch (error) {
      if (error.status !== 401) showAccountMessage('key', error.message, true);
      return;
    }
    renderApiKeys();
  }

  function renderApiKeys() {
    const list = $('account-key-list');
    list.replaceChildren();
    for (const key of state.apiKeys) {
      const item = el('li');
      const info = el('div');
      info.append(el('strong', '', key.label));
      info.append(el('div', 'muted', `Created ${formatTime(key.created_at)} · last used ${key.last_used_at ? formatTime(key.last_used_at) : 'never'}`));
      item.append(info);
      const revoke = el('button', 'btn small', 'Revoke');
      revoke.type = 'button';
      revoke.addEventListener('click', async () => {
        revoke.disabled = true;
        try {
          await api('/api/keys/revoke', { method: 'POST', body: { id: key.id } });
          await loadApiKeys();
          showAccountMessage('key', 'API key revoked.', false);
        } catch (error) {
          if (error.status !== 401) showAccountMessage('key', error.message, true);
          revoke.disabled = false;
        }
      });
      item.append(revoke);
      list.append(item);
    }
  }

  async function loadAudit() {
    try {
      const data = await api('/api/audit');
      state.auditEntries = data.entries || [];
    } catch (error) {
      if (error.status === 401) return;
      showNotice(error.message, true);
      return;
    }
    renderAudit();
  }

  function humanAction(action) {
    const text = String(action || '').replace(/_/g, ' ');
    return text.charAt(0).toUpperCase() + text.slice(1);
  }

  function renderAudit() {
    const rows = $('audit-rows');
    rows.replaceChildren();
    for (const entry of state.auditEntries) {
      const row = el('tr');
      const cells = [
        formatTime(entry.at),
        entry.actor,
        humanAction(entry.action),
        entry.target,
        entry.detail,
      ];
      const labels = ['Time', 'User', 'Action', 'Target', 'Detail'];
      cells.forEach((value, index) => {
        const cell = el('td', '', value);
        cell.dataset.label = labels[index];
        row.append(cell);
      });
      rows.append(row);
    }
    $('audit-empty').hidden = state.auditEntries.length > 0;
  }

  function showAccountMessage(prefix, message, isError) {
    const error = $(`account-${prefix}-error`);
    const success = $(`account-${prefix}-success`);
    if (error) {
      error.textContent = isError ? message : '';
      error.hidden = !isError || !message;
    }
    if (success) {
      success.textContent = isError ? '' : message;
      success.hidden = isError || !message;
    }
  }

  function updatePasswordHint() {
    const value = $('account-new-password').value;
    const hint = $('account-password-hint');
    if (value.length < 8) {
      hint.textContent = 'Use at least 8 characters. Longer is stronger.';
    } else if (value.length < 12) {
      hint.textContent = 'Good. 12 or more characters is stronger.';
    } else {
      hint.textContent = 'Strong. 12 or more characters.';
    }
  }

  $('accounts-button').addEventListener('click', () => setMobileView('accounts'));
  $('audit-button').addEventListener('click', () => setMobileView('audit'));
  $('account-button').addEventListener('click', () => setMobileView('account'));
  $('accounts-refresh').addEventListener('click', loadAccounts);
  $('audit-refresh').addEventListener('click', loadAudit);
  $('audit-export-csv').addEventListener('click', () => { window.location.href = '/api/audit/export?format=csv'; });
  $('audit-export-json').addEventListener('click', () => { window.location.href = '/api/audit/export?format=json'; });
  $('account-totp-begin').addEventListener('click', async () => {
    showAccountMessage('totp', '', false);
    const button = $('account-totp-begin');
    button.disabled = true;
    try {
      const data = await api('/api/account/totp/begin', {
        method: 'POST',
        body: { current_password: $('account-totp-password').value },
      });
      state.totpSetup = data.setup;
      $('account-totp-password').value = '';
      $('account-totp-code').value = '';
      renderAccount();
    } catch (error) {
      if (error.status !== 401) showAccountMessage('totp', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-totp-cancel').addEventListener('click', () => {
    state.totpSetup = null;
    showAccountMessage('totp', '', false);
    renderAccount();
  });
  $('account-totp-confirm').addEventListener('click', async () => {
    showAccountMessage('totp', '', false);
    const button = $('account-totp-confirm');
    button.disabled = true;
    try {
      const data = await api('/api/account/totp/enable', {
        method: 'POST',
        body: { code: $('account-totp-code').value },
      });
      state.account = data.account;
      state.totpSetup = null;
      $('account-totp-code').value = '';
      renderAccount();
      showAccountMessage('totp', 'Two-factor sign-in is on. Use a code next time you sign in.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('totp', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-totp-disable').addEventListener('click', async () => {
    showAccountMessage('totp', '', false);
    const button = $('account-totp-disable');
    button.disabled = true;
    try {
      const data = await api('/api/account/totp/disable', {
        method: 'POST',
        body: {
          current_password: $('account-totp-disable-password').value,
          code: $('account-totp-disable-code').value,
        },
      });
      state.account = data.account;
      $('account-totp-disable-password').value = '';
      $('account-totp-disable-code').value = '';
      renderAccount();
      showAccountMessage('totp', 'Two-factor sign-in is off.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('totp', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-key-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('key', '', false);
    const button = $('account-key-submit');
    button.disabled = true;
    try {
      const data = await api('/api/keys', {
        method: 'POST',
        body: { label: $('account-key-label').value.trim() },
      });
      $('account-key-token').textContent = data.token;
      $('account-key-created').hidden = false;
      $('account-key-label').value = '';
      await loadApiKeys();
      showAccountMessage('key', 'API key created.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('key', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-new-password').addEventListener('input', updatePasswordHint);
  $('account-name-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('name', '', false);
    const button = $('account-name-submit');
    button.disabled = true;
    try {
      const data = await api('/api/account', {
        method: 'POST',
        body: { username: $('account-username').value.trim() },
      });
      state.account = data.account;
      if (state.user) state.user.username = data.account.username;
      $('who').textContent = `${state.user.username} · ${state.user.role}`;
      renderAccount();
      showAccountMessage('name', 'Display name saved.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('name', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-password-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('password', '', false);
    const current = $('account-current-password').value;
    const next = $('account-new-password').value;
    const confirm = $('account-confirm-password').value;
    if (next.length < 8) {
      showAccountMessage('password', 'The password needs at least 8 characters.', true);
      return;
    }
    if (next !== confirm) {
      showAccountMessage('password', 'The two passwords do not match.', true);
      return;
    }
    const button = $('account-password-submit');
    button.disabled = true;
    try {
      const data = await api('/api/account', {
        method: 'POST',
        body: { current_password: current, new_password: next },
      });
      state.account = data.account;
      $('account-current-password').value = '';
      $('account-new-password').value = '';
      $('account-confirm-password').value = '';
      updatePasswordHint();
      renderAccount();
      showAccountMessage('password', 'Password changed. Use it next time you sign in.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('password', error.message, true);
    } finally {
      button.disabled = false;
    }
  });

  checkSession();
})();

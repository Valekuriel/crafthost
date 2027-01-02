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
    serverPollTimer: null,
    serverPollToken: 0,
    consoleCursor: 0,
    consoleLastSeq: 0,
    consoleHistory: [],
    filesPath: '',
    editor: null,
    noticeTimer: null,
    mobileView: 'dashboard',
    nodesLoaded: false,
    libraryOpen: false,
    dashboard: null,
    createDefaultsLoaded: false,
    feedbackSending: false,
    accounts: [],
    account: null,
    roles: {},
    apiKeys: [],
    accessTokens: [],
    sessions: [],
    sessionInfo: null,
    notifications: null,
    totpSetup: null,
    totpRecovery: [],
    auditEntries: [],
    auditUsers: [],
    auditActions: [],
    overview: null,
    serverUpdate: null,
    properties: null,
    propertiesRequest: 0,
    propertiesLoadedFor: null,
    motd: null,
    iconDraft: null,
    iconVersion: 0,
    startup: null,
    sharing: null,
    members: null,
    players: null,
    mods: null,
    modsFolder: '',
    modrinth: null,
    modrinthOffset: 0,
    modrinthSlug: '',
    modrinthServer: '',
    modUpdates: {},
    modUpdatesFailed: false,
    nodeToken: '',
    nodeTests: {},
    nodePairing: null,
    nodePairingTimer: null,
    nodePairingToken: 0,
    nodeRole: null,
    worlds: null,
    schedules: null,
    tasks: null,
    restore: null,
    worldDownload: null,
    join: null,
    actionPending: {},
    consoleStatus: '',
    consoleCanSend: false,
    switchOptions: null,
    switchPreview: null,
    switchPreviewSeq: 0,
    switchBusy: false,
    connectionLost: false,
  };

  let dashboardTimer = null;
  let createPreflight = null;
  let createPreflightSeq = 0;
  let createPreflightTimer = null;
  let createPreflightBusy = false;
  let createJavaInstalling = false;
  let createSubmitBusy = false;

  const SERVER_STATUS_ORDER = {
    running: 0,
    starting: 1,
    stopping: 2,
    running_untracked: 3,
    stopped_unexpectedly: 4,
    offline: 5,
    stopped: 6,
  };

  function sortedServers() {
    return state.servers.slice().sort((left, right) => {
      const leftRank = SERVER_STATUS_ORDER[left.status] ?? 7;
      const rightRank = SERVER_STATUS_ORDER[right.status] ?? 7;
      if (leftRank !== rightRank) return leftRank - rightRank;
      return String(left.name).localeCompare(String(right.name), undefined, { sensitivity: 'base' });
    });
  }

  function pendingActionLabel(id) {
    return state.actionPending[id] || '';
  }

  function serverBadgeClass(server, pending) {
    if (pending) return 'starting';
    if (server.error) return 'error';
    if (server.status === 'stopped_unexpectedly') return 'error';
    if (server.status === 'running_untracked' || server.status === 'running' || server.status === 'starting' || server.status === 'stopping') return server.status;
    return 'stopped';
  }

  function serverStatusText(server, pending) {
    return pending || server.status_label || server.status || 'Unknown';
  }

  const $ = (id) => document.getElementById(id);

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  // Clickable table rows must also work from the keyboard. Inner buttons keep
  // their own Enter and Space handling.
  function makeRowKeyboardClickable(row) {
    row.tabIndex = 0;
    row.addEventListener('keydown', (event) => {
      if (event.target !== row) return;
      if (event.key === 'Enter' || event.key === ' ') {
        event.preventDefault();
        row.click();
      }
    });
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
    let response;
    try {
      response = await fetch(path, init);
    } catch (_) {
      setConnectionNotice(true);
      const error = new Error('Cannot reach the Crafthost panel. Check that the panel is still running, then try again.');
      error.status = 0;
      throw error;
    }
    setConnectionNotice(false);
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

  // A slow jar or Java download can take minutes without changing its first
  // status line. After a short wait, add one plain hint so the page still
  // looks alive and the user knows to keep it open.
  const SLOW_DOWNLOAD_MS = 9000;
  const slowHintTimers = new Map();

  function startSlowHint(element, text) {
    stopSlowHint(element);
    const timer = setTimeout(() => {
      slowHintTimers.delete(element);
      element.textContent = text;
    }, SLOW_DOWNLOAD_MS);
    slowHintTimers.set(element, timer);
  }

  function stopSlowHint(element) {
    const timer = slowHintTimers.get(element);
    if (timer) {
      clearTimeout(timer);
      slowHintTimers.delete(element);
    }
  }

  // A short network drop must not look like a broken page. Keep the current
  // screen usable, show one banner, and clear it on the next successful call.
  function setConnectionNotice(lost) {
    if (lost === state.connectionLost) return;
    state.connectionLost = lost;
    const box = $('connection-notice');
    if (!box) return;
    box.hidden = !lost;
    if (!lost) showNotice('Connected to the Crafthost panel again.');
  }

  function showNotice(message, isError = false) {
    for (const notice of document.querySelectorAll('.notice:not(#node-token-box):not(.modrinth-notice):not(#members-invite-result):not(#invite-accept-success):not(#connection-notice)')) {
      notice.textContent = message;
      notice.className = isError ? 'notice error' : 'notice';
      notice.hidden = false;
    }
    if (state.noticeTimer) clearTimeout(state.noticeTimer);
    state.noticeTimer = setTimeout(() => {
      for (const notice of document.querySelectorAll('.notice:not(#node-token-box):not(.modrinth-notice):not(#members-invite-result):not(#invite-accept-success):not(#connection-notice)')) notice.hidden = true;
    }, isError ? 7000 : 3500);
  }

  function showLoginError(message) {
    const box = $('login-error');
    box.textContent = message;
    box.hidden = !message;
  }

  function setFieldError(id, message) {
    const box = $(id);
    if (!box) return;
    box.textContent = message || '';
    box.hidden = !message;
  }

  // Rebuilding a list or form replaces the focused element. Keep focus on the
  // same control when it still exists, or move it to a sensible neighbour.
  function preserveFocus(update, fallbackIds = []) {
    const active = document.activeElement;
    const activeId = active && active.id ? active.id : '';
    const focusKey = active && active.dataset ? active.dataset.focusKey : '';
    update();
    const usable = (node) => !!node && !node.disabled && node.offsetParent !== null;
    let next = activeId ? $(activeId) : null;
    if (!usable(next) && focusKey) {
      next = Array.from(document.querySelectorAll('[data-focus-key]'))
        .find((node) => node.dataset.focusKey === focusKey) || null;
    }
    if (!usable(next)) {
      for (const id of fallbackIds) {
        const candidate = $(id);
        if (usable(candidate)) {
          next = candidate;
          break;
        }
      }
    }
    if (usable(next) && next.focus) next.focus({ preventScroll: true });
  }

  // A disabled submit button loses focus in some browsers. Put focus back on
  // the control the user used as soon as saving is finished. When the browser
  // has already dropped focus to the page body, use the submit button.
  function restoreSaveFocus(target, fallback) {
    const usable = (node) => !!node
      && node.isConnected
      && !node.disabled
      && node.offsetParent !== null
      && typeof node.focus === 'function';
    const next = usable(target) ? target : usable(fallback) ? fallback : null;
    if (next) next.focus({ preventScroll: true });
  }

  function renderPanelVersion(data) {
    if (!data || !data.version) return;
    $('panel-version').textContent = `Crafthost ${data.version}${data.is_beta ? ' Beta' : ''}`;
  }

  function renderPanelUpdate(data) {
    const badge = $('panel-update');
    if (!badge) return;
    if (data && data.newer) {
      const latest = `${data.latest_version}${data.latest_is_beta ? ' Beta' : ''}`;
      badge.textContent = `Update ready: ${latest}`;
      badge.title = `Crafthost ${latest} is ready. You have ${data.current_version}. Open What's new to check and download it.`;
      badge.hidden = false;
    } else {
      badge.hidden = true;
      badge.textContent = '';
      badge.title = '';
    }
  }

  async function refreshPanelReleaseStatus() {
    if (!state.user) return;
    try {
      renderPanelVersion(await api('/api/about'));
    } catch (_) {
      // The version label keeps its last value while the panel is unreachable.
    }
    try {
      renderPanelUpdate(await api('/api/update'));
    } catch (_) {
      // Offline: keep a previously shown update badge instead of clearing it.
    }
  }

  function showLogin() {
    stopConsole();
    stopServerPoll();
    closeFeedback(true, false);
    state.csrf = '';
    state.user = null;
    state.createDefaultsLoaded = false;
    state.sessionInfo = null;
    state.accessTokens = [];
    state.sessions = [];
    state.restore = null;
    state.worldDownload = null;
    $('restore-modal').hidden = true;
    document.body.classList.remove('modal-open');
    $('backup-world-status').hidden = true;
    $('backup-world-download').disabled = false;
    state.accounts = [];
    state.account = null;
    state.totpSetup = null;
    state.totpRecovery = [];
    $('password-change-banner').hidden = true;
    $('app-view').hidden = true;
    $('login-view').hidden = false;
    $('login-password').value = '';
    $('login-code').value = '';
  }

  function canSeeAccounts() {
    return !!state.user && ['Owner', 'Admin'].includes(state.user.role);
  }

  function renderWho() {
    if (!state.user) {
      $('who').textContent = '';
      return;
    }
    const info = state.sessionInfo;
    const where = info && info.ip ? ` · ${info.ip}${info.via ? ` (${info.via})` : ''}` : '';
    $('who').textContent = `${state.user.username} · ${state.user.role}${where}`;
  }

  function showApp() {
    $('login-view').hidden = true;
    $('app-view').hidden = false;
    renderWho();
    const allowed = canSeeAccounts();
    $('accounts-button').hidden = !allowed;
    $('mobile-accounts').hidden = !allowed;
    $('audit-button').hidden = !allowed;
    $('mobile-audit').hidden = !allowed;
    const mustChange = !!state.user.must_change_password;
    $('password-change-banner').hidden = !mustChange;
    const path = window.location.pathname;
    let view = 'dashboard';
    if (mustChange) view = 'account';
    else if (path === '/accounts' && allowed) view = 'accounts';
    else if (path === '/audit' && allowed) view = 'audit';
    else if (path === '/account') view = 'account';
    setMobileView(view);
    startServerPoll();
    refreshPanelReleaseStatus();
    if (!mustChange) loadNotifications();
  }

  const NOTIFICATION_KIND_LABELS = {
    crash: 'Crash',
    restart: 'Restart',
    backup: 'Backup',
    task: 'Task',
    node: 'Node',
    server_update: 'Server update',
    disk: 'Disk space',
    resource: 'Resource',
    test: 'Test',
  };

  function notificationTime(at) {
    if (!at) return '—';
    const date = new Date(at * 1000);
    return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString();
  }

  function renderNotifications(data) {
    state.notifications = data;
    const unread = data.unread || 0;
    const button = $('notifications-button');
    if (button) button.textContent = unread > 0 ? `Notifications (${unread})` : 'Notifications';
    const list = $('notifications-list');
    if (!list) return;
    list.textContent = '';
    const items = data.items || [];
    $('notifications-empty').hidden = items.length > 0;
    for (const entry of items) {
      const card = document.createElement('article');
      card.className = entry.read ? 'notification-card' : 'notification-card unread';
      const meta = document.createElement('p');
      meta.className = 'notification-meta';
      const kind = NOTIFICATION_KIND_LABELS[entry.kind] || entry.kind || 'Event';
      meta.textContent = `${entry.read ? '' : 'NEW · '}${kind} · ${notificationTime(entry.at)}`;
      const title = document.createElement('strong');
      title.textContent = entry.title || '';
      const detail = document.createElement('p');
      detail.className = 'muted small';
      detail.textContent = entry.detail || '';
      card.append(meta, title, detail);
      list.append(card);
    }
    const settings = data.settings || {};
    $('notify-in-app').checked = !!settings.in_app;
    $('notify-discord').checked = !!settings.discord_enabled;
    $('notify-discord-webhook').value = settings.discord_webhook || '';
    $('notify-email').checked = !!settings.email_enabled;
    $('notify-email-to').value = settings.email_to || '';
    const canManage = !!data.can_manage;
    for (const id of ['notify-in-app', 'notify-discord', 'notify-discord-webhook', 'notify-email', 'notify-email-to', 'notifications-settings-save', 'notifications-settings-test', 'notifications-read', 'notifications-clear']) {
      const control = $(id);
      if (control) control.disabled = !canManage;
    }
    $('notifications-settings-locked').hidden = canManage;
  }

  async function loadNotifications() {
    if (!state.user || state.user.must_change_password) return;
    try {
      const data = await api('/api/notifications');
      renderNotifications(data);
    } catch (_) {
      // The connection notice already explains a lost panel connection.
    }
  }

  async function checkSession() {
    try {
      const response = await fetch('/api/session', { credentials: 'same-origin' });
      if (!response.ok) { showLogin(); return; }
      const data = await response.json();
      state.csrf = data.csrf_token || '';
      state.user = data.user;
      state.sessionInfo = data;
      showApp();
      if (state.user.must_change_password) {
        await loadAccount();
        return;
      }
      await loadServers();
      await loadNodes();
      await acceptPendingInvite();
      await applyDeepLink();
    } catch (_) {
      showLogin();
    }
  }

  // Opens a server and tab from a link such as /?server=<id>&tab=mods, used by
  // the desktop Mods & Plugins tab for servers on another node.
  async function applyDeepLink() {
    if (!state.user || state.user.must_change_password) return;
    const params = new URLSearchParams(window.location.search);
    const serverId = params.get('server') || '';
    const tab = params.get('tab') || '';
    if (!serverId) return;
    if (!state.servers.some((server) => server.id === serverId)) return;
    const cleanUrl = new URL(window.location.href);
    cleanUrl.searchParams.delete('server');
    cleanUrl.searchParams.delete('tab');
    window.history.replaceState(null, '', `${cleanUrl.pathname}${cleanUrl.search}${cleanUrl.hash}`);
    state.selectedId = null;
    selectServer(serverId);
    if (tab && document.querySelector(`.tab[data-tab="${tab}"]`)) switchTab(tab);
  }

  async function acceptPendingInvite() {
    if (!state.user || state.user.must_change_password) return;
    const code = new URLSearchParams(window.location.search).get('invite') || '';
    if (!code) return;
    try {
      const view = await api('/api/invites/accept', { method: 'POST', body: { code } });
      const cleanUrl = new URL(window.location.href);
      cleanUrl.searchParams.delete('invite');
      window.history.replaceState(null, '', `${cleanUrl.pathname}${cleanUrl.search}${cleanUrl.hash}`);
      showNotice(`You now have ${view.role_label} access to ${view.server_name}.`);
      state.selectedId = null;
      await loadServers();
      await loadNodes();
      if (view.server_id) selectServer(view.server_id);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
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
      try {
        state.sessionInfo = await api('/api/session');
      } catch (_) {
        state.sessionInfo = null;
      }
      showApp();
      if (state.user.must_change_password) {
        await loadAccount();
      } else {
        await loadServers();
        await loadNodes();
        await acceptPendingInvite();
        await applyDeepLink();
      }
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

  // Keeps the server status and action buttons current on every tab. The
  // console tab gets the same status from its own poll; without this, a server
  // started or stopped from Files, Backups or a phone card stayed "Starting"
  // or "Stopping" until the page was reloaded.
  const SERVER_POLL_MS = 2500;

  function stopServerPoll() {
    state.serverPollToken += 1;
    if (state.serverPollTimer) {
      clearTimeout(state.serverPollTimer);
      state.serverPollTimer = null;
    }
  }

  function startServerPoll() {
    stopServerPoll();
    if (!state.user || state.user.must_change_password) return;
    const token = state.serverPollToken;
    state.serverPollTimer = setTimeout(() => pollServerList(token), SERVER_POLL_MS);
  }

  function serverListKey(servers) {
    return servers
      .map((server) => [
        server.id,
        server.name || '',
        server.status || '',
        server.status_label || '',
        server.running ? 1 : 0,
        server.active ? 1 : 0,
        // Cards show live player count and resources, so a change there must
        // re-render the lists even when the server status stays the same.
        server.players_online ?? '',
        server.players_max ?? '',
        server.memory_mb ?? '',
        server.java_major ?? '',
        server.software || '',
        server.version || '',
        server.port || '',
        server.node_name || '',
        server.can_control ? 1 : 0,
        server.access || '',
        server.action_unavailable_reason || '',
        server.error || '',
      ].join(':'))
      .join('|');
  }

  async function pollServerList(token) {
    if (token !== state.serverPollToken || !state.user) return;
    try {
      const data = await api('/api/servers');
      if (token !== state.serverPollToken || !state.user) return;
      applyPolledServers(data.servers || []);
    } catch (error) {
      if (error.status === 401) return;
    }
    if (token === state.serverPollToken && state.user) {
      state.serverPollTimer = setTimeout(() => pollServerList(token), SERVER_POLL_MS);
    }
  }

  function applyPolledServers(servers) {
    const changed = serverListKey(state.servers) !== serverListKey(servers);
    state.servers = servers;
    if (!changed) return;
    if (state.selectedId && !servers.some((server) => server.id === state.selectedId)) {
      state.selectedId = null;
    }
    renderServers();
    if (state.selectedId) renderServerHeader();
    renderMobileDashboard();
    populateMobileServerSelect();
    if (libraryVisible()) loadDashboard();
    refreshActiveTab();
  }

  async function loadServers() {
    setFieldError('servers-error', '');
    try {
      const data = await api('/api/servers');
      state.servers = data.servers || [];
    } catch (error) {
      if (error.status === 401) return;
      setFieldError('servers-error', error.message);
      showNotice(error.message, true);
      if (state.servers.length === 0) {
        const noServer = $('no-server');
        noServer.textContent = `Servers could not be loaded: ${error.message}`;
        noServer.classList.remove('muted');
        noServer.classList.add('error');
        noServer.hidden = false;
        $('server-view').hidden = true;
      }
      return;
    }
    if (state.selectedId && !state.servers.some((server) => server.id === state.selectedId)) {
      state.selectedId = null;
    }
    renderServers();
    const noServer = $('no-server');
    noServer.classList.remove('error');
    noServer.classList.add('muted');
    noServer.textContent = state.servers.length === 0
      ? 'No servers yet. Use Create server on a node below, or ask an owner to give you access.'
      : 'Select a server to open its console, files and backups.';
    if (!state.selectedId) {
      if (isNarrowLayout()) {
        if (state.servers.length > 0) {
          selectServer(state.servers[0].id);
        } else {
          $('server-view').hidden = true;
          noServer.hidden = false;
        }
      } else {
        // The wide layout opens on the server cards and the panel-wide
        // dashboard, like the desktop library. A server opens on click.
        openLibrary();
      }
    } else {
      renderServerHeader();
    }
    renderMobileDashboard();
    populateMobileServerSelect();
  }

  // Nodes
  async function loadNodes() {
    setNodeError('');
    try {
      const data = await api('/api/nodes');
      state.nodes = data.nodes || [];
    } catch (error) {
      if (error.status === 401) return;
      state.nodes = [];
      if (error.status !== 403) setNodeError(error.message);
    }
    state.nodesLoaded = true;
    renderNodes();
    prefillCreateDefaults();
    updateMoveNodeForm();
  }

  function setNodeError(message) {
    const box = $('node-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function hideNodeToken() {
    state.nodeToken = '';
    $('node-token-box').hidden = true;
    $('node-token-value').textContent = '';
    $('node-token-title').textContent = '';
    $('node-token-note').textContent = '';
  }

  function showNodeToken(rotated, created = false) {
    state.nodeToken = rotated.token || '';
    $('node-token-title').textContent = created
      ? `New token for ${rotated.name}`
      : `New token for ${rotated.name}`;
    $('node-token-note').textContent = created
      ? `Copy this token now. It is shown once. Configure it on the node to register. Heartbeat every ${rotated.heartbeat_seconds} seconds; timeout after ${rotated.timeout_seconds} seconds.`
      : `Copy this token now. It is shown once. The old token stops working and the node must reconnect with the new token. Heartbeat every ${rotated.heartbeat_seconds} seconds; timeout after ${rotated.timeout_seconds} seconds.`;
    $('node-token-value').textContent = state.nodeToken;
    $('node-token-box').hidden = false;
  }

  async function rotateNodeToken(node, button) {
    if (!window.confirm(`Rotate the token for ${node.name}? The old token stops working at once and the node must reconnect with the new token.`)) return;
    button.disabled = true;
    setNodeError('');
    try {
      const rotated = await api('/api/nodes/rotate', {
        method: 'POST',
        body: { node_id: node.id },
      });
      showNodeToken(rotated, false);
      showNotice(`Token rotated for ${node.name}. Copy it now.`);
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
      button.disabled = false;
    }
  }

  async function removeNode(node, button) {
    const assigned = Number(node.assigned_servers || 0);
    if (assigned > 0) {
      setNodeError(node.remove_blocked_reason || `Node ${node.name} still has ${assigned} server(s). Remove or move them first.`);
      return;
    }
    if (!window.confirm(`Remove node ${node.name} from this panel? This forgets the node record.`)) return;
    button.disabled = true;
    setNodeError('');
    try {
      await api('/api/nodes/remove', {
        method: 'POST',
        body: { node_id: node.id },
      });
      if (state.nodeToken) hideNodeToken();
      if ($('node-edit-id').value === node.id) resetNodeForm();
      showNotice(`Node ${node.name} removed.`);
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
      button.disabled = false;
    }
  }

  function resetNodeForm() {
    $('node-form').hidden = true;
    $('node-form-error').hidden = true;
    $('node-form-error').textContent = '';
    $('node-edit-id').value = '';
    $('node-name').value = '';
    $('node-address').value = '';
    $('node-port').value = '38412';
    $('node-token').value = '';
    $('node-total-ram').value = '8192';
    $('node-total-disk').value = '102400';
    $('node-max-servers').value = '4';
    $('node-form-title').textContent = 'Add node';
    $('node-cancel').hidden = true;
  }

  function openNodeForm(node) {
    $('node-form').hidden = false;
    $('node-form-error').hidden = true;
    $('node-form-error').textContent = '';
    $('node-edit-id').value = node ? node.id : '';
    $('node-name').value = node ? node.name : '';
    $('node-address').value = node ? node.address : '';
    $('node-port').value = node && Number(node.port) > 0 ? String(node.port) : '38412';
    $('node-token').value = '';
    $('node-total-ram').value = node ? String(node.total_ram_mb || 0) : '8192';
    $('node-total-disk').value = node ? String(node.total_disk_mb || 0) : '102400';
    $('node-max-servers').value = node ? String(node.max_servers || 0) : '4';
    $('node-form-title').textContent = node ? `Edit node ${node.name}` : 'Add node';
    $('node-cancel').hidden = !node;
    $('node-name').focus();
  }

  async function testNode(node, button) {
    button.disabled = true;
    setNodeError('');
    try {
      const result = await api('/api/nodes/test', {
        method: 'POST',
        body: { node_id: node.id },
      });
      state.nodeTests[node.id] = { ok: !!result.ok, message: result.message || '' };
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
      button.disabled = false;
    }
  }

  async function changeNodeEnabled(node, disabled, button) {
    if (
      disabled &&
      !window.confirm(`Disable node ${node.name}? Servers on it are unavailable until you enable it again.`)
    ) {
      return;
    }
    button.disabled = true;
    setNodeError('');
    try {
      const result = await api(disabled ? '/api/nodes/disable' : '/api/nodes/enable', {
        method: 'POST',
        body: { node_id: node.id },
      });
      showNotice(result.message || `Node ${node.name} ${disabled ? 'disabled' : 'enabled'}.`);
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
      button.disabled = false;
    }
  }

  async function reconnectNode(node, button) {
    button.disabled = true;
    setNodeError('');
    try {
      const result = await api('/api/nodes/reconnect', {
        method: 'POST',
        body: { node_id: node.id },
      });
      state.nodeTests[node.id] = { ok: !!result.ok, message: result.message || '' };
      showNotice(
        result.ok
          ? `Node ${node.name} is online again.`
          : `Node ${node.name} is not reachable: ${result.message || 'no answer'}`,
        !result.ok,
      );
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
      button.disabled = false;
    }
  }

  // Pair a node: a short single-use code shown on this main computer. The
  // gateway stops as soon as the code is used, expires or the box is closed.
  function setPairingError(message) {
    const box = $('node-pairing-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function stopPairingPoll() {
    state.nodePairingToken += 1;
    if (state.nodePairingTimer) {
      clearTimeout(state.nodePairingTimer);
      state.nodePairingTimer = null;
    }
  }

  function renderNodePairing(view) {
    state.nodePairing = view;
    const active = !!(view && view.has_code);
    $('node-pairing-active').hidden = !active;
    const status = $('node-pairing-status');
    if (!active) {
      $('node-pairing-code').textContent = '';
      status.textContent = '';
      return;
    }
    $('node-pairing-code').textContent = view.display_code || '';
    if (view.state === 'active') {
      const minutes = Math.floor(view.remaining_secs / 60);
      const seconds = view.remaining_secs % 60;
      status.textContent = `Valid for ${minutes} min ${String(seconds).padStart(2, '0')} s. Enter this code on the other device under Connect as node.`;
    } else if (view.state === 'used') {
      status.textContent = 'A device paired with this code. It is listed below and connects outbound.';
    } else if (view.state === 'expired') {
      status.textContent = 'This code expired. Create a new code.';
    } else {
      status.textContent = 'This code is no longer valid. Create a new code.';
    }
  }

  async function pollNodePairing(token) {
    if (token !== state.nodePairingToken || $('node-pairing-box').hidden) return;
    try {
      const view = await api('/api/nodes/pairing');
      if (token !== state.nodePairingToken) return;
      const wasUsed = !!(state.nodePairing && state.nodePairing.state === 'used');
      renderNodePairing(view);
      setPairingError('');
      if (!wasUsed && view.state === 'used') {
        showNotice('A device paired with this code.');
        await loadNodes();
      }
    } catch (error) {
      if (error.status === 401) return;
      setPairingError(error.message || 'The pairing status could not be loaded.');
    }
    if (
      token === state.nodePairingToken &&
      state.nodePairing &&
      state.nodePairing.state === 'active'
    ) {
      state.nodePairingTimer = setTimeout(() => pollNodePairing(token), 2000);
    }
  }

  async function createNodePairing() {
    stopPairingPoll();
    setPairingError('');
    const button = $('node-pairing-create');
    if (button) button.disabled = true;
    try {
      const view = await api('/api/nodes/pairing', { method: 'POST' });
      $('node-pairing-box').hidden = false;
      renderNodePairing(view);
      const token = state.nodePairingToken;
      state.nodePairingTimer = setTimeout(() => pollNodePairing(token), 2000);
    } catch (error) {
      if (error.status !== 401) {
        $('node-pairing-box').hidden = false;
        setPairingError(error.message);
      }
    } finally {
      if (button) button.disabled = false;
    }
  }

  async function closeNodePairing() {
    stopPairingPoll();
    $('node-pairing-box').hidden = true;
    setPairingError('');
    state.nodePairing = null;
    try {
      await api('/api/nodes/pairing/stop', { method: 'POST' });
    } catch (error) {
      if (error.status !== 401) setNodeError(error.message);
    }
  }

  // Connect as node: pair this panel computer with another main computer and
  // run its outbound node agent in this panel process.
  function setNodeRoleError(message) {
    const box = $('node-role-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function setNodeRoleNotice(message) {
    const box = $('node-role-notice');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function renderNodeRole(role) {
    state.nodeRole = role;
    const paired = $('node-role-paired');
    const running = $('node-role-running');
    const stop = $('node-role-stop');
    if (role && role.paired) {
      paired.hidden = false;
      paired.textContent = `Connected as ${role.name || 'this device'} to ${role.panel_url} (node ${role.node_id || 'unknown'}).`;
      running.hidden = false;
      running.textContent = role.running
        ? 'The node agent is running in this panel.'
        : 'The node agent is not running. Connect again or restart the panel.';
      stop.hidden = !role.running;
    } else {
      paired.hidden = true;
      paired.textContent = '';
      running.hidden = true;
      running.textContent = '';
      stop.hidden = true;
    }
  }

  async function loadNodeRole() {
    try {
      const role = await api('/api/node-role');
      renderNodeRole(role);
      setNodeRoleError('');
    } catch (error) {
      if (error.status !== 401) setNodeRoleError(error.message);
    }
  }

  async function openNodeRole() {
    $('node-role-box').hidden = false;
    setNodeRoleError('');
    setNodeRoleNotice('');
    await loadNodeRole();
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
      row.append(el('td', '', node.local ? '—' : String(node.port || '—')));
      row.lastElementChild.dataset.label = 'Port';
      const lastSeen = node.last_seen
        ? new Date(node.last_seen * 1000).toLocaleString()
        : 'Never';
      const stats = node.stats || {};
      const cpu = stats.cpu_percent === null || stats.cpu_percent === undefined
        ? 'n/a'
        : `${Math.round(stats.cpu_percent)}%`;
      row.append(el('td', '', lastSeen));
      row.lastElementChild.dataset.label = 'Last contact';
      const servers = String(node.server_count || 0);
      row.append(el('td', '', servers));
      row.lastElementChild.dataset.label = 'Servers';
      row.lastElementChild.title = (node.servers || []).join(', ');
      if (node.status === 'offline' || node.status === 'disabled') {
        row.lastElementChild.title = node.last_seen
          ? `Last reported servers before offline: ${(node.servers || []).join(', ') || 'none'}`
          : 'No heartbeat received yet';
      }
      row.append(el('td', '', String(node.running_servers || 0)));
      row.lastElementChild.dataset.label = 'Running';
      row.append(el('td', '', node.agent_version || 'unknown'));
      row.lastElementChild.dataset.label = 'Agent';
      const memory = stats.memory_used_bytes === null || stats.memory_used_bytes === undefined
        ? `? / ${formatOptionalBytes(stats.memory_total_bytes)}`
        : `${formatBytes(stats.memory_used_bytes)} / ${formatOptionalBytes(stats.memory_total_bytes)}`;
      row.append(el('td', '', cpu));
      row.lastElementChild.dataset.label = 'CPU';
      row.append(el('td', '', memory));
      row.lastElementChild.dataset.label = 'Memory';
      row.append(el('td', '', formatOptionalBytes(stats.disk_free_bytes)));
      row.lastElementChild.dataset.label = 'Disk free';
      const freeParts = [];
      if (node.free_ram_mb !== null && node.free_ram_mb !== undefined) {
        freeParts.push(`RAM ${formatBytes(Number(node.free_ram_mb) * 1024 * 1024)} free`);
      } else if (stats.memory_total_bytes !== null && stats.memory_total_bytes !== undefined) {
        const total = Number(stats.memory_total_bytes);
        const used = Number(stats.memory_used_bytes || 0);
        freeParts.push(`RAM ${formatBytes(Math.max(total - used, 0))} free`);
      }
      if (node.free_disk_mb !== null && node.free_disk_mb !== undefined) {
        freeParts.push(`Disk ${formatBytes(Number(node.free_disk_mb) * 1024 * 1024)} free`);
      }
      if (node.max_servers) {
        freeParts.push(`${node.assigned_servers || 0}/${node.max_servers} servers`);
      }
      const freeCell = el('td', '', freeParts.join(' · ') || 'n/a');
      freeCell.dataset.label = 'Free capacity';
      row.append(freeCell);
      const usage = node.server_usage || {};
      const limitParts = [];
      const percent = (value) => (value === null || value === undefined ? '' : ` (${Math.round(value)}%)`);
      if (usage.ram_limit_bytes) {
        const used = usage.ram_used_bytes === null || usage.ram_used_bytes === undefined
          ? 'n/a'
          : formatBytes(usage.ram_used_bytes);
        limitParts.push(`RAM ${used} / ${formatBytes(usage.ram_limit_bytes)}${percent(usage.ram_percent)}`);
      }
      if (usage.disk_limit_bytes) {
        const used = usage.disk_used_bytes === null || usage.disk_used_bytes === undefined
          ? 'n/a'
          : formatBytes(usage.disk_used_bytes);
        limitParts.push(`Disk ${used} / ${formatBytes(usage.disk_limit_bytes)}${percent(usage.disk_percent)}`);
      }
      if (!limitParts.length && usage.ram_used_bytes !== null && usage.ram_used_bytes !== undefined) {
        limitParts.push(`RAM ${formatBytes(usage.ram_used_bytes)} used`);
      }
      if (!limitParts.length && usage.disk_used_bytes !== null && usage.disk_used_bytes !== undefined) {
        limitParts.push(`Disk ${formatBytes(usage.disk_used_bytes)} used`);
      }
      const limitsCell = el('td', '', limitParts.join(' · ') || 'n/a');
      limitsCell.dataset.label = 'Server limits';
      if (usage.resource_warning) {
        limitsCell.classList.add('limit-warning');
        limitsCell.title = 'Server RAM or disk usage is at or above 85% of the configured limit.';
      }
      row.append(limitsCell);
      const test = state.nodeTests[node.id];
      const testCell = el('td', `node-test-result ${test ? (test.ok ? 'ok' : 'failed') : ''}`, test ? test.message : '—');
      testCell.dataset.label = 'Connection test';
      row.append(testCell);
      const actions = el('td', 'node-actions');
      actions.dataset.label = 'Actions';
      const testButton = el('button', 'btn small', 'Test');
      testButton.type = 'button';
      testButton.disabled = !!node.local;
      if (node.local) testButton.title = 'The local node is always reachable.';
      else testButton.addEventListener('click', () => testNode(node, testButton));
      const disabled = node.status === 'disabled';
      const reconnect = el('button', 'btn small', 'Reconnect');
      reconnect.type = 'button';
      reconnect.disabled = !!node.local || disabled;
      if (node.local) reconnect.title = 'The local node is always reachable.';
      else if (disabled) reconnect.title = 'Enable the node before reconnecting.';
      else reconnect.addEventListener('click', () => reconnectNode(node, reconnect));
      const edit = el('button', 'btn small', 'Edit');
      edit.type = 'button';
      edit.disabled = !!node.local;
      if (node.local) edit.title = 'The local node cannot be edited.';
      else edit.addEventListener('click', () => openNodeForm(node));
      const toggle = el('button', `btn small${disabled ? '' : ' danger'}`, disabled ? 'Enable' : 'Disable');
      toggle.type = 'button';
      toggle.disabled = !!node.local;
      if (node.local) toggle.title = 'The local node cannot be disabled.';
      else toggle.addEventListener('click', () => changeNodeEnabled(node, !disabled, toggle));
      const rotate = el('button', 'btn small', 'Rotate token');
      rotate.type = 'button';
      rotate.disabled = !!node.local;
      if (node.local) rotate.title = 'The local node has no token to rotate.';
      else rotate.addEventListener('click', () => rotateNodeToken(node, rotate));
      const remove = el('button', 'btn small danger', 'Remove');
      remove.type = 'button';
      const assigned = Number(node.assigned_servers || 0);
      remove.disabled = !!node.local || assigned > 0;
      if (node.local) remove.title = 'The local node cannot be removed.';
      else if (assigned > 0) remove.title = node.remove_blocked_reason || 'Remove or move the servers on this node first.';
      else remove.addEventListener('click', () => removeNode(node, remove));
      actions.append(testButton, reconnect, edit, toggle, rotate, remove);
      row.append(actions);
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
    const requestedRam = Number($('create-memory')?.value) || 0;
    select.replaceChildren();
    for (const node of state.nodes) {
      if (node.status === 'disabled' || node.status === 'offline') continue;
      if (node.free_ram_mb !== null && node.free_ram_mb !== undefined && requestedRam > Number(node.free_ram_mb)) continue;
      if (node.free_disk_mb !== null && node.free_disk_mb !== undefined && Number(node.free_disk_mb) < 2048) continue;
      if (node.max_servers > 0 && Number(node.assigned_servers || 0) >= Number(node.max_servers)) continue;
      const free = [];
      if (node.free_ram_mb !== null && node.free_ram_mb !== undefined) free.push(`${formatBytes(Number(node.free_ram_mb) * 1024 * 1024)} RAM free`);
      if (node.free_disk_mb !== null && node.free_disk_mb !== undefined) free.push(`${formatBytes(Number(node.free_disk_mb) * 1024 * 1024)} disk free`);
      const base = node.local ? `${node.name} (local)` : node.name;
      const option = el('option', '', free.length ? `${base} — ${free.join(', ')}` : base);
      option.value = node.id;
      select.append(option);
    }
    if (previous && Array.from(select.options).some((option) => option.value === previous)) {
      select.value = previous;
    } else if (select.options.length > 0) {
      select.selectedIndex = 0;
    }
    updateCreateNodeHint();
    scheduleCreatePreflight();
  }

  // Shows the load of the chosen node and keeps Create disabled with a reason
  // when no node can take a new server right now.
  function updateCreateNodeHint() {
    const select = $('create-node');
    const hint = $('create-node-hint');
    const button = $('create-submit');
    if (!select || !hint || !button) return false;
    const node = state.nodes.find((item) => item.id === select.value);
    const online = !!node && node.status !== 'offline' && node.status !== 'disabled';
    if (!online) {
      const anyOnline = state.nodes.some((item) => !item.local && item.status !== 'offline' && item.status !== 'disabled');
      hint.textContent = anyOnline
        ? 'No node has enough free capacity for this server. Lower the memory or free capacity on a node.'
        : 'No node is online. Wait until a node reconnects or open the Nodes tab, then try again.';
      button.disabled = true;
      button.title = anyOnline ? 'No node has enough free capacity.' : 'No node is online.';
      return false;
    }
    const label = node.local ? `${node.name} (local)` : node.name;
    const stats = node.stats || {};
    const parts = [];
    if (node.free_ram_mb !== null && node.free_ram_mb !== undefined) {
      parts.push(`Free memory: ${formatBytes(Number(node.free_ram_mb) * 1024 * 1024)}`);
    } else if (stats.memory_total_bytes !== null && stats.memory_total_bytes !== undefined) {
      const total = Number(stats.memory_total_bytes);
      const used = Number(stats.memory_used_bytes || 0);
      parts.push(`Free memory: ${formatBytes(Math.max(total - used, 0))} of ${formatBytes(total)}`);
    }
    if (node.free_disk_mb !== null && node.free_disk_mb !== undefined) {
      parts.push(`Free disk: ${formatBytes(Number(node.free_disk_mb) * 1024 * 1024)}`);
    } else if (stats.disk_free_bytes !== null && stats.disk_free_bytes !== undefined) {
      parts.push(`Disk free: ${formatBytes(stats.disk_free_bytes)}`);
    }
    if (node.max_servers) {
      parts.push(`Servers: ${node.assigned_servers || 0} of ${node.max_servers}`);
    }
    hint.textContent = parts.length
      ? `${label} is online. ${parts.join(' · ')}.`
      : `${label} is online. The node creates the folder and downloads the server jar.`;
    const ready = !!createPreflight && createPreflight.can_create;
    button.disabled = !ready || createPreflightBusy || createJavaInstalling || createSubmitBusy;
    if (!createPreflight) button.title = 'Checking the server settings...';
    else if (!createPreflight.can_create) button.title = 'Fix the checks before creating the server.';
    else button.title = createPreflightBusy ? 'Checking the server settings...' : '';
    return true;
  }

  // Fills the latest stable Minecraft release into the create form once per
  // page load. A failed lookup keeps the field empty and shows the server's
  // plain typing hint instead of blocking the form.
  async function prefillCreateDefaults() {
    if (state.createDefaultsLoaded || !state.user || state.user.must_change_password) return;
    if (!state.nodesLoaded) return;
    state.createDefaultsLoaded = true;
    const note = $('create-defaults-note');
    try {
      const data = await api('/api/servers/create-defaults');
      if (!$('create-version').value.trim() && data.version) {
        $('create-version').value = data.version;
        scheduleCreatePreflight();
      }
      if (data.note) {
        note.textContent = data.note;
        note.hidden = false;
      }
    } catch (error) {
      // A viewer cannot create servers; leave the form as it is.
      if (error.status !== 401 && error.status !== 403) {
        note.textContent = 'The latest Minecraft version could not be loaded. Type a version, for example 1.21.4.';
        note.hidden = false;
      }
    }
  }

  function createFormPayload() {
    return {
      node_id: $('create-node').value,
      name: $('create-name').value,
      software: $('create-software').value,
      version: $('create-version').value,
      port: Number($('create-port').value) || 0,
      memory_mb: Number($('create-memory').value) || 0,
      players: Number($('create-players').value) || 20,
      accept_eula: $('create-eula').checked,
      folder: $('create-folder').value,
    };
  }

  function scheduleCreatePreflight() {
    clearTimeout(createPreflightTimer);
    createPreflightTimer = setTimeout(() => runCreatePreflight(), 250);
  }

  // Provision progress carries one entry per update, including byte counters
  // during the jar download. Keep the named stages only so the finished form
  // shows a short list instead of a wall of percentages.
  function createProgressSummary(progress) {
    const stages = [];
    for (const entry of progress || []) {
      const text = String(entry || '').trim();
      const labeled = /^\d+%\s*(.*)$/.exec(text);
      const label = (labeled ? labeled[1] : text).trim();
      if (!label) continue;
      if (/^[\d.]+\s*(B|KB|MB|GB)(?:\s*\/\s*[\d.]+\s*(B|KB|MB|GB))?$/i.test(label)) continue;
      if (stages[stages.length - 1] !== label) stages.push(label);
    }
    return stages;
  }

  async function runCreatePreflight() {
    if (!updateCreateNodeHint()) return;
    if (!$('create-name').value.trim() || !$('create-folder').value.trim()) {
      // An empty form (at start or after a successful create) has nothing to
      // check yet; showing missing-field problems there only confuses.
      ++createPreflightSeq;
      createPreflight = null;
      createPreflightBusy = false;
      $('create-review').hidden = true;
      updateCreateNodeHint();
      return;
    }
    const seq = ++createPreflightSeq;
    createPreflightBusy = true;
    updateCreateNodeHint();
    try {
      const result = await api('/api/servers/preflight', {
        method: 'POST',
        body: createFormPayload(),
      });
      if (seq !== createPreflightSeq) return;
      createPreflight = result;
      renderCreatePreflight(result);
    } catch (error) {
      if (seq !== createPreflightSeq) return;
      createPreflight = null;
      $('create-review').hidden = true;
      if (error.status !== 401) setFieldError('create-error', error.message);
    } finally {
      if (seq === createPreflightSeq) {
        createPreflightBusy = false;
        updateCreateNodeHint();
      }
    }
  }

  function renderCreatePreflight(result) {
    setFieldError('create-name-error', result.name_error || '');
    setFieldError('create-version-error', result.version_error || '');
    const review = $('create-review');
    review.hidden = false;
    const list = $('create-checks');
    list.replaceChildren();
    for (const finding of result.findings || []) {
      const item = el('li', `create-check ${finding.severity}`);
      const badge = el(
        'span',
        `check-badge ${finding.severity}`,
        finding.severity === 'ok' ? 'OK' : finding.severity === 'warning' ? 'Note' : 'Problem'
      );
      const body = el('div', 'create-check-body');
      const head = el('div', 'create-check-head');
      head.append(el('strong', '', finding.title), el('span', '', finding.detail));
      body.append(head);
      if (finding.fix) {
        const fixButton = el('button', 'btn small', finding.fix.label);
        fixButton.type = 'button';
        fixButton.addEventListener('click', () => applyCreateFix(finding.fix, fixButton));
        body.append(fixButton);
      }
      item.append(badge, body);
      list.append(item);
    }
  }

  async function applyCreateFix(fix, button) {
    setFieldError('create-error', '');
    const note = $('create-fix-note');
    note.hidden = true;
    note.textContent = '';
    const progress = $('create-progress');
    if (fix.action === 'use_recommended_ram' && fix.value) {
      $('create-memory').value = String(fix.value);
    } else if (fix.action === 'find_free_port' && fix.value) {
      $('create-port').value = String(fix.value);
    } else if (fix.action === 'accept_eula') {
      $('create-eula').checked = true;
    } else if (fix.action === 'choose_folder') {
      $('create-folder').focus();
      $('create-folder').select();
    } else if (fix.action === 'download_java') {
      createJavaInstalling = true;
      button.disabled = true;
      button.textContent = `Downloading Java ${fix.value}...`;
      progress.hidden = false;
      progress.textContent = button.textContent;
      startSlowHint(progress, `Still downloading Java ${fix.value}. The runtime is about 200 MB and can take a few minutes; keep this page open.`);
      updateCreateNodeHint();
      try {
        await api('/api/servers/preflight/java', {
          method: 'POST',
          body: { node_id: $('create-node').value, major: fix.value },
        });
      } catch (error) {
        if (error.status !== 401) setFieldError('create-error', error.message);
      } finally {
        stopSlowHint(progress);
        createJavaInstalling = false;
        progress.hidden = true;
      }
    } else if (fix.action === 'use_loader') {
      const label = String(fix.label || '').replace(/^Use /, '');
      const select = $('create-software');
      if (Array.from(select.options).some((option) => option.value === label)) {
        select.value = label;
      }
    } else if (fix.action === 'reload_loader') {
      // The next preflight run tries the loader catalog again.
    } else if (fix.action === 'set_up_tunnel') {
      note.textContent = 'Open the desktop app to set up playit.gg, then check again.';
      note.hidden = false;
      return;
    }
    await runCreatePreflight();
  }

  $('refresh-nodes').addEventListener('click', loadNodes);
  $('node-add').addEventListener('click', () => openNodeForm(null));
  $('node-pairing-create').addEventListener('click', createNodePairing);
  $('node-pairing-close').addEventListener('click', closeNodePairing);
  $('node-pairing-new').addEventListener('click', createNodePairing);
  $('node-pairing-copy').addEventListener('click', async () => {
    const code = $('node-pairing-code').textContent;
    if (!code) return;
    try {
      await navigator.clipboard.writeText(code);
      showNotice('Pairing code copied.');
    } catch (_) {
      showNotice('Copy failed. Select the code and copy it by hand.', true);
    }
  });
  $('node-role-open').addEventListener('click', openNodeRole);
  $('node-role-close').addEventListener('click', () => {
    $('node-role-box').hidden = true;
    setNodeRoleError('');
    setNodeRoleNotice('');
  });
  $('node-role-code-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    setNodeRoleError('');
    setNodeRoleNotice('');
    const button = $('node-role-connect');
    button.disabled = true;
    try {
      const role = await api('/api/node-role/connect', {
        method: 'POST',
        body: {
          code: $('node-role-code').value.trim(),
          name: $('node-role-name').value.trim(),
        },
      });
      renderNodeRole(role);
      $('node-role-code').value = '';
      setNodeRoleNotice('Paired. This computer connects out to the main computer as a node and opens no port.');
    } catch (error) {
      if (error.status !== 401) setNodeRoleError(error.message);
    } finally {
      button.disabled = false;
    }
  });
  $('node-role-manual-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    setNodeRoleError('');
    setNodeRoleNotice('');
    const button = $('node-role-manual-connect');
    button.disabled = true;
    try {
      const role = await api('/api/node-role/connect-manual', {
        method: 'POST',
        body: {
          panel_url: $('node-role-url').value.trim(),
          token: $('node-role-token').value.trim(),
          name: $('node-role-name').value.trim(),
        },
      });
      renderNodeRole(role);
      $('node-role-token').value = '';
      setNodeRoleNotice('Connected with the node token. This computer connects out to the main computer.');
    } catch (error) {
      if (error.status !== 401) setNodeRoleError(error.message);
    } finally {
      button.disabled = false;
    }
  });
  $('node-role-stop').addEventListener('click', async () => {
    setNodeRoleError('');
    setNodeRoleNotice('');
    const button = $('node-role-stop');
    button.disabled = true;
    try {
      const role = await api('/api/node-role/stop', { method: 'POST' });
      renderNodeRole(role);
      setNodeRoleNotice('Node agent stopped. The saved connection starts again when the panel starts.');
    } catch (error) {
      if (error.status !== 401) setNodeRoleError(error.message);
    } finally {
      button.disabled = false;
    }
  });
  $('node-cancel').addEventListener('click', resetNodeForm);
  $('node-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const errorBox = $('node-form-error');
    errorBox.hidden = true;
    errorBox.textContent = '';
    const button = $('node-save');
    button.disabled = true;
    const editingId = $('node-edit-id').value.trim();
    const payload = {
      name: $('node-name').value.trim(),
      address: $('node-address').value.trim(),
      port: Number($('node-port').value) || 0,
      token: $('node-token').value.trim(),
      total_ram_mb: Number($('node-total-ram').value) || 0,
      total_disk_mb: Number($('node-total-disk').value) || 0,
      max_servers: Number($('node-max-servers').value) || 0,
    };
    try {
      const saved = editingId
        ? await api('/api/nodes/update', { method: 'POST', body: { ...payload, node_id: editingId } })
        : await api('/api/nodes', { method: 'POST', body: payload });
      if (saved.token) showNodeToken(saved, true);
      showNotice(editingId ? `Node ${saved.name} updated.` : `Node ${saved.name} added.`);
      resetNodeForm();
      await loadNodes();
    } catch (error) {
      errorBox.textContent = error.message;
      errorBox.hidden = false;
      button.disabled = false;
    }
  });
  $('node-token-close').addEventListener('click', hideNodeToken);
  $('node-token-copy').addEventListener('click', async () => {
    if (!state.nodeToken) return;
    try {
      await navigator.clipboard.writeText(state.nodeToken);
      showNotice('Token copied.');
    } catch (_) {
      showNotice('Copy failed. Select the token and copy it by hand.', true);
    }
  });

  function isNetworkFolderPath(value) {
    const text = String(value || '').trim();
    if (text.startsWith('\\')) return text.split('\\').filter(Boolean).length >= 2;
    if (text.startsWith('//')) return text.split('/').filter(Boolean).length >= 2;
    return false;
  }

  function updateCreateNetworkHint() {
    const hint = $('create-network-hint');
    if (!hint) return;
    const folder = $('create-folder').value.trim();
    const network = isNetworkFolderPath(folder);
    hint.hidden = !network;
    hint.textContent = network
      ? `${folder} is on a network drive. Minecraft servers on a network drive can be slower, file locks can fail and backups take longer. A local folder is more reliable.`
      : '';
  }

  $('create-node').addEventListener('change', () => {
    updateCreateNodeHint();
    scheduleCreatePreflight();
  });
  $('create-folder').addEventListener('input', updateCreateNetworkHint);
  $('create-folder').addEventListener('change', updateCreateNetworkHint);
  for (const id of [
    'create-name', 'create-software', 'create-version', 'create-port', 'create-memory',
    'create-players', 'create-motd', 'create-folder', 'create-eula', 'create-start',
  ]) {
    const control = $(id);
    if (!control) continue;
    control.addEventListener('input', scheduleCreatePreflight);
    control.addEventListener('change', scheduleCreatePreflight);
  }
  $('create-memory').addEventListener('input', () => {
    if (state.nodesLoaded) renderNodes();
  });

  $('create-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    setFieldError('create-error', '');
    if (!updateCreateNodeHint()) return;
    if (createSubmitBusy || createJavaInstalling || !createPreflight || !createPreflight.can_create) return;
    if ($('create-start').checked && !$('create-eula').checked) {
      setFieldError('create-error', 'Accept the Minecraft EULA to start the server after creation.');
      return;
    }
    const button = $('create-submit');
    const progress = $('create-progress');
    createSubmitBusy = true;
    button.disabled = true;
    progress.hidden = false;
    progress.textContent = 'Creating the server on the node...';
    startSlowHint(progress, 'Still creating the server. The server download can take a few minutes on a slow connection; keep this page open.');
    try {
      const result = await api('/api/servers', {
        method: 'POST',
        body: {
          ...createFormPayload(),
          motd: $('create-motd').value,
          start_after: $('create-start').checked,
        },
      });
      const steps = createProgressSummary(result.progress).join(' · ');
      progress.textContent = result.started
        ? `${steps || 'Server created.'} · Server started.`
        : (steps || 'Server created.');
      if (result.start_error) {
        showNotice(`Created ${result.name}, but it did not start: ${result.start_error}`, true);
      } else {
        showNotice(`Created ${result.name} on its node.`);
      }
      $('create-name').value = '';
      $('create-folder').value = '';
      updateCreateNetworkHint();
      $('create-motd').value = '';
      $('create-start').checked = false;
      await loadServers();
      await loadNodes();
    } catch (error) {
      progress.hidden = true;
      if (error.status !== 401) setFieldError('create-error', error.message);
    } finally {
      stopSlowHint(progress);
      createSubmitBusy = false;
      updateCreateNodeHint();
      scheduleCreatePreflight();
    }
  });

  // Library view: server cards and the panel-wide overview. On the phone the
  // library is the Servers dashboard tab; on the wide layout it is its own
  // view in the content area, opened by All servers or when no server is open.
  function isNarrowLayout() {
    return typeof window.matchMedia === 'function' && window.matchMedia('(max-width: 820px)').matches;
  }

  function libraryVisible() {
    return isNarrowLayout() ? state.mobileView === 'dashboard' : state.libraryOpen;
  }

  function setLibraryOpen(open) {
    state.libraryOpen = open;
    $('app-view').dataset.library = open ? 'open' : 'closed';
    if (open) {
      $('mobile-dashboard').hidden = false;
      loadDashboard();
    } else {
      stopDashboardPoll();
      if (!isNarrowLayout()) $('mobile-dashboard').hidden = true;
    }
  }

  function closeLibrary() {
    if (state.libraryOpen || $('app-view').dataset.library === 'open') setLibraryOpen(false);
  }

  function openLibrary() {
    if (isNarrowLayout()) {
      setMobileView('dashboard');
      return;
    }
    state.selectedId = null;
    stopConsole();
    $('server-view').hidden = true;
    $('no-server').hidden = true;
    renderServers();
    renderMobileDashboard();
    setLibraryOpen(true);
  }

  function openCreateServer() {
    if (isNarrowLayout()) {
      setMobileView('create');
      return;
    }
    const box = $('create-server-box');
    box.open = true;
    box.scrollIntoView({ block: 'nearest' });
    $('create-name').focus();
  }

  // Mobile navigation and Dashboard
  function setMobileView(view) {
    if (state.user && state.user.must_change_password) view = 'account';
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
    if (view === 'accounts' || view === 'audit' || view === 'account') closeLibrary();
    $('mobile-dashboard').hidden = view !== 'dashboard';
    $('mobile-server-bar').hidden = view !== 'servers' || state.servers.length === 0;
    $('accounts-view').hidden = view !== 'accounts';
    $('audit-view').hidden = view !== 'audit';
    $('account-view').hidden = view !== 'account';
    if (view !== 'dashboard') stopDashboardPoll();
    if (view === 'dashboard') {
      renderMobileDashboard();
      if (isNarrowLayout()) loadDashboard();
    }
    if (view === 'servers') populateMobileServerSelect();
    if (view === 'create') $('create-server-box').open = true;
    if ((view === 'nodes' || view === 'create') && !state.nodesLoaded) loadNodes();
    if (view === 'accounts') loadAccounts();
    if (view === 'audit') loadAudit();
    if (view === 'account') loadAccount();
  }

  // Panel-wide overview: server counts plus live host load and peaks.
  const DASHBOARD_POLL_MS = 5000;

  function stopDashboardPoll() {
    if (dashboardTimer) {
      clearTimeout(dashboardTimer);
      dashboardTimer = null;
    }
  }

  async function loadDashboard() {
    if (!state.user || state.user.must_change_password) return;
    try {
      state.dashboard = await api('/api/dashboard');
      setFieldError('dashboard-error', '');
      renderDashboard();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('dashboard-error', error.message || 'The dashboard could not be loaded.');
      }
    }
    scheduleDashboardPoll();
  }

  function scheduleDashboardPoll() {
    if (dashboardTimer) {
      clearTimeout(dashboardTimer);
      dashboardTimer = null;
    }
    if (!state.user || state.user.must_change_password || !libraryVisible()) return;
    dashboardTimer = setTimeout(loadDashboard, DASHBOARD_POLL_MS);
  }

  function formatPercent(value) {
    return value === null || value === undefined ? '—' : `${Number(value).toFixed(1)}%`;
  }

  function renderDashboard() {
    const data = state.dashboard;
    if (!data) return;
    const summary = $('dashboard-summary');
    summary.replaceChildren();
    const items = [];
    const offlineNote = data.servers_offline > 0
      ? `${data.servers_offline} on an offline node`
      : null;
    items.push([
      'Servers',
      data.servers_total > 0 ? `${data.servers_running} / ${data.servers_total} running` : 'None yet',
      offlineNote,
    ]);
    if (data.players_online !== null && data.players_online !== undefined) {
      items.push(['Players online', String(data.players_online), null]);
    }
    if (data.can_view_host) {
      items.push([
        'CPU',
        formatPercent(data.cpu_percent),
        `peak ${formatPercent(data.cpu_peak_percent)}`,
      ]);
      const memory = data.memory_used_bytes !== null && data.memory_used_bytes !== undefined
        && data.memory_total_bytes !== null && data.memory_total_bytes !== undefined
        ? `${formatBytes(data.memory_used_bytes)} / ${formatBytes(data.memory_total_bytes)}`
        : '—';
      items.push([
        'Memory',
        memory,
        data.memory_peak_bytes !== null && data.memory_peak_bytes !== undefined
          ? `peak ${formatBytes(data.memory_peak_bytes)}`
          : null,
      ]);
      items.push([
        'Disk free',
        data.disk_free_bytes === null || data.disk_free_bytes === undefined ? '—' : formatBytes(data.disk_free_bytes),
        null,
      ]);
      items.push(['Nodes', `${data.nodes_online} / ${data.nodes_total} online`, null]);
    }
    for (const [label, value, peak] of items) {
      const card = el('div', 'stat-card');
      card.append(el('span', 'stat-label', label));
      card.append(el('strong', 'stat-value', value));
      if (peak) card.append(el('span', 'dashboard-peak', peak));
      summary.append(card);
    }
    const nodes = data.can_view_host ? (data.nodes || []) : [];
    const wrap = $('dashboard-nodes-wrap');
    const rows = $('dashboard-node-rows');
    rows.replaceChildren();
    wrap.hidden = nodes.length === 0;
    for (const node of nodes) {
      const row = el('tr');
      const name = el('td', '', node.name);
      name.dataset.label = 'Node';
      const status = el('td');
      status.dataset.label = 'Status';
      const statusLabel = node.status === 'online' ? 'Online' : node.status === 'disabled' ? 'Disabled' : 'Offline';
      const badge = node.status === 'online' ? 'running' : node.status === 'disabled' ? 'stopped' : 'error';
      status.append(el('span', `badge ${badge}`, statusLabel));
      const cpu = el('td', '', formatPercent(node.cpu_percent));
      cpu.dataset.label = 'CPU';
      const peakCpu = el('td', '', formatPercent(node.cpu_peak_percent));
      peakCpu.dataset.label = 'Peak CPU';
      const memory = node.memory_used_bytes !== null && node.memory_used_bytes !== undefined
        && node.memory_total_bytes !== null && node.memory_total_bytes !== undefined
        ? `${formatBytes(node.memory_used_bytes)} / ${formatBytes(node.memory_total_bytes)}`
        : '—';
      const memoryCell = el('td', '', memory);
      memoryCell.dataset.label = 'Memory';
      const peakMemory = el('td', '', formatOptionalBytes(node.memory_peak_bytes));
      peakMemory.dataset.label = 'Peak memory';
      const disk = el('td', '', formatOptionalBytes(node.disk_free_bytes));
      disk.dataset.label = 'Disk free';
      const servers = el('td', '', node.servers_total > 0
        ? `${node.servers_running} / ${node.servers_total} running`
        : 'No servers');
      servers.dataset.label = 'Servers';
      row.append(name, status, cpu, peakCpu, memoryCell, peakMemory, disk, servers);
      rows.append(row);
    }
    $('dashboard-note').textContent = data.can_view_host
      ? 'CPU, memory and disk cover the local node and every remote node. Peaks last until the panel restarts.'
      : 'Host load and peaks are visible to owners and admins.';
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
    for (const server of sortedServers()) {
      const pendingLabel = pendingActionLabel(server.id);
      const online = server.status === 'running' || server.status === 'running_untracked';
      const pending = !!pendingLabel || server.status === 'starting' || server.status === 'stopping';
      const blocked = server.action_unavailable_reason || '';
      const card = el('article', `library-card ${online ? 'is-online' : 'is-offline'}`);
      const thumb = el('div', 'library-thumb');
      const image = el('img');
      image.src = '/assets/hero.jpg';
      image.alt = '';
      image.loading = 'lazy';
      thumb.append(image);
      const pillClass = server.error ? 'error' : online ? 'online' : pending ? 'pending' : 'offline';
      const pill = el('span', `library-status ${pillClass}`);
      pill.append(el('i'));
      pill.append(document.createTextNode(serverStatusText(server, pendingLabel)));
      thumb.append(pill);
      card.append(thumb);
      const body = el('div', 'library-body');
      const badges = el('div', 'chip-row library-badges');
      if (server.software) badges.append(el('span', 'chip chip-blue', server.software));
      if (server.version) badges.append(el('span', 'chip', `Minecraft ${server.version}`));
      if (server.port) badges.append(el('span', 'chip chip-muted', `port ${server.port}`));
      if (server.node_name) badges.append(el('span', 'chip chip-muted', server.node_name));
      if (!server.can_control) {
        badges.append(el('span', 'chip chip-muted', server.access ? `access ${server.access}` : 'view only'));
      }
      body.append(badges);
      const nameButton = el('button', 'link-button library-name', server.name);
      nameButton.type = 'button';
      nameButton.addEventListener('click', () => openServerConsole(server.id));
      body.append(nameButton);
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
      const actionBlocked = !!pendingLabel || !!blocked;
      if (server.can_control) {
        if (server.active) {
          actions.append(playButton('Play', () => openServerConsole(server.id)));
        } else {
          const start = playButton(pendingLabel || 'Start', () => serverAction('start', server.id));
          start.disabled = actionBlocked || server.active || server.status === 'starting' || server.status === 'stopping';
          if (blocked) start.title = blocked;
          actions.append(start);
        }
      }
      // A running server already has Play as its console button; do not show a
      // second button with the same action on the same card.
      if (!server.active) {
        const open = el('button', 'btn', 'Open console');
        open.type = 'button';
        open.addEventListener('click', () => openServerConsole(server.id));
        actions.append(open);
      }
      if (server.can_control) {
        const stop = el('button', 'btn', pendingLabel || 'Stop');
        stop.type = 'button';
        stop.disabled = actionBlocked || !server.active;
        if (blocked) stop.title = blocked;
        stop.addEventListener('click', () => serverAction('stop', server.id));
        actions.append(stop);
      }
      const stateText = server.error || blocked || serverStatusLine(server);
      actions.append(el('span', server.error || blocked ? 'library-state error' : 'library-state muted small', stateText));
      body.append(actions);
      card.append(body);
      cards.append(card);
    }
    $('dashboard-empty').textContent = isNarrowLayout()
      ? 'No servers yet. Tap + New server to create your first server.'
      : 'No servers yet. Use Create server on a node in the sidebar to create your first server.';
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
    await loadDashboard();
    if (state.nodesLoaded) await loadNodes();
  });
  $('mobile-new-server').addEventListener('click', openCreateServer);
  $('library-button').addEventListener('click', openLibrary);
  $('mobile-server-select').addEventListener('change', (event) => {
    selectServer(event.target.value);
  });

  function renderServers() {
    const rows = $('server-rows');
    rows.replaceChildren();
    for (const server of sortedServers()) {
      const pendingLabel = pendingActionLabel(server.id);
      const row = el('tr', 'clickable');
      if (server.id === state.selectedId) row.classList.add('selected');
      row.addEventListener('click', () => selectServer(server.id));

      const nameCell = el('td');
      nameCell.dataset.label = 'Name';
      nameCell.append(el('button', 'link-button', server.name));
      row.append(nameCell);

      const versionCell = el('td', '', server.version || '—');
      versionCell.dataset.label = 'Version';
      versionCell.title = server.software || '';
      row.append(versionCell);

      const statusCell = el('td');
      statusCell.dataset.label = 'Status';
      const statusBadge = el('span', `badge ${serverBadgeClass(server, pendingLabel)}`, serverStatusText(server, pendingLabel));
      if (server.error) statusBadge.title = server.error;
      statusCell.append(statusBadge);
      row.append(statusCell);

      const portCell = el('td', '', server.port || '—');
      portCell.dataset.label = 'Port';
      row.append(portCell);

      const nodeLabel = server.node_name || server.node_id || 'This computer';
      const nodeCell = el('td', '', nodeLabel);
      nodeCell.dataset.label = 'Node';
      nodeCell.title = nodeLabel;
      row.append(nodeCell);

      let players = '—';
      if (server.players_online !== null && server.players_online !== undefined) {
        players = server.players_max !== null && server.players_max !== undefined
          ? `${server.players_online} / ${server.players_max}`
          : String(server.players_online);
      }
      const playersCell = el('td', '', players);
      playersCell.dataset.label = 'Players';
      row.append(playersCell);
      rows.append(row);
    }
    $('server-empty').hidden = state.servers.length > 0;
  }

  function selectServer(id) {
    if (state.selectedId === id) return;
    stopConsole();
    state.selectedId = id;
    closeLibrary();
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
    state.overview = null;
    state.properties = null;
    state.propertiesLoadedFor = null;
    state.motd = null;
    state.iconDraft = null;
    state.startup = null;
    state.sharing = null;
    state.members = null;
    state.players = null;
    state.mods = null;
    state.modsFolder = '';
    state.modrinth = null;
    state.modrinthOffset = 0;
    state.modrinthSlug = '';
    state.modrinthServer = '';
    $('modrinth-rows').replaceChildren();
    $('modrinth-versions').hidden = true;
    $('modrinth-more').hidden = true;
    $('modrinth-error').hidden = true;
    $('modrinth-status').hidden = true;
    state.worlds = null;
    state.schedules = null;
    state.tasks = null;
    state.join = null;
    state.consoleStatus = '';
    state.consoleCanSend = false;
    state.switchOptions = null;
    state.switchPreview = null;
    $('switch-report').hidden = true;
    $('switch-error').hidden = true;
    $('switch-progress').hidden = true;
    $('console-crash').hidden = true;
    $('console-error').hidden = true;
    $('players-error').hidden = true;
    $('backup-error').hidden = true;
    $('backup-note').hidden = true;
    switchTab('console');
  }

  function currentServer() {
    return state.servers.find((server) => server.id === state.selectedId) || null;
  }

  function renderServerHeader() {
    const server = currentServer();
    if (!server) return;
    const pendingLabel = pendingActionLabel(server.id);
    const blocked = server.action_unavailable_reason || '';
    const icon = $('server-icon');
    if (server.has_icon) {
      const source = `/api/servers/${encodeURIComponent(server.id)}/icon?v=${state.iconVersion}`;
      if (icon.getAttribute('src') !== source) icon.src = source;
      icon.hidden = false;
    } else {
      icon.hidden = true;
      icon.removeAttribute('src');
    }
    $('server-title').textContent = server.name;
    const meta = [
      server.software,
      server.version,
      serverStatusText(server, pendingLabel),
      server.node_name || server.node_id,
      server.access ? `access ${server.access}` : '',
    ].filter(Boolean).join(' · ');
    $('server-meta').textContent = meta;
    const reasonBox = $('server-action-reason');
    let reason = '';
    if (!server.can_control) {
      reason = 'View only: ask the server owner for control to start, stop, restart or kill this server.';
    } else if (blocked) {
      reason = blocked;
    } else if (server.error) {
      reason = server.error;
    }
    reasonBox.textContent = reason;
    reasonBox.hidden = !reason;
    const actions = $('server-actions');
    actions.replaceChildren();
    actions.setAttribute('aria-busy', pendingLabel ? 'true' : 'false');
    if (server.can_control) {
      const disabledBase = !!pendingLabel || !!blocked;
      const addAction = (label, action, disabled, title) => {
        const button = el('button', action === 'start' ? 'btn small primary' : action === 'kill' ? 'btn small danger' : 'btn small', label);
        button.type = 'button';
        button.disabled = disabled;
        if (title) button.title = title;
        button.addEventListener('click', () => serverAction(action));
        actions.append(button);
      };
      addAction(pendingLabel || 'Start', 'start', disabledBase || server.active || server.status === 'starting' || server.status === 'stopping', blocked || (server.active ? 'The server is already running.' : ''));
      addAction(pendingLabel || 'Stop', 'stop', disabledBase || !server.active, blocked || (!server.active ? 'The server is not running.' : ''));
      addAction(pendingLabel || 'Restart', 'restart', disabledBase, blocked || '');
      addAction(pendingLabel || 'Kill', 'kill', disabledBase || !server.active, blocked || (!server.active ? 'The server is not running.' : ''));
    } else {
      actions.append(el('span', 'badge', 'View only'));
    }
    if (server.can_manage) {
      const remove = el('button', 'btn small danger', 'Delete server');
      remove.type = 'button';
      remove.disabled = !!pendingLabel;
      remove.addEventListener('click', () => deleteServer(server, remove));
      actions.append(remove);
    }
  }

  async function deleteServer(server, button) {
    const choice = window.prompt(`Remove "${server.name}" from Crafthost?\nType "keep" to keep the server folder and backups, or "delete" to delete the server, its files and backups.`);
    if (choice === null) return;
    const mode = choice.trim().toLowerCase();
    if (mode !== 'keep' && mode !== 'delete') {
      showNotice('Type "keep" or "delete" to confirm.', true);
      return;
    }
    const keepFiles = mode === 'keep';
    if (!window.confirm(keepFiles
      ? `Remove ${server.name} from the panel and keep its files?`
      : `Delete ${server.name}, its server folder and its backups? This cannot be undone.`)) return;
    button.disabled = true;
    try {
      await api(`/api/servers/${encodeURIComponent(server.id)}/delete`, {
        method: 'POST',
        body: { keep_files: keepFiles },
      });
      state.selectedId = null;
      showNotice(keepFiles
        ? `Removed ${server.name}. Its folder and backups were kept.`
        : `Deleted ${server.name}, its files and its backups.`);
      await loadServers();
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    }
  }

  async function serverAction(action, serverId) {
    const id = serverId || state.selectedId;
    const server = state.servers.find((item) => item.id === id);
    if (!server) return;
    if (state.actionPending[id]) return;
    if (!server.can_control) {
      showNotice('View only: ask the server owner for control.', true);
      return;
    }
    if (server.action_unavailable_reason) {
      showNotice(server.action_unavailable_reason, true);
      return;
    }
    const labels = { start: 'Starting...', stop: 'Stopping...', restart: 'Restarting...', kill: 'Killing...' };
    state.actionPending[id] = labels[action] || 'Working...';
    renderServers();
    renderServerHeader();
    renderMobileDashboard();
    populateMobileServerSelect();
    try {
      const result = await api(`/api/servers/${encodeURIComponent(id)}/${action}`, { method: 'POST', body: {} });
      if (result.status) {
        server.status = result.status;
        server.status_label = result.status_label;
        server.running = result.running;
        server.active = result.active;
      }
      showNotice(result.message || 'Request sent.');
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
    await loadServers();
    delete state.actionPending[id];
    renderServers();
    renderServerHeader();
    renderMobileDashboard();
    populateMobileServerSelect();
    refreshActiveTab();
  }

  function refreshActiveTab() {
    if (!state.selectedId) return;
    if (state.tab === 'players') loadPlayers();
    else if (state.tab === 'backups') loadBackups();
    else if (state.tab === 'overview') loadOverview();
    else if (state.tab === 'console') renderConsoleControls();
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
    state.consoleHistory = [];
    renderConsoleCrash(null);
    $('console-error').hidden = true;
    state.consoleCursor = 0;
    state.consoleLastSeq = 0;
    state.consoleStatus = '';
    state.consoleCanSend = false;
    renderConsoleControls();
    const token = state.consoleToken;
    pollConsole(token);
  }

  function setConsoleError(message) {
    const box = $('console-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function renderConsoleControls() {
    const server = currentServer();
    const status = state.consoleStatus || (server ? server.status : '');
    let message = '';
    let hint = 'Commands need control access and a running server.';
    if (!server) {
      message = 'Select a server.';
    } else if (!server.can_control) {
      message = 'View only - commands are disabled.';
      hint = 'Ask the server owner for control to send commands.';
    } else if (server.action_unavailable_reason) {
      message = server.action_unavailable_reason;
      hint = message;
    } else {
      switch (status) {
        case 'running':
          message = 'Online - commands go to the console';
          hint = 'Press Enter or Send to run the command.';
          break;
        case 'starting':
          message = 'Starting - input disabled until ready';
          hint = 'Wait for the server to become online.';
          break;
        case 'stopping':
          message = 'Stopping - input disabled';
          hint = 'The server is stopping.';
          break;
        case 'running_untracked':
          message = 'Online (untracked) - commands are disabled until a restart';
          hint = 'Restart the server from the panel to type commands.';
          break;
        case 'stopped_unexpectedly':
          message = 'Stopped unexpectedly - check the last lines';
          hint = 'Start the server to send a command.';
          break;
        default:
          message = 'Stopped - start the server to send commands';
          hint = 'Start the server to send a command.';
      }
    }
    const canSend = !!(server && server.can_control && !server.action_unavailable_reason && state.consoleCanSend && status === 'running');
    $('console-status').textContent = message;
    $('console-hint').textContent = hint;
    const input = $('console-input');
    input.disabled = !canSend;
    input.placeholder = canSend ? 'Console command, e.g. say Hello or whitelist add Alex' : message;
    $('console-send').disabled = !canSend;
  }

  function consoleRow(line, history) {
    const kind = String(line.kind || 'Info').toLowerCase();
    const allowed = ['info', 'warn', 'error', 'system', 'command'];
    const row = el('div', `console-line kind-${allowed.includes(kind) ? kind : 'info'}`, line.text);
    if (history) row.dataset.history = '1';
    return row;
  }

  function trimConsole(box) {
    while (box.childElementCount > 2000) {
      const first = box.firstElementChild;
      if (first.dataset.history) state.consoleHistory.shift();
      first.remove();
    }
  }

  function appendConsoleLine(line) {
    const box = $('console');
    const follow = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
    box.append(consoleRow(line, false));
    trimConsole(box);
    if (follow) box.scrollTop = box.scrollHeight;
  }

  function clearConsole() {
    $('console').replaceChildren();
    state.consoleHistory = [];
    showNotice('Console cleared.');
  }

  async function copyConsole() {
    const rows = Array.from($('console').children);
    if (!rows.length) {
      showNotice('The console is empty.');
      return;
    }
    const text = rows.map((row) => row.textContent).join('\n');
    try {
      await navigator.clipboard.writeText(text);
      showNotice('Console copied.');
    } catch (error) {
      showNotice('The browser refused to copy the console. Select the text and copy it by hand.', true);
    }
  }

  // The largest suffix of `previous` that matches the start of `current`. A
  // log that only grew keeps the lines already loaded below the live block.
  function historyOverlap(previous, current) {
    const max = Math.min(previous.length, current.length);
    for (let count = max; count > 0; count -= 1) {
      let match = true;
      for (let index = 0; index < count; index += 1) {
        if (previous[previous.length - count + index] !== current[index]) {
          match = false;
          break;
        }
      }
      if (match) return count;
    }
    return 0;
  }

  async function loadConsoleHistory(button) {
    const server = currentServer();
    if (!server) return;
    button.disabled = true;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/console/history`);
      const lines = data.lines || [];
      const texts = lines.map((line) => String(line.text || ''));
      const overlap = historyOverlap(state.consoleHistory, texts);
      const fresh = lines.slice(overlap);
      if (!fresh.length) {
        showNotice(data.note || 'No new lines in logs/latest.log.');
        return;
      }
      const box = $('console');
      const anchor = box.children[state.consoleHistory.length] || null;
      const fragment = document.createDocumentFragment();
      for (const line of fresh) fragment.append(consoleRow(line, true));
      box.insertBefore(fragment, anchor);
      state.consoleHistory.push(...fresh.map((line) => String(line.text || '')));
      trimConsole(box);
      showNotice(`Loaded ${fresh.length} new ${fresh.length === 1 ? 'line' : 'lines'} from logs/latest.log.`);
    } catch (error) {
      if (error.status !== 401) {
        showNotice(error.message || 'Could not read logs/latest.log.', true);
      }
    } finally {
      button.disabled = false;
    }
  }

  async function pollConsole(token) {
    if (token !== state.consoleToken || !state.selectedId || state.tab !== 'console') return;
    const id = state.selectedId;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(id)}/console?after=${state.consoleCursor}`);
      if (token !== state.consoleToken) return;
      if (data.reset) {
        $('console').replaceChildren();
        state.consoleHistory = [];
        state.consoleLastSeq = 0;
      }
      for (const line of data.lines || []) {
        if (line.seq > state.consoleLastSeq) {
          appendConsoleLine(line);
          state.consoleLastSeq = line.seq;
        }
      }
      if (data.cursor > state.consoleCursor) state.consoleCursor = data.cursor;
      state.consoleStatus = data.status || '';
      state.consoleCanSend = !!data.can_send;
      renderConsoleCrash(data.crash);
      setConsoleError('');
      updateStatusFromConsole(id, data);
      if (state.selectedId === id) renderConsoleControls();
    } catch (error) {
      if (error.status === 401) return;
      if (error.status === 0) {
        // Keep the input and last status during a short network drop. The next
        // poll will reconnect and clear this line by itself.
        setConsoleError('Connection interrupted. Trying to reconnect…');
      } else {
        state.consoleCanSend = false;
        setConsoleError(error.message || 'The console could not be loaded.');
        if (state.selectedId === id) renderConsoleControls();
      }
    }
    if (token === state.consoleToken && state.selectedId === id && state.tab === 'console') {
      state.consoleTimer = setTimeout(() => pollConsole(token), 1500);
    }
  }

  function renderConsoleCrash(crash) {
    const box = $('console-crash');
    if (!box) return;
    if (!crash) {
      box.hidden = true;
      $('console-crash-title').textContent = '';
      $('console-crash-what').textContent = '';
      $('console-crash-todo').textContent = '';
      return;
    }
    $('console-crash-title').textContent = crash.title || 'The server stopped with an error.';
    $('console-crash-what').textContent = crash.what_happened || '';
    $('console-crash-todo').textContent = crash.what_to_do || '';
    box.hidden = false;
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
      if (state.selectedId === id) {
        renderServerHeader();
        renderConsoleControls();
      }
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
    for (const panel of document.querySelectorAll('#server-view > .panel')) {
      panel.hidden = panel.id !== `${tab}-panel`;
    }
    if (tab === 'overview') loadOverview();
    if (tab === 'console') startConsole();
    if (tab === 'players') loadPlayers();
    if (tab === 'mods') loadMods();
    if (tab === 'files') loadFiles(state.filesPath);
    if (tab === 'backups') loadBackups();
    if (tab === 'settings') {
      loadNodes();
      loadProperties();
      loadIdentity();
      loadMembers();
      loadSharing();
    }
    if (tab === 'startup') loadStartup();
    if (tab === 'worlds') loadWorlds();
    if (tab === 'schedules') { loadTasks(); loadSchedules(); }
    if (tab === 'join') loadJoin();
    if (tab === 'switch') loadSwitch();
  }

  // Files
  function updateFilesControls() {
    const server = currentServer();
    const canChange = !!(server && server.can_control);
    for (const id of ['files-upload-button', 'files-zip-button', 'files-mkdir', 'files-install-button']) {
      $(id).disabled = !canChange;
    }
    $('files-limit-hint').textContent = canChange
      ? 'Text editor: up to 1 MiB · Uploads: up to 64 MiB per file · ZIP extraction: up to 512 MiB'
      : 'View only: download or open files. Ask for the Operator role to change or upload files.';
  }

  async function loadFiles(path) {
    const server = currentServer();
    if (!server) return;
    updateFilesControls();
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

  async function extractZip(server, zipPath, destination) {
    const response = await api(`/api/servers/${encodeURIComponent(server.id)}/files/extract`, {
      method: 'POST',
      body: { path: zipPath, destination },
    });
    const view = response.extracted || response;
    const where = view.path ? `/${view.path}` : '/';
    showNotice(`Extracted ${view.entries} file(s) to ${where}.`);
    await loadFiles(state.filesPath);
  }

  function renderFiles(entries) {
    const rows = $('file-rows');
    rows.replaceChildren();
    updateFilesControls();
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
      makeRowKeyboardClickable(row);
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
      const server = currentServer();
      if (server && server.can_control) {
        if (!entry.is_dir && /\.zip$/i.test(entry.name)) {
          const extract = el('button', 'btn small', 'Extract');
          extract.type = 'button';
          extract.addEventListener('click', async (clickEvent) => {
            clickEvent.stopPropagation();
            const suggested = entry.path.replace(/\.zip$/i, '');
            const answer = window.prompt(`Extract ${entry.name} to folder (relative to the server folder). Leave empty to extract into the current folder.`, suggested);
            if (answer === null) return;
            const destination = answer.trim() === '' ? state.filesPath : answer.trim();
            try {
              await extractZip(server, entry.path, destination);
            } catch (error) {
              if (error.status !== 401) showNotice(error.message, true);
              await loadFiles(state.filesPath);
            }
          });
          actions.append(extract);
        }
        const rename = el('button', 'btn small', 'Rename');
        rename.type = 'button';
        rename.addEventListener('click', async (clickEvent) => {
          clickEvent.stopPropagation();
          const newName = window.prompt('New name for ' + entry.name, entry.name);
          if (!newName || newName === entry.name) return;
          try {
            await api(`/api/servers/${encodeURIComponent(server.id)}/files/rename`, {
              method: 'POST',
              body: { path: entry.path, name: newName },
            });
            showNotice(`Renamed ${entry.name} to ${newName}.`);
            closeEditor();
            await loadFiles(state.filesPath);
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
          }
        });
        actions.append(rename);
      }
      if (server && server.can_settings) {
        const remove = el('button', 'btn small danger', 'Delete');
        remove.type = 'button';
        remove.addEventListener('click', async (clickEvent) => {
          clickEvent.stopPropagation();
          const question = entry.is_dir
            ? `Delete folder ${entry.name} and all files inside it? This cannot be undone.`
            : `Delete ${entry.name}? This cannot be undone.`;
          if (!window.confirm(question)) return;
          try {
            await api(`/api/servers/${encodeURIComponent(server.id)}/files/delete`, {
              method: 'POST',
              body: {
                path: entry.path,
                ...(entry.path === 'server.properties' && state.propertiesLoadedFor === server.id && state.properties && state.properties.raw_hash
                  ? { props_hash: state.properties.raw_hash }
                  : {}),
              },
            });
            showNotice(`Deleted ${entry.name}.`);
            closeEditor();
            await loadFiles(state.filesPath);
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
          }
        });
        actions.append(remove);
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

  // Files: install one plugin or mod from a path on the node. The node checks
  // the source path and size, so this works for local and remote servers.
  function closeInstallFile() {
    $('files-install-form').hidden = true;
    $('files-install-error').hidden = true;
  }

  $('files-install-button').addEventListener('click', () => {
    const form = $('files-install-form');
    const server = currentServer();
    if (!server || !server.can_control) return;
    form.hidden = !form.hidden;
    $('files-install-error').hidden = true;
    if (!form.hidden) {
      const selected = $('files-install-destination');
      selected.value = /fabric|forge|quilt|neoforge/i.test(server.software || '') ? 'mods' : 'plugins';
      $('files-install-source').focus();
    }
  });
  $('files-install-cancel').addEventListener('click', closeInstallFile);

  async function submitInstallFile(server, source, destination, overwrite, button) {
    button.disabled = true;
    try {
      const view = await api(`/api/servers/${encodeURIComponent(server.id)}/files/install`, {
        method: 'POST',
        body: { source, destination, overwrite },
      });
      $('files-install-error').hidden = true;
      $('files-install-source').value = '';
      $('files-install-overwrite').checked = false;
      $('files-install-form').hidden = true;
      showNotice(`${view.replaced ? 'Replaced' : 'Installed'} ${view.path}.`);
      await loadFiles(state.filesPath);
    } catch (error) {
      if (error.status === 409 && !overwrite) {
        const replace = window.confirm(`${error.message}\n\nReplace the existing file?`);
        if (replace) {
          await submitInstallFile(server, source, destination, true, button);
          return;
        }
      }
      if (error.status !== 401) {
        $('files-install-error').textContent = error.message;
        $('files-install-error').hidden = false;
      }
    } finally {
      button.disabled = false;
    }
  }

  $('files-install-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const source = $('files-install-source').value.trim();
    if (!source) {
      $('files-install-error').textContent = 'Enter the path to a .jar (or .zip for mods).';
      $('files-install-error').hidden = false;
      return;
    }
    await submitInstallFile(server, source, $('files-install-destination').value, $('files-install-overwrite').checked, $('files-install-submit'));
  });

  async function uploadFileTo(serverId, relative, file) {
    const uploadId = randomUploadId();
    const chunkSize = 512 * 1024;
    const total = file.size;
    let offset = 0;
    if (total === 0) {
      await api(`/api/servers/${encodeURIComponent(serverId)}/file/upload`, {
        method: 'POST',
        body: { path: relative, upload_id: uploadId, offset: 0, total: 0, data: '', last: true },
      });
      return;
    }
    while (offset < total) {
      const end = Math.min(offset + chunkSize, total);
      const buffer = await file.slice(offset, end).arrayBuffer();
      const data = bytesToBase64(new Uint8Array(buffer));
      showNotice(`Uploading ${file.name}: ${Math.round((offset / total) * 100)}%`);
      await api(`/api/servers/${encodeURIComponent(serverId)}/file/upload`, {
        method: 'POST',
        body: { path: relative, upload_id: uploadId, offset, total, data, last: end >= total },
      });
      offset = end;
    }
  }

  $('files-upload-button').addEventListener('click', () => $('files-upload').click());
  $('files-upload').addEventListener('change', async () => {
    const input = $('files-upload');
    const file = input.files && input.files[0];
    input.value = '';
    if (!file) return;
    const server = currentServer();
    if (!server) return;
    const relative = state.filesPath ? `${state.filesPath}/${file.name}` : file.name;
    if (file.size > 64 * 1024 * 1024) {
      showNotice(`That file is larger than the 64 MiB upload limit: ${relative}.`, true);
      return;
    }
    try {
      await uploadFileTo(server.id, relative, file);
      showNotice(`Uploaded ${relative}.`);
      await loadFiles(state.filesPath);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  });

  $('files-zip-button').addEventListener('click', () => $('files-zip-upload').click());
  $('files-zip-upload').addEventListener('change', async () => {
    const input = $('files-zip-upload');
    const file = input.files && input.files[0];
    input.value = '';
    if (!file) return;
    const server = currentServer();
    if (!server) return;
    const relative = state.filesPath ? `${state.filesPath}/${file.name}` : file.name;
    if (!/\.zip$/i.test(file.name)) {
      showNotice('Choose a .zip archive to upload and extract.', true);
      return;
    }
    if (file.size > 64 * 1024 * 1024) {
      showNotice(`That ZIP archive is larger than the 64 MiB upload limit: ${relative}.`, true);
      return;
    }
    try {
      await uploadFileTo(server.id, relative, file);
      await loadFiles(state.filesPath);
      const suggested = relative.replace(/\.zip$/i, '');
      const answer = window.prompt(`Uploaded ${relative}. Extract it to folder (relative to the server folder). Leave empty to extract into the current folder.`, suggested);
      if (answer === null) {
        showNotice(`Uploaded ${relative} without extracting it.`);
        return;
      }
      const destination = answer.trim() === '' ? state.filesPath : answer.trim();
      await extractZip(server, relative, destination);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      await loadFiles(state.filesPath);
    }
  });

  $('files-mkdir').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const name = window.prompt('New folder name in /' + state.filesPath);
    if (!name) return;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/files/mkdir`, {
        method: 'POST',
        body: { path: state.filesPath, name },
      });
      showNotice(`Created folder ${result.path}.`);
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
      const canEdit = !!server.can_control;
      $('editor-wrap').hidden = false;
      $('editor-path').textContent = data.path;
      $('editor-text').value = data.text;
      $('editor-text').readOnly = !canEdit;
      $('editor-save').disabled = !canEdit;
      $('editor-hint').textContent = canEdit
        ? `${data.text.length} characters · max 1 MiB`
        : `${data.text.length} characters · View only`;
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
      const heldHash = state.editor.path === 'server.properties' && state.propertiesLoadedFor === server.id && state.properties && state.properties.raw_hash
        ? state.properties.raw_hash
        : undefined;
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/file`, {
        method: 'POST',
        body: {
          path: state.editor.path,
          expected: state.editor.original,
          text: $('editor-text').value,
          ...(heldHash ? { props_hash: heldHash } : {}),
        },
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
  function setBackupError(message) {
    const box = $('backup-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function backupWriteBlock(server) {
    if (!server) return 'Select a server.';
    if (!server.can_control) return 'View only: ask the server owner for control to create, restore or delete backups.';
    if (server.action_unavailable_reason) return server.action_unavailable_reason;
    return '';
  }

  function renderBackupControls() {
    const server = currentServer();
    const blockReason = backupWriteBlock(server);
    const create = $('backup-create');
    const prune = $('backup-prune');
    const world = $('backup-world-download');
    create.disabled = !!blockReason;
    prune.disabled = !!blockReason;
    world.disabled = !!blockReason;
    for (const [button, title] of [[create, blockReason], [prune, blockReason], [world, blockReason]]) {
      if (title) button.title = title;
      else button.removeAttribute('title');
    }
    let note = blockReason;
    if (!note && server && server.active) {
      note = 'Restoring stops the server, saves the current world, applies the backup and starts the server again. Download world ZIP works while the server runs.';
    }
    $('backup-note').textContent = note;
    $('backup-note').hidden = !note;
  }

  function renderBackupScheduleStatus(schedule) {
    const box = $('backup-schedule-status');
    if (!schedule || !schedule.backup) {
      box.textContent = '';
      return;
    }
    const backup = schedule.backup;
    const enabled = !!backup.daily || (backup.interval_minutes || 0) > 0;
    let plan = 'Automatic backups are off.';
    if (backup.daily) {
      plan = `Automatic backups daily at ${String(backup.daily.hour).padStart(2, '0')}:${String(backup.daily.minute).padStart(2, '0')}.`;
    } else if ((backup.interval_minutes || 0) > 0) {
      const minutes = backup.interval_minutes;
      plan = minutes % 60 === 0
        ? `Automatic backups every ${minutes / 60} hour${minutes === 60 ? '' : 's'}.`
        : `Automatic backups every ${minutes} minutes.`;
    }
    const parts = [plan];
    if (enabled) {
      parts.push(`Next: ${backup.next_run ? formatTime(backup.next_run) : 'waiting for the server to run'}.`);
      const last = backup.last_run;
      if (last && last.at) {
        parts.push(`Last: ${formatTime(last.at)} · ${String(last.outcome || 'unknown').replace(/_/g, ' ')}${last.detail ? ` · ${last.detail}` : ''}.`);
      }
      parts.push(`Keeps ${backup.retention || 5} automatic backup${backup.retention === 1 ? '' : 's'}${(backup.retention_days || 0) > 0 ? ` and ${backup.retention_days} days` : ''}; older automatic backups are removed after each scheduled run. Confirmations are required for manual deletion and Apply retention.`);
    }
    box.textContent = parts.join(' ');
  }

  async function loadBackups() {
    const server = currentServer();
    if (!server) return;
    try {
      const [data, schedule] = await Promise.all([
        api(`/api/servers/${encodeURIComponent(server.id)}/backups`),
        api(`/api/servers/${encodeURIComponent(server.id)}/schedules`).catch(() => null),
      ]);
      setBackupError('');
      renderBackups(data.backups || []);
      renderBackupScheduleStatus(schedule);
    } catch (error) {
      if (error.status !== 401) {
        setBackupError(error.message);
        showNotice(error.message, true);
      }
    }
  }

  function renderBackups(backups) {
    renderBackupControls();
    const rows = $('backup-rows');
    rows.replaceChildren();
    const server = currentServer();
    const blockReason = backupWriteBlock(server);
    const restoreBlock = blockReason;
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
      const download = el('button', 'btn small', 'Download');
      download.type = 'button';
      download.addEventListener('click', () => downloadBackup(backup.name, download));
      actions.append(download);
      if (server && server.can_control) {
        const restore = el('button', 'btn small', 'Restore');
        restore.type = 'button';
        restore.disabled = !!restoreBlock;
        if (restoreBlock) restore.title = restoreBlock;
        restore.addEventListener('click', () => {
          if (restoreBlock) return;
          openRestoreDialog(backup);
        });
        const remove = el('button', 'btn small danger', 'Delete');
        remove.type = 'button';
        remove.disabled = !!blockReason;
        if (blockReason) remove.title = blockReason;
        remove.addEventListener('click', async () => {
          if (blockReason) return;
          if (!window.confirm(`Delete backup ${backup.name}? This permanently removes the archive from the node and cannot be undone.`)) return;
          remove.disabled = true;
          setBackupError('');
          try {
            await api(`/api/servers/${encodeURIComponent(server.id)}/backups/delete`, {
              method: 'POST',
              body: { name: backup.name },
            });
            showNotice(`Deleted ${backup.name}.`);
            await loadBackups();
          } catch (error) {
            if (error.status !== 401) {
              setBackupError(error.message);
              showNotice(error.message, true);
            }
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

  async function downloadBackup(name, button) {
    const server = currentServer();
    if (!server) return;
    if (button) button.disabled = true;
    try {
      const parts = [];
      let offset = 0;
      let total = 0;
      for (;;) {
        const chunk = await api(`/api/servers/${encodeURIComponent(server.id)}/backups/download?name=${encodeURIComponent(name)}&offset=${offset}`);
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
      link.download = name;
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      showNotice(`Downloaded ${name} (${formatBytes(total)}).`);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      if (button) button.disabled = false;
    }
  }

  function renderRestoreReport(backup, result) {
    $('restore-confirm-view').hidden = true;
    $('restore-progress').hidden = true;
    $('restore-report').hidden = false;
    const worlds = (result.worlds || []).join(', ');
    let serverLine = 'Already stopped';
    if (result.stopped_server) {
      serverLine = result.restarted_server ? 'Stopped and started again' : 'Stopped';
      if (!result.restarted_server && !result.start_error) serverLine = 'Stopped, not restarted';
    }
    const startLine = result.start_error
      ? `Failed: ${result.start_error}`
      : (result.restarted_server ? 'Started again' : 'Not needed');
    renderStats($('restore-report-grid'), [
      ['Result', result.start_error ? 'Restored with a start error' : 'Restored'],
      ['Server', serverLine],
      ['Worlds', worlds || '—'],
      ['Undo copy', result.before || 'None'],
      ['Start', startLine],
    ]);
    const log = $('restore-report-progress');
    log.replaceChildren();
    for (const step of result.progress || []) log.append(el('li', '', step));
    log.hidden = log.children.length === 0;
    $('restore-title').textContent = 'Restore report';
    $('restore-lead').textContent = `${backup.name} · ${formatBackupTime(backup.created)} · ${formatBytes(backup.size)}`;
    $('restore-confirm').hidden = true;
    $('restore-cancel').hidden = true;
    $('restore-done').hidden = false;
    $('restore-x').hidden = false;
    $('restore-done').focus();
  }

  function showRestoreError(message) {
    $('restore-progress').hidden = true;
    $('restore-error').textContent = message;
    $('restore-error').hidden = !message;
    $('restore-confirm-view').hidden = true;
    $('restore-report').hidden = true;
    $('restore-confirm').hidden = false;
    $('restore-confirm').disabled = false;
    $('restore-confirm').textContent = 'Try again';
    $('restore-confirm').hidden = false;
    $('restore-cancel').hidden = false;
    $('restore-cancel').textContent = 'Close';
    $('restore-done').hidden = true;
    $('restore-x').hidden = false;
    $('restore-cancel').focus();
  }

  function openRestoreDialog(backup) {
    const server = currentServer();
    if (!server) return;
    state.restore = { backup, serverId: server.id, busy: false };
    $('restore-title').textContent = 'Restore backup';
    $('restore-lead').textContent = `${backup.name} · ${formatBackupTime(backup.created)} · ${formatBytes(backup.size)}`;
    $('restore-confirm-view').hidden = false;
    $('restore-progress').hidden = true;
    $('restore-report').hidden = true;
    $('restore-error').hidden = true;
    $('restore-error').textContent = '';
    $('restore-confirm').textContent = 'Restore backup';
    $('restore-confirm').hidden = false;
    $('restore-confirm').disabled = false;
    $('restore-cancel').textContent = 'Cancel';
    $('restore-cancel').hidden = false;
    $('restore-cancel').disabled = false;
    $('restore-done').hidden = true;
    $('restore-x').hidden = false;
    $('restore-modal').hidden = false;
    document.body.classList.add('modal-open');
    $('restore-confirm').focus();
  }

  function closeRestoreDialog() {
    if (state.restore && state.restore.busy) return;
    $('restore-modal').hidden = true;
    document.body.classList.remove('modal-open');
    state.restore = null;
  }

  $('restore-confirm').addEventListener('click', async () => {
    const current = state.restore;
    if (!current || current.busy) return;
    const server = current.serverId;
    const backup = current.backup;
    current.busy = true;
    setBackupError('');
    $('restore-confirm').disabled = true;
    $('restore-confirm').hidden = true;
    $('restore-cancel').hidden = true;
    $('restore-x').hidden = true;
    $('restore-confirm-view').hidden = true;
    $('restore-report').hidden = true;
    $('restore-error').hidden = true;
    $('restore-progress').hidden = false;
    $('restore-progress-text').textContent = `Restoring ${backup.name}…`;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server)}/backups/restore`, {
        method: 'POST',
        body: { name: backup.name },
      });
      if (!state.restore) return;
      state.restore.busy = false;
      renderRestoreReport(backup, result);
      const worlds = (result.worlds || []).join(', ');
      const stopped = result.stopped_server ? ' Server stopped before restore.' : '';
      const restarted = result.restarted_server ? ' Server started again.' : '';
      const startError = result.start_error ? ` Start failed: ${result.start_error}.` : '';
      const before = result.before ? ` Undo copy: ${result.before}.` : '';
      showNotice(`Restored ${backup.name}${worlds ? ` (${worlds})` : ''}.${stopped}${restarted}${startError}${before}`);
      await loadServers();
      if (state.restore) await loadBackups();
    } catch (error) {
      if (!state.restore) return;
      state.restore.busy = false;
      if (error.status !== 401) {
        showRestoreError(error.message);
        setBackupError(error.message);
      }
    }
  });
  $('restore-cancel').addEventListener('click', () => closeRestoreDialog());
  $('restore-done').addEventListener('click', () => {
    closeRestoreDialog();
    loadBackups();
  });
  $('restore-x').addEventListener('click', () => closeRestoreDialog());
  $('restore-modal').addEventListener('click', (event) => {
    if (event.target === $('restore-modal')) closeRestoreDialog();
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !$('restore-modal').hidden) closeRestoreDialog();
  });

  function setWorldDownloadStatus(text, percent, running) {
    const box = $('backup-world-status');
    if (!text) {
      box.hidden = true;
      return;
    }
    box.hidden = false;
    box.dataset.state = running ? 'running' : 'done';
    $('backup-world-text').textContent = text;
    const bar = $('backup-world-progress');
    if (percent === null || percent === undefined) {
      bar.hidden = true;
      bar.removeAttribute('value');
    } else {
      bar.hidden = false;
      bar.value = Math.max(0, Math.min(100, percent));
    }
    const cancel = $('backup-world-cancel');
    cancel.hidden = !running;
    cancel.disabled = false;
    cancel.textContent = 'Cancel';
  }

  async function downloadWorld(button) {
    const server = currentServer();
    if (!server || state.worldDownload) return;
    const blockReason = backupWriteBlock(server);
    if (blockReason) {
      setBackupError(blockReason);
      return;
    }
    state.worldDownload = { cancelled: false, serverId: server.id, phase: 'prepare' };
    if (button) button.disabled = true;
    let prepared = null;
    let cancelled = false;
    try {
      setBackupError('');
      setWorldDownloadStatus(`Preparing world ZIP for ${server.name}…`, null, true);
      prepared = await api(`/api/servers/${encodeURIComponent(server.id)}/world-download`, { method: 'POST', body: {} });
      if (state.worldDownload.cancelled) {
        cancelled = true;
      } else {
        state.worldDownload.phase = 'download';
        const parts = [];
        let offset = 0;
        let total = 0;
        const cleanNote = prepared.running
          ? 'Server kept running; autosave was flushed for a clean snapshot.'
          : 'Server was stopped.';
        setWorldDownloadStatus(`Downloading ${prepared.name} · ${cleanNote}`, 0, true);
        for (;;) {
          if (state.worldDownload.cancelled) { cancelled = true; break; }
          const chunk = await api(`/api/servers/${encodeURIComponent(server.id)}/world-download?name=${encodeURIComponent(prepared.name)}&offset=${offset}`);
          if (state.worldDownload.cancelled) { cancelled = true; break; }
          const bytes = base64ToBytes(chunk.data);
          parts.push(bytes);
          total = chunk.total;
          offset = chunk.offset + bytes.length;
          const percent = total > 0 ? (offset / total) * 100 : 100;
          setWorldDownloadStatus(
            `Downloading world ZIP · ${Math.min(100, percent).toFixed(0)}% (${formatBytes(offset)} of ${formatBytes(total)})`,
            percent,
            true,
          );
          if (chunk.eof || bytes.length === 0) break;
        }
        if (!cancelled) {
          const blob = new Blob(parts, { type: 'application/zip' });
          const url = URL.createObjectURL(blob);
          const link = document.createElement('a');
          link.href = url;
          link.download = prepared.name.replace(/^world-download-/, 'world-');
          document.body.append(link);
          link.click();
          link.remove();
          setTimeout(() => URL.revokeObjectURL(url), 1000);
          setWorldDownloadStatus(`World ZIP ready: ${prepared.name.replace(/^world-download-/, 'world-')} (${formatBytes(total)}).`, 100, false);
          showNotice(`Downloaded world ZIP ${prepared.name} (${formatBytes(total)}). ${cleanNote}`);
        }
      }
      if (cancelled) {
        showNotice('World ZIP download cancelled. The temporary snapshot was removed.');
      }
    } catch (error) {
      if (error.status !== 401) {
        setBackupError(error.message);
        showNotice(error.message, true);
      }
    } finally {
      if (prepared && prepared.name) {
        setWorldDownloadStatus('Removing temporary snapshot…', null, false);
        try {
          await api(`/api/servers/${encodeURIComponent(server.id)}/world-download/finish`, {
            method: 'POST',
            body: { name: prepared.name },
          });
        } catch (_) {
          // The next download or panel start removes old temporary snapshots.
        }
      }
      state.worldDownload = null;
      setWorldDownloadStatus('', null, false);
      if (button) button.disabled = false;
      renderBackupControls();
    }
  }

  $('backup-world-download').addEventListener('click', () => downloadWorld($('backup-world-download')));
  $('backup-world-cancel').addEventListener('click', () => {
    if (!state.worldDownload) return;
    state.worldDownload.cancelled = true;
    $('backup-world-text').textContent = 'Cancelling download and removing the temporary ZIP…';
    $('backup-world-cancel').disabled = true;
  });
  $('backup-refresh').addEventListener('click', loadBackups);
  $('backup-prune').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const blockReason = backupWriteBlock(server);
    if (blockReason) {
      setBackupError(blockReason);
      return;
    }
    const keep = Number($('backup-keep').value);
    const days = Number($('backup-days').value);
    if (!window.confirm(`Remove automatic backups beyond ${keep} kept and ${days} days? Manual and before-restore backups are kept. This cannot be undone.`)) return;
    const button = $('backup-prune');
    button.disabled = true;
    setBackupError('');
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/backups/prune`, {
        method: 'POST',
        body: { keep, days },
      });
      const cleanup = result.cleanup_error ? ` Cleanup note: ${result.cleanup_error}` : '';
      showNotice(`Retention removed ${result.removed} automatic backup(s).${cleanup}`);
      await loadBackups();
    } catch (error) {
      if (error.status !== 401) {
        setBackupError(error.message);
        showNotice(error.message, true);
      }
    } finally {
      renderBackupControls();
    }
  });
  $('backup-create').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const blockReason = backupWriteBlock(server);
    if (blockReason) {
      setBackupError(blockReason);
      return;
    }
    const button = $('backup-create');
    button.disabled = true;
    setBackupError('');
    try {
      const backup = await api(`/api/servers/${encodeURIComponent(server.id)}/backups`, { method: 'POST', body: {} });
      showNotice(`Created ${backup.name}.`);
      await loadBackups();
    } catch (error) {
      if (error.status !== 401) {
        setBackupError(error.message);
        showNotice(error.message, true);
      }
    } finally {
      renderBackupControls();
    }
  });

  $('refresh-servers').addEventListener('click', loadServers);

  // Overview
  function renderStats(container, items) {
    container.replaceChildren();
    for (const item of items) {
      const card = el('div', 'stat-card');
      card.append(el('span', 'stat-label', item[0]));
      card.append(el('strong', 'stat-value', item[1] === null || item[1] === undefined || item[1] === '' ? '—' : String(item[1])));
      container.append(card);
    }
  }

  async function loadOverview() {
    const server = currentServer();
    if (!server) return;
    try {
      state.overview = await api(`/api/servers/${encodeURIComponent(server.id)}/overview`);
      renderOverview();
      loadServerUpdate(server.id);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  async function loadServerUpdate(id) {
    if (!id) return;
    try {
      const info = await api(`/api/servers/${encodeURIComponent(id)}/update-check`);
      if (state.selectedId !== id) return;
      state.serverUpdate = info;
      renderServerUpdate(info);
    } catch (_) {
      // A failed check must not hide the overview; the notice stays hidden.
    }
  }

  function renderServerUpdate(info) {
    const box = $('overview-update');
    if (!box) return;
    const available = !!(info && info.available);
    box.hidden = !available;
    if (!available) return;
    $('overview-update-text').textContent = info.summary || '';
    const button = $('overview-update-button');
    if (info.kind === 'build') {
      button.hidden = false;
      button.textContent = `Update to build ${info.latest_build}`;
    } else {
      button.hidden = true;
    }
  }

  function renderOverview() {
    const data = state.overview;
    if (!data) return;
    renderStats($('overview-grid'), [
      ['Status', data.status_label],
      ['Software', `${data.software} ${data.version}`.trim()],
      ['Port', data.port],
      ['Players', data.online_count === null ? 'n/a' : `${data.online_count} / ${data.max_players}`],
      ['Memory', `${data.memory_min_mb} - ${data.memory_max_mb} MB`],
      ['Java', data.java_major ? `Java ${data.java_major}` : (data.java_path || 'Automatic')],
      ['MOTD', data.motd],
      ['Server jar', data.jar],
      ['Level name', data.level_name],
      ['Folder', data.folder],
      ['Access', data.access],
      ['Server icon', data.has_icon ? 'Present' : 'None'],
    ]);
    const worlds = $('overview-worlds');
    worlds.replaceChildren();
    for (const world of data.worlds || []) {
      const label = world.active ? `${world.name} (active)` : world.name;
      worlds.append(el('span', world.active ? 'chip chip-blue' : 'chip', label));
    }
    $('overview-empty').hidden = (data.worlds || []).length > 0;
    renderResourceLimits(data);
    renderOverviewCrash(data.crash || null);
  }

  function renderOverviewCrash(crash) {
    const box = $('overview-crash');
    if (!box) return;
    if (!crash) {
      box.hidden = true;
      $('overview-crash-title').textContent = '';
      $('overview-crash-what').textContent = '';
      $('overview-crash-todo').textContent = '';
      return;
    }
    $('overview-crash-title').textContent = crash.title || 'The server stopped with an error.';
    $('overview-crash-what').textContent = crash.what_happened || '';
    $('overview-crash-todo').textContent = crash.what_to_do || '';
    box.hidden = false;
  }

  function renderResourceLimits(data) {
    const grid = $('overview-resource-grid');
    const warnings = $('overview-resource-warnings');
    if (!grid || !warnings) return;
    const resource = data.resource || {};
    grid.replaceChildren();
    warnings.replaceChildren();
    const addCard = (label, value, warn, detail) => {
      const card = el('div', `stat-card resource-limit${warn ? ' warning' : ''}`);
      card.append(el('span', 'stat-label', label));
      card.append(el('strong', 'stat-value', value));
      if (detail) card.append(el('span', 'muted small', detail));
      grid.append(card);
    };
    const pct = (value) => (value === null || value === undefined ? '' : ` (${Math.round(value)}%)`);
    const ramUsed = resource.ram_used_bytes;
    const ramLimit = Number(resource.ram_limit_mb) || 0;
    const ramValue = ramUsed === null || ramUsed === undefined
      ? 'n/a'
      : `${formatBytes(ramUsed)} / ${formatBytes(ramLimit * 1024 * 1024)}${pct(resource.ram_percent)}`;
    addCard(
      'RAM usage vs limit',
      ramValue,
      !!resource.ram_warning,
      resource.ram_warning
        ? 'Warning: RAM usage is at or above 85% of the limit.'
        : (data.running ? `Limit ${ramLimit} MB in -Xmx` : 'Server is stopped; RAM usage is unavailable.'),
    );
    const cores = Number(resource.cpu_cores) || 0;
    addCard(
      'CPU limit',
      cores > 0 ? `${cores} cores` : 'All available cores',
      false,
      cores > 0 ? `Java starts with -XX:ActiveProcessorCount=${cores}` : 'No CPU core limit in the Java start parameters.',
    );
    const diskUsed = resource.disk_used_bytes;
    const diskLimit = Number(resource.disk_limit_mb) || 0;
    const diskValue = diskUsed === null || diskUsed === undefined
      ? 'n/a'
      : diskLimit > 0
        ? `${formatBytes(diskUsed)} / ${formatBytes(diskLimit * 1024 * 1024)}${pct(resource.disk_percent)}`
        : `${formatBytes(diskUsed)} used (no limit)`;
    addCard(
      'Disk usage vs limit',
      diskValue,
      !!resource.disk_warning,
      resource.disk_near_limit
        ? 'Warning: disk usage is close to the limit (85% or more). Free space in the server folder.'
        : (diskLimit > 0 ? `Folder limit ${formatBytes(diskLimit * 1024 * 1024)}` : 'No disk limit is set for this server.'),
    );
    for (const warning of resource.warnings || []) {
      const line = el('p', 'notice warning small', warning);
      warnings.append(line);
    }
  }

  // Switch software and Minecraft version
  function switchTargetValues() {
    return {
      software: $('switch-software').value,
      version: $('switch-version').value,
    };
  }

  function renderSwitchWarnings() {
    const options = state.switchOptions;
    if (!options) return;
    const preview = state.switchPreview || {};
    const sourceWarning = preview.source_warning !== undefined ? preview.source_warning : options.source_warning;
    const requiresLoader = preview.requires_loader_replacement !== undefined
      ? preview.requires_loader_replacement
      : options.requires_loader_replacement;
    if (sourceWarning) {
      $('switch-source-warning').textContent = sourceWarning;
      $('switch-source-warning').hidden = false;
      $('switch-loader-ack-wrap').hidden = false;
      $('switch-loader-ack-wrap').style.display = 'flex';
    } else {
      $('switch-source-warning').hidden = true;
      $('switch-loader-ack-wrap').hidden = true;
      $('switch-loader-ack-wrap').style.display = '';
      $('switch-loader-ack').checked = false;
    }
    const downgradeWarning = preview.downgrade_warning || null;
    const requiresDowngrade = preview.requires_downgrade !== undefined
      ? preview.requires_downgrade
      : !!downgradeWarning;
    if (downgradeWarning && requiresDowngrade) {
      $('switch-downgrade-warning').textContent = downgradeWarning;
      $('switch-downgrade-warning').hidden = false;
      $('switch-downgrade-ack-wrap').hidden = false;
      $('switch-downgrade-ack-wrap').style.display = 'flex';
    } else {
      $('switch-downgrade-warning').hidden = true;
      $('switch-downgrade-ack-wrap').hidden = true;
      $('switch-downgrade-ack-wrap').style.display = '';
      $('switch-downgrade-ack').checked = false;
    }
    const reason = preview.reason !== undefined ? preview.reason : options.reason;
    const canSwitch = preview.can_switch !== undefined ? preview.can_switch : options.can_switch;
    $('switch-unavailable').textContent = reason || '';
    $('switch-unavailable').hidden = !reason;
    $('switch-form').hidden = !options.can_switch && !preview.can_switch;
    const loaderAck = requiresLoader ? $('switch-loader-ack').checked : true;
    const downgradeAck = downgradeWarning && requiresDowngrade ? $('switch-downgrade-ack').checked : true;
    $('switch-submit').disabled = state.switchBusy || !canSwitch || !loaderAck || !downgradeAck;
    const { software, version } = switchTargetValues();
    const samePaper = isSamePaperBuild(options, software, version);
    $('switch-submit').textContent = samePaper ? 'Update to latest build' : 'Switch server';
    const hint = $('switch-build-hint');
    if (hint) {
      hint.textContent = samePaper
        ? 'Same software and version: Crafthost installs the latest Paper build as a normal switch with a safety backup. Plugins and worlds stay.'
        : '';
      hint.hidden = !samePaper;
    }
  }

  function isSamePaperBuild(options, software, version) {
    return !!(options && options.software && software === options.software && version === options.version && options.software.toLowerCase() === 'paper');
  }

  function fillSwitchSelects(options, keepSelection) {
    const software = $('switch-software');
    const version = $('switch-version');
    const selectedSoftware = keepSelection ? software.value : '';
    const selectedVersion = keepSelection ? version.value : '';
    software.replaceChildren();
    for (const target of options.targets || []) {
      const option = el('option', '', target);
      option.value = target;
      software.append(option);
    }
    version.replaceChildren();
    for (const entry of options.versions || []) {
      const option = el('option', '', entry.kind === 'snapshot' ? `${entry.id} (snapshot)` : entry.id);
      option.value = entry.id;
      version.append(option);
    }
    software.value = Array.from(software.options).some((option) => option.value === selectedSoftware)
      ? selectedSoftware
      : ((options.targets || []).includes(options.software) ? options.software : (options.targets || [])[0] || '');
    version.value = Array.from(version.options).some((option) => option.value === selectedVersion)
      ? selectedVersion
      : (Array.from(version.options).some((option) => option.value === options.version)
        ? options.version
        : (version.options[0] ? version.options[0].value : ''));
  }

  async function loadSwitch() {
    const server = currentServer();
    if (!server) return;
    setFieldError('switch-load-error', '');
    setFieldError('switch-error', '');
    if (!server.can_control) {
      state.switchOptions = null;
      $('switch-form').hidden = true;
      $('switch-report').hidden = true;
      $('switch-unavailable').textContent = 'View only: ask the server owner for control to switch this server.';
      $('switch-unavailable').hidden = false;
      return;
    }
    try {
      const options = await api(`/api/servers/${encodeURIComponent(server.id)}/switch`);
      if (state.selectedId !== server.id) return;
      const keepSelection = !!state.switchOptions;
      state.switchOptions = options;
      state.switchPreview = null;
      fillSwitchSelects(options, keepSelection);
      renderSwitchWarnings();
      scheduleSwitchPreview();
    } catch (error) {
      if (error.status === 401) return;
      state.switchOptions = null;
      $('switch-form').hidden = true;
      setFieldError('switch-load-error', error.message || 'The switch options could not be loaded.');
    }
  }

  let switchPreviewTimer = null;

  function scheduleSwitchPreview() {
    clearTimeout(switchPreviewTimer);
    switchPreviewTimer = setTimeout(refreshSwitchPreview, 150);
  }

  async function refreshSwitchPreview() {
    const server = currentServer();
    const options = state.switchOptions;
    if (!server || !options) return;
    const { software, version } = switchTargetValues();
    const seq = ++state.switchPreviewSeq;
    try {
      const query = new URLSearchParams({ software, version });
      const preview = await api(`/api/servers/${encodeURIComponent(server.id)}/switch?${query.toString()}`);
      if (seq !== state.switchPreviewSeq || state.selectedId !== server.id) return;
      state.switchPreview = preview;
      renderSwitchWarnings();
    } catch (error) {
      if (error.status === 401) return;
      if (seq !== state.switchPreviewSeq) return;
    }
  }

  function renderSwitchReport(report) {
    const box = $('switch-report');
    if (!report) {
      box.hidden = true;
      return;
    }
    const summary = report.summary || {};
    $('switch-report-summary').textContent =
      `Content: ${summary.changed || 0} replaced with a matching build - ${summary.kept || 0} kept - ${summary.disabled || 0} moved to the disabled folder (not deleted) - ${summary.skipped || 0} skipped`;
    $('switch-report-backup').textContent = `Safety backup: ${report.backup || ''}`;
    const details = [];
    if (report.source_software && report.source_software !== report.software) {
      details.push(`Loader changed from ${report.source_software} ${report.source_version || ''} to ${report.software} ${report.target_version || ''}`.trim());
    }
    if (report.previous_jar) details.push(`Previous jar: ${report.previous_jar}`);
    if (report.loader_build) details.push(`Loader build: ${report.loader_build}`);
    $('switch-report-loader').textContent = details.join(' · ');
    if (report.downgrade_warning) {
      $('switch-report-warning').textContent = report.downgrade_warning;
      $('switch-report-warning').hidden = false;
    } else {
      $('switch-report-warning').hidden = true;
    }
    const rows = $('switch-report-rows');
    rows.replaceChildren();
    for (const row of report.content || []) {
      const tr = el('tr');
      const fileCell = el('td');
      fileCell.dataset.label = 'File';
      fileCell.append(el('strong', '', row.file));
      if (row.project && row.project !== row.file) fileCell.append(el('div', 'muted small', row.project));
      const actionCell = el('td');
      actionCell.dataset.label = 'Result';
      actionCell.append(el('span', `switch-action-${row.action}`, String(row.action || '').toUpperCase()));
      const reasonCell = el('td');
      reasonCell.dataset.label = 'Reason';
      reasonCell.append(el('span', '', row.reason || ''));
      if (row.new_file) reasonCell.append(el('div', 'muted small', `New file: ${row.new_file}`));
      tr.append(fileCell, actionCell, reasonCell);
      rows.append(tr);
    }
    $('switch-report-empty').hidden = (report.content || []).length > 0;
    const notes = $('switch-report-notes');
    notes.replaceChildren();
    for (const note of report.notes || []) notes.append(el('li', '', note));
    box.hidden = false;
  }

  $('switch-software').addEventListener('change', () => {
    state.switchPreview = null;
    renderSwitchWarnings();
    scheduleSwitchPreview();
  });
  $('switch-version').addEventListener('change', () => {
    state.switchPreview = null;
    renderSwitchWarnings();
    scheduleSwitchPreview();
  });
  $('switch-loader-ack').addEventListener('change', renderSwitchWarnings);
  $('switch-downgrade-ack').addEventListener('change', renderSwitchWarnings);
  $('switch-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    const options = state.switchOptions;
    if (!server || !options || state.switchBusy) return;
    setFieldError('switch-error', '');
    const { software, version } = switchTargetValues();
    if (!software || !version) {
      setFieldError('switch-error', 'Choose the target software and Minecraft version.');
      return;
    }
    if (options.requires_loader_replacement && !$('switch-loader-ack').checked) return;
    if (!$('switch-downgrade-ack-wrap').hidden && !$('switch-downgrade-ack').checked) return;
    const samePaper = isSamePaperBuild(options, software, version);
    state.switchBusy = true;
    $('switch-submit').disabled = true;
    $('switch-progress').hidden = false;
    $('switch-progress').textContent = samePaper
      ? 'Installing the latest Paper build. The safety backup, content check and report can take a while...'
      : 'Switching the server. The safety backup, content check and report can take a while...';
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/switch`, {
        method: 'POST',
        body: {
          software,
          version,
          accept_loader_replacement: $('switch-loader-ack').checked,
          accept_downgrade: $('switch-downgrade-ack').checked,
        },
      });
      renderSwitchReport(result.report);
      showNotice(samePaper
        ? `Installed the latest ${result.software} build for ${result.name} (Minecraft ${result.version}).`
        : `Switched ${result.name} to ${result.software} (Minecraft ${result.version}).`);
      await loadServers();
      if (state.tab === 'switch') await loadSwitch();
      if (state.tab === 'overview') await loadOverview();
    } catch (error) {
      if (error.status !== 401) setFieldError('switch-error', error.message || 'The switch failed.');
    } finally {
      state.switchBusy = false;
      $('switch-progress').hidden = true;
      renderSwitchWarnings();
    }
  });

  $('console-clear').addEventListener('click', clearConsole);
  $('console-copy').addEventListener('click', copyConsole);
  $('console-history').addEventListener('click', () => loadConsoleHistory($('console-history')));

  // Console command input
  $('console-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const input = $('console-input');
    const command = input.value.trim();
    if (!command) return;
    if (!state.consoleCanSend) {
      setConsoleError($('console-status').textContent || 'The console is not ready for commands.');
      return;
    }
    const button = $('console-send');
    button.disabled = true;
    setConsoleError('');
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/command`, {
        method: 'POST',
        body: { command },
      });
      input.value = '';
      showNotice(result.message || 'Command sent.');
    } catch (error) {
      if (error.status !== 401) {
        setConsoleError(error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = !state.consoleCanSend;
    }
  });

  // Players
  function setPlayersError(message) {
    const box = $('players-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function playerEditBlock(server) {
    if (!server) return 'Select a server.';
    if (!server.can_control) return 'View only: ask the server owner for control to change player lists.';
    if (server.action_unavailable_reason) return server.action_unavailable_reason;
    return '';
  }

  function renderPlayerEntries(tbodyId, emptyId, items, list, keyField) {
    const body = $(tbodyId);
    body.replaceChildren();
    const server = currentServer();
    const blockReason = playerEditBlock(server);
    for (const item of items || []) {
      const target = item[keyField] || '';
      const row = el('tr');
      const nameCell = el('td', '', target);
      nameCell.dataset.label = list === 'banned-ips' ? 'IP' : 'Player';
      row.append(nameCell);
      const detail = [];
      if (item.uuid) detail.push(String(item.uuid).slice(0, 8));
      if (item.level) detail.push(`level ${item.level}`);
      if (item.reason) detail.push(item.reason);
      const detailCell = el('td', '', detail.join(' · ') || '—');
      detailCell.dataset.label = 'Details';
      row.append(detailCell);
      const actions = el('td', 'row-actions');
      if (server && server.can_control && target) {
        const remove = el('button', 'btn small danger', 'Remove');
        remove.type = 'button';
        remove.disabled = !!blockReason;
        if (blockReason) remove.title = blockReason;
        remove.addEventListener('click', async () => {
          if (blockReason) return;
          if (!window.confirm(`Remove ${target} from ${list}?`)) return;
          remove.disabled = true;
          try {
            state.players = await api(`/api/servers/${encodeURIComponent(server.id)}/players`, {
              method: 'POST',
              body: { list, action: 'remove', name: target },
            });
            setPlayersError('');
            renderPlayers();
            showNotice(`Removed ${target}.`);
          } catch (error) {
            if (error.status !== 401) {
              setPlayersError(error.message);
              showNotice(error.message, true);
            }
            remove.disabled = false;
          }
        });
        actions.append(remove);
      }
      row.append(actions);
      body.append(row);
    }
    $(emptyId).hidden = (items || []).length > 0;
  }

  function initialsOf(name) {
    let result = '';
    for (const part of String(name || '').split(/[^A-Za-z0-9]+/)) {
      if (part) {
        result += part[0].toUpperCase();
        if (result.length >= 2) break;
      }
    }
    return result || '?';
  }

  // The 24 px face from the panel's cached head endpoint. The flat initials
  // tile stays when the face cannot be loaded (unknown name or offline).
  function playerHead(name, serverId) {
    const wrap = el('span', 'player-head');
    wrap.setAttribute('aria-hidden', 'true');
    const img = document.createElement('img');
    img.className = 'player-head-image';
    img.width = 24;
    img.height = 24;
    img.alt = '';
    img.loading = 'lazy';
    img.src = `/api/servers/${encodeURIComponent(serverId)}/players/head?name=${encodeURIComponent(name)}`;
    const fallback = el('span', 'player-head-fallback', initialsOf(name));
    fallback.hidden = true;
    img.addEventListener('error', () => {
      img.hidden = true;
      fallback.hidden = false;
    });
    wrap.append(img, fallback);
    return wrap;
  }

  function targetablePlayerName(name) {
    return /^\S+$/.test(String(name || '').trim());
  }

  function playerCommandBlock(server) {
    const blockReason = playerEditBlock(server);
    if (blockReason) return blockReason;
    if (server.status !== 'running') return 'Start the server before sending player commands.';
    return '';
  }

  async function sendPlayerCommand(server, command, button) {
    button.disabled = true;
    try {
      await api(`/api/servers/${encodeURIComponent(server.id)}/command`, {
        method: 'POST',
        body: { command },
      });
      setPlayersError('');
      showNotice(`Sent ${command} to the server.`);
      await loadPlayers();
    } catch (error) {
      if (error.status !== 401) {
        setPlayersError(error.message);
        showNotice(error.message, true);
      }
      button.disabled = false;
    }
  }

  async function whitelistRefusedPlayer(server, name, button) {
    button.disabled = true;
    try {
      state.players = await api(`/api/servers/${encodeURIComponent(server.id)}/players`, {
        method: 'POST',
        body: { list: 'whitelist', action: 'add', name },
      });
      setPlayersError('');
      renderPlayers();
      showNotice(`Added ${name} to the whitelist.`);
    } catch (error) {
      if (error.status !== 401) {
        setPlayersError(error.message);
        showNotice(error.message, true);
      }
      button.disabled = false;
    }
  }

  function renderRefusedJoins(server, refused) {
    const wrap = $('refused-joins-wrap');
    const body = $('refused-joins-rows');
    body.replaceChildren();
    wrap.hidden = refused.length === 0;
    $('refused-joins-count').textContent = refused.length
      ? `${refused.length} ${refused.length === 1 ? 'player' : 'players'}`
      : '';
    $('refused-joins-error').hidden = true;
    if (!refused.length || !server) return;
    const runningBlock = playerCommandBlock(server);
    for (const entry of refused) {
      const row = el('tr');
      const nameCell = el('td');
      nameCell.dataset.label = 'Player';
      nameCell.append(el('span', '', entry.name));
      if (entry.error) nameCell.append(el('div', 'error small', entry.error));
      row.append(nameCell);
      const tried = el('td', '', entry.at || '—');
      tried.dataset.label = 'Tried';
      const hover = [entry.reason, entry.uuid ? `UUID: ${entry.uuid}` : ''].filter(Boolean).join('\n');
      if (hover) tried.title = hover;
      row.append(tried);
      const attempts = el('td', '', entry.attempts === 1 ? '1 attempt' : `${entry.attempts} attempts`);
      attempts.dataset.label = 'Attempts';
      row.append(attempts);
      const actions = el('td', 'row-actions');
      if (server.can_control) {
        const nameHint = targetablePlayerName(entry.name)
          ? runningBlock
          : 'This name cannot be sent as one player command.';
        const add = el('button', 'btn small primary', 'Add to whitelist');
        add.type = 'button';
        add.disabled = !!nameHint;
        if (nameHint) add.title = nameHint;
        add.addEventListener('click', () => {
          if (nameHint) return;
          whitelistRefusedPlayer(server, entry.name, add);
        });
        const op = el('button', 'btn small', 'OP');
        op.type = 'button';
        op.disabled = !!nameHint;
        if (nameHint) op.title = nameHint;
        op.addEventListener('click', () => {
          if (nameHint) return;
          sendPlayerCommand(server, `op ${entry.name}`, op);
        });
        actions.append(add, op);
      }
      row.append(actions);
      body.append(row);
    }
  }

  function renderPlayers() {
    const data = state.players;
    if (!data) return;
    const server = currentServer();
    const online = data.online || [];
    const known = [];
    const seen = new Set();
    for (const player of online) {
      const key = String(player.name || '').toLowerCase();
      if (!key || seen.has(key)) continue;
      seen.add(key);
      known.push({ name: player.name, online: true, joined: player.joined || '—' });
    }
    for (const list of [data.whitelist || [], data.ops || []]) {
      for (const entry of list) {
        const name = entry.name || '';
        const key = String(name).toLowerCase();
        if (!key || seen.has(key)) continue;
        seen.add(key);
        known.push({ name, online: false, joined: '—' });
      }
    }
    const onlineBody = $('players-online-rows');
    onlineBody.replaceChildren();
    const commandBlock = server ? playerCommandBlock(server) : 'Select a server.';
    for (const player of known) {
      const row = el('tr');
      const name = el('td');
      name.dataset.label = 'Player';
      const nameWrap = el('span', 'player-name-cell');
      if (server) nameWrap.append(playerHead(player.name, server.id));
      nameWrap.append(el('span', '', player.name));
      name.append(nameWrap);
      const status = el('td');
      status.dataset.label = 'Status';
      status.append(el('span', `badge ${player.online ? 'running' : 'stopped'}`, player.online ? 'Online' : 'Offline'));
      const joined = el('td', '', player.joined);
      joined.dataset.label = 'Joined';
      row.append(name, status, joined);
      const actions = el('td', 'row-actions');
      if (player.online && server && server.can_control) {
        const hint = targetablePlayerName(player.name)
          ? commandBlock
          : 'This name cannot be sent as one player command.';
        const op = el('button', 'btn small', 'Op');
        op.type = 'button';
        op.disabled = !!hint;
        if (hint) op.title = hint;
        op.addEventListener('click', () => sendPlayerCommand(server, `op ${player.name}`, op));
        const kick = el('button', 'btn small danger', 'Kick');
        kick.type = 'button';
        kick.disabled = !!hint;
        if (hint) kick.title = hint;
        kick.addEventListener('click', () => {
          if (hint) return;
          if (!window.confirm(`Kick ${player.name} from the server?`)) return;
          sendPlayerCommand(server, `kick ${player.name}`, kick);
        });
        actions.append(op, kick);
      }
      row.append(actions);
      onlineBody.append(row);
    }
    $('players-online-empty').hidden = known.length > 0;
    $('players-summary').textContent = `${online.length} online · ${known.length} known`;
    renderPlayerEntries('whitelist-rows', 'whitelist-empty', data.whitelist, 'whitelist', 'name');
    renderPlayerEntries('ops-rows', 'ops-empty', data.ops, 'ops', 'name');
    renderPlayerEntries('banned-players-rows', 'banned-players-empty', data.banned_players, 'banned-players', 'name');
    renderPlayerEntries('banned-ips-rows', 'banned-ips-empty', data.banned_ips, 'banned-ips', 'ip');
    renderRefusedJoins(server, data.refused || []);
    const blockReason = playerEditBlock(server);
    const canEdit = !!server && !blockReason;
    $('player-add-wrap').hidden = false;
    $('player-control-note').textContent = blockReason;
    $('player-control-note').hidden = !blockReason;
    for (const id of ['player-list', 'player-name', 'player-level', 'player-reason', 'player-add']) {
      const control = $(id);
      control.disabled = !canEdit;
      if (blockReason) control.title = blockReason;
      else control.removeAttribute('title');
    }
  }

  async function loadPlayers() {
    const server = currentServer();
    if (!server) return;
    try {
      state.players = await api(`/api/servers/${encodeURIComponent(server.id)}/players`);
      setPlayersError('');
      renderPlayers();
    } catch (error) {
      if (error.status !== 401) {
        setPlayersError(error.message);
        showNotice(error.message, true);
      }
    }
  }

  $('players-refresh').addEventListener('click', loadPlayers);
  $('player-add-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const blockReason = playerEditBlock(server);
    if (blockReason) {
      setPlayersError(blockReason);
      return;
    }
    const button = $('player-add');
    button.disabled = true;
    try {
      state.players = await api(`/api/servers/${encodeURIComponent(server.id)}/players`, {
        method: 'POST',
        body: {
          list: $('player-list').value,
          action: 'add',
          name: $('player-name').value,
          reason: $('player-reason').value,
          level: Number($('player-level').value),
        },
      });
      setPlayersError('');
      renderPlayers();
      $('player-name').value = '';
      $('player-reason').value = '';
      showNotice('Player list updated.');
    } catch (error) {
      if (error.status !== 401) {
        setPlayersError(error.message);
        showNotice(error.message, true);
      }
    } finally {
      renderPlayers();
    }
  });

  // Mods and plugins
  function setModError(message) {
    const box = $('mods-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function modContentBlock(server) {
    if (!server) return 'Select a server.';
    if (!server.can_control) return 'View only: ask the server owner for control to change mods or plugins.';
    if (server.action_unavailable_reason) return server.action_unavailable_reason;
    if (server.active) return 'Stop the server before installing or changing mods and plugins.';
    return '';
  }

  function renderContentWarnings() {
    const box = $('mods-warnings');
    const list = $('mods-warnings-list');
    list.replaceChildren();
    const warnings = (state.contentWarnings && state.contentWarnings.warnings) || [];
    const labels = { missing_dependency: 'Missing dependency', wrong_version: 'Wrong version', wrong_loader: 'Wrong loader', client_only: 'Client-only mod' };
    for (const warning of warnings) {
      const item = el('li', 'warning-item');
      item.append(el('span', 'badge stopped', labels[warning.kind] || warning.kind));
      item.append(document.createTextNode(` ${warning.message}`));
      list.append(item);
    }
    box.hidden = warnings.length === 0;
  }

  async function loadContentWarnings() {
    const server = currentServer();
    if (!server) return;
    const serverId = server.id;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(serverId)}/content-warnings`);
      if (!currentServer() || currentServer().id !== serverId) return;
      state.contentWarnings = data;
      renderContentWarnings();
    } catch (error) {
      if (error.status === 401) return;
      if (!currentServer() || currentServer().id !== serverId) return;
      state.contentWarnings = null;
      renderContentWarnings();
    }
  }

  function renderMods() {
    const data = state.mods;
    if (!data) return;
    renderContentWarnings();
    const server = currentServer();
    const blockReason = modContentBlock(server);
    $('mods-folder').value = data.folder;
    $('mods-note').hidden = data.folder_exists;
    $('mods-note').textContent = data.folder_exists ? '' : `The ${data.folder} folder does not exist yet. Uploading a file creates it.`;
    $('mods-action-note').textContent = blockReason;
    $('mods-action-note').hidden = !blockReason;
    $('mods-upload-button').disabled = !!blockReason;
    $('mods-upload-button').title = blockReason;
    const kindSelect = $('modrinth-kind');
    const kinds = data.content_kinds || [];
    const previousKind = kindSelect.value;
    const preferred = data.folder === 'mods' ? 'mods' : 'plugins';
    kindSelect.replaceChildren();
    for (const key of kinds) {
      const label = { plugins: 'Plugins', mods: 'Mods', datapacks: 'Data packs', resourcepacks: 'Resource packs', modpacks: 'Modpacks', shaders: 'Shaders' }[key] || key;
      const option = el('option', '', label);
      option.value = key;
      kindSelect.append(option);
    }
    if (kinds.includes(preferred)) kindSelect.value = preferred;
    else if (kinds.includes(previousKind)) kindSelect.value = previousKind;
    const noKinds = kinds.length === 0;
    $('modrinth-search').disabled = noKinds;
    $('modrinth-kind').disabled = noKinds;
    $('modrinth-query').disabled = noKinds;
    $('modrinth-sort').disabled = noKinds;
    if (noKinds) {
      $('modrinth-status').hidden = false;
      $('modrinth-status').textContent = 'Modrinth browsing is not available for this server software.';
    }
    const rows = $('mods-rows');
    rows.replaceChildren();
    for (const file of data.files || []) {
      const row = el('tr');
      const name = el('td');
      name.dataset.label = 'Name';
      name.append(el('strong', '', file.title || file.base_name));
      if (file.title && file.title !== file.base_name) {
        name.append(el('div', 'muted small', file.base_name));
      }
      const version = el('td', '', file.version || 'Unknown');
      version.dataset.label = 'Version';
      const source = el('td', '', file.source || 'Local file');
      source.dataset.label = 'Source';
      const hasRecord = file.source === 'Modrinth';
      const updateInfo = state.modUpdates[file.base_name] || state.modUpdates[file.name];
      const updateHint = hasRecord
        ? ((updateInfo && updateInfo.hint)
          || (state.modUpdatesFailed ? 'Update check unavailable' : (file.update_hint || 'Not checked')))
        : (file.update_hint || 'Local file');
      const update = el('td', '', updateHint);
      update.dataset.label = 'Update';
      const status = el('td', '');
      status.dataset.label = 'Status';
      status.append(el('span', file.disabled ? 'badge stopped' : 'badge running', file.disabled ? 'Not loaded' : 'Enabled'));
      const size = el('td', '', formatBytes(file.size));
      size.dataset.label = 'Size';
      const modified = el('td', '', formatTime(file.modified));
      modified.dataset.label = 'Modified';
      const actions = el('td', 'row-actions mod-actions');
      if (data.can_control) {
        if (updateInfo && updateInfo.version_id && updateInfo.slug
          && String(updateInfo.hint || '').startsWith('Update available')) {
          const update = el('button', 'btn small', 'Update');
          update.type = 'button';
          update.disabled = !!blockReason;
          if (blockReason) update.title = blockReason;
          update.addEventListener('click', () => {
            if (blockReason) return;
            installModrinth(updateInfo.kind || data.folder, updateInfo.slug, {
              installable: true,
              reason: '',
              version_id: updateInfo.version_id,
              version_number: updateInfo.latest_version,
              game_version: server.version || '',
              filename: file.base_name,
            }, update, false);
          });
          actions.append(update);
        }
        const toggle = el('button', 'btn small', file.disabled ? 'Enable' : 'Disable');
        toggle.type = 'button';
        toggle.disabled = !!blockReason;
        if (blockReason) toggle.title = blockReason;
        toggle.addEventListener('click', async () => {
          if (blockReason) return;
          toggle.disabled = true;
          setModError('');
          try {
            state.mods = await api(`/api/servers/${encodeURIComponent(currentServer().id)}/mods/toggle`, {
              method: 'POST',
              body: { folder: data.folder, name: file.name, enabled: file.disabled },
            });
            renderMods();
            showNotice(`${file.base_name} ${file.disabled ? 'enabled' : 'disabled'}.`);
          } catch (error) {
            if (error.status !== 401) {
              setModError(error.message);
              showNotice(error.message, true);
            }
            toggle.disabled = false;
          }
        });
        const remove = el('button', 'btn small danger', 'Uninstall');
        remove.type = 'button';
        remove.disabled = !!blockReason;
        if (blockReason) remove.title = blockReason;
        remove.addEventListener('click', async () => {
          if (blockReason) return;
          if (!window.confirm(`Delete ${file.name}?`)) return;
          remove.disabled = true;
          setModError('');
          try {
            state.mods = await api(`/api/servers/${encodeURIComponent(currentServer().id)}/mods/delete`, {
              method: 'POST',
              body: { folder: data.folder, name: file.name },
            });
            showNotice(`Deleted ${file.name}.`);
            await loadMods(data.folder);
          } catch (error) {
            if (error.status !== 401) {
              setModError(error.message);
              showNotice(error.message, true);
            }
            remove.disabled = false;
          }
        });
        actions.append(toggle, remove);
      }
      row.append(name, version, source, update, status, size, modified, actions);
      rows.append(row);
    }
    $('mods-empty').hidden = (data.files || []).length > 0;
  }

  async function loadModUpdates() {
    const server = currentServer();
    if (!server) return;
    const serverId = server.id;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(serverId)}/mods/updates`);
      if (!currentServer() || currentServer().id !== serverId) return;
      const map = {};
      for (const update of data.updates || []) map[update.file_name] = update;
      state.modUpdates = map;
      state.modUpdatesFailed = false;
    } catch (error) {
      if (error.status === 401) return;
      if (!currentServer() || currentServer().id !== serverId) return;
      state.modUpdates = {};
      state.modUpdatesFailed = true;
    }
    renderMods();
  }

  async function loadMods(folder) {
    const server = currentServer();
    if (!server) return;
    const selected = folder || state.modsFolder;
    try {
      state.mods = await api(`/api/servers/${encodeURIComponent(server.id)}/mods${selected ? `?folder=${encodeURIComponent(selected)}` : ''}`);
      state.modsFolder = state.mods.folder;
      state.modUpdates = {};
      state.modUpdatesFailed = false;
      setModError('');
      renderMods();
      loadContentWarnings();
      if ((state.mods.files || []).some((file) => file.source === 'Modrinth')) {
        loadModUpdates();
      }
      if (state.modrinthServer !== server.id && (state.mods.content_kinds || []).length) {
        state.modrinthServer = server.id;
        loadModrinth(0);
      }
    } catch (error) {
      if (error.status !== 401) {
        setModError(error.message);
        showNotice(error.message, true);
      }
    }
  }

  $('mods-refresh').addEventListener('click', () => loadMods());
  $('mods-folder').addEventListener('change', async (event) => {
    state.modsFolder = event.target.value;
    await loadMods(event.target.value);
    if ((state.mods?.content_kinds || []).length) loadModrinth(0);
  });
  $('mods-upload-button').addEventListener('click', () => $('mods-upload').click());
  $('mods-upload').addEventListener('change', async () => {
    const input = $('mods-upload');
    const file = input.files && input.files[0];
    input.value = '';
    const server = currentServer();
    if (!file || !server) return;
    const blockReason = modContentBlock(server);
    if (blockReason) {
      setModError(blockReason);
      return;
    }
    const data = state.mods || { folder: state.modsFolder || 'plugins', folder_exists: false };
    try {
      if (!data.folder_exists) {
        await api(`/api/servers/${encodeURIComponent(server.id)}/files/mkdir`, {
          method: 'POST',
          body: { path: '', name: data.folder },
        });
        data.folder_exists = true;
      }
      await uploadFileTo(server.id, `${data.folder}/${file.name}`, file);
      showNotice(`Uploaded ${data.folder}/${file.name}.`);
      await loadMods(data.folder);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  });

  // Modrinth browser
  function setModrinthError(message) {
    $('modrinth-error').textContent = message || '';
    $('modrinth-error').hidden = !message;
  }

  function modrinthKindLabel(key) {
    return { plugins: 'Plugins', mods: 'Mods', datapacks: 'Data packs', resourcepacks: 'Resource packs', modpacks: 'Modpacks', shaders: 'Shaders' }[key] || key;
  }

  // The same notices the desktop browser shows. Client-side content explains
  // that every player needs it in their own client. A modpack with a server
  // part keeps the install button for its server files.
  function modrinthSelectionNotice(kind, serverPart) {
    if (kind === 'shaders') {
      return {
        title: 'Client-side shader - not installed on this server',
        body: 'Shaders only run in the game client. Crafthost does not install this shader on this server. Every player must install it in their own client.',
      };
    }
    if (kind === 'modpacks') {
      if (serverPart === 'client_only') {
        return {
          title: 'Client-side modpack - not installed on this server',
          body: 'This modpack only runs in the game client. Crafthost does not install it on this server. Every player must install it in their own client.',
        };
      }
      return {
        title: 'Modpack with a server part',
        body: 'Crafthost downloads the files the server needs and checks every hash. Client-only files are skipped and are not installed on this server; every player gets them from the modpack in their own client.',
      };
    }
    return null;
  }

  async function loadModrinth(offset) {
    const server = currentServer();
    if (!server) return;
    const kind = $('modrinth-kind').value;
    if (!kind) return;
    const button = $('modrinth-search');
    const status = $('modrinth-status');
    const slowSearchText = 'Still searching Modrinth. The connection to Modrinth can be slow; keep this page open.';
    button.disabled = true;
    setModrinthError('');
    status.hidden = false;
    status.textContent = 'Searching Modrinth…';
    startSlowHint(status, slowSearchText);
    try {
      const params = new URLSearchParams({
        kind,
        query: $('modrinth-query').value.trim(),
        sort: $('modrinth-sort').value,
        offset: String(offset || 0),
      });
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/modrinth/search?${params.toString()}`);
      state.modrinth = data;
      state.modrinthOffset = data.offset || 0;
      renderModrinth(data);
    } catch (error) {
      status.hidden = true;
      if (error.status !== 401) setModrinthError(error.message);
    } finally {
      stopSlowHint(status);
      if (status.textContent === slowSearchText) {
        status.hidden = true;
        status.textContent = '';
      }
      const serverNow = currentServer();
      button.disabled = !(serverNow && serverNow.id === server.id && (state.mods?.content_kinds || []).length);
    }
  }

  function formatModrinthUpdated(value) {
    if (!value) return '—';
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return value;
    return date.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
  }

  function renderModrinth(data) {
    const rows = $('modrinth-rows');
    rows.replaceChildren();
    for (const hit of data.hits || []) {
      const row = el('tr');
      const projectCell = el('td');
      projectCell.dataset.label = 'Project';
      projectCell.append(el('strong', '', hit.title));
      const description = el('div', 'muted small', hit.description || '');
      projectCell.append(description);
      if ((hit.categories || []).length) {
        projectCell.append(el('div', 'muted small', `${hit.categories.slice(0, 4).join(' · ')} · ${modrinthKindLabel(data.kind)}`));
      }
      row.append(projectCell);
      const author = el('td', '', hit.author || '—');
      author.dataset.label = 'Author';
      row.append(author);
      const downloads = el('td', '', Number(hit.downloads || 0).toLocaleString());
      downloads.dataset.label = 'Downloads';
      row.append(downloads);
      const updated = el('td', '', formatModrinthUpdated(hit.updated));
      updated.dataset.label = 'Updated';
      row.append(updated);
      const matched = el('td', hit.matched_file && hit.matched_file !== 'No compatible file' ? '' : 'muted small', hit.matched_file || 'No compatible file');
      matched.dataset.label = 'Matched file';
      row.append(matched);
      const latest = el('td', '', hit.latest_version || '—');
      latest.dataset.label = 'Latest';
      row.append(latest);
      const actions = el('td', 'row-actions');
      const versions = el('button', 'btn small', 'Versions');
      versions.type = 'button';
      versions.addEventListener('click', () => loadModrinthVersions(data.kind, hit, versions));
      actions.append(versions);
      row.append(actions);
      rows.append(row);
    }
    $('modrinth-status').hidden = (data.hits || []).length > 0;
    $('modrinth-status').textContent = (data.hits || []).length > 0
      ? ''
      : `No projects found for Minecraft ${data.server_version || 'this server'}.`;
    const shown = (data.offset || 0) + (data.hits || []).length;
    $('modrinth-more').hidden = shown >= (data.total_hits || 0) || (data.hits || []).length === 0;
  }

  async function loadModrinthVersions(kind, hit, button) {
    const server = currentServer();
    if (!server) return;
    const status = $('modrinth-status');
    const busyText = `Loading versions of ${hit.title}…`;
    const slowText = `Still loading ${hit.title} versions. The connection to Modrinth can be slow; keep this page open.`;
    button.disabled = true;
    setModrinthError('');
    status.hidden = false;
    status.textContent = busyText;
    startSlowHint(status, slowText);
    try {
      const params = new URLSearchParams({ kind, slug: hit.slug });
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/modrinth/versions?${params.toString()}`);
      state.modrinthSlug = hit.slug;
      $('modrinth-versions-title').textContent = `${hit.title} for this server`;
      renderModrinthVersions(kind, data);
      $('modrinth-versions').hidden = false;
      $('modrinth-versions').scrollIntoView({ block: 'nearest' });
    } catch (error) {
      if (error.status !== 401) setModrinthError(error.message);
    } finally {
      stopSlowHint(status);
      if (status.textContent === busyText || status.textContent === slowText) {
        status.hidden = true;
        status.textContent = '';
      }
      button.disabled = false;
    }
  }

  function renderModrinthVersions(kind, data) {
    const rows = $('modrinth-version-rows');
    rows.replaceChildren();
    const part = data.server_part || 'has_server_part';
    const notice = modrinthSelectionNotice(kind, part);
    $('modrinth-versions-notice').hidden = !notice;
    $('modrinth-versions-notice-title').textContent = notice ? notice.title : '';
    $('modrinth-versions-notice-body').textContent = notice ? notice.body : '';
    const clientOnly = kind === 'shaders' || part === 'client_only';
    const choices = clientOnly ? [] : (data.choices || []);
    const blockReason = modContentBlock(currentServer());
    for (const choice of choices) {
      const row = el('tr');
      const version = el('td', '', choice.version_number);
      version.dataset.label = 'Version';
      row.append(version);
      const minecraft = el('td', '', choice.game_version);
      minecraft.dataset.label = 'Minecraft';
      row.append(minecraft);
      const relation = el('td');
      relation.dataset.label = 'Compatibility';
      relation.append(el('span', `badge ${choice.installable ? 'running' : 'stopped'}`, choice.relation));
      if (!choice.installable && choice.reason) {
        relation.append(el('div', 'error small', choice.reason));
      }
      row.append(relation);
      const file = el('td', '', `${choice.filename} · ${formatBytes(choice.size)}`);
      file.dataset.label = 'File';
      row.append(file);
      const deps = choice.dependencies || [];
      const depError = deps.find((dep) => dep.error);
      const dependencyCell = el('td');
      dependencyCell.dataset.label = 'Required dependencies';
      if (depError) {
        dependencyCell.append(el('div', 'error small', `Cannot install: required dependency ${depError.title || depError.slug}: ${depError.error}`));
      } else if (deps.length) {
        const label = el('label', 'dep-check-label');
        const check = document.createElement('input');
        check.type = 'checkbox';
        check.className = 'dep-check';
        check.checked = true;
        label.append(check);
        label.append(document.createTextNode(` Install required: ${deps.map((dep) => `${dep.title} ${dep.version_number} (${dep.filename})`).join(', ')}`));
        dependencyCell.append(label);
      } else {
        dependencyCell.className = 'muted small';
        dependencyCell.textContent = 'None';
      }
      row.append(dependencyCell);
      const actions = el('td', 'row-actions');
      const installLabel = kind === 'modpacks' ? 'Install server part' : 'Install';
      const install = el('button', 'btn small primary', installLabel);
      install.type = 'button';
      const disabledReason = blockReason || (!choice.installable ? (choice.reason || 'Not compatible with this server.') : '') || (depError ? `Required dependency ${depError.title || depError.slug} cannot be installed.` : '');
      install.disabled = !!disabledReason;
      if (disabledReason) install.title = disabledReason;
      install.addEventListener('click', () => {
        if (disabledReason) return;
        const check = row.querySelector('.dep-check');
        installModrinth(kind, data.slug, choice, install, !check || check.checked);
      });
      actions.append(install);
      row.append(actions);
      rows.append(row);
    }
    const empty = $('modrinth-versions-empty');
    empty.hidden = choices.length > 0;
    empty.textContent = clientOnly
      ? 'Nothing is installed on this server.'
      : 'No compatible version was found for this server.';
  }

  async function installModrinth(kind, slug, choice, button, includeDependencies) {
    const server = currentServer();
    if (!server) return;
    const blockReason = modContentBlock(server);
    if (blockReason) {
      setModrinthError(blockReason);
      return;
    }
    if (!choice.installable) {
      setModrinthError(choice.reason || 'This version is not compatible with this server. No file was installed.');
      return;
    }
    const depCount = (choice.dependencies || []).length;
    const depText = includeDependencies && depCount ? ` and ${depCount} required dependenc${depCount === 1 ? 'y' : 'ies'}` : '';
    const question = kind === 'modpacks'
      ? `Install the server part of ${slug} ${choice.version_number} (Minecraft ${choice.game_version})? Client-only files are skipped. A backup is written first.`
      : `Install ${slug} ${choice.version_number} (Minecraft ${choice.game_version})${depText} into this server? A backup is written first.`;
    if (!window.confirm(question)) return;
    const status = $('modrinth-status');
    const label = button.textContent;
    const busyLabel = kind === 'modpacks' ? 'Installing server part…' : 'Installing…';
    const busyText = kind === 'modpacks'
      ? 'Installing the server part of this modpack and checking every file hash. This can take a few minutes; keep this page open.'
      : `Installing ${choice.filename} and checking its file hash…`;
    const slowText = kind === 'modpacks'
      ? 'Still installing the modpack. Large packs download many files; keep this page open. A backup is written first when files already exist.'
      : 'Still installing. Large files can take a few minutes; keep this page open.';
    const clearBusy = () => {
      stopSlowHint(status);
      button.disabled = false;
      button.textContent = label;
      if (status.textContent === busyText || status.textContent === slowText) {
        status.hidden = true;
        status.textContent = '';
      }
    };
    button.disabled = true;
    button.textContent = busyLabel;
    status.textContent = busyText;
    status.hidden = false;
    startSlowHint(status, slowText);
    setModrinthError('');
    const send = (overwrite) => api(`/api/servers/${encodeURIComponent(server.id)}/modrinth/install`, {
      method: 'POST',
      body: { kind, slug, version_id: choice.version_id, overwrite, install_dependencies: !!includeDependencies },
    });
    try {
      let data;
      try {
        data = await send(false);
      } catch (error) {
        if (error.status === 400 && /already exists/i.test(error.message)) {
          if (!window.confirm(`${choice.filename} already exists in the server folder. Replace it?`)) {
            return;
          }
          data = await send(true);
        } else {
          throw error;
        }
      }
      const dependencyNote = (data.installed.dependencies_installed || []).length
        ? ` Installed ${data.installed.dependencies_installed.length} required dependenc${data.installed.dependencies_installed.length === 1 ? 'y' : 'ies'}.`
        : '';
      const backupNote = data.installed.backup_file ? ` Backup: ${data.installed.backup_file}.` : '';
      if (kind === 'modpacks') {
        showNotice(`Installed the server part of ${data.installed.installed}. Client-only files were skipped.${backupNote}`);
      } else {
        showNotice(`Installed ${data.installed.installed} into ${data.installed.folder}/${data.installed.file_name}.${dependencyNote}${backupNote}`);
      }
      clearBusy();
      await loadMods(state.modsFolder);
    } catch (error) {
      if (error.status !== 401) setModrinthError(error.message);
    } finally {
      clearBusy();
    }
  }

  $('modrinth-form').addEventListener('submit', (event) => {
    event.preventDefault();
    $('modrinth-versions').hidden = true;
    loadModrinth(0);
  });
  $('modrinth-next').addEventListener('click', () => {
    const data = state.modrinth;
    if (data) loadModrinth((data.offset || 0) + (data.hits || []).length);
  });
  $('modrinth-versions-close').addEventListener('click', () => { $('modrinth-versions').hidden = true; });

  // Server properties
  function fillProperties(data) {
    $('prop-motd').value = data.motd || '';
    $('prop-port').value = data.port;
    $('prop-max-players').value = data.max_players;
    $('prop-level-name').value = data.level_name || '';
    $('prop-difficulty').value = data.difficulty || 'normal';
    $('prop-gamemode').value = data.gamemode || 'survival';
    $('prop-view-distance').value = data.view_distance;
    $('prop-simulation-distance').value = data.simulation_distance;
    $('prop-online-mode').checked = !!data.online_mode;
    $('prop-pvp').checked = !!data.pvp;
    $('prop-white-list').checked = !!data.white_list;
    $('prop-allow-flight').checked = !!data.allow_flight;
    $('prop-spawn-protection').value = data.spawn_protection;
    $('prop-idle-timeout').value = data.player_idle_timeout;
    $('prop-enforce-whitelist').checked = !!data.enforce_whitelist;
    $('prop-hardcore').checked = !!data.hardcore;
    $('prop-allow-nether').checked = !!data.allow_nether;
    $('prop-command-blocks').checked = !!data.enable_command_block;
    $('prop-force-gamemode').checked = !!data.force_gamemode;
    $('prop-spawn-monsters').checked = !!data.spawn_monsters;
    $('prop-generate-structures').checked = !!data.generate_structures;
    $('prop-level-seed').value = data.level_seed || '';
    $('prop-level-type').value = data.level_type || 'minecraft:normal';
    const server = currentServer();
    const blockReason = !server
      ? 'Select a server.'
      : !server.can_control
        ? 'View only: ask the server owner for control to change settings.'
        : server.action_unavailable_reason || '';
    $('settings-note').textContent = blockReason;
    $('settings-note').hidden = !blockReason;
    $('server-name').value = server ? server.name : '';
    for (const field of $('server-name-form').querySelectorAll('input, button')) field.disabled = !!blockReason;
    $('server-name-save').title = blockReason;
    const loaded = !!server && state.propertiesLoadedFor === server.id;
    for (const field of $('properties-form').querySelectorAll('input, select, button')) field.disabled = !!blockReason || !loaded;
    updateMoveNodeForm();
  }

  // Move a stopped server to another node (desktop Settings > Node card).
  function moveNodeTargets(server) {
    if (!server) return [];
    return (state.nodes || []).filter((node) => {
      if (node.status === 'disabled') return false;
      if (server.node_local) return !node.local;
      return node.id !== server.node_id;
    });
  }

  function updateMoveNodeForm() {
    const section = $('move-node-section');
    if (!section) return;
    const server = currentServer();
    section.hidden = !server;
    if (!server) return;
    const current = server.node_name || server.node_id || 'This computer';
    $('move-node-current').textContent = `This server runs on ${current} at ${server.folder || 'its folder'}.`;
    const blockReason = !server.can_manage
      ? 'Only an owner or admin can move a server to another node.'
      : server.active
        ? 'Stop the server before moving it to another node.'
        : server.action_unavailable_reason || '';
    const targets = moveNodeTargets(server);
    const select = $('move-node-target');
    const previous = select.value;
    select.textContent = '';
    for (const node of targets) {
      const option = el('option', '', `${node.name || node.id}${node.local ? ' (this computer)' : ''}${node.status === 'offline' ? ' - offline' : ''}`);
      option.value = node.id;
      select.append(option);
    }
    if (targets.some((node) => node.id === previous)) select.value = previous;
    let note = blockReason;
    if (!note && targets.length === 0) note = 'No other node is available.';
    $('move-node-note').textContent = note;
    $('move-node-note').hidden = !note;
    for (const field of $('move-node-form').querySelectorAll('input, select, button')) field.disabled = !!note;
    $('move-node-save').title = note;
  }

  $('move-node-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const nodeId = $('move-node-target').value;
    const node = (state.nodes || []).find((item) => item.id === nodeId);
    const folder = $('move-node-folder').value.trim();
    setFieldError('move-node-error', '');
    if (!node || !folder) {
      setFieldError('move-node-error', 'Choose a target node and a folder on that node.');
      return;
    }
    if (!window.confirm(`Move "${server.name}" to ${node.name || node.id}?\n\nCrafthost copies every file to ${folder} and then points the server at the new node. The server must be stopped. Backups stay on the old node.`)) return;
    const button = $('move-node-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    showNotice(`Moving ${server.name} to ${node.name || node.id}...`);
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/move`, {
        method: 'POST',
        body: { node_id: nodeId, folder },
      });
      $('move-node-folder').value = '';
      showNotice(result.message || `Moved ${server.name}.`);
      await loadServers();
      await loadNodes();
      updateMoveNodeForm();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('move-node-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

  $('server-name-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const button = $('server-name-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setFieldError('server-name-error', '');
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/name`, {
        method: 'POST',
        body: { name: $('server-name').value },
      });
      $('server-name').value = result.name;
      showNotice(`Renamed server to ${result.name}.`);
      await loadServers();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('server-name-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

  // Server list MOTD and icon (desktop Server list card equivalent).
  const MOTD_COLORS = {
    '0': '#000000', '1': '#0000AA', '2': '#00AA00', '3': '#00AAAA',
    '4': '#AA0000', '5': '#AA00AA', '6': '#FFAA00', '7': '#AAAAAA',
    '8': '#555555', '9': '#5555FF', 'a': '#55FF55', 'b': '#55FFFF',
    'c': '#FF5555', 'd': '#FF55FF', 'e': '#FFFF55', 'f': '#FFFFFF',
  };

  function appendMinecraftText(container, text) {
    let style = { color: '#FFFFFF', bold: false, italic: false, underline: false };
    let buffer = '';
    const flush = () => {
      if (!buffer) return;
      const span = el('span', '', buffer);
      span.style.color = style.color;
      if (style.bold) span.style.fontWeight = '700';
      if (style.italic) span.style.fontStyle = 'italic';
      if (style.underline) span.style.textDecoration = 'underline';
      container.append(span);
      buffer = '';
    };
    for (let index = 0; index < text.length; index += 1) {
      const ch = text[index];
      if (ch === '§' && index + 1 < text.length) {
        const code = text[index + 1].toLowerCase();
        if (Object.prototype.hasOwnProperty.call(MOTD_COLORS, code)) {
          flush();
          style = { ...style, color: MOTD_COLORS[code] };
          index += 1;
          continue;
        }
        if (code === 'l') { flush(); style = { ...style, bold: true }; index += 1; continue; }
        if (code === 'o') { flush(); style = { ...style, italic: true }; index += 1; continue; }
        if (code === 'n') { flush(); style = { ...style, underline: true }; index += 1; continue; }
        if (code === 'r') {
          flush();
          style = { color: '#FFFFFF', bold: false, italic: false, underline: false };
          index += 1;
          continue;
        }
      }
      buffer += ch;
    }
    flush();
  }

  function identityBlock(server) {
    if (!server) return 'Select a server.';
    if (!server.can_control) return 'View only: ask the server owner for control to change the MOTD or icon.';
    if (server.action_unavailable_reason) return server.action_unavailable_reason;
    return '';
  }

  function renderMotdEditor(data) {
    const server = currentServer();
    if (!server || !data) return;
    const blockReason = identityBlock(server);
    $('motd-text').value = data.motd || '';
    $('motd-text').disabled = !!blockReason;
    $('motd-save').disabled = !!blockReason;
    $('motd-save').title = blockReason;
    $('motd-lengths').textContent = `Line 1: ${data.line1_len} / ${data.line_limit} · Line 2: ${data.line2_len} / ${data.line_limit}`;
    const warnings = $('motd-warnings');
    warnings.replaceChildren();
    for (const warning of data.warnings || []) warnings.append(el('div', '', warning));
    warnings.hidden = !(data.warnings || []).length;
    const [line1 = '', line2 = ''] = String(data.motd || '').split('\n');
    const preview = $('motd-preview');
    preview.replaceChildren();
    const card = el('div', 'server-list-card');
    const iconBox = el('div', 'server-list-icon');
    if (server.has_icon) {
      const img = document.createElement('img');
      img.alt = '';
      img.width = 48;
      img.height = 48;
      img.src = `/api/servers/${encodeURIComponent(server.id)}/icon?v=${state.iconVersion}`;
      iconBox.append(img);
    }
    const textBox = el('div', 'server-list-text');
    textBox.append(el('div', 'server-list-name', server.name));
    const first = el('div', 'server-list-motd');
    appendMinecraftText(first, line1);
    const second = el('div', 'server-list-motd');
    appendMinecraftText(second, line2);
    textBox.append(first, second);
    card.append(iconBox, textBox);
    preview.append(card);
  }

  function renderIcon() {
    const server = currentServer();
    if (!server) return;
    const blockReason = identityBlock(server);
    const box = $('icon-preview-box');
    box.replaceChildren();
    const draft = state.iconDraft;
    if (draft) {
      const img = document.createElement('img');
      img.alt = 'New server icon preview';
      img.width = 64;
      img.height = 64;
      img.src = draft.dataUrl;
      box.append(img);
      $('icon-status').textContent = 'New icon - not saved yet';
      $('icon-choose').disabled = true;
      $('icon-save').hidden = false;
      $('icon-save').disabled = !!blockReason;
      $('icon-cancel').hidden = false;
      $('icon-remove').hidden = true;
    } else if (server.has_icon) {
      const img = document.createElement('img');
      img.alt = 'Current server icon';
      img.width = 64;
      img.height = 64;
      img.src = `/api/servers/${encodeURIComponent(server.id)}/icon?v=${state.iconVersion}`;
      box.append(img);
      $('icon-status').textContent = 'Current icon';
      $('icon-choose').disabled = !!blockReason;
      $('icon-save').hidden = true;
      $('icon-cancel').hidden = true;
      $('icon-remove').hidden = !!blockReason;
      $('icon-remove').disabled = !!blockReason;
    } else {
      box.append(el('span', 'muted small', 'No server icon yet'));
      $('icon-status').textContent = '';
      $('icon-choose').disabled = !!blockReason;
      $('icon-save').hidden = true;
      $('icon-cancel').hidden = true;
      $('icon-remove').hidden = true;
    }
    $('icon-choose').title = blockReason;
    $('icon-remove').title = blockReason;
  }

  function setIdentityError(id, message) {
    const box = $(id);
    box.textContent = message || '';
    box.hidden = !message;
  }

  async function loadIdentity() {
    const server = currentServer();
    if (!server) return;
    setIdentityError('motd-error', '');
    setIdentityError('icon-error', '');
    state.iconDraft = null;
    $('icon-file').value = '';
    renderIcon();
    try {
      state.motd = await api(`/api/servers/${encodeURIComponent(server.id)}/motd`);
      const current = currentServer();
      if (!current || current.id !== server.id) return;
      renderMotdEditor(state.motd);
    } catch (error) {
      if (error.status !== 401) setIdentityError('motd-error', error.message);
    }
  }

  $('motd-save').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const blockReason = identityBlock(server);
    if (blockReason) {
      setIdentityError('motd-error', blockReason);
      return;
    }
    const button = $('motd-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setIdentityError('motd-error', '');
    try {
      state.motd = await api(`/api/servers/${encodeURIComponent(server.id)}/motd`, {
        method: 'POST',
        body: { motd: $('motd-text').value },
      });
      renderMotdEditor(state.motd);
      showNotice(server.active
        ? 'MOTD saved. Restart the server to show it; /reload does not reload the MOTD.'
        : 'MOTD saved. It shows the next time the server starts.');
      await loadProperties();
    } catch (error) {
      if (error.status !== 401) {
        setIdentityError('motd-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

  function pickIconDraft(file) {
    return new Promise((resolve, reject) => {
      if (!/^image\/(png|jpeg|webp)$/.test(file.type)) {
        reject(new Error('That file is not a PNG, JPEG or WebP image. Choose one of those formats; Crafthost writes server-icon.png as PNG.'));
        return;
      }
      if (file.size > 16 * 1024 * 1024) {
        reject(new Error('That image is larger than 16 MB. Pick a smaller file.'));
        return;
      }
      const url = URL.createObjectURL(file);
      const image = new Image();
      image.onload = () => {
        URL.revokeObjectURL(url);
        const size = Math.min(image.naturalWidth, image.naturalHeight);
        if (!size) {
          reject(new Error('That image has no pixels. Pick another file.'));
          return;
        }
        const canvas = document.createElement('canvas');
        canvas.width = 64;
        canvas.height = 64;
        const context = canvas.getContext('2d');
        context.imageSmoothingEnabled = true;
        context.drawImage(image, (image.naturalWidth - size) / 2, (image.naturalHeight - size) / 2, size, size, 0, 0, 64, 64);
        const dataUrl = canvas.toDataURL('image/png');
        resolve({ dataUrl, base64: dataUrl.split(',')[1] || '' });
      };
      image.onerror = () => {
        URL.revokeObjectURL(url);
        reject(new Error('That image could not be read. Pick a PNG, JPEG or WebP image.'));
      };
      image.src = url;
    });
  }

  $('icon-choose').addEventListener('click', () => {
    if (identityBlock(currentServer())) return;
    $('icon-file').click();
  });
  $('icon-file').addEventListener('change', async () => {
    const input = $('icon-file');
    const file = input.files && input.files[0];
    input.value = '';
    if (!file) return;
    setIdentityError('icon-error', '');
    try {
      state.iconDraft = await pickIconDraft(file);
      renderIcon();
    } catch (error) {
      setIdentityError('icon-error', error.message);
    }
  });
  $('icon-cancel').addEventListener('click', () => {
    state.iconDraft = null;
    setIdentityError('icon-error', '');
    renderIcon();
  });
  $('icon-save').addEventListener('click', async () => {
    const server = currentServer();
    if (!server || !state.iconDraft) return;
    const blockReason = identityBlock(server);
    if (blockReason) {
      setIdentityError('icon-error', blockReason);
      return;
    }
    const button = $('icon-save');
    button.disabled = true;
    setIdentityError('icon-error', '');
    try {
      await api(`/api/servers/${encodeURIComponent(server.id)}/icon`, {
        method: 'POST',
        body: { data: state.iconDraft.base64 },
      });
      state.iconDraft = null;
      state.iconVersion += 1;
      server.has_icon = true;
      renderIcon();
      renderMotdEditor(state.motd || { motd: $('motd-text').value, warnings: [], line1_len: 0, line2_len: 0, line_limit: 45 });
      renderServerHeader();
      showNotice(server.active
        ? 'Icon saved. Restart the server to show it.'
        : 'Icon saved. It shows the next time the server starts.');
    } catch (error) {
      if (error.status !== 401) {
        setIdentityError('icon-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      renderIcon();
    }
  });
  $('icon-remove').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const blockReason = identityBlock(server);
    if (blockReason) {
      setIdentityError('icon-error', blockReason);
      return;
    }
    if (!window.confirm('Remove server-icon.png from this server?')) return;
    setIdentityError('icon-error', '');
    try {
      await api(`/api/servers/${encodeURIComponent(server.id)}/icon/remove`, { method: 'POST', body: {} });
      state.iconDraft = null;
      state.iconVersion += 1;
      server.has_icon = false;
      renderIcon();
      renderMotdEditor(state.motd || { motd: $('motd-text').value, warnings: [], line1_len: 0, line2_len: 0, line_limit: 45 });
      renderServerHeader();
      showNotice('Server icon removed.');
    } catch (error) {
      if (error.status !== 401) {
        setIdentityError('icon-error', error.message);
        showNotice(error.message, true);
      }
    }
  });

  async function loadProperties() {
    const server = currentServer();
    if (!server) return;
    const request = ++state.propertiesRequest;
    state.propertiesLoadedFor = null;
    setFieldError('properties-error', '');
    for (const field of $('properties-form').querySelectorAll('input, select, button')) field.disabled = true;
    $('server-name').value = server.name || '';
    const blockReason = !server.can_control
      ? 'View only: ask the server owner for control to change settings.'
      : server.action_unavailable_reason || '';
    $('settings-note').textContent = blockReason;
    $('settings-note').hidden = !blockReason;
    for (const field of $('server-name-form').querySelectorAll('input, button')) field.disabled = !!blockReason;
    $('server-name-save').title = blockReason;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/properties`);
      const current = currentServer();
      if (request !== state.propertiesRequest || !current || current.id !== server.id) return;
      state.properties = data;
      state.propertiesLoadedFor = server.id;
      fillProperties(state.properties);
    } catch (error) {
      const current = currentServer();
      if (request !== state.propertiesRequest || !current || current.id !== server.id) return;
      if (error.status !== 401) {
        const message = `Server settings could not be loaded: ${error.message}`;
        setFieldError('properties-error', message);
        showNotice(message, true);
      }
    }
  }

  $('properties-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const button = $('properties-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setFieldError('properties-error', '');
    try {
      state.properties = await api(`/api/servers/${encodeURIComponent(server.id)}/properties`, {
        method: 'POST',
        body: {
          motd: $('prop-motd').value,
          port: Number($('prop-port').value),
          max_players: Number($('prop-max-players').value),
          level_name: $('prop-level-name').value,
          difficulty: $('prop-difficulty').value,
          gamemode: $('prop-gamemode').value,
          view_distance: Number($('prop-view-distance').value),
          simulation_distance: Number($('prop-simulation-distance').value),
          online_mode: $('prop-online-mode').checked,
          pvp: $('prop-pvp').checked,
          white_list: $('prop-white-list').checked,
          allow_flight: $('prop-allow-flight').checked,
          spawn_protection: Number($('prop-spawn-protection').value),
          player_idle_timeout: Number($('prop-idle-timeout').value),
          enforce_whitelist: $('prop-enforce-whitelist').checked,
          hardcore: $('prop-hardcore').checked,
          allow_nether: $('prop-allow-nether').checked,
          enable_command_block: $('prop-command-blocks').checked,
          force_gamemode: $('prop-force-gamemode').checked,
          spawn_monsters: $('prop-spawn-monsters').checked,
          generate_structures: $('prop-generate-structures').checked,
          level_seed: $('prop-level-seed').value,
          level_type: $('prop-level-type').value,
        },
      });
      fillProperties(state.properties);
      showNotice(
        server.active
          ? 'Settings saved. Restart the server to apply the changes; the whitelist toggle applies live.'
          : 'Settings saved.',
      );
      await loadServers();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('properties-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      const current = currentServer();
      button.disabled = !current || state.propertiesLoadedFor !== current.id || !current.can_control || !!current.action_unavailable_reason;
      restoreSaveFocus(focusTarget, button);
    }
  });

  // Startup and Java
  function renderStartupLimitWarnings(warnings) {
    const box = $('startup-limit-warning');
    if (!box) return;
    box.replaceChildren();
    if (!warnings || !warnings.length) {
      box.hidden = true;
      return;
    }
    for (const warning of warnings) box.append(el('div', '', warning));
    box.hidden = false;
  }

  function liveStartupLimitWarnings() {
    const warnings = [];
    const maxMemory = Number($('startup-max-memory').value) || 0;
    const cores = Number($('startup-cpu-cores').value) || 0;
    const disk = Number($('startup-disk-limit').value) || 0;
    if (maxMemory > 32768) warnings.push(`RAM limit ${maxMemory} MB is above the recommended 32768 MB; make sure the node has enough memory.`);
    if (cores > 32) warnings.push(`CPU limit ${cores} cores is above the recommended 32 cores.`);
    if (disk > 1048576) warnings.push(`Disk limit ${disk} MB is above the recommended 1048576 MB.`);
    return warnings;
  }

  for (const id of ['startup-max-memory', 'startup-cpu-cores', 'startup-disk-limit']) {
    $(id).addEventListener('input', () => renderStartupLimitWarnings(liveStartupLimitWarnings()));
  }

  function fillStartup(data) {
    $('startup-min-memory').value = data.memory_min_mb;
    $('startup-max-memory').value = data.memory_max_mb;
    $('startup-cpu-cores').value = data.cpu_cores === undefined ? 0 : data.cpu_cores;
    $('startup-disk-limit').value = data.disk_limit_mb === undefined ? 0 : data.disk_limit_mb;
    renderStartupLimitWarnings(data.limit_warnings || []);
    $('startup-jar').value = data.jar || '';
    $('startup-jvm-args').value = data.jvm_args || '';
    $('startup-server-args').value = data.server_args || '';
    $('startup-launch-args').value = data.launch_args || '';
    $('startup-auto-restart').checked = !!data.auto_restart;
    $('startup-pro-mode').checked = !!data.pro_mode;
    $('startup-pro-launch').value = data.pro_launch_override || '';
    const proWarnings = $('startup-pro-warnings');
    proWarnings.replaceChildren();
    for (const warning of data.pro_warnings || []) proWarnings.append(el('div', '', warning));
    proWarnings.hidden = !(data.pro_warnings || []).length;
    const previewWrap = $('startup-preview-wrap');
    $('startup-preview').textContent = data.command_preview || '';
    previewWrap.hidden = !data.command_preview;
    $('startup-eula-status').textContent = data.eula_accepted ? 'EULA accepted' : 'EULA not accepted';
    const acceptEula = $('startup-eula-accept');
    acceptEula.hidden = !!data.eula_accepted;
    const select = $('startup-java');
    select.replaceChildren();
    const auto = el('option', '', 'Automatic (use the server folder runtime)');
    auto.value = '';
    select.append(auto);
    const seen = new Set(['']);
    for (const option of data.java_options || []) {
      if (seen.has(option.path)) continue;
      seen.add(option.path);
      const item = el('option', '', `${option.major ? `Java ${option.major}` : 'Java'} · ${option.version || option.path}`);
      item.value = option.path;
      select.append(item);
    }
    if (data.runtime_java && !seen.has(data.runtime_java)) {
      const item = el('option', '', `Server runtime · Java ${data.runtime_major || ''}`);
      item.value = data.runtime_java;
      select.append(item);
    }
    if (data.java_path && !seen.has(data.java_path)) {
      const item = el('option', '', `Configured · ${data.java_path}`);
      item.value = data.java_path;
      select.append(item);
    }
    select.value = data.java_path || '';
    $('startup-runtime').textContent = data.runtime_java
      ? `Verified server runtime: Java ${data.runtime_major || ''} at ${data.runtime_java}`
      : 'No verified server runtime is in the server folder yet.';
    const server = currentServer();
    const disabled = !server || !server.can_settings || !!server.action_unavailable_reason;
    const note = !server
      ? 'Select a server.'
      : !server.can_settings
        ? 'Your role cannot change startup or resource limits. Ask an owner or admin.'
        : server.action_unavailable_reason || '';
    $('startup-note').textContent = note;
    $('startup-note').hidden = !note;
    for (const field of $('startup-form').querySelectorAll('input, select, button')) field.disabled = disabled;
    $('java-install').disabled = disabled;
    acceptEula.disabled = disabled;
  }

  async function loadStartup() {
    const server = currentServer();
    if (!server) return;
    try {
      state.startup = await api(`/api/servers/${encodeURIComponent(server.id)}/startup`);
      fillStartup(state.startup);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('startup-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server) return;
    const button = $('startup-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setFieldError('startup-error', '');
    try {
      state.startup = await api(`/api/servers/${encodeURIComponent(server.id)}/startup`, {
        method: 'POST',
        body: {
          memory_min_mb: Number($('startup-min-memory').value),
          memory_max_mb: Number($('startup-max-memory').value),
          cpu_cores: Number($('startup-cpu-cores').value),
          disk_limit_mb: Number($('startup-disk-limit').value),
          jar: $('startup-jar').value,
          jvm_args: $('startup-jvm-args').value,
          server_args: $('startup-server-args').value,
          launch_args: $('startup-launch-args').value,
          java_path: $('startup-java').value,
          auto_restart: $('startup-auto-restart').checked,
          pro_mode: $('startup-pro-mode').checked,
          pro_launch_override: $('startup-pro-launch').value,
        },
      });
      fillStartup(state.startup);
      showNotice('Startup settings saved.');
      await loadServers();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('startup-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
      if (state.startup) {
        const serverNow = currentServer();
        button.disabled = !(serverNow && serverNow.can_settings);
      }
      restoreSaveFocus(focusTarget, button);
    }
  });

  $('startup-reset-launch').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    if (!window.confirm('Reset the launch to Crafthost defaults? This clears the custom launch command and restores 1024 MB initial and 4096 MB maximum memory.')) return;
    const button = $('startup-reset-launch');
    button.disabled = true;
    setFieldError('startup-error', '');
    try {
      state.startup = await api(`/api/servers/${encodeURIComponent(server.id)}/startup`, {
        method: 'POST',
        body: { reset_launch: true },
      });
      fillStartup(state.startup);
      showNotice('Launch reset to Crafthost defaults.');
      await loadServers();
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('startup-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
    }
  });

  $('startup-eula-accept').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    if (!window.confirm('Accept the Minecraft EULA for this server?')) return;
    const button = $('startup-eula-accept');
    button.disabled = true;
    try {
      state.startup = await api(`/api/servers/${encodeURIComponent(server.id)}/eula`, {
        method: 'POST',
        body: {},
      });
      fillStartup(state.startup);
      showNotice('Minecraft EULA accepted. The server can start now.');
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    }
  });

  $('java-install').addEventListener('click', async () => {
    const server = currentServer();
    if (!server) return;
    const button = $('java-install');
    const note = $('java-install-note');
    const major = Number($('java-major').value);
    button.disabled = true;
    note.hidden = false;
    note.textContent = `Installing Java ${major}. This can take a few minutes while the runtime downloads and verifies...`;
    startSlowHint(note, `Still installing Java ${major}. The runtime is about 200 MB and can take a few minutes; keep this page open.`);
    try {
      state.startup = await api(`/api/servers/${encodeURIComponent(server.id)}/java/install`, {
        method: 'POST',
        body: { major },
      });
      stopSlowHint(note);
      fillStartup(state.startup);
      note.textContent = `Java ${major} is ready.`;
      showNotice(`Java ${major} installed.`);
      await loadServers();
    } catch (error) {
      stopSlowHint(note);
      note.hidden = true;
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    }
  });

  // Users, roles and invites
  function setMembersError(message) {
    setFieldError('members-error', message || '');
  }

  function showMembersInviteResult(result) {
    const box = $('members-invite-result');
    if (!result) {
      box.hidden = true;
      box.replaceChildren();
      return;
    }
    box.replaceChildren();
    box.append(el('strong', '', `One-time invite for ${result.invite.username} (${result.invite.role_label})`));
    const codeLine = el('div');
    codeLine.append(document.createTextNode('Code: '));
    codeLine.append(el('code', '', result.code));
    box.append(codeLine);
    const linkLine = el('div');
    linkLine.append(document.createTextNode('Link: '));
    linkLine.append(el('code', '', `${window.location.origin}${result.path}`));
    box.append(linkLine);
    box.append(el('div', 'muted small', `The code is shown once and expires ${formatTime(result.invite.expires_at)}. Send it to ${result.invite.username} yourself; no email is sent.`));
    const copy = el('button', 'btn small', 'Copy code');
    copy.type = 'button';
    copy.addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(result.code);
        showNotice('Invite code copied.');
      } catch (_) {
        showNotice('Select and copy the invite code manually.', true);
      }
    });
    box.append(copy);
    box.hidden = false;
  }

  function renderMembers() {
    const data = state.members;
    const server = currentServer();
    if (!data || !server) return;
    $('members-section').hidden = false;
    const manage = !!data.can_manage_users;
    $('members-lead').textContent = `You are ${data.actor_role_label} on ${data.server_name}. Roles decide who may start or stop the server, use commands and files, change settings, or manage users.`;
    const rows = $('members-rows');
    rows.replaceChildren();
    for (const member of data.members) {
      const row = el('tr');
      const nameCell = el('td', '', member.username);
      nameCell.dataset.label = 'Account';
      row.append(nameCell);
      const roleCell = el('td');
      roleCell.dataset.label = 'Role';
      if (member.is_server_owner) {
        roleCell.append(el('span', 'badge', 'Owner'));
        roleCell.append(el('span', 'muted small', ' Server owner'));
      } else {
        const select = document.createElement('select');
        select.className = 'member-role-select';
        select.setAttribute('aria-label', `Role for ${member.username}`);
        for (const role of data.roles) {
          if (!manage) {
            if (role.role !== member.role) continue;
          } else if (data.actor_role !== 'owner' && !['operator', 'viewer'].includes(role.role)) {
            if (role.role !== member.role) continue;
          }
          const option = el('option', '', role.label);
          option.value = role.role;
          select.append(option);
        }
        select.value = member.role;
        select.disabled = !manage || !member.can_change_role;
        if (!member.can_change_role) {
          select.title = member.last_owner
            ? 'The last owner cannot be demoted. Make another member an owner first.'
            : 'Only a server owner can change this role.';
        }
        select.dataset.focusKey = `member-role:${member.user_id}`;
        let previousRole = member.role;
        select.addEventListener('change', async () => {
          const nextRole = select.value;
          const nextLabel = (data.roles.find((role) => role.role === nextRole) || {}).label || nextRole;
          if (!window.confirm(`Change ${member.username}'s role from ${member.role_label} to ${nextLabel} on ${server.name}?`)) {
            select.value = previousRole;
            return;
          }
          select.disabled = true;
          setMembersError('');
          try {
            state.members = await api(`/api/servers/${encodeURIComponent(server.id)}/members/role`, {
              method: 'POST',
              body: { user_id: member.user_id, role: nextRole },
            });
            preserveFocus(() => renderMembers(), ['members-invite-name', 'members-invite-role']);
            showNotice(`Updated ${member.username}'s role.`);
            await loadServers();
          } catch (error) {
            select.value = previousRole;
            previousRole = member.role;
            if (error.status !== 401) setMembersError(error.message);
            select.disabled = false;
          }
        });
        roleCell.append(select);
      }
      row.append(roleCell);
      const actionCell = el('td');
      actionCell.dataset.label = 'Action';
      if (!member.is_server_owner) {
        const remove = el('button', 'btn small danger', 'Remove');
        remove.type = 'button';
        remove.dataset.focusKey = `member-remove:${member.user_id}`;
        remove.disabled = !manage || !member.can_remove;
        remove.title = !manage
          ? 'Only a server owner or admin can remove members.'
          : member.last_owner
            ? 'The last owner cannot be removed.'
            : 'Remove this account from the server.';
        remove.addEventListener('click', async () => {
          if (!window.confirm(`Remove ${member.username} (${member.role_label}) from ${server.name}?`)) return;
          remove.disabled = true;
          setMembersError('');
          try {
            state.members = await api(`/api/servers/${encodeURIComponent(server.id)}/members/remove`, {
              method: 'POST',
              body: { user_id: member.user_id },
            });
            preserveFocus(() => renderMembers(), ['members-invite-name', 'members-invite-role']);
            showNotice(`Removed ${member.username} from ${server.name}.`);
            await loadServers();
          } catch (error) {
            if (error.status !== 401) setMembersError(error.message);
            remove.disabled = false;
          }
        });
        actionCell.append(remove);
      }
      row.append(actionCell);
      rows.append(row);
    }
    $('members-empty').hidden = data.members.length > 0;
    $('members-manage').hidden = !manage;
    if (manage) {
      const names = $('members-invite-names');
      names.replaceChildren();
      for (const candidate of data.candidates || []) {
        const option = document.createElement('option');
        option.value = candidate.username;
        option.label = `${candidate.username} (${candidate.role})`;
        names.append(option);
      }
      const roleSelect = $('members-invite-role');
      const currentRole = roleSelect.value;
      const allowed = data.actor_role === 'owner' ? ['viewer', 'operator', 'admin', 'owner'] : ['viewer', 'operator'];
      roleSelect.replaceChildren();
      for (const role of data.roles) {
        if (!allowed.includes(role.role)) continue;
        const option = el('option', '', role.label);
        option.value = role.role;
        roleSelect.append(option);
      }
      roleSelect.value = allowed.includes(currentRole) ? currentRole : 'viewer';
      const invitesWrap = $('members-invites-wrap');
      const invites = data.invites || [];
      invitesWrap.hidden = invites.length === 0;
      const list = $('members-invites');
      list.replaceChildren();
      for (const invite of invites) {
        const item = el('li');
        item.append(el('strong', '', invite.username));
        item.append(document.createTextNode(` as ${invite.role_label} \u00b7 expires ${formatTime(invite.expires_at)}`));
        list.append(item);
      }
    }
    const help = $('members-roles-help');
    help.replaceChildren();
    for (const role of data.roles) {
      const item = el('div', 'role-help-row');
      item.append(el('strong', '', role.label));
      item.append(document.createTextNode(`: ${role.description}`));
      const allowed = [];
      allowed.push(role.can_start_stop ? 'start/stop' : 'no start/stop');
      allowed.push(role.can_commands ? 'commands' : 'no commands');
      allowed.push(role.can_files ? 'files' : 'no files');
      allowed.push(role.can_settings ? 'settings' : 'no settings');
      allowed.push(role.can_manage_users ? 'users' : 'no users');
      item.append(el('div', 'muted small', allowed.join(' \u00b7 ')));
      help.append(item);
    }
  }

  async function loadMembers() {
    const server = currentServer();
    if (!server) return;
    try {
      state.members = await api(`/api/servers/${encodeURIComponent(server.id)}/members`);
      if (!currentServer() || currentServer().id !== server.id) return;
      renderMembers();
      setMembersError('');
    } catch (error) {
      $('members-section').hidden = true;
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('members-invite-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    const username = $('members-invite-name').value.trim();
    if (!server || !username) {
      setMembersError('Enter the name of an existing account to invite.');
      return;
    }
    const button = $('members-invite-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setMembersError('');
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/members/invite`, {
        method: 'POST',
        body: {
          username,
          role: $('members-invite-role').value,
          expires_in_minutes: Number($('members-invite-expiry').value),
        },
      });
      state.members = result.view;
      $('members-invite-name').value = '';
      renderMembers();
      showMembersInviteResult(result);
      showNotice(`Invite created for ${result.invite.username}. The code is shown once.`);
    } catch (error) {
      if (error.status !== 401) setMembersError(error.message);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

  // Sharing and ownership
  function renderSharing() {
    const sharing = state.sharing;
    const server = currentServer();
    if (!sharing || !server) return;
    const section = $('sharing-section');
    section.hidden = !server.can_manage;
    if (!server.can_manage) return;
    $('sharing-owner').textContent = `Owner: ${sharing.owner_name}. Shares give view-only or control access. Owner-role accounts can see every server.`;
    const rows = $('sharing-rows');
    rows.replaceChildren();
    for (const share of sharing.shares) {
      const row = el('tr');
      const nameCell = el('td', '', share.username);
      nameCell.dataset.label = 'Account';
      row.append(nameCell);
      const accessCell = el('td');
      accessCell.dataset.label = 'Access';
      accessCell.append(el('span', 'badge', share.access_label));
      row.append(accessCell);
      const actionCell = el('td');
      actionCell.dataset.label = 'Action';
      const actions = el('div', 'row-actions');
      const change = el('button', 'btn small', share.access === 'view' ? 'Allow control' : 'Make view only');
      change.type = 'button';
      change.dataset.focusKey = `share-change:${share.user_id}`;
      change.addEventListener('click', () => changeShare(share.user_id, share.access === 'view' ? 'control' : 'view', change));
      const remove = el('button', 'btn small danger', 'Remove');
      remove.type = 'button';
      remove.dataset.focusKey = `share-remove:${share.user_id}`;
      remove.addEventListener('click', async () => {
        if (!window.confirm(`Remove ${share.username}'s access to ${server.name}?`)) return;
        remove.disabled = true;
        try {
          state.sharing = await api(`/api/servers/${encodeURIComponent(server.id)}/sharing/remove`, {
            method: 'POST',
            body: { user_id: share.user_id },
          });
          preserveFocus(() => renderSharing(), ['sharing-user', 'sharing-access', 'sharing-owner-user', 'sharing-save', 'sharing-owner-save']);
          showNotice(`Removed ${share.username}'s access.`);
          await loadServers();
        } catch (error) {
          if (error.status !== 401) showNotice(error.message, true);
          remove.disabled = false;
        }
      });
      actions.append(change, remove);
      actionCell.append(actions);
      row.append(actionCell);
      rows.append(row);
    }
    $('sharing-empty').hidden = sharing.shares.length > 0;
    const shared = new Set(sharing.shares.map((share) => share.user_id));
    const candidates = sharing.users.filter((user) => !shared.has(user.id));
    const userSelect = $('sharing-user');
    userSelect.replaceChildren();
    for (const user of candidates) {
      const option = el('option', '', `${user.username} (${user.role})`);
      option.value = user.id;
      userSelect.append(option);
    }
    const canShare = candidates.length > 0;
    userSelect.disabled = !canShare;
    $('sharing-access').disabled = !canShare;
    $('sharing-save').disabled = !canShare;
    const ownerForm = $('sharing-owner-form');
    ownerForm.hidden = state.user.role !== 'Owner';
    const ownerSelect = $('sharing-owner-user');
    ownerSelect.replaceChildren();
    for (const user of sharing.users) {
      const option = el('option', '', `${user.username} (${user.role})`);
      option.value = user.id;
      ownerSelect.append(option);
    }
    $('sharing-owner-save').disabled = sharing.users.length === 0;
  }

  async function changeShare(userId, access, button) {
    const server = currentServer();
    if (!server) return;
    button.disabled = true;
    try {
      state.sharing = await api(`/api/servers/${encodeURIComponent(server.id)}/sharing`, {
        method: 'POST',
        body: { user_id: userId, access },
      });
      preserveFocus(() => renderSharing(), ['sharing-user', 'sharing-access', 'sharing-owner-user', 'sharing-save', 'sharing-owner-save']);
      showNotice('Sharing updated.');
      await loadServers();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    }
  }

  async function loadSharing() {
    const server = currentServer();
    if (!server) return;
    if (!server.can_manage) {
      state.sharing = null;
      $('sharing-section').hidden = true;
      return;
    }
    try {
      state.sharing = await api(`/api/servers/${encodeURIComponent(server.id)}/sharing`);
      renderSharing();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('sharing-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    const userId = $('sharing-user').value;
    if (!server || !userId) return;
    const button = $('sharing-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      state.sharing = await api(`/api/servers/${encodeURIComponent(server.id)}/sharing`, {
        method: 'POST',
        body: { user_id: userId, access: $('sharing-access').value },
      });
      renderSharing();
      showNotice('Server shared.');
      await loadServers();
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    } finally {
      restoreSaveFocus(focusTarget, button);
    }
  });

  $('sharing-owner-save').addEventListener('click', async () => {
    const server = currentServer();
    const userId = $('sharing-owner-user').value;
    if (!server || !userId) return;
    const username = $('sharing-owner-user').selectedOptions[0]?.textContent || 'this account';
    if (!window.confirm(`Make ${username} the owner of ${server.name}? You can still manage it as an owner-role account.`)) return;
    const button = $('sharing-owner-save');
    button.disabled = true;
    try {
      state.sharing = await api(`/api/servers/${encodeURIComponent(server.id)}/owner`, {
        method: 'POST',
        body: { user_id: userId },
      });
      renderSharing();
      showNotice(`Ownership of ${server.name} transferred to ${username}.`);
      await loadServers();
      await loadNodes();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
      button.disabled = false;
    }
  });

  // Worlds
  function renderWorlds() {
    const data = state.worlds;
    if (!data) return;
    $('worlds-active').textContent = data.active || '';
    const rows = $('world-rows');
    rows.replaceChildren();
    const server = currentServer();
    for (const world of data.worlds || []) {
      const row = el('tr');
      const name = el('td', '', world.name);
      name.dataset.label = 'World folder';
      const status = el('td', '');
      status.dataset.label = 'Status';
      if (world.active) status.append(el('span', 'badge running', 'Active'));
      else if (!world.has_level_data) status.append(el('span', 'badge stopped', 'No level.dat'));
      else status.append(el('span', 'badge stopped', 'Available'));
      const actions = el('td', 'row-actions');
      if (server && server.can_control && !world.active && world.has_level_data) {
        const button = el('button', 'btn small primary', 'Use this world');
        button.type = 'button';
        button.addEventListener('click', async () => {
          if (!window.confirm(`Switch level-name to ${world.name}? Restart the server to load it.`)) return;
          button.disabled = true;
          try {
            state.worlds = await api(`/api/servers/${encodeURIComponent(server.id)}/worlds/switch`, {
              method: 'POST',
              body: { level_name: world.name },
            });
            renderWorlds();
            showNotice(`Active world is now ${world.name}.`);
            await loadServers();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            button.disabled = false;
          }
        });
        actions.append(button);
      }
      row.append(name, status, actions);
      rows.append(row);
    }
    $('worlds-empty').hidden = (data.worlds || []).length > 0;
  }

  async function loadWorlds() {
    const server = currentServer();
    if (!server) return;
    try {
      state.worlds = await api(`/api/servers/${encodeURIComponent(server.id)}/worlds`);
      renderWorlds();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('worlds-refresh').addEventListener('click', loadWorlds);

  // Tasks
  function taskKindLabel(kind) {
    return { command: 'Command', restart: 'Restart', backup: 'Backup' }[kind] || kind;
  }

  function taskLabel(task) {
    if (task.kind === 'command') return `Command: ${(task.command || '').trim() || '(no command)'}`;
    if (task.kind === 'restart') return 'Restart server';
    return 'Backup';
  }

  function taskOutcomeLabel(outcome) {
    return {
      success: 'Succeeded',
      warning: 'Succeeded with warnings',
      failed: 'Failed',
      aborted: 'Aborted',
      requested: 'Outcome unavailable',
      unknown: 'Outcome unknown',
    }[outcome] || outcome;
  }

  function formatTaskTime(at) {
    if (!at) return '\u2014';
    const date = new Date(at * 1000);
    if (Number.isNaN(date.getTime())) return String(at);
    return date.toLocaleString();
  }

  function setTasksError(message) {
    setFieldError('tasks-error', message || '');
  }

  function renderTaskRuns(runs) {
    const list = $('task-runs-list');
    list.replaceChildren();
    const entries = runs || [];
    for (const run of entries.slice().reverse()) {
      const item = el('li', 'task-run-item');
      const badgeClass = run.outcome === 'success' ? 'running' : (run.outcome === 'failed' ? 'error' : 'stopped');
      item.append(el('span', `badge ${badgeClass}`, taskOutcomeLabel(run.outcome)));
      item.append(document.createTextNode(` ${run.label}${run.manual ? ' (manual)' : ''} \u00b7 ${formatTaskTime(run.at)} \u2014 ${run.detail || ''}`));
      list.append(item);
    }
    $('task-runs-empty').hidden = entries.length > 0;
  }

  function renderTasks() {
    const data = state.tasks;
    const box = $('tasks-list');
    box.replaceChildren();
    if (!data) return;
    const tasks = data.tasks || [];
    const canRun = !!data.can_control;
    const canEdit = !!data.can_settings;
    const running = !!data.running;
    const disabled = !canEdit;
    const note = !canEdit
      ? (canRun
        ? 'Your role can run tasks but cannot change them.'
        : 'View only: ask the server owner for control to change or run tasks.')
      : (running ? '' : 'Tasks run while the server is running. Start the server to run a task now.');
    $('tasks-note').textContent = note;
    $('tasks-note').hidden = !note;
    tasks.forEach((task, index) => {
      const row = el('div', 'task-row');
      row.dataset.index = String(index);
      const head = el('div', 'task-row-head');
      head.append(el('strong', '', taskLabel(task)));
      head.append(el('span', `badge ${task.enabled === false ? 'stopped' : 'running'}`, task.enabled === false ? 'Off' : 'On'));
      row.append(head);

      const controls = el('div', 'task-controls');
      const enabledLabel = el('label', 'check-field task-enabled-label');
      const enabled = document.createElement('input');
      enabled.type = 'checkbox';
      enabled.className = 'task-enabled';
      enabled.checked = task.enabled !== false;
      enabled.disabled = disabled;
      enabled.addEventListener('change', async () => {
        task.enabled = enabled.checked;
        await saveTasks({ notice: '' });
      });
      enabledLabel.append(enabled, document.createTextNode(' Enabled'));
      controls.append(enabledLabel);

      const kind = document.createElement('select');
      kind.className = 'task-kind';
      kind.setAttribute('aria-label', 'Task kind');
      kind.disabled = disabled;
      for (const [value, label] of [['command', 'Command'], ['restart', 'Restart'], ['backup', 'Backup']]) {
        const option = el('option', '', label);
        option.value = value;
        kind.append(option);
      }
      kind.value = task.kind || 'command';
      kind.addEventListener('change', () => {
        task.kind = kind.value;
        if (task.kind !== 'command') task.command = '';
        renderTasks();
      });
      controls.append(kind);

      if ((task.kind || 'command') === 'command') {
        const command = el('input', 'task-command');
        command.type = 'text';
        command.maxLength = 1000;
        command.placeholder = 'say Restarting soon';
        command.setAttribute('aria-label', 'Task command');
        command.value = task.command || '';
        command.disabled = disabled;
        command.addEventListener('input', () => { task.command = command.value; });
        controls.append(command);
      }

      const schedule = task.schedule || { every_minutes: { minutes: 60 } };
      const isDaily = !!schedule.daily;
      const mode = document.createElement('select');
      mode.className = 'task-mode';
      mode.setAttribute('aria-label', 'Task timing');
      mode.disabled = disabled;
      for (const [value, label] of [['every_minutes', 'Every N minutes'], ['daily', 'Daily at']]) {
        const option = el('option', '', label);
        option.value = value;
        mode.append(option);
      }
      mode.value = isDaily ? 'daily' : 'every_minutes';
      mode.addEventListener('change', () => {
        task.schedule = mode.value === 'daily'
          ? { daily: { hour: 4, minute: 0 } }
          : { every_minutes: { minutes: 60 } };
        renderTasks();
      });
      controls.append(mode);

      if (isDaily) {
        const daily = schedule.daily;
        const hour = el('input', 'task-hour');
        hour.type = 'number'; hour.min = '0'; hour.max = '23'; hour.value = daily.hour;
        hour.setAttribute('aria-label', 'Task hour'); hour.disabled = disabled;
        hour.addEventListener('input', () => { task.schedule.daily.hour = Number(hour.value); });
        const minute = el('input', 'task-minute');
        minute.type = 'number'; minute.min = '0'; minute.max = '59'; minute.value = daily.minute;
        minute.setAttribute('aria-label', 'Task minute'); minute.disabled = disabled;
        minute.addEventListener('input', () => { task.schedule.daily.minute = Number(minute.value); });
        controls.append(el('span', 'task-time-sep', 'at'), hour, el('span', 'task-time-sep', ':'), minute);
      } else {
        const minutes = el('input', 'task-minutes');
        minutes.type = 'number'; minutes.min = '1'; minutes.max = '10080';
        minutes.value = schedule.every_minutes ? schedule.every_minutes.minutes : 60;
        minutes.setAttribute('aria-label', 'Task interval in minutes'); minutes.disabled = disabled;
        minutes.addEventListener('input', () => { task.schedule.every_minutes.minutes = Number(minutes.value); });
        controls.append(minutes, el('span', 'task-time-sep', 'minutes'));
      }
      row.append(controls);

      const next = task.enabled === false
        ? 'Disabled'
        : (task.next_run ? `${formatTaskTime(task.next_run)}` : (running ? 'Armed on the next scheduler tick' : 'Armed when the server is running'));
      const last = task.last_run
        ? `${formatTaskTime(task.last_run.at)} \u00b7 ${taskOutcomeLabel(task.last_run.outcome)}: ${task.last_run.detail || ''}`
        : 'No runs yet';
      const timing = el('div', 'task-row-timing muted small');
      timing.append(el('span', '', `Next run: ${next}`));
      timing.append(el('span', '', `Last run: ${last}`));
      row.append(timing);

      const actions = el('div', 'row-actions task-row-actions');
      const run = el('button', 'btn small primary', 'Run now');
      run.type = 'button';
      run.disabled = !canRun || !task.id || task.id === 0;
      if (!canRun) run.title = 'Your role cannot run tasks on this server.';
      else if (!task.id || task.id === 0) run.title = 'Save the task before running it.';
      else if (!running) run.title = 'Start the server before running a task.';
      run.addEventListener('click', async () => {
        if (!window.confirm(`Run "${taskLabel(task)}" now?`)) return;
        run.disabled = true;
        setTasksError('');
        try {
          const result = await api(`/api/servers/${encodeURIComponent(currentServer().id)}/tasks/run`, {
            method: 'POST',
            body: { task_id: task.id },
          });
          const past = result.run || {};
          showNotice(`Task run: ${taskOutcomeLabel(past.outcome)} - ${past.detail || ''}`, past.outcome === 'failed');
          await loadTasks();
        } catch (error) {
          if (error.status !== 401) setTasksError(error.message);
          run.disabled = false;
        }
      });
      const remove = el('button', 'btn small danger', 'Delete');
      remove.type = 'button';
      remove.disabled = disabled;
      remove.addEventListener('click', async () => {
        if (!window.confirm(`Delete task "${taskLabel(task)}"?`)) return;
        remove.disabled = true;
        setTasksError('');
        const indexNow = (state.tasks.tasks || []).findIndex((item) => item === task);
        if (indexNow >= 0) state.tasks.tasks.splice(indexNow, 1);
        if (!task.id) {
          renderTasks();
          return;
        }
        await saveTasks({ notice: 'Task deleted.' });
      });
      actions.append(run, remove);
      row.append(actions);
      box.append(row);
    });
    $('tasks-empty').hidden = tasks.length > 0;
    $('task-add').disabled = disabled || tasks.length >= (data.max_tasks || 20);
    $('tasks-save').disabled = disabled;
  }

  function fillTasks(data) {
    state.tasks = { task_runs: data.recent_runs || [], ...data };
    renderTasks();
    renderTaskRuns(state.tasks.task_runs);
  }

  async function loadTasks() {
    const server = currentServer();
    if (!server) return;
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/tasks`);
      if (!currentServer() || currentServer().id !== server.id) return;
      fillTasks(data);
      setTasksError('');
    } catch (error) {
      if (error.status !== 401) setTasksError(error.message);
    }
  }

  async function saveTasks(options) {
    const server = currentServer();
    if (!server || !state.tasks) return;
    const opts = options || {};
    const tasks = (state.tasks.tasks || []).map((task) => ({
      id: task.id || 0,
      kind: task.kind || 'command',
      command: task.command || '',
      schedule: task.schedule,
      enabled: task.enabled !== false,
    }));
    const focusTarget = document.activeElement;
    $('tasks-save').disabled = true;
    setTasksError('');
    try {
      const data = await api(`/api/servers/${encodeURIComponent(server.id)}/tasks`, {
        method: 'POST',
        body: { tasks },
      });
      fillTasks(data);
      if (opts.notice) showNotice(opts.notice);
    } catch (error) {
      if (error.status !== 401) {
        setTasksError(error.message);
        showNotice(error.message, true);
      }
      renderTasks();
    } finally {
      restoreSaveFocus(focusTarget, $('tasks-save'));
    }
  }

  $('tasks-refresh').addEventListener('click', loadTasks);
  $('task-add').addEventListener('click', () => {
    if (!state.tasks) return;
    state.tasks.tasks = state.tasks.tasks || [];
    if (state.tasks.tasks.length >= (state.tasks.max_tasks || 20)) return;
    state.tasks.tasks.push({
      id: 0,
      kind: 'command',
      command: '',
      schedule: { every_minutes: { minutes: 60 } },
      enabled: true,
      next_run: null,
      last_run: null,
    });
    renderTasks();
  });
  $('tasks-save').addEventListener('click', () => saveTasks({ notice: 'Tasks saved.' }));

  // Schedules
  function commandModeOf(mode) {
    if (mode && typeof mode === 'object' && mode.daily) return 'daily';
    if (mode && typeof mode === 'object' && mode.every_minutes) return 'every_minutes';
    return 'every_minutes';
  }

  function renderScheduleCommands() {
    const box = $('sched-commands');
    box.replaceChildren();
    const tasks = (state.schedules && state.schedules.commands) || [];
    tasks.forEach((task, index) => {
      const row = el('div', 'schedule-command-row');
      row.dataset.index = String(index);
      const kind = commandModeOf(task.mode);
      const command = el('input', 'sched-command-text');
      command.dataset.focusKey = `sched-command:${index}`;
      command.type = 'text';
      command.maxLength = 1000;
      command.placeholder = 'say Restarting soon';
      command.value = task.command || '';
      const mode = el('select', 'sched-command-mode');
      for (const [value, label] of [['every_minutes', 'Every N minutes'], ['daily', 'Daily at']]) {
        const option = el('option', '', label);
        option.value = value;
        mode.append(option);
      }
      mode.value = kind;
      const every = task.mode && task.mode.every_minutes ? task.mode.every_minutes.minutes : 60;
      const daily = task.mode && task.mode.daily ? task.mode.daily : { hour: 4, minute: 0 };
      const minutes = el('input', 'sched-command-minutes');
      minutes.type = 'number'; minutes.min = '1'; minutes.max = '10080'; minutes.value = every;
      const hour = el('input', 'sched-command-hour');
      hour.type = 'number'; hour.min = '0'; hour.max = '23'; hour.value = daily.hour;
      const minute = el('input', 'sched-command-minute');
      minute.type = 'number'; minute.min = '0'; minute.max = '59'; minute.value = daily.minute;
      const remove = el('button', 'btn small danger', 'Remove');
      remove.type = 'button';
      remove.dataset.focusKey = `sched-remove:${index}`;
      remove.addEventListener('click', () => {
        state.schedules.commands.splice(index, 1);
        preserveFocus(() => renderScheduleCommands(), ['sched-command-add']);
      });
      row.append(command, mode, minutes, hour, minute, remove);
      box.append(row);
    });
    $('sched-commands-empty').hidden = tasks.length > 0;
  }

  function fillSchedules(data) {
    const backup = data.backup || {};
    const restart = data.restart || {};
    $('sched-backup-interval').value = backup.interval_minutes || 0;
    $('sched-backup-retention').value = backup.retention || 5;
    $('sched-backup-days').value = backup.retention_days || 0;
    $('sched-backup-daily-on').checked = !!backup.daily;
    $('sched-backup-hour').value = backup.daily ? backup.daily.hour : 4;
    $('sched-backup-minute').value = backup.daily ? backup.daily.minute : 0;
    let mode = 'off';
    if (restart.mode && typeof restart.mode === 'object') {
      if (restart.mode.every_hours) mode = 'every_hours';
      if (restart.mode.daily) mode = 'daily';
    }
    $('sched-restart-mode').value = mode;
    $('sched-restart-hours').value = restart.mode && restart.mode.every_hours ? restart.mode.every_hours.hours : 6;
    $('sched-restart-hour').value = restart.mode && restart.mode.daily ? restart.mode.daily.hour : 4;
    $('sched-restart-minute').value = restart.mode && restart.mode.daily ? restart.mode.daily.minute : 0;
    $('sched-warnings').value = (restart.warn_seconds || [300, 60, 10]).join(', ');
    renderScheduleCommands();
    const server = currentServer();
    const disabled = !(server && server.can_control);
    const note = !server
      ? 'Select a server.'
      : !server.can_control
        ? 'View only: ask the server owner for control to change schedules.'
        : '';
    $('schedules-note').textContent = note;
    $('schedules-note').hidden = !note;
    for (const field of $('schedules-form').querySelectorAll('input, select, button')) field.disabled = disabled;
  }

  async function loadSchedules() {
    const server = currentServer();
    if (!server) return;
    try {
      state.schedules = await api(`/api/servers/${encodeURIComponent(server.id)}/schedules`);
      fillSchedules(state.schedules);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('schedules-refresh').addEventListener('click', loadSchedules);
  $('sched-command-add').addEventListener('click', () => {
    if (!state.schedules) return;
    state.schedules.commands = state.schedules.commands || [];
    if (state.schedules.commands.length >= 8) {
      showNotice('A server can have at most 8 scheduled commands.', true);
      return;
    }
    state.schedules.commands.push({ id: 0, command: '', mode: { every_minutes: { minutes: 60 } }, next_run: null, last_run: null });
    renderScheduleCommands();
  });
  $('schedules-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const server = currentServer();
    if (!server || !state.schedules) return;
    const button = $('schedules-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    setFieldError('schedules-error', '');
    try {
      const old = state.schedules;
      const backup = Object.assign({}, old.backup, {
        interval_minutes: Number($('sched-backup-interval').value),
        retention: Number($('sched-backup-retention').value),
        retention_days: Number($('sched-backup-days').value),
        daily: $('sched-backup-daily-on').checked
          ? { hour: Number($('sched-backup-hour').value), minute: Number($('sched-backup-minute').value) }
          : null,
      });
      const restartKind = $('sched-restart-mode').value;
      let mode = 'off';
      if (restartKind === 'every_hours') mode = { every_hours: { hours: Number($('sched-restart-hours').value) } };
      if (restartKind === 'daily') mode = { daily: { hour: Number($('sched-restart-hour').value), minute: Number($('sched-restart-minute').value) } };
      const warn_seconds = $('sched-warnings').value.split(',').map((part) => Number(part.trim())).filter((value) => Number.isFinite(value) && value > 0);
      const restart = Object.assign({}, old.restart, { mode, warn_seconds });
      const commands = [];
      for (const row of $('sched-commands').querySelectorAll('.schedule-command-row')) {
        const index = Number(row.dataset.index);
        const previous = (old.commands || [])[index] || { id: 0, next_run: null, last_run: null };
        const command = row.querySelector('.sched-command-text').value;
        const kind = row.querySelector('.sched-command-mode').value;
        let commandMode = { every_minutes: { minutes: Number(row.querySelector('.sched-command-minutes').value) } };
        if (kind === 'daily') {
          commandMode = { daily: { hour: Number(row.querySelector('.sched-command-hour').value), minute: Number(row.querySelector('.sched-command-minute').value) } };
        }
        commands.push({ id: previous.id || 0, command, mode: commandMode, next_run: previous.next_run ?? null, last_run: previous.last_run ?? null });
      }
      state.schedules = await api(`/api/servers/${encodeURIComponent(server.id)}/schedules`, {
        method: 'POST',
        body: Object.assign({}, old, { backup, restart, commands }),
      });
      fillSchedules(state.schedules);
      showNotice('Schedules saved.');
    } catch (error) {
      if (error.status !== 401) {
        setFieldError('schedules-error', error.message);
        showNotice(error.message, true);
      }
    } finally {
      button.disabled = false;
      if (state.schedules) {
        const serverNow = currentServer();
        button.disabled = !(serverNow && serverNow.can_control);
      }
      restoreSaveFocus(focusTarget, button);
    }
  });

  // Test join
  async function loadJoin() {
    const server = currentServer();
    if (!server) return;
    try {
      state.join = await api(`/api/servers/${encodeURIComponent(server.id)}/join`);
      const data = state.join;
      const rows = [
        ['Address', data.address],
        ['LAN address', data.lan_address],
        ['Port', data.port],
        ['Scope', data.local ? 'Local node' : 'Remote node'],
        ['Reachable', data.reachable ? 'Yes' : 'No'],
        ['MOTD', data.motd],
        ['Version', data.version],
        ['Protocol', data.protocol],
        ['Players', data.players_online === null || data.players_online === undefined ? 'n/a' : `${data.players_online} / ${data.players_max ?? '?'}`],
        ['Latency', data.latency_ms === null || data.latency_ms === undefined ? 'n/a' : `${data.latency_ms} ms`],
      ];
      renderStats($('join-grid'), rows.filter((row) => row[0] !== 'LAN address' || row[1]));
      $('join-copy').hidden = !data.address;
      const box = $('join-error');
      box.textContent = data.error || '';
      box.hidden = !data.error;
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  }

  $('join-refresh').addEventListener('click', loadJoin);
  $('join-copy').addEventListener('click', async () => {
    const address = state.join && state.join.address;
    if (!address) return;
    try {
      await navigator.clipboard.writeText(address);
      showNotice('Address copied.');
    } catch (error) {
      showNotice('The browser refused to copy the address. Select it and copy it by hand.', true);
    }
  });

  // What's new and update check
  function showAboutError(message) {
    const box = $('about-error');
    box.textContent = message || '';
    box.hidden = !message;
  }

  function openAbout(focusAppearance = false) {
    if (!state.user) return;
    state.aboutReturnsTo = focusAppearance ? 'appearance-button' : 'about-button';
    showAboutError('');
    $('about-notes').replaceChildren();
    $('update-result').hidden = true;
    $('update-result').replaceChildren();
    $('about-version').textContent = 'Crafthost';
    $('about-modal').hidden = false;
    document.body.classList.add('modal-open');
    $('app-view').inert = true;
    $('about-close').focus();
    loadAbout().finally(() => {
      if (!focusAppearance || $('about-modal').hidden) return;
      const section = document.querySelector('.about-appearance');
      if (section) section.scrollIntoView({ block: 'start' });
      const first = $('theme-scheme').querySelector('button') || $('theme-auto-enabled');
      if (first && !first.hidden) first.focus();
    });
  }

  function closeAbout() {
    $('about-modal').hidden = true;
    document.body.classList.remove('modal-open');
    $('app-view').inert = false;
    if (state.user) ($(state.aboutReturnsTo || 'about-button') || $('about-button')).focus();
  }

  const updateChannelNote = (channel) =>
    channel === 'beta'
      ? 'Beta gets test builds marked with a Beta badge. The next stable release replaces the beta automatically.'
      : 'Stable gets normal releases only. Beta test builds are never offered here.';

  function renderAppearance(data) {
    const previous = state.appearance;
    state.appearance = data;
    const note = $('theme-note');
    const choices = $('theme-scheme');
    const automatic = $('theme-automatic');
    const autoSwitch = $('theme-auto-enabled');
    const themeList = $('theme-list');
    choices.replaceChildren();
    themeList.replaceChildren();
    automatic.hidden = true;
    if (data.forced && data.active) {
      note.textContent = `${data.active.label} is active ${data.active.period}. This theme is fixed for its period and cannot be turned off. Your saved colour scheme returns after the period.`;
      choices.hidden = true;
      autoSwitch.closest('.theme-auto-toggle').hidden = true;
      themeList.hidden = true;
    } else {
      choices.hidden = false;
      autoSwitch.closest('.theme-auto-toggle').hidden = false;
      themeList.hidden = false;
      autoSwitch.checked = data.auto_themes !== false;
      autoSwitch.disabled = false;
      if (!data.auto_themes) {
        note.textContent = 'Automatic themes are off. Only your saved colour scheme shows. Winter from 24 December to 5 January still applies and cannot be turned off.';
      } else if (data.active) {
        note.textContent = `${data.active.label} is active ${data.active.period}. Choose Amber or Classic to turn it off; your choice is saved.`;
      } else if (data.disabled) {
        note.textContent = `${data.disabled.label} is turned off for its period.`;
      } else {
        note.textContent = 'Choose Amber or Classic. Your colour scheme is saved for the app and web panel.';
      }
      for (const scheme of data.schemes || []) {
        const button = el('button', 'btn small', scheme.label);
        button.type = 'button';
        button.dataset.scheme = scheme.id;
        if (scheme.id === data.configured && !data.active) button.classList.add('primary');
        button.addEventListener('click', () => saveAppearance({ scheme: scheme.id }));
        choices.append(button);
      }
      if (data.disabled && data.auto_themes) {
        automatic.hidden = false;
        automatic.textContent = `Use ${data.disabled.label}`;
      }
      for (const theme of data.themes || []) {
        const label = el('label', 'theme-option small');
        const input = document.createElement('input');
        input.type = 'checkbox';
        input.checked = theme.enabled;
        input.disabled = !data.auto_themes;
        input.dataset.theme = theme.id;
        input.addEventListener('change', () =>
          saveAppearance({ theme: { id: theme.id, enabled: input.checked } })
        );
        label.append(input, document.createTextNode(`${theme.label} (${theme.period})`));
        themeList.append(label);
      }
    }
    $('theme-schedule').textContent = data.schedule ? `Automatic themes: ${data.schedule}.` : '';
    if (previous && previous.effective !== data.effective) {
      const link = document.querySelector('link[href^="/assets/panel.css"]');
      if (link) {
        link.href = `/assets/panel.css?theme=${encodeURIComponent(data.effective)}&t=${Date.now()}`;
      }
    }
  }

  async function saveAppearance(payload) {
    showAboutError('');
    try {
      const data = await api('/api/appearance', { method: 'POST', body: payload });
      renderAppearance(data);
    } catch (error) {
      if (error.status !== 401) showAboutError(error.message || 'Could not save the appearance.');
    }
  }

  async function loadAbout() {
    try {
      const data = await api('/api/about');
      renderPanelVersion(data);
      $('about-version').textContent = `Crafthost ${data.version}`;
      $('about-beta').hidden = !data.is_beta;
      const channelSelect = $('update-channel');
      channelSelect.value = data.channel === 'beta' ? 'beta' : 'stable';
      $('update-channel-note').textContent = updateChannelNote(channelSelect.value);
      if (data.appearance) renderAppearance(data.appearance);
      const container = $('about-notes');
      container.replaceChildren();
      for (const release of data.notes || []) {
        const section = el('section', 'about-release');
        section.append(el('h3', '', `Version ${release.version}`));
        const list = el('ul');
        for (const item of release.items || []) list.append(el('li', '', item));
        section.append(list);
        container.append(section);
      }
      if (!container.children.length) {
        container.append(el('p', 'muted small', 'No release notes are available for this build.'));
      }
    } catch (error) {
      if (error.status !== 401) showAboutError(error.message || 'Could not load the release notes.');
    }
  }

  $('about-button').addEventListener('click', () => openAbout(false));
  $('appearance-button').addEventListener('click', () => openAbout(true));
  $('about-close').addEventListener('click', closeAbout);
  $('about-done').addEventListener('click', closeAbout);
  $('about-modal').addEventListener('click', (event) => {
    if (event.target === $('about-modal')) closeAbout();
  });
  document.addEventListener('keydown', (event) => {
    if ($('about-modal').hidden) return;
    if (event.key === 'Escape') {
      event.preventDefault();
      closeAbout();
    }
  });
  $('theme-automatic').addEventListener('click', () => saveAppearance({ automatic: true }));
  $('theme-auto-enabled').addEventListener('change', (event) =>
    saveAppearance({ auto_themes: event.target.checked })
  );
  $('update-channel').addEventListener('change', async () => {
    const select = $('update-channel');
    const previous = select.value === 'beta' ? 'stable' : 'beta';
    select.disabled = true;
    $('update-result').hidden = true;
    $('update-result').replaceChildren();
    let saved = false;
    try {
      const data = await api('/api/update/channel', { method: 'POST', body: { channel: select.value } });
      select.value = data.channel === 'beta' ? 'beta' : 'stable';
      $('update-channel-note').textContent = updateChannelNote(select.value);
      saved = true;
    } catch (error) {
      select.value = previous;
      if (error.status !== 401) showAboutError(error.message || 'Could not save the update channel.');
    } finally {
      select.disabled = false;
    }
    // The old result and download list belong to the previous channel, so
    // check the newly saved channel at once.
    if (saved) $('update-check').click();
  });

  $('update-check').addEventListener('click', async () => {
    const button = $('update-check');
    const result = $('update-result');
    const focusTarget = document.activeElement;
    button.disabled = true;
    result.hidden = true;
    result.replaceChildren();
    result.classList.remove('is-error');
    try {
      const data = await api('/api/update');
      renderPanelUpdate(data);
      result.hidden = false;
      const channelLabel = data.channel === 'beta' ? ' (Beta channel)' : '';
      if (data.newer) {
        const latest = `${data.latest_version}${data.latest_is_beta ? ' (Beta)' : ''}`;
        result.append(el('span', '', `Crafthost ${latest} is available${channelLabel}. You have ${data.current_version}.`));
        const link = el('a', 'btn small primary', 'Download update');
        link.href = data.download_url;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        result.append(link);
      } else if (data.is_beta && data.channel !== 'beta') {
        result.append(el('span', '', `You are on the beta build Crafthost ${data.current_version}. No newer stable release is out yet.`));
      } else {
        result.append(el('span', '', `Crafthost ${data.current_version} is up to date${channelLabel}.`));
      }
      const downloads = Array.isArray(data.downloads) ? data.downloads : [];
      if (downloads.length) {
        const box = el('div', 'about-downloads');
        box.append(el('span', 'small muted', 'Newest files for every device'));
        for (const group of downloads) {
          const groupBox = el('div', 'about-download-group');
          groupBox.append(el('strong', '', `${group.platform} - v${group.version}`));
          for (const link of group.links || []) {
            const row = el('div', 'about-download-row');
            row.append(el('span', 'small muted', `${link.label}: ${link.file_name}`));
            const anchor = el('a', 'btn small', link.action);
            anchor.href = link.url;
            anchor.target = '_blank';
            anchor.rel = 'noopener noreferrer';
            row.append(anchor);
            groupBox.append(row);
          }
          box.append(groupBox);
        }
        result.append(box);
      }
    } catch (error) {
      if (error.status !== 401) {
        result.hidden = false;
        result.classList.add('is-error');
        result.append(el('span', '', error.message || 'Could not check for updates.'));
      }
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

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

  function canManageAccount(account) {
    if (!state.user || account.id === state.user.id) return false;
    if (state.user.role === 'Owner') return true;
    return state.user.role === 'Admin' && account.role === 'User';
  }

  function configureAccountCreateRoles() {
    const select = $('account-new-role');
    const allowed = state.user && state.user.role === 'Owner' ? ['User', 'Admin', 'Owner'] : ['User'];
    const current = select.value;
    select.replaceChildren(...allowed.map((role) => new Option(role, role)));
    select.value = allowed.includes(current) ? current : 'User';
  }

  function renderAccounts() {
    configureAccountCreateRoles();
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
      if (account.must_change_password) {
        statusCell.append(document.createTextNode(' '));
        statusCell.append(el('span', 'badge error', 'Must change password'));
      }
      row.append(statusCell);
      const passwordCell = el('td', '', account.password_set ? 'Set' : 'Not set');
      passwordCell.dataset.label = 'Password';
      row.append(passwordCell);
      const actionCell = el('td');
      actionCell.dataset.label = 'Action';
      if (canManageAccount(account)) {
        const actions = el('div', 'row-actions');
        const runAccountAction = (button, path, body, confirmText) => {
          button.addEventListener('click', async () => {
            if (confirmText && !window.confirm(confirmText)) return;
            button.disabled = true;
            try {
              await api(path, { method: 'POST', body });
              await loadAccounts();
            } catch (error) {
              if (error.status !== 401) showNotice(error.message, true);
              button.disabled = false;
            }
          });
        };
        if (state.user.role === 'Owner') {
          const roleSelect = el('select');
          roleSelect.setAttribute('aria-label', `Role for ${account.username}`);
          for (const role of ['User', 'Admin', 'Owner']) {
            const option = el('option', '', role);
            option.value = role;
            option.selected = role === account.role;
            roleSelect.append(option);
          }
          roleSelect.addEventListener('change', async () => {
            roleSelect.disabled = true;
            try {
              await api('/api/accounts/role', {
                method: 'POST',
                body: { id: account.id, role: roleSelect.value },
              });
              await loadAccounts();
            } catch (error) {
              if (error.status !== 401) showNotice(error.message, true);
              roleSelect.value = account.role;
              roleSelect.disabled = false;
            }
          });
          actions.append(roleSelect);
        }
        const rename = el('button', 'btn small', 'Rename');
        rename.type = 'button';
        rename.addEventListener('click', async () => {
          const name = window.prompt(`New display name for ${account.username}:`, account.username);
          if (name === null || name.trim() === account.username) return;
          rename.disabled = true;
          try {
            await api('/api/accounts/rename', {
              method: 'POST',
              body: { id: account.id, username: name.trim() },
            });
            await loadAccounts();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            rename.disabled = false;
          }
        });
        actions.append(rename);
        const reset = el('button', 'btn small', 'Reset password');
        reset.type = 'button';
        reset.addEventListener('click', async () => {
          const password = window.prompt(`New password for ${account.username} (at least 8 characters):`);
          if (password === null) return;
          reset.disabled = true;
          try {
            await api('/api/accounts/password', {
              method: 'POST',
              body: { id: account.id, password },
            });
            showNotice(`Password updated for ${account.username}. They must change it at the next sign-in.`);
            await loadAccounts();
          } catch (error) {
            if (error.status !== 401) showNotice(error.message, true);
            reset.disabled = false;
          }
        });
        actions.append(reset);
        const toggle = el('button', 'btn small', account.enabled ? 'Disable' : 'Enable');
        toggle.type = 'button';
        runAccountAction(toggle, '/api/accounts/disable', { id: account.id, disabled: account.enabled });
        actions.append(toggle);
        const remove = el('button', 'btn small danger', 'Delete');
        remove.type = 'button';
        runAccountAction(
          remove,
          '/api/accounts/delete',
          { id: account.id },
          `Delete the account ${account.username}? Its shares, sessions and API keys are removed too.`,
        );
        actions.append(remove);
        actionCell.append(actions);
      }
      row.append(actionCell);
      rows.append(row);
    }
    $('accounts-empty').hidden = state.accounts.length > 0;
  }

  async function loadAccount() {
    setFieldError('account-load-error', '');
    try {
      const data = await api('/api/account');
      state.account = data.account;
      state.roles = data.roles || state.roles;
    } catch (error) {
      if (error.status !== 401) setFieldError('account-load-error', error.message);
      return;
    }
    renderAccount();
    await loadApiKeys();
    await loadSessions();
    if (state.user && state.user.role === 'Owner') {
      await loadAccessTokens();
    } else {
      state.accessTokens = [];
      $('account-access-form').hidden = true;
    }
  }

  function renderAccount() {
    const account = state.account;
    if (!account) return;
    $('account-username').value = account.username;
    $('account-summary').textContent = `${account.username} · ${account.role} · created ${formatTime(account.created_at)} · last seen ${account.last_seen_at ? formatTime(account.last_seen_at) : 'never'}`;
    renderRoleHelp($('account-role-help'), state.roles);
    $('account-access-form').hidden = !(state.user && state.user.role === 'Owner');
    $('account-current-hint').textContent = account.must_change_password
      ? 'An administrator reset your password. Enter that password and choose a new one.'
      : account.password_set
        ? 'Enter your current password to change it.'
        : 'No password is set yet. Leave this empty and choose a new password.';
    const status = $('account-totp-status');
    $('account-totp-start').hidden = true;
    $('account-totp-setup').hidden = true;
    $('account-totp-enabled').hidden = true;
    $('account-totp-recovery').hidden = true;
    if (state.totpRecovery.length) {
      const recoveryList = $('account-totp-recovery-list');
      recoveryList.replaceChildren();
      for (const code of state.totpRecovery) recoveryList.append(el('li', '', code));
      $('account-totp-recovery').hidden = false;
    }
    $('account-totp-qr').replaceChildren();
    if (account.two_factor) {
      status.textContent = 'Two-factor sign-in is on. Sign-in requires a code from your authenticator app.';
      $('account-totp-enabled').hidden = false;
    } else if (state.totpSetup) {
      status.textContent = 'Two-factor sign-in is off. Finish setup below to turn it on.';
      $('account-totp-qr').innerHTML = state.totpSetup.qr_svg || '';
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
      info.append(el('div', 'muted', `Created ${formatTime(key.created_at)} · last used ${key.last_used_at ? formatTime(key.last_used_at) : 'never'} · expires ${key.expires_at ? formatTime(key.expires_at) : 'never'}`));
      item.append(info);
      const revoke = el('button', 'btn small', 'Revoke');
      revoke.type = 'button';
      revoke.dataset.focusKey = `api-key-revoke:${key.id}`;
      revoke.addEventListener('click', async () => {
        const focusTarget = document.activeElement;
        revoke.disabled = true;
        try {
          await api('/api/keys/revoke', { method: 'POST', body: { id: key.id } });
          await loadApiKeys();
          showAccountMessage('key', 'API key revoked.', false);
        } catch (error) {
          if (error.status !== 401) showAccountMessage('key', error.message, true);
          revoke.disabled = false;
        } finally {
          restoreSaveFocus(focusTarget, $('account-key-label'));
        }
      });
      item.append(revoke);
      list.append(item);
    }
  }

  async function loadAccessTokens() {
    if (!state.user || state.user.role !== 'Owner') return;
    try {
      const data = await api('/api/access');
      state.accessTokens = data.tokens || [];
    } catch (error) {
      if (error.status !== 401) showAccountMessage('access', error.message, true);
      return;
    }
    renderAccessTokens();
  }

  function renderAccessTokens() {
    const list = $('account-access-list');
    list.replaceChildren();
    for (const token of state.accessTokens) {
      const item = el('li');
      const info = el('div');
      info.append(el('strong', '', token.label));
      info.append(el('div', 'muted', `Created by ${token.created_by} · ${formatTime(token.created_at)} · last used ${token.last_used_at ? formatTime(token.last_used_at) : 'never'} · expires ${token.expires_at ? formatTime(token.expires_at) : 'never'}`));
      item.append(info);
      const revoke = el('button', 'btn small', 'Revoke');
      revoke.type = 'button';
      revoke.dataset.focusKey = `access-token-revoke:${token.id}`;
      revoke.addEventListener('click', async () => {
        if (!window.confirm(`Revoke remote access token ${token.label}? Phones and tunnels using it must enter another token.`)) return;
        const focusTarget = document.activeElement;
        revoke.disabled = true;
        try {
          await api('/api/access/revoke', { method: 'POST', body: { id: token.id } });
          await loadAccessTokens();
          showAccountMessage('access', 'Access token revoked.', false);
        } catch (error) {
          if (error.status !== 401) showAccountMessage('access', error.message, true);
          revoke.disabled = false;
        } finally {
          restoreSaveFocus(focusTarget, $('account-access-label'));
        }
      });
      item.append(revoke);
      list.append(item);
    }
  }

  async function loadSessions() {
    try {
      const data = await api('/api/sessions');
      state.sessions = data.sessions || [];
    } catch (error) {
      if (error.status !== 401) showAccountMessage('sessions', error.message, true);
      return;
    }
    renderSessions();
  }

  function renderSessions() {
    const list = $('account-session-list');
    list.replaceChildren();
    for (const session of state.sessions) {
      const item = el('li');
      const info = el('div');
      info.append(el('strong', '', `${session.username} · ${session.role}${session.current ? ' · this session' : ''}`));
      const device = session.user_agent ? ` · ${session.user_agent}` : '';
      info.append(el('div', 'muted', `${session.ip || 'local'} · ${session.via || 'Web panel'}${device} · signed in ${formatTime(session.created_at)} · last seen ${formatTime(session.last_seen_at)}`));
      item.append(info);
      const revoke = el('button', 'btn small', session.current ? 'Sign out' : 'End session');
      revoke.type = 'button';
      revoke.dataset.focusKey = `session-revoke:${session.id}`;
      revoke.addEventListener('click', async () => {
        const question = session.current
          ? 'End your current session? You must sign in again.'
          : `End the session of ${session.username} from ${session.ip || 'local'}?`;
        if (!window.confirm(question)) return;
        const focusTarget = document.activeElement;
        revoke.disabled = true;
        try {
          await api('/api/sessions/revoke', { method: 'POST', body: { id: session.id } });
          if (session.current) {
            showLogin();
            showLoginError('Your session was ended. Sign in again.');
            return;
          }
          await loadSessions();
          showAccountMessage('sessions', 'Session ended.', false);
        } catch (error) {
          if (error.status !== 401) showAccountMessage('sessions', error.message, true);
          revoke.disabled = false;
        } finally {
          restoreSaveFocus(focusTarget, $('account-username'));
        }
      });
      item.append(revoke);
      list.append(item);
    }
    $('account-sessions-empty').hidden = state.sessions.length > 0;
  }

  function auditFilterParams(format) {
    const params = new URLSearchParams();
    if (format) params.set('format', format);
    const user = $('audit-filter-user').value;
    const action = $('audit-filter-action').value;
    const range = $('audit-filter-range').value;
    if (user) params.set('user', user);
    if (action) params.set('action', action);
    if (range && range !== 'all') params.set('range', range);
    return params;
  }

  function renderAuditFilters() {
    const userSelect = $('audit-filter-user');
    const actionSelect = $('audit-filter-action');
    const chosenUser = userSelect.value;
    const chosenAction = actionSelect.value;
    userSelect.replaceChildren(new Option('All users', ''));
    for (const user of state.auditUsers) userSelect.append(new Option(user, user));
    userSelect.value = state.auditUsers.includes(chosenUser) ? chosenUser : '';
    actionSelect.replaceChildren(new Option('All actions', ''));
    for (const action of state.auditActions) {
      actionSelect.append(new Option(humanAction(action), action));
    }
    actionSelect.value = state.auditActions.includes(chosenAction) ? chosenAction : '';
  }

  async function loadAudit() {
    setFieldError('audit-error', '');
    const query = auditFilterParams().toString();
    const path = query ? `/api/audit?${query}` : '/api/audit';
    try {
      const data = await api(path);
      state.auditEntries = data.entries || [];
      if (!query) {
        state.auditUsers = [...new Set(state.auditEntries.map((entry) => entry.actor))].sort();
        state.auditActions = [...new Set(state.auditEntries.map((entry) => entry.action))].sort();
        renderAuditFilters();
      }
    } catch (error) {
      if (error.status === 401) return;
      setFieldError('audit-error', error.message);
      return;
    }
    renderAudit();
  }

  function exportAudit(format) {
    const params = auditFilterParams(format);
    window.location.href = `/api/audit/export?${params.toString()}`;
  }

  function humanAction(action) {
    const text = String(action || '').replace(/_/g, ' ');
    return text.charAt(0).toUpperCase() + text.slice(1);
  }

  function renderAudit() {
    const rows = $('audit-rows');
    rows.replaceChildren();
    const filtering = $('audit-filter-user').value
      || $('audit-filter-action').value
      || $('audit-filter-range').value !== 'all';
    $('audit-empty').textContent = filtering
      ? 'No entries match these filters.'
      : 'No audit entries yet.';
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
  function showAccountCreateMessage(message, isError) {
    $('account-create-error').hidden = isError !== true || !message;
    $('account-create-error').textContent = isError ? message : '';
    $('account-create-success').hidden = isError === true || !message;
    $('account-create-success').textContent = isError ? '' : message;
  }

  $('account-create-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountCreateMessage('', false);
    const button = $('account-create-submit');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const data = await api('/api/accounts', {
        method: 'POST',
        body: {
          username: $('account-new-username').value.trim(),
          role: $('account-new-role').value,
          password: $('account-create-password').value,
        },
      });
      $('account-new-username').value = '';
      $('account-create-password').value = '';
      showAccountCreateMessage(`Account ${data.account.username} added.`, false);
      await loadAccounts();
    } catch (error) {
      if (error.status !== 401) showAccountCreateMessage(error.message, true);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });
  $('accounts-refresh').addEventListener('click', loadAccounts);
  $('audit-refresh').addEventListener('click', loadAudit);
  $('audit-filter-user').addEventListener('change', loadAudit);
  $('audit-filter-action').addEventListener('change', loadAudit);
  $('audit-filter-range').addEventListener('change', loadAudit);
  $('audit-clear-filters').addEventListener('click', () => {
    $('audit-filter-user').value = '';
    $('audit-filter-action').value = '';
    $('audit-filter-range').value = 'all';
    loadAudit();
  });
  $('audit-export-csv').addEventListener('click', () => exportAudit('csv'));
  $('audit-export-json').addEventListener('click', () => exportAudit('jsonl'));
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
      state.totpRecovery = [];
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
    state.totpRecovery = [];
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
      state.totpRecovery = data.recovery_codes || [];
      $('account-totp-code').value = '';
      renderAccount();
      showAccountMessage('totp', 'Two-factor sign-in is on. Save the recovery codes shown above; each works once.', false);
      $('account-totp-status').focus({ preventScroll: true });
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
      state.totpRecovery = [];
      $('account-totp-disable-password').value = '';
      $('account-totp-disable-code').value = '';
      renderAccount();
      showAccountMessage('totp', 'Two-factor sign-in is off.', false);
      $('account-totp-status').focus({ preventScroll: true });
    } catch (error) {
      if (error.status !== 401) showAccountMessage('totp', error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('account-access-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('access', '', false);
    const button = $('account-access-submit');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const expiresValue = $('account-access-expires').value;
      const expiresAt = expiresValue
        ? Math.floor(new Date(`${expiresValue}T23:59:59Z`).getTime() / 1000)
        : null;
      const data = await api('/api/access/token', {
        method: 'POST',
        body: { label: $('account-access-label').value.trim(), expires_at: expiresAt },
      });
      $('account-access-token').textContent = data.raw;
      $('account-access-created').hidden = false;
      $('account-access-label').value = '';
      $('account-access-expires').value = '';
      await loadAccessTokens();
      showAccountMessage('access', 'Access token created. Copy it now; it is shown once.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('access', error.message, true);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });
  $('account-access-copy').addEventListener('click', async () => {
    const text = $('account-access-token').textContent;
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      showAccountMessage('access', 'Token copied.', false);
    } catch (_) {
      showAccountMessage('access', 'Select and copy the token text manually.', true);
    }
  });
  $('account-sessions-form').addEventListener('submit', (event) => event.preventDefault());
  $('invite-accept-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const code = $('invite-accept-code').value.trim();
    const errorBox = $('invite-accept-error');
    const successBox = $('invite-accept-success');
    errorBox.hidden = true;
    errorBox.textContent = '';
    successBox.hidden = true;
    successBox.textContent = '';
    if (!code) {
      errorBox.textContent = 'Enter an invite code.';
      errorBox.hidden = false;
      return;
    }
    const button = $('invite-accept-submit');
    button.disabled = true;
    try {
      const view = await api('/api/invites/accept', { method: 'POST', body: { code } });
      $('invite-accept-code').value = '';
      successBox.textContent = `You now have ${view.role_label} access to ${view.server_name}.`;
      successBox.hidden = false;
      state.selectedId = null;
      await loadServers();
      await loadNodes();
      if (view.server_id) selectServer(view.server_id);
      showNotice(`Invite accepted: ${view.role_label} on ${view.server_name}.`);
    } catch (error) {
      if (error.status !== 401) {
        errorBox.textContent = error.message;
        errorBox.hidden = false;
      }
    } finally {
      button.disabled = false;
    }
  });
  $('account-key-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('key', '', false);
    const button = $('account-key-submit');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const expiresValue = $('account-key-expires').value;
      const expiresAt = expiresValue
        ? Math.floor(new Date(`${expiresValue}T23:59:59Z`).getTime() / 1000)
        : null;
      const data = await api('/api/keys', {
        method: 'POST',
        body: { label: $('account-key-label').value.trim(), expires_at: expiresAt },
      });
      $('account-key-token').textContent = data.token;
      $('account-key-created').hidden = false;
      $('account-key-label').value = '';
      $('account-key-expires').value = '';
      await loadApiKeys();
      showAccountMessage('key', 'API key created.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('key', error.message, true);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });
  $('account-new-password').addEventListener('input', updatePasswordHint);
  $('account-name-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    showAccountMessage('name', '', false);
    const button = $('account-name-submit');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const data = await api('/api/account', {
        method: 'POST',
        body: { username: $('account-username').value.trim() },
      });
      state.account = data.account;
      if (state.user) state.user.username = data.account.username;
      renderWho();
      renderAccount();
      showAccountMessage('name', 'Display name saved.', false);
    } catch (error) {
      if (error.status !== 401) showAccountMessage('name', error.message, true);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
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
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const data = await api('/api/account', {
        method: 'POST',
        body: { current_password: current, new_password: next },
      });
      state.account = data.account;
      if (state.user) state.user.must_change_password = !!data.account.must_change_password;
      $('account-current-password').value = '';
      $('account-new-password').value = '';
      $('account-confirm-password').value = '';
      $('password-change-banner').hidden = !state.account.must_change_password;
      updatePasswordHint();
      renderAccount();
      showAccountMessage('password', 'Password changed. Use it next time you sign in.', false);
      if (state.user && !state.user.must_change_password) {
        await loadServers();
        await loadNodes();
      }
    } catch (error) {
      if (error.status !== 401) showAccountMessage('password', error.message, true);
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });

  $('overview-update-button').addEventListener('click', async () => {
    const server = currentServer();
    const info = state.serverUpdate;
    if (!server || !info || info.kind !== 'build') return;
    if (!window.confirm(`Install ${info.software} build ${info.latest_build}? Crafthost writes a safety backup first and keeps every plugin and world.`)) return;
    const button = $('overview-update-button');
    button.disabled = true;
    try {
      const result = await api(`/api/servers/${encodeURIComponent(server.id)}/update`, { method: 'POST' });
      showNotice(`Server updated to the latest ${info.software} build. Safety backup: ${result.backup || 'written'}.`);
      await loadServers();
      await loadOverview();
      loadNotifications();
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    } finally {
      button.disabled = false;
    }
  });
  $('notifications-button').addEventListener('click', async () => {
    $('notifications-modal').hidden = false;
    $('notifications-settings-error').hidden = true;
    $('notifications-settings-success').hidden = true;
    await loadNotifications();
    $('notifications-close').focus();
  });
  $('notifications-close').addEventListener('click', () => {
    $('notifications-modal').hidden = true;
  });
  $('notifications-modal').addEventListener('click', (event) => {
    if (event.target === $('notifications-modal')) $('notifications-modal').hidden = true;
  });
  $('notifications-read').addEventListener('click', async () => {
    try {
      const data = await api('/api/notifications/read', { method: 'POST' });
      renderNotifications(data);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  });
  $('notifications-clear').addEventListener('click', async () => {
    if (!window.confirm('Remove all notifications? This cannot be undone.')) return;
    try {
      const data = await api('/api/notifications/clear', { method: 'POST' });
      renderNotifications(data);
    } catch (error) {
      if (error.status !== 401) showNotice(error.message, true);
    }
  });
  $('notifications-settings-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    $('notifications-settings-error').hidden = true;
    $('notifications-settings-success').hidden = true;
    const button = $('notifications-settings-save');
    const focusTarget = document.activeElement;
    button.disabled = true;
    try {
      const data = await api('/api/notifications/settings', {
        method: 'POST',
        body: {
          in_app: $('notify-in-app').checked,
          discord_enabled: $('notify-discord').checked,
          discord_webhook: $('notify-discord-webhook').value.trim(),
          email_enabled: $('notify-email').checked,
          email_to: $('notify-email-to').value.trim(),
        },
      });
      if (state.notifications) state.notifications.settings = data.settings;
      $('notifications-settings-success').textContent = 'Notification settings saved. Discord posts new alerts while the panel or desktop app is open; e-mail is not sent yet.';
      $('notifications-settings-success').hidden = false;
    } catch (error) {
      if (error.status !== 401) {
        $('notifications-settings-error').textContent = error.message;
        $('notifications-settings-error').hidden = false;
      }
    } finally {
      button.disabled = false;
      restoreSaveFocus(focusTarget, button);
    }
  });
  $('notifications-settings-test').addEventListener('click', async () => {
    $('notifications-settings-error').hidden = true;
    $('notifications-settings-success').hidden = true;
    const button = $('notifications-settings-test');
    button.disabled = true;
    try {
      await api('/api/notifications/test', { method: 'POST' });
      $('notifications-settings-success').textContent = 'Test message sent to Discord.';
      $('notifications-settings-success').hidden = false;
    } catch (error) {
      if (error.status !== 401) {
        $('notifications-settings-error').textContent = error.message;
        $('notifications-settings-error').hidden = false;
      }
    } finally {
      button.disabled = false;
    }
  });
  setInterval(() => {
    if (state.user && !state.user.must_change_password && !document.hidden) loadNotifications();
  }, 20000);

  checkSession();
})();

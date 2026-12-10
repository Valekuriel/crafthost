/* Crafthost UI mockup — routing, tabs and the cheap real interactions. */
(() => {
  "use strict";

  const $ = (selector, root = document) => root.querySelector(selector);
  const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));
  const TABS = ["console", "players", "mods", "files", "backups", "settings", "join"];
  const stage = $("#stage");

  let lastBase = "#/servers";
  let appReturn = "#/servers";
  let newReturn = "#/servers";
  let previousRoute = "";

  const titles = {
    servers: "Servers",
    empty: "No servers yet",
    console: "Console",
    players: "Players",
    mods: "Mods & Plugins",
    files: "Files",
    backups: "Backups",
    settings: "Settings",
    join: "Test join",
    "app-settings": "App settings",
    "new-server": "New server",
  };

  function partsOf(hash) {
    return (hash || "").replace(/^#\/?/, "").split("/").filter(Boolean);
  }

  function isServerHash(hash) {
    const parts = partsOf(hash);
    return parts[0] === "server" && TABS.includes(parts[1]);
  }

  function activateBase(hash) {
    const parts = partsOf(hash);
    const serverView = isServerHash(hash);
    const empty = parts[0] === "empty";

    $("#screen-server").classList.toggle("is-active", serverView);
    $("#screen-empty").classList.toggle("is-active", empty);
    $("#screen-servers").classList.toggle("is-active", !serverView && !empty);
    document.body.classList.toggle("is-empty", empty);
    $(".side-count").textContent = empty ? "0" : "2";
    $(".nav-count").textContent = empty ? "0" : "2";

    if (serverView) {
      const tab = parts[1];
      $$(".tab").forEach((button) => {
        const active = button.dataset.tab === tab;
        button.classList.toggle("is-active", active);
        if (active) button.setAttribute("aria-current", "page");
        else button.removeAttribute("aria-current");
      });
      $$(".panel").forEach((panel) => {
        panel.classList.toggle("is-active", panel.dataset.panel === tab);
      });
    }

    $(".nav-home").classList.toggle("is-active", !serverView && !empty);
    $(".server-tab").classList.toggle("is-active", serverView);
  }

  function render() {
    const hash = location.hash || "#/servers";
    const parts = partsOf(hash);
    const route = parts[0] || "servers";
    const overlay = route === "app-settings" || route === "new-server";
    const base = route === "app-settings" ? lastBase : route === "new-server" ? "#/servers" : hash;

    if (!overlay) lastBase = hash;

    activateBase(base);

    const settingsOpen = route === "app-settings";
    const newOpen = route === "new-server";
    const settingsLayer = $("#appSettingsOverlay");
    const newLayer = $("#newServerOverlay");

    settingsLayer.classList.toggle("is-open", settingsOpen);
    settingsLayer.setAttribute("aria-hidden", String(!settingsOpen));
    newLayer.classList.toggle("is-open", newOpen);
    newLayer.setAttribute("aria-hidden", String(!newOpen));

    if (!settingsOpen && route !== previousRoute) stage.scrollTop = 0;
    if (settingsOpen) stage.scrollTop = 0;
    previousRoute = route;

    const baseParts = partsOf(base);
    let title = titles[route] || "Crafthost";
    if (route === "server") title = titles[parts[1]] || "Server";
    document.title = "Crafthost — " + title + (baseParts[0] === "empty" ? " · preview" : "");

    if (newOpen) {
      const nameInput = $("#newServerForm input[aria-label='Server name']");
      if (nameInput) nameInput.focus({ preventScroll: true });
    }
  }

  function openAppSettings() {
    const hash = location.hash || "#/servers";
    if (hash !== "#/app-settings") appReturn = hash;
    location.hash = "#/app-settings";
  }

  function closeAppSettings() {
    location.hash = appReturn || "#/servers";
  }

  function openNewServer() {
    const hash = location.hash || "#/servers";
    if (hash !== "#/new-server" && hash !== "#/app-settings") newReturn = hash;
    location.hash = "#/new-server";
  }

  function closeNewServer() {
    location.hash = newReturn || "#/servers";
  }

  function focusOfflineCard() {
    const card = $(".library-card.is-offline");
    if (!card) return;
    card.scrollIntoView({ block: "center", behavior: "smooth" });
    card.classList.add("is-focused");
    window.setTimeout(() => card.classList.remove("is-focused"), 1400);
  }

  let toastTimer = 0;
  function toast(text) {
    const element = $("#toast");
    element.textContent = text;
    element.classList.add("show");
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => element.classList.remove("show"), 3800);
  }

  function copyText(text) {
    const done = () => toast("Copied: " + text);
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(text).then(done).catch(() => fallbackCopy(text, done));
    } else {
      fallbackCopy(text, done);
    }
  }

  function fallbackCopy(text, done) {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    try {
      document.execCommand("copy");
      done();
    } catch {
      toast("Copy is blocked by the browser. Select the text and press Ctrl+C.");
    }
    area.remove();
  }

  function stamp() {
    const now = new Date();
    return [now.getHours(), now.getMinutes(), now.getSeconds()]
      .map((part) => String(part).padStart(2, "0"))
      .join(":");
  }

  function updateConsoleCount() {
    const count = $$("#consoleLog .log").length;
    $("#consoleLineCount").textContent = count + (count === 1 ? " line" : " lines");
  }

  function appendCommand(command) {
    const clean = command.trim();
    if (!clean) return;
    const log = $("#consoleLog");
    const row = document.createElement("div");
    row.className = "log";
    const time = document.createElement("span");
    time.className = "time";
    time.textContent = stamp();
    const level = document.createElement("span");
    level.className = "lvl cmd";
    level.textContent = "CMD";
    const message = document.createElement("span");
    message.className = "msg";
    message.textContent = "> " + clean;
    row.append(time, level, message);
    log.append(row);
    log.scrollTop = log.scrollHeight;
    updateConsoleCount();
    toast("Mockup only — the command is echoed in the console, but no server runs here.");
  }

  // ----------------------------------------------------------- navigation
  document.addEventListener("click", (event) => {
    const mock = event.target.closest("[data-mock]");
    if (mock) {
      toast("Mockup only — " + mock.dataset.mock);
      return;
    }

    const copy = event.target.closest("[data-copy]");
    if (copy) {
      copyText(copy.dataset.copy);
      return;
    }

    if (event.target.closest("[data-copy-console]")) {
      const text = $$("#consoleLog .msg").map((line) => line.textContent).join("\n");
      copyText(text);
      return;
    }

    if (event.target.closest("[data-open-new]")) {
      openNewServer();
      return;
    }

    if (event.target.closest("[data-close-new-server]")) {
      closeNewServer();
      return;
    }

    if (event.target.closest("[data-close-app-settings]")) {
      closeAppSettings();
      return;
    }

    if (event.target.closest("[data-focus-offline]")) {
      event.preventDefault();
      if (location.hash !== "#/servers") {
        location.hash = "#/servers";
        window.setTimeout(focusOfflineCard, 80);
      } else {
        focusOfflineCard();
      }
      return;
    }

    if (event.target.closest("[data-open-server]")) {
      location.hash = "#/server/console";
      return;
    }

    if (event.target.closest("[data-open-join]")) {
      location.hash = "#/server/join";
      return;
    }

    if (event.target.closest("#openAppSettings")) {
      openAppSettings();
      return;
    }

    if (event.target.closest("#newServerButton")) {
      openNewServer();
      return;
    }

    if (event.target.closest("#runtimesChip")) {
      toast("Mockup only — the desktop app opens the Java runtimes panel and lists each runtime with its size, users and a delete action.");
      return;
    }

    if (event.target.closest("#importButton")) {
      toast("Mockup only — the desktop app opens a folder picker and detects the server jar inside.");
      return;
    }

    const tab = event.target.closest(".tab");
    if (tab) {
      location.hash = "#/server/" + tab.dataset.tab;
      return;
    }

    const quick = event.target.closest("[data-command]");
    if (quick) {
      appendCommand(quick.dataset.command);
      return;
    }

    if (event.target.closest("#consoleSend")) {
      appendCommand($("#consoleInput").value);
      $("#consoleInput").value = "";
      return;
    }

    if (event.target.closest("#clearConsole")) {
      $("#consoleLog").replaceChildren();
      updateConsoleCount();
      return;
    }

    const fileRow = event.target.closest("#fileRows tr");
    if (fileRow) {
      $$("#fileRows tr").forEach((row) => row.classList.toggle("is-selected", row === fileRow));
      $$(".needs-selection").forEach((button) => { button.disabled = false; });
      $("#selectionLabel").textContent = fileRow.dataset.name;
      return;
    }
  });

  window.addEventListener("hashchange", render);

  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      if (location.hash === "#/new-server") {
        event.preventDefault();
        closeNewServer();
      } else if (location.hash === "#/app-settings") {
        event.preventDefault();
        closeAppSettings();
      }
    }
    if (event.key === "Enter" && event.target === $("#consoleInput")) {
      event.preventDefault();
      appendCommand($("#consoleInput").value);
      $("#consoleInput").value = "";
    }
  });

  // ----------------------------------------------------------- mod filter
  $("#modSearch").addEventListener("input", () => {
    const query = $("#modSearch").value.trim().toLowerCase();
    let installed = 0;
    let results = 0;

    $$("#installedList [data-mod-row]").forEach((row) => {
      const text = (row.dataset.name + " " + row.textContent).toLowerCase();
      const hit = !query || text.includes(query);
      row.hidden = !hit;
      if (hit) installed += 1;
    });

    $$("#searchResults [data-result]").forEach((row) => {
      const text = (row.dataset.name + " " + row.textContent).toLowerCase();
      const hit = !query || text.includes(query);
      row.hidden = !hit;
      if (hit) results += 1;
    });

    $("#installedCount").textContent = String(installed);
    $("#installedEmpty").hidden = installed !== 0;
    $("#resultsEmpty").hidden = results !== 0;
  });

  // ----------------------------------------------------------- settings
  $("#proModeSwitch").addEventListener("change", (event) => {
    const on = event.target.checked;
    $("#proDetails").hidden = !on;
    toast(on
      ? "Pro mode is on in this preview. The desktop app now asks you for the jar, folder and launch command instead of choosing them."
      : "Pro mode is off in this preview. Crafthost chooses and updates the jar again.");
  });

  function updateRangeFill(input) {
    const min = Number(input.min || 0);
    const max = Number(input.max || 100);
    const value = Number(input.value);
    const percent = max > min ? ((value - min) / (max - min)) * 100 : 0;
    input.style.setProperty("--fill", percent.toFixed(2) + "%");
  }

  function bindRange(inputSelector, labelSelector) {
    const input = $(inputSelector);
    const label = $(labelSelector);
    updateRangeFill(input);
    input.addEventListener("input", () => {
      label.textContent = input.value + " MB";
      updateRangeFill(input);
    });
  }
  bindRange("#maxMem", "#maxMemLabel");
  bindRange("#initMem", "#initMemLabel");
  bindRange("#newMem", "#newMemLabel");

  $$(".mini-switch input").forEach((input) => {
    input.addEventListener("change", () => {
      // The real app refuses file changes while the server runs, so the
      // switch returns to its saved state and only the reason is shown.
      input.checked = !input.checked;
      toast("Stop the server before changing plugins or mods.");
    });
  });

  // ----------------------------------------------------------- dialogs
  $("#newServerForm").addEventListener("submit", (event) => {
    event.preventDefault();
    $("#newServerNote").hidden = false;
    toast("Mockup only — this form does not create a server. The desktop app downloads and verifies the jar first.");
  });

  $("#newInviteToggle").addEventListener("change", (event) => {
    $("#newInviteOptions").hidden = !event.target.checked;
  });

  $("#inviteJoinToggle").addEventListener("change", (event) => {
    const card = event.target.closest(".card");
    $$(".radio-row, .public-box", card).forEach((element) => {
      element.hidden = !event.target.checked;
    });
  });

  // ----------------------------------------------------------- boot
  if (!location.hash) {
    history.replaceState(null, "", "#/servers");
  }
  updateConsoleCount();
  render();
})();

"use strict";

const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const AVATAR_COLORS = ["#5865f2", "#eb459e", "#57f287", "#fee75c", "#ed4245", "#9b59b6", "#e67e22", "#1abc9c"];

let settings = null;
let status = null;
let panelProxyId = null;
let editingProxyId = null;

function formatBytes(n) {
  if (!n) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let i = 0, value = n;
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i += 1; }
  return `${value.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}
function formatUptime(seconds) {
  const h = Math.floor(seconds / 3600), m = Math.floor((seconds % 3600) / 60), s = seconds % 60;
  return h > 0 ? `${h}h ${m}m` : m > 0 ? `${m}m ${s}s` : `${s}s`;
}
function escapeHtml(text) {
  return String(text ?? "").replace(/[&<>"']/g, (c) => ({
    "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
  }[c]));
}
function newId() {
  return `proxy-${Date.now().toString(36)}-${Math.floor(Math.random() * 1e6).toString(36)}`;
}
function proxyLink(entry) {
  let link = `tcpr://proxy?server=${encodeURIComponent(entry.address)}&port=${entry.port}&secret=${encodeURIComponent(entry.secret)}`;
  if (entry.name) link += `&name=${encodeURIComponent(entry.name)}`;
  return link;
}
function parseProxyLink(link) {
  const match = link.trim().match(/^(?:tcpr:\/\/proxy\/?|https:\/\/tauricord\.app\/proxy)\?(.+)$/);
  if (!match) throw new Error("Not a valid tcpr:// proxy link.");
  const params = new URLSearchParams(match[1]);
  const entry = {
    id: newId(),
    name: params.get("name") || params.get("server") || "",
    address: params.get("server") || params.get("host") || "",
    port: Number(params.get("port")) || 28443,
    secret: params.get("secret") || "",
    protocol: "tcpr",
    auto_reconnect: true,
    last_ping_ms: null,
  };
  if (!entry.address || !entry.secret) throw new Error("Link is missing server or secret.");
  return entry;
}

// ---- navigation ------------------------------------------------------
function gotoPage(page) {
  document.querySelectorAll(".rail-item").forEach((n) =>
    n.classList.toggle("active", n.dataset.page === page));
  document.querySelectorAll(".channel").forEach((n) =>
    n.classList.toggle("active", n.dataset.page === page));
  document.querySelectorAll(".page").forEach((p) =>
    p.classList.toggle("active", p.id === `page-${page}`));
  // Discord is embedded in this same window: show it on the Discord
  // page, hide it so shell pages (proxy, settings, ...) are visible.
  invoke("set_discord_visible", { visible: page === "discord" }).catch(() => {});
  refresh();
}
document.querySelectorAll("[data-page]").forEach((el) =>
  el.addEventListener("click", () => gotoPage(el.dataset.page)));
document.querySelectorAll("[data-goto]").forEach((el) =>
  el.addEventListener("click", () => gotoPage(el.dataset.goto)));

// ---- window controls ---------------------------------------------------
$("titlebar-discord").addEventListener("click", () => gotoPage("discord"));
$("titlebar-proxy").addEventListener("click", () => gotoPage("proxy"));
$("titlebar-settings").addEventListener("click", () => gotoPage("settings"));
$("win-min").addEventListener("click", () => invoke("window_minimize"));
$("win-max").addEventListener("click", () => invoke("window_toggle_maximize"));
$("win-close").addEventListener("click", () => invoke("window_close"));

// ---- fonts ---------------------------------------------------------------
function applyFont() {
  if (!settings) return;
  const families = {
    inter: '"Inter", sans-serif',
    vazirmatn: '"Vazirmatn", sans-serif',
    jetbrainsmono: '"JetBrains Mono", monospace',
  };
  document.documentElement.style.setProperty("--font", families[settings.font_family] || families.inter);
  document.documentElement.style.setProperty("--font-size", `${settings.font_size || 15}px`);
  $("font-family").value = settings.font_family || "inter";
  $("font-size").value = settings.font_size || 15;
  $("font-size-label").textContent = settings.font_size || 15;
}
$("font-family").addEventListener("change", () => {
  settings.font_family = $("font-family").value;
  applyFont();
  applyExtras();
});
$("font-size").addEventListener("input", () => {
  settings.font_size = Number($("font-size").value);
  applyFont();
  applyExtras();
});

// ---- settings persistence --------------------------------------------------
async function persist(messageElement) {
  try {
    const message = await invoke("save_settings", { settings });
    if (messageElement) messageElement.textContent = message;
    return true;
  } catch (error) {
    if (messageElement) messageElement.textContent = `Error: ${error}`;
    return false;
  } finally {
    refresh();
  }
}

// ---- proxy list --------------------------------------------------------------
function pingBadge(entry) {
  if (entry.last_ping_ms == null) return `<span class="ping-badge">— ms</span>`;
  const ms = entry.last_ping_ms;
  const cls = ms < 150 ? "ping-good" : ms < 400 ? "ping-mid" : "ping-bad";
  return `<span class="ping-badge ${cls}">${ms} ms</span>`;
}

function renderProxies() {
  const list = $("proxy-list");
  const proxies = settings.proxies || [];
  $("proxy-count").textContent = proxies.length ? `${proxies.length} saved` : "";
  $("proxy-empty").classList.toggle("hidden", proxies.length > 0);

  const active = proxies.find((p) => p.id === settings.active_proxy_id);
  const master = $("proxy-master");
  if (settings.proxy_enabled && active) {
    master.innerHTML = `
      <div class="master-icon"><svg><use href="#i-shield"/></svg></div>
      <div class="grow">
        <div class="card-title" style="margin:0">Connected via ${escapeHtml(active.name || active.address)}</div>
        <div class="muted small">${escapeHtml(active.address)}:${active.port} · TCPR · ${escapeHtml(status?.bridge_status || "")}</div>
      </div>
      <button id="master-disconnect" class="btn-secondary">Disconnect</button>`;
    $("master-disconnect").addEventListener("click", disconnectProxy);
  } else {
    master.innerHTML = `
      <div class="master-icon off"><svg><use href="#i-globe"/></svg></div>
      <div class="grow">
        <div class="card-title" style="margin:0">Direct connection</div>
        <div class="muted small">Discord is not using a proxy. Tap a proxy below to connect, like Telegram.</div>
      </div>`;
  }

  list.innerHTML = proxies.map((entry, index) => {
    const connected = settings.proxy_enabled && entry.id === settings.active_proxy_id;
    const initial = escapeHtml((entry.name || entry.address || "?").trim().charAt(0).toUpperCase());
    const color = AVATAR_COLORS[index % AVATAR_COLORS.length];
    return `
    <button class="proxy-row ${connected ? "connected" : ""}" data-proxy-id="${escapeHtml(entry.id)}">
      <span class="proxy-avatar" style="background:${color}">${initial}</span>
      <span class="proxy-meta">
        <span class="proxy-name">${escapeHtml(entry.name || entry.address)}
          ${connected ? `<span class="connected-tag"><svg><use href="#i-check"/></svg>Connected</span>` : ""}
        </span>
        <span class="proxy-addr">${escapeHtml(entry.address)}:${entry.port} · TCPR</span>
      </span>
      ${pingBadge(entry)}
    </button>`;
  }).join("");
  list.querySelectorAll("[data-proxy-id]").forEach((row) =>
    row.addEventListener("click", () => openProxyPanel(row.dataset.proxyId)));
}

function findProxy(id) {
  return (settings.proxies || []).find((p) => p.id === id);
}

// ---- Telegram-style proxy panel ------------------------------------------------
function openProxyPanel(id) {
  const entry = findProxy(id);
  if (!entry) return;
  panelProxyId = id;
  const connected = settings.proxy_enabled && settings.active_proxy_id === id;
  $("panel-name").textContent = entry.name || entry.address;
  $("panel-address").textContent = `${entry.address}:${entry.port}`;
  $("panel-ping").textContent = entry.last_ping_ms == null ? "Not measured" : `${entry.last_ping_ms} ms`;
  $("panel-status").textContent = connected ? (status?.bridge_status || "Connected") : "Not connected";
  $("panel-reconnect").textContent = entry.auto_reconnect ? "On" : "Off";
  $("panel-message").textContent = "";
  const connectBtn = $("panel-connect");
  connectBtn.textContent = connected ? "Disconnect" : "Connect to proxy";
  connectBtn.className = connected ? "btn-secondary btn-block" : "btn-primary btn-block";
  $("proxy-panel-overlay").classList.remove("hidden");
}
function closeProxyPanel() {
  $("proxy-panel-overlay").classList.add("hidden");
  panelProxyId = null;
}
$("panel-close").addEventListener("click", closeProxyPanel);
$("proxy-panel-overlay").addEventListener("click", (e) => {
  if (e.target === e.currentTarget) closeProxyPanel();
});

$("panel-connect").addEventListener("click", async () => {
  const entry = findProxy(panelProxyId);
  if (!entry) return;
  const connected = settings.proxy_enabled && settings.active_proxy_id === entry.id;
  $("panel-message").textContent = connected ? "Disconnecting…" : "Connecting…";
  try {
    const message = connected
      ? await invoke("disconnect_proxy")
      : await invoke("connect_proxy", { id: entry.id });
    settings = await invoke("get_settings");
    $("panel-message").textContent = message;
    renderProxies();
    refresh();
    setTimeout(() => { closeProxyPanel(); gotoPage("discord"); }, 650);
  } catch (error) {
    $("panel-message").textContent = `Error: ${error}`;
  }
});

async function disconnectProxy() {
  try {
    await invoke("disconnect_proxy");
    settings = await invoke("get_settings");
  } catch (_) { /* status refresh will show it */ }
  renderProxies();
  refresh();
}

$("panel-ping-btn").addEventListener("click", async () => {
  const entry = findProxy(panelProxyId);
  if (!entry) return;
  $("panel-ping").textContent = "Pinging…";
  try {
    const ms = await invoke("ping_proxy", { entry });
    entry.last_ping_ms = ms;
    $("panel-ping").textContent = `${ms} ms`;
    await persist(null);
    renderProxies();
  } catch (error) {
    $("panel-ping").textContent = "Failed";
    $("panel-message").textContent = `Ping failed: ${error}`;
  }
});

$("panel-copy").addEventListener("click", async () => {
  const entry = findProxy(panelProxyId);
  if (!entry) return;
  try {
    await navigator.clipboard.writeText(proxyLink(entry));
    $("panel-message").textContent = "Proxy link copied. Anyone with it can use this proxy.";
  } catch (_) {
    $("panel-message").textContent = proxyLink(entry);
  }
});

$("panel-edit").addEventListener("click", () => {
  const entry = findProxy(panelProxyId);
  closeProxyPanel();
  if (entry) openProxyForm(entry);
});

$("panel-delete").addEventListener("click", async () => {
  const entry = findProxy(panelProxyId);
  if (!entry) return;
  if (!confirm(`Delete proxy "${entry.name || entry.address}"?`)) return;
  const wasActive = settings.active_proxy_id === entry.id;
  settings.proxies = settings.proxies.filter((p) => p.id !== entry.id);
  if (wasActive) {
    settings.active_proxy_id = settings.proxies[0]?.id ?? null;
    settings.proxy_enabled = false;
  }
  closeProxyPanel();
  await persist(null);
  renderProxies();
});

// ---- add / edit form -------------------------------------------------------------
function openProxyForm(entry) {
  editingProxyId = entry?.id ?? null;
  $("form-title").textContent = entry ? "Edit proxy" : "Add proxy";
  $("form-name").value = entry?.name || "";
  $("form-address").value = entry?.address || "";
  $("form-port").value = entry?.port || 28443;
  $("form-secret").value = entry?.secret || "";
  $("form-reconnect").checked = entry?.auto_reconnect !== false;
  $("form-message").textContent = "";
  $("proxy-form-overlay").classList.remove("hidden");
}
function closeProxyForm() {
  $("proxy-form-overlay").classList.add("hidden");
  editingProxyId = null;
}
function readProxyForm() {
  return {
    id: editingProxyId || newId(),
    name: $("form-name").value.trim(),
    address: $("form-address").value.trim(),
    port: Number($("form-port").value) || 28443,
    secret: $("form-secret").value,
    protocol: "tcpr",
    auto_reconnect: $("form-reconnect").checked,
    last_ping_ms: findProxy(editingProxyId)?.last_ping_ms ?? null,
  };
}
$("add-proxy").addEventListener("click", () => openProxyForm(null));
$("form-close").addEventListener("click", closeProxyForm);
$("form-cancel").addEventListener("click", closeProxyForm);
$("proxy-form-overlay").addEventListener("click", (e) => {
  if (e.target === e.currentTarget) closeProxyForm();
});
$("form-test").addEventListener("click", async () => {
  $("form-message").textContent = "Testing…";
  try {
    const ms = await invoke("ping_proxy", { entry: readProxyForm() });
    $("form-message").textContent = `Connection OK — authenticated round trip in ${ms} ms.`;
  } catch (error) {
    $("form-message").textContent = `Test failed: ${error}`;
  }
});
$("form-save").addEventListener("click", async () => {
  const entry = readProxyForm();
  if (!entry.name) entry.name = entry.address;
  const index = settings.proxies.findIndex((p) => p.id === entry.id);
  if (index >= 0) settings.proxies[index] = entry;
  else settings.proxies.push(entry);
  if (!settings.active_proxy_id) settings.active_proxy_id = entry.id;
  if (await persist($("form-message"))) {
    closeProxyForm();
    renderProxies();
  }
});

// ---- import / ping all --------------------------------------------------------------
$("import-btn").addEventListener("click", async () => {
  try {
    const entry = parseProxyLink($("import-link").value);
    settings.proxies.push(entry);
    if (!settings.active_proxy_id) settings.active_proxy_id = entry.id;
    $("import-link").value = "";
    $("import-message").textContent = `Imported "${entry.name}". Tap it in the list to connect.`;
    await persist(null);
    renderProxies();
  } catch (error) {
    $("import-message").textContent = `Error: ${error.message}`;
  }
});

$("ping-all").addEventListener("click", async () => {
  const button = $("ping-all");
  button.disabled = true;
  try {
    const results = await invoke("ping_all_proxies", { settings });
    for (const result of results) {
      const entry = findProxy(result.id);
      if (entry) entry.last_ping_ms = result.ms;
    }
    // Fastest first, like Telegram's proxy list sorting.
    settings.proxies.sort((a, b) =>
      (a.last_ping_ms ?? Number.MAX_SAFE_INTEGER) - (b.last_ping_ms ?? Number.MAX_SAFE_INTEGER));
    await persist(null);
    renderProxies();
  } finally {
    button.disabled = false;
  }
});

// ---- Discord window / client settings --------------------------------------------------
$("open-discord").addEventListener("click", async () => {
  try { await invoke("open_discord"); }
  catch (error) { $("discord-state").textContent = `Error: ${error}`; }
  refresh();
});
$("close-discord").addEventListener("click", async () => {
  await invoke("close_discord");
  refresh();
});
for (const id of ["open-on-start", "settings-open-on-start"]) {
  $(id).addEventListener("change", async () => {
    settings.open_discord_on_start = $(id).checked;
    $("open-on-start").checked = $(id).checked;
    $("settings-open-on-start").checked = $(id).checked;
    await persist(null);
  });
}
function applyExtras() {
  document.body.dataset.theme = settings.client_theme || "discord";
  $("client-theme").value = settings.client_theme || "discord";
  $("discord-zoom").value = Math.round((settings.discord_zoom || 1) * 100);
  $("zoom-label").textContent = Math.round((settings.discord_zoom || 1) * 100);
  $("always-on-top").checked = !!settings.always_on_top;
  invoke("apply_client_extras", { discordZoom: settings.discord_zoom || 1, alwaysOnTop: !!settings.always_on_top }).catch(() => {});
}
$("client-theme").addEventListener("change", async () => {
  settings.client_theme = $("client-theme").value;
  applyExtras();
  await persist(null);
});
$("discord-zoom").addEventListener("input", () => {
  settings.discord_zoom = Number($("discord-zoom").value) / 100;
  $("zoom-label").textContent = $("discord-zoom").value;
  invoke("apply_client_extras", { discordZoom: settings.discord_zoom || 1, alwaysOnTop: !!settings.always_on_top }).catch(() => {});
});
$("discord-zoom").addEventListener("change", () => persist(null));
$("always-on-top").addEventListener("change", async () => {
  settings.always_on_top = $("always-on-top").checked;
  applyExtras();
  await persist(null);
});
$("save-client-settings").addEventListener("click", async () => {
  settings.bridge_port = Number($("bridge-port").value) || 21080;
  await persist($("settings-message"));
});
$("clear-cache").addEventListener("click", async () => {
  if (!confirm("Clear the WebView cache and your Discord session? You will need to log in again.")) return;
  try { $("cache-message").textContent = await invoke("clear_webview_profile"); }
  catch (error) { $("cache-message").textContent = `Error: ${error}`; }
  refresh();
});

// ---- status ------------------------------------------------------------------------------
async function refresh() {
  if (!settings) return;
  try {
    status = await invoke("get_status");
    $("discord-state").textContent = status.discord_open
      ? "Discord is loaded inside this client. Your session is saved."
      : "Discord is loading inside this client…";
    $("connection-summary").textContent = status.proxy_enabled
      ? `TCPR proxy — ${status.active_proxy_name || ""} · ${status.bridge_status}`
      : "Direct connection. Add a proxy in the proxy channel to route Discord through your own server.";
    $("net-mode").textContent = status.proxy_enabled ? "TCPR proxy" : "Direct";
    $("net-proxy").textContent = status.active_proxy_name || "—";
    $("net-status").textContent = status.bridge_status;
    $("net-bridge").textContent = status.bridge_address ? `socks5://${status.bridge_address} (loopback)` : "—";
    $("net-sent").textContent = formatBytes(status.bytes_sent);
    $("net-received").textContent = formatBytes(status.bytes_received);
    $("net-frames").textContent = `${status.frames_sent} sent / ${status.frames_received} received`;

    const connected = status.proxy_enabled && status.bridge_status === "Connected";
    $("user-status-dot").className = `status-dot ${connected ? "status-on" : status.proxy_enabled ? "status-warn" : "status-off"}`;
    $("user-status").textContent = status.proxy_enabled
      ? `${status.active_proxy_name || "Proxy"} · ${status.bridge_status}`
      : "Direct connection";
    $("rail-proxy-dot").classList.toggle("hidden", !connected);
    $("titlebar-proxy-dot").className = `titlebar-dot ${connected ? "on" : status.proxy_enabled ? "warn" : ""}`;
    $("titlebar-proxy-label").textContent = status.proxy_enabled
      ? (status.active_proxy_name || "Proxy")
      : "Proxy";
    const badge = $("channel-proxy-badge");
    badge.classList.toggle("hidden", !settings.proxies?.length);
    badge.textContent = settings.proxies?.length || "";
    if ($("page-proxy").classList.contains("active")) renderProxies();
  } catch (_) { /* shell still starting */ }

  try {
    const perf = await invoke("get_performance");
    $("perf-version").textContent = perf.version;
    $("perf-platform").textContent = perf.platform;
    $("perf-binary").textContent = formatBytes(perf.binary_bytes);
    $("perf-cache").textContent = formatBytes(perf.webview_cache_bytes);
    $("perf-uptime").textContent = formatUptime(perf.uptime_seconds);
    $("perf-settings").textContent = perf.settings_path;
  } catch (_) { /* ignore */ }
}

(async () => {
  settings = await invoke("get_settings");
  settings.proxies = settings.proxies || [];
  applyFont();
  applyExtras();
  $("open-on-start").checked = settings.open_discord_on_start;
  $("settings-open-on-start").checked = settings.open_discord_on_start;
  $("bridge-port").value = settings.bridge_port || 21080;
  renderProxies();
  const startPage = location.hash.slice(1);
  if (startPage && $(`page-${startPage}`)) gotoPage(startPage);
  refresh();
  setInterval(refresh, 3000);
})();

const app = document.querySelector("#app");

const state = {
  session: null,
  tab: "dashboard",
  home: null,
  dash: null,
  error: "",
  pair: null,
  browse: emptyBrowse(),
};

function emptyBrowse() {
  return { anchors: [], group: null, key: null, dir: "", row: null, listings: new Map(), error: "" };
}

async function api(path, options) {
  const res = await fetch(path, {
    credentials: "same-origin",
    ...options,
    headers: {
      ...(options && options.body ? { "content-type": "application/json" } : {}),
      ...(options && options.headers),
    },
  });
  if (res.status === 401) {
    const session = await fetch("/api/session").then((r) => r.json());
    state.session = session;
    renderGate(session);
    throw new Error("login");
  }
  if (!res.ok) throw new Error((await res.text()) || res.statusText);
  const type = res.headers.get("content-type") || "";
  return type.includes("json") ? res.json() : res.text();
}

function esc(value) {
  return String(value)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

function bytes(n) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = Number(n) || 0;
  let i = 0;
  while (Math.round(value) >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value.toFixed(value >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

function deviceName(device) {
  if (device.host) return device.host;
  return `New device ${String(device.id || "").slice(0, 8)}`;
}

function when(secs) {
  if (!secs) return "Not seen yet";
  return new Date(secs * 1000).toLocaleString();
}

async function boot() {
  const session = await fetch("/api/session").then((r) => r.json());
  state.session = session;
  if (!session.authed) {
    renderGate(session);
    return;
  }
  route();
}

const EYE = `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0"/><circle cx="12" cy="12" r="3"/></svg>`;
const EYE_OFF = `<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49"/><path d="M14.084 14.158a3 3 0 0 1-4.242-4.242"/><path d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143"/><path d="m2 2 20 20"/></svg>`;

function secretInput(autocomplete, extra) {
  return `<div class="secret">
    <input id="password" type="password" autocomplete="${autocomplete}" required${extra || ""}>
    <button type="button" class="reveal" aria-label="Show password" aria-pressed="false">${EYE}</button>
  </div>`;
}

function bindReveal() {
  app.querySelectorAll(".reveal").forEach((button) => {
    button.onclick = () => {
      const input = button.parentElement.querySelector("input");
      const show = input.type === "password";
      input.type = show ? "text" : "password";
      button.setAttribute("aria-label", show ? "Hide password" : "Show password");
      button.setAttribute("aria-pressed", show ? "true" : "false");
      button.innerHTML = show ? EYE_OFF : EYE;
    };
  });
}

function renderGate(session) {
  stopDash();
  document.body.className = "";
  if (session.setup) {
    app.innerHTML = `
      <section class="gate">
        <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
        <h2>Setup Administrator account</h2>
        <p>Pick a unique username. This name will be reserved. Regular syncing uses the username from your computer, so pick something different.</p>
        <form id="gate">
          <label for="user">Username</label>
          <input id="user" autocomplete="username" required>
          <label for="password">Password</label>
          ${secretInput("new-password", ' minlength="8"')}
          <button class="primary" type="submit">Create account</button>
          <p id="gate-error" class="error"></p>
        </form>
      </section>`;
    bindReveal();
    bindGate("/api/setup");
    return;
  }
  if (session.claim) {
    app.innerHTML = `
      <section class="gate">
        <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
        <h2>Choose an administrator username</h2>
        <p>This hub already has an administrator password. Enter it, then pick a unique username. This name will be reserved. Regular syncing uses the username from your computer, so pick something different.</p>
        <form id="gate">
          <label for="password">Current password</label>
          ${secretInput("current-password")}
          <label for="user">Username</label>
          <input id="user" autocomplete="username" required>
          <button class="primary" type="submit">Save username</button>
          <p id="gate-error" class="error"></p>
        </form>
      </section>`;
    bindReveal();
    bindGate("/api/claim");
    return;
  }
  app.innerHTML = `
    <section class="gate">
      <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
      <p>Sign in to this hub.</p>
      <form id="gate">
        <label for="user">Username</label>
        <input id="user" autocomplete="username" required>
        <label for="password">Password</label>
        ${secretInput("current-password")}
        <button class="primary" type="submit">Sign in</button>
        <p id="gate-error" class="error"></p>
      </form>
    </section>`;
  bindReveal();
  bindGate("/api/login");
}

function bindGate(path) {
  app.querySelector("#gate").onsubmit = async (event) => {
    event.preventDefault();
    const user = app.querySelector("#user").value;
    const password = app.querySelector("#password").value;
    try {
      await api(path, { method: "POST", body: JSON.stringify({ user, password }) });
      location.hash = "";
      await boot();
    } catch (error) {
      if (error.message !== "login") app.querySelector("#gate-error").textContent = error.message;
    }
  };
}

function route() {
  const hash = location.hash.replace(/^#/, "");
  if (hash.startsWith("anchors")) {
    renderBrowse(hash);
    return;
  }
  if (state.session.role === "admin") renderAdmin();
  else renderUser();
}

function stopDash() {
  if (window.__sinkdDash) {
    clearInterval(window.__sinkdDash);
    window.__sinkdDash = 0;
  }
}

async function logout() {
  await api("/api/logout", { method: "POST" });
  location.hash = "";
  state.session = { setup: false, claim: false, authed: false };
  renderGate(state.session);
}

function shell(inner, tab) {
  const admin = state.session.role === "admin";
  const tabs = admin
    ? `<nav class="tabs" aria-label="Hub">
        <button type="button" data-tab="dashboard" ${tab === "dashboard" ? 'aria-current="page"' : ""}>Dashboard</button>
        <button type="button" data-tab="anchors" ${tab === "anchors" ? 'aria-current="page"' : ""}>Anchors</button>
      </nav>`
    : "";
  const bottom = admin
    ? `<nav class="bottom" aria-label="Hub">
        <button type="button" data-tab="dashboard">Dashboard</button>
        <button type="button" data-tab="anchors">Anchors</button>
      </nav>`
    : "";
  return `<div class="shell">
    <header class="top">
      <div class="brand"><img src="/favicon.svg" alt="" width="22" height="22">sinkd</div>
      ${tabs}
      <span class="spacer"></span>
      <span id="disk-line" class="disk-line"></span>
      <span class="muted">${esc(state.session.user || "")}</span>
      <button id="logout" type="button">Sign out</button>
    </header>
    ${inner}
    ${bottom}
  </div>`;
}

function bindShell() {
  app.querySelector("#logout").onclick = logout;
  for (const button of app.querySelectorAll("[data-tab]")) {
    button.onclick = () => {
      location.hash = button.dataset.tab === "anchors" ? "anchors" : "";
    };
  }
}

async function renderAdmin() {
  document.body.className = "";
  app.innerHTML = shell(`<div class="page" id="dash">Loading…</div>`, "dashboard");
  bindShell();
  await loadDash();
  stopDash();
  window.__sinkdDash = setInterval(loadDash, 5000);
}

async function renderUser() {
  document.body.className = "";
  await renderBrowse();
}

async function loadDash() {
  const root = app.querySelector("#dash");
  if (!root) return;
  const active = document.activeElement;
  const keep = active && root.contains(active) ? active.id : "";
  const scroll = root.scrollTop;
  try {
    state.dash = await api("/api/dashboard");
    state.error = "";
  } catch (error) {
    if (error.message === "login") return;
    state.error = error.message;
  }
  if (!app.querySelector("#dash")) return;
  paintDash();
  root.scrollTop = scroll;
  if (keep) app.querySelector(`#${keep}`)?.focus();
}

function paintDash() {
  const root = app.querySelector("#dash");
  const data = state.dash;
  if (!data) {
    root.innerHTML = `<p class="error">${esc(state.error || "Could not load the hub.")}</p>`;
    return;
  }
  const disk = data.disk;
  setDiskLine(`${bytes(disk.free)} free of ${bytes(disk.total)}`);
  const users = (data.users || [])
    .map((row) => `<div><b>${esc(bytes(row.bytes))}</b><span>${esc(row.user || "unknown")}</span></div>`)
    .join("");
  root.innerHTML = `
    ${state.error ? `<p class="error">${esc(state.error)}</p>` : ""}
    <div class="disk">
      <div><b>${esc(bytes(disk.total - disk.free))}</b><span>used of ${esc(bytes(disk.total))}</span></div>
      <div><b>${esc(bytes(disk.free))}</b><span>free</span></div>
      ${users}
    </div>
    <section class="block">
      <h2>Add a device</h2>
      <p class="muted">The code lasts 10 minutes. Scan it, or copy the link onto the other computer.</p>
      <p><button id="pair" class="primary" type="button">New pair link</button></p>
      <div id="pair-out">${pairHtml()}</div>
    </section>
    <section class="block">
      <h2>Devices</h2>
      ${deviceTable(data.devices || [])}
    </section>
    <section class="block">
      <h2>Anchors</h2>
      <p class="muted">An anchor is a folder that sinkd keeps the same on your computers.</p>
      ${anchorTable(data.anchors || [])}
    </section>
    <section class="block">
      <h2>Recent syncs</h2>
      <p class="muted">Since the hub last started.</p>
      ${eventTable(data)}
    </section>`;
  root.querySelector("#pair").onclick = makePair;
  for (const button of root.querySelectorAll("[data-revoke]")) {
    button.onclick = () => confirmAction(
      `Remove ${button.dataset.name}? That computer stops syncing.`,
      async () => {
        await api(`/api/devices?id=${encodeURIComponent(button.dataset.revoke)}`, { method: "DELETE" });
        loadDash();
      },
    );
  }
  for (const button of root.querySelectorAll("[data-delete]")) {
    button.onclick = () => confirmAction(
      `Delete the hub copy of ${button.dataset.path}? A computer that adds the anchor again will copy it back.`,
      async () => {
        await api(`/api/anchors?key=${encodeURIComponent(button.dataset.delete)}`, { method: "DELETE" });
        loadDash();
      },
    );
  }
  const copy = root.querySelector("#copy-link");
  if (copy) copy.onclick = () => navigator.clipboard.writeText(state.pair.uri);
}

function pairHtml() {
  if (!state.pair) return "";
  return `<div class="pair-box">
    <p>Code <b>${esc(state.pair.code)}</b></p>
    <p><button id="copy-link" type="button">Copy link</button></p>
    <p class="fp">${esc(state.pair.uri)}</p>
    <div class="qr">${state.pair.svg}</div>
    <p class="muted">Fingerprint</p>
    <p class="fp">${esc(state.pair.fingerprint)}</p>
    <p id="pair-wait" class="muted">Waiting for the device…</p>
  </div>`;
}

function deviceTable(devices) {
  if (!devices.length) return `<p class="muted">No devices yet.</p>`;
  return `<table><thead><tr><th>Device</th><th>User</th><th>Status</th><th></th></tr></thead><tbody>
    ${devices.map((device) => `<tr>
      <td>${esc(deviceName(device))}</td>
      <td>${esc(device.user || "")}</td>
      <td>${device.online ? "Online" : "Offline"}<div class="muted">${esc(when(device.last_seen))}</div></td>
      <td class="actions"><button class="danger" type="button" data-revoke="${esc(device.id)}" data-name="${esc(deviceName(device))}">Remove device</button></td>
    </tr>`).join("")}
  </tbody></table>`;
}

function anchorTable(anchors) {
  if (!anchors.length) return `<p class="muted">No anchors yet.</p>`;
  return `<table><thead><tr><th>Anchor</th><th>User</th><th>Size</th><th>Syncing</th><th></th></tr></thead><tbody>
    ${anchors.map((anchor) => {
      const syncing = anchor.syncing || [];
      const blocked = syncing.length
        ? `<span class="muted">${esc(syncing.join(", "))} still syncing</span>`
        : `<button class="danger" type="button" data-delete="${esc(anchor.key)}" data-path="${esc(anchor.path)}">Delete hub copy</button>`;
      return `<tr>
        <td>${esc(anchor.path)}</td>
        <td>${esc(anchor.user || "")}</td>
        <td>${esc(bytes(anchor.bytes))}</td>
        <td>${syncing.length ? esc(syncing.join(", ")) : `<span class="muted">No device is syncing this</span>`}</td>
        <td class="actions">${blocked}</td>
      </tr>`;
    }).join("")}
  </tbody></table>`;
}

function eventTable(data) {
  if (!data.events.length) return `<p class="muted">No syncs yet.</p>`;
  const paths = new Map((data.anchors || []).map((anchor) => [anchor.key, anchor.path]));
  return `<table><thead><tr><th>When</th><th>Anchor</th><th>Device</th></tr></thead><tbody>
    ${data.events.map((event) => `<tr>
      <td>${esc(when(event.at))}</td>
      <td>${esc(paths.get(event.anchor_key) || event.anchor_key)}</td>
      <td>${esc(event.host || event.writer)}</td>
    </tr>`).join("")}
  </tbody></table>`;
}

async function makePair() {
  const button = app.querySelector("#pair");
  button.disabled = true;
  try {
    state.pair = await api("/api/pair", { method: "POST" });
    paintDash();
    if (window.__sinkdPair) window.__sinkdPair.close();
    const events = new EventSource("/api/pair/events");
    window.__sinkdPair = events;
    events.onmessage = () => {
      const wait = app.querySelector("#pair-wait");
      if (wait) {
        wait.textContent = "Paired.";
        wait.className = "ok";
      }
      events.close();
      loadDash();
    };
    events.addEventListener("timeout", () => {
      const wait = app.querySelector("#pair-wait");
      if (wait) wait.textContent = "Code expired. Make a new pair link.";
      events.close();
    });
  } catch (error) {
    if (error.message !== "login") state.error = error.message;
    paintDash();
  }
}

function confirmAction(text, run) {
  const dialog = document.createElement("dialog");
  dialog.innerHTML = `<p>${esc(text)}</p><div class="row"><button type="button" data-no>Cancel</button><button class="danger" type="button" data-yes>Continue</button></div>`;
  document.body.append(dialog);
  dialog.querySelector("[data-no]").onclick = () => dialog.close();
  dialog.querySelector("[data-yes]").onclick = async () => {
    dialog.close();
    try {
      await run();
    } catch (error) {
      if (error.message !== "login") {
        state.error = error.message;
        if (app.querySelector("#dash")) paintDash();
      }
    }
  };
  dialog.addEventListener("close", () => dialog.remove());
  dialog.showModal();
}

const browse = state.browse;

function groupName(anchor) {
  return anchor.share ? "share" : anchor.user || "unknown";
}

function groups() {
  const names = [...new Set(browse.anchors.map(groupName))];
  names.sort((a, b) => a.localeCompare(b));
  return names;
}

function anchorsOf(group) {
  return browse.anchors
    .filter((anchor) => groupName(anchor) === group)
    .slice()
    .sort((a, b) => a.path.localeCompare(b.path) || a.key.localeCompare(b.key));
}

function storePath(key, dir) {
  return dir ? `${key}/${dir}` : key;
}

async function renderBrowse() {
  stopDash();
  document.body.className = "";
  const admin = state.session.role === "admin";
  app.innerHTML = shell(`
    <div class="crumbs">
      <button id="up" type="button" aria-label="Up" title="Up">
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="m5 12 7-7 7 7"></path>
          <path d="M12 19V5"></path>
        </svg>
      </button>
      <div id="crumb-trail" class="crumb-trail"></div>
    </div>
    <div class="cols">
      <div id="parent" class="col parent" tabindex="0"></div>
      <div id="current" class="col current" tabindex="0"></div>
      <div id="preview" class="col preview"></div>
    </div>`, "anchors");
  bindShell();
  app.querySelector("#up").onclick = up;
  try {
    if (admin) {
      const data = await api("/api/dashboard");
      browse.anchors = data.anchors || [];
      setDiskLine(`${bytes(data.disk.free)} free of ${bytes(data.disk.total)}`);
    } else {
      state.home = await api("/api/home");
      browse.anchors = state.home.anchors || [];
      setDiskLine(`${bytes(state.home.disk.free)} free on the hub. Your anchors use ${bytes(state.home.bytes)}.`);
    }
    browse.error = "";
  } catch (error) {
    if (error.message === "login") return;
    browse.error = error.message;
  }
  if (!admin && groups().length === 1) browse.group = groups()[0];
  await paintBrowse();
}

function crumbs() {
  const parts = [];
  if (state.session.role === "admin") parts.push({ label: "hub", jump: "root" });
  if (!browse.group) return parts.length ? parts : [{ label: "anchors", jump: "root" }];
  if (state.session.role === "admin") parts.push({ label: browse.group, jump: "group" });
  if (!browse.key) return parts;
  const anchor = browse.anchors.find((row) => row.key === browse.key);
  parts.push({ label: anchor ? anchor.path : browse.key, jump: "anchor" });
  if (browse.dir) {
    const bits = browse.dir.split("/");
    bits.forEach((bit, i) => parts.push({ label: bit, jump: `dir:${bits.slice(0, i + 1).join("/")}` }));
  }
  return parts;
}

function jump(where) {
  if (where === "root" || where === "group") {
    browse.key = null;
    browse.dir = "";
    if (where === "root") browse.group = state.session.role === "admin" ? null : browse.group;
  } else if (where === "anchor") {
    browse.dir = "";
  } else if (where.startsWith("dir:")) {
    browse.dir = where.slice(4);
  }
  browse.row = null;
  paintBrowse();
}

function setDiskLine(text) {
  const line = app.querySelector("#disk-line");
  if (line) line.textContent = text;
}

function canGoUp() {
  if (browse.dir || browse.key) return true;
  return state.session.role === "admin" && !!browse.group;
}

function up() {
  if (browse.dir) {
    const bits = browse.dir.split("/");
    bits.pop();
    browse.dir = bits.join("/");
  } else if (browse.key) {
    browse.key = null;
  } else if (browse.group && state.session.role === "admin") {
    browse.group = null;
  }
  browse.row = null;
  paintBrowse();
}

async function listing(path) {
  if (browse.listings.has(path)) return browse.listings.get(path);
  try {
    const data = await api(`/api/files?path=${encodeURIComponent(path)}`);
    browse.listings.set(path, data);
    return data;
  } catch (error) {
    if (error.message === "login") throw error;
    const data = { error: error.message, entries: [] };
    browse.listings.set(path, data);
    return data;
  }
}

function fileRows(entries, selected, empty) {
  if (!entries.length) return `<p class="muted pad">${esc(empty)}</p>`;
  return entries.map((entry) => {
    const name = entry.name || entry.path;
    const on = name === selected ? " on" : "";
    const mark = entry.dir ? "/" : "";
    const size = entry.dir || entry.size == null ? "" : `<span class="muted">${esc(bytes(entry.size))}</span>`;
    return `<button type="button" class="file${on}" data-name="${esc(name)}"><span>${esc(name)}${mark}</span>${size}</button>`;
  }).join("");
}

function bindColumn(root, onSelect, onOpen) {
  for (const button of root.querySelectorAll("[data-name]")) {
    button.onclick = () => onSelect(button.dataset.name);
    button.ondblclick = () => onOpen(button.dataset.name);
  }
}

function narrow() {
  return window.matchMedia("(max-width: 800px)").matches;
}

let paintGen = 0;

async function paintBrowse() {
  const gen = ++paintGen;
  const crumbsEl = app.querySelector("#crumb-trail");
  const upEl = app.querySelector("#up");
  const parentEl = app.querySelector("#parent");
  const currentEl = app.querySelector("#current");
  const previewEl = app.querySelector("#preview");
  if (!crumbsEl || !currentEl) return;
  if (upEl) upEl.disabled = !canGoUp();
  crumbsEl.innerHTML = crumbs().map((part, i) => {
    const sep = i === 0 ? "" : `<span class="sep">/</span>`;
    return `${sep}<button type="button" data-jump="${esc(part.jump)}">${esc(part.label)}</button>`;
  }).join("");
  for (const button of crumbsEl.querySelectorAll("[data-jump]")) {
    button.onclick = () => jump(button.dataset.jump);
  }
  if (browse.error) {
    currentEl.innerHTML = `<p class="error pad">${esc(browse.error)}</p>`;
    return;
  }
  if (!browse.anchors.length) {
    currentEl.innerHTML = `<p class="muted pad">No anchors yet. An anchor is a folder that sinkd keeps the same on your computers.</p>`;
    parentEl.innerHTML = "";
    previewEl.innerHTML = "";
    return;
  }
  if (!browse.group) {
    const names = groups().map((name) => ({ name, dir: true }));
    parentEl.innerHTML = "";
    currentEl.innerHTML = fileRows(names, browse.row, "No users yet.");
    bindColumn(currentEl, (name) => { browse.row = name; paintBrowse(); }, (name) => {
      browse.group = name;
      browse.row = null;
      paintBrowse();
    });
    previewEl.innerHTML = `<p class="muted pad">Select a user</p>`;
    return;
  }
  if (!browse.key) {
    const rows = anchorsOf(browse.group).map((anchor) => ({ name: anchor.path, dir: true }));
    parentEl.innerHTML = state.session.role === "admin"
      ? fileRows(groups().map((name) => ({ name, dir: true })), browse.group, "")
      : "";
    bindColumn(parentEl, (name) => { browse.group = name; browse.row = null; paintBrowse(); }, (name) => {
      browse.group = name;
      browse.row = null;
      paintBrowse();
    });
    currentEl.innerHTML = fileRows(rows, browse.row, "No anchors yet.");
    bindColumn(currentEl, (name) => { browse.row = name; paintBrowse(); }, openAnchor);
    previewEl.innerHTML = `<p class="muted pad">Select an anchor. An anchor is a folder that sinkd keeps the same on your computers.</p>`;
    return;
  }
  const here = storePath(browse.key, browse.dir);
  const data = await listing(here);
  if (gen !== paintGen) return;
  currentEl.innerHTML = data.error ? `<p class="error pad">${esc(data.error)}</p>` : fileRows(data.entries, browse.row, "Empty folder");
  bindColumn(currentEl, (name) => { browse.row = name; paintBrowse(); }, openEntry);
  const entry = data.entries.find((row) => row.name === browse.row);
  if (!entry) {
    previewEl.innerHTML = `<p class="muted pad">Select a file</p>`;
    parentEl.innerHTML = "";
    return;
  }
  if (entry.dir) {
    const peek = await listing(storePath(browse.key, browse.dir ? `${browse.dir}/${entry.name}` : entry.name));
    if (gen !== paintGen) return;
    previewEl.innerHTML = peek.error ? `<p class="error pad">${esc(peek.error)}</p>` : fileRows(peek.entries, null, "Empty folder");
    bindColumn(previewEl, openPeek, openPeek);
    return;
  }
  await showFile(previewEl, entry, storePath(browse.key, browse.dir ? `${browse.dir}/${entry.name}` : entry.name), gen);
}

function openAnchor(path) {
  const anchor = anchorsOf(browse.group).find((row) => row.path === path);
  if (!anchor) return;
  browse.key = anchor.key;
  browse.dir = "";
  browse.row = null;
  paintBrowse();
}

function openEntry(name) {
  const listingNow = browse.listings.get(storePath(browse.key, browse.dir));
  const entry = listingNow && listingNow.entries.find((row) => row.name === name);
  if (entry && entry.dir) {
    browse.dir = browse.dir ? `${browse.dir}/${name}` : name;
    browse.row = null;
    paintBrowse();
    return;
  }
  browse.row = name;
  paintBrowse();
}

function openPeek(name) {
  if (!browse.row) return;
  browse.dir = browse.dir ? `${browse.dir}/${browse.row}` : browse.row;
  browse.row = name;
  paintBrowse();
}

const IMAGE_EXT = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"]);
const TEXT_EXT = new Set(["txt", "log", "conf", "cfg", "md", "markdown", "rs", "ts", "js", "py", "go", "toml", "json", "yaml", "yml", "css", "sh"]);

function extOf(name) {
  const i = name.lastIndexOf(".");
  return i < 0 ? "" : name.slice(i + 1).toLowerCase();
}

async function showFile(previewEl, entry, path, gen) {
  const download = `<a href="/api/files/raw?path=${encodeURIComponent(path)}">Download</a>`;
  previewEl.innerHTML = `<div class="preview-file"><p><b>${esc(entry.name)}</b></p><p class="muted">${esc(bytes(entry.size))}</p><p>${download}</p><div id="preview-body"></div></div>`;
  const body = previewEl.querySelector("#preview-body");
  const ext = extOf(entry.name);
  if (IMAGE_EXT.has(ext) && entry.size <= 50 * 1024 * 1024) {
    body.innerHTML = `<img alt="${esc(entry.name)}" src="/api/files/raw?path=${encodeURIComponent(path)}&inline=true">`;
    return;
  }
  if (!TEXT_EXT.has(ext) || entry.size > 2 * 1024 * 1024) return;
  const res = await fetch(`/api/files/raw?path=${encodeURIComponent(path)}`, { credentials: "same-origin" });
  if (gen !== paintGen || !res.ok) return;
  const text = await res.text();
  if (gen !== paintGen) return;
  body.innerHTML = `<pre>${esc(text)}</pre>`;
}

window.addEventListener("hashchange", () => {
  if (state.session && state.session.authed) route();
});

window.addEventListener("keydown", (event) => {
  if (!location.hash.startsWith("#anchors")) return;
  const current = app.querySelector("#current");
  if (!current) return;
  const rows = [...current.querySelectorAll("[data-name]")];
  if (!rows.length) return;
  const at = rows.findIndex((row) => row.dataset.name === browse.row);
  if (event.key === "ArrowDown") {
    event.preventDefault();
    browse.row = rows[Math.min(rows.length - 1, at + 1)].dataset.name;
    paintBrowse();
  } else if (event.key === "ArrowUp") {
    event.preventDefault();
    browse.row = rows[Math.max(0, at < 0 ? 0 : at - 1)].dataset.name;
    paintBrowse();
  } else if (event.key === "Enter" && browse.row) {
    event.preventDefault();
    if (!browse.key) openAnchor(browse.row);
    else openEntry(browse.row);
  }
});

boot().catch((error) => {
  app.textContent = error.message;
});

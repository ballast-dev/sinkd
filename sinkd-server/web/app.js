const app = document.querySelector("#app");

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
  while (value >= 1024 && i < units.length - 1) {
    value /= 1024;
    i += 1;
  }
  return `${value.toFixed(value >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

function renderGate(session) {
  document.body.classList.remove("browse");
  stopDash();
  const setup = session.setup;
  app.innerHTML = `
    <section class="gate">
      <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
      <p class="muted">${setup ? "Choose an admin password for this hub." : "Sign in to this hub."}</p>
      <form id="gate">
        <input id="password" type="password" autocomplete="${setup ? "new-password" : "current-password"}" placeholder="Password" required minlength="8">
        <p><button class="primary" type="submit">${setup ? "Save password" : "Sign in"}</button></p>
        <p id="gate-error" class="error"></p>
      </form>
    </section>`;
  app.querySelector("#gate").onsubmit = async (event) => {
    event.preventDefault();
    const password = app.querySelector("#password").value;
    try {
      await api(setup ? "/api/setup" : "/api/login", {
        method: "POST",
        body: JSON.stringify({ password }),
      });
      route();
    } catch (error) {
      if (error.message !== "login") {
        app.querySelector("#gate-error").textContent = error.message;
      }
    }
  };
}

function route() {
  if (location.hash === "#browse") renderBrowse();
  else renderApp();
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
  renderGate({ setup: false });
}

function renderApp() {
  document.body.classList.remove("browse");
  app.innerHTML = `
    <header>
      <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
      <div class="row">
        <button id="browse" type="button">Browse files</button>
        <button id="logout" class="danger" type="button">Sign out</button>
      </div>
    </header>
    <section>
      <h2>Hub</h2>
      <div id="stats" class="row muted">Loading…</div>
    </section>
    <section>
      <h2>Add a device</h2>
      <p class="muted">The code lasts 10 minutes. Paste the link into <code>sinkd pair</code>, or scan it.</p>
      <p><button id="pair" class="primary" type="button">New pair code</button></p>
      <div id="pair-out"></div>
    </section>
    <section>
      <h2>Devices</h2>
      <div id="devices"></div>
    </section>
    <section>
      <h2>Anchors</h2>
      <div id="anchors"></div>
    </section>
    <section>
      <h2>Recent syncs</h2>
      <div id="events"></div>
    </section>`;
  app.querySelector("#browse").onclick = () => {
    location.hash = "browse";
  };
  app.querySelector("#logout").onclick = logout;
  app.querySelector("#pair").onclick = makePair;
  loadDash();
  stopDash();
  window.__sinkdDash = setInterval(loadDash, 5000);
}

async function loadDash() {
  let data;
  try {
    data = await api("/api/dashboard");
  } catch (error) {
    if (error.message !== "login") app.querySelector("#stats").textContent = error.message;
    return;
  }
  const disk = data.disk;
  const stats = app.querySelector("#stats");
  if (!stats) return;
  stats.innerHTML = `
    <div class="stat"><b>${esc(bytes(disk.total - disk.free))}</b><span class="muted">used of ${esc(bytes(disk.total))}</span></div>
    <div class="stat"><b>${esc(bytes(disk.free))}</b><span class="muted">free</span></div>
    <div class="stat"><b>${esc(data.folders)}</b><span class="muted">folders</span></div>
    <div class="stat"><b>${esc(data.files)}</b><span class="muted">files</span></div>`;
  app.querySelector("#devices").innerHTML = table(
    ["Device", ""],
    data.devices.map((device) => [
      `${esc(device.id)} <span class="muted">${device.online ? "online" : "offline"}</span>`,
      `<button class="danger" data-revoke="${esc(device.id)}" type="button">Revoke</button>`,
    ]),
  );
  app.querySelector("#anchors").innerHTML = table(
    ["Anchor", "Path", "Size", "Syncing", ""],
    data.anchors.map((anchor) => {
      const syncing = anchor.syncing || [];
      return [
        esc(anchor.key),
        esc(anchor.path),
        `<span class="size">${esc(bytes(anchor.bytes))} · ${esc(anchor.folders)} folders${anchor.share ? " · shared" : ""}</span>`,
        syncing.length
          ? esc(syncing.join(", "))
          : `<span class="muted">No device is syncing this</span>`,
        syncing.length
          ? ""
          : `<button class="danger" data-delete="${esc(anchor.key)}" data-path="${esc(anchor.path)}" type="button">Delete from hub</button>`,
      ];
    }),
  );
  app.querySelector("#events").innerHTML = data.events.length
    ? table(
        ["When", "Anchor", "By"],
        data.events.map((event) => [
          esc(new Date(event.at * 1000).toLocaleString()),
          esc(event.anchor_key),
          esc(event.writer),
        ]),
      )
    : `<p class="muted">No syncs yet.</p>`;
  for (const button of app.querySelectorAll("[data-revoke]")) {
    button.onclick = async () => {
      if (!confirm(`Revoke ${button.dataset.revoke}? Its watch list is cleared.`)) return;
      await api(`/api/devices?id=${encodeURIComponent(button.dataset.revoke)}`, { method: "DELETE" });
      loadDash();
    };
  }
  for (const button of app.querySelectorAll("[data-delete]")) {
    button.onclick = async () => {
      if (!confirm(`Delete ${button.dataset.path} from the hub? This deletes the hub files. A device that adds the folder again will copy it back.`)) return;
      await api(`/api/anchors?key=${encodeURIComponent(button.dataset.delete)}`, { method: "DELETE" });
      loadDash();
    };
  }
}

function table(heads, rows) {
  if (!rows.length) return `<p class="muted">None.</p>`;
  return `<table><thead><tr>${heads.map((head) => `<th>${head}</th>`).join("")}</tr></thead><tbody>
    ${rows.map((row) => `<tr>${row.map((cell) => `<td>${cell}</td>`).join("")}</tr>`).join("")}
  </tbody></table>`;
}

async function makePair() {
  const out = app.querySelector("#pair-out");
  const button = app.querySelector("#pair");
  button.disabled = true;
  try {
    const pair = await api("/api/pair", { method: "POST" });
    out.innerHTML = `
      <p>Code <b>${esc(pair.code)}</b></p>
      <p class="muted">${esc(pair.uri)}</p>
      <div class="qr">${pair.svg}</div>
      <p id="pair-wait" class="muted">Waiting for the device…</p>`;
    if (window.__sinkdPair) window.__sinkdPair.close();
    const events = new EventSource("/api/pair/events");
    window.__sinkdPair = events;
    events.onmessage = () => {
      app.querySelector("#pair-wait").textContent = "Paired.";
      app.querySelector("#pair-wait").className = "ok";
      events.close();
      loadDash();
    };
    events.addEventListener("timeout", () => {
      app.querySelector("#pair-wait").textContent = "Code expired.";
      events.close();
    });
  } catch (error) {
    if (error.message !== "login") out.innerHTML = `<p class="error">${esc(error.message)}</p>`;
  } finally {
    button.disabled = false;
  }
}

const browse = {
  anchors: [],
  group: null,
  key: null,
  dir: "",
  row: null,
  listings: new Map(),
  error: "",
};

function groupName(anchor) {
  return anchor.share ? "share" : anchor.user || "unknown";
}

function groups() {
  const names = [...new Set(browse.anchors.map(groupName))];
  names.sort((a, b) => {
    if (a === "share") return 1;
    if (b === "share") return -1;
    return a.localeCompare(b);
  });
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

function crumbs() {
  const parts = [{ label: "hub", jump: "root" }];
  if (!browse.group) return parts;
  parts.push({ label: browse.group, jump: "group" });
  if (!browse.key) return parts;
  const anchor = browse.anchors.find((row) => row.key === browse.key);
  parts.push({ label: anchor ? anchor.path : browse.key, jump: "anchor" });
  if (browse.dir) {
    const bits = browse.dir.split("/");
    bits.forEach((bit, i) => {
      parts.push({ label: bit, jump: `dir:${bits.slice(0, i + 1).join("/")}` });
    });
  }
  return parts;
}

function jump(where) {
  if (where === "root" || where === "group") {
    browse.row = browse.group;
    browse.group = null;
    browse.key = null;
    browse.dir = "";
  } else if (where === "anchor") {
    const anchor = browse.anchors.find((item) => item.key === browse.key);
    browse.row = anchor ? anchor.path : browse.row;
    browse.key = null;
    browse.dir = "";
  } else if (where.startsWith("dir:")) {
    const bits = where.slice(4).split("/");
    browse.row = bits.pop();
    browse.dir = bits.join("/");
  }
  paintBrowse();
}

function up() {
  if (browse.dir) {
    const bits = browse.dir.split("/");
    browse.row = bits.pop();
    browse.dir = bits.join("/");
  } else if (browse.key) {
    const anchor = browse.anchors.find((row) => row.key === browse.key);
    browse.row = anchor ? anchor.path : browse.key;
    browse.key = null;
  } else if (browse.group) {
    browse.row = browse.group;
    browse.group = null;
  }
  paintBrowse();
}

function openRow(name) {
  if (!narrow()) {
    browse.row = name;
    paintBrowse();
    return;
  }
  if (!browse.group) {
    browse.group = name;
    browse.row = null;
  } else if (!browse.key) {
    const anchor = anchorsOf(browse.group).find((row) => row.path === name);
    if (!anchor) return;
    browse.key = anchor.key;
    browse.dir = "";
    browse.row = null;
  } else {
    const listing = browse.listings.get(storePath(browse.key, browse.dir));
    const entry = listing && listing.entries.find((row) => row.name === name);
    if (!entry || !entry.dir) return;
    browse.dir = browse.dir ? `${browse.dir}/${name}` : name;
    browse.row = null;
  }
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
  return entries
    .map((entry) => {
      const name = entry.name || entry.path;
      const on = name === selected ? " on" : "";
      const mark = entry.dir ? "/" : "";
      const size = entry.dir || entry.size == null ? "" : `<span class="muted">${esc(bytes(entry.size))}</span>`;
      return `<button type="button" class="file${on}" data-name="${esc(name)}"><span>${esc(name)}${mark}</span>${size}</button>`;
    })
    .join("");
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

const IMAGE_CAP = 50 * 1024 * 1024;
const TEXT_CAP = 2 * 1024 * 1024;
const IMAGE_EXT = new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico"]);
const TEXT_EXT = new Set([
  "txt", "log", "conf", "cfg", "md", "markdown",
  "rs", "ts", "tsx", "js", "jsx", "py", "go", "c", "h", "cpp", "java", "toml",
  "json", "yaml", "yml", "css", "sh", "rb", "php", "swift", "kt",
  "sql", "zig", "nix",
]);

function extOf(name) {
  const i = name.lastIndexOf(".");
  return i < 0 ? "" : name.slice(i + 1).toLowerCase();
}

async function showFile(previewEl, currentEl, entry, path, gen) {
  const download = `<a class="primary-link" href="/api/files/raw?path=${encodeURIComponent(path)}">Download</a>`;
  previewEl.innerHTML = `
    <div class="preview-file">
      <p><b>${esc(entry.name)}</b></p>
      <p class="muted">${esc(bytes(entry.size))}</p>
      <p>${download}</p>
      <div id="preview-body"></div>
    </div>`;
  if (narrow()) {
    currentEl.insertAdjacentHTML("beforeend", `<p class="pad">${download}</p>`);
  }
  const body = previewEl.querySelector("#preview-body");
  const ext = extOf(entry.name);
  if (IMAGE_EXT.has(ext) && entry.size <= IMAGE_CAP) {
    body.innerHTML = `<img alt="${esc(entry.name)}" src="/api/files/raw?path=${encodeURIComponent(path)}&inline=true">`;
    return;
  }
  if (!TEXT_EXT.has(ext) || entry.size > TEXT_CAP) return;
  body.innerHTML = `<p class="muted">Loading...</p>`;
  try {
    const res = await fetch(`/api/files/raw?path=${encodeURIComponent(path)}`, { credentials: "same-origin" });
    if (gen !== paintGen) return;
    if (!res.ok) {
      body.innerHTML = "";
      return;
    }
    const buf = await res.arrayBuffer();
    if (gen !== paintGen) return;
    const raw = new Uint8Array(buf);
    if (raw.includes(0)) {
      body.innerHTML = "";
      return;
    }
    const text = new TextDecoder("utf-8", { fatal: true }).decode(raw);
    body.innerHTML = `<pre>${esc(text)}</pre>`;
  } catch {
    if (gen === paintGen) body.innerHTML = "";
  }
}

function pickCurrent(name) {
  if (narrow()) {
    if (!browse.key) {
      openRow(name);
      return;
    }
    const listing = browse.listings.get(storePath(browse.key, browse.dir));
    const entry = listing && listing.entries.find((row) => row.name === name);
    if (entry && entry.dir) {
      openRow(name);
      return;
    }
  }
  browse.row = name;
  paintBrowse();
}

async function renderBrowse() {
  document.body.classList.add("browse");
  stopDash();
  app.innerHTML = `
    <header class="browse-bar">
      <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
      <button id="up" type="button" aria-label="Up">↑</button>
      <div class="row">
        <button id="home" type="button">Dashboard</button>
        <button id="logout" class="danger" type="button">Sign out</button>
      </div>
    </header>
    <div id="crumbs" class="crumbs"></div>
    <div class="cols">
      <div id="parent" class="col parent"></div>
      <div id="current" class="col current"></div>
      <div id="preview" class="col preview"></div>
    </div>`;
  app.querySelector("#home").onclick = () => {
    location.hash = "";
  };
  app.querySelector("#logout").onclick = logout;
  app.querySelector("#up").onclick = up;
  try {
    const data = await api("/api/dashboard");
    browse.anchors = data.anchors || [];
    browse.error = "";
  } catch (error) {
    if (error.message === "login") return;
    browse.error = error.message;
  }
  await paintBrowse();
}

let paintGen = 0;

async function paintBrowse() {
  const gen = ++paintGen;
  const crumbsEl = app.querySelector("#crumbs");
  const parentEl = app.querySelector("#parent");
  const currentEl = app.querySelector("#current");
  const previewEl = app.querySelector("#preview");
  const upBtn = app.querySelector("#up");
  if (!crumbsEl || !currentEl) return;
  crumbsEl.innerHTML = crumbs()
    .map((part, i) => {
      const sep = i === 0 || part.label.startsWith("/") ? "" : `<span class="sep">/</span>`;
      const kind = part.jump === "root" ? "hub" : part.jump === "group" ? "user" : "path";
      return `${sep}<button type="button" class="${kind}" data-jump="${esc(part.jump)}">${esc(part.label)}</button>`;
    })
    .join("");
  for (const button of crumbsEl.querySelectorAll("[data-jump]")) {
    button.onclick = () => jump(button.dataset.jump);
  }
  upBtn.disabled = !browse.group;
  if (browse.error) {
    currentEl.innerHTML = `<p class="error pad">${esc(browse.error)}</p>`;
    parentEl.innerHTML = "";
    previewEl.innerHTML = "";
    return;
  }
  if (!browse.anchors.length) {
    currentEl.innerHTML = `<p class="muted pad">No anchors yet.</p>`;
    parentEl.innerHTML = "";
    previewEl.innerHTML = `<p class="muted pad">Select a file</p>`;
    return;
  }

  if (!browse.group) {
    const names = groups().map((name) => ({ name, dir: true }));
    parentEl.innerHTML = `<p class="root pad">hub</p>`;
    currentEl.innerHTML = fileRows(names, browse.row, "No users yet.");
    bindColumn(currentEl, pickCurrent, openRow);
    await paintPreview(previewEl, browse.row ? anchorsOf(browse.row).map((anchor) => ({
      name: anchor.path,
      dir: true,
    })) : null, "Select a user");
    return;
  }

  if (!browse.key) {
    const names = groups().map((name) => ({ name, dir: true }));
    parentEl.innerHTML = fileRows(names, browse.group, "");
    bindColumn(parentEl, (name) => {
      browse.group = null;
      browse.key = null;
      browse.dir = "";
      browse.row = name;
      paintBrowse();
    }, (name) => {
      browse.group = null;
      browse.key = null;
      browse.dir = "";
      browse.row = name;
      paintBrowse();
    });
    const rows = anchorsOf(browse.group).map((anchor) => ({ name: anchor.path, dir: true }));
    currentEl.innerHTML = fileRows(rows, browse.row, "No anchors for this user.");
    bindColumn(currentEl, pickCurrent, openRow);
    const selected = anchorsOf(browse.group).find((anchor) => anchor.path === browse.row);
    if (!selected) {
      previewEl.innerHTML = `<p class="muted pad">Select a path</p>`;
      return;
    }
    const data = await listing(selected.key);
    if (gen !== paintGen || browse.key || browse.row !== selected.path) return;
    await paintPreview(previewEl, data.error ? null : data.entries, data.error || "Empty folder");
    return;
  }

  const here = storePath(browse.key, browse.dir);
  const parentDir = browse.dir.includes("/") ? browse.dir.slice(0, browse.dir.lastIndexOf("/")) : "";
  if (browse.dir) {
    const parent = await listing(storePath(browse.key, parentDir));
    if (gen !== paintGen) return;
    const selected = browse.dir.split("/").pop();
    parentEl.innerHTML = parent.error
      ? `<p class="error pad">${esc(parent.error)}</p>`
      : fileRows(parent.entries, selected, "Empty folder");
    bindColumn(parentEl, (name) => {
      browse.dir = parentDir;
      browse.row = name;
      paintBrowse();
    }, (name) => {
      browse.dir = parentDir;
      browse.row = name;
      paintBrowse();
    });
  } else {
    const rows = anchorsOf(browse.group).map((anchor) => ({ name: anchor.path, dir: true }));
    const selected = browse.anchors.find((anchor) => anchor.key === browse.key);
    parentEl.innerHTML = fileRows(rows, selected ? selected.path : "", "");
    bindColumn(parentEl, (name) => {
      browse.key = null;
      browse.dir = "";
      browse.row = name;
      paintBrowse();
    }, (name) => {
      browse.key = null;
      browse.dir = "";
      browse.row = name;
      paintBrowse();
    });
  }

  const data = await listing(here);
  if (gen !== paintGen || storePath(browse.key, browse.dir) !== here) return;
  currentEl.innerHTML = data.error
    ? `<p class="error pad">${esc(data.error)}</p>`
    : fileRows(data.entries, browse.row, "Empty folder");
  bindColumn(currentEl, pickCurrent, openRow);

  const entry = data.entries.find((row) => row.name === browse.row);
  if (!entry) {
    previewEl.innerHTML = `<p class="muted pad">Select a file</p>`;
    return;
  }
  if (entry.dir) {
    const folder = storePath(browse.key, browse.dir ? `${browse.dir}/${entry.name}` : entry.name);
    const peek = await listing(folder);
    if (gen !== paintGen || browse.row !== entry.name) return;
    await paintPreview(previewEl, peek.error ? null : peek.entries, peek.error || "Empty folder", entry.name);
    return;
  }
  const path = storePath(browse.key, browse.dir ? `${browse.dir}/${entry.name}` : entry.name);
  await showFile(previewEl, currentEl, entry, path, gen);
}

async function paintPreview(root, entries, empty, title) {
  if (!entries) {
    root.innerHTML = `<p class="muted pad">${esc(empty)}</p>`;
    return;
  }
  const head = title ? `<p class="pad"><b>${esc(title)}</b></p>` : "";
  root.innerHTML = head + fileRows(entries, null, empty);
  const center = (name) => {
    if (!browse.group && browse.row) {
      browse.group = browse.row;
      browse.row = name;
      paintBrowse();
      return;
    }
    if (!browse.key && browse.group && browse.row) {
      const anchor = anchorsOf(browse.group).find((row) => row.path === browse.row);
      if (!anchor) return;
      browse.key = anchor.key;
      browse.dir = "";
      browse.row = name;
      paintBrowse();
      return;
    }
    if (!browse.row) return;
    browse.dir = browse.dir ? `${browse.dir}/${browse.row}` : browse.row;
    browse.row = name;
    paintBrowse();
  };
  bindColumn(root, center, center);
}

window.addEventListener("hashchange", () => {
  fetch("/api/session")
    .then((res) => res.json())
    .then((session) => {
      if (session.authed) route();
      else renderGate(session);
    });
});

fetch("/api/session")
  .then((res) => res.json())
  .then((session) => {
    if (session.authed) route();
    else renderGate(session);
  })
  .catch((error) => {
    app.textContent = error.message;
  });

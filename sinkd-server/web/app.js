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
      await renderApp();
    } catch (error) {
      if (error.message !== "login") {
        app.querySelector("#gate-error").textContent = error.message;
      }
    }
  };
}

function renderApp() {
  app.innerHTML = `
    <header>
      <h1 class="brand"><img src="/favicon.svg" alt="" width="24" height="24">sinkd</h1>
      <button id="logout" type="button">Sign out</button>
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
    </section>
    <section>
      <h2>Files</h2>
      <div id="crumbs" class="muted"></div>
      <div id="files" class="tree"></div>
    </section>`;
  app.querySelector("#logout").onclick = async () => {
    await api("/api/logout", { method: "POST" });
    renderGate({ setup: false });
  };
  app.querySelector("#pair").onclick = makePair;
  loadDash();
  if (window.__sinkdDash) clearInterval(window.__sinkdDash);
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
  treeAnchors = data.anchors || [];
  renderTree();
  app.querySelector("#stats").innerHTML = `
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
    ["Anchor", "Path", "Size", ""],
    data.anchors.map((anchor) => [
      esc(anchor.key),
      esc(anchor.path),
      `${esc(bytes(anchor.bytes))} · ${esc(anchor.folders)} folders${anchor.share ? " · shared" : ""}`,
      `<button class="danger" data-forget="${esc(anchor.key)}" type="button">Forget</button>`,
    ]),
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
      if (!confirm(`Revoke ${button.dataset.revoke}?`)) return;
      await api(`/api/devices?id=${encodeURIComponent(button.dataset.revoke)}`, { method: "DELETE" });
      loadDash();
    };
  }
  for (const button of app.querySelectorAll("[data-forget]")) {
    button.onclick = async () => {
      if (!confirm(`Forget ${button.dataset.forget}? Files stay on disk.`)) return;
      await api(`/api/anchors?key=${encodeURIComponent(button.dataset.forget)}`, { method: "DELETE" });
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

let treeAnchors = [];
const treeOpen = new Set();
const treeList = new Map();
let treeHere = [];

function groupName(anchor) {
  return anchor.share ? "share" : anchor.user || "unknown";
}

function renderTree() {
  const root = app.querySelector("#files");
  const crumbs = app.querySelector("#crumbs");
  if (!root || !crumbs) return;
  crumbs.innerHTML = treeHere.length
    ? treeHere.map((part) => esc(part)).join(" / ")
    : `<span class="muted">Open a user, then a registered path.</span>`;
  if (!treeAnchors.length) {
    root.innerHTML = `<p class="muted">No anchors yet.</p>`;
    return;
  }
  const groups = new Map();
  for (const anchor of treeAnchors) {
    const name = groupName(anchor);
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(anchor);
  }
  const names = [...groups.keys()].sort((a, b) => {
    if (a === "share") return 1;
    if (b === "share") return -1;
    return a.localeCompare(b);
  });
  root.innerHTML = names
    .map((name) => {
      const id = `user:${name}`;
      const kids = groups
        .get(name)
        .slice()
        .sort((a, b) => a.path.localeCompare(b.path) || a.key.localeCompare(b.key))
        .map((anchor) => anchorNode(name, anchor))
        .join("");
      return node(id, name, "", treeOpen.has(id), kids);
    })
    .join("");
  bindTree(root);
}

function anchorNode(group, anchor) {
  const id = `anchor:${anchor.key}`;
  const label = `${esc(anchor.path)} <span class="muted">${esc(group)}</span>`;
  const kids = treeOpen.has(id) ? dirKids(anchor.key, "", [group, anchor.path]) : "";
  return node(id, label, anchor.key, treeOpen.has(id), kids, true);
}

function dirKids(store, rel, crumbs) {
  const listing = treeList.get(store);
  if (!listing) return `<p class="muted">Loading…</p>`;
  if (listing.error) return `<p class="error">${esc(listing.error)}</p>`;
  if (!listing.entries.length) return `<p class="muted">Empty folder.</p>`;
  return listing.entries
    .map((entry) => {
      const child = rel ? `${rel}/${entry.name}` : entry.name;
      const path = `${store}/${child}`;
      if (!entry.dir) {
        return `<div class="leaf"><a href="/api/files/raw?path=${encodeURIComponent(path)}">${esc(entry.name)}</a> <span class="muted">${esc(bytes(entry.size))}</span></div>`;
      }
      const id = `dir:${path}`;
      const kids = treeOpen.has(id) ? dirKids(path, "", crumbs.concat(entry.name)) : "";
      return node(id, `${entry.name}/`, path, treeOpen.has(id), kids);
    })
    .join("");
}

function node(id, label, store, open, kids, rawLabel) {
  const mark = open ? "▾" : "▸";
  const text = rawLabel ? label : esc(label);
  return `<div class="branch">
    <button type="button" class="twist" data-id="${esc(id)}" data-store="${esc(store)}">${mark} ${text}</button>
    ${open ? `<div class="kids">${kids}</div>` : ""}
  </div>`;
}

function bindTree(root) {
  for (const button of root.querySelectorAll("[data-id]")) {
    button.onclick = () => toggleNode(button.dataset.id, button.dataset.store);
  }
}

async function toggleNode(id, store) {
  if (treeOpen.has(id)) {
    treeOpen.delete(id);
    renderTree();
    return;
  }
  treeOpen.add(id);
  if (id.startsWith("user:")) treeHere = [id.slice(5)];
  if (id.startsWith("anchor:")) {
    const anchor = treeAnchors.find((row) => row.key === store);
    treeHere = anchor ? [groupName(anchor), anchor.path] : [store];
  }
  if (id.startsWith("dir:")) {
    const parts = store.split("/");
    const key = parts.slice(0, 2).join("/");
    const anchor = treeAnchors.find((row) => row.key === key);
    treeHere = anchor
      ? [groupName(anchor), anchor.path, ...parts.slice(2)]
      : parts;
  }
  renderTree();
  if (!store || treeList.has(store)) return;
  try {
    treeList.set(store, await api(`/api/files?path=${encodeURIComponent(store)}`));
  } catch (error) {
    if (error.message === "login") return;
    treeList.set(store, { error: error.message, entries: [] });
  }
  renderTree();
}

fetch("/api/session")
  .then((res) => res.json())
  .then((session) => {
    if (session.authed) renderApp();
    else renderGate(session);
  })
  .catch((error) => {
    app.textContent = error.message;
  });

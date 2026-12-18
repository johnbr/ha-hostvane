/*
 * hostvane-card: one Linux host at a glance, from the hostvane integration.
 *
 * Live readings come from the integration's websocket (`hostvane/subscribe`),
 * not from entities, so the card can show readings whose entities are
 * disabled. Charts are seeded from the recorder history of the entities that
 * are enabled, then extended with each poll.
 *
 * No build step and no dependencies: the integration serves this file and
 * registers it with the frontend.
 */

const CARD_VERSION = "0.4.0";

const BASIC = ["cpu", "memory", "network", "storage", "processes"];
const SECTIONS = {
  cpu: "CPU",
  memory: "Memory",
  network: "Network",
  storage: "Storage",
  processes: "Top processes",
  pressure: "Pressure",
  temperatures: "Temperatures",
  gpu: "GPU",
  disks: "Disk activity",
  cgroups: "Containers and cgroups",
  services: "Services",
  system: "System",
};
const EXTRAS = Object.keys(SECTIONS).filter((s) => !BASIC.includes(s));

const STATUS = {
  online: { label: "Online", color: "var(--success-color, #43a047)" },
  asleep: { label: "Asleep", color: "var(--hv-indigo, #5c6bc0)" },
  rebooting: { label: "Rebooting", color: "var(--warning-color, #ffa000)" },
  stopped: { label: "Stopped", color: "var(--disabled-text-color, #9e9e9e)" },
  offline: { label: "Offline", color: "var(--error-color, #db4437)" },
};

const C = {
  cpu: "var(--hv-cpu, var(--blue-color, #4f8ef7))",
  mem: "var(--hv-mem, var(--purple-color, #9b6bdf))",
  rx: "var(--hv-rx, var(--teal-color, #1fb5a6))",
  tx: "var(--hv-tx, var(--orange-color, #f08c3a))",
  gpu: "var(--hv-gpu, var(--green-color, #4caf50))",
};

// Units HA may display a data-rate sensor in, as bytes per second.
const RATE_UNITS = {
  "B/s": 1, "kB/s": 1e3, "MB/s": 1e6, "GB/s": 1e9,
  "KiB/s": 1024, "MiB/s": 1024 ** 2, "GiB/s": 1024 ** 3,
  "bit/s": 1 / 8, "kbit/s": 125, "Mbit/s": 125e3, "Gbit/s": 125e6,
};

// ------------------------------------------------------------------ format

const esc = (s) =>
  String(s ?? "").replace(/[&<>"']/g, (c) => `&#${c.charCodeAt(0)};`);

const num = (v) => (typeof v === "number" && isFinite(v) ? v : null);

function pct(v, digits = 0) {
  v = num(v);
  return v === null ? "–" : `${v.toFixed(v < 10 && digits === 0 ? 1 : digits)}%`;
}

function bytes(v, digits = 1) {
  v = num(v);
  if (v === null) return "–";
  const units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
  let i = 0;
  while (Math.abs(v) >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(i === 0 ? 0 : v >= 100 ? 0 : digits)} ${units[i]}`;
}

function rate(v, unit) {
  v = num(v);
  if (v === null) return "–";
  if (unit === "bytes") return `${bytes(v)}/s`;
  let b = v * 8;
  const units = ["bit/s", "kbit/s", "Mbit/s", "Gbit/s"];
  let i = 0;
  while (b >= 1000 && i < units.length - 1) {
    b /= 1000;
    i++;
  }
  return `${b.toFixed(i === 0 || b >= 100 ? 0 : 1)} ${units[i]}`;
}

function duration(s) {
  s = num(s);
  if (s === null) return "–";
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  if (d) return `${d}d ${h}h`;
  if (h) return `${h}h ${m}m`;
  return `${Math.max(m, 0)}m`;
}

function since(iso) {
  const t = Date.parse(iso);
  return isNaN(t) ? "" : duration((Date.now() - t) / 1000);
}

function level(v, warn = 75, crit = 90) {
  v = num(v) ?? 0;
  if (v >= crit) return "var(--error-color, #db4437)";
  if (v >= warn) return "var(--warning-color, #ffa000)";
  return null;
}

function tempName(t) {
  if (t.cpu) return "CPU";
  if (/^temp\d+$/.test(t.label || "")) return `${t.chip} ${t.label.slice(4)}`;
  if (t.chip === "coretemp") return t.label;
  return `${t.chip} ${t.label}`.trim();
}

function tempColor(c) {
  c = num(c) ?? 0;
  if (c >= 85) return "var(--error-color, #db4437)";
  if (c >= 70) return "var(--warning-color, #ffa000)";
  if (c >= 50) return "var(--amber-color, #ffc107)";
  return "var(--hv-cool, var(--light-blue-color, #4fc3f7))";
}

// ------------------------------------------------------------------ charts

/**
 * Split a series at its breaks: a point with a null value marks readings
 * stopping (unavailable, asleep). A value holds until the next point, as in
 * the recorder, which only stores changes.
 */
function runs(pts) {
  const out = [];
  let cur = [];
  for (const p of pts) {
    if (p[1] === null) {
      if (cur.length) cur.push([p[0], cur[cur.length - 1][1]]);
      if (cur.length) out.push(cur);
      cur = [];
      continue;
    }
    cur.push(p);
  }
  if (cur.length) out.push(cur);
  return out;
}

/** A tidy top for a percentage axis: the smallest step above the peak. */
function pctMax(pts) {
  const peak = Math.max(0, ...(pts || []).map((p) => p[1] ?? 0));
  return [10, 25, 50, 75, 100].find((m) => m >= peak * 1.15) || 100;
}

/**
 * An SVG area chart. `series` is [{pts: [[t, v]], color, fill}], drawn in
 * order; x spans [t0, t1], y spans [0, max].
 */
function chart(series, t0, t1, max, height = 56) {
  const W = 300;
  const H = height;
  const x = (t) => ((t - t0) / (t1 - t0)) * W;
  const y = (v) => H - 2 - (Math.min(v, max) / max) * (H - 4);
  let defs = "";
  let body = "";
  series.forEach((s, i) => {
    const id = `g${i}${Math.random().toString(36).slice(2, 7)}`;
    if (s.fill) {
      defs += `<linearGradient id="${id}" x1="0" x2="0" y1="0" y2="1">
        <stop offset="0" stop-color="${s.color}" stop-opacity="0.38"/>
        <stop offset="1" stop-color="${s.color}" stop-opacity="0.02"/></linearGradient>`;
    }
    for (const run of runs(s.pts)) {
      if (run.length < 2) continue;
      const line = run
        .map((p, j) => `${j ? "L" : "M"}${x(p[0]).toFixed(1)},${y(p[1]).toFixed(1)}`)
        .join("");
      if (s.fill) {
        const a = x(run[0][0]).toFixed(1);
        const b = x(run[run.length - 1][0]).toFixed(1);
        body += `<path d="${line}L${b},${H}L${a},${H}Z" fill="url(#${id})" stroke="none"/>`;
      }
      body += `<path d="${line}" fill="none" stroke="${s.color}" stroke-width="1.6"
        stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke"
        ${s.dash ? 'stroke-dasharray="3 3"' : ""}/>`;
    }
  });
  return `<svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none"
    style="height:${H}px"><defs>${defs}</defs>${body}</svg>`;
}

function bar(value, color, extra = "") {
  const v = Math.max(0, Math.min(100, num(value) ?? 0));
  return `<div class="bar ${extra}"><div style="width:${v}%;background:${
    level(v) || color
  }"></div></div>`;
}

// ------------------------------------------------------------------ card

class HostvaneCard extends HTMLElement {
  static getConfigForm() {
    return {
      schema: [
        {
          name: "device_id",
          required: true,
          selector: { device: { integration: "hostvane" } },
        },
        { name: "name", selector: { text: {} } },
        {
          type: "grid",
          name: "",
          schema: [
            {
              name: "hours_to_show",
              selector: { number: { min: 1, max: 168, mode: "box", unit_of_measurement: "h" } },
            },
            {
              name: "process_count",
              selector: { number: { min: 3, max: 50, mode: "box" } },
            },
          ],
        },
        {
          name: "sections",
          selector: {
            select: {
              multiple: true,
              mode: "list",
              options: Object.entries(SECTIONS).map(([value, label]) => ({ value, label })),
            },
          },
        },
        { name: "show_more", selector: { boolean: {} } },
        {
          name: "network_unit",
          selector: {
            select: {
              mode: "dropdown",
              options: [
                { value: "bits", label: "bits per second" },
                { value: "bytes", label: "bytes per second" },
              ],
            },
          },
        },
      ],
      computeLabel: (s) =>
        ({
          device_id: "Host",
          name: "Name (optional)",
          hours_to_show: "Chart history",
          process_count: "Processes in the top list",
          sections: "Always shown",
          show_more: "“Show more” reveals the other sections",
          network_unit: "Network rates in",
        })[s.name],
    };
  }

  static getStubConfig(hass) {
    const ent = Object.values(hass?.entities || {}).find(
      (e) => e.platform === "hostvane" && e.device_id,
    );
    return { device_id: ent?.device_id || "" };
  }

  setConfig(config) {
    if (!config || !config.device_id) {
      throw new Error("Choose a hostvane host (device_id)");
    }
    const prev = this._config;
    this._config = {
      hours_to_show: 6,
      process_count: 10,
      sections: BASIC,
      show_more: true,
      network_unit: "bits",
      ...config,
    };
    if (prev && (prev.device_id !== config.device_id || prev.hours_to_show !== this._config.hours_to_show)) {
      this._unsubscribe();
      this._snap = null;
      this._series = null;
      this._fine = null;
    }
    this._subscribe();
    this._render();
  }

  set hass(hass) {
    const first = !this._hass;
    this._hass = hass;
    if (first) this._subscribe();
  }

  connectedCallback() {
    this._subscribe();
  }

  disconnectedCallback() {
    this._unsubscribe();
  }

  getCardSize() {
    return 8;
  }

  getGridOptions() {
    return { columns: 12, min_columns: 6, rows: "auto" };
  }

  // ---------------------------------------------------------------- data

  async _subscribe() {
    if (this._unsub || this._subscribing || !this._hass || !this._config || !this.isConnected) return;
    this._subscribing = true;
    try {
      this._unsub = await this._hass.connection.subscribeMessage(
        (snap) => this._onSnapshot(snap),
        {
          type: "hostvane/subscribe",
          device_id: this._config.device_id,
          hours: Math.min(24, this._config.hours_to_show),
        },
      );
      this._error = null;
    } catch (err) {
      this._error = err?.message || String(err);
      this._render();
      clearTimeout(this._retry);
      this._retry = setTimeout(() => this._subscribe(), 30000);
    } finally {
      this._subscribing = false;
    }
    // An entry reload replaces the coordinator this subscription listens
    // to; resubscribe if it falls silent for three polls.
    clearInterval(this._watch);
    this._watch = setInterval(() => {
      const quiet = (Date.now() - (this._lastEvent || 0)) / 1000;
      const interval = this._snap?.interval || 60;
      if (this._unsub && quiet > Math.max(3 * interval, 360)) {
        this._unsubscribe();
        this._subscribe();
      }
    }, 60000);
  }

  _unsubscribe() {
    clearInterval(this._watch);
    clearTimeout(this._retry);
    if (this._unsub) {
      const unsub = this._unsub;
      this._unsub = null;
      Promise.resolve(unsub()).catch(() => {});
    }
  }

  _onSnapshot(snap) {
    this._lastEvent = Date.now();
    this._snap = snap;
    if (!this._series) this._loadHistory();
    this._appendLive(snap);
    this._ingestFine(snap.history);
    if (this._procs?.open) this._loadProcesses();
    this._render();
  }

  _nic() {
    const nets = this._snap?.metrics?.network || [];
    return nets.find((n) => n.name === this._config.network) || nets[0];
  }

  _appendLive(snap) {
    const m = snap.metrics;
    if (!m || !this._series) return;
    if (snap.state !== "online") {
      for (const s of Object.values(this._series)) {
        if (s.length && s[s.length - 1][1] !== null) s.push([Date.parse(snap.since) / 1000, null]);
      }
      return;
    }
    const t = m.time;
    const push = (k, v) => {
      if (num(v) === null) return;
      const s = (this._series[k] ||= []);
      if (!s.length || t > s[s.length - 1][0]) s.push([t, v]);
    };
    push("cpu", m.cpu?.usage);
    push("mem", m.memory?.used_percent);
    const nic = this._nic();
    if (nic) {
      push("rx", nic.rx_bytes_per_s);
      push("tx", nic.tx_bytes_per_s);
    }
    const g = (m.gpus || [])[0];
    if (g) push("gpu", g.utilization);
    const cut = Date.now() / 1000 - this._config.hours_to_show * 3600;
    for (const k of Object.keys(this._series)) {
      const s = this._series[k];
      while (s.length && s[0][0] < cut) s.shift();
    }
  }

  /**
   * The agent's 10-s points (HA keeps the last day in memory, never in the
   * recorder). Where they exist they replace the once-a-poll readings.
   */
  _ingestFine(h) {
    if (!h || !h.t || !h.t.length) return;
    const f = (this._fine ||= { step: h.step || 10, t: [], cpu: [], mem: [], net: {} });
    f.step = h.step || f.step;
    const n = f.t.length;
    const last = n ? f.t[n - 1] : -Infinity;
    const i0 = h.t.findIndex((t) => t > last);
    if (i0 < 0) return;
    const take = (a) => {
      const v = (a || []).slice(i0);
      while (v.length < h.t.length - i0) v.push(null);
      return v;
    };
    f.t.push(...h.t.slice(i0));
    f.cpu.push(...take(h.cpu));
    f.mem.push(...take(h.memory));
    for (const [name, v] of Object.entries(h.network || {})) {
      const e = (f.net[name] ||= { rx: new Array(n).fill(null), tx: new Array(n).fill(null) });
      e.rx.push(...take(v.rx));
      e.tx.push(...take(v.tx));
    }
    for (const e of Object.values(f.net)) {
      while (e.rx.length < f.t.length) e.rx.push(null);
      while (e.tx.length < f.t.length) e.tx.push(null);
    }
    const cut = Date.now() / 1000 - this._config.hours_to_show * 3600 - 3600;
    let k = 0;
    while (k < f.t.length && f.t[k] < cut) k++;
    if (k) {
      for (const a of [f.t, f.cpu, f.mem, ...Object.values(f.net).flatMap((e) => [e.rx, e.tx])]) a.splice(0, k);
    }
    this._ver = (this._ver || 0) + 1;
  }

  /** A chart's points: recorder history, then the 10-s points where held. */
  _pts(k) {
    const base = this._series?.[k] || [];
    const f = this._fine;
    let col = null;
    if (f && f.t.length > 1) {
      if (k === "cpu") col = f.cpu;
      else if (k === "mem") col = f.mem;
      else if (k === "rx" || k === "tx") {
        const nic = this._nic();
        col = nic && f.net[nic.name]?.[k];
      }
    }
    if (!col) return base;
    const key = `${this._ver}:${base.length}:${this._nic()?.name}`;
    const memo = (this._ptsMemo ||= {});
    if (memo[k]?.key === key) return memo[k].pts;
    const start = f.t[0];
    const out = base.filter((p) => p[0] < start);
    const gap = 3 * f.step;
    for (let i = 0; i < f.t.length; i++) {
      // Readings stopped (asleep, agent restarted): break the line.
      if (i > 0 && f.t[i] - f.t[i - 1] > gap) out.push([f.t[i - 1] + f.step, null]);
      out.push([f.t[i], col[i]]);
    }
    // Once-a-poll readings newer than the last 10-s point (none, normally).
    const end = f.t[f.t.length - 1];
    for (const p of base) if (p[0] > end) out.push(p);
    memo[k] = { key, pts: out };
    return out;
  }

  async _loadHistory() {
    this._series = { cpu: [], mem: [], rx: [], tx: [], gpu: [] };
    const ents = this._snap?.entities || {};
    const nic = this._nic();
    const want = {
      cpu: ents.cpu_usage,
      mem: ents.memory_usage,
      rx: nic && ents[`net_${nic.name}_rx`],
      tx: nic && ents[`net_${nic.name}_tx`],
    };
    const g = (this._snap?.metrics?.gpus || [])[0];
    if (g) want.gpu = ents[`gpu_${g.id}_utilization`];
    const ids = Object.values(want).filter(Boolean);
    if (!ids.length || !this._hass) return;
    const start = new Date(Date.now() - this._config.hours_to_show * 3600 * 1000);
    let hist;
    try {
      hist = await this._hass.callWS({
        type: "history/history_during_period",
        start_time: start.toISOString(),
        entity_ids: ids,
        minimal_response: true,
        no_attributes: true,
        significant_changes_only: false,
      });
    } catch (err) {
      return;
    }
    for (const [k, eid] of Object.entries(want)) {
      if (!eid || !hist[eid]) continue;
      let factor = 1;
      if (k === "rx" || k === "tx") {
        const unit = this._hass.states[eid]?.attributes?.unit_of_measurement;
        factor = RATE_UNITS[unit] ?? 1;
      }
      const pts = [];
      for (const st of hist[eid]) {
        const v = parseFloat(st.s);
        const t = st.lu ?? st.lc;
        if (t) pts.push([t, isFinite(v) ? v * factor : null]);
      }
      // Live points that arrived while history loaded come after these.
      const live = this._series[k] || [];
      const last = pts.length ? pts[pts.length - 1][0] : 0;
      this._series[k] = pts.concat(live.filter((p) => p[0] > last));
    }
    this._render();
  }

  async _loadProcesses() {
    const p = this._procs;
    if (!p || p.loading) return;
    p.loading = true;
    try {
      const res = await this._hass.callWS({
        type: "hostvane/processes",
        device_id: this._config.device_id,
        sort: p.sort,
        limit: Math.max(3, Math.min(50, Number(this._config.process_count) || 10)),
      });
      p.list = res.processes;
      p.error = null;
    } catch (err) {
      p.error = err?.message || String(err);
    } finally {
      p.loading = false;
      this._render();
    }
  }

  // ---------------------------------------------------------------- actions

  _onClick(ev) {
    const el = ev.composedPath().find((n) => n.dataset?.action);
    if (!el) return;
    const { action, arg } = el.dataset;
    if (action === "more") {
      this._more = !this._more;
    } else if (action === "procs") {
      if (this._procs?.open && this._procs.sort === arg) {
        this._procs.open = false;
      } else {
        this._procs = { open: true, sort: arg, list: this._procs?.sort === arg ? this._procs.list : null };
        this._loadProcesses();
      }
    } else if (action === "sort") {
      this._procs.sort = arg;
      this._procs.list = null;
      this._loadProcesses();
    } else if (action === "idle") {
      this._idleDisks = !this._idleDisks;
    } else if (action === "services") {
      this._services = !this._services;
    } else if (action === "info") {
      const eid = this._snap?.entities?.[arg];
      if (eid) {
        this.dispatchEvent(
          new CustomEvent("hass-more-info", { bubbles: true, composed: true, detail: { entityId: eid } }),
        );
      }
      return;
    }
    this._render();
  }

  _onPointer(ev) {
    const box = ev.target.closest?.(".plot");
    const tip = box?.querySelector(".tip");
    if (!box || !tip) return;
    const series = this._tips?.[box.dataset.plot];
    if (!series) return;
    const r = box.getBoundingClientRect();
    const f = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width));
    const t = series.t0 + f * (series.t1 - series.t0);
    const parts = [];
    let at = null;
    for (const s of series.lines) {
      const p = holding(s.pts, t);
      if (!p || p[1] === null) continue;
      at ??= t;
      parts.push(`<span style="color:${s.color}">●</span> ${esc(s.fmt(p[1]))}`);
    }
    if (!parts.length) {
      tip.style.display = "none";
      return;
    }
    const time = new Date(at * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    tip.innerHTML = `<b>${time}</b> ${parts.join(" ")}`;
    tip.style.display = "block";
    const left = ((at - series.t0) / (series.t1 - series.t0)) * r.width;
    tip.style.left = `${Math.min(Math.max(left, 60), r.width - 60)}px`;
    box.querySelector(".cursor").style.cssText = `display:block;left:${left}px`;
  }

  _onLeave(ev) {
    const box = ev.target.closest?.(".plot");
    if (!box) return;
    box.querySelector(".tip").style.display = "none";
    box.querySelector(".cursor").style.display = "none";
  }

  // ---------------------------------------------------------------- render

  _render() {
    if (!this._config) return;
    if (!this.shadowRoot) {
      this.attachShadow({ mode: "open" });
      this.shadowRoot.addEventListener("click", (e) => this._onClick(e));
      this.shadowRoot.addEventListener("pointermove", (e) => this._onPointer(e));
      this.shadowRoot.addEventListener("pointerout", (e) => this._onLeave(e));
    }
    this._tips = {};
    const s = this._snap;
    let body;
    if (this._error && !s) {
      body = `<div class="empty">Can't reach this host's data: ${esc(this._error)}</div>`;
    } else if (!s) {
      body = `<div class="empty">Loading…</div>`;
    } else {
      body = this._renderHost(s);
    }
    this.shadowRoot.innerHTML = `<style>${STYLE}</style><ha-card>${body}</ha-card>`;
    // A reading whose entity is disabled (or absent) has nothing to open:
    // don't dress it up as a link.
    const ents = this._snap?.entities || {};
    for (const el of this.shadowRoot.querySelectorAll('[data-action="info"]')) {
      if (ents[el.dataset.arg]) continue;
      el.removeAttribute("data-action");
      el.classList.add("noinfo");
      el.title = "No history: this reading's entity is disabled in Home Assistant";
    }
  }

  _renderHost(s) {
    const m = s.metrics || {};
    const cfg = this._config;
    const shown = new Set(cfg.sections || BASIC);
    const more = this._more;
    const st = STATUS[s.state] || STATUS.offline;
    const info = s.info || {};
    const hw = info.hardware || {};
    const sub = [
      info.os?.pretty_name || info.os?.name,
      hw.cpu_model?.replace(/\(R\)|\(TM\)|CPU|@.*$/g, "").replace(/\s+/g, " ").trim(),
      info.cpus && `${info.cpus} cores`,
      info.memory_total && bytes(info.memory_total, 0),
    ].filter(Boolean);
    const stale = s.state !== "online";
    const uptime = m.uptime?.seconds;

    const sections = [];
    const add = (key, html) => {
      if (!html) return;
      if (shown.has(key) || more) sections.push(html);
    };
    // CPU and memory share a row of tiles.
    const tiles = [];
    if (shown.has("cpu") || more) tiles.push(this._cpuTile(m));
    if (shown.has("memory") || more) tiles.push(this._memTile(m));
    if (tiles.length) sections.push(`<div class="tiles">${tiles.join("")}</div>`);
    add("network", this._network(m));
    add("storage", this._storage(m));
    add("processes", this._processes(m));
    add("gpu", this._gpu(m));
    add("pressure", this._pressure(m));
    add("temperatures", this._temps(m));
    add("disks", this._disks(m));
    add("cgroups", this._cgroups(m));
    add("services", this._servicesSection(m));
    add("system", this._system(m, s));

    const hidden = Object.keys(SECTIONS).filter((k) => !shown.has(k));
    const toggle =
      cfg.show_more && hidden.length
        ? `<button class="more" data-action="more">${more ? "Show less" : "Show more"}
            <ha-icon icon="mdi:chevron-${more ? "up" : "down"}"></ha-icon></button>`
        : "";

    return `
      <div class="head">
        <div class="avatar" style="--st:${st.color}"><ha-icon icon="mdi:server"></ha-icon></div>
        <div class="title">
          <div class="name">${esc(cfg.name || s.name || info.hostname)}</div>
          <div class="sub">${esc(sub.join(" · "))}</div>
        </div>
        <div class="right">
          <span class="pill" style="--st:${st.color}" data-action="info" data-arg="status">${st.label}</span>
          <span class="up">${
            stale ? `for ${since(s.since)}` : uptime ? `up ${duration(uptime)}` : ""
          }</span>
        </div>
      </div>
      ${stale ? `<div class="note">${this._staleNote(s)}</div>` : ""}
      ${this._alerts(m)}
      <div class="body ${stale ? "dim" : ""}">${sections.join("")}</div>
      ${toggle}`;
  }

  _staleNote(s) {
    const when = since(s.since);
    switch (s.state) {
      case "asleep":
        return `<ha-icon icon="mdi:sleep"></ha-icon> Asleep for ${when}; showing the last readings.`;
      case "rebooting":
        return `<ha-icon icon="mdi:restart"></ha-icon> Rebooting (${when}).`;
      case "stopped":
        return `<ha-icon icon="mdi:stop-circle-outline"></ha-icon> The agent was stopped ${when} ago.`;
      default:
        return `<ha-icon icon="mdi:lan-disconnect"></ha-icon> Not answering for ${when}.`;
    }
  }

  _alerts(m) {
    const out = [];
    const hung = m.processes?.hung || [];
    if (hung.length) {
      const names = hung.slice(0, 3).map((h) => `${h.name} (${duration(h.seconds)})`);
      out.push(["mdi:timer-sand-paused", `Hung tasks: ${names.join(", ")}${hung.length > 3 ? "…" : ""}`, "hung_tasks"]);
    }
    const bad = (m.services?.services || []).filter((x) => x.state === "failed" || x.state === "crashed");
    if (bad.length) {
      out.push(["mdi:alert-circle", `Failed: ${bad.map((x) => x.name).join(", ")}`, "services"]);
    }
    if (m.clock && m.clock.synced === false) {
      out.push(["mdi:clock-alert-outline", "Clock not synchronised", "clock"]);
    }
    if ((m.kernel?.memory_errors_uncorrected || 0) > 0) {
      out.push(["mdi:memory", `${m.kernel.memory_errors_uncorrected} uncorrected memory errors`, "memory_errors_uncorrected"]);
    }
    if (!out.length) return "";
    return `<div class="alerts">${out
      .map(([icon, text, key]) => `<div class="alert" data-action="info" data-arg="${key}">
        <ha-icon icon="${icon}"></ha-icon><span>${esc(text)}</span></div>`)
      .join("")}</div>`;
  }

  _plot(key, lines, max, fmt, height) {
    const now = Date.now() / 1000;
    const t0 = now - this._config.hours_to_show * 3600;
    const gap = Math.max(3 * (this._snap?.interval || 60), 300);
    const online = this._snap?.state === "online";
    const withData = lines
      .filter((l) => l.pts && l.pts.filter((p) => p[1] !== null).length > 1)
      .map((l) => {
        const last = l.pts[l.pts.length - 1];
        const pts = l.pts.filter((p) => p[0] >= t0 - 3600);
        return online && last[1] !== null ? { ...l, pts: [...pts, [now, last[1]]] } : { ...l, pts };
      });
    if (!withData.length) {
      return `<div class="plot nodata" style="height:${height}px"><span>collecting…</span></div>`;
    }
    this._tips[key] = { t0, t1: now, gap, lines: withData.map((l) => ({ ...l, fmt })) };
    return `<div class="plot" data-plot="${key}">${chart(withData, t0, now, max, height)}
      <div class="cursor"></div><div class="tip"></div></div>`;
  }

  _cpuTile(m) {
    const cpu = m.cpu || {};
    const load = m.load || {};
    const plot = this._plot("cpu", [{ pts: this._pts("cpu"), color: C.cpu, fill: true }], pctMax(this._pts("cpu")), (v) => pct(v), 56);
    const temp = (m.temperatures || []).find((t) => t.cpu);
    return `<div class="tile" data-action="info" data-arg="cpu_usage">
      <div class="tile-head"><span class="label"><ha-icon icon="mdi:cpu-64-bit"></ha-icon>CPU${
        temp ? `<span class="chip" style="--c:${tempColor(temp.celsius)}">${Math.round(temp.celsius)}°C</span>` : ""
      }</span>
        <span class="big" style="color:${level(cpu.usage) || C.cpu}">${pct(cpu.usage)}</span></div>
      ${plot}
      <div class="facts">
        <span>load <b>${num(load["1m"])?.toFixed(2) ?? "–"}</b> · ${num(load["15m"])?.toFixed(2) ?? "–"}</span>
        <span>iowait <b>${pct(cpu.iowait)}</b></span>
        ${num(m.cpu_peak) !== null ? `<span title="Highest 10-second reading in the last poll">peak <b>${pct(m.cpu_peak)}</b></span>` : ""}
      </div></div>`;
  }

  _memTile(m) {
    const mem = m.memory || {};
    const plot = this._plot("mem", [{ pts: this._pts("mem"), color: C.mem, fill: true }], pctMax(this._pts("mem")), (v) => pct(v), 56);
    const swap = num(mem.swap_total) ? `swap <b>${pct(mem.swap_used_percent)}</b>` : "no swap";
    return `<div class="tile" data-action="info" data-arg="memory_usage">
      <div class="tile-head"><span class="label"><ha-icon icon="mdi:memory"></ha-icon>Memory</span>
        <span class="big" style="color:${level(mem.used_percent) || C.mem}">${pct(mem.used_percent)}</span></div>
      ${plot}
      <div class="facts">
        <span><b>${bytes(mem.used)}</b> of ${bytes(mem.total, 0)}</span>
        <span>${swap}</span>
      </div></div>`;
  }

  _network(m) {
    const nic = this._nic();
    if (!nic) return "";
    const unit = this._config.network_unit;
    const rx = this._pts("rx");
    const tx = this._pts("tx");
    const peak = Math.max(1, ...rx.map((p) => p[1] ?? 0), ...tx.map((p) => p[1] ?? 0));
    const plot = this._plot(
      "net",
      [
        { pts: rx, color: C.rx, fill: true },
        { pts: tx, color: C.tx, fill: false },
      ],
      peak * 1.1,
      (v) => rate(v, unit),
      64,
    );
    const others = (m.network || []).filter((n) => n !== nic);
    return `<section>
      <div class="sec-head" data-action="info" data-arg="net_${esc(nic.name)}_rx">
        <span class="label"><ha-icon icon="mdi:swap-vertical"></ha-icon>Network <span class="muted">${esc(nic.name)}</span></span>
        <span class="rates"><span style="color:${C.rx}">↓ <b>${rate(nic.rx_bytes_per_s, unit)}</b></span>
          <span style="color:${C.tx}">↑ <b>${rate(nic.tx_bytes_per_s, unit)}</b></span></span>
      </div>
      ${plot}
      ${others
        .map((n) => `<div class="row small"><span>${esc(n.name)}</span>
          <span class="muted">↓ ${rate(n.rx_bytes_per_s, unit)} · ↑ ${rate(n.tx_bytes_per_s, unit)}</span></div>`)
        .join("")}
    </section>`;
  }

  _storage(m) {
    const fs = m.filesystems || [];
    if (!fs.length) return "";
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:harddisk"></ha-icon>Storage</span></div>
      ${fs
        .map((f) => `<div class="meter" data-action="info" data-arg="fs_${esc(f.id)}_used">
          <span class="m-name" title="${esc(f.device)} (${esc(f.fstype)})">${esc(f.mount)}</span>
          ${bar(f.used_percent, C.cpu)}
          <span class="m-val">${pct(f.used_percent)}</span>
          <span class="m-sub">${bytes(f.available, 0)} free</span></div>`)
        .join("")}</section>`;
  }

  _processes(m) {
    const p = m.processes;
    if (!p) return "";
    const lead = (kind) => (p[kind] || [])[0];
    const c = lead("top_cpu");
    const r = lead("top_memory");
    const open = this._procs?.open;
    const row = (kind, icon, label, proc, value) => {
      const active = open && this._procs.sort === kind;
      return `<div class="lead ${active ? "active" : ""}" data-action="procs" data-arg="${kind}">
        <ha-icon icon="${icon}"></ha-icon>
        <span class="l-label">${label}</span>
        <span class="l-name">${esc(proc?.name ?? "–")}</span>
        <span class="l-val">${value}</span>
        <ha-icon class="chev" icon="mdi:chevron-${active ? "up" : "down"}"></ha-icon></div>`;
    };
    let list = "";
    if (open) {
      const { sort, list: procs, error } = this._procs;
      const n = this._config.process_count;
      const peak = Math.max(1e-9, ...(procs || []).map((x) => (sort === "cpu" ? x.cpu : x.memory) || 0));
      list = `<div class="plist">
        <div class="seg"><span>Top ${n} by</span>
          <button class="${sort === "cpu" ? "on" : ""}" data-action="sort" data-arg="cpu">CPU</button>
          <button class="${sort === "memory" ? "on" : ""}" data-action="sort" data-arg="memory">Memory</button></div>
        ${
          error
            ? `<div class="muted pad">${esc(error)}</div>`
            : !procs
              ? `<div class="muted pad">Loading…</div>`
              : procs
                  .map((x) => {
                    const v = sort === "cpu" ? x.cpu : x.memory;
                    return `<div class="proc">
                      <div class="p-top"><span class="p-name" title="pid ${x.pid}">${esc(x.name)}</span>
                        <span class="p-cpu">${pct(x.cpu, 1)}</span><span class="p-mem">${bytes(x.memory)}</span></div>
                      <div class="p-sub"><span>${esc(x.user)} · pid ${x.pid} · ${x.threads ?? "?"} threads${
                        x.state === "D" ? ' · <b class="warn">D</b>' : ""
                      }</span></div>
                      ${bar(((v || 0) / peak) * 100, sort === "cpu" ? C.cpu : C.mem, "thin plain")}
                    </div>`;
                  })
                  .join("")
        }</div>`;
    }
    return `<section>
      <div class="sec-head"><span class="label"><ha-icon icon="mdi:format-list-numbered"></ha-icon>Processes</span>
        <span class="muted small">${p.total ?? "–"} processes · ${p.threads ?? "–"} threads${
          p.blocked ? ` · <b class="warn">${p.blocked} blocked</b>` : ""
        }</span></div>
      ${row("cpu", "mdi:speedometer", "CPU", c, pct(c?.cpu, 1))}
      ${row("memory", "mdi:memory", "Memory", r, bytes(r?.memory))}
      ${list}</section>`;
  }

  _gpu(m) {
    const gpus = m.gpus || [];
    if (!gpus.length) return "";
    return gpus
      .map((g, i) => {
        const plot =
          i === 0
            ? this._plot("gpu", [{ pts: this._series?.gpu, color: C.gpu, fill: true }], pctMax(this._series?.gpu), (v) => pct(v), 40)
            : "";
        return `<section><div class="sec-head" data-action="info" data-arg="gpu_${esc(g.id)}_utilization">
          <span class="label"><ha-icon icon="mdi:expansion-card"></ha-icon>${esc(g.name || "GPU")}</span>
          <span class="big sm" style="color:${C.gpu}">${pct(g.utilization)}</span></div>
          ${plot}
          <div class="meter"><span class="m-name">VRAM</span>${bar(g.memory_percent, C.gpu)}
            <span class="m-val">${pct(g.memory_percent)}</span><span class="m-sub">${bytes(g.memory_used)} of ${bytes(g.memory_total, 0)}</span></div>
          <div class="chips">
            ${num(g.temperature) !== null ? `<span class="chip" style="--c:${tempColor(g.temperature)}">${Math.round(g.temperature)}°C</span>` : ""}
            ${num(g.power) !== null ? `<span class="chip">${g.power.toFixed(0)} W</span>` : ""}
            ${num(g.fan) !== null ? `<span class="chip">fan ${pct(g.fan)}</span>` : ""}
          </div></section>`;
      })
      .join("");
  }

  _pressure(m) {
    const p = m.pressure;
    if (!p) {
      return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:gauge"></ha-icon>Pressure</span></div>
        <div class="muted small pad">Not reported: boot the host with <code>psi=1</code>.</div></section>`;
    }
    const rows = [
      ["cpu", "CPU", "pressure_cpu"],
      ["memory", "Memory", "pressure_memory"],
      ["io", "I/O", "pressure_io"],
    ];
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:gauge"></ha-icon>Pressure</span>
      <span class="muted small">time stalled · some / full</span></div>
      ${rows
        .map(([k, label, key]) => {
          const v = p[k] || {};
          return `<div class="meter" data-action="info" data-arg="${key}"><span class="m-name">${label}</span>
            ${bar(v.some * 2, C.cpu)}<span class="m-val">${pct(v.some, 1)}</span>
            <span class="m-sub">${k === "cpu" && !v.full ? "" : `full ${pct(v.full, 1)}`}</span></div>`;
        })
        .join("")}</section>`;
  }

  _temps(m) {
    const all = (m.temperatures || []).filter((t) => num(t.celsius) !== null);
    // One CPU reading: the agent's chosen one (package / Tctl). The other
    // inputs on the same chip are per-core or per-die and only crowd the grid.
    const cpuChips = new Set(all.filter((t) => t.cpu).map((t) => t.chip));
    const temps = all.filter((t) => t.cpu || !cpuChips.has(t.chip));
    if (!temps.length) return "";
    const sorted = [...temps].sort((a, b) => b.cpu - a.cpu || b.celsius - a.celsius);
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:thermometer"></ha-icon>Temperatures</span></div>
      <div class="temps">${sorted
        .map((t) => `<div class="temp" data-action="info" data-arg="temp_${esc(t.id)}" style="--c:${tempColor(t.celsius)}">
          <span class="t-val">${t.celsius.toFixed(0)}°</span>
          <span class="t-name" title="${esc(`${t.chip} ${t.label}`)}">${esc(tempName(t))}</span></div>`)
        .join("")}</div></section>`;
  }

  _disks(m) {
    const all = (m.disks || []).slice().sort((a, b) => (b.busy_percent || 0) - (a.busy_percent || 0));
    if (!all.length) return "";
    const busy = (d) => (d.busy_percent || 0) >= 0.05 || d.read_bytes_per_s || d.write_bytes_per_s;
    const disks = this._idleDisks ? all : all.filter(busy);
    const idle = all.length - all.filter(busy).length;
    const unit = "bytes";
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:harddisk-plus"></ha-icon>Disk activity</span>
      <span class="muted small">busy · read / write</span></div>
      ${disks
        .map((d) => `<div class="meter" data-action="info" data-arg="disk_${esc(d.name)}_busy"><span class="m-name">${esc(d.name)}</span>
          ${bar(d.busy_percent, C.tx)}<span class="m-val">${pct(d.busy_percent)}</span>
          <span class="m-sub">${rate(d.read_bytes_per_s, unit)} / ${rate(d.write_bytes_per_s, unit)}</span></div>`)
        .join("")}
      ${idle ? `<div class="link" data-action="idle">${this._idleDisks ? "Hide" : "Show"} ${idle} idle</div>` : ""}</section>`;
  }

  _cgroups(m) {
    const groups = m.cgroups || [];
    if (!groups.length) return "";
    const total = m.memory?.total;
    const cores = this._snap?.info?.cpus || 1;
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:docker"></ha-icon>Containers and cgroups</span>
      <span class="muted small">CPU (of one core) · memory</span></div>
      ${groups
        .map((g) => `<div class="meter" data-action="info" data-arg="cgroup_${esc(g.id)}_cpu"><span class="m-name">${esc(g.id)}</span>
          ${bar((g.cpu_percent || 0) / cores, C.cpu)}<span class="m-val">${pct(g.cpu_percent)}</span>
          <span class="m-sub">${bytes(g.memory)}${
            g.memory_max ? ` of ${bytes(g.memory_max, 0)}` : total ? ` · ${pct((g.memory / total) * 100)}` : ""
          }</span></div>`)
        .join("")}</section>`;
  }

  _servicesSection(m) {
    const svc = m.services;
    const list = svc?.services || [];
    if (!list.length) return "";
    const by = {};
    for (const x of list) (by[x.state] ||= []).push(x);
    const order = ["failed", "crashed", "stopped", "inactive", "starting", "stopping", "running"];
    const states = Object.keys(by).sort((a, b) => order.indexOf(a) - order.indexOf(b));
    const color = (s) =>
      s === "running"
        ? "var(--success-color, #43a047)"
        : s === "failed" || s === "crashed"
          ? "var(--error-color, #db4437)"
          : "var(--warning-color, #ffa000)";
    const summary = states
      .map((s) => `<span class="chip" style="--c:${color(s)}">${by[s].length} ${esc(s)}</span>`)
      .join("");
    const detail = this._services
      ? `<div class="svc">${list
          .slice()
          .sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state) || a.name.localeCompare(b.name))
          .map((x) => `<span class="svc-i" title="${esc(x.state)}"><i style="background:${color(x.state)}"></i>${esc(x.name)}</span>`)
          .join("")}</div>`
      : "";
    return `<section><div class="sec-head clickable" data-action="services">
      <span class="label"><ha-icon icon="mdi:cog-outline"></ha-icon>Services <span class="muted">${esc(svc.manager || "")}</span></span>
      <span class="chips">${summary}<ha-icon class="chev" icon="mdi:chevron-${this._services ? "up" : "down"}"></ha-icon></span></div>
      ${detail}</section>`;
  }

  _system(m, s) {
    const p = m.processes || {};
    const k = m.kernel || {};
    const vm = m.vm || {};
    const clock = m.clock || {};
    const boot = m.uptime?.boot_time;
    const facts = [
      ["Kernel", esc(s.info?.kernel || "–"), "kernel"],
      ["Booted", boot ? new Date(boot * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" }) : "–", "boot_time"],
      ["Tasks", `${p.running ?? "–"} running · ${p.blocked ?? 0} blocked · ${p.zombie ?? 0} zombie`, "processes"],
      ["Swap traffic", `in ${rate(vm.swap_in_bytes_per_s, "bytes")} · out ${rate(vm.swap_out_bytes_per_s, "bytes")}`, "swap_in"],
      ["OOM kills", `${vm.oom_kills ?? 0}`, "oom_kills"],
      [
        "Clock",
        clock.synced === undefined
          ? "–"
          : `${clock.synced ? "synchronised" : '<b class="warn">not synchronised</b>'} · ±${num(clock.est_error_ms)?.toFixed(2) ?? "–"} ms`,
        "clock",
      ],
      ["Open files", pct(k.open_files_percent, 1), "open_files"],
      ["Connection tracking", pct(k.conntrack_percent, 1), "conntrack"],
      ["Memory errors", `${k.memory_errors_corrected ?? 0} corrected · ${k.memory_errors_uncorrected ?? 0} uncorrected`, "memory_errors_corrected"],
      ["Agent", `hostvane ${esc(s.info?.agent_version || "?")} · poll ${s.interval}s`, "status"],
    ];
    return `<section><div class="sec-head"><span class="label"><ha-icon icon="mdi:information-outline"></ha-icon>System</span></div>
      <div class="facts-grid">${facts
        .map(([label, value, key]) => `<div class="fact" data-action="info" data-arg="${key}"><span>${label}</span><span>${value}</span></div>`)
        .join("")}</div></section>`;
  }
}

/** The point whose value holds at time t (the last one at or before it). */
function holding(pts, t) {
  if (!pts || !pts.length || pts[0][0] > t) return null;
  let lo = 0;
  let hi = pts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (pts[mid][0] <= t) lo = mid;
    else hi = mid - 1;
  }
  return pts[lo];
}

const STYLE = `
:host { display: block; }
ha-card { padding: 16px; overflow: hidden; }
ha-icon { --mdc-icon-size: 18px; }
.empty { padding: 24px; text-align: center; color: var(--secondary-text-color); }
.head { display: flex; align-items: center; gap: 12px; }
.avatar { width: 40px; height: 40px; border-radius: 12px; display: grid; place-items: center; flex: none;
  color: var(--st); background: color-mix(in srgb, var(--st) 16%, transparent); }
.avatar ha-icon { --mdc-icon-size: 22px; }
.title { flex: 1; min-width: 0; }
.name { font-size: 17px; font-weight: 600; line-height: 1.25; }
.sub { font-size: 12px; color: var(--secondary-text-color); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.right { display: flex; flex-direction: column; align-items: flex-end; gap: 3px; }
.pill { font-size: 11px; font-weight: 600; letter-spacing: .3px; padding: 3px 9px; border-radius: 99px; cursor: pointer;
  color: var(--st); background: color-mix(in srgb, var(--st) 15%, transparent); }
.up { font-size: 11px; color: var(--secondary-text-color); }
.note { margin-top: 12px; padding: 8px 10px; border-radius: 10px; font-size: 13px; display: flex; gap: 8px; align-items: center;
  background: color-mix(in srgb, var(--secondary-text-color) 10%, transparent); color: var(--secondary-text-color); }
.alerts { margin-top: 12px; display: grid; gap: 6px; }
.alert { display: flex; gap: 8px; align-items: center; padding: 8px 10px; border-radius: 10px; font-size: 13px; cursor: pointer;
  color: var(--error-color, #db4437); background: color-mix(in srgb, var(--error-color, #db4437) 12%, transparent); }
.body { margin-top: 14px; display: grid; gap: 14px; transition: opacity .3s; }
.body.dim { opacity: .55; }
.tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 10px; }
.tile { border-radius: 14px; padding: 12px 12px 10px; cursor: pointer;
  background: color-mix(in srgb, var(--primary-text-color) 4%, transparent); }
.tile-head, .sec-head { display: flex; justify-content: space-between; align-items: baseline; gap: 8px; }
.sec-head { margin-bottom: 8px; }
.sec-head.clickable, .sec-head[data-action] { cursor: pointer; }
.label { display: inline-flex; align-items: center; gap: 6px; font-size: 13px; font-weight: 600; color: var(--primary-text-color); }
.label ha-icon { color: var(--secondary-text-color); }
.big { font-size: 26px; font-weight: 600; letter-spacing: -.5px; font-variant-numeric: tabular-nums; }
.big.sm { font-size: 20px; }
.facts { display: flex; flex-wrap: wrap; gap: 4px 12px; font-size: 12px; color: var(--secondary-text-color); margin-top: 6px; }
.facts b { color: var(--primary-text-color); font-weight: 600; }
.plot { position: relative; margin-top: 6px; touch-action: pan-y; }
.plot.nodata { display: grid; place-items: center; font-size: 11px; color: var(--secondary-text-color);
  border-radius: 8px; background: color-mix(in srgb, var(--primary-text-color) 3%, transparent); }
.chart { display: block; width: 100%; overflow: visible; }
.cursor { display: none; position: absolute; top: 0; bottom: 0; width: 1px; pointer-events: none;
  background: color-mix(in srgb, var(--primary-text-color) 35%, transparent); }
.tip { display: none; position: absolute; top: -6px; transform: translate(-50%, -100%); pointer-events: none; white-space: nowrap;
  font-size: 11px; padding: 4px 8px; border-radius: 8px; z-index: 2; box-shadow: 0 2px 8px rgba(0,0,0,.18);
  background: var(--card-background-color, #fff); color: var(--primary-text-color); }
.rates { display: flex; gap: 12px; font-size: 13px; font-variant-numeric: tabular-nums; }
.muted { color: var(--secondary-text-color); font-weight: 400; }
.small { font-size: 12px; }
.pad { padding: 6px 0; }
.row { display: flex; justify-content: space-between; margin-top: 4px; }
.meter { display: grid; grid-template-columns: minmax(48px, 22%) 1fr 46px minmax(70px, 26%); align-items: center; gap: 10px;
  font-size: 13px; padding: 3px 0; cursor: pointer; }
.m-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.m-val { text-align: right; font-variant-numeric: tabular-nums; font-weight: 600; }
.m-sub { font-size: 11px; color: var(--secondary-text-color); text-align: right; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.bar { height: 7px; border-radius: 99px; overflow: hidden; background: color-mix(in srgb, var(--primary-text-color) 9%, transparent); }
.bar > div { height: 100%; border-radius: 99px; transition: width .6s ease; }
.bar.thin { height: 3px; margin-top: 5px; }
.lead { display: grid; grid-template-columns: 20px 58px 1fr auto 18px; align-items: center; gap: 8px; padding: 8px 10px; margin-top: 4px;
  border-radius: 10px; font-size: 13px; cursor: pointer; background: color-mix(in srgb, var(--primary-text-color) 4%, transparent); }
.lead.active { background: color-mix(in srgb, var(--primary-color) 12%, transparent); }
.lead > ha-icon:first-child { color: var(--secondary-text-color); }
.l-label { color: var(--secondary-text-color); font-size: 12px; }
.l-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 500; }
.l-val { font-variant-numeric: tabular-nums; font-weight: 600; }
.chev { color: var(--secondary-text-color); }
.plist { margin-top: 6px; padding: 8px 10px; border-radius: 10px; background: color-mix(in srgb, var(--primary-text-color) 3%, transparent); }
.seg { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--secondary-text-color); margin-bottom: 6px; }
.seg button, .more { font: inherit; border: none; cursor: pointer; color: var(--primary-text-color); }
.seg button { padding: 3px 10px; border-radius: 99px; font-size: 12px; background: color-mix(in srgb, var(--primary-text-color) 7%, transparent); }
.seg button.on { background: var(--primary-color); color: var(--text-primary-color, #fff); }
.proc { padding: 6px 0; border-bottom: 1px solid color-mix(in srgb, var(--primary-text-color) 7%, transparent); }
.proc:last-child { border-bottom: none; }
.p-top { display: grid; grid-template-columns: 1fr 56px 74px; gap: 8px; font-size: 13px; }
.p-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-weight: 500; }
.p-cpu, .p-mem { text-align: right; font-variant-numeric: tabular-nums; }
.p-sub { font-size: 11px; color: var(--secondary-text-color); }
.bar.plain > div { opacity: .75; }
.warn { color: var(--warning-color, #ffa000); }
.chips { display: inline-flex; flex-wrap: wrap; gap: 6px; align-items: center; margin-top: 6px; }
.sec-head .chips { margin-top: 0; }
.chip { --c: var(--secondary-text-color); font-size: 11px; font-weight: 600; padding: 2px 8px; border-radius: 99px;
  color: var(--c); background: color-mix(in srgb, var(--c) 14%, transparent); }
.temps { display: grid; grid-template-columns: repeat(auto-fill, minmax(84px, 1fr)); gap: 8px; }
.noinfo { cursor: default !important; }
.temp { border-radius: 10px; padding: 8px 10px; cursor: pointer; background: color-mix(in srgb, var(--c) 12%, transparent); }
.t-val { display: block; font-size: 18px; font-weight: 600; color: var(--c); }
.t-name { display: block; font-size: 11px; color: var(--secondary-text-color); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.svc { display: flex; flex-wrap: wrap; gap: 4px 12px; font-size: 12px; }
.svc-i { display: inline-flex; align-items: center; gap: 5px; }
.svc-i i { width: 7px; height: 7px; border-radius: 50%; }
.facts-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(240px, 1fr)); gap: 2px 16px; }
.fact { display: flex; justify-content: space-between; gap: 10px; font-size: 13px; padding: 4px 0; cursor: pointer;
  border-bottom: 1px solid color-mix(in srgb, var(--primary-text-color) 6%, transparent); }
.fact span:first-child { color: var(--secondary-text-color); }
.fact span:last-child { text-align: right; }
.more { display: flex; align-items: center; justify-content: center; gap: 4px; width: 100%; margin-top: 12px; padding: 6px;
  border-radius: 10px; font-size: 13px; background: transparent; color: var(--secondary-text-color); }
.more:hover { background: color-mix(in srgb, var(--primary-text-color) 5%, transparent); }
code { font-size: 12px; }
.link { font-size: 12px; color: var(--primary-color); cursor: pointer; padding-top: 4px; }
.label .chip { margin-left: 2px; }
`;

customElements.define("hostvane-card", HostvaneCard);
window.customCards = window.customCards || [];
window.customCards.push({
  type: "hostvane-card",
  name: "hostvane host",
  description: "CPU, memory, network, storage and processes of a Linux host, with everything else hostvane reads a tap away.",
  preview: true,
  documentationURL: "https://github.com/johnbr/ha-hostvane#the-card",
});
console.info(`%c hostvane-card %c ${CARD_VERSION} `, "background:#1fb5a6;color:#fff;border-radius:3px 0 0 3px", "background:#333;color:#fff;border-radius:0 3px 3px 0");

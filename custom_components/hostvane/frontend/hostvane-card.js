/*
 * hostvane-card: one Linux host at a glance, from the hostvane integration.
 *
 * Live readings come from the integration's websocket (`hostvane/subscribe`),
 * not from entities, so the card can show readings whose entities are
 * disabled. Charts are seeded from the recorder history of the entities that
 * are enabled, then extended with each poll.
 *
 * "Live" adds a second subscription (`hostvane/realtime`) with a reading a
 * second. It lasts only while somebody looks: see _startLive.
 *
 * No build step and no dependencies: the integration serves this file and
 * registers it with the frontend.
 */

const CARD_VERSION = "0.4.0";

const BASIC = ["cpu", "memory", "network", "storage", "processes"];
const SECTIONS = {
  cpu: "CPU",
  memory: "Memory",
  packages: "Package installs",
  network: "Network",
  storage: "Filesystems",
  disks: "Disks",
  ups: "UPS",
  processes: "Top processes",
  pressure: "Pressure",
  temperatures: "Temperatures",
  gpu: "GPU",
  cgroups: "Containers and cgroups",
  services: "Services",
  system: "System",
};
const EXTRAS = Object.keys(SECTIONS).filter((s) => !BASIC.includes(s));
// Sections whose folds stay as they are left (CPU and memory are tiles, and
// package installs open and close with the run: see _isOpen), and the ones
// open until this browser has chosen otherwise.
const FOLDS = Object.keys(SECTIONS).filter((s) => !["cpu", "memory", "packages"].includes(s));
const DEFAULT_OPEN = ["network"];

// Live: how much the charts show, how long it runs before turning itself off,
// and how long without a reading before giving up.
const LIVE_SPAN = 300;
const LIVE_MAX_MS = 10 * 60 * 1000;
const LIVE_SILENT_MS = 20 * 1000;

// How long the suspend / wake button must be held, as HA's own hold actions.
const HOLD_MS = 500;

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

/** Drive sizes the way drives are sold: decimal, "10 TB". */
function capacity(v) {
  v = num(v);
  if (!v) return "";
  for (const [u, d] of [["TB", 1e12], ["GB", 1e9]]) {
    if (v >= d) return `${+(v / d).toFixed(v / d >= 10 ? 0 : 1)} ${u}`;
  }
  return bytes(v, 0);
}

/** Self-test ages come in whole power-on hours: "now", "5 h ago", "3 d ago". */
function hoursAgo(h) {
  h = num(h);
  if (h === null) return "";
  if (h < 1) return "this hour";
  return h < 48 ? `${h} h ago` : `${Math.round(h / 24)} d ago`;
}

const MANAGERS = { portage: "Portage", apt: "apt", dnf: "dnf" };

/** A clock time, with the day when it isn't within the next or last 20 h. */
function clock(t) {
  const near = Math.abs(t * 1000 - Date.now()) < 20 * 3600 * 1000;
  const time = { hour: "2-digit", minute: "2-digit" };
  return new Date(t * 1000).toLocaleString([], near ? time : { weekday: "short", month: "short", day: "numeric", ...time });
}

const HEALTH = {
  ok: { label: "OK", color: "var(--success-color, #43a047)" },
  warn: { label: "Warning", color: "var(--warning-color, #ffa000)" },
  fail: { label: "Failing", color: "var(--error-color, #db4437)" },
  unknown: { label: "Unknown", color: "var(--disabled-text-color, #9e9e9e)" },
};
const HEALTH_ORDER = { fail: 0, warn: 1, unknown: 2, ok: 3 };

const UPS_STATE = {
  online: { label: "On mains", color: "var(--success-color, #43a047)" },
  on_battery: { label: "On battery", color: "var(--warning-color, #ffa000)" },
  low_battery: { label: "Battery low", color: "var(--error-color, #db4437)" },
  offline: { label: "Not reporting", color: "var(--error-color, #db4437)" },
  unknown: { label: "Unknown", color: "var(--disabled-text-color, #9e9e9e)" },
};

/** Battery charge: red under 25 %, amber under 50 %, green otherwise. */
function chargeColor(v) {
  v = num(v);
  if (v === null) return "var(--disabled-text-color, #9e9e9e)";
  if (v < 25) return "var(--error-color, #db4437)";
  if (v < 50) return "var(--warning-color, #ffa000)";
  return "var(--success-color, #43a047)";
}

/** A bar in a fixed colour, for readings where high is good. */
function plainBar(value, color) {
  const v = Math.max(0, Math.min(100, num(value) ?? 0));
  return `<div class="bar"><div style="width:${v}%;background:${color}"></div></div>`;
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
 * order; x spans [t0, t1], y spans [0, max]. `id` is unique within the card
 * and stays the same between renders.
 */
function chart(id, series, t0, t1, max, height = 56) {
  const W = 300;
  const H = height;
  const x = (t) => ((t - t0) / (t1 - t0)) * W;
  const y = (v) => H - 2 - (Math.min(v, max) / max) * (H - 4);
  let defs = "";
  let body = "";
  series.forEach((s, i) => {
    const fill = `g-${id}-${i}`;
    if (s.fill) {
      defs += `<linearGradient id="${fill}" x1="0" x2="0" y1="0" y2="1">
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
        body += `<path d="${line}L${b},${H}L${a},${H}Z" fill="url(#${fill})" stroke="none"/>`;
      }
      body += `<path d="${line}" fill="none" stroke="${s.color}" stroke-width="1.6"
        stroke-linejoin="round" stroke-linecap="round" vector-effect="non-scaling-stroke"
        ${s.dash ? 'stroke-dasharray="3 3"' : ""}/>`;
    }
  });
  return `<svg class="chart" viewBox="0 0 ${W} ${H}" preserveAspectRatio="none"
    style="height:${H}px"><defs>${defs}</defs>${body}</svg>`;
}

/** The points in [t0, …], starting at t0 with the value that held there. */
function clip(pts, t0) {
  const i = pts.findIndex((p) => p[0] >= t0);
  if (i === 0) return pts;
  const held = i < 0 ? pts[pts.length - 1] : pts[i - 1];
  const rest = i < 0 ? [] : pts.slice(i);
  return held && held[1] !== null ? [[t0, held[1]], ...rest] : rest;
}

function bar(value, color, extra = "") {
  const v = Math.max(0, Math.min(100, num(value) ?? 0));
  return `<div class="bar ${extra}"><div style="width:${v}%;background:${
    level(v) || color
  }"></div></div>`;
}

// ------------------------------------------------------------------ render

/** Whether `a`, on the page, can become `b` by changing it in place. */
function same(a, b) {
  if (a.nodeName !== b.nodeName) return false;
  if (a.nodeType !== Node.ELEMENT_NODE) return true;
  return a.getAttribute("data-key") === b.getAttribute("data-key") && a.classList[0] === b.classList[0];
}

/**
 * Make `from`'s children those of `to`, changing the elements already there
 * rather than replacing them. A fold that is open then doesn't play its
 * opening again, a bar slides to its new value, and a tap or a tooltip isn't
 * lost to a reading that arrives in the middle of it.
 */
function morph(from, to) {
  let cur = from.firstChild;
  for (const next of [...to.childNodes]) {
    let hit = cur;
    while (hit && !same(hit, next)) hit = hit.nextSibling;
    if (!hit) {
      from.insertBefore(next, cur);
      continue;
    }
    while (cur !== hit) {
      const gone = cur;
      cur = cur.nextSibling;
      gone.remove();
    }
    cur = cur.nextSibling;
    if (hit.nodeType !== Node.ELEMENT_NODE) {
      if (hit.nodeValue !== next.nodeValue) hit.nodeValue = next.nodeValue;
      continue;
    }
    // The tooltip and its line belong to the pointer, not to the readings.
    if (hit.hasAttribute("data-keep")) continue;
    for (const { name, value } of [...next.attributes]) {
      if (hit.getAttribute(name) !== value) hit.setAttribute(name, value);
    }
    for (const { name } of [...hit.attributes]) {
      if (!next.hasAttribute(name)) hit.removeAttribute(name);
    }
    morph(hit, next);
  }
  while (cur) {
    const gone = cur;
    cur = cur.nextSibling;
    gone.remove();
  }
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
          name: "expanded",
          selector: {
            select: {
              multiple: true,
              mode: "list",
              options: FOLDS.map((value) => ({ value, label: SECTIONS[value] })),
            },
          },
        },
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
        { name: "power_switch", selector: { entity: { domain: "switch" } } },
      ],
      computeLabel: (s) =>
        ({
          device_id: "Host",
          name: "Name (optional)",
          hours_to_show: "Chart history",
          process_count: "Processes in the top list",
          sections: "Always shown",
          show_more: "“Show more” reveals the other sections",
          expanded: "Open at first (each browser then remembers its own taps)",
          network_unit: "Network rates in",
          power_switch: "Suspend / wake switch (optional)",
        })[s.name],
      computeHelper: (s) =>
        s.name === "power_switch"
          ? "Adds a button to suspend or wake the host. Turning this switch off must suspend it, and on must wake it."
          : undefined,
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
    if (config.power_switch && !/^switch\.\w+$/.test(config.power_switch)) {
      throw new Error("power_switch must be a switch, like switch.my_host");
    }
    const prev = this._config;
    this._config = {
      hours_to_show: 6,
      process_count: 10,
      sections: BASIC,
      show_more: true,
      network_unit: "bits",
      expanded: DEFAULT_OPEN,
      ...config,
    };
    if (prev && (prev.device_id !== this._config.device_id || String(prev.expanded) !== String(this._config.expanded))) {
      // A new host, or new defaults chosen in the editor: start from them.
      if (prev.device_id === this._config.device_id) {
        try {
          localStorage.removeItem(this._foldKey());
        } catch (_) {
          /* nothing saved */
        }
      }
      this._open = null;
    }
    if (prev && prev.device_id !== config.device_id) this._pkgTap = null;
    if (prev && (prev.device_id !== config.device_id || prev.hours_to_show !== this._config.hours_to_show)) {
      this._unsubscribe();
      this._stopLive();
      this._snap = null;
      this._series = null;
      this._fine = null;
    }
    this._subscribe();
    this._render();
  }

  set hass(hass) {
    const first = !this._hass;
    const power = this._config?.power_switch;
    const changed = power && this._hass?.states[power] !== hass.states[power];
    this._hass = hass;
    if (first) this._subscribe();
    if (changed) this._render();
  }

  connectedCallback() {
    this._subscribe();
  }

  disconnectedCallback() {
    this._unsubscribe();
    this._stopLive();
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
    // A tap on the package line lasts until the run starts or ends.
    if (!!this._snap?.metrics?.packages?.active !== !!snap.metrics?.packages?.active) this._pkgTap = null;
    this._snap = snap;
    if (snap.state !== "online") this._stopLive();
    if (!this._series) this._loadHistory();
    this._appendLive(snap);
    this._ingestFine(snap.history);
    if (this._open?.has("processes") && this._shown("processes")) this._loadProcesses();
    this._render();
  }

  // ---------------------------------------------------------------- live

  /**
   * A reading a second, until it is turned off. It turns itself off after
   * ten minutes, when the page is hidden or the card leaves it, and when the
   * host stops answering, and isn't remembered: a dashboard left open on a
   * wall shouldn't keep every host sampling fast for good.
   */
  async _startLive() {
    if (this._live || !this._hass || this._snap?.state !== "online") return;
    const live = { interval: 1, metrics: null, pts: {}, last: Date.now() };
    this._live = live;
    this._liveNote = null;
    live.hidden = () => document.hidden && this._stopLive();
    document.addEventListener("visibilitychange", live.hidden);
    live.timer = setTimeout(() => this._stopLive(), LIVE_MAX_MS);
    live.watch = setInterval(() => {
      if (Date.now() - live.last > LIVE_SILENT_MS) this._stopLive("Live stopped: no readings from the host.");
    }, 5000);
    this._render();
    try {
      const unsub = await this._hass.connection.subscribeMessage((ev) => this._onLive(live, ev), {
        type: "hostvane/realtime",
        device_id: this._config.device_id,
      });
      // Turned off again before the answer came.
      if (this._live !== live) Promise.resolve(unsub()).catch(() => {});
      else live.unsub = unsub;
    } catch (err) {
      if (this._live === live) this._stopLive(`Live isn't available: ${err?.message || err}`);
    }
  }

  _stopLive(note = null) {
    const live = this._live;
    if (!live) return;
    this._live = null;
    this._liveNote = note;
    clearTimeout(live.timer);
    clearInterval(live.watch);
    document.removeEventListener("visibilitychange", live.hidden);
    if (live.unsub) Promise.resolve(live.unsub()).catch(() => {});
    if (note) {
      setTimeout(() => {
        if (this._liveNote === note) this._liveNote = null;
        this._render();
      }, 30000);
    }
    this._render();
  }

  _onLive(live, ev) {
    if (this._live !== live) return;
    if (ev.ended) {
      this._stopLive();
      return;
    }
    live.last = Date.now();
    live.interval = ev.interval || 1;
    live.metrics = ev.metrics || {};
    const m = live.metrics;
    const t = num(m.time);
    if (t !== null) {
      const push = (k, v) => {
        v = num(v);
        const s = (live.pts[k] ||= []);
        const last = s.length ? s[s.length - 1][0] : null;
        if (last !== null && t <= last) return;
        // Requests were lost: break the line rather than draw across.
        if (last !== null && t - last > 3 * live.interval + 2) s.push([last + live.interval, null]);
        s.push([t, v]);
        while (s[0][0] < t - LIVE_SPAN - 60) s.shift();
      };
      push("cpu", m.cpu?.usage);
      push("mem", m.memory?.used_percent);
      const name = this._nic()?.name;
      const nic = (m.network || []).find((n) => n.name === name);
      push("rx", nic?.rx_bytes_per_s);
      push("tx", nic?.tx_bytes_per_s);
      // Not from an older agent, or where reading the GPU takes too long.
      if (m.gpus) push("gpu", m.gpus[0]?.utilization);
    }
    this._render();
  }

  /** The readings to show: the last poll's, with the live ones over them. */
  _metrics() {
    return { ...(this._snap?.metrics || {}), ...(this._live?.metrics || {}) };
  }

  /**
   * What a chart spans. Live ends at the newest reading by the host's clock,
   * which at this scale can visibly differ from the browser's.
   */
  _range(k) {
    const pts = this._live?.pts[k];
    if (pts?.length) {
      const t1 = pts[pts.length - 1][0];
      return [t1 - LIVE_SPAN, t1];
    }
    const now = Date.now() / 1000;
    return [now - this._config.hours_to_show * 3600, now];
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

  /** A chart's points: what is held for `_range`, live ones last. */
  _pts(k) {
    const [t0] = this._range(k);
    const live = this._live?.pts[k] || [];
    const held = this._held(k);
    if (!live.length) return clip(held, t0);
    return clip([...held.filter((p) => p[0] > t0 - 60 && p[0] < live[0][0]), ...live], t0);
  }

  /** Recorder history, then the 10-s points where held. */
  _held(k) {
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
    const sort = this._procSort || "cpu";
    const p = (this._procs ||= {});
    if (p.loading) return;
    p.loading = true;
    try {
      const res = await this._hass.callWS({
        type: "hostvane/processes",
        device_id: this._config.device_id,
        sort,
        limit: Math.max(3, Math.min(50, Number(this._config.process_count) || 10)),
      });
      p.list = res.processes;
      p.sort = sort;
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
    } else if (action === "live") {
      this._liveNote = null;
      if (this._live) this._stopLive();
      else this._startLive();
    } else if (action === "power") {
      // From the keyboard; a pointer has to hold it (_onHold).
      if (ev.detail === 0) this._askPower();
    } else if (action === "fold" && arg === "packages") {
      this._pkgTap = !this._isOpen(arg);
    } else if (action === "fold") {
      const open = this._folds();
      if (open.has(arg)) open.delete(arg);
      else open.add(arg);
      this._saveFolds();
      if (arg === "processes" && open.has(arg)) this._loadProcesses();
    } else if (action === "sort") {
      this._procSort = arg;
      this._loadProcesses();
    } else if (action === "idle") {
      this._idleDisks = !this._idleDisks;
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

  /** Open folds: this browser's last choice for this host, else the config's. */
  _folds() {
    if (this._open) return this._open;
    let saved = null;
    try {
      saved = JSON.parse(localStorage.getItem(this._foldKey()) || "null");
    } catch (_) {
      saved = null;
    }
    this._open = new Set(Array.isArray(saved) ? saved : this._config.expanded || DEFAULT_OPEN);
    return this._open;
  }

  /**
   * Package installs open by themselves while the host is installing, and
   * close after. A tap overrides that, but only for the run it was made in,
   * so that closing one doesn't keep the next from opening.
   */
  _isOpen(key) {
    if (key !== "packages") return this._folds().has(key);
    return this._pkgTap ?? (this._snap?.state === "online" && !!this._snap.metrics?.packages?.active);
  }

  _foldKey() {
    return `hostvane-card:${this._config.device_id}:open`;
  }

  _saveFolds() {
    try {
      localStorage.setItem(this._foldKey(), JSON.stringify([...this._open]));
    } catch (_) {
      /* private mode: the choice lasts until the page reloads */
    }
  }

  _fold(key, parts) {
    if (!parts) return "";
    const [icon, title, summary, body] = parts;
    const open = this._isOpen(key);
    return `<section class="fold ${open ? "open" : ""}" data-key="${key}">
      <div class="fold-head" data-action="fold" data-arg="${key}" role="button" aria-expanded="${open}">
        <span class="label"><ha-icon icon="${icon}"></ha-icon>${title}</span>
        <span class="sum">${summary}</span>
        <ha-icon class="chev" icon="mdi:chevron-down"></ha-icon>
      </div>
      ${open ? `<div class="fold-body">${body()}</div>` : ""}</section>`;
  }

  _onPointer(ev) {
    const box = ev.target.closest?.(".plot");
    if (!box) return;
    this._hover = { box, x: ev.clientX };
    this._showTip();
  }

  /** The tooltip where the pointer is; again after each render. */
  _showTip() {
    const { box, x } = this._hover || {};
    const tip = box?.isConnected && box.querySelector(".tip");
    if (!tip) return;
    const cursor = box.querySelector(".cursor");
    const series = this._tips?.[box.dataset.plot];
    const r = box.getBoundingClientRect();
    const f = Math.min(1, Math.max(0, (x - r.left) / r.width));
    const parts = [];
    let t = 0;
    if (series) {
      t = series.t0 + f * (series.t1 - series.t0);
      for (const s of series.lines) {
        const p = holding(s.pts, t);
        if (!p || p[1] === null) continue;
        parts.push(`<span style="color:${s.color}">●</span> ${esc(s.fmt(p[1]))}`);
      }
    }
    if (!parts.length) {
      tip.style.display = "none";
      cursor.style.display = "none";
      return;
    }
    const fine = series.t1 - series.t0 <= 3600 ? { second: "2-digit" } : {};
    const time = new Date(t * 1000).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", ...fine });
    tip.innerHTML = `<b>${time}</b> ${parts.join(" ")}`;
    tip.style.display = "block";
    const left = f * r.width;
    tip.style.left = `${Math.min(Math.max(left, 60), r.width - 60)}px`;
    cursor.style.cssText = `display:block;left:${left}px`;
  }

  _onLeave(ev) {
    const box = ev.target.closest?.(".plot");
    if (!box) return;
    this._hover = null;
    for (const el of box.querySelectorAll("[data-keep]")) el.style.display = "none";
  }

  /**
   * Hold renders from a press to its release. Rows can change places with a
   * new reading, and a tap must land on what was under the finger. A release
   * can go missing (a context menu takes it), so not for longer than 2 s.
   */
  _onPress(ev) {
    const power = ev.composedPath().find((n) => n.dataset?.action === "power");
    if (power && ev.button === 0) this._onHold(ev, power);
    this._pressed = true;
    const done = () => {
      clearTimeout(limit);
      window.removeEventListener("pointerup", done, true);
      window.removeEventListener("pointercancel", done, true);
      // The click comes after pointerup.
      setTimeout(() => {
        this._pressed = false;
        if (this._pending) this._render();
      }, 0);
    };
    const limit = setTimeout(done, 2000);
    window.addEventListener("pointerup", done, true);
    window.addEventListener("pointercancel", done, true);
  }

  // ---------------------------------------------------------------- power

  /**
   * What the power button does now: null without a `power_switch`, or while
   * the host is on its way somewhere. The host's own word decides; when it
   * says nothing (stopped, offline) the switch's state does.
   */
  _power() {
    const eid = this._config.power_switch;
    const state = this._snap?.state;
    if (!eid || !state || state === "rebooting") return null;
    const sw = this._hass?.states[eid];
    const up = state === "online" || (state !== "asleep" && sw?.state === "on");
    return {
      eid,
      ready: !!sw && sw.state !== "unavailable",
      service: up ? "turn_off" : "turn_on",
      label: up ? "Suspend" : "Wake",
      icon: up ? "mdi:power-sleep" : "mdi:power",
    };
  }

  _powerButton() {
    const p = this._power();
    if (!p) return "";
    const title = p.ready ? `Press and hold to ${p.label.toLowerCase()} this host` : `${p.eid} is not available`;
    return `<button class="power ${this._holding ? "holding" : ""}" data-action="power" title="${esc(title)}"
      ${p.ready ? "" : "disabled"}><ha-icon icon="${p.icon}"></ha-icon><span>${this._holdHint ? "Press and hold" : p.label}</span></button>`;
  }

  /**
   * A tap does nothing but say so: suspending a machine somebody works on
   * takes a hold, and then a confirmation. It acts on release, as HA's hold
   * actions do, so the finger isn't still down when the dialog opens.
   */
  _onHold(ev, el) {
    const start = performance.now();
    const what = this._power()?.service;
    this._holding = true;
    el.classList.add("holding");
    const end = (up) => {
      if (up.pointerId !== ev.pointerId) return;
      window.removeEventListener("pointerup", end, true);
      window.removeEventListener("pointercancel", end, true);
      this._holding = false;
      el.classList.remove("holding");
      const r = el.getBoundingClientRect();
      const inside = up.clientX >= r.left && up.clientX <= r.right && up.clientY >= r.top && up.clientY <= r.bottom;
      if (up.type !== "pointerup" || !inside) return;
      if (performance.now() - start < HOLD_MS) {
        this._holdHint = true;
        clearTimeout(this._hintTimer);
        this._hintTimer = setTimeout(() => {
          this._holdHint = false;
          this._render();
        }, 2000);
        this._render();
      } else if (this._power()?.service === what) {
        // Unless the host changed state under the finger.
        this._askPower();
      }
    };
    window.addEventListener("pointerup", end, true);
    window.addEventListener("pointercancel", end, true);
  }

  /** Hand it to HA, which asks first and reports a failure. */
  _askPower() {
    const p = this._power();
    if (!p?.ready) return;
    const name = this._config.name || this._snap.name || "this host";
    const text = p.service === "turn_off" ? `Suspend ${name}? It sleeps until something wakes it.` : `Wake ${name}?`;
    this.dispatchEvent(
      new CustomEvent("hass-action", {
        bubbles: true,
        composed: true,
        detail: {
          action: "hold",
          config: {
            hold_action: {
              action: "perform-action",
              perform_action: `switch.${p.service}`,
              target: { entity_id: p.eid },
              confirmation: { text },
            },
          },
        },
      }),
    );
  }

  // ---------------------------------------------------------------- render

  _render() {
    if (!this._config) return;
    this._pending = !!this._pressed;
    if (this._pending) return;
    if (!this.shadowRoot) {
      this.attachShadow({ mode: "open" });
      this.shadowRoot.innerHTML = `<style>${STYLE}</style><ha-card></ha-card>`;
      this.shadowRoot.addEventListener("pointerdown", (e) => this._onPress(e));
      // A long press on a phone would open a menu instead.
      this.shadowRoot.addEventListener("contextmenu", (e) => {
        if (e.target.closest?.('[data-action="power"]')) e.preventDefault();
      });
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
    const next = document.createElement("template");
    next.innerHTML = body;
    // A reading whose entity is disabled (or absent) has nothing to open:
    // don't dress it up as a link.
    const ents = this._snap?.entities || {};
    for (const el of next.content.querySelectorAll('[data-action="info"]')) {
      if (ents[el.dataset.arg]) continue;
      el.removeAttribute("data-action");
      el.classList.add("noinfo");
      el.title = "No history: this reading's entity is disabled in Home Assistant";
    }
    morph(this.shadowRoot.querySelector("ha-card"), next.content);
    this._showTip();
  }

  _renderHost(s) {
    const m = this._metrics();
    const live = this._live;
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
    // CPU and memory share a row of tiles; the rest are folds.
    const tiles = [];
    if (this._shown("cpu")) tiles.push(this._cpuTile(m));
    if (this._shown("memory")) tiles.push(this._memTile(m));
    if (tiles.length) sections.push(`<div class="tiles">${tiles.join("")}</div>`);
    const folds = [
      ["packages", () => this._packages(m)],
      ["network", () => this._network(m)],
      ["storage", () => this._storage(m)],
      ["disks", () => this._disks(m)],
      ["ups", () => this._ups(m)],
      ["processes", () => this._processes(m)],
      ["gpu", () => this._gpu(m)],
      ["pressure", () => this._pressure(m)],
      ["temperatures", () => this._temps(m)],
      ["cgroups", () => this._cgroups(m)],
      ["services", () => this._servicesSection(m)],
      ["system", () => this._system(m, s)],
    ]
      .filter(([key]) => this._shown(key))
      .map(([key, f]) => this._fold(key, f()))
      .filter(Boolean);
    if (folds.length) sections.push(`<div class="folds">${folds.join("")}</div>`);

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
          <div class="pills">
            ${stale ? "" : this._liveButton()}
            <span class="pill" style="--st:${st.color}" data-action="info" data-arg="status">${st.label}</span>
          </div>
          <div class="pills">${this._powerButton()}<span class="up">${
            stale ? `for ${since(s.since)}` : live ? `last ${LIVE_SPAN / 60} min` : uptime ? `up ${duration(uptime)}` : ""
          }</span></div>
        </div>
      </div>
      ${this._liveNote ? `<div class="note"><ha-icon icon="mdi:pulse"></ha-icon> ${esc(this._liveNote)}</div>` : ""}
      ${stale ? `<div class="note">${this._staleNote(s)}</div>` : ""}
      ${this._alerts(m)}
      <div class="body ${stale ? "dim" : ""}">${sections.join("")}</div>
      ${toggle}`;
  }

  _liveButton() {
    const live = this._live;
    const slow = live && live.interval > 1;
    const title = !live
      ? "Show a reading every second. Turns itself off after 10 minutes"
      : slow
        ? `A reading every ${live.interval} s: update hostvane on the host for one a second`
        : "A reading every second. Tap to stop";
    return `<button class="live ${live ? "on" : ""}" data-action="live" aria-pressed="${!!live}" title="${title}">
      <i></i>Live${slow ? ` · ${live.interval} s` : ""}</button>`;
  }

  _shown(key) {
    return this._more || (this._config.sections || BASIC).includes(key);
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
    for (const x of (m.smart?.disks || []).filter((d) => d.status === "fail")) {
      out.push(["mdi:harddisk-remove", `Disk ${x.name} failing: ${(x.reasons || []).join(", ")}`, `smart_${x.name}_health`]);
    }
    for (const u of (m.ups || []).filter((x) => (x.problems || []).length)) {
      const icon = u.status === "online" ? "mdi:battery-alert-variant-outline" : "mdi:power-plug-off";
      const left = u.status === "on_battery" || u.status === "low_battery";
      const extra = left && num(u.runtime) !== null ? `, ${duration(u.runtime)} left` : "";
      out.push([icon, `UPS ${u.model || u.name}: ${u.problems.join(", ")}${extra}`, `ups_${u.id}_status`]);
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
    const [t0, now] = this._range(key === "net" ? "rx" : key);
    const online = this._snap?.state === "online";
    const withData = lines
      .filter((l) => l.pts && l.pts.filter((p) => p[1] !== null).length > 1)
      .map((l) => {
        const last = l.pts[l.pts.length - 1];
        const pts = l.pts;
        return online && last[1] !== null ? { ...l, pts: [...pts, [now, last[1]]] } : { ...l, pts };
      });
    if (!withData.length) {
      return `<div class="plot nodata" style="height:${height}px"><span>collecting…</span></div>`;
    }
    this._tips[key] = { t0, t1: now, lines: withData.map((l) => ({ ...l, fmt })) };
    return `<div class="plot" data-plot="${key}">${chart(key, withData, t0, now, max, height)}
      <div class="cursor" data-keep></div><div class="tip" data-keep></div></div>`;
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

  // ------------------------------------------------------------ sections
  //
  // Every section below the CPU and memory tiles is a fold: one line with a
  // summary when closed, the full detail when open. Each returns
  // [icon, title, summary, body] where body is a function, so a closed fold
  // builds no chart or list. A null means the host has nothing to show.

  _network(m) {
    const nic = this._nic();
    if (!nic) return null;
    const unit = this._config.network_unit;
    const all = m.network || [];
    const rx = all.reduce((a, n) => a + (num(n.rx_bytes_per_s) || 0), 0);
    const tx = all.reduce((a, n) => a + (num(n.tx_bytes_per_s) || 0), 0);
    const summary = `${all.length > 1 ? `<span class="muted">${all.length} links</span>` : `<span class="muted">${esc(nic.name)}</span>`}
      <span style="color:${C.rx}">↓ <b>${rate(rx, unit)}</b></span>
      <span style="color:${C.tx}">↑ <b>${rate(tx, unit)}</b></span>`;
    const body = () => {
      const prx = this._pts("rx");
      const ptx = this._pts("tx");
      const peak = Math.max(1, ...prx.map((p) => p[1] ?? 0), ...ptx.map((p) => p[1] ?? 0));
      const plot = this._plot(
        "net",
        [
          { pts: prx, color: C.rx, fill: true },
          { pts: ptx, color: C.tx, fill: false },
        ],
        peak * 1.1,
        (v) => rate(v, unit),
        64,
      );
      const row = (n) => `<div class="row" data-action="info" data-arg="net_${esc(n.name)}_rx">
          <span>${esc(n.name)}${n === nic && all.length > 1 ? ' <span class="muted small">charted</span>' : ""}</span>
          <span class="rates small"><span style="color:${C.rx}">↓ ${rate(n.rx_bytes_per_s, unit)}</span>
            <span style="color:${C.tx}">↑ ${rate(n.tx_bytes_per_s, unit)}</span></span></div>`;
      // One link: the chart is the way into its history. More: a row each.
      if (all.length === 1) return `<div data-action="info" data-arg="net_${esc(nic.name)}_rx">${plot}</div>`;
      return `${plot}${all.map(row).join("")}`;
    };
    return ["mdi:swap-vertical", "Network", summary, body];
  }

  _storage(m) {
    const fs = m.filesystems || [];
    if (!fs.length) return null;
    const full = fs.reduce((a, f) => ((f.used_percent || 0) > (a.used_percent || 0) ? f : a), fs[0]);
    const summary = `<span class="muted">${fs.length > 1 ? "fullest " : ""}${esc(full.mount)}</span>
      ${bar(full.used_percent, level(full.used_percent) || C.cpu, "mini")}
      <b style="color:${level(full.used_percent) || "inherit"}">${pct(full.used_percent)}</b>`;
    const body = () =>
      fs
        .map((f) => `<div class="meter" data-action="info" data-arg="fs_${esc(f.id)}_used">
          <span class="m-name" title="${esc(f.device)} (${esc(f.fstype)})">${esc(f.mount)}</span>
          ${bar(f.used_percent, level(f.used_percent) || C.cpu)}
          <span class="m-val">${pct(f.used_percent)}</span>
          <span class="m-sub">${bytes(f.available, 0)} free</span></div>`)
        .join("");
    return ["mdi:folder-outline", "Filesystems", summary, body];
  }

  _processes(m) {
    const p = m.processes;
    if (!p) return null;
    const sort = this._procSort || "cpu";
    const lead = (p[sort === "cpu" ? "top_cpu" : "top_memory"] || [])[0];
    const summary = `<span class="muted">${p.total ?? "–"}${p.blocked ? ` · <b class="warn">${p.blocked} blocked</b>` : ""}</span>
      ${lead ? `<span class="ell">${esc(lead.name)}</span><b>${sort === "cpu" ? pct(lead.cpu, 1) : bytes(lead.memory)}</b>` : ""}`;
    const body = () => {
      const pr = this._procs || {};
      const procs = pr.sort === sort ? pr.list : null;
      // Opened from the config rather than a tap: fetch on first sight.
      if (!procs && !pr.loading && !pr.error) queueMicrotask(() => this._loadProcesses());
      const n = this._config.process_count;
      const peak = Math.max(1e-9, ...(procs || []).map((x) => (sort === "cpu" ? x.cpu : x.memory) || 0));
      const list = pr.error
        ? `<div class="muted pad">${esc(pr.error)}</div>`
        : !procs
          ? `<div class="muted pad">Loading…</div>`
          : procs
              .map((x) => {
                const v = sort === "cpu" ? x.cpu : x.memory;
                return `<div class="proc">
                  <div class="p-top"><span class="p-name" title="pid ${x.pid}">${esc(x.name)}</span>
                    <span class="p-cpu">${pct(x.cpu, 1)}</span><span class="p-mem">${bytes(x.memory)}</span></div>
                  <div class="p-sub"><span>${
                    x.via
                      ? `${esc(x.user)} · short-lived, via ${esc(x.via)} (pid ${x.pid})${x.count ? ` · ${x.count} running` : ""}`
                      : `${esc(x.user)} · pid ${x.pid} · ${x.threads ?? "?"} threads`
                  }${x.state === "D" ? ' · <b class="warn">D</b>' : ""}</span></div>
                  ${bar(((v || 0) / peak) * 100, sort === "cpu" ? C.cpu : C.mem, "thin plain")}
                </div>`;
              })
              .join("");
      return `<div class="seg"><span>Top ${n} by</span>
          <button class="${sort === "cpu" ? "on" : ""}" data-action="sort" data-arg="cpu">CPU</button>
          <button class="${sort === "memory" ? "on" : ""}" data-action="sort" data-arg="memory">Memory</button>
          <span class="counts">${p.total ?? "–"} processes · ${p.threads ?? "–"} threads</span></div>
        <div class="plist">${list}</div>`;
    };
    return ["mdi:format-list-numbered", "Processes", summary, body];
  }

  /**
   * What the package manager is installing. Only there while it runs, and
   * open by itself (_isOpen); idle, "Show more" has the last run.
   */
  _packages(m) {
    const p = m.packages;
    if (!p || !(p.active || this._more)) return null;
    const title = MANAGERS[p.manager] || esc(p.manager);
    const count = (n) => `${n} package${n === 1 ? "" : "s"}`;
    if (!p.active) {
      const l = p.last;
      const what = !l ? "" : l.done < l.total ? `${l.done} of ${count(l.total)}` : count(l.done);
      const summary = p.error
        ? `<span class="ell">can't read its log</span>`
        : l
          ? `<span class="muted">last run</span> <b>${clock(l.finished)}</b><span class="ell">${what}</span>`
          : `<span class="muted">no recent run</span>`;
      const body = () =>
        `<div class="muted small pad">${
          p.error ? esc(p.error) : l ? `Nothing is being installed. The last run ended ${clock(l.finished)}, with ${what} done.` : "Nothing is being installed."
        }</div>`;
      return ["mdi:package-variant-closed", title, summary, body];
    }
    const now = p.current || [];
    const paused = this._snap?.state === "asleep";
    // The host's own clock, so that one running late doesn't shift it.
    const done = !paused && num(p.eta) !== null && num(m.time) !== null ? `done ~${clock(m.time + p.eta)}` : "";
    const at = now.map((c) => c.n).filter((n) => n !== null && n !== undefined);
    const inRow = at.length > 1 && at.every((n, i) => !i || n === at[i - 1] + 1);
    const which = inRow ? `${at[0]}–${at[at.length - 1]}` : at.join(", ");
    const phase = p.phase || "Working";
    // Portage's phases change with each package; the others' are the run's.
    const doing = now.length && p.manager !== "portage" ? `<span class="muted">${esc(phase)}</span>` : "";
    const progress = at.length || num(p.done) !== null ? `<b>${esc(which || p.done)}/${p.total ?? "?"}</b>` : "";
    const names = now.map((c) => c.name).join(", ") || (doing ? "" : phase);
    const summary = `${doing}${p.total ? progress : ""}<span class="ell">${esc(names)}</span>
      ${paused ? `<span class="muted">paused</span>` : done ? `<span class="muted">${done}</span>` : ""}`;
    // As of the last poll, so seconds would only look precise.
    const sofar = (s) => (s < 60 ? "<1m" : duration(s));
    const one = (c) => {
      const [el, last] = [num(c.elapsed), num(c.last_duration)];
      const left = last !== null && el !== null ? last - el : null;
      const facts = [
        last !== null && `last time ${last < 60 ? `${Math.round(last)}s` : duration(last)}`,
        left !== null && !paused && (left >= 60 ? `~${duration(left)} left` : left >= 0 ? "under 1m left" : "overrunning"),
        last === null && p.manager === "portage" && "never built here before",
      ].filter(Boolean);
      return `<div class="disk">
        <div class="d-top" data-action="info" data-arg="installing_packages">
          <b class="ell">${esc(c.name)}</b><span class="d-model muted">${esc(c.phase)}</span>
          ${el !== null ? `<span>${esc(sofar(el))}</span>` : ""}
        </div>
        ${left !== null ? plainBar((100 * el) / Math.max(last, 1), C.cpu) : ""}
        ${facts.length ? `<div class="d-sub flush">${facts.join(" · ")}</div>` : ""}
      </div>`;
    };
    const body = () => {
      const r = p.remaining;
      const run = num(p.started) !== null && num(m.time) !== null ? m.time - p.started : null;
      const facts = [
        num(p.total) !== null && `${p.done ?? 0} of ${count(p.total)} done`,
        r && r.count && `${r.count} still to start${r.unknown ? `, ${r.unknown} of them new here` : ""}`,
        run !== null && `${sofar(run)} so far`,
        done,
      ].filter(Boolean);
      return `${now.map(one).join("")}<div class="d-sub flush">${esc(facts.join(" · ") || phase)}</div>`;
    };
    return ["mdi:package-down", title, summary, body];
  }

  _ups(m) {
    const list = m.ups || [];
    if (!list.length) return null;
    const worst = list.find((u) => u.status !== "online") || list[0];
    const st = UPS_STATE[worst.status] || UPS_STATE.unknown;
    const summary = `<span class="chip" style="--c:${st.color}">${list.length > 1 && worst.status === "online" ? `${list.length} on mains` : st.label}</span>
      <span><b style="color:${chargeColor(worst.charge)}">${pct(worst.charge, 0)}</b></span>
      ${num(worst.runtime) !== null ? `<span class="muted">${duration(worst.runtime)}</span>` : ""}
      ${num(worst.load) !== null ? `<span><span class="muted">load</span> <b style="color:${level(worst.load, 60, 80) || "inherit"}">${pct(worst.load, 0)}</b></span>` : ""}`;
    const one = (u) => {
      const s = UPS_STATE[u.status] || UPS_STATE.unknown;
      const volts = (v) => (num(v) !== null ? `${num(v).toFixed(1)} V` : null);
      const facts = [
        volts(u.input_voltage) && `in ${volts(u.input_voltage)}`,
        volts(u.output_voltage) && `out ${volts(u.output_voltage)}`,
        volts(u.battery_voltage) && `battery ${volts(u.battery_voltage)}`,
        num(u.input_frequency) !== null && `${num(u.input_frequency).toFixed(1)} Hz`,
        num(u.temperature) !== null && `${Math.round(u.temperature)}°C`,
        u.test_result && `self-test: ${esc(u.test_result.toLowerCase())}`,
      ].filter(Boolean);
      const power = num(u.power) !== null ? `${Math.round(u.power)} W${num(u.power_nominal) ? ` of ${Math.round(u.power_nominal)} W` : ""}` : "";
      const name = u.model || u.name;
      // The description often just repeats the model; then the NUT name
      // (what `upsc` takes) is the more useful second line.
      const desc = u.description && !(u.model && u.description.includes(u.model)) ? u.description : u.model ? u.name : "";
      return `<div class="disk ups">
        <div class="d-top" data-action="info" data-arg="ups_${esc(u.id)}_status">
          <b>${esc(name)}</b>
          <span class="d-model muted">${esc(desc)}</span>
          <span class="chip" style="--c:${s.color}">${s.label}${u.charging ? " · charging" : ""}</span>
        </div>
        <div class="meter tight" data-action="info" data-arg="ups_${esc(u.id)}_battery_charge"><span class="m-name">Battery</span>
          ${plainBar(u.charge, chargeColor(u.charge))}<span class="m-val">${pct(u.charge, 0)}</span>
          <span class="m-sub">${num(u.runtime) !== null ? `${duration(u.runtime)} left` : ""}</span></div>
        <div class="meter tight" data-action="info" data-arg="ups_${esc(u.id)}_load"><span class="m-name">Load</span>
          ${bar(u.load, level(u.load, 60, 80) || C.cpu)}<span class="m-val">${pct(u.load, 0)}</span>
          <span class="m-sub">${power}</span></div>
        <div class="d-sub">${facts.join(" · ")}</div>
        ${(u.problems || []).map((r) => `<div class="d-why" style="color:${u.status === "online" ? UPS_STATE.on_battery.color : s.color}">${esc(r)}</div>`).join("")}
      </div>`;
    };
    const body = () => {
      const note = m.collectors?.ups_error ? `<div class="muted small pad">${esc(m.collectors.ups_error)}</div>` : "";
      return `${list.map(one).join("")}${note}`;
    };
    return ["mdi:power-plug-battery", "UPS", summary, body];
  }

  _gpu(m) {
    const gpus = m.gpus || [];
    if (!gpus.length) return null;
    const g0 = gpus[0];
    // Which of its engines the figure is, where the GPU says.
    const busiest = (g) => {
      const e = num(g.utilization) > 0 && (g.engines || []).find((x) => x.utilization === g.utilization);
      return e ? `<span class="muted">${esc(e.name)}</span> ` : "";
    };
    const summary = `${gpus.length > 1 ? `<span class="muted">${gpus.length} GPUs</span>` : ""}
      ${busiest(g0)}<b style="color:${C.gpu}">${pct(g0.utilization)}</b>
      ${num(g0.memory_percent) !== null ? `<span class="muted">VRAM ${pct(g0.memory_percent)}</span>` : ""}
      ${num(g0.temperature) !== null ? `<span class="chip" style="--c:${tempColor(g0.temperature)}">${Math.round(g0.temperature)}°C</span>` : ""}`;
    const body = () =>
      gpus
        .map((g, i) => {
          const plot =
            i === 0
              ? this._plot("gpu", [{ pts: this._pts("gpu"), color: C.gpu, fill: true }], pctMax(this._pts("gpu")), (v) => pct(v), 40)
              : "";
          const chips = [
            num(g.temperature) !== null && `<span class="chip" style="--c:${tempColor(g.temperature)}">${Math.round(g.temperature)}°C</span>`,
            num(g.power) !== null && `<span class="chip">${g.power.toFixed(0)} W</span>`,
            num(g.fan) !== null && `<span class="chip">fan ${pct(g.fan)}</span>`,
          ].filter(Boolean);
          return `<div class="gpu">
            <div class="row" data-action="info" data-arg="gpu_${esc(g.id)}_utilization"><span>${esc(g.name || "GPU")}</span>
              <b style="color:${C.gpu}">${pct(g.utilization)}</b></div>
            ${plot}
            ${
              num(g.memory_percent) !== null
                ? `<div class="meter"><span class="m-name">VRAM</span>${bar(g.memory_percent, C.gpu)}
              <span class="m-val">${pct(g.memory_percent)}</span><span class="m-sub">${bytes(g.memory_used)} of ${bytes(g.memory_total, 0)}</span></div>`
                : ""
            }
            ${(g.engines || [])
              .map(
                (e) => `<div class="meter engine"><span class="m-name">${esc(e.name)}</span>${bar(e.utilization, C.gpu)}
              <span class="m-val">${pct(e.utilization)}</span></div>`,
              )
              .join("")}
            ${chips.length ? `<div class="chips">${chips.join("")}</div>` : ""}</div>`;
        })
        .join("");
    return ["mdi:expansion-card", "GPU", summary, body];
  }

  _pressure(m) {
    const p = m.pressure;
    if (!p) {
      return [
        "mdi:gauge",
        "Pressure",
        `<span class="muted">not reported</span>`,
        () => `<div class="muted small pad">Not reported: boot the host with <code>psi=1</code>.</div>`,
      ];
    }
    const rows = [
      ["cpu", "CPU", "pressure_cpu"],
      ["memory", "Memory", "pressure_memory"],
      ["io", "I/O", "pressure_io"],
    ];
    const summary = rows
      .map(([k, label]) => {
        const v = p[k]?.some;
        return `<span><span class="muted">${label}</span> <b style="color:${level(v, 10, 40) || "inherit"}">${pct(v, v >= 10 ? 0 : 1)}</b></span>`;
      })
      .join("");
    const body = () => `<div class="muted small cap">time stalled · some / full</div>${rows
      .map(([k, label, key]) => {
        const v = p[k] || {};
        return `<div class="meter" data-action="info" data-arg="${key}"><span class="m-name">${label}</span>
          ${bar(v.some * 2, level(v.some, 10, 40) || C.cpu)}<span class="m-val">${pct(v.some, 1)}</span>
          <span class="m-sub">${k === "cpu" && !v.full ? "" : `full ${pct(v.full, 1)}`}</span></div>`;
      })
      .join("")}`;
    return ["mdi:gauge", "Pressure", summary, body];
  }

  _temps(m) {
    const all = (m.temperatures || []).filter((t) => num(t.celsius) !== null);
    // One CPU reading: the agent's chosen one (package / Tctl). The other
    // inputs on the same chip are per-core or per-die and only crowd the grid.
    const cpuChips = new Set(all.filter((t) => t.cpu).map((t) => t.chip));
    const temps = all.filter((t) => t.cpu || !cpuChips.has(t.chip));
    if (!temps.length) return null;
    const sorted = [...temps].sort((a, b) => b.cpu - a.cpu || b.celsius - a.celsius);
    const cpu = temps.find((t) => t.cpu);
    const hot = temps.reduce((a, t) => (t.celsius > a.celsius ? t : a), temps[0]);
    const chip = (t, label) =>
      `<span class="chip" style="--c:${tempColor(t.celsius)}">${label} ${Math.round(t.celsius)}°C</span>`;
    const summary = `${cpu ? chip(cpu, "CPU") : ""}${hot !== cpu ? chip(hot, esc(tempName(hot))) : ""}`;
    const body = () => `<div class="temps">${sorted
      .map((t) => `<div class="temp" data-action="info" data-arg="temp_${esc(t.id)}" style="--c:${tempColor(t.celsius)}">
        <span class="t-val">${t.celsius.toFixed(0)}°</span>
        <span class="t-name" title="${esc(`${t.chip} ${t.label}`)}">${esc(tempName(t))}</span></div>`)
      .join("")}</div>`;
    return ["mdi:thermometer", "Temperatures", summary, body];
  }

  _disks(m) {
    const all = (m.disks || []).slice().sort((a, b) => (b.busy_percent || 0) - (a.busy_percent || 0));
    const smart = (m.smart?.disks || [])
      .slice()
      .sort((a, b) => (HEALTH_ORDER[a.status] ?? 2) - (HEALTH_ORDER[b.status] ?? 2) || a.name.localeCompare(b.name));
    if (!all.length && !smart.length) return null;
    const byName = Object.fromEntries(all.map((d) => [d.name, d]));
    const busy = (d) => (d.busy_percent || 0) >= 0.05 || d.read_bytes_per_s || d.write_bytes_per_s;
    const rd = all.reduce((a, d) => a + (num(d.read_bytes_per_s) || 0), 0);
    const wr = all.reduce((a, d) => a + (num(d.write_bytes_per_s) || 0), 0);
    const io = `<span><span class="muted">R</span> <b>${rate(rd, "bytes")}</b></span>
      <span><span class="muted">W</span> <b>${rate(wr, "bytes")}</b></span>`;
    let summary;
    if (smart.length) {
      const n = (st) => smart.filter((d) => d.status === st).length;
      const [st, text] = n("fail")
        ? ["fail", `${n("fail")} failing`]
        : n("warn")
          ? ["warn", `${n("warn")} warning`]
          : ["ok", `${n("ok")}${n("ok") < smart.length ? `/${smart.length}` : ""} healthy`];
      summary = `<span class="chip" style="--c:${HEALTH[st].color}">${text}</span>${io}`;
    } else {
      const top = all[0];
      summary = `${io}<span class="muted" title="Busiest disk">${esc(top.name)}</span><b style="color:${
        level(top.busy_percent) || "inherit"
      }">${pct(top.busy_percent)}</b>`;
    }
    const activity = (d) =>
      d
        ? `<div class="meter tight" data-action="info" data-arg="disk_${esc(d.name)}_busy"><span class="m-name muted small">busy</span>
            ${bar(d.busy_percent, level(d.busy_percent) || C.tx)}<span class="m-val">${pct(d.busy_percent)}</span>
            <span class="m-sub">${rate(d.read_bytes_per_s, "bytes")} / ${rate(d.write_bytes_per_s, "bytes")}</span></div>`
        : "";
    const health = (x) => {
      const h = HEALTH[x.status] || HEALTH.unknown;
      const t = x.self_test;
      const facts = [
        x.power_on_hours != null && `${(x.power_on_hours / 8766).toFixed(1)} years on`,
        x.wear_percent != null && `${Math.round(x.wear_percent)}% worn`,
        t &&
          `self-test ${t.passed === false ? "failed" : t.passed ? "passed" : esc(t.status.toLowerCase())}${
            t.hours_ago != null ? `, ${hoursAgo(t.hours_ago)}` : ""
          }`,
        x.standby && `asleep: reading from ${since(new Date(x.checked * 1000).toISOString())} ago`,
      ].filter(Boolean);
      const temp = num(x.temperature);
      return `<div class="disk">
        <div class="d-top" data-action="info" data-arg="smart_${esc(x.name)}_health">
          <i class="dot" style="background:${h.color}" title="${h.label}"></i>
          <b>${esc(x.name)}</b>
          <span class="d-model muted" title="${esc(x.model || "")}">${esc(
            [x.model, capacity(x.capacity)].filter(Boolean).join(" · "),
          )}</span>
          ${temp !== null ? `<span class="chip" style="--c:${tempColor(temp)}">${Math.round(temp)}°C</span>` : ""}
        </div>
        ${activity(byName[x.name])}
        <div class="d-sub">${facts.join(" · ")}</div>
        ${(x.reasons || []).map((r) => `<div class="d-why" style="color:${h.color}">${esc(r)}</div>`).join("")}
      </div>`;
    };
    const body = () => {
      const checked = new Set(smart.map((d) => d.name));
      const rest = all.filter((d) => !checked.has(d.name));
      const shown = this._idleDisks ? rest : rest.filter(busy);
      const idle = rest.length - rest.filter(busy).length;
      const age = num(m.smart?.age);
      const note = m.smart?.error
        ? `<div class="muted small pad">${esc(m.smart.error)}</div>`
        : smart.length && age !== null
          ? `<div class="muted small">SMART checked ${duration(age)} ago</div>`
          : "";
      const others = rest.length
        ? `<div class="muted small cap${smart.length ? " top" : ""}">${smart.length ? "Other block devices · " : ""}busy · read / write</div>
          ${shown
            .map((d) => `<div class="meter" data-action="info" data-arg="disk_${esc(d.name)}_busy"><span class="m-name">${esc(d.name)}</span>
              ${bar(d.busy_percent, level(d.busy_percent) || C.tx)}<span class="m-val">${pct(d.busy_percent)}</span>
              <span class="m-sub">${rate(d.read_bytes_per_s, "bytes")} / ${rate(d.write_bytes_per_s, "bytes")}</span></div>`)
            .join("")}
          ${!shown.length && !idle ? "" : !shown.length ? `<div class="muted small pad">All ${rest.length} idle.</div>` : ""}
          ${idle ? `<div class="link" data-action="idle">${this._idleDisks ? "Hide" : "Show"} ${idle} idle</div>` : ""}`
        : "";
      return `${smart.map(health).join("")}${others}${note}`;
    };
    return ["mdi:harddisk", "Disks", summary, body];
  }

  _cgroups(m) {
    const groups = m.cgroups || [];
    if (!groups.length) return null;
    const total = m.memory?.total;
    const cores = this._snap?.info?.cpus || 1;
    const top = groups.reduce((a, g) => ((g.cpu_percent || 0) > (a.cpu_percent || 0) ? g : a), groups[0]);
    const summary = `${groups.length > 1 ? `<span class="muted">${groups.length}</span>` : ""}
      <span class="ell">${esc(top.id)}</span><b>${pct(top.cpu_percent)}</b><span class="muted">${bytes(top.memory)}</span>`;
    const body = () => `<div class="muted small cap">CPU (of one core) · memory</div>${groups
      .map((g) => `<div class="meter" data-action="info" data-arg="cgroup_${esc(g.id)}_cpu"><span class="m-name">${esc(g.id)}</span>
        ${bar((g.cpu_percent || 0) / cores, C.cpu)}<span class="m-val">${pct(g.cpu_percent)}</span>
        <span class="m-sub">${bytes(g.memory)}${
          g.memory_max ? ` of ${bytes(g.memory_max, 0)}` : total ? ` · ${pct((g.memory / total) * 100)}` : ""
        }</span></div>`)
      .join("")}`;
    return ["mdi:docker", "Containers and cgroups", summary, body];
  }

  _servicesSection(m) {
    const svc = m.services;
    const list = svc?.services || [];
    if (!list.length) return null;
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
    const body = () => `<div class="svc">${list
      .slice()
      .sort((a, b) => order.indexOf(a.state) - order.indexOf(b.state) || a.name.localeCompare(b.name))
      .map((x) => `<span class="svc-i" title="${esc(x.state)}"><i style="background:${color(x.state)}"></i>${esc(x.name)}</span>`)
      .join("")}</div>`;
    return ["mdi:cog-outline", `Services${svc.manager ? ` <span class="muted">${esc(svc.manager)}</span>` : ""}`, summary, body];
  }

  _system(m, s) {
    const p = m.processes || {};
    const k = m.kernel || {};
    const vm = m.vm || {};
    const clock = m.clock || {};
    const boot = m.uptime?.boot_time;
    const flags = [];
    if (clock.synced === false) flags.push('<b class="warn">clock unsynced</b>');
    if (vm.oom_kills) flags.push(`<b class="warn">${vm.oom_kills} OOM</b>`);
    if (k.memory_errors_corrected) flags.push(`<b class="warn">${k.memory_errors_corrected} ECC</b>`);
    const summary = `<span class="muted ell">${esc(s.info?.kernel || "")}</span>${flags.join("") || '<span class="muted">all normal</span>'}`;
    const body = () => {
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
      return `<div class="facts-grid">${facts
        .map(([label, value, key]) => `<div class="fact" data-action="info" data-arg="${key}"><span>${label}</span><span>${value}</span></div>`)
        .join("")}</div>`;
    };
    return ["mdi:information-outline", "System", summary, body];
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
.pills { display: flex; align-items: center; gap: 6px; }
.live { display: inline-flex; align-items: center; gap: 5px; font: inherit; font-size: 11px; font-weight: 600; letter-spacing: .3px;
  padding: 3px 9px; border: none; border-radius: 99px; cursor: pointer; white-space: nowrap; color: var(--secondary-text-color);
  background: color-mix(in srgb, var(--primary-text-color) 7%, transparent); -webkit-tap-highlight-color: transparent; }
.live:hover { background: color-mix(in srgb, var(--primary-text-color) 12%, transparent); }
.live:focus-visible { outline: 2px solid var(--primary-color); outline-offset: 2px; }
.live i { width: 7px; height: 7px; border-radius: 50%; background: currentColor; opacity: .6; }
.live.on { color: var(--text-primary-color, #fff); background: var(--error-color, #db4437); }
.live.on i { opacity: 1; animation: hv-live 1.6s ease-in-out infinite; }
@keyframes hv-live { 50% { opacity: .25; } }
@media (prefers-reduced-motion: reduce) { .live.on i { animation: none; } }
.power { position: relative; overflow: hidden; display: inline-flex; align-items: center; gap: 4px; font: inherit; font-size: 11px;
  font-weight: 600; letter-spacing: .3px; padding: 3px 9px 3px 7px; border: none; border-radius: 99px; cursor: pointer; white-space: nowrap;
  color: var(--primary-text-color); background: color-mix(in srgb, var(--primary-text-color) 7%, transparent);
  touch-action: manipulation; user-select: none; -webkit-user-select: none; -webkit-touch-callout: none; -webkit-tap-highlight-color: transparent; }
.power ha-icon { --mdc-icon-size: 14px; }
.power > * { position: relative; }
.power::before { content: ""; position: absolute; inset: 0; transform: scaleX(0); transform-origin: left;
  background: color-mix(in srgb, var(--primary-color) 45%, transparent); }
.power.holding::before { transform: none; transition: transform ${HOLD_MS}ms linear; }
.power:hover:not(:disabled) { background: color-mix(in srgb, var(--primary-text-color) 12%, transparent); }
.power:focus-visible { outline: 2px solid var(--primary-color); outline-offset: 2px; }
.power:disabled { opacity: .45; cursor: default; }
.up { font-size: 11px; color: var(--secondary-text-color); }
.note { margin-top: 12px; padding: 8px 10px; border-radius: 10px; font-size: 13px; display: flex; gap: 8px; align-items: center;
  background: color-mix(in srgb, var(--secondary-text-color) 10%, transparent); color: var(--secondary-text-color); }
.alerts { margin-top: 12px; display: grid; gap: 6px; }
.alert { display: flex; gap: 8px; align-items: center; padding: 8px 10px; border-radius: 10px; font-size: 13px; cursor: pointer;
  color: var(--error-color, #db4437); background: color-mix(in srgb, var(--error-color, #db4437) 12%, transparent); }
.body { margin-top: 14px; display: grid; gap: 12px; transition: opacity .3s; }
.folds { display: grid; }
.fold { min-width: 0; border-top: 1px solid color-mix(in srgb, var(--primary-text-color) 8%, transparent); }
.fold:last-child { border-bottom: 1px solid color-mix(in srgb, var(--primary-text-color) 8%, transparent); }
.fold-head { display: grid; grid-template-columns: auto 1fr 20px; align-items: center; gap: 10px; padding: 10px 2px;
  cursor: pointer; border-radius: 8px; -webkit-tap-highlight-color: transparent; user-select: none; }
.fold-head:hover { background: color-mix(in srgb, var(--primary-text-color) 4%, transparent); }
.fold-head .label { white-space: nowrap; }
.fold-head .chev { transition: transform .2s ease; justify-self: end; }
.fold.open .fold-head .chev { transform: rotate(180deg); }
.sum { display: flex; justify-content: flex-end; align-items: center; gap: 8px; min-width: 0; overflow: hidden;
  white-space: nowrap; font-size: 12px; font-variant-numeric: tabular-nums; color: var(--primary-text-color); }
.sum > * { flex: none; }
.sum b { font-weight: 600; }
.sum .ell { flex: 0 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; color: var(--secondary-text-color); }
.sum .chip { padding: 1px 7px; }
.bar.mini { width: 44px; height: 5px; flex: none; }
.fold-body { padding: 2px 2px 12px; animation: hv-open .18s ease; }
@keyframes hv-open { from { opacity: 0; transform: translateY(-3px); } to { opacity: 1; transform: none; } }
.fold-body > .plot:first-child { margin-top: 0; }
.fold-body .row { font-size: 13px; padding: 3px 0; cursor: pointer; }
.fold-body .row b { font-variant-numeric: tabular-nums; }
.cap { margin-bottom: 4px; }
.seg { flex-wrap: wrap; }
.seg > span:first-child { white-space: nowrap; }
.seg .counts { margin-left: auto; white-space: nowrap; }
.gpu + .gpu { margin-top: 12px; }
.body.dim { opacity: .55; }
.tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 10px; }
.tile { border-radius: 14px; padding: 12px 12px 10px; cursor: pointer;
  background: color-mix(in srgb, var(--primary-text-color) 4%, transparent); }
.tile-head { display: flex; justify-content: space-between; align-items: baseline; gap: 8px; }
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
.meter.engine { grid-template-columns: minmax(88px, 22%) 1fr 46px; }
.m-name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.m-val { text-align: right; font-variant-numeric: tabular-nums; font-weight: 600; }
.m-sub { font-size: 11px; color: var(--secondary-text-color); text-align: right; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.bar { height: 7px; border-radius: 99px; overflow: hidden; background: color-mix(in srgb, var(--primary-text-color) 9%, transparent); }
.bar > div { height: 100%; border-radius: 99px; transition: width .6s ease; }
.bar.thin { height: 3px; margin-top: 5px; }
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
.chip { --c: var(--secondary-text-color); font-size: 11px; font-weight: 600; padding: 2px 8px; border-radius: 99px;
  color: var(--c); background: color-mix(in srgb, var(--c) 14%, transparent); }
.temps { display: grid; grid-template-columns: repeat(auto-fill, minmax(84px, 1fr)); gap: 8px; }
.noinfo { cursor: default !important; }
.disk { padding: 6px 0 8px; border-bottom: 1px solid color-mix(in srgb, var(--primary-text-color) 6%, transparent); }
.disk:last-of-type { border-bottom: none; }
.d-top { display: flex; align-items: center; gap: 8px; font-size: 13px; cursor: pointer; min-width: 0; }
.d-top b { flex: none; }
.d-top b.ell { flex: 0 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.d-model { flex: 1; min-width: 0; font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.d-top .chip { flex: none; }
.dot { width: 9px; height: 9px; border-radius: 50%; flex: none; }
.d-sub { font-size: 11px; color: var(--secondary-text-color); margin-top: 2px; padding-left: 17px; }
.d-sub.flush { padding-left: 0; }
.d-why { font-size: 12px; font-weight: 500; padding-left: 17px; margin-top: 2px; }
.meter.tight { padding: 2px 0 0 17px; grid-template-columns: 34px 1fr 46px minmax(70px, 30%); }
.ups .meter.tight { padding-left: 0; grid-template-columns: 52px 1fr 46px minmax(70px, 30%); }
.ups .d-sub, .ups .d-why { padding-left: 0; }
.cap.top { margin-top: 10px; }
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
  description: "CPU, memory, network, filesystems and processes of a Linux host, with disks, UPS and everything else hostvane reads a tap away.",
  preview: true,
  documentationURL: "https://github.com/johnbr/ha-hostvane#the-card",
});
console.info(`%c hostvane-card %c ${CARD_VERSION} `, "background:#1fb5a6;color:#fff;border-radius:3px 0 0 3px", "background:#333;color:#fff;border-radius:0 3px 3px 0");

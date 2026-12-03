import { api, listen, isPreview } from './api.js';
import { t, lang, setLanguage } from './i18n.js';
import { bytes, bytesParts, count, percent, duration, truncateMiddle, escapeHtml as esc, setBinaryUnits } from './format.js';
import { icon } from './icons.js';
import { Sunburst } from './sunburst.js';
import { Treemap } from './treemap.js';
import { CATEGORIES, CATEGORY_COLORS, HIDDEN_COLOR, GROUP_COLOR, CHANGE_COLORS, css, partColor } from './colors.js';
import { getPref, setPref, getList, setList, animationsOn } from './prefs.js';
import { initSettings, openSettings, toggleSettings, settingsOpen, closeSettings, refreshSettings, settingsProgress, URLS } from './settings.js';

const LIST_LIMIT = 1500;
const REPO_URL = URLS.repo;
const FDA_URL = URLS.fda;
/** Folder levels the chart shows (a setting). */
const rings = () => +getPref('rings');

const $ = (sel, root = document) => root.querySelector(sel);

const state = {
  info: { os: 'linux', version: '' },
  volumes: [],
  scanId: null,
  scanPath: null,
  scanLabel: '',
  result: null,
  rootId: 0,
  focusId: 0,
  view: null,
  tab: 'contents',
  colorMode: getPref('colorMode'),
  chartView: getPref('chartView'),
  // Comparison with the previous scan: {previous_ms, delta} once loaded.
  compare: null,
  compareLoading: null,
  // Duplicate search: job, progress and result (kept until searched again).
  dup: { job: null, running: false, progress: null, result: null, minSize: 10_000_000, rootName: '' },
  lastDupDone: null,
  // Cleanup suggestions for the open scan.
  suggest: null,
  // Largest files: only files not changed for this many days (0 = any age).
  ageDays: 0,
  resultToken: 0,
  query: '',
  collector: new Map(),
  // What the Collector's items free together (frees_together), when more
  // than one; null: add up what each frees.
  collectorFrees: null,
  rows: new Map(),
  saved: new Map(),
  navToken: 0,
  // Token of a folder view being fetched (0: none).
  navigating: 0,
  panelToken: 0,
  // Keeping the open scan up to date: the backend's last status
  // ({state: 'idle' | 'updating' | 'stale'}), null when not watching.
  live: null,
  // Disk images of container tools in the open scan, and what their tools
  // report is inside (image id -> breakdown).
  vm: { result: null, images: [], bd: new Map(), acting: false },
};

let chart = null;

// ------------------------------------------------------------------ helpers

const isWindows = () => state.info.os === 'windows';
const isMac = () => state.info.os === 'macos';

function revealLabel() {
  if (isMac()) return t('reveal_mac');
  if (isWindows()) return t('reveal_win');
  return t('reveal_linux');
}

function itemsLabel(n) {
  return n === 1 ? t('item') : t('items', { n: count(n) });
}

// Hidden space can be split into named parts (other volumes on the same disk);
// the part without a more specific name is called "Hidden space".
const isHiddenRest = (node) => node.name === 'Hidden space';

function hiddenHint(node) {
  if (isHiddenRest(node)) return t('hidden_space_hint');
  const known = { Preboot: 'vol_preboot', Recovery: 'vol_recovery', VM: 'vol_vm', Update: 'vol_update' }[node.name];
  return `${t('volume_hint')}${known ? ` ${t(known)}` : ''}`;
}

// Parts of a disk image that have a label rather than a name of their own.
const PART_LABELS = new Set(['volumes', 'images', 'containers', 'build_cache', 'machines', 'system', 'shared_layers', 'volumes_other', 'cache_other']);
const TOOL_NAMES = { orbstack: 'OrbStack', docker_desktop: 'Docker Desktop', colima: 'Colima', podman: 'Podman', rancher: 'Rancher Desktop' };
const toolName = (key) => TOOL_NAMES[key] || key || '';
/** A container tool's disk image (a file the app can look inside). */
const isVmImage = (node) => node?.part?.key === 'image';

function displayName(node) {
  if (!node) return '';
  if (node.kind === 'hidden') return isHiddenRest(node) ? t('hidden_space') : node.name;
  if (node.kind === 'part') return PART_LABELS.has(node.part?.key) ? t(`vm_${node.part.key}`) : node.name;
  if (node.kind === 'group') return t('smaller_items', { n: count(node.items) });
  if (node.id === state.rootId) return state.scanLabel || node.name;
  return node.name;
}

/**
 * What APFS clones mean for an item, in one sentence, or '' when nothing:
 * an exact clone of a sibling, an original with clones next to it, or space
 * shared with clones elsewhere.
 */
function cloneNote(item) {
  // The size is a fair share: blocks shared with clones split equally
  // among the files that use them (Tree::fair_size).
  if (item.fair) {
    const lines = [];
    if (item.clone_of) lines.push(t('fair_clone_of', { name: item.clone_of }));
    else if (item.clones > 0) lines.push(t(item.clones === 1 ? 'fair_clones_one' : 'fair_clones', { n: count(item.clones) }));
    const parts = [t('fair_share', { size: bytes(item.size) })];
    // The scan root cannot go to the Trash.
    if (item.frees != null && item.id !== state.rootId) parts.push(t('fair_frees', { size: bytes(item.frees) }));
    if (item.allocated != null) parts.push(t('fair_full', { size: bytes(item.allocated) }));
    lines.push(`${parts.join(' · ')}.`, t('fair_explain'));
    return lines.join(' ');
  }
  if (item.clone_of) return t('clone_of', { name: item.clone_of });
  if (item.clones > 0) return t(item.clones === 1 ? 'clone_has_one' : 'clone_has', { n: count(item.clones) });
  const lines = [];
  // Folder sizes count clones once; `allocated` counts every clone in full.
  if (item.overlap > 0) lines.push(t('clone_overlap', { allocated: bytes(item.allocated ?? item.size + item.overlap), overlap: bytes(item.overlap) }));
  // The scan root cannot go to the Trash.
  if (item.shared > 0 && item.frees != null && item.id !== state.rootId) lines.push(t('clone_shared', { shared: bytes(item.shared), frees: bytes(item.frees) }));
  return lines.join(' ');
}

/** "+1.2 GB" / "−300 MB" for a change in size. */
function signedBytes(n) {
  if (!n) return bytes(0);
  return `${n > 0 ? '+' : '−'}${bytes(Math.abs(n))}`;
}

function changeClass(item) {
  if (item.new) return 'new';
  return item.delta > 0 ? 'up' : item.delta < 0 ? 'down' : 'same';
}

function shortDate(ms, withTime = false) {
  return new Date(ms).toLocaleString(lang(), withTime ? { dateStyle: 'medium', timeStyle: 'short' } : { day: 'numeric', month: 'short', year: 'numeric' });
}

function colorFor(item) {
  if (item.kind === 'hidden') return css(HIDDEN_COLOR);
  if (item.kind === 'group') return css(GROUP_COLOR);
  if (item.kind === 'part') return css(partColor(item));
  return chart?.colorOf(item.id) || css(CATEGORY_COLORS[item.cat ?? 7]);
}

function setScreen(name) {
  document.body.dataset.screen = name;
  for (const s of document.querySelectorAll('.screen')) s.hidden = s.id !== `screen-${name}`;
  hideTooltip();
  hideMenu();
}

/** Shows a message; `action` ({ label, run }) adds a button to it. */
function toast(message, kind = 'ok', action = null) {
  const root = $('#toast-root');
  const el = document.createElement('div');
  el.className = `toast ${kind}`;
  el.innerHTML = `${icon(kind === 'ok' ? 'check' : 'warn')}<span>${esc(message)}</span>`;
  if (action) {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'toast-action';
    b.textContent = action.label;
    b.addEventListener('click', () => {
      el.remove();
      action.run();
    });
    el.appendChild(b);
  }
  root.appendChild(el);
  // Give the user time to reach the button.
  const life = action ? 8000 : 3600;
  setTimeout(() => el.classList.add('out'), life);
  setTimeout(() => el.remove(), life + 400);
}

function errText(e) {
  return typeof e === 'string' ? e : e?.message || String(e);
}

async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const ta = document.createElement('textarea');
    ta.value = text;
    document.body.appendChild(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
  }
}

// ------------------------------------------------------------------ theme

const systemTheme = () => (matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark');

function loadTheme() {
  const saved = getPref('theme');
  const fromUrl = new URLSearchParams(location.search).get('theme');
  return fromUrl || (saved === 'system' ? systemTheme() : saved);
}

function applyTheme(theme) {
  document.documentElement.dataset.theme = theme;
  $('#btn-theme').innerHTML = icon(theme === 'dark' ? 'sun' : 'moon');
  syncChartTheme();
}

function syncChartTheme() {
  if (!chart) return;
  const cs = getComputedStyle(document.documentElement);
  const center = cs.getPropertyValue('--center').trim().split(/\s+/).map(Number);
  chart.setTheme({ center, ring: cs.getPropertyValue('--ring').trim() });
}

function toggleTheme() {
  const next = document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark';
  setPref('theme', next);
  applyTheme(next);
  refreshSettings();
}

// ------------------------------------------------------------------ preferences

function applyUnits() {
  const u = getPref('units');
  setBinaryUnits(u === 'binary' || (u === 'auto' && isWindows()));
}

function applyMotion() {
  const on = animationsOn();
  document.body.classList.toggle('no-motion', !on);
  chart?.setAnimate(on);
}

/** Applies a changed setting (called by the settings dialog). */
function applyPref(name, value) {
  setPref(name, value);
  switch (name) {
    case 'theme':
      applyTheme(value === 'system' ? systemTheme() : value);
      break;
    case 'language':
      setLanguage(value);
      refreshUI();
      break;
    case 'units':
      applyUnits();
      refreshUI();
      break;
    case 'colorMode':
      if (document.body.dataset.screen === 'result') setColorMode(value);
      else state.colorMode = value;
      break;
    case 'rings':
      if (document.body.dataset.screen === 'result') rebuildResult();
      break;
    case 'chartView':
      setChartView(value);
      break;
    case 'motion':
      applyMotion();
      break;
    case 'liveRefresh':
      api.setLiveRefresh(value === 'on').catch((e) => toast(errText(e), 'err'));
      break;
  }
}

/** Re-renders everything with text or sizes in it (language or units changed). */
function refreshUI() {
  labelTitlebar();
  const screen = document.body.dataset.screen;
  if (screen === 'home') renderHome();
  else if (screen === 'scan') renderScan();
  else if (screen === 'result') rebuildResult();
  $('.preview-badge') && ($('.preview-badge').textContent = t('preview_mode'));
  renderUpdateBanner();
  refreshSettings();
}

/** Builds the result screen again at the folder that is open. */
function rebuildResult() {
  if (!state.result) return;
  state.query = '';
  hideTooltip();
  hideMenu();
  renderResultShell();
  setColorMode(state.colorMode);
  navigate(state.focusId, 'pop');
}

// ------------------------------------------------------------------ home

function gauge(used, total, id) {
  const pct = total ? used / total : 0;
  const r = 36;
  const c = 2 * Math.PI * r;
  const stops =
    pct > 0.9 ? ['#ff5c7a', '#ff8a4c'] : pct > 0.75 ? ['#ff9f43', '#ffd43b'] : ['#7c5cff', '#ff4fa3'];
  return `
    <div class="gauge">
      <svg viewBox="0 0 86 86">
        <defs><linearGradient id="g${id}" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stop-color="${stops[0]}"/><stop offset="1" stop-color="${stops[1]}"/>
        </linearGradient></defs>
        <circle class="track" cx="43" cy="43" r="${r}" fill="none" stroke-width="9"/>
        <circle class="value" cx="43" cy="43" r="${r}" fill="none" stroke="url(#g${id})" stroke-width="9"
          stroke-linecap="round" stroke-dasharray="${c}" stroke-dashoffset="${c}" data-target="${c * (1 - pct)}"/>
      </svg>
      <div class="gauge-label">${Math.round(pct * 100)}%</div>
    </div>`;
}

function volumeLabel(v) {
  return v.name || (v.is_root ? t('system_disk') : v.mount_point);
}

function renderHome() {
  const el = $('#screen-home');
  el.innerHTML = `
    <div class="home">
      <div class="hero">
        <img class="hero-logo" src="img/logo.png" alt="" />
        <h1>2DriveScan</h1>
        <p>${esc(t('tagline'))}</p>
      </div>
      <div class="section-title">${esc(t('volumes'))}</div>
      <div class="vol-grid" id="vol-grid"><div class="empty">${esc(t('loading_volumes'))}</div></div>
      <div class="home-footer">
        <span>${esc(t('version', { v: state.info.version }))}</span>
        <button class="link-btn" data-url="${REPO_URL}">${icon('github')} GitHub</button>
        <span>${esc(t('free_open_source'))}</span>
        <button class="link-btn" id="home-settings" type="button">${icon('gear')} ${esc(t('settings'))}</button>
      </div>
    </div>`;
  el.querySelector('[data-url]').addEventListener('click', (e) => api.openExternal(e.currentTarget.dataset.url).catch(() => {}));
  $('#home-settings').addEventListener('click', () => openSettings('general'));
  loadVolumes();
}

function timeAgo(ms) {
  const diff = (ms - Date.now()) / 1000;
  const rtf = new Intl.RelativeTimeFormat(lang(), { numeric: 'auto' });
  const steps = [
    [60, 'second'],
    [3600, 'minute', 60],
    [86400, 'hour', 3600],
    [604800, 'day', 86400],
    [Infinity, 'week', 604800],
  ];
  const abs = Math.abs(diff);
  if (abs < 45) return t('just_now');
  for (const [limit, unit, div = 1] of steps) {
    if (abs < limit) return rtf.format(Math.round(diff / div), unit);
  }
  return new Date(ms).toLocaleDateString(lang());
}

/** Line and buttons for a saved scan of `path`, shown on its card. */
function savedBlock(saved) {
  if (!saved) return '';
  if (saved.complete) {
    return `
      <div class="vol-saved">${icon('check')}<span>${esc(t('scanned_ago', { when: timeAgo(saved.scanned_at_ms) }))}</span></div>
      <div class="vol-actions">
        <button class="btn btn-sm primary" type="button" data-act="open">${esc(t('open_scan'))}</button>
        <button class="btn btn-sm" type="button" data-act="rescan">${icon('refresh')}${esc(t('rescan'))}</button>
      </div>`;
  }
  return `
    <div class="vol-saved partial">${icon('refresh')}<span>${esc(t('unfinished_scan', { when: timeAgo(saved.scanned_at_ms) }))}</span></div>
    <div class="vol-actions">
      <button class="btn btn-sm primary" type="button" data-act="continue">${esc(t('continue_scan'))}</button>
    </div>`;
}

async function loadVolumes() {
  const [volumes, saved] = await Promise.all([
    api.listVolumes().catch(() => []),
    api.savedScans().catch(() => []),
  ]);
  state.volumes = volumes;
  state.saved = new Map(saved.map((s) => [s.root_path, s]));
  const grid = $('#vol-grid');
  if (!grid) return;
  const targets = [];
  const cards = state.volumes.map((v, i) => {
    const used = Math.max(0, v.total - v.available);
    const chips = [v.file_system && v.file_system.toUpperCase(), v.kind !== 'unknown' && v.kind.toUpperCase(), v.removable && t('removable')]
      .filter(Boolean)
      .map((c) => `<span class="chip">${esc(c)}</span>`)
      .join('');
    targets.push({ path: v.mount_point, label: volumeLabel(v) });
    return `
      <div class="vol-card glass" data-target="${targets.length - 1}" role="button" tabindex="0">
        ${gauge(used, v.total, i)}
        <div class="vol-info">
          <div class="vol-name">${icon(v.removable ? 'usb' : 'drive')}<span>${esc(volumeLabel(v))}</span></div>
          <div class="vol-sub">${esc(v.mount_point)}</div>
          <div class="vol-free">${esc(t('free_of', { free: bytes(v.available), total: bytes(v.total) }))}</div>
          ${state.saved.has(v.mount_point) ? savedBlock(state.saved.get(v.mount_point)) : `<div class="chips">${chips}</div>`}
        </div>
      </div>`;
  });
  if (state.info.home) {
    targets.push({ path: state.info.home, label: t('home_folder') });
    cards.push(`
      <div class="vol-card glass action" data-target="${targets.length - 1}" role="button" tabindex="0">
        <div class="action-icon">${icon('user')}</div>
        <div class="vol-info">
          <div class="vol-name">${esc(t('home_folder'))}</div>
          <div class="vol-sub">${esc(state.info.home)}</div>
          ${state.saved.has(state.info.home) ? savedBlock(state.saved.get(state.info.home)) : `<div class="vol-free">${esc(t('home_folder_hint'))}</div>`}
        </div>
      </div>`);
  }
  // Other folders scanned before.
  const shown = new Set(targets.map((x) => x.path));
  for (const s of state.saved.values()) {
    if (shown.has(s.root_path)) continue;
    const label = s.root_path.split(/[\\/]/).filter(Boolean).pop() || s.root_path;
    targets.push({ path: s.root_path, label });
    cards.push(`
      <div class="vol-card glass action" data-target="${targets.length - 1}" role="button" tabindex="0">
        <div class="action-icon">${icon('folder')}</div>
        <div class="vol-info">
          <div class="vol-name">${esc(label)}</div>
          <div class="vol-sub">${esc(s.root_path)} · ${esc(bytes(s.size))}</div>
          ${savedBlock(s)}
        </div>
      </div>`);
  }
  cards.push(`
    <div class="vol-card glass action" data-action="pick" role="button" tabindex="0">
      <div class="action-icon grad">${icon('folderPlus')}</div>
      <div class="vol-info">
        <div class="vol-name">${esc(t('scan_folder'))}</div>
        <div class="vol-free">${esc(t('scan_folder_hint'))}</div>
      </div>
    </div>`);
  grid.innerHTML = cards.join('');
  if (!state.volumes.length) grid.insertAdjacentHTML('afterbegin', `<div class="empty" style="grid-column:1/-1">${esc(t('no_volumes'))}</div>`);

  const activate = async (card, act) => {
    if (card.dataset.action === 'pick') {
      const path = await api.pickFolder().catch(() => null);
      if (path) startScan(path, path.split(/[\\/]/).filter(Boolean).pop() || path);
      return;
    }
    const target = targets[+card.dataset.target];
    const saved = state.saved.get(target.path);
    // Default action: open a finished scan, continue an unfinished one, or scan.
    const action = act || (saved ? (saved.complete ? 'open' : 'continue') : 'scan');
    if (action === 'open') openSaved(target.path, target.label);
    else startScan(target.path, target.label);
  };
  grid.querySelectorAll('.vol-card').forEach((card) => {
    card.addEventListener('pointermove', (e) => {
      const r = card.getBoundingClientRect();
      card.style.setProperty('--mx', `${e.clientX - r.left}px`);
      card.style.setProperty('--my', `${e.clientY - r.top}px`);
    });
    card.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-act]');
      activate(card, b ? b.dataset.act : null);
    });
    card.addEventListener('keydown', (e) => {
      if (e.target === card && (e.key === 'Enter' || e.key === ' ')) {
        e.preventDefault();
        activate(card, null);
      }
    });
  });
  requestAnimationFrame(() =>
    requestAnimationFrame(() => {
      grid.querySelectorAll('.gauge .value').forEach((c) => (c.style.strokeDashoffset = c.dataset.target));
    }),
  );
}

async function openSaved(path, label) {
  state.scanPath = path;
  state.scanLabel = label || path;
  state.scanId = null;
  // Loading a large saved scan takes a moment: say so.
  renderScan({ opening: true });
  setScreen('scan');
  try {
    const d = await api.openSaved(path);
    onDone(d, true);
  } catch (e) {
    toast(errText(e), 'err');
    showHome();
  }
}

function showHome() {
  setScreen('home');
  renderHome();
}

// ------------------------------------------------------------------ scanning

// The size of the saved scan being opened, from its summary.
function openingSize() {
  const saved = state.saved.get(state.scanPath);
  return saved && saved.size ? bytes(saved.size) : '…';
}

function renderScan({ opening = false } = {}) {
  $('#screen-scan').innerHTML = `
    <div class="scan">
      <div class="radar">
        <div class="glow"></div>
        <div class="track"></div>
        <div class="ring r1"></div>
        <div class="ring r2"></div>
        <div class="ring r3"></div>
        <div class="core"><div><div class="core-size" id="sc-bytes">${opening ? esc(openingSize()) : '0 B'}</div><div class="core-label">${esc(t(opening ? 'saved_scan' : 'found'))}</div></div></div>
      </div>
      <div class="scan-title">${esc(t(opening ? 'opening' : 'scanning'))} ${esc(state.scanLabel)}<small>${esc(state.scanPath)}</small></div>
      <div class="scan-stats"${opening ? ' hidden' : ''}>
        <div class="stat glass"><div class="stat-value" id="sc-files">0</div><div class="stat-label">${esc(t('files'))}</div></div>
        <div class="stat glass"><div class="stat-value" id="sc-dirs">0</div><div class="stat-label">${esc(t('folders'))}</div></div>
        <div class="stat glass"><div class="stat-value" id="sc-time">0 s</div><div class="stat-label">${esc(t('elapsed'))}</div></div>
      </div>
      <div class="scan-reused" id="sc-reused" hidden>${icon('bolt')}<span class="reused-text"></span></div>
      <div class="scan-path" id="sc-path">${esc(t(opening ? 'phase_opening' : 'preparing'))}</div>
      <button class="btn" id="sc-cancel" type="button"${opening ? ' hidden' : ''}>${icon('x')} ${esc(t('cancel'))}</button>
      <p class="scan-hint"${opening ? ' hidden' : ''}>${esc(t('scan_resume_hint'))}</p>
    </div>`;
  $('#sc-cancel').addEventListener('click', () => api.cancelScan());
}

async function startScan(path, label, { full = false } = {}) {
  if (!path) return;
  state.scanPath = path;
  state.scanLabel = label || path;
  state.scanId = null;
  renderScan();
  setScreen('scan');
  try {
    state.scanId = await api.startScan(path, full, getList('excluded'));
  } catch (e) {
    toast(`${t('scan_failed')}: ${errText(e)}`, 'err');
    showHome();
  }
}

// What the scan screen says while a step counts nothing (see ProgressEvent).
const PHASE_TEXT = { loading: 'phase_loading', changes: 'phase_changes', finishing: 'phase_finishing' };

function onProgress(p) {
  if (document.body.dataset.screen !== 'scan') return;
  if (state.scanId != null && p.scan_id !== state.scanId) return;
  $('#sc-bytes').textContent = bytes(p.bytes);
  $('#sc-files').textContent = count(p.files);
  $('#sc-dirs').textContent = count(p.dirs);
  $('#sc-time').textContent = duration(p.elapsed_ms);
  if (p.measuring) {
    // After the walk: mapping where APFS clones share blocks (macOS).
    const pct = p.clones_total ? Math.floor((p.clones_done / p.clones_total) * 100) : 0;
    $('#sc-path').textContent = t('measuring_clones', { pct });
  } else if (PHASE_TEXT[p.phase]) $('#sc-path').textContent = t(PHASE_TEXT[p.phase]);
  else if (p.current) $('#sc-path').textContent = truncateMiddle(p.current, 96);
  const reused = $('#sc-reused');
  if (reused && p.incremental) {
    reused.hidden = false;
    reused.querySelector('.reused-text').textContent = t('reused_folders', { n: count(p.reused || 0) });
  }
}

function onDone(d, opened = false) {
  if (!opened && state.scanId != null && d.scan_id !== state.scanId) return;
  state.result = d;
  state.resultToken++;
  state.rootId = d.stats.root_id;
  state.collector.clear();
  state.collectorFrees = null;
  state.query = '';
  state.compare = null;
  state.compareLoading = null;
  state.suggest = null;
  if (state.dup.running) api.cancelDuplicates().catch(() => {});
  state.dup = { ...state.dup, job: null, running: false, progress: null, result: null };
  showResult();
}

function onFailed(f) {
  if (state.scanId != null && f.scan_id !== state.scanId) return;
  if (!f.cancelled) toast(`${t('scan_failed')}: ${f.message}`, 'err');
  showHome();
}

// ------------------------------------------------------------------ result

function renderResultShell() {
  $('#screen-result').innerHTML = `
    <div class="result">
      <div class="chart-wrap">
        <div class="chart-top">
          <div class="usage glass" id="usage"></div>
          <div class="chart-tools">
            <div class="segmented glass" id="viewmode">
              <button type="button" data-view="sunburst" title="${esc(t('view_sunburst'))}" aria-label="${esc(t('view_sunburst'))}">${icon('pie')}</button>
              <button type="button" data-view="treemap" title="${esc(t('view_treemap'))}" aria-label="${esc(t('view_treemap'))}">${icon('grid')}</button>
            </div>
            <div class="segmented glass" id="colormode">
              <button type="button" data-mode="folder" aria-label="${esc(t('color_folders'))}">${icon('folder')}<span class="seg-label">${esc(t('color_folders'))}</span></button>
              <button type="button" data-mode="type" aria-label="${esc(t('color_types'))}">${icon('layers')}<span class="seg-label">${esc(t('color_types'))}</span></button>
              <button type="button" data-mode="change" aria-label="${esc(t('color_changes'))}">${icon('trend')}<span class="seg-label">${esc(t('color_changes'))}</span></button>
            </div>
          </div>
        </div>
        <div class="chart-canvas-host" id="chart-host">
          <canvas id="chart"></canvas>
          <div class="center-label" id="center"></div>
        </div>
        <div class="chart-status" id="status"></div>
      </div>
      <aside class="panel glass">
        <div class="panel-head">
          <div class="panel-title"><h2 id="p-title"></h2><p id="p-sub"></p></div>
          <button class="icon-btn" id="p-export" type="button" title="${esc(t('export_csv'))}" aria-label="${esc(t('export_csv'))}">${icon('download')}</button>
          <button class="icon-btn" id="p-reveal" type="button" title="${esc(revealLabel())}">${icon('eye')}</button>
        </div>
        <div class="search" id="search">
          ${icon('search')}
          <input id="search-input" type="text" spellcheck="false" autocomplete="off" placeholder="${esc(t('search_placeholder'))}" />
          <button class="clear" type="button">${icon('x')}</button>
        </div>
        <div class="tabs" id="tabs" role="tablist">
          ${[
            ['contents', 'list', 'contents'],
            ['largest', 'file', 'largest'],
            ['types', 'pie', 'types'],
            ['changes', 'trend', 'changes'],
            ['dupes', 'copy', 'duplicates'],
            ['cleanup', 'broom', 'cleanup'],
          ]
            .map(([tab, ic, label]) => `<button type="button" role="tab" data-tab="${tab}" title="${esc(t(label))}">${icon(ic)}<span class="tab-label">${esc(t(label))}</span></button>`)
            .join('')}
        </div>
        <div class="panel-body" id="p-body"></div>
      </aside>
      <div class="collector glass" id="collector"></div>
    </div>`;

  createChart();

  $('#colormode').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-mode]');
    if (b && !b.disabled) setColorMode(b.dataset.mode);
  });
  $('#viewmode').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-view]');
    if (b) applyPref('chartView', b.dataset.view);
  });
  $('#p-export').addEventListener('click', exportCsv);
  $('#tabs').addEventListener('click', (e) => {
    const b = e.target.closest('button[data-tab]');
    if (!b) return;
    state.tab = b.dataset.tab;
    if (state.query) clearSearch(false);
    refreshPanel();
  });
  $('#p-reveal').addEventListener('click', () => api.revealNode(state.focusId).catch((e) => toast(errText(e), 'err')));

  const input = $('#search-input');
  let debounce = 0;
  input.addEventListener('input', () => {
    $('#search').classList.toggle('has-text', !!input.value);
    clearTimeout(debounce);
    debounce = setTimeout(() => {
      state.query = input.value.trim();
      refreshPanel();
    }, 180);
  });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      clearSearch();
      input.blur();
    }
  });
  $('#search .clear').addEventListener('click', () => clearSearch());

  setupRowEvents($('#p-body'));
  renderUsage();
  renderStatus();
  renderCollector();
}

/** Creates the chart (sunburst or treemap) on a fresh canvas. */
function createChart() {
  chart?.destroy?.();
  const host = $('#chart-host');
  const old = $('#chart');
  const canvas = document.createElement('canvas');
  canvas.id = 'chart';
  old.replaceWith(canvas);
  const View = state.chartView === 'treemap' ? Treemap : Sunburst;
  host.closest('.chart-wrap').classList.toggle('view-treemap', state.chartView === 'treemap');
  chart = new View(canvas, {
    rings: rings(),
    animate: animationsOn(),
    hiddenLabel: (node) => displayName(node),
    formatSize: (n) => bytes(n),
    canGoUp: () => state.focusId !== state.rootId,
    onGeometry: positionCenter,
    onHover: onChartHover,
    onClick: (node) => {
      if (node.id < 0) return;
      if (opensSpaceDialog(node)) openSpaceDialog();
      else if ((node.kind === 'dir' || isVmImage(node)) && node.has_children) zoomIn(node.id);
      else highlightRow(node.id, true);
    },
    onDblClick: (node) => {
      if (node.id >= 0 && node.kind !== 'dir' && node.kind !== 'hidden') api.revealNode(node.id).catch((e) => toast(errText(e), 'err'));
    },
    onCenterClick: goUp,
    onContext: (node, e) => showMenu(node, e),
    onDragStart: (node, e) => beginDrag(node, e),
  });
  chart.setMode(state.colorMode);
  syncChartTheme();
  document.querySelectorAll('#viewmode button').forEach((b) => b.classList.toggle('active', b.dataset.view === state.chartView));
}

/** Switches between the sunburst and the treemap, keeping the folder that is open. */
function setChartView(view) {
  state.chartView = view;
  if (document.body.dataset.screen !== 'result' || !$('#chart-host')) return;
  createChart();
  if (state.view) chart.setData(state.view.root, 'pop');
  renderCenter();
}

/** Loads the comparison with the previous scan once per scan. */
function ensureComparison() {
  if (!state.result?.previous_ms) return Promise.resolve(null);
  if (state.compare) return Promise.resolve(state.compare);
  if (state.compareLoading) return state.compareLoading;
  const token = state.resultToken;
  state.compareLoading = api
    .loadComparison()
    .then((c) => {
      if (token !== state.resultToken) return null;
      state.compare = c;
      return c;
    })
    .catch((e) => {
      if (token === state.resultToken) toast(errText(e), 'err');
      return null;
    })
    .finally(() => {
      if (token === state.resultToken) state.compareLoading = null;
    });
  return state.compareLoading;
}

function clearSearch(refresh = true) {
  const input = $('#search-input');
  if (input) input.value = '';
  $('#search')?.classList.remove('has-text');
  state.query = '';
  if (refresh) refreshPanel();
}

async function setColorMode(mode) {
  if (mode === 'change' && !state.result?.previous_ms) mode = 'folder';
  state.colorMode = mode;
  if (mode !== 'change') setPref('colorMode', mode);
  document.querySelectorAll('#colormode button').forEach((b) => {
    b.classList.toggle('active', b.dataset.mode === mode);
    if (b.dataset.mode === 'change') {
      b.disabled = !state.result?.previous_ms;
      b.title = b.disabled ? t('color_change_unavailable') : '';
    }
  });
  renderStatus();
  if (mode === 'change' && !state.compare) {
    await ensureComparison();
    if (state.colorMode !== 'change') return;
    // Fetch the view again: it now carries the changes.
    if (state.view) await navigate(state.focusId, 'none');
  }
  chart?.setMode(mode);
  renderCenter();
  // Row colors depend on the chart colors.
  requestAnimationFrame(() => refreshPanel());
  renderCollector();
}

function showResult() {
  setScreen('result');
  renderResultShell();
  setColorMode(state.colorMode);
  navigate(state.rootId, 'sweep');
  // What container tools' disk images hold, when the tools run.
  loadVm();
  // Compare with the previous scan in the background.
  ensureComparison().then((c) => {
    if (!c || document.body.dataset.screen !== 'result') return;
    if (state.view && state.colorMode !== 'change') navigate(state.focusId, 'none');
  });
}

function positionCenter(geom) {
  const el = $('#center');
  if (!el) return;
  const size = geom.r0 * 2 * 0.86;
  el.style.left = `${geom.cx}px`;
  el.style.top = `${geom.cy}px`;
  el.style.width = `${size}px`;
  el.style.height = `${size}px`;
  el.style.setProperty('--cs', `${Math.max(18, geom.r0 * 0.3)}px`);
  el.querySelector('.center-size')?.style.setProperty('font-size', `${Math.max(18, geom.r0 * 0.3)}px`);
}

function renderCenter(node = null, { hoverCenter = false } = {}) {
  const el = $('#center');
  if (!el || !state.view) return;
  const focus = state.view.root;
  const n = node || focus;
  // Folders come with their size counting clones once.
  const [num, unit] = bytesParts(n.size);
  let sub;
  if (node && node !== focus) sub = percent(node.size, focus.size);
  else if (n.kind === 'dir') sub = itemsLabel(n.items);
  else sub = '';
  if (node && node.kind === 'group') sub = `${count(node.items)} · ${percent(node.size, focus.size)}`;
  const fs = Math.max(18, (chart?.geom?.r0 || 100) * 0.3);
  const delta = state.colorMode === 'change' && n.delta != null ? `<div class="center-delta ${changeClass(n)}">${esc(n.new ? t('change_new') : signedBytes(n.delta))}</div>` : '';
  el.innerHTML = `
    <div class="center-name">${esc(displayName(n))}</div>
    <div class="center-size" style="font-size:${fs}px">${esc(num)}<span class="unit">${esc(unit)}</span></div>
    ${delta || `<div class="center-sub">${esc(sub)}</div>`}
    <div class="center-up">${icon('up')}${esc(t('go_up_hint'))}</div>`;
  el.classList.toggle('can-up', state.focusId !== state.rootId);
  el.classList.toggle('hovering', hoverCenter);
}

function onChartHover(node, e, info) {
  if (node) {
    renderCenter(node);
    showTooltip(node, e);
    markRow(node.id);
  } else {
    renderCenter(null, { hoverCenter: info?.center });
    hideTooltip();
    markRow(null);
  }
}

function renderUsage() {
  const el = $('#usage');
  if (!el || !state.result) return;
  const v = state.result.volume;
  if (v) {
    const used = Math.max(0, v.total - v.available);
    // Hidden space gets its own hatched piece of the bar, as in the chart.
    const hidden = Math.min(used, state.result.stats.hidden || 0);
    // macOS counts purgeable space as free; the bar shows it apart. The note
    // takes the place of the total, which the tooltip still shows.
    const purgeable = purgeableOf(v);
    const tail = purgeable > 0 ? ` <span class="usage-purge">(${esc(t('usage_purgeable_short', { size: bytes(purgeable) }))})</span>` : ` · ${esc(bytes(v.total))}`;
    el.innerHTML = `
      <div class="usage-bar"><div class="usage-fill" style="width:${(used / v.total) * 100}%"><div class="usage-files"></div>${
        hidden > 0 ? `<div class="usage-hidden" style="width:${(hidden / used) * 100}%"></div>` : ''
      }</div>${purgeable > 0 ? `<div class="usage-purgeable" style="width:${(purgeable / v.total) * 100}%"></div>` : ''}</div>
      <div class="usage-text"><b>${esc(bytes(used))}</b> ${esc(t('used').toLowerCase())} · <b>${esc(bytes(v.available))}</b> ${esc(t('free').toLowerCase())}${tail}</div>`;
  } else {
    const s = state.result.stats;
    el.innerHTML = `<div class="usage-text">${icon('folder')} <b>${esc(bytes(Math.max(0, s.size - (s.overlap || 0))))}</b> ${esc(t('total_on_disk'))}</div>`;
    el.querySelector('.icon').style.cssText = 'width:14px;height:14px;vertical-align:-2px;margin-right:4px';
  }
  el.onmouseenter = showUsageTooltip;
  el.onmouseleave = hideTooltip;
  const details = hasSpaceDetails();
  el.classList.toggle('clickable', details);
  el.onclick = details ? openSpaceDialog : null;
  loadUsageParts();
  loadSpaceDetails();
}

/** Purgeable bytes of the scanned volume (macOS), at most its free space. */
function purgeableOf(v) {
  const p = state.space?.result === state.result ? state.space.details?.purgeable : null;
  return p > 0 ? Math.min(p, v.available) : 0;
}

/** Snapshots and purgeable space are shown for whole APFS volumes on macOS. */
const hasSpaceDetails = () => isMac() && state.result?.volume?.file_system?.toLowerCase() === 'apfs';

/** The leftover hidden space slice leads to the snapshots and purgeable space. */
const opensSpaceDialog = (node) => node.kind === 'hidden' && isHiddenRest(node) && hasSpaceDetails();

// Pieces of hidden space (other volumes on the disk), for the usage tooltip.
async function loadUsageParts() {
  state.usageParts = [];
  if (!state.result?.volume || !(state.result.stats.hidden > 0)) return;
  const result = state.result;
  try {
    const parts = (await api.listChildren(state.rootId, LIST_LIMIT)).filter((n) => n.kind === 'hidden');
    if (state.result === result) state.usageParts = parts;
  } catch {
    // The tooltip then shows the total only.
  }
}

// Snapshots and purgeable space: read once per opened scan (diskutil takes a moment).
async function loadSpaceDetails() {
  const result = state.result;
  if (!hasSpaceDetails() || state.space?.result === result) return;
  state.space = { result, details: null };
  try {
    const details = await api.spaceDetails(result.volume.mount_point);
    if (state.result !== result) return;
    state.space = { result, details };
    if (details.purgeable > 0) renderUsage();
  } catch {
    // Without details the bar and tooltip show what the scan knows.
  }
}

/**
 * Snapshots counted as hidden space: not the running system, and not purgeable
 * (macOS counts purgeable snapshots as free space).
 */
function hiddenSnapshots() {
  const list = state.space?.result === state.result ? state.space.details?.snapshots : null;
  return (list || []).filter((s) => s.kind !== 'system' && !s.purgeable);
}

// Shows right away (a native title waits about a second), below the bar.
function showUsageTooltip() {
  const v = state.result?.volume;
  const el = $('#usage');
  if (!v || !el) return;
  const used = Math.max(0, v.total - v.available);
  const hidden = Math.min(used, state.result.stats.hidden || 0);
  const purgeable = purgeableOf(v);
  const row = (swatch, label, size, sub = false) =>
    `<div class="tt-row${sub ? ' tt-row-sub' : ''}"><span class="tt-swatch ${swatch}"></span><span class="tt-label">${esc(label)}</span><span class="tt-val">${esc(size == null ? '' : bytes(size))}</span><span class="tt-pct">${esc(size == null ? '' : percent(size, v.total))}</span></div>`;
  let rows = row('sw-files', t('usage_files'), used - hidden);
  // Clones the scan found more than once; already left out of the files.
  const stats = state.result.stats;
  if (stats.overlap > 0) {
    const label = t('usage_overlap');
    rows += `<div class="tt-row tt-row-sub"><span class="tt-swatch sw-none"></span><span class="tt-label">${esc(label)}</span><span class="tt-val">${esc(`${stats.overlap_estimated ? '~' : ''}${bytes(stats.overlap)}`)}</span><span class="tt-pct"></span></div>`;
  }
  // Counted once, the files should fit in the used space; say so when not.
  const scanned = Math.max(0, stats.size - (stats.hidden || 0) - (stats.overlap || 0));
  const over = scanned > used ? scanned - used : 0;
  if (hidden > 0) {
    rows += row('sw-hidden', t('hidden_space'), hidden);
    // Named volumes first, the leftover last.
    const parts = [...(state.usageParts || [])].sort((a, b) => isHiddenRest(a) - isHiddenRest(b));
    if (parts.length > 1) rows += parts.map((n) => row('sw-none', isHiddenRest(n) ? t('hidden_other') : displayName(n), n.size, true)).join('');
    // macOS reports no snapshot sizes: a count, no number of bytes.
    const snaps = hiddenSnapshots();
    if (snaps.length) rows += row('sw-none', t('snapshots_n', { n: count(snaps.length) }), null, true);
  }
  rows += row('sw-free', t('free'), v.available);
  if (purgeable > 0) rows += row('sw-purgeable', t('purgeable'), purgeable, true);
  const tip = $('#tooltip');
  tip.innerHTML = `
    <div class="tt-name">${esc(state.scanLabel || v.name)}</div>
    <div class="tt-size">${esc(bytes(used))} <span class="tt-unit">${esc(t('used').toLowerCase())}</span></div>
    <div class="tt-sub">${esc(t('usage_of', { total: bytes(v.total) }))}</div>
    <div class="tt-rows">${rows}</div>
    ${hidden > 0 ? `<div class="tt-hint">${esc(t('usage_hint'))}</div>` : ''}
    ${over > used / 200 ? `<div class="tt-hint">${icon('info')} ${esc(t('usage_over', { size: bytes(over) }))}</div>` : ''}
    ${hasSpaceDetails() ? `<div class="tt-hint">${icon('info')} ${esc(t('usage_click'))}</div>` : ''}`;
  tip.hidden = false;
  const box = el.getBoundingClientRect();
  const r = tip.getBoundingClientRect();
  tip.style.left = `${Math.max(8, Math.min(box.left, innerWidth - r.width - 8))}px`;
  tip.style.top = `${box.bottom + 8}px`;
}

// ------------------------------------------------------------------ snapshots and purgeable space

const SOFTWARE_UPDATE_URL = 'x-apple.systempreferences:com.apple.Software-Update-Settings.extension';
const TIME_MACHINE_URL = 'x-apple.systempreferences:com.apple.Time-Machine-Settings.extension';
const SNAPSHOT_KINDS = ['time_machine', 'update', 'time_machine_backup', 'other', 'system'];

/** "2026-11-23-101530" from a Time Machine snapshot name, as tmutil wants it. */
const tmDate = (name) => name.match(/\d{4}-\d{2}-\d{2}-\d{6}/)?.[0] || null;

/** Quotes a path for the shell when it needs it. */
const shellPath = (p) => (/^[\w/.-]+$/.test(p) ? p : `'${p.replace(/'/g, `'\\''`)}'`);

/**
 * Explains snapshots and purgeable space, with the safe way to free each kind.
 * The app itself never deletes a snapshot: that cannot be undone.
 */
async function openSpaceDialog() {
  if (!hasSpaceDetails()) return;
  hideTooltip();
  const result = state.result;
  const v = result.volume;
  const root = $('#modal-root');
  const render = (details) => {
    if (state.result !== result) return;
    const snaps = details?.snapshots;
    const purgeable = details?.purgeable > 0 ? Math.min(details.purgeable, v.available) : 0;
    let body = '';
    if (!details) body = `<div class="space-loading">${esc(t('space_loading'))}</div>`;
    else {
      body += `
        <section class="space-sec">
          <div class="space-head"><span class="space-sw sw-purgeable"></span><b>${esc(t('purgeable'))}</b><span class="space-size">${esc(details.purgeable == null ? '–' : bytes(purgeable))}</span></div>
          <p>${esc(t('purgeable_hint'))}</p>
        </section>`;
      if (snaps == null) body += `<section class="space-sec"><p>${esc(t('snapshots_unknown'))}</p></section>`;
      else {
        const extra = snaps.filter((s) => s.kind !== 'system').length;
        const groups = SNAPSHOT_KINDS.map((k) => [k, snaps.filter((s) => s.kind === k)]).filter(([, list]) => list.length);
        body += `
          <section class="space-sec">
            <div class="space-head"><span class="space-sw sw-hidden"></span><b>${esc(t('snapshots'))}</b><span class="space-size">${esc(count(extra))}</span></div>
            <p>${esc(t(extra ? 'snapshots_hint' : 'snapshots_none'))}</p>
            ${groups.map(([kind, list]) => snapshotGroup(kind, list, { mount: v.mount_point, amount: purgeable })).join('')}
          </section>`;
      }
    }
    root.innerHTML = `
      <div class="modal-overlay">
        <div class="modal space-modal" role="dialog" aria-modal="true" aria-labelledby="space-h">
          <div class="space-top">
            <div class="modal-icon space-icon">${icon('drive')}</div>
            <div>
              <h3 id="space-h">${esc(t('space_title'))}</h3>
              <div class="space-sub">${esc(state.scanLabel || v.name)} · ${esc(t('space_sub', { free: bytes(v.available), total: bytes(v.total) }))}</div>
            </div>
          </div>
          <div class="space-body">${body}</div>
          <div class="space-foot">${icon('lock')}<span>${esc(t('snapshots_never_deleted'))}</span></div>
          <div class="modal-actions"><button class="btn" id="space-close" type="button">${esc(t('close'))}</button></div>
        </div>
      </div>`;
    const close = () => (root.innerHTML = '');
    $('#space-close').addEventListener('click', close);
    root.querySelector('.modal-overlay').addEventListener('click', (e) => e.target === e.currentTarget && close());
    root.querySelectorAll('[data-copy]').forEach((b) =>
      b.addEventListener('click', async () => {
        await copyText(b.dataset.copy);
        toast(t('command_copied'));
      }),
    );
    root.querySelectorAll('[data-open]').forEach((b) => b.addEventListener('click', () => api.openExternal(b.dataset.open).catch((e) => toast(errText(e), 'err'))));
    $('#space-close').focus();
  };
  const cached = state.space?.result === result ? state.space.details : null;
  render(cached);
  if (cached) return;
  let details;
  try {
    details = await api.spaceDetails(v.mount_point);
  } catch {
    details = { purgeable: null, snapshots: null };
  }
  if (state.result !== result) return;
  state.space = { result, details };
  if (root.querySelector('.space-modal')) render(details);
  renderUsage();
}

function snapshotGroup(kind, list, { mount, amount }) {
  const cmd = (text) =>
    `<div class="space-cmd"><code title="${esc(text)}">${esc(text)}</code><button class="btn btn-sm" type="button" data-copy="${esc(text)}">${icon('copy')}${esc(t('copy_command'))}</button></div>`;
  let action = '';
  if (kind === 'time_machine') {
    // Asks macOS to free about as much as the purgeable space (at least
    // 10 GB), at the highest urgency. macOS still decides what goes.
    const amountToFree = Math.round(Math.max(amount, 10e9));
    action = `
      ${cmd(`tmutil thinlocalsnapshots ${shellPath(mount)} ${amountToFree} 4`)}
      <div class="space-actions"><button class="btn btn-sm ghost" type="button" data-open="${TIME_MACHINE_URL}">${icon('external')}${esc(t('open_time_machine'))}</button></div>`;
  } else if (kind === 'update') {
    action = `<div class="space-actions"><button class="btn btn-sm" type="button" data-open="${SOFTWARE_UPDATE_URL}">${icon('external')}${esc(t('open_software_update'))}</button></div>`;
  }
  const rows = list
    .map((s) => {
      const when = s.date ? new Date(s.date).toLocaleString(lang(), { dateStyle: 'medium', timeStyle: 'short' }) : null;
      const del = kind === 'time_machine' && tmDate(s.name) ? `sudo tmutil deletelocalsnapshots ${tmDate(s.name)}` : null;
      return `
        <div class="snap-row">
          <div class="snap-name" title="${esc(s.name)}">${esc(when || s.name)}</div>
          ${s.purgeable ? `<span class="snap-tag">${esc(t('snapshot_purgeable'))}</span>` : ''}
          ${del ? `<button class="snap-copy" type="button" data-copy="${esc(del)}" title="${esc(t('copy_delete_command'))}" aria-label="${esc(t('copy_delete_command'))}">${icon('copy')}</button>` : ''}
        </div>`;
    })
    .join('');
  return `
    <div class="snap-group">
      <div class="snap-kind"><b>${esc(t(`snap_${kind}`))}</b><span>${esc(count(list.length))}</span></div>
      <p>${esc(t(`snap_${kind}_hint`))}</p>
      <div class="snap-list">${rows}</div>
      ${action}
    </div>`;
}

function renderStatus() {
  const el = $('#status');
  if (!el || !state.result) return;
  const { stats, elapsed_ms, saved, changed_folders } = state.result;
  // A rescan that used the file system's change history read only the changed folders.
  const summary = changed_folders != null
    ? t('updated_summary', { files: count(stats.files), n: count(changed_folders), time: duration(elapsed_ms) })
    : t('scanned_summary', { files: count(stats.files), time: duration(elapsed_ms) });
  let html = `<span id="live-slot" class="live-slot">${liveStatusHtml()}</span>`;
  html += saved
    ? `<span>${esc(t('saved_summary', { files: count(stats.files), when: new Date(stats.scanned_at_ms).toLocaleString(lang(), { dateStyle: 'medium', timeStyle: 'short' }) }))}</span>`
    : `<span>${esc(summary)}</span>`;
  if (stats.unreadable > 0) {
    if (isMac() && state.info.full_disk_access === true) {
      // With Full Disk Access, what is left belongs to the system (root-only or SIP-protected).
      html += `<span class="status-note" title="${esc(t('unreadable_system_hint'))}">${icon('lock')}${esc(t('unreadable_system', { n: count(stats.unreadable) }))}</span>`;
    } else {
      html += `<span class="status-warn">${icon('lock')}${esc(t('unreadable', { n: count(stats.unreadable) }))}</span>`;
      if (isMac()) html += `<button class="status-link" id="fda" type="button">${esc(t('grant_access'))}</button>`;
    }
  }
  if (state.colorMode === 'change') {
    const key = (c, label) => `<span><i style="background:${css(CHANGE_COLORS[c])}"></i>${esc(t(label))}</span>`;
    html += `<span class="change-legend">${key('up', 'legend_up')}${key('down', 'legend_down')}${key('new', 'legend_new')}</span>`;
  } else html += `<span class="tip">${esc(t('shortcuts'))}</span>`;
  el.innerHTML = html;
  $('#fda')?.addEventListener('click', () => api.openExternal(FDA_URL).catch((e) => toast(errText(e), 'err')));
  bindLiveStatus();
}

// ------------------------------------------------------------------ live updates

// "Updating…" stays up at least this long, so a quick refresh does not flicker.
const LIVE_MIN_UPDATING_MS = 700;
let liveUpdatingSince = 0;
let liveTimer = 0;

/** Status of keeping the open scan up to date, from the backend. */
function onLiveStatus(s) {
  clearTimeout(liveTimer);
  const next = s && s.state !== 'off' ? s : null;
  if (next?.state === 'updating') liveUpdatingSince = Date.now();
  else if (state.live?.state === 'updating' && next) {
    const left = LIVE_MIN_UPDATING_MS - (Date.now() - liveUpdatingSince);
    if (left > 0) {
      liveTimer = setTimeout(() => onLiveStatus(s), left);
      return;
    }
  }
  state.live = next;
  renderLiveStatus();
}

function liveStatusHtml() {
  const s = state.live;
  if (!s || !state.result) return '';
  if (s.state === 'stale') {
    return `<span class="live-status stale" title="${esc(t('live_stale_hint'))}">${icon('warn')}${esc(t('live_stale'))}</span><button class="status-link" id="live-refresh" type="button">${esc(t('live_refresh'))}</button>`;
  }
  const updating = s.state === 'updating';
  return `<span class="live-status${updating ? ' updating' : ''}" title="${esc(t('live_hint'))}"><i class="live-dot"></i>${esc(t(updating ? 'live_updating' : 'live_idle'))}</span>`;
}

function renderLiveStatus() {
  const slot = $('#live-slot');
  if (!slot) return;
  slot.innerHTML = liveStatusHtml();
  bindLiveStatus();
}

function bindLiveStatus() {
  $('#live-refresh')?.addEventListener('click', () => {
    // Checks every folder in the background; without a watcher, rescan.
    api.refreshNow().catch(() => rescanCurrent());
  });
}

/** The open scan was brought up to date in the background. */
async function onRefreshed(d) {
  if (!state.result) return;
  // Changed in place, so what was loaded for this scan stays valid.
  state.result.stats = d.stats;
  if (d.volume) state.result.volume = d.volume;
  if (document.body.dataset.screen !== 'result' || !chart) return;
  state.suggest = null;
  renderUsage();
  renderStatus();
  await refreshView();
  resolveCollector();
  // A disk image that changed: ask its tool again (reused for a minute).
  loadVm();
}

/**
 * Fetches the open folder again without animation, keeping the list where it
 * was scrolled to. When the folder is gone, the nearest folder above it.
 */
async function refreshView() {
  // The user is moving to another folder: that view comes fresh anyway.
  if (state.navigating) return;
  const token = ++state.navToken;
  const ids = (state.view?.crumbs || []).map((c) => c.id).reverse();
  if (!ids.length) ids.push(state.focusId);
  for (const id of ids) {
    let view;
    try {
      view = await api.getView(id, rings());
    } catch {
      continue;
    }
    if (token !== state.navToken) return;
    const body = $('#p-body');
    const scroll = body ? body.scrollTop : 0;
    state.focusId = id;
    state.view = view;
    chart.setData(view.root, 'none');
    hideTooltip();
    renderCrumbs();
    renderCenter();
    renderPanelHead();
    $('#btn-up').disabled = id === state.rootId;
    await refreshPanel();
    if (body && $('#p-body') === body) body.scrollTop = scroll;
    return;
  }
}

// ------------------------------------------------------------------ navigation

async function navigate(id, mode = 'pop', anchorId = null) {
  const token = ++state.navToken;
  let view;
  state.navigating = token;
  try {
    view = await api.getView(id, mode === 'out' ? rings() + 1 : rings());
  } catch (e) {
    if (id !== state.rootId) return navigate(state.rootId, 'pop');
    toast(errText(e), 'err');
    return;
  } finally {
    if (state.navigating === token) state.navigating = 0;
  }
  if (token !== state.navToken) return;
  // Another item: its list starts at the top.
  if (id !== state.focusId && $('#p-body')) $('#p-body').scrollTop = 0;
  state.focusId = id;
  state.view = view;
  chart.setData(view.root, mode, anchorId);
  hideTooltip();
  renderCrumbs();
  renderCenter();
  renderPanelHead();
  $('#btn-up').disabled = id === state.rootId;
  refreshPanel();
}

function zoomIn(id) {
  if (id === state.focusId) return;
  navigate(id, 'in', id);
}

function goUp() {
  const crumbs = state.view?.crumbs || [];
  const idx = crumbs.findIndex((c) => c.id === state.rootId);
  if (crumbs.length < 2 || state.focusId === state.rootId || idx < 0) return;
  navigate(crumbs[crumbs.length - 2].id, 'out', state.focusId);
}

function renderCrumbs() {
  const nav = $('#crumbs');
  const crumbs = (state.view?.crumbs || []).filter((c, i, arr) => i >= arr.findIndex((x) => x.id === state.rootId));
  nav.innerHTML = crumbs
    .map((c, i) => {
      const name = c.id === state.rootId ? state.scanLabel : c.name;
      const cur = i === crumbs.length - 1;
      return `${i ? `<span class="crumb-sep">${icon('chevron')}</span>` : ''}<button class="crumb${cur ? ' current' : ''}" data-id="${c.id}" type="button" title="${esc(name)}">${esc(name)}</button>`;
    })
    .join('');
  nav.querySelectorAll('.crumb').forEach((b) =>
    b.addEventListener('click', () => {
      const id = +b.dataset.id;
      if (id !== state.focusId) navigate(id, 'out', state.focusId);
    }),
  );
  nav.scrollLeft = nav.scrollWidth;
}

function renderPanelHead() {
  const root = state.view.root;
  $('#p-title').textContent = displayName(root);
  $('#p-title').title = state.view.path;
  $('#p-sub').textContent = isVmImage(root) ? `${bytes(root.size)} · ${t('vm_disk_image', { tool: toolName(root.part.tool) })}` : `${bytes(root.size)} · ${itemsLabel(root.items)}`;
  $('#p-sub').title = cloneNote(root);
}

// ------------------------------------------------------------------ side panel

function rowHtml(item, { total, sub = null, showPct = true, meta = null, pct = null, barColor = null }) {
  const color = colorFor(item);
  const isDir = item.kind === 'dir';
  const glyphIcon = item.kind === 'group' ? 'layers' : item.kind === 'hidden' ? (isHiddenRest(item) ? 'lock' : 'drive') : isDir ? 'folder' : isVmImage(item) || item.kind === 'part' ? partIcon(item) : 'file';
  const clickable = item.id >= 0 && (item.kind !== 'hidden' || opensSpaceDialog(item));
  const share = pct ?? (total ? Math.min(1, item.size / total) : 0);
  const collected = state.collector.has(item.id) ? ' collected' : '';
  return `
    <div class="row${clickable ? ' clickable' : ''}${collected}" data-id="${item.id}">
      <div class="bar" style="--pct:${share};background:${barColor || color}"></div>
      <div class="glyph${item.kind === 'group' ? ' group' : ''}" style="background:${color}">${icon(glyphIcon)}</div>
      <div class="label">
        <div class="name" title="${esc(displayName(item))}">${esc(displayName(item))}${item.locked ? `<span class="locked-badge" title="${esc(t('locked_item'))}">${icon('lock')}</span>` : ''}${
          item.kind !== 'dir' && (item.shared > 0 || item.clone_of || item.clones > 0 || item.fair) ? `<span class="locked-badge clone-badge" title="${esc(cloneNote(item))}">${icon('copy')}</span>` : ''
        }</div>
        ${sub ? `<div class="sub" title="${esc(sub)}">${esc(sub)}</div>` : ''}
      </div>
      <div class="meta">${meta ?? `<div class="size">${esc(bytes(item.size))}</div>${showPct ? `<div class="pct">${esc(percent(item.size, total))}</div>` : ''}`}</div>
    </div>`;
}

const AGES = [0, 90, 180, 365, 730];

function emptyState(ic, title, text) {
  return `<div class="empty-state">${icon(ic)}${title ? `<b>${esc(title)}</b>` : ''}<p>${esc(text)}</p></div>`;
}

async function refreshPanel() {
  const body = $('#p-body');
  if (!body || !state.view) return;
  const token = ++state.panelToken;
  const id = state.focusId;
  const total = state.view.root.size;
  document.querySelectorAll('#tabs button').forEach((b) => b.classList.toggle('active', !state.query && b.dataset.tab === state.tab));
  state.rows.clear();
  try {
    if (state.query) {
      body.innerHTML = `<div class="empty">${esc(t('searching'))}</div>`;
      const hits = await api.search(id, state.query, 300);
      if (token !== state.panelToken) return;
      hits.forEach((h) => state.rows.set(h.id, h));
      body.innerHTML = hits.length
        ? hits.map((h) => rowHtml(h, { total, sub: h.rel_path, showPct: false })).join('')
        : `<div class="empty">${esc(t('no_results'))}</div>`;
    } else if (state.tab === 'contents') {
      const items = await api.listChildren(id, LIST_LIMIT);
      if (token !== state.panelToken) return;
      if (isVmImage(state.view.root)) {
        renderVmPanel(body, id, items, total);
        return;
      }
      items.forEach((h) => h.id >= 0 && state.rows.set(h.id, h));
      const subOf = (h) => (h.kind === 'dir' ? itemsLabel(h.items) : h.kind === 'hidden' && !isHiddenRest(h) ? t('volume_sub') : isVmImage(h) ? vmRowSub(h) : null);
      body.innerHTML = items.length ? items.map((h) => rowHtml(h, { total, sub: subOf(h) })).join('') : `<div class="empty">${esc(t('empty_folder'))}</div>`;
    } else if (state.tab === 'largest') {
      const hits = await api.largestFiles(id, 150, state.ageDays);
      if (token !== state.panelToken) return;
      hits.forEach((h) => state.rows.set(h.id, h));
      const select = `
        <div class="list-tools">
          <select id="age-filter" aria-label="${esc(t('age_any'))}">
            ${AGES.map((d) => `<option value="${d}"${d === state.ageDays ? ' selected' : ''}>${esc(t(d ? `age_${d}` : 'age_any'))}</option>`).join('')}
          </select>
        </div>`;
      const sub = (h) => [h.rel_path, h.modified_ms ? t('modified_on', { date: shortDate(h.modified_ms) }) : ''].filter(Boolean).join(' · ');
      let list;
      if (hits.length) list = hits.map((h) => rowHtml(h, { total, sub: sub(h) })).join('');
      else if (state.ageDays && state.result && !state.result.file_dates) list = emptyState('file', '', t('age_unknown'));
      else list = `<div class="empty">${esc(t(state.ageDays ? 'age_none' : 'empty_folder'))}</div>`;
      body.innerHTML = select + list;
      $('#age-filter').addEventListener('change', (e) => {
        state.ageDays = +e.target.value;
        refreshPanel();
      });
    } else if (state.tab === 'changes') {
      await renderChanges(body, token, id);
    } else if (state.tab === 'dupes') {
      renderDuplicates(body);
    } else if (state.tab === 'cleanup') {
      await renderCleanup(body, token);
    } else {
      const tt = await api.typeTotals(id);
      if (token !== state.panelToken) return;
      body.innerHTML = typesHtml(tt);
      body.querySelectorAll('.type-row').forEach((r) => r.addEventListener('click', () => setColorMode('type')));
    }
  } catch (e) {
    if (token === state.panelToken) body.innerHTML = `<div class="empty">${esc(errText(e))}</div>`;
  }
}

// ------------------------------------------------------------------ changes

async function renderChanges(body, token, id) {
  if (!state.result?.previous_ms) {
    body.innerHTML = emptyState('trend', t('changes_none_title'), t('changes_none'));
    return;
  }
  if (!state.compare) {
    body.innerHTML = `<div class="empty">${esc(t('changes_loading'))}</div>`;
    await ensureComparison();
    if (token !== state.panelToken) return;
  }
  const ch = await api.changes(id, 500);
  if (token !== state.panelToken) return;
  if (!ch) {
    body.innerHTML = emptyState('trend', t('changes_none_title'), t('changes_none'));
    return;
  }
  ch.items.forEach((h) => state.rows.set(h.id, h));
  const cls = changeClass({ delta: ch.delta });
  const head = `
    <div class="chg-head">
      <div class="chg-delta ${cls}">${esc(signedBytes(ch.delta))}</div>
      <div class="chg-sub">${esc(t('changes_since', { when: shortDate(ch.previous_ms, true) }))}<br>${esc(t('changes_was', { before: bytes(Math.max(0, ch.size - ch.delta)), now: bytes(ch.size) }))}</div>
      ${state.colorMode === 'change' ? '' : `<button class="link-btn" id="chg-color" type="button">${icon('trend')} ${esc(t('changes_color'))}</button>`}
    </div>`;
  const max = Math.max(1, ...ch.items.map((h) => Math.abs(h.delta)));
  const rows = ch.items
    .map((h) => {
      const c = changeClass(h);
      const meta = `<div class="size delta ${c}">${esc(h.new ? `${t('change_new')} · ${bytes(h.size)}` : signedBytes(h.delta))}</div><div class="pct">${esc(bytes(h.size))}</div>`;
      return rowHtml(h, { total: ch.size, meta, pct: Math.abs(h.delta) / max, barColor: css(CHANGE_COLORS[c] || CHANGE_COLORS.same) });
    })
    .join('');
  body.innerHTML = head + (rows || `<div class="empty">${esc(t('changes_nothing'))}</div>`);
  $('#chg-color')?.addEventListener('click', () => setColorMode('change'));
}

// ------------------------------------------------------------------ duplicates

const DUP_SIZES = [1_000_000, 10_000_000, 100_000_000];

function renderDuplicates(body) {
  const d = state.dup;
  const folder = displayName(state.view.root);
  if (d.running) {
    body.innerHTML = `
      <div class="dup-run">
        <b>${esc(t('dup_title'))}</b>
        <p class="dup-phase" id="dup-phase"></p>
        <div class="progress"><div id="dup-bar"></div></div>
        <button class="btn btn-sm" id="dup-cancel" type="button">${icon('x')}${esc(t('cancel'))}</button>
      </div>`;
    updateDupProgress();
    $('#dup-cancel').addEventListener('click', () => api.cancelDuplicates().catch(() => {}));
    return;
  }
  if (!d.result) {
    body.innerHTML = `
      <div class="dup-intro">
        ${icon('copy')}
        <b>${esc(t('dup_title'))}</b>
        <p>${esc(t('dup_intro', { folder }))}</p>
        <label class="dup-min">${esc(t('dup_min'))}
          <select id="dup-min">${DUP_SIZES.map((v) => `<option value="${v}"${v === d.minSize ? ' selected' : ''}>${esc(bytes(v))}</option>`).join('')}</select>
        </label>
        <button class="btn primary" id="dup-start" type="button">${icon('search')}${esc(t('dup_start'))}</button>
      </div>`;
    $('#dup-min').addEventListener('change', (e) => (state.dup.minSize = +e.target.value));
    $('#dup-start').addEventListener('click', startDuplicates);
    return;
  }
  const r = d.result;
  if (!r.groups.length) {
    body.innerHTML = emptyState('check', '', t('dup_none', { folder: d.rootName })) + `<div class="dup-again"><button class="btn btn-sm" id="dup-again" type="button">${icon('refresh')}${esc(t('dup_again'))}</button></div>`;
    $('#dup-again').addEventListener('click', () => {
      state.dup.result = null;
      refreshPanel();
    });
    return;
  }
  const groups = r.groups
    .map((g, i) => {
      const item = (f) => ({ id: f.id, name: f.name, size: f.size, kind: 'file', cat: f.cat, shared: f.shared || 0, frees: f.shared ? Math.max(0, f.size - f.shared) : null });
      g.files.forEach((f) => state.rows.set(f.id, item(f)));
      const files = g.files
        .map((f) => rowHtml(item(f), { total: 0, sub: `\u200e${f.path.slice(0, Math.max(0, f.path.length - f.name.length - 1))}\u200e`, showPct: false }))
        .join('');
      return `
        <div class="dup-group">
          <div class="dup-head">
            <span class="dup-count">${g.files.length} × ${esc(bytes(g.size))}</span>
            <span class="dup-extra">${esc(t('dup_extra', { size: bytes(g.wasted) }))}</span>
            <button class="btn btn-sm ghost" type="button" data-dup="${i}">${esc(t('dup_collect'))}</button>
          </div>
          ${g.shared ? `<div class="dup-note">${icon('copy')} ${esc(t('dup_clones'))}</div>` : ''}
          ${files}
        </div>`;
    })
    .join('');
  body.innerHTML = `
    <div class="dup-summary">
      <b>${esc(r.total_groups === 1 ? t('dup_summary_one', { size: bytes(r.wasted) }) : t('dup_summary', { n: count(r.total_groups), size: bytes(r.wasted) }))}</b>
      <p>${esc(r.total_groups > r.groups.length ? `${t('dup_shown', { n: count(r.groups.length) })} ` : '')}${esc(t('dup_keep_hint'))}</p>
      <div class="dup-actions">
        <button class="btn btn-sm primary" id="dup-all" type="button">${icon('trash')}${esc(t('dup_collect_all'))}</button>
        <button class="btn btn-sm" id="dup-again" type="button">${icon('refresh')}${esc(t('dup_again'))}</button>
      </div>
    </div>
    ${groups}`;
  const extras = (g) => g.files.slice(1).map((f) => f.id);
  $('#dup-all').addEventListener('click', () => addManyToCollector(r.groups.flatMap(extras)));
  $('#dup-again').addEventListener('click', () => {
    state.dup.result = null;
    refreshPanel();
  });
  body.querySelectorAll('[data-dup]').forEach((b) => b.addEventListener('click', (e) => {
    e.stopPropagation();
    addManyToCollector(extras(r.groups[+b.dataset.dup]));
  }));
}

async function startDuplicates() {
  state.dup = { ...state.dup, running: true, progress: null, result: null, rootName: displayName(state.view.root), job: null };
  refreshPanel();
  try {
    const job = await api.findDuplicates(state.focusId, state.dup.minSize);
    state.dup.job = job;
    // The search can finish before its job id arrives here.
    if (state.lastDupDone?.job === job) onDupDone(state.lastDupDone);
  } catch (e) {
    state.dup.running = false;
    toast(errText(e), 'err');
    refreshPanel();
  }
}

function updateDupProgress() {
  const p = state.dup.progress;
  const phase = $('#dup-phase');
  const bar = $('#dup-bar');
  if (!phase || !bar) return;
  if (!p) {
    phase.textContent = t('preparing');
    bar.style.width = '4%';
    return;
  }
  const frac = p.phase === 3 && p.bytes_total ? p.bytes_done / p.bytes_total : p.files_total ? p.files_done / p.files_total : 0;
  phase.textContent = `${t(`dup_phase_${p.phase || 1}`)} ${p.files_total ? t('dup_progress', { done: count(p.files_done), total: count(p.files_total) }) : ''}`;
  // Three phases share the bar: sizes, edges, contents.
  const base = [0, 0, 0.15, 0.3][p.phase || 1];
  const span = [0, 0.15, 0.15, 0.7][p.phase || 1];
  bar.style.width = `${Math.max(4, (base + span * Math.min(1, frac)) * 100)}%`;
}

function onDupProgress(p) {
  if (p.job !== state.dup.job || !state.dup.running) return;
  state.dup.progress = p;
  if (state.tab === 'dupes') updateDupProgress();
}

function onDupDone(d) {
  state.lastDupDone = d;
  if (d.job !== state.dup.job && !(d.cancelled && state.dup.running)) return;
  state.dup.running = false;
  state.dup.result = d.cancelled ? null : d;
  if (state.tab === 'dupes' && document.body.dataset.screen === 'result') refreshPanel();
}

// ------------------------------------------------------------------ cleanup

async function renderCleanup(body, token) {
  if (!state.suggest) {
    body.innerHTML = `<div class="empty">${esc(t('preparing'))}</div>`;
    const s = await api.cleanupSuggestions();
    if (token !== state.panelToken) return;
    state.suggest = s;
  }
  const list = state.suggest;
  const intro = `<p class="clean-intro">${esc(t(isWindows() ? 'clean_intro_win' : 'clean_intro'))}</p>`;
  if (!list.length) {
    body.innerHTML = emptyState('broom', '', t('clean_none'));
    return;
  }
  const item = (sg, i) => {
    const key = sg.key === 'trash' && isWindows() ? 'trash_win' : sg.key;
    const vars = { tool: toolName(sg.tool) };
    const folders = sg.folders || sg.key === 'node_modules';
    const countText = sg.command || sg.tool ? '' : ` · ${folders ? (sg.count === 1 ? t('clean_folders_one') : t('clean_folders', { n: count(sg.count) })) : itemsLabel(sg.count)}`;
    const iconName = sg.tool ? 'drive' : sg.command ? 'terminal' : sg.info ? 'trash' : sg.key === 'old_downloads' ? 'download' : folders ? 'layers' : 'broom';
    return `
        <div class="sugg">
          <div class="sugg-icon">${icon(iconName)}</div>
          <div class="sugg-text">
            <b>${esc(t(`s_${key}`, vars))}</b>
            <p>${esc(t(`s_${key}_d`, vars))}</p>
            <span class="sugg-meta"><b>${esc(bytes(sg.size))}</b>${esc(countText)}${sg.reclaimable != null && bytes(sg.reclaimable) !== bytes(sg.size) ? ` · ${esc(t('clean_frees', { size: bytes(sg.reclaimable) }))}` : ''}</span>
          </div>
          ${sg.command ? `<div class="sugg-cmd"><code>${esc(sg.command)}</code></div>` : ''}
          ${sg.tool ? `<div class="sugg-vm">${vmStateHtml(sg.focus, sg.tool)}</div>` : ''}
          <div class="sugg-actions">
            ${sg.command ? `<button class="btn btn-sm" type="button" data-copy-cmd="${i}">${icon('copy')}${esc(t('clean_copy_cmd'))}</button>` : ''}
            ${sg.focus != null ? `<button class="btn btn-sm ghost" type="button" data-show="${i}">${esc(t('clean_show'))}</button>` : ''}
            ${sg.info ? '' : `<button class="btn btn-sm" type="button" data-collect="${i}">${icon('trash')}${esc(t('clean_collect'))}</button>`}
            ${sg.key === 'trash' ? `<button class="btn btn-sm" type="button" data-empty-trash>${icon('trash')}${esc(t(isWindows() ? 'empty_recycle' : 'empty_trash'))}</button>` : ''}
          </div>
        </div>`;
  };
  const general = list.map((sg, i) => (sg.dev ? '' : item(sg, i))).join('');
  const dev = list.map((sg, i) => (sg.dev ? item(sg, i) : '')).join('');
  body.innerHTML =
    intro +
    general +
    (dev ? `<h3 class="clean-group">${esc(t('clean_dev'))}</h3><p class="clean-intro">${esc(t('clean_dev_intro'))}</p>${dev}` : '');
  body.querySelectorAll('[data-copy-cmd]').forEach((b) =>
    b.addEventListener('click', async () => {
      await copyText(list[+b.dataset.copyCmd].command);
      toast(t('clean_cmd_copied'));
    }),
  );
  body.querySelectorAll('[data-show]').forEach((b) =>
    b.addEventListener('click', () => {
      const sg = list[+b.dataset.show];
      navigate(sg.focus, sg.focus === state.focusId ? 'none' : 'pop');
    }),
  );
  body.querySelectorAll('[data-collect]').forEach((b) => b.addEventListener('click', () => addManyToCollector(list[+b.dataset.collect].ids)));
  body.querySelector('[data-empty-trash]')?.addEventListener('click', confirmEmptyTrash);
  bindVm(body);
}

// ------------------------------------------------------------------ disk images of container tools

/**
 * Asks the backend which disk images of container tools the scan holds, and
 * what their tools report is inside. The backend only asks a tool that is
 * already running, and reuses an answer for a minute unless `force`.
 */
async function loadVm(force = false) {
  const result = state.result;
  if (!result) return;
  let images;
  try {
    images = await api.vmImages();
  } catch {
    return;
  }
  if (state.result !== result) return;
  if (state.vm.result !== result) state.vm = { result, images: [], bd: new Map(), acting: false };
  state.vm.images = images;
  let changed = false;
  for (const img of images) {
    try {
      const bd = await api.vmBreakdown(img.id, force);
      if (state.result !== result) return;
      const old = state.vm.bd.get(img.id);
      if (!old || old.measured_ms !== bd.measured_ms) changed = true;
      state.vm.bd.set(img.id, bd);
    } catch {
      // The image stays one block.
    }
  }
  if (changed && document.body.dataset.screen === 'result' && chart) {
    state.suggest = null;
    await refreshView();
  }
}

/** Why the app shows no breakdown for an image ('' when it does). */
function vmStatusText(status, tool) {
  const vars = { tool: toolName(tool) };
  if (status === 'not_installed') return t('vm_not_installed', vars);
  if (status === 'stopped') return t('vm_stopped', vars);
  if (status === 'unavailable') return t('vm_unavailable', vars);
  return '';
}

/** Second line of an image's row in a folder list. */
function vmRowSub(node) {
  const { status, tool } = node.part;
  return t(`vm_row_${status}`, { tool: toolName(tool) });
}

const PART_ICONS = { image: 'drive', volumes: 'drive', volume: 'drive', volumes_other: 'drive', machines: 'terminal', machine: 'terminal', system: 'lock' };
const partIcon = (node) => PART_ICONS[node.part?.key] || 'layers';

/** In use or not, the tool's own details, and the size the tool reported. */
function partSub(node) {
  const p = node.part || {};
  const machine = p.key === 'machine';
  const use = p.in_use === true ? t(machine ? 'vm_machine_running' : 'vm_in_use') : p.in_use === false ? t(machine ? 'vm_machine_stopped' : 'vm_unused') : '';
  const group = PART_LABELS.has(p.key) && !['system', 'shared_layers', 'volumes_other', 'cache_other'].includes(p.key);
  const kids = group && node.items > 0 ? t(node.items === 1 ? 'vm_n_one' : 'vm_n', { n: count(node.items) }) : '';
  const detail = machine ? '' : p.detail;
  const reported = p.reported != null ? t('vm_reported', { size: bytes(p.reported) }) : '';
  return [kids, use, detail, reported].filter(Boolean).join(' · ');
}

function vmTooltipHint(node) {
  const p = node.part || {};
  const tool = toolName(state.view?.root?.part?.tool || p.tool);
  const line = (text, ic = 'info') => `<div class="tt-hint">${icon(ic)} ${esc(text)}</div>`;
  if (isVmImage(node)) return p.status === 'ok' ? line(t('vm_open_hint', { tool: toolName(p.tool) })) : line(vmStatusText(p.status, p.tool), 'warn');
  if (p.key === 'system') return line(t('vm_system_hint', { tool }));
  if (p.key === 'shared_layers') return line(t('vm_shared_layers_hint'));
  if (p.key === 'machine') return line(t('vm_machine_hint'), 'lock');
  return '';
}

/** Status of an image and the cleanups its tool offers, with Run buttons. */
function vmStateHtml(imageId, tool) {
  const bd = state.vm.result === state.result ? state.vm.bd.get(imageId) : null;
  const refresh = (label) => `<button class="btn btn-sm ghost" type="button" data-vm-refresh="${imageId}">${icon('refresh')}${esc(label)}</button>`;
  if (!bd) return `<p class="vm-status">${esc(t('vm_checking', { tool: toolName(tool) }))}</p>`;
  if (bd.status !== 'ok') {
    const err = bd.status === 'unavailable' && bd.error ? ` (${bd.error})` : '';
    return `<p class="vm-status warn">${icon('warn')} ${esc(vmStatusText(bd.status, bd.tool) + err)}</p><div class="vm-actions">${refresh(t('vm_check'))}</div>`;
  }
  const when = shortDate(bd.measured_ms, true);
  let html = `<div class="vm-measured"><span>${esc(t('vm_measured', { tool: toolName(bd.tool), when }))}</span>${refresh(t('vm_refresh'))}</div>`;
  if (!bd.offers.length) return `${html}<p class="vm-status">${esc(t('vm_nothing'))}</p>`;
  html += bd.offers
    .map(
      (o) => `
      <div class="vm-offer">
        <div class="vm-offer-text">
          <b>${esc(t(`vm_a_${o.action}`))}</b>
          <span>${esc(t(o.count === 1 ? 'vm_n_one' : 'vm_n', { n: count(o.count) }))} · ${esc(t('vm_frees', { size: bytes(o.frees) }))}</span>
          <code>${esc(o.command)}</code>
        </div>
        <button class="btn btn-sm" type="button" data-vm-run="${imageId}" data-action="${esc(o.action)}"${state.vm.acting ? ' disabled' : ''}>${icon('broom')}${esc(t('vm_run'))}</button>
      </div>`,
    )
    .join('');
  return html;
}

/** The list of an open disk image: its status, cleanups, and parts. */
function renderVmPanel(body, id, items, total) {
  const root = state.view.root;
  const scaled = items.some((g) => g.part?.reported != null);
  let html = `<div class="vm-head">${vmStateHtml(id, root.part.tool)}${scaled ? `<p class="vm-status">${icon('info')} ${esc(t('vm_scaled', { tool: toolName(root.part.tool) }))}</p>` : ''}</div>`;
  html += items
    .map((g) => {
      const own = rowHtml(g, { total, sub: partSub(g) });
      const kids = (g.children || []).map((c) => partRowHtml(c, total)).join('');
      return `<div class="vm-group">${own}${kids}</div>`;
    })
    .join('');
  body.innerHTML = html;
  bindVm(body);
}

/** A row for something inside a disk image (a volume, an image, a machine). */
function partRowHtml(item, total) {
  const cmd = item.part?.command;
  let row = rowHtml(item, { total, sub: item.kind === 'group' ? null : partSub(item) }).replace('class="row', 'class="row nested');
  if (cmd) row = row.replace('class="row nested', 'class="row nested has-cmd').replace('<div class="meta">', `<button class="btn btn-sm ghost vm-copy" type="button" data-copy-text="${esc(cmd)}" title="${esc(t('vm_machine_hint'))}">${icon('copy')}<code>${esc(cmd)}</code></button><div class="meta">`);
  return row;
}

function bindVm(root) {
  root.querySelectorAll('[data-vm-run]').forEach((b) => b.addEventListener('click', () => confirmVmAction(+b.dataset.vmRun, b.dataset.action)));
  root.querySelectorAll('[data-vm-refresh]').forEach((b) =>
    b.addEventListener('click', async () => {
      b.disabled = true;
      const id = +b.dataset.vmRefresh;
      try {
        state.vm.bd.set(id, await api.vmBreakdown(id, true));
      } catch (e) {
        toast(errText(e), 'err');
      }
      state.suggest = null;
      await refreshView();
    }),
  );
  root.querySelectorAll('[data-copy-text]').forEach((b) =>
    b.addEventListener('click', async (e) => {
      e.stopPropagation();
      await copyText(b.dataset.copyText);
      toast(t('clean_cmd_copied'));
    }),
  );
}

/**
 * Asks before running a cleanup inside a disk image (like emptying the
 * Trash: what goes and how much), then runs it and shows what it freed.
 */
function confirmVmAction(imageId, action) {
  const bd = state.vm.bd.get(imageId);
  const offer = bd?.offers.find((o) => o.action === action);
  if (!offer || state.vm.acting) return;
  const tool = toolName(bd.tool);
  const vars = { n: count(offer.count), size: bytes(offer.frees), tool };
  const more = offer.count - offer.names.length;
  const names = offer.names.length
    ? `<ul class="vm-names">${offer.names.map((n) => `<li>${esc(n)}</li>`).join('')}${more > 0 ? `<li class="more">${esc(t('vm_more', { n: count(more) }))}</li>` : ''}</ul>`
    : '';
  const root = $('#modal-root');
  root.innerHTML = `
    <div class="modal-overlay">
      <div class="modal vm-modal" role="dialog" aria-modal="true" aria-labelledby="vm-h">
        <div class="modal-icon">${icon('broom')}</div>
        <h3 id="vm-h">${esc(t(`vm_confirm_${action}${offer.count === 1 ? '_one' : ''}`, vars))}</h3>
        <p>${esc(t('vm_confirm_where', vars))}</p>
        ${names}
        <div class="sugg-cmd"><code>${esc(offer.command)}</code></div>
        ${action === 'volume_prune' ? `<p class="modal-note">${icon('warn')} ${esc(t('vm_confirm_volumes_note'))}</p>` : ''}
        <div class="modal-actions">
          <button class="btn" id="m-cancel" type="button">${esc(t('cancel'))}</button>
          <button class="btn danger" id="m-ok" type="button">${icon('broom')}<span>${esc(t('vm_run_now'))}</span></button>
        </div>
      </div>
    </div>`;
  const modal = root.querySelector('.modal');
  let busy = false;
  const close = () => {
    if (root.contains(modal)) root.innerHTML = '';
  };
  $('#m-cancel').addEventListener('click', close);
  root.querySelector('.modal-overlay').addEventListener('click', (e) => e.target === e.currentTarget && !busy && close());
  $('#m-cancel').focus();
  const ok = $('#m-ok');
  ok.addEventListener('click', async () => {
    busy = true;
    state.vm.acting = true;
    ok.disabled = true;
    $('#m-cancel').disabled = true;
    ok.lastChild.textContent = t('vm_running_now');
    try {
      const report = await api.vmAction(imageId, action);
      state.vm.bd.set(imageId, report.breakdown);
      close();
      toast(report.reclaimed != null ? t('vm_done', { size: bytes(report.reclaimed), tool }) : t('vm_done_unknown', { tool }));
    } catch (e) {
      close();
      const err = errText(e);
      toast(err === 'not_running' ? t('vm_failed_not_running', { tool }) : err === 'not_installed' ? t('vm_not_installed', { tool }) : t('vm_failed', { error: err }), 'err');
    } finally {
      state.vm.acting = false;
    }
    state.suggest = null;
    await refreshView();
  });
}

// ------------------------------------------------------------------ export

async function exportCsv() {
  if (!state.view) return;
  const day = new Date().toISOString().slice(0, 10);
  const name = `2DriveScan ${displayName(state.view.root).replace(/[\\/:*?"<>|]+/g, '-')} ${day}.csv`;
  try {
    const saved = await api.exportCsv(state.focusId, name);
    if (saved) toast(t('export_done', { name: saved.split(/[\\/]/).pop() }));
  } catch (e) {
    toast(errText(e), 'err');
  }
}

function typesHtml(tt) {
  const entries = CATEGORIES.map((c, i) => ({ key: c, size: tt.cats[i], color: css(CATEGORY_COLORS[i]), label: t(`cat_${c}`) }));
  if (tt.hidden > 0) entries.push({ key: 'hidden', size: tt.hidden, color: css(HIDDEN_COLOR), label: t('cat_hidden') });
  const shown = entries.filter((e) => e.size > 0).sort((a, b) => b.size - a.size);
  if (!shown.length) return `<div class="empty">${esc(t('empty_folder'))}</div>`;
  const total = shown.reduce((s, e) => s + e.size, 0) || 1;
  const bar = shown.map((e) => `<div style="flex-grow:${e.size};background:${e.color}" title="${esc(e.label)}"></div>`).join('');
  const rows = shown
    .map(
      (e) => `
      <div class="row type-row clickable">
        <div class="bar" style="--pct:${e.size / total};background:${e.color}"></div>
        <div class="glyph" style="background:${e.color}"></div>
        <div class="label"><div class="name">${esc(e.label)}</div></div>
        <div class="meta"><div class="size">${esc(bytes(e.size))}</div><div class="pct">${esc(percent(e.size, total))}</div></div>
      </div>`,
    )
    .join('');
  // Category totals split blocks shared by clones fairly, so they add up
  // to the folder; scans that did not map clones' blocks count them in
  // full, and the note gives the total with clones counted once.
  const note = tt.fair
    ? tt.allocated > tt.total ? `<div class="types-note">${icon('copy')} ${esc(t('types_fair', { allocated: bytes(tt.allocated) }))}</div>` : ''
    : tt.overlap > 0
      ? `<div class="types-note">${icon('copy')} ${esc(t('types_overlap', { size: `${tt.overlap_estimated ? '~' : ''}${bytes(tt.overlap)}`, total: bytes(Math.max(0, tt.total - tt.overlap)) }))}</div>`
      : '';
  return `<div class="types-bar">${bar}</div>${rows}${note}`;
}

function markRow(id) {
  document.querySelectorAll('#p-body .row.hl').forEach((r) => r.classList.remove('hl'));
  if (id == null || id < 0) return;
  document.querySelector(`#p-body .row[data-id="${id}"]`)?.classList.add('hl');
}

function highlightRow(id, scroll) {
  markRow(id);
  chart.setHighlight(id);
  if (scroll) document.querySelector(`#p-body .row[data-id="${id}"]`)?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
}

function setupRowEvents(body) {
  let down = null;
  const rowItem = (el) => {
    const row = el.closest('.row[data-id]');
    if (!row) return null;
    return state.rows.get(+row.dataset.id) || null;
  };
  body.addEventListener('pointerover', (e) => {
    const item = rowItem(e.target);
    chart?.setHighlight(item ? item.id : null);
  });
  body.addEventListener('pointerleave', () => chart?.setHighlight(null));
  body.addEventListener('pointerdown', (e) => {
    if (e.button !== 0) return;
    const item = rowItem(e.target);
    if (item) down = { x: e.clientX, y: e.clientY, item };
  });
  body.addEventListener('pointermove', (e) => {
    if (!down) return;
    if (Math.hypot(e.clientX - down.x, e.clientY - down.y) > 6) {
      const item = down.item;
      down = null;
      beginDrag(item, e);
    }
  });
  body.addEventListener('pointerup', () => (down = null));
  body.addEventListener('click', (e) => {
    const item = rowItem(e.target);
    if (!item) return;
    if (opensSpaceDialog(item)) openSpaceDialog();
    else if (item.kind === 'dir' || isVmImage(item)) {
      clearSearch(false);
      navigate(item.id, 'in', item.id);
    } else highlightRow(item.id, false);
  });
  body.addEventListener('dblclick', (e) => {
    const item = rowItem(e.target);
    if (item && item.kind !== 'dir') api.revealNode(item.id).catch((err) => toast(errText(err), 'err'));
  });
  body.addEventListener('contextmenu', (e) => {
    const item = rowItem(e.target);
    if (!item) return;
    e.preventDefault();
    showMenu(item, e);
  });
}

// ------------------------------------------------------------------ tooltip

function showTooltip(node, e) {
  const tip = $('#tooltip');
  const focus = state.view.root;
  let hint = '';
  if (node.kind === 'hidden') {
    hint = `<div class="tt-hint">${esc(hiddenHint(node))}</div>`;
    if (opensSpaceDialog(node)) {
      const snaps = hiddenSnapshots();
      if (snaps.length) hint += `<div class="tt-hint">${esc(t('hidden_has_snapshots', { n: count(snaps.length) }))}</div>`;
      hint += `<div class="tt-hint">${icon('info')} ${esc(t('hidden_click'))}</div>`;
    }
  }
  else if (node.locked) hint = `<div class="tt-hint">${icon('lock')} ${esc(t('locked_hint'))}</div>`;
  else if (node.kind === 'part' || isVmImage(node)) hint = vmTooltipHint(node);
  const clones = node.kind === 'hidden' || node.kind === 'group' || node.kind === 'part' ? '' : cloneNote(node);
  if (clones) hint += `<div class="tt-hint">${icon('copy')} ${esc(clones)}</div>`;
  const sub = node.kind === 'group' ? t('smaller_items', { n: count(node.items) }) : node.kind === 'dir' ? itemsLabel(node.items) : node.kind === 'part' ? partSub(node) : '';
  const change =
    node.delta != null && state.compare
      ? `<div class="tt-change ${changeClass(node)}">${esc(
          node.new
            ? t('change_new')
            : node.delta
              ? `${signedBytes(node.delta)} ${t('changes_since', { when: shortDate(state.compare.previous_ms) })}`
              : t('unchanged_since', { when: shortDate(state.compare.previous_ms) }),
        )}</div>`
      : '';
  tip.innerHTML = `
    <div class="tt-name"><span class="tt-dot" style="background:${colorFor(node)}"></span>${esc(node.kind === 'group' ? t('smaller_items', { n: count(node.items) }) : displayName(node))}</div>
    <div class="tt-size">${esc(bytes(node.size))}</div>
    <div class="tt-sub">${esc([t('of_parent', { pct: percent(node.size, focus.size), parent: displayName(focus) }), node.kind === 'group' ? '' : sub].filter(Boolean).join(' · '))}</div>
    ${change}${hint}`;
  tip.hidden = false;
  const pad = 16;
  const r = tip.getBoundingClientRect();
  let x = e.clientX + pad;
  let y = e.clientY + pad;
  if (x + r.width > innerWidth - 8) x = e.clientX - r.width - pad;
  if (y + r.height > innerHeight - 8) y = e.clientY - r.height - pad;
  tip.style.left = `${Math.max(8, x)}px`;
  tip.style.top = `${Math.max(8, y)}px`;
}

function hideTooltip() {
  const tip = $('#tooltip');
  if (tip) tip.hidden = true;
}

// ------------------------------------------------------------------ context menu

function showMenu(item, e) {
  hideTooltip();
  const menu = $('#ctxmenu');
  if (item.id < 0 || item.kind === 'hidden') {
    hideMenu();
    return;
  }
  const isRoot = item.id === state.rootId;
  const inCollector = state.collector.has(item.id);
  const entries = [];
  if (item.kind === 'dir' && item.id !== state.focusId) entries.push(['zoom', 'zoom', t('zoom_in')]);
  entries.push(['open', 'external', t('open')]);
  entries.push(['reveal', 'eye', revealLabel()]);
  entries.push(['copy', 'copy', t('copy_path')]);
  if (!isRoot) {
    entries.push(null);
    if (item.locked) entries.push(['locked', 'lock', t('locked_item'), true]);
    else entries.push(inCollector ? ['uncollect', 'x', t('remove_from_collector')] : ['collect', 'trash', t('add_to_collector')]);
    if (item.kind === 'dir') entries.push(['exclude', 'ban', t('exclude')]);
  }
  menu.innerHTML =
    `<div class="ctx-title">${esc(displayName(item))} · ${esc(bytes(item.size))}</div>` +
    entries.map((en) => (en ? `<button type="button" data-act="${en[0]}"${en[3] ? ' disabled' : ''}>${icon(en[1])}<span>${esc(en[2])}</span></button>` : '<hr/>')).join('');
  menu.hidden = false;
  const r = menu.getBoundingClientRect();
  let x = e.clientX;
  let y = e.clientY;
  if (x + r.width > innerWidth - 8) x = innerWidth - r.width - 8;
  if (y + r.height > innerHeight - 8) y = innerHeight - r.height - 8;
  menu.style.left = `${x}px`;
  menu.style.top = `${y}px`;
  menu.onclick = async (ev) => {
    const b = ev.target.closest('button[data-act]');
    if (!b) return;
    hideMenu();
    try {
      switch (b.dataset.act) {
        case 'zoom':
          navigate(item.id, 'in', item.id);
          break;
        case 'open':
          await api.openNode(item.id);
          break;
        case 'reveal':
          await api.revealNode(item.id);
          break;
        case 'copy':
          await copyText(await api.nodePath(item.id));
          toast(t('copied'));
          break;
        case 'collect':
          addToCollector(item);
          break;
        case 'uncollect':
          removeFromCollector(item.id);
          break;
        case 'exclude': {
          const path = await api.nodePath(item.id);
          const list = getList('excluded');
          if (!list.includes(path)) setList('excluded', [...list, path].sort());
          toast(t('excluded_toast'));
          break;
        }
      }
    } catch (err) {
      toast(errText(err), 'err');
    }
  };
}

function hideMenu() {
  const m = $('#ctxmenu');
  if (m) m.hidden = true;
}

// ------------------------------------------------------------------ drag & drop

function beginDrag(item, e) {
  if (item.id < 0 || item.kind === 'hidden' || item.id === state.rootId) return;
  if (item.locked) {
    toast(t('locked_toast', { name: displayName(item) }));
    return;
  }
  hideTooltip();
  const ghost = $('#drag-ghost');
  const collector = $('#collector');
  ghost.innerHTML = `<span class="dot" style="background:${colorFor(item)}"></span>${esc(displayName(item))}<span class="gsize">${esc(bytes(item.size))}</span>`;
  ghost.hidden = false;
  collector.classList.add('drop-ready');
  const move = (ev) => {
    ghost.style.left = `${ev.clientX}px`;
    ghost.style.top = `${ev.clientY}px`;
    const r = collector.getBoundingClientRect();
    const over = ev.clientX >= r.left && ev.clientX <= r.right && ev.clientY >= r.top - 12 && ev.clientY <= r.bottom;
    collector.classList.toggle('drop-hover', over);
  };
  const up = (ev) => {
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    window.removeEventListener('blur', cancel);
    ghost.hidden = true;
    const over = collector.classList.contains('drop-hover');
    collector.classList.remove('drop-ready', 'drop-hover');
    chart?.cancelDrag();
    if (over && ev) addToCollector(item);
  };
  const cancel = () => up(null);
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
  window.addEventListener('blur', cancel);
  move(e);
}

// ------------------------------------------------------------------ collector

async function addToCollector(item) {
  if (item.id < 0 || item.kind === 'hidden' || item.id === state.rootId) return;
  if (item.locked) {
    toast(t('locked_toast', { name: displayName(item) }));
    return;
  }
  if (state.collector.has(item.id)) {
    toast(t('already_collected'));
    return;
  }
  state.collector.set(item.id, { id: item.id, name: item.name, size: item.size, kind: item.kind, cat: item.cat, covered: false });
  await resolveCollector();
}

/** Adds many items (a suggestion, extra copies) to the Collector at once. */
async function addManyToCollector(ids) {
  const fresh = ids.filter((id) => id >= 0 && id !== state.rootId && !state.collector.has(id));
  for (const id of fresh) state.collector.set(id, { id, name: '', size: 0, kind: 'file', cat: 7, covered: false });
  await resolveCollector();
  const added = fresh.filter((id) => state.collector.has(id)).length;
  if (added) toast(t('collected_many', { n: count(added) }));
}

function removeFromCollector(id) {
  state.collector.delete(id);
  resolveCollector();
}

async function resolveCollector() {
  const ids = [...state.collector.keys()];
  state.collectorFrees = null;
  if (ids.length) {
    try {
      const resolved = await api.resolveItems(ids);
      const next = new Map();
      // Protected folders never enter the Collector, however they were added.
      const locked = resolved.filter((r) => r.locked);
      for (const r of resolved) if (!r.locked) next.set(r.id, r);
      state.collector = next;
      // Clones that share blocks only with each other free them together.
      const live = resolved.filter((r) => !r.locked && !r.covered);
      if (live.length > 1) state.collectorFrees = await api.freesTogether(live.map((r) => r.id));
      if (locked.length === 1) toast(t('locked_toast', { name: locked[0].name }));
      else if (locked.length > 1) toast(t('locked_many', { n: count(locked.length) }));
    } catch {
      /* keep the optimistic state */
    }
  }
  renderCollector();
  document.querySelectorAll('#p-body .row[data-id]').forEach((r) => r.classList.toggle('collected', state.collector.has(+r.dataset.id)));
}

function collectorTotal() {
  let total = 0;
  for (const it of state.collector.values()) if (!it.covered) total += it.size;
  return total;
}

/** What moving the Collector to the Trash frees: less than its size for clones. */
function collectorFrees() {
  if (state.collectorFrees != null) return state.collectorFrees;
  let frees = 0;
  for (const it of state.collector.values()) if (!it.covered) frees += it.reclaimable ?? it.size;
  return frees;
}

function renderCollector() {
  const el = $('#collector');
  if (!el) return;
  const items = [...state.collector.values()];
  if (!items.length) {
    el.innerHTML = `
      <div class="collector-icon">${icon('inbox')}</div>
      <div class="collector-hint">${esc(t('collector_hint'))}</div>`;
    return;
  }
  const total = collectorTotal();
  const frees = collectorFrees();
  const live = items.filter((i) => !i.covered).length;
  const SHOWN = 120;
  el.innerHTML = `
    <div class="collector-icon">${icon('trash')}<span class="badge">${live}</span></div>
    <div class="collector-items">
      ${items
        .slice(0, SHOWN)
        .map(
          (it) => `
        <div class="citem${it.covered ? ' covered' : ''}" title="${esc(it.path || it.name)}">
          <span class="dot" style="background:${colorFor(it)}"></span>
          <span class="cname">${esc(it.name)}</span>
          <span class="csize">${esc(bytes(it.size))}</span>
          <button type="button" data-remove="${it.id}">${icon('x')}</button>
        </div>`,
        )
        .join('')}
      ${items.length > SHOWN ? `<div class="citem more">${esc(t('collector_more', { n: count(items.length - SHOWN) }))}</div>` : ''}
    </div>
    <div class="collector-actions">
      <div class="collector-total"${frees < total ? ` title="${esc(t('collector_frees', { size: bytes(frees) }))}"` : ''}><b>${esc(bytes(frees < total ? frees : total))}</b><span>${esc(t('collector_total', { n: live, size: '' }).replace(/ · $/, ''))}</span></div>
      <button class="btn ghost" id="c-clear" type="button">${esc(t('clear'))}</button>
      <button class="btn danger" id="c-trash" type="button">${icon('trash')}${esc(t(isWindows() ? 'move_to_recycle' : 'move_to_trash'))}</button>
    </div>`;
  el.querySelectorAll('[data-remove]').forEach((b) => b.addEventListener('click', () => removeFromCollector(+b.dataset.remove)));
  $('#c-clear').addEventListener('click', () => {
    state.collector.clear();
    resolveCollector();
  });
  $('#c-trash').addEventListener('click', confirmTrash);
}

function confirmTrash() {
  const items = [...state.collector.values()].filter((i) => !i.covered);
  if (!items.length) return;
  const recycle = isWindows();
  const total = collectorTotal();
  const frees = collectorFrees();
  const title =
    items.length === 1
      ? t(recycle ? 'confirm_title_recycle_one' : 'confirm_title_one', { name: items[0].name })
      : t(recycle ? 'confirm_title_recycle' : 'confirm_title', { n: count(items.length) });
  const shown = items.slice(0, 50);
  const root = $('#modal-root');
  root.innerHTML = `
    <div class="modal-overlay">
      <div class="modal" role="dialog" aria-modal="true">
        <div class="modal-icon">${icon('trash')}</div>
        <h3>${esc(title)}</h3>
        <p>${esc(t(recycle ? 'confirm_body_recycle' : 'confirm_body', { size: bytes(frees) }))}</p>
        ${frees < total ? `<p class="modal-note">${icon('copy')} ${esc(t('confirm_clones', { size: bytes(total), shared: bytes(total - frees) }))}</p>` : ''}
        <div class="modal-list">
          ${shown.map((i) => `<div class="mrow"><span class="mpath" title="${esc(i.path)}">&lrm;${esc(i.path || i.name)}</span><b>${esc(bytes(i.size))}</b></div>`).join('')}
          ${items.length > shown.length ? `<div class="mrow"><span>${esc(t('and_more', { n: items.length - shown.length }))}</span><span></span></div>` : ''}
        </div>
        <div class="modal-actions">
          <button class="btn" id="m-cancel" type="button">${esc(t('cancel'))}</button>
          <button class="btn danger" id="m-ok" type="button">${icon('trash')}${esc(t(recycle ? 'move_to_recycle' : 'move_to_trash').replace('…', ''))}</button>
        </div>
      </div>
    </div>`;
  const close = () => (root.innerHTML = '');
  $('#m-cancel').addEventListener('click', close);
  root.querySelector('.modal-overlay').addEventListener('click', (e) => e.target === e.currentTarget && close());
  $('#m-ok').addEventListener('click', async () => {
    $('#m-ok').disabled = true;
    $('#m-cancel').disabled = true;
    try {
      const report = await api.trashNodes(items.map((i) => i.id));
      close();
      if (report.failed.length && report.removed.length) {
        toast(t('trash_partial', { ok: report.removed.length, failed: report.failed.length }), 'err');
      } else if (report.failed.length) {
        toast(t('trash_failed', { name: report.failed[0].name, error: report.failed[0].error }), 'err');
      } else {
        // Nothing is freed until the Trash is emptied: offer to do that.
        toast(t(recycle ? 'trash_done_recycle' : 'trash_done', { size: bytes(report.freed) }), 'ok', {
          label: t(recycle ? 'empty_recycle' : 'empty_trash').replace('…', ''),
          run: confirmEmptyTrash,
        });
      }
      await afterRemoval(report.removed, report.stats);
    } catch (e) {
      close();
      toast(errText(e), 'err');
    }
  });
  $('#m-ok').focus();
}

/** Updates the screen after items were deleted from disk (or trashed). */
async function afterRemoval(removed, stats) {
  for (const id of removed) state.collector.delete(id);
  if (stats) state.result.stats = stats;
  await resolveCollector();
  state.suggest = null;
  if (state.dup.result) {
    const gone = new Set(removed);
    const groups = state.dup.result.groups
      .map((g) => ({ ...g, files: g.files.filter((f) => !gone.has(f.id)) }))
      .filter((g) => g.files.length > 1)
      .map((g) => ({ ...g, wasted: g.size * (g.files.length - 1) }));
    state.dup.result = { ...state.dup.result, groups, total_groups: groups.length, wasted: groups.reduce((a, g) => a + g.wasted, 0) };
  }
  renderStatus();
  renderUsage();
  navigate(state.focusId, 'pop');
}

// ------------------------------------------------------------------ empty the Trash

const AUTOMATION_URL = 'x-apple.systempreferences:com.apple.preference.security?Privacy_Automation';

/**
 * Asks before emptying the Trash: the only action that deletes files for
 * good. The size shown is measured on disk when the dialog opens.
 */
async function confirmEmptyTrash() {
  const recycle = isWindows();
  const root = $('#modal-root');
  root.innerHTML = `
    <div class="modal-overlay">
      <div class="modal" role="dialog" aria-modal="true" aria-labelledby="empty-h">
        <div class="modal-icon">${icon('trash')}</div>
        <h3 id="empty-h">${esc(t(recycle ? 'empty_measuring_recycle' : 'empty_measuring'))}</h3>
        <p>${esc(t('empty_body'))}</p>
        ${isMac() ? `<p class="modal-note">${icon('info')} ${esc(t('empty_note_mac'))}</p>` : ''}
        <div class="modal-actions">
          <button class="btn" id="m-cancel" type="button">${esc(t('cancel'))}</button>
          <button class="btn danger" id="m-ok" type="button" disabled>${icon('trash')}${esc(t(recycle ? 'empty_recycle' : 'empty_trash').replace('…', ''))}</button>
        </div>
      </div>
    </div>`;
  const modal = root.querySelector('.modal');
  let busy = false;
  const close = () => {
    if (root.contains(modal)) root.innerHTML = '';
  };
  $('#m-cancel').addEventListener('click', close);
  root.querySelector('.modal-overlay').addEventListener('click', (e) => e.target === e.currentTarget && !busy && close());
  $('#m-cancel').focus();

  let usage = null;
  try {
    usage = await api.trashUsage();
  } catch {
    // Unknown: the dialog asks without the size.
  }
  if (!root.contains(modal)) return;
  if (usage && usage.items === 0) {
    close();
    toast(t(recycle ? 'empty_already_recycle' : 'empty_already'));
    return;
  }
  const title = !usage
    ? t(recycle ? 'empty_title_unknown_recycle' : 'empty_title_unknown')
    : t(`empty_title${usage.items === 1 ? '_one' : ''}${recycle ? '_recycle' : ''}`, { n: count(usage.items), size: bytes(usage.bytes) });
  $('#empty-h').textContent = title;
  const ok = $('#m-ok');
  ok.disabled = false;
  ok.focus();
  ok.addEventListener('click', async () => {
    busy = true;
    ok.disabled = true;
    $('#m-cancel').disabled = true;
    ok.lastChild.textContent = t(recycle ? 'emptying_recycle' : 'emptying');
    try {
      const report = await api.emptyTrash();
      close();
      if (report.volume && state.result?.volume) state.result.volume = report.volume;
      if (report.left > 0) toast(t(recycle ? 'empty_partial_recycle' : 'empty_partial', { size: bytes(report.freed), n: count(report.left) }), 'err');
      else toast(t(recycle ? 'empty_done_recycle' : 'empty_done', { size: bytes(report.freed) }));
      if (state.result) await afterRemoval(report.removed, report.stats);
    } catch (e) {
      close();
      if (errText(e) === 'automation_denied') {
        toast(t('empty_automation'), 'err', { label: t('fda_open'), run: () => api.openExternal(AUTOMATION_URL).catch((err) => toast(errText(err), 'err')) });
      } else {
        toast(t(recycle ? 'empty_failed_recycle' : 'empty_failed', { error: errText(e) }), 'err');
      }
    }
  });
}

// ------------------------------------------------------------------ updates

const CHANGELOG_URL = URLS.changelog;
const DOWNLOAD_URL = URLS.download;
const update = {
  info: null,
  checked: false,
  checking: false,
  checkError: null,
  installing: false,
  error: null,
  progress: null,
  dismissed: false,
};

/** Returns true when an update was found, false when none, undefined on error. */
async function checkForUpdate(manual = false) {
  if (isPreview || update.installing || update.checking) return false;
  update.checking = true;
  update.checkError = null;
  refreshSettings();
  try {
    update.info = await api.checkUpdate();
    update.checked = true;
    update.error = null;
    if (manual) update.dismissed = false;
    setPref('updateChecked', Date.now());
  } catch (e) {
    update.checkError = errText(e);
    if (manual && !settingsOpen()) toast(t('upd_check_failed', { error: update.checkError }), 'err');
    return undefined;
  } finally {
    update.checking = false;
    renderUpdateBanner();
    refreshSettings();
  }
  return !!update.info;
}

function onUpdateProgress(p) {
  update.progress = p;
  renderUpdateBanner();
  settingsProgress(p);
}

function updateBadge() {
  const b = $('#btn-settings');
  if (b) b.classList.toggle('has-badge', !!update.info && !update.installing);
}

function renderUpdateBanner() {
  updateBadge();
  const el = $('#update-banner');
  if (!el) return;
  if (!update.info || (update.dismissed && !update.installing && !update.error)) {
    el.hidden = true;
    return;
  }
  el.hidden = false;
  if (update.error) {
    el.innerHTML = `
      <div class="ub-icon warn">${icon('warn')}</div>
      <div class="ub-text" title="${esc(update.error)}">${esc(t('update_failed', { error: update.error }))}</div>
      <button class="btn btn-sm" type="button" data-act="retry">${esc(t('update_install'))}</button>
      <button class="btn btn-sm primary" type="button" data-act="download">${esc(t('update_download_manually'))}</button>
      <button class="icon-btn" type="button" data-act="later" title="${esc(t('update_later'))}">${icon('x')}</button>`;
    el.onclick = (e) => {
      const act = e.target.closest('[data-act]')?.dataset.act;
      if (act === 'download') api.openExternal(DOWNLOAD_URL).catch(() => {});
      if (act === 'retry') installUpdate();
      if (act === 'later') {
        update.error = null;
        update.dismissed = true;
        renderUpdateBanner();
      }
    };
    return;
  }
  if (update.installing) {
    const p = update.progress;
    const pct = p && p.total ? Math.round((p.downloaded / p.total) * 100) : null;
    const done = pct === 100;
    el.innerHTML = `
      <div class="ub-icon">${icon('refresh')}</div>
      <div class="ub-text">${esc(done ? t('update_installing') : t('update_downloading', { pct: pct == null ? '' : `${pct}%` }))}
        <div class="ub-bar"><div style="width:${pct ?? 8}%"></div></div>
      </div>`;
    el.onclick = null;
    return;
  }
  el.innerHTML = `
    <div class="ub-icon">${icon('sparkle')}</div>
    <div class="ub-text"><b>${esc(t('update_available', { version: update.info.version }))}</b>
      <button class="ub-link" type="button" data-act="notes">${esc(t('update_whats_new'))}</button></div>
    <button class="btn btn-sm primary" type="button" data-act="install">${esc(t('update_install'))}</button>
    <button class="icon-btn" type="button" data-act="later" title="${esc(t('update_later'))}">${icon('x')}</button>`;
  el.onclick = (e) => {
    const act = e.target.closest('[data-act]')?.dataset.act;
    if (act === 'notes') api.openExternal(`${CHANGELOG_URL}#v${update.info.version}`).catch(() => {});
    if (act === 'later') {
      update.dismissed = true;
      renderUpdateBanner();
    }
    if (act === 'install') installUpdate();
  };
}

async function installUpdate() {
  if (document.body.dataset.screen === 'scan' || update.installing || !update.info) return;
  update.installing = true;
  update.error = null;
  update.progress = null;
  update.dismissed = false;
  renderUpdateBanner();
  refreshSettings();
  try {
    await api.installUpdate(); // Restarts the app when it succeeds.
  } catch (e) {
    update.installing = false;
    update.error = errText(e);
    renderUpdateBanner();
    refreshSettings();
  }
}

// ------------------------------------------------------------------ setup

function setupTitlebar() {
  $('#btn-home').innerHTML = icon('home');
  $('#btn-home').addEventListener('click', showHome);
  $('#btn-up').innerHTML = icon('up');
  $('#btn-up').addEventListener('click', goUp);
  $('#btn-rescan').innerHTML = icon('refresh');
  $('#btn-rescan').addEventListener('click', rescanCurrent);
  $('#btn-theme').addEventListener('click', toggleTheme);
  $('#btn-settings').innerHTML = `${icon('gear')}<i class="badge-dot"></i>`;
  $('#btn-settings').addEventListener('click', () => toggleSettings());
  labelTitlebar();
}

/** Tooltips of the title bar buttons (again after the language changes). */
function labelTitlebar() {
  const label = (sel, text) => {
    $(sel).title = text;
    $(sel).setAttribute('aria-label', text);
  };
  label('#btn-home', t('back_home'));
  label('#btn-up', t('up'));
  label('#btn-rescan', t('rescan_tip'));
  label('#btn-theme', t('toggle_theme'));
  label('#btn-settings', `${t('settings')} (${isMac() ? '⌘' : 'Ctrl+'},)`);
}

/** Rescan reuses unchanged folders; hold Alt/Option for a full rescan. */
function rescanCurrent(e) {
  if (state.result) startScan(state.result.stats.root_path, state.scanLabel, { full: !!(e && e.altKey) });
}

function setupKeyboard() {
  window.addEventListener('keydown', (e) => {
    const inInput = e.target instanceof HTMLInputElement;
    const mod = e.metaKey || e.ctrlKey;
    if (e.key === 'Escape') {
      if (settingsOpen()) {
        closeSettings();
        return;
      }
      if ($('#modal-root').innerHTML) {
        $('#modal-root').innerHTML = '';
        return;
      }
      if (!$('#ctxmenu').hidden) {
        hideMenu();
        return;
      }
      if (document.body.dataset.screen === 'result') goUp();
      return;
    }
    if (mod && e.key === ',') {
      e.preventDefault();
      toggleSettings();
      return;
    }
    // Shortcuts below act on the screen behind an open dialog: not now.
    if ($('#modal-root').innerHTML) return;
    if (mod && e.key.toLowerCase() === 'r') {
      e.preventDefault();
      if (document.body.dataset.screen === 'result') rescanCurrent();
      return;
    }
    if (document.body.dataset.screen !== 'result') return;
    if ((mod && e.key.toLowerCase() === 'f') || (!inInput && e.key === '/')) {
      e.preventDefault();
      $('#search-input')?.focus();
      return;
    }
    if (!inInput && (e.key === 'Backspace' || (e.altKey && e.key === 'ArrowUp'))) {
      e.preventDefault();
      goUp();
    }
  });
}

function setupGlobalDismiss() {
  window.addEventListener('pointerdown', (e) => {
    if (!e.target.closest('#ctxmenu')) hideMenu();
  });
  window.addEventListener('blur', () => {
    hideMenu();
    hideTooltip();
  });
  window.addEventListener('resize', hideMenu);
  // Suppress the browser context menu everywhere except text inputs.
  window.addEventListener('contextmenu', (e) => {
    if (!(e.target instanceof HTMLInputElement)) e.preventDefault();
  });
}

function reportError(message) {
  console.error(message);
  if (document.body) toast(String(message).slice(0, 300), 'err');
}

window.addEventListener('error', (e) => reportError(e.message || e.error));
window.addEventListener('unhandledrejection', (e) => reportError(errText(e.reason)));

const withTimeout = (promise, ms, label) =>
  Promise.race([promise, new Promise((_, reject) => setTimeout(() => reject(new Error(`${label} timed out`)), ms))]);

async function init() {
  applyTheme(loadTheme());
  try {
    state.info = { ...state.info, ...(await withTimeout(api.appInfo(), 4000, 'app_info')) };
  } catch (e) {
    reportError(errText(e));
  }
  // The platform class reserves room for native window controls, which the
  // browser preview (website demo) does not have.
  if (!isPreview) document.body.classList.add(`platform-${state.info.os}`);
  document.documentElement.lang = lang();
  applyUnits();
  applyMotion();
  setupTitlebar();
  initSettings({
    info: () => state.info,
    update,
    scanning: () => document.body.dataset.screen === 'scan',
    timeAgo,
    apply: applyPref,
    checkForUpdate,
    installUpdate,
    toast,
    onScansCleared: () => {
      state.saved.clear();
      if (document.body.dataset.screen === 'home') loadVolumes();
    },
  });
  setupKeyboard();
  setupGlobalDismiss();
  await listen('scan-progress', onProgress);
  await listen('scan-done', onDone);
  await listen('scan-failed', onFailed);
  await listen('update-progress', onUpdateProgress);
  await listen('dup-progress', onDupProgress);
  await listen('dup-done', onDupDone);
  await listen('live-status', onLiveStatus);
  await listen('scan-refreshed', onRefreshed);
  // Keep scans up to date (macOS): tell the backend the setting.
  if (state.info.live_refresh) api.setLiveRefresh(getPref('liveRefresh') === 'on').catch(() => {});
  matchMedia('(prefers-color-scheme: light)').addEventListener?.('change', (ev) => {
    if (getPref('theme') === 'system') applyTheme(ev.matches ? 'light' : 'dark');
  });
  matchMedia('(prefers-reduced-motion: reduce)').addEventListener?.('change', applyMotion);

  if (isPreview) {
    const b = document.createElement('div');
    b.className = 'preview-badge';
    b.textContent = t('preview_mode');
    document.body.appendChild(b);
  }

  // Look for a new version a few seconds after start (can be switched off).
  if (!isPreview && getPref('updateCheck') === 'on') setTimeout(() => checkForUpdate(false), 4000);

  const params = new URLSearchParams(location.search);
  if (params.get('demo') === 'scan') {
    showHome();
    startScan(params.get('path') || '/', params.get('label') || 'Macintosh HD');
  } else {
    showHome();
  }
}

init();

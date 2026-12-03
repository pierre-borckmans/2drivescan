// Thin wrapper around the Tauri IPC. When the UI runs in a normal browser
// (e.g. for design work or the website demo) a mock backend is used instead.

const tauri = window.__TAURI__;
export const isPreview = !tauri;

let mockPromise = null;
function mock() {
  mockPromise ||= import('./mock.js').then((m) => m.createMock());
  return mockPromise;
}

async function invoke(cmd, args = {}) {
  if (tauri) return tauri.core.invoke(cmd, args);
  return (await mock()).invoke(cmd, args);
}

export async function listen(event, cb) {
  if (tauri) return tauri.event.listen(event, (e) => cb(e.payload));
  return (await mock()).listen(event, cb);
}

export const api = {
  appInfo: () => invoke('app_info'),
  listVolumes: () => invoke('list_volumes'),
  pickFolder: () => invoke('pick_folder'),
  savedScans: () => invoke('saved_scans'),
  openSaved: (path) => invoke('open_saved', { path }),
  scanStorage: () => invoke('scan_storage'),
  clearSavedScans: () => invoke('clear_saved_scans'),
  startScan: (path, full = false, exclude = []) => invoke('start_scan', { path, full, exclude }),
  cancelScan: () => invoke('cancel_scan'),
  getView: (id, depth) => invoke('get_view', { id, depth }),
  listChildren: (id, limit) => invoke('list_children', { id, limit }),
  largestFiles: (id, limit, olderThanDays = 0) => invoke('largest_files', { id, limit, olderThanDays: olderThanDays || null }),
  loadComparison: () => invoke('load_comparison'),
  changes: (id, limit) => invoke('changes', { id, limit }),
  findDuplicates: (id, minSize) => invoke('find_duplicates', { id, minSize }),
  cancelDuplicates: () => invoke('cancel_duplicates'),
  cleanupSuggestions: () => invoke('cleanup_suggestions'),
  exportCsv: (id, fileName) => invoke('export_csv', { id, fileName }),
  search: (id, query, limit) => invoke('search', { id, query, limit }),
  typeTotals: (id) => invoke('type_totals', { id }),
  nodePath: (id) => invoke('node_path', { id }),
  resolveItems: (ids) => invoke('resolve_items', { ids }),
  freesTogether: (ids) => invoke('frees_together', { ids }),
  revealNode: (id) => invoke('reveal_node', { id }),
  openNode: (id) => invoke('open_node', { id }),
  openExternal: (url) => invoke('open_external', { url }),
  spaceDetails: (path) => invoke('space_details', { path }),
  trashNodes: (ids) => invoke('trash_nodes', { ids }),
  trashUsage: () => invoke('trash_usage'),
  emptyTrash: () => invoke('empty_trash'),
  checkUpdate: () => invoke('check_update'),
  installUpdate: () => invoke('install_update'),
  setLiveRefresh: (enabled) => invoke('set_live_refresh', { enabled }),
  refreshNow: () => invoke('refresh_now'),
  liveStatus: () => invoke('live_status'),
  vmImages: () => invoke('vm_images'),
  vmBreakdown: (id, force = false) => invoke('vm_breakdown', { id, force }),
  vmAction: (id, action) => invoke('vm_action', { id, action }),
};

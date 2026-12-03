// Mock backend with a deterministic, realistic looking disk. Mirrors the
// behaviour of the Rust commands closely enough for design work and demos.

const CAT = { video: 0, audio: 1, image: 2, document: 3, archive: 4, code: 5, app: 6, other: 7 };
const GB = 1e9;
const MB = 1e6;

function rng(seed) {
  let s = seed >>> 0;
  return () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const FILES = {
  video: [['mov', 'Screen Recording ', 'Interview ', 'Drone footage ', 'Family ', 'Clip '], ['mp4', 'Export ', 'Holiday ', 'Webinar ', 'Render ']],
  audio: [['m4a', 'Voice memo ', 'Podcast ep '], ['mp3', 'Track ', 'Mix '], ['wav', 'Stem ', 'Take ']],
  image: [['heic', 'IMG_'], ['jpg', 'DSC_', 'Photo '], ['png', 'Screenshot ', 'Mockup '], ['psd', 'Design ']],
  document: [['pdf', 'Invoice ', 'Report ', 'Manual ', 'Contract '], ['docx', 'Proposal ', 'Notes '], ['xlsx', 'Budget ', 'Forecast '], ['key', 'Keynote ']],
  archive: [['dmg', 'Installer ', 'Xcode_', 'Setup '], ['zip', 'Archive ', 'Backup ', 'Assets '], ['iso', 'ubuntu-24.04-desktop-amd64 ']],
  code: [['js', 'index', 'bundle'], ['rlib', 'libcore'], ['json', 'package'], ['o', 'module'], ['pack', 'pack-']],
  app: [['dylib', 'libswift'], ['so', 'libnode'], ['bin', 'model'], ['exe', 'setup']],
  other: [['', 'data'], ['cache', 'cache_'], ['db', 'store'], ['log', 'system']],
};

function makeTree(seed = 7) {
  const rand = rng(seed);
  const nodes = [];
  const DAY = 86_400_000;
  const now = Date.now();
  const add = (name, parent, kind, size = 0, cat = CAT.other) => {
    const n = { id: nodes.length, name, parent, kind, size, items: kind === 'dir' ? 0 : 1, cat, children: [], removed: false };
    if (kind !== 'dir') n.mtime = Math.round(now - Math.pow(rand(), 1.7) * 1100 * DAY);
    nodes.push(n);
    if (parent >= 0) nodes[parent].children.push(n.id);
    return n;
  };

  const fileName = (catName) => {
    const groups = FILES[catName];
    const g = groups[Math.floor(rand() * groups.length)];
    const prefix = g[1 + Math.floor(rand() * (g.length - 1))];
    const num = Math.floor(rand() * 9000 + 100);
    return g[0] ? `${prefix}${num}.${g[0]}` : `${prefix}${num}`;
  };

  // Fills a directory with random files of the given mix until `size` bytes.
  const fill = (dir, size, mix, maxFiles = 40) => {
    const entries = Object.entries(mix);
    const total = entries.reduce((s, [, w]) => s + w, 0);
    let left = size;
    let n = 0;
    while (left > size * 0.02 && n < maxFiles) {
      let r = rand() * total;
      let catName = entries[0][0];
      for (const [k, w] of entries) {
        if ((r -= w) <= 0) {
          catName = k;
          break;
        }
      }
      const s = Math.min(left, Math.max(4096, left * (0.06 + rand() * 0.38)));
      add(fileName(catName), dir.id, 'file', Math.round(s), CAT[catName]);
      left -= s;
      n++;
    }
  };

  // spec: [name, sizeGB, mix | children[]]
  const build = (spec, parent) => {
    const [name, sizeGB, content] = spec;
    const dir = add(name, parent, 'dir');
    if (Array.isArray(content)) {
      let used = 0;
      for (const child of content) {
        build(child, dir.id);
        used += child[1];
      }
      const rest = sizeGB - used;
      if (rest > 0.001) fill(dir, rest * GB, { other: 3, document: 1, image: 1 }, 30);
    } else if (content) {
      fill(dir, sizeGB * GB, content, 60);
    }
    return dir;
  };

  const many = (prefix, count, totalGB, mix) => {
    const out = [];
    let left = totalGB;
    for (let i = 0; i < count; i++) {
      const s = i === count - 1 ? left : left * (0.15 + rand() * 0.35);
      out.push([`${prefix}${i + 1}`, s, mix]);
      left -= s;
    }
    return out;
  };

  const projects = ['aurora-web', 'tauri-playground', 'ml-experiments', 'website', 'mobile-app', 'design-system', 'api-server'].map((p, i) => [
    p, [6.2, 4.8, 9.4, 1.6, 3.9, 2.2, 2.9][i], [
      ['node_modules', [2.1, 1.2, 0.3, 0.6, 1.8, 0.9, 0.4][i], many('pkg-', 14, [2.1, 1.2, 0.3, 0.6, 1.8, 0.9, 0.4][i], { code: 6, app: 1, other: 1 })],
      ['target', [2.8, 3.1, 0.2, 0.1, 0.4, 0.3, 1.9][i], { code: 5, app: 2 }],
      ['.git', [0.5, 0.2, 0.4, 0.3, 0.6, 0.4, 0.2][i], { code: 1, other: 1 }],
      ['src', 0.05, { code: 1 }],
      ...(i === 2 ? [['datasets', 7.9, { archive: 2, other: 3, image: 2 }], ['checkpoints', 0.5, { app: 1 }]] : []),
    ],
  ]);

  const disk = ['Macintosh HD', 0, [
    ['Users', 0, [
      ['joost', 0, [
        ['Movies', 118, [
          ['Final Cut Projects', 64, [['Brand film 2026.fcpbundle', 38, { video: 5, other: 1 }], ['Wedding edit.fcpbundle', 26, { video: 4, audio: 1 }]]],
          ['iMovie Library.imovielibrary', 21, { video: 4, image: 1 }],
          ['Exports', 33, { video: 1 }],
        ]],
        ['Pictures', 86, [
          ['Photos Library.photoslibrary', 74, [['originals', 61, many('', 16, 61, { image: 6, video: 1 })], ['resources', 13, { image: 3, other: 1 }]]],
          ['Lightroom', 12, { image: 1 }],
        ]],
        ['Library', 71, [
          ['Developer', 31, [['Xcode', 19, [['DerivedData', 12, { code: 3, app: 1 }], ['iOS DeviceSupport', 7, { app: 2, other: 1 }]]], ['CoreSimulator', 12, { app: 1, other: 1 }]]],
          ['Caches', 14, [['com.spotify.client', 4.1, { audio: 1, other: 2 }], ['Google', 3.4, { other: 1 }], ['Homebrew', 2.6, { archive: 2 }], ['com.apple.Safari', 1.2, { other: 1, image: 1 }]]],
          ['Application Support', 19, [['Steam', 9.5, { app: 2, other: 3 }], ['Slack', 2.4, { other: 1, image: 1 }], ['Code', 1.8, { code: 1 }], ['MobileSync', 5.1, [['Backup', 5.1, many('iPhone backup ', 3, 5.1, { other: 1 })]]]]],
          ['Containers', 5, { other: 2, document: 1 }],
          ['Mail', 2, { document: 2, other: 1 }],
        ]],
        ['Developer', 32, projects],
        ['Downloads', 36, { archive: 4, document: 2, video: 1, image: 1, app: 1 }],
        ['Documents', 21, [['Work', 9, { document: 4, image: 1 }], ['Scans', 3.5, { document: 1 }], ['Archive', 6.5, { archive: 1, document: 1 }]]],
        ['Music', 16, [['Music', 11, many('Album ', 12, 11, { audio: 1 })], ['GarageBand', 5, { audio: 2 }]]],
        ['Desktop', 5.5, { image: 3, document: 2, video: 1 }],
        ['.Trash', 3.2, { archive: 2, video: 1, document: 1 }],
      ]],
      ['Shared', 2.4, { other: 1, archive: 1 }],
    ]],
    ['Applications', 62, [
      ['Xcode.app', 13.8, { app: 3, code: 1 }], ['Final Cut Pro.app', 6.1, { app: 2 }], ['Logic Pro.app', 3.9, { app: 1, audio: 2 }],
      ['Microsoft Word.app', 2.6, { app: 1 }], ['Docker.app', 2.2, { app: 1 }], ['Figma.app', 0.6, { app: 1 }], ['Spotify.app', 0.4, { app: 1 }],
      ['Slack.app', 0.5, { app: 1 }], ['Google Chrome.app', 1.3, { app: 1 }], ['Steam.app', 0.3, { app: 1 }],
    ]],
    ['Library', 38, [['Application Support', 12, { app: 1, other: 2 }], ['Developer', 15, { app: 2, code: 1 }], ['Audio', 7, { audio: 3 }], ['Fonts', 1.2, { other: 1 }]]],
    ['System', 21, [['Library', 19, { app: 2, other: 2 }]]],
    ['private', 11, [['var', 10.5, [['vm', 6, { other: 1 }], ['folders', 3, { other: 1 }], ['log', 1.5, { other: 1 }]]]]],
    ['opt', 6.5, [['homebrew', 6.5, { app: 2, code: 2 }]]],
    ['usr', 2.8, { app: 2, code: 1 }],
  ]];

  // Fill in sizes for specs given as 0 (sum of children).
  const sumSpec = (spec) => {
    if (Array.isArray(spec[2])) {
      const s = spec[2].reduce((acc, c) => acc + sumSpec(c), 0);
      if (!spec[1]) spec[1] = s;
      else spec[1] = Math.max(spec[1], s);
    }
    return spec[1];
  };
  sumSpec(disk);
  build(disk, -1);

  // Copies of some bigger files elsewhere, so the duplicate finder has
  // something to find. Copies share a `dup` key with the original.
  const byPath = (path) => path.split('/').reduce((cur, part) => cur != null && nodes[cur].children.find((c) => nodes[c].name === part), 0);
  const spots = ['Users/joost/Downloads', 'Users/joost/Desktop', 'Users/joost/Documents/Archive', 'Users/joost/Movies/Exports', 'Users/joost/Pictures/Lightroom']
    .map(byPath)
    .filter((x) => x);
  const big = nodes.filter((n) => n.kind === 'file' && n.size > 40 * MB && n.cat !== CAT.other);
  for (let i = 0; i < 28 && big.length; i++) {
    const orig = big.splice(Math.floor(rand() * big.length), 1)[0];
    orig.dup = orig.id;
    const copies = 1 + (rand() < 0.3 ? 1 : 0);
    for (let k = 0; k < copies; k++) {
      const dir = spots[Math.floor(rand() * spots.length)];
      const dot = orig.name.lastIndexOf('.');
      const name = dot > 0 ? `${orig.name.slice(0, dot)}${k ? ` (${k})` : ' copy'}${orig.name.slice(dot)}` : `${orig.name} copy`;
      const c = add(name, dir, 'file', orig.size, orig.cat);
      c.dup = orig.id;
    }
  }
  // Downloads are older on average: good material for the age filter.
  const dl = byPath('Users/joost/Downloads');
  if (dl) for (const c of nodes[dl].children) if (nodes[c].mtime) nodes[c].mtime -= Math.round(rand() * 240 * DAY);

  // Developer tools for the Clean up tab. Added last, so the rest of the
  // demo disk stays the same.
  const subdir = (parent, name) => nodes[parent].children.find((c) => nodes[c].name === name) ?? add(name, parent, 'dir').id;
  const mkdirs = (path) => path.split('/').reduce(subdir, 0);
  const home = 'Users/joost';
  add('Docker.raw', mkdirs(`${home}/Library/Containers/com.docker.docker/Data/vms/0/data`), 'file', 18.4 * GB, CAT.app);
  // OrbStack keeps Docker and its Linux machines in one sparse disk image
  // (see VM_DEMO below for what the demo says is inside).
  const orb = mkdirs(`${home}/Library/Group Containers/HUAQ24HBR6.dev.orbstack/data`);
  add('data.img.raw', orb, 'file', 46.2 * GB, CAT.app);
  add('swap.img', orb, 'file', 1.07 * GB, CAT.app);
  const devices = mkdirs(`${home}/Library/Developer/CoreSimulator/Devices`);
  ['4C1F0A2E', '9B7D51C3', 'E2A86F04'].forEach((d, i) => add('data', subdir(devices, d), 'file', [3.1, 2.2, 1.4][i] * GB, CAT.app));
  const mod = mkdirs(`${home}/go/pkg/mod`);
  ['github.com', 'golang.org', 'google.golang.org'].forEach((d, i) => fill(nodes[subdir(mod, d)], [3.6, 1.1, 0.8][i] * GB, { code: 4, archive: 1 }, 12));
  for (const p of ['aurora-web', 'tauri-playground', 'api-server']) add('Cargo.toml', byPath(`${home}/Developer/${p}`), 'file', 1800, CAT.code);
  const venv = mkdirs(`${home}/Developer/ml-experiments/.venv`);
  add('pyvenv.cfg', venv, 'file', 200, CAT.other);
  fill(nodes[subdir(venv, 'lib')], 2.7 * GB, { app: 3, code: 2 }, 20);

  // APFS clones (see crates/scan-core/src/tree.rs). Added without random
  // numbers, so the rest of the demo stays the same. An Ubuntu image with two
  // exact clones next to it and a backup clone on the Desktop, and three
  // Windows images cloned from one and changed since.
  const cloned = (dir, name, size, clone) => {
    const n = { id: nodes.length, name, parent: dir, kind: 'file', size, items: 1, cat: CAT.archive, children: [], removed: false, mtime: now - 40 * DAY, clone };
    nodes.push(n);
    nodes[dir].children.push(n.id);
    return n;
  };
  const vms = mkdirs(`${home}/Virtual Machines`);
  const ubuntu = 16 * GB;
  const golden = cloned(vms, 'Ubuntu 24.04.img', ubuntu, { shared: ubuntu, cid: 501, len: ubuntu, all: true, copies: 2 });
  const copy = cloned(vms, 'Ubuntu 24.04 copy.img', 0, { shared: 0, cid: 501, len: ubuntu, all: true, of: golden.id });
  const test = cloned(vms, 'Ubuntu test.img', 0, { shared: 0, cid: 501, len: ubuntu, all: true, of: golden.id });
  const backup = cloned(byPath(`${home}/Desktop`), 'Ubuntu 24.04 backup.img', ubuntu, { shared: ubuntu, cid: 501, len: ubuntu, all: true });
  const [dev, wtest, clean] = [['Windows 11 dev.img', 20], ['Windows 11 test.img', 18], ['Windows 11 clean.img', 21]].map(([name, shared], i) =>
    cloned(vms, name, 24 * GB, { shared: shared * GB, cid: 600 + i, len: 24 * GB, all: false }),
  );
  // Where they share blocks, as the app finds by mapping them: the Ubuntu
  // clones all use the same blocks; the Windows images share 18 GB of the
  // image they came from, dev and clean 2 GB more. Clean shares its last
  // 1 GB with a file outside the scan.
  nodes.pieces = [
    { users: [golden.id, copy.id, test.id, backup.id], len: ubuntu },
    { users: [dev.id, wtest.id, clean.id], len: 18 * GB },
    { users: [dev.id, clean.id], len: 2 * GB },
  ];

  // Aggregate sizes bottom-up and sort children.
  const finalize = (id) => {
    const n = nodes[id];
    if (n.kind !== 'dir') return;
    let size = 0;
    let items = 0;
    const cats = new Array(8).fill(0);
    for (const c of n.children) {
      finalize(c);
      const k = nodes[c];
      size += k.size;
      items += k.items;
      if (k.kind === 'dir') k.cats.forEach((v, i) => (cats[i] += v));
      else cats[k.cat] += k.size;
    }
    n.size = size + 4096;
    n.items = items;
    n.cats = cats;
    n.cat = cats.indexOf(Math.max(...cats));
    n.children.sort((a, b) => nodes[b].size - nodes[a].size);
  };
  finalize(0);
  computeClones(nodes, 0);

  // A previous scan from six days ago: most files unchanged, some grew,
  // shrank or are new; a few folders lost files that were deleted since.
  const BUSY = ['Downloads', 'Desktop', 'Movies', 'Developer', 'Caches', 'DerivedData', 'Documents'];
  const before = (id, busy = false) => {
    const n = nodes[id];
    // Clones were already there (and use no random numbers).
    if (n.clone) return (n.prev = n.size);
    if (n.kind !== 'dir') {
      const r = busy ? rand() : 0.5 + rand() * 0.5 + (rand() < 0.02 ? -0.45 : 0);
      if (n.dup != null && n.dup !== n.id) n.prev = null; // copies are new
      else if (r < 0.06) n.prev = null;
      else if (r < 0.3) n.prev = Math.round(n.size * (0.6 + rand() * 0.37));
      else if (r < 0.33) n.prev = Math.round(n.size * (1.1 + rand() * 0.5));
      else n.prev = n.size;
      return n.prev ?? 0;
    }
    let sum = 4096;
    for (const c of n.children) sum += before(c, busy || BUSY.includes(n.name));
    if (n.name === 'DerivedData') sum += Math.round(n.size * (0.1 + rand() * 0.1));
    n.prev = n.name === 'checkpoints' ? null : sum;
    return n.prev ?? 0;
  };
  before(0);
  // Compare sizes as shown (shared blocks split fairly), as the app does.
  for (const n of nodes) {
    if (n.clone) n.prev = fairOf(n);
    else if (n.kind === 'dir' && n.prev != null) n.prev -= n.cut || 0;
  }
  return nodes;
}

// Tree::fair_size: blocks that clones share split equally among the files
// that use them; a folder takes the sum of its children.
const fairOf = (n) => Math.max(0, n.size - (n.cut || 0));

// Like Tree::with_clone_data / exact_overlap in crates/scan-core/src/tree.rs:
// shared bytes per folder; clone bytes counted more than once, attributed to
// the folders where the files that share them meet; and fair shares (`cut`:
// size minus fair share, per file and summed per folder). Exact clones next to
// their original (`of`) count only their private bytes but share fairly.
function computeClones(nodes, rootId) {
  for (const n of nodes) {
    n.cut = 0;
    n.fairShare = false;
    if (n.kind === 'dir') n.shared = n.overlap = n.contained = 0;
  }
  const up = (id, fn) => {
    for (let a = id; a != null && a >= 0; a = nodes[a].parent) fn(nodes[a]);
  };
  const depth = (id) => {
    let d = 0;
    for (let a = id; nodes[a].parent >= 0; a = nodes[a].parent) d++;
    return d;
  };
  const common = (a, b) => {
    let [da, db] = [depth(a), depth(b)];
    while (da > db) (a = nodes[a].parent), da--;
    while (db > da) (b = nodes[b].parent), db--;
    while (a !== b) (a = nodes[a].parent), (b = nodes[b].parent);
    return nodes[a].kind === 'dir' ? a : nodes[a].parent;
  };
  for (const n of nodes) {
    const c = n.clone;
    if (!c || n.removed) continue;
    n.shared = c.shared;
    if (c.shared > 0) up(n.parent, (a) => (a.shared += c.shared));
  }
  for (const piece of nodes.pieces || []) {
    const users = piece.users.filter((u) => !nodes[u].removed);
    const counted = users.filter((u) => nodes[u].clone?.of == null);
    if (users.length < 2 || !counted.length) continue;
    // Counted more than once: once more where each counted file meets the
    // ones before it (Tree::attribute).
    const lca = counted.map((u) => nodes[u].parent).reduce(common);
    const seen = new Set();
    counted.forEach((u, i) => {
      let cur = nodes[u].parent;
      while (!seen.has(cur) && cur !== lca) {
        seen.add(cur);
        cur = nodes[cur].parent;
      }
      seen.add(cur);
      if (i > 0) up(cur, (a) => (a.overlap += piece.len));
    });
    up(lca, (a) => (a.contained += piece.len));
    // Fair shares.
    const share = piece.len / users.length;
    for (const u of users) {
      const cut = counted.includes(u) ? piece.len - share : -share;
      nodes[u].cut += cut;
      nodes[u].fairShare = true;
      up(nodes[u].parent, (a) => {
        a.cut += cut;
        a.fairShare = true;
      });
    }
  }
  // What a folder frees includes the overlap below it (Tree::exact_overlap).
  for (const n of nodes) if (n.kind === 'dir') n.contained += n.overlap;
  // The app maps the blocks of changed clones, so its overlap is exact.
  nodes[rootId].overlapEstimated = false;
}

// What the demo's container tools report (see src-tauri/src/vmimages.rs).
// Synthetic names; sizes in GB.
const VM_IMAGES = [
  { path: '/Users/joost/Library/Group Containers/HUAQ24HBR6.dev.orbstack/data/data.img.raw', tool: 'orbstack' },
  { path: '/Users/joost/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw', tool: 'docker_desktop' },
];

function vmDemo() {
  const G = 1e9;
  const it = (key, name, gb, inUse, detail = null, command = null) => ({ key, name, size: Math.round(gb * G), in_use: inUse, ...(detail ? { detail } : {}), ...(command ? { command } : {}) });
  return {
    volumes: [
      it('volume', 'pgdata', 9.6, true),
      it('volume', 'minio-objects', 6.2, false),
      it('volume', 'old-elastic-data', 4.1, false),
      it('volume', '3f9c2e71d04b8a65c1e0f7a2b9d3c4e5f60718293a4b5c6d7e8f9012a3b4c5d6', 1.3, false),
      it('volume', '9a8b7c6d5e4f30211f2e3d4c5b6a79880a1b2c3d4e5f60718293a4b5c6d7e8f9', 0.9, false),
      it('volume', 'redis-cache', 0.4, true),
    ],
    images: [
      it('image', 'node:22', 1.1, true),
      it('image', 'a1b2c3d4e5f6', 0.9, false),
      it('image', 'grafana/grafana:11', 0.52, false),
      it('image', 'postgres:16', 0.45, true),
      it('image', 'python:3.12-slim', 0.15, false),
      it('shared_layers', '', 1.4, null),
    ],
    containers: [
      it('container', 'worker-1', 0.31, false, 'Exited (0) 3 weeks ago'),
      it('container', 'api-1', 0.02, true, 'Up 2 days'),
      it('container', 'db-1', 0.004, true, 'Up 2 days'),
    ],
    build_cache: [
      it('cache', '[build 3/5] RUN npm ci', 1.4, false),
      it('cache', '[build 4/5] RUN cargo build --release', 1.1, false),
      it('cache', '[stage-1 2/3] COPY --from=build /app /app', 0.4, false),
      it('cache', 'source.local k7p2q9x4m1z8', 0.3, false),
    ],
    machines: [
      it('machine', 'ubuntu-dev', 7.5, true, 'running', 'orb delete ubuntu-dev'),
      it('machine', 'bench', 2.1, false, 'stopped', 'orb delete bench'),
    ],
  };
}

function vmBreakdown(tool, demo) {
  const measured_ms = Date.now();
  if (tool !== 'orbstack') return { tool, status: 'stopped', groups: [], offers: [], measured_ms };
  const groups = Object.entries(demo)
    .map(([key, items]) => ({ key, items: [...items].sort((a, b) => b.size - a.size), size: items.reduce((s, i) => s + i.size, 0) }))
    .filter((g) => g.items.length)
    .sort((a, b) => b.size - a.size);
  const offer = (action, command, list, names = true) =>
    list.length ? [{ action, command, frees: list.reduce((s, i) => s + i.size, 0), count: list.length, names: names ? list.map((i) => i.name).slice(0, 50) : [] }] : [];
  const offers = [
    ...offer('volume_prune', 'docker volume prune -a', demo.volumes.filter((i) => i.in_use === false)),
    ...offer('image_prune', 'docker image prune -a', demo.images.filter((i) => i.in_use === false)),
    ...offer('builder_prune', 'docker builder prune -a', demo.build_cache, false),
    ...offer('container_prune', 'docker container prune', demo.containers.filter((i) => i.in_use === false)),
  ];
  return { tool, status: 'ok', groups, offers, measured_ms };
}

const VM_LABELS = { volumes: 'Docker volumes', images: 'Docker images', containers: 'Containers', build_cache: 'Build cache', machines: 'Linux machines', shared_layers: 'Shared image layers', cache_other: 'Other build cache', volumes_other: 'Docker volumes', system: 'VM system & other' };

/** Same as `attach` in src-tauri/src/vmimages.rs: parts that add up to the image's size. */
function attachParts(v, bd, levels, minSize, maxItems) {
  v.part = { key: 'image', tool: bd.tool, status: bd.status };
  if (bd.status !== 'ok') return v;
  v.has_children = true;
  if (!levels) return v;
  const reported = bd.groups.reduce((s, g) => s + g.size, 0);
  const scaled = reported > v.size;
  const scale = (x) => (scaled ? Math.floor((x * v.size) / reported) : x);
  const part = (name, size, items, info) => ({ id: -1, name, size, items, kind: 'part', cat: 7, part: info });
  let used = 0;
  v.children = bd.groups.map((g) => {
    const sizes = g.items.map((i) => scale(i.size));
    const gsize = sizes.reduce((a, b) => a + b, 0);
    used += gsize;
    const node = part(VM_LABELS[g.key], gsize, g.items.length, { key: g.key, ...(scaled ? { reported: g.size } : {}) });
    node.has_children = g.items.length > 0;
    if (levels >= 2) {
      node.children = [];
      let rs = 0;
      let ri = 0;
      g.items.forEach((item, i) => {
        if (sizes[i] < minSize || i >= maxItems) {
          rs += sizes[i];
          ri++;
          return;
        }
        const info = { key: item.key, ...(item.in_use != null ? { in_use: item.in_use } : {}), ...(item.detail ? { detail: item.detail } : {}), ...(item.command ? { command: item.command } : {}), ...(scaled ? { reported: item.size } : {}) };
        node.children.push(part(item.name || VM_LABELS[item.key], sizes[i], 1, info));
      });
      if (ri) node.children.push({ id: -1, name: '', size: rs, items: ri, kind: 'group', cat: 7 });
    }
    return node;
  });
  if (v.size > used) v.children.push(part(VM_LABELS.system, v.size - used, 0, { key: 'system' }));
  v.children.sort((a, b) => b.size - a.size);
  return v;
}

export function createMock() {
  const listeners = new Map();
  const emit = (event, payload) => (listeners.get(event) || []).forEach((cb) => cb(payload));

  // Live updates (see set_live_refresh): on, a scan is open, last status.
  let liveOn = false;
  let hasResult = false;
  let liveStatus = null;
  let currentVolume = null;

  let nodes = null;
  let rootId = 0;
  let rootPath = '/';
  // What the demo's container tools hold (changed by vm_action), and the
  // breakdowns asked so far (image id -> breakdown).
  let vmData = vmDemo();
  const vmAsked = new Map();
  const vmImages = () => VM_IMAGES.map((img) => ({ ...img, id: findPath(img.path) })).filter((img) => img.id != null && live(img.id));
  const vmOf = (id) => (vmAsked.has(id) && live(id) ? vmAsked.get(id) : null);
  let timer = null;
  let scanId = 0;

  const kindOf = (n) => n.kind;
  const live = (id) => nodes && nodes[id] && !nodes[id].removed;

  let comparing = false;
  const PREVIOUS_MS = Date.now() - 6 * 86_400_000 - 3 * 3_600_000;
  const delta = (n) => (n.kind === 'hidden' ? null : fairOf(n) - (n.id === rootId ? hiddenBytes : 0) - (n.prev ?? 0));
  const annotate = (v, n) => {
    if (!comparing || n.kind === 'hidden') return v;
    v.delta = delta(n);
    if (n.prev == null) v.new = true;
    return v;
  };
  // Same idea as src-tauri/src/protect.rs (macOS rules, demo home folder).
  const LOCKED_TREES = ['/System', '/bin', '/sbin', '/usr', '/private', '/etc', '/var', '/tmp', '/cores', '/dev', '/Library/Apple'];
  const LOCKED_FOLDERS = ['/', '/Applications', '/Library', '/Library/Application Support', '/Users', '/Users/Shared', '/opt', '/usr/local'].concat(
    ['', '/Applications', '/Desktop', '/Documents', '/Downloads', '/Movies', '/Music', '/Pictures', '/Public', '/Library', '/Library/Application Support', '/Library/Caches', '/Library/Containers', '/Library/Group Containers', '/Library/Logs', '/Library/Mobile Documents', '/Library/Preferences', '/.Trash'].map((p) => `/Users/joost${p}`),
  );
  const isLocked = (path) => {
    const p = path.toLowerCase();
    const under = (base) => p === base.toLowerCase() || p.startsWith(`${base.toLowerCase()}/`);
    if (LOCKED_FOLDERS.some((f) => f.toLowerCase() === p)) return true;
    if (under('/usr/local')) return false;
    return LOCKED_TREES.some(under);
  };
  const lockedNode = (id) => nodes[id].kind !== 'hidden' && isLocked(pathOf(id));

  // Sizes as shown: blocks that clones share split fairly (Tree::fair_size).
  const once = (n) => Math.round(fairOf(n));
  const bySize = (ids) => (ids.some((c) => nodes[c].fairShare) ? [...ids].sort((a, b) => once(nodes[b]) - once(nodes[a])) : ids);

  // Clone fields, as Tree::clone_view sends them.
  const reclaimable = (n) => {
    if (n.kind === 'hidden') return 0;
    if (n.clone?.copies > 0) return 0;
    if (n.kind === 'dir') return Math.min(n.size, Math.max(0, n.size + (n.contained || 0) - (n.shared || 0) - (n.overlap || 0)));
    return Math.max(0, n.size - (n.shared || 0));
  };
  // Tree::reclaimable_together: blocks only the given items use, once.
  const reclaimableTogether = (ids) => {
    const set = new Set(ids.filter((id) => live(id) && nodes[id].kind !== 'hidden'));
    const sel = [...set].filter((id) => !ancestors(id).slice(0, -1).some((a) => set.has(a)));
    if (sel.length < 2) return sel.reduce((sum, id) => sum + reclaimable(nodes[id]), 0);
    const inside = (id) => ancestors(id).some((a) => sel.includes(a));
    let freed = sel.reduce((sum, id) => sum + nodes[id].size, 0);
    const size = freed;
    for (const n of nodes) {
      if (!n.clone || n.removed || !inside(n.id)) continue;
      freed -= n.clone.of != null ? 0 : n.clone.copies > 0 ? n.size : n.clone.shared;
    }
    for (const piece of nodes.pieces || []) {
      const users = piece.users.filter(live);
      if (users.length > 1 && users.every(inside)) freed += piece.len;
    }
    return Math.round(Math.min(size, Math.max(0, freed)));
  };
  // With every clone counted in full (Tree::full_size).
  const fullOf = (n) => (n.clone?.of != null && live(n.clone.of) ? Math.max(n.size, nodes[n.clone.of].size) : n.size);
  const cloneFields = (n) => {
    const out = {};
    if (n.shared > 0) out.shared = n.shared;
    if (n.clone?.of != null && live(n.clone.of)) out.clone_of = nodes[n.clone.of].name;
    if (n.clone?.copies > 0) out.clones = n.clone.copies;
    if (n.kind === 'dir' && n.overlap > 0) out.overlap = Math.round(n.overlap);
    if (out.shared || out.clones || out.overlap || n.fairShare) out.frees = Math.round(reclaimable(n));
    if (n.fairShare && Math.round(fullOf(n)) !== once(n)) {
      out.allocated = Math.round(fullOf(n));
      out.fair = true;
    }
    return out;
  };

  const leaf = (id) => {
    const n = nodes[id];
    return annotate(
      {
        id: n.id,
        name: id === rootId ? rootPath : n.name,
        size: once(n),
        items: n.items,
        kind: kindOf(n),
        cat: n.cat,
        has_children: n.children.length > 0,
        ...(lockedNode(id) ? { locked: true } : {}),
        ...cloneFields(n),
      },
      n,
    );
  };

  const view = (id, depth, minSize) => {
    const v = leaf(id);
    const bd = vmOf(id);
    if (bd) return attachParts(v, bd, depth, minSize, Infinity);
    if (depth === 0) return v;
    const kids = bySize(nodes[id].children);
    v.children = [];
    let gs = 0;
    let gi = 0;
    for (let i = 0; i < kids.length; i++) {
      const c = nodes[kids[i]];
      if (once(c) < minSize) {
        for (let j = i; j < kids.length; j++) {
          gs += once(nodes[kids[j]]);
          gi++;
        }
        break;
      }
      v.children.push(view(c.id, depth - 1, minSize));
    }
    if (gi) v.children.push({ id: -1, name: '', size: gs, items: gi, kind: 'group', cat: 7 });
    return v;
  };

  const ancestors = (id) => {
    const chain = [];
    for (let c = id; c != null && c >= 0; c = nodes[c].parent) {
      chain.push(c);
      if (c === rootId) break;
    }
    return chain.reverse();
  };
  const pathOf = (id) => {
    const parts = ancestors(id).slice(1).map((a) => nodes[a].name);
    const base = rootPath === '/' ? '' : rootPath;
    return parts.length ? `${base}/${parts.join('/')}` : rootPath;
  };
  const relPath = (base, id) => {
    const chain = ancestors(id);
    const i = chain.indexOf(base);
    return chain.slice(i + 1).map((a) => nodes[a].name).join('/');
  };
  const descendants = (id, fn) => {
    const stack = [...nodes[id].children];
    while (stack.length) {
      const c = stack.pop();
      const n = nodes[c];
      if (n.removed) continue;
      fn(n);
      stack.push(...n.children);
    }
  };
  const hit = (base, n) => ({ id: n.id, name: n.name, size: once(n), kind: n.kind, cat: n.cat, rel_path: relPath(base, n.id), modified_ms: n.mtime || 0, ...cloneFields(n) });
  const findPath = (path) => {
    const parts = path.split('/').filter(Boolean);
    const base = rootPath.split('/').filter(Boolean);
    if (base.some((b, i) => parts[i] !== b)) return null;
    let cur = rootId;
    for (const part of parts.slice(base.length)) {
      cur = nodes[cur].children.find((c) => nodes[c].name === part && !nodes[c].removed);
      if (cur == null) return null;
    }
    return cur;
  };

  const stats = () => {
    let dirs = 0;
    descendants(rootId, (n) => n.kind === 'dir' && dirs++);
    return {
      root_id: rootId,
      root_path: rootPath,
      size: nodes[rootId].size,
      // The mock tree is small; scale counts to look like a real disk.
      files: nodes[rootId].items * 1873,
      dirs: (dirs + 1) * 211,
      unreadable: rootPath === '/' ? 14 : 0,
      hidden: hiddenBytes,
      overlap: Math.round(nodes[rootId].overlap || 0),
      overlap_estimated: !!nodes[0].overlapEstimated,
      complete: true,
      scanned_at_ms: Date.now(),
    };
  };
  let hiddenBytes = 0;

  const remove = (id) => {
    if (id === rootId || !live(id)) return 0;
    const n = nodes[id];
    const before = nodes[rootId].size;
    // The next exact clone takes over the original's size: the blocks stay.
    if (n.clone?.copies > 0) {
      const copies = nodes[n.parent].children.filter((c) => c !== id && !nodes[c].removed && nodes[c].clone?.of === id).sort((a, b) => nodes[a].name.localeCompare(nodes[b].name));
      if (copies.length) {
        const next = nodes[copies[0]];
        const grow = n.size - next.size;
        next.size += grow;
        for (let a = n.parent; a != null && a >= 0; a = nodes[a].parent) {
          nodes[a].size += grow;
          if (nodes[a].cats) nodes[a].cats[next.cat] += grow;
        }
        next.clone = { ...n.clone, copies: copies.length - 1 };
        for (const c of copies.slice(1)) nodes[c].clone.of = next.id;
      }
    }
    if (n.clone?.of != null && nodes[n.clone.of].clone) nodes[n.clone.of].clone.copies = Math.max(0, (nodes[n.clone.of].clone.copies || 0) - 1);
    const stack = [id];
    while (stack.length) {
      const c = stack.pop();
      nodes[c].removed = true;
      stack.push(...nodes[c].children);
    }
    const p = nodes[n.parent];
    p.children = p.children.filter((c) => c !== id);
    for (let a = n.parent; a != null && a >= 0; a = nodes[a].parent) {
      nodes[a].size -= n.size;
      nodes[a].items -= n.items;
      if (nodes[a].cats) {
        if (n.cats) n.cats.forEach((v, i) => (nodes[a].cats[i] -= v));
        else nodes[a].cats[n.cat] -= n.size;
      }
      const pa = nodes[a].parent;
      if (pa != null && pa >= 0) nodes[pa].children.sort((x, y) => nodes[y].size - nodes[x].size);
      if (a === rootId) break;
    }
    if (n.kind === 'hidden') hiddenBytes = Math.max(0, hiddenBytes - n.size);
    nodes[n.parent].children.sort((x, y) => nodes[y].size - nodes[x].size);
    computeClones(nodes, 0);
    return before - nodes[rootId].size;
  };

  // Builds the sample tree for a path (re-rooted on a sub folder when the
  // path matches one) and returns the matching volume, if any.
  const prepare = (path) => {
    nodes = makeTree(7);
    rootPath = path;
    hiddenBytes = 0;
    rootId = 0;
    if (path !== '/') {
      const parts = path.split('/').filter(Boolean);
      let cur = 0;
      for (const p of parts) {
        const next = nodes[cur].children.find((c) => nodes[c].name === p);
        if (next == null) {
          cur = -1;
          break;
        }
        cur = next;
      }
      if (cur > 0) rootId = cur;
    }
    const vol = VOLUMES.find((v) => v.mount_point === path);
    if (vol && rootId === 0) {
      const used = vol.total - vol.available;
      // Clones counted more than once take no extra space on the disk.
      hiddenBytes = Math.max(0, used - (nodes[0].size - (nodes[0].overlap || 0)));
      if (hiddenBytes > 0) {
        // Like the real app on macOS: other APFS volumes on the disk get their own slice.
        const parts = vol.file_system === 'apfs' ? [['Preboot', 7.4 * GB], ['Nix Store', 6.8 * GB], ['VM', 3.2 * GB], ['Recovery', 1.3 * GB], ['Update', 0.6 * GB]] : [];
        let left = hiddenBytes;
        for (const [name, want] of [...parts, ['Hidden space', Infinity]]) {
          const size = Math.round(Math.min(want, left));
          if (size <= 0) continue;
          left -= size;
          const h = { id: nodes.length, name, parent: 0, kind: 'hidden', size, items: 0, cat: 7, children: [], removed: false };
          nodes.push(h);
          nodes[0].children.push(h.id);
        }
        nodes[0].size += hiddenBytes;
        nodes[0].children.sort((a, b) => nodes[b].size - nodes[a].size);
      }
    }
    return vol;
  };

  let currentScan = null;
  let dupTimer = null;
  // What the demo moved to the Trash (it is not in the demo's .Trash folder).
  const inTrash = { items: 0, bytes: 0 };
  // Saved scans, as the real app keeps them between sessions.
  const saved = new Map([
    ['/', { root_path: '/', scanned_at_ms: Date.now() - 2 * 3600 * 1000, elapsed_ms: 48_000, complete: true, size: 520e9, files: 4_751_801, dirs: 512_000, unreadable: 14, nodes: 0 }],
    ['/Volumes/Backup', { root_path: '/Volumes/Backup', scanned_at_ms: Date.now() - 26 * 3600 * 1000, elapsed_ms: 0, complete: false, size: 0, files: 0, dirs: 0, unreadable: 0, nodes: 0 }],
  ]);

  const VOLUMES = [
    // 50 GB of it is the demo clones (counted once).
    { name: 'Macintosh HD', mount_point: '/', total: 994.66 * GB, available: 345.2 * GB, file_system: 'apfs', removable: false, kind: 'ssd', is_root: true },
    { name: 'Backup', mount_point: '/Volumes/Backup', total: 2000.4 * GB, available: 1213.9 * GB, file_system: 'apfs', removable: true, kind: 'hdd', is_root: false },
    { name: 'Samsung T7', mount_point: '/Volumes/Samsung T7', total: 1000.2 * GB, available: 402.7 * GB, file_system: 'exfat', removable: true, kind: 'ssd', is_root: false },
  ];

  const handlers = {
    app_info: () => ({ version: '0.5.0', os: 'macos', arch: 'aarch64', home: '/Users/joost', full_disk_access: true, live_refresh: true, preview: true }),
    // Keeping the open scan up to date (live.rs): the demo has no disk to
    // watch, so it only reports the status, and "refreshes" after a move to
    // the Trash or when asked.
    set_live_refresh: ({ enabled }) => {
      liveOn = !!enabled;
      setLive(liveOn && hasResult ? 'idle' : 'off');
    },
    refresh_now: () => {
      if (!liveOn || !hasResult) throw new Error('not watching the open scan');
      fakeRefresh();
    },
    live_status: () => liveStatus,
    list_volumes: () => VOLUMES,
    pick_folder: () => '/Users/joost/Developer',
    saved_scans: () =>
      [...saved.values()].sort((a, b) => b.scanned_at_ms - a.scanned_at_ms),
    // Roughly what the real app's saved scans take (LZ4, ~11 bytes per item).
    scan_storage: () => ({
      count: saved.size,
      bytes: [...saved.values()].reduce((sum, s) => sum + (s.files + s.dirs) * 11, 0),
      keep: 12,
    }),
    clear_saved_scans: () => {
      if (currentScan) throw new Error('A scan is running; try again after it finishes.');
      saved.clear();
      return { count: 0, bytes: 0, keep: 12 };
    },
    open_saved: ({ path }) => {
      const record = saved.get(path);
      if (!record || !record.complete) throw new Error('no saved scan');
      const vol = prepare(path);
      currentVolume = vol || null;
      hasResult = true;
      setTimeout(() => setLive(liveOn ? 'idle' : 'off'), 0);
      return { scan_id: 0, stats: { ...stats(), scanned_at_ms: record.scanned_at_ms }, elapsed_ms: record.elapsed_ms, volume: vol || null, saved: true, previous_ms: path === '/' ? PREVIOUS_MS : null, file_dates: true };
    },
    start_scan: ({ path, full, exclude }) => {
      clearInterval(timer);
      const id = ++scanId;
      const previous = saved.get(path);
      const incremental = !!previous && !full;
      const vol = prepare(path);
      currentVolume = vol || null;
      hasResult = false;
      // Excluded folders inside this scan are left out, like the real scanner.
      for (const e of exclude || []) {
        const ex = findPath(e);
        if (ex != null && ex !== rootId) remove(ex);
      }
      const totalFiles = nodes[rootId].items;
      const totalBytes = nodes[rootId].size - hiddenBytes;
      const totalDirs = stats().dirs;
      const started = performance.now();
      // A rescan only reads folders that changed, so it is much quicker.
      const dur = incremental ? 1100 : 2600;
      const scannedAt = Date.now();
      const sample = [];
      descendants(rootId, (n) => n.kind === 'dir' && sample.length < 400 && sample.push(n.id));
      timer = setInterval(() => {
        const el = performance.now() - started;
        const f = Math.min(1, el / dur);
        const e = 1 - Math.pow(1 - f, 2);
        emit('scan-progress', {
          scan_id: id,
          files: Math.round(totalFiles * 1873 * e),
          dirs: Math.round(totalDirs * e),
          bytes: Math.round(totalBytes * e),
          errors: Math.round(14 * e),
          reused: incremental ? Math.round(totalDirs * 0.97 * e) : 0,
          incremental,
          current: pathOf(sample[Math.floor(f * (sample.length - 1))] ?? rootId),
          elapsed_ms: el,
          // At the end the app maps where APFS clones share blocks.
          measuring: f >= 0.9 && f < 1,
          clones_done: Math.round(Math.max(0, f - 0.9) * 10 * 12),
          clones_total: 12,
          // Like the app: a rescan first loads the previous scan.
          phase: incremental && f < 0.15 ? 'loading' : 'scanning',
        });
        if (f >= 1) {
          clearInterval(timer);
          currentScan = null;
          const s = { ...stats(), scanned_at_ms: scannedAt };
          saved.set(path, { root_path: path, scanned_at_ms: scannedAt, elapsed_ms: el, complete: true, size: s.size - hiddenBytes, files: s.files, dirs: s.dirs, unreadable: s.unreadable, nodes: nodes.length });
          emit('scan-done', { scan_id: id, stats: s, elapsed_ms: el, volume: vol || null, saved: false, previous_ms: previous?.complete ? previous.scanned_at_ms : null, file_dates: true, ...(incremental ? { changed_folders: 120 } : {}) });
          hasResult = true;
          // ?live=stale shows the hint the app gives when the system lost
          // track of changes.
          const stale = new URLSearchParams(globalThis.location?.search || '').get('live') === 'stale';
          setLive(liveOn ? (stale ? 'stale' : 'idle') : 'off');
        }
      }, 70);
      currentScan = { path, scannedAt };
      return id;
    },
    cancel_scan: () => {
      clearInterval(timer);
      if (currentScan) {
        // Like the real app: an interrupted scan is kept and continued later.
        saved.set(currentScan.path, { root_path: currentScan.path, scanned_at_ms: currentScan.scannedAt, elapsed_ms: 0, complete: false, size: 0, files: 0, dirs: 0, unreadable: 0, nodes: 0 });
        currentScan = null;
      }
      emit('scan-failed', { scan_id: scanId, cancelled: true, message: 'scan cancelled' });
    },
    get_view: ({ id, depth }) => {
      if (!live(id)) throw new Error('item no longer exists');
      const root = view(id, Math.min(depth, 8), Math.max(1, once(nodes[id]) * (0.5 / 360)));
      return {
        root,
        crumbs: ancestors(id).map((a) => ({ id: a, name: a === rootId ? rootPath : nodes[a].name })),
        path: pathOf(id),
      };
    },
    list_children: ({ id, limit }) => {
      if (!live(id)) return [];
      const bd = vmOf(id);
      if (bd) return attachParts(leaf(id), bd, 2, 0, 500).children || [];
      const kids = bySize(nodes[id].children);
      const out = kids.slice(0, limit).map((c) => (vmOf(c) ? attachParts(leaf(c), vmOf(c), 0, 1, 0) : leaf(c)));
      if (kids.length > limit) {
        const rest = kids.slice(limit);
        out.push({ id: -1, name: '', size: rest.reduce((s, c) => s + once(nodes[c]), 0), items: rest.length, kind: 'group', cat: 7 });
      }
      return out;
    },
    largest_files: ({ id, limit, olderThanDays }) => {
      const files = [];
      const before = olderThanDays ? Date.now() - olderThanDays * 86_400_000 : null;
      descendants(id, (n) => n.kind === 'file' && (!before || (n.mtime && n.mtime < before)) && files.push(n));
      return files.sort((a, b) => once(b) - once(a)).slice(0, limit).map((n) => hit(id, n));
    },
    search: ({ id, query, limit }) => {
      const q = query.trim().toLowerCase();
      if (!q) return [];
      const found = [];
      descendants(id, (n) => n.kind !== 'hidden' && n.name.toLowerCase().includes(q) && found.push(n));
      return found.sort((a, b) => once(b) - once(a)).slice(0, limit).map((n) => hit(id, n));
    },
    type_totals: ({ id }) => {
      const n = nodes[id];
      const cats = n.cats ? [...n.cats] : new Array(8).fill(0);
      if (!n.cats && n.kind !== 'hidden') cats[n.cat] = n.size;
      // Category totals split shared blocks fairly too.
      if (n.kind === 'dir') descendants(id, (c) => c.kind !== 'dir' && c.cut && (cats[c.cat] -= c.cut));
      else if (n.cut) cats[n.cat] -= n.cut;
      return {
        cats: cats.map((v) => Math.max(0, Math.round(v))),
        hidden: id === rootId ? hiddenBytes : 0,
        total: once(n),
        overlap: Math.round(n.overlap || 0),
        overlap_estimated: !!nodes[0].overlapEstimated,
        ...(n.fairShare ? { fair: true } : {}),
        allocated: n.size,
      };
    },
    node_path: ({ id }) => pathOf(id),
    resolve_items: ({ ids }) => {
      const set = new Set(ids);
      return ids.filter(live).map((id) => {
        const n = nodes[id];
        const covered = ancestors(id).slice(0, -1).some((a) => set.has(a));
        return { id, name: n.name, size: once(n), kind: n.kind, cat: n.cat, path: pathOf(id), covered, ...(lockedNode(id) ? { locked: true } : {}), ...(n.shared > 0 ? { shared: n.shared } : {}), reclaimable: Math.round(reclaimable(n)) };
      });
    },
    frees_together: ({ ids }) => reclaimableTogether(ids),
    load_comparison: () => {
      if (rootPath !== '/' || !nodes) return null;
      comparing = true;
      return { previous_ms: PREVIOUS_MS, delta: delta(nodes[rootId]) };
    },
    changes: ({ id, limit }) => {
      if (!comparing || !live(id)) return null;
      const items = nodes[id].children
        .map((c) => nodes[c])
        .filter((n) => !n.removed && n.kind !== 'hidden' && delta(n) !== 0)
        .map((n) => ({ id: n.id, name: n.name, size: once(n), kind: n.kind, cat: n.cat, has_children: n.children.length > 0, delta: delta(n), new: n.prev == null }))
        .sort((a, b) => Math.abs(b.delta) - Math.abs(a.delta))
        .slice(0, limit);
      return { previous_ms: PREVIOUS_MS, delta: delta(nodes[id]), size: once(nodes[id]), items };
    },
    find_duplicates: ({ id, minSize }) => {
      clearInterval(dupTimer);
      const job = ++scanId;
      const files = [];
      descendants(id, (n) => n.kind === 'file' && n.dup != null && n.size >= minSize && reclaimable(n) > 0 && files.push(n));
      const started = performance.now();
      const dur = 1400;
      dupTimer = setInterval(() => {
        const f = Math.min(1, (performance.now() - started) / dur);
        const phase = f < 0.25 ? 1 : f < 0.45 ? 2 : 3;
        const total = phase === 1 ? files.length * 40 : files.length;
        emit('dup-progress', { job, phase, files_done: Math.round(total * Math.min(1, f * 1.2)), files_total: total, bytes_done: Math.round(f * 18e9), bytes_total: 18e9 });
        if (f < 1) return;
        clearInterval(dupTimer);
        const groups = new Map();
        for (const n of files) groups.set(n.dup, [...(groups.get(n.dup) || []), n]);
        const out = [...groups.values()]
          .filter((g) => g.length > 1)
          .map((g) => {
            const copyName = (n) => (/( copy( \d+)?| \(\d+\)| - copy| kopie)$/i.test(n.name.replace(/\.[^.]+$/, '')) ? 1 : 0);
            g.sort((a, b) => copyName(a) - copyName(b) || pathOf(a.id).split('/').length - pathOf(b.id).split('/').length || pathOf(a.id).localeCompare(pathOf(b.id)));
            const size = Math.max(...g.map(reclaimable));
            const shared = g.some((n) => n.shared > 0);
            return { len: g[0].size, size, wasted: size * (g.length - 1), ...(shared ? { shared } : {}), files: g.map((n) => ({ id: n.id, name: n.name, path: pathOf(n.id), cat: n.cat, size: n.size, ...(n.shared > 0 ? { shared: n.shared } : {}) })) };
          })
          .sort((a, b) => b.wasted - a.wasted);
        emit('dup-done', { job, root: id, cancelled: false, groups: out, total_groups: out.length, wasted: out.reduce((s, g) => s + g.wasted, 0) });
      }, 90);
      return job;
    },
    cancel_duplicates: () => {
      clearInterval(dupTimer);
      emit('dup-done', { job: scanId, root: 0, cancelled: true, groups: [], total_groups: 0, wasted: 0 });
      return null;
    },
    cleanup_suggestions: () => {
      const home = '/Users/joost';
      const out = [];
      // Same rules as src-tauri/src/cleanup.rs (a few of the macOS places).
      const base = { truncated: false, folders: false, command: null, dev: false };
      const place = (key, rel, { info = false, command = null, dev = false } = {}) => {
        const id = findPath(`${home}/${rel}`);
        if (id == null) return;
        const n = nodes[id];
        const file = n.kind !== 'dir';
        const kids = file ? [] : n.children.filter((c) => !nodes[c].removed);
        info = info || command != null;
        dev = dev || command != null;
        out.push({ ...base, key, focus: file ? n.parent : id, path: pathOf(id), size: once(n), count: file ? 1 : kids.length, ids: info ? [] : kids, info, command, dev });
      };
      place('caches', 'Library/Caches');
      place('ios_backups', 'Library/Application Support/MobileSync/Backup');
      place('trash', '.Trash', { info: true });
      place('xcode_derived', 'Library/Developer/Xcode/DerivedData', { dev: true });
      place('device_support', 'Library/Developer/Xcode/iOS DeviceSupport', { dev: true });
      place('simulators', 'Library/Developer/CoreSimulator/Devices', { command: 'xcrun simctl delete unavailable' });
      for (const img of vmImages()) out.push({ ...base, key: 'vm_image', focus: img.id, path: img.path, size: once(nodes[img.id]), count: 1, ids: [], info: true, dev: true, tool: img.tool });
      place('homebrew', 'Library/Caches/Homebrew', { command: 'brew cleanup --prune=all' });
      place('go_modules', 'go/pkg/mod', { command: 'go clean -modcache' });
      const nix = rootId === 0 && nodes[0].children.map((c) => nodes[c]).find((n) => n.kind === 'hidden' && n.name === 'Nix Store');
      if (nix) out.push({ ...base, key: 'nix_store', focus: null, path: null, size: nix.size, count: 1, ids: [], info: true, command: 'nix-collect-garbage -d', dev: true });
      const holds = (n, name) => n.children.some((c) => nodes[c].kind !== 'dir' && nodes[c].name === name && !nodes[c].removed);
      const outermost = (match) => {
        const found = [];
        const walk = (id) => {
          for (const c of nodes[id].children) {
            const n = nodes[c];
            if (n.removed || n.kind !== 'dir') continue;
            if (match(n)) found.push(n);
            else if (n.name !== 'node_modules' && n.name !== '.git' && !holds(n, 'pyvenv.cfg')) walk(c);
          }
        };
        walk(rootId);
        return found.sort((a, b) => b.size - a.size);
      };
      const folders = (key, match) => {
        const found = outermost(match);
        if (found.length) out.push({ ...base, key, focus: null, path: null, size: found.reduce((s, n) => s + once(n), 0), count: found.length, ids: found.map((n) => n.id), info: false, folders: true, dev: true });
      };
      folders('node_modules', (n) => n.name === 'node_modules');
      folders('cargo_target', (n) => n.name === 'target' && holds(nodes[n.parent], 'Cargo.toml'));
      folders('python_venv', (n) => (n.name === '.venv' || n.name === 'venv') && holds(n, 'pyvenv.cfg'));
      const dl = findPath(`${home}/Downloads`);
      if (dl != null) {
        const cutoff = Date.now() - 90 * 86_400_000;
        const old = [];
        descendants(dl, (n) => n.kind === 'file' && n.mtime && n.mtime < cutoff && old.push(n));
        old.sort((a, b) => once(b) - once(a));
        if (old.length) out.push({ ...base, key: 'old_downloads', focus: dl, path: pathOf(dl), size: old.reduce((s, n) => s + once(n), 0), count: old.length, ids: old.map((n) => n.id), truncated: false, info: false });
      }
      // What removing it frees, when clones make that less than its size.
      for (const s of out) {
        const ids = s.ids.length ? s.ids : s.path ? [findPath(s.path)].filter((x) => x != null) : [];
        // Items beyond the ones listed (and folders' own size) count fully.
        const frees = reclaimableTogether(ids) + s.size - ids.reduce((sum, i) => sum + once(nodes[i]), 0);
        if (ids.length && frees < s.size) s.reclaimable = Math.round(frees);
      }
      return out.filter((x) => x.size >= 20 * MB).sort((a, b) => b.size - a.size);
    },
    export_csv: ({ id, fileName }) => {
      const rows = ['\ufeffPath,Type,Size (bytes),Size,Items,Modified,Frees (bytes),Full size (bytes)'];
      const q = (v) => (/[",\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v);
      const walk = (nid) => {
        const n = nodes[nid];
        if (n.removed) return;
        const date = n.mtime ? new Date(n.mtime).toISOString().slice(0, 10) : '';
        rows.push([q(pathOf(nid)), n.kind === 'dir' ? 'folder' : n.kind, once(n), `${(once(n) / 1e9).toFixed(1)} GB`, n.items, n.kind === 'dir' ? '' : date, n.kind === 'hidden' ? '' : Math.round(reclaimable(n)), n.kind === 'hidden' ? '' : Math.round(fullOf(n))].join(','));
        for (const c of n.children) if (nodes[c].kind === 'dir' || nodes[c].size >= 1e6) walk(c);
      };
      walk(id);
      const url = URL.createObjectURL(new Blob([rows.join('\n') + '\n'], { type: 'text/csv' }));
      const a = Object.assign(document.createElement('a'), { href: url, download: fileName });
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 5000);
      return fileName;
    },
    // The browser demo never offers updates.
    check_update: () => null,
    install_update: () => null,
    reveal_node: () => null,
    open_node: () => null,
    open_external: ({ url }) => {
      window.open(url, '_blank');
      return null;
    },
    // Like diskutil on a Mac with Time Machine and a pending macOS update.
    space_details: ({ path }) => {
      const vol = VOLUMES.find((v) => v.mount_point === path);
      if (!vol || vol.file_system !== 'apfs') return { purgeable: null, snapshots: null };
      const pad = (n) => String(n).padStart(2, '0');
      const local = (d) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
      const tm = (hoursAgo, suffix) => {
        const d = new Date(Date.now() - hoursAgo * 3600 * 1000);
        d.setMinutes(12, 40, 0);
        const date = local(d);
        const stamp = date.replace('T', '-').replace(/:/g, '');
        return { name: `com.apple.TimeMachine.${stamp}.${suffix}`, kind: suffix === 'local' ? 'time_machine' : 'time_machine_backup', date, purgeable: suffix === 'local' };
      };
      if (path !== '/') return { purgeable: 0, snapshots: [tm(30, 'backup'), tm(6, 'backup'), tm(1, 'backup')] };
      return {
        purgeable: 18.4 * GB,
        snapshots: [
          { name: 'com.apple.os.update-0123456789ABCDEF0123456789ABCDEF', kind: 'system', date: null, purgeable: false },
          { name: 'com.apple.os.update-FEDCBA9876543210FEDCBA9876543210', kind: 'update', date: null, purgeable: false },
          { name: 'com.apple.os.update-MSUPrepareUpdate', kind: 'update', date: null, purgeable: false },
          tm(5, 'local'),
          tm(3, 'local'),
          tm(1, 'local'),
        ],
      };
    },
    trash_nodes: ({ ids }) => {
      const set = new Set(ids);
      const todo = ids.filter((id) => live(id) && !ancestors(id).slice(0, -1).some((a) => set.has(a)) && !lockedNode(id));
      // Blocks only these items share count once (Tree::reclaimable_together).
      const frees = reclaimableTogether(todo);
      let smaller = 0;
      for (const id of todo) smaller += remove(id);
      const s = stats();
      const freed = Math.min(frees, smaller);
      // They now sit in the Trash: nothing is freed until it is emptied.
      inTrash.items += todo.length;
      inTrash.bytes += freed;
      // The real app sees the Trash change on disk and refreshes quietly.
      if (todo.length) setTimeout(fakeRefresh, 1200);
      return { removed: todo, failed: [], freed, stats: s };
    },
    // Like src-tauri/src/trashbin.rs: measured "on disk" (the demo's .Trash
    // folder plus what the demo moved to the Trash).
    vm_images: () => vmImages().map((img) => ({ id: img.id, path: img.path, tool: img.tool, size: once(nodes[img.id]) })),
    vm_breakdown: ({ id }) => {
      const img = vmImages().find((x) => x.id === id);
      if (!img) throw new Error('not a disk image');
      const bd = vmBreakdown(img.tool, vmData);
      vmAsked.set(id, bd);
      return bd;
    },
    vm_action: ({ id, action }) => {
      const img = vmImages().find((x) => x.id === id);
      if (!img) throw new Error('not a disk image');
      if (img.tool !== 'orbstack') throw new Error('not_running');
      const take = (key, pick) => {
        const gone = vmData[key].filter(pick);
        vmData = { ...vmData, [key]: vmData[key].filter((i) => !pick(i)) };
        return gone.reduce((s, i) => s + i.size, 0);
      };
      const reclaimed = {
        volume_prune: () => take('volumes', (i) => i.in_use === false),
        image_prune: () => take('images', (i) => i.in_use === false),
        builder_prune: () => take('build_cache', () => true),
        container_prune: () => take('containers', (i) => i.in_use === false),
      }[action]?.();
      if (reclaimed == null) throw new Error('unknown action');
      const bd = vmBreakdown(img.tool, vmData);
      vmAsked.set(id, bd);
      // OrbStack gives the space back a moment later; the open scan sees the
      // disk image shrink (as "Keep scan up to date" would).
      setTimeout(() => {
        const n = nodes[id];
        if (!live(id)) return;
        const shrink = Math.min(reclaimed, n.size);
        n.size -= shrink;
        for (let a = n.parent; a != null && a >= 0; a = nodes[a].parent) {
          nodes[a].size -= shrink;
          if (nodes[a].cats) nodes[a].cats[n.cat] -= shrink;
          if (a === rootId) break;
        }
        emit('scan-refreshed', { stats: stats(), volume: currentVolume || null, folders: 1, added: 0, removed: 0, changed: 1, elapsed_ms: 30 });
      }, 1500);
      return { reclaimed, breakdown: bd };
    },
    trash_usage: () => {
      const id = nodes && findPath('/Users/joost/.Trash');
      const kids = id == null ? [] : nodes[id].children.filter(live);
      return { items: kids.length + inTrash.items, bytes: Math.round(kids.reduce((sum, c) => sum + once(nodes[c]), 0) + inTrash.bytes) };
    },
    empty_trash: () => {
      const before = handlers.trash_usage();
      const id = nodes && findPath('/Users/joost/.Trash');
      const removed = id == null ? [] : nodes[id].children.filter(live);
      for (const c of removed) remove(c);
      inTrash.items = 0;
      inTrash.bytes = 0;
      // The startup disk gets the space back.
      VOLUMES[0].available = Math.min(VOLUMES[0].total, VOLUMES[0].available + before.bytes);
      const vol = VOLUMES.find((v) => v.mount_point === rootPath);
      return { freed: before.bytes, items: before.items, left: 0, removed, stats: nodes ? stats() : null, volume: vol ? { ...vol } : null };
    },
  };

  function setLive(state) {
    liveStatus = { state };
    emit('live-status', liveStatus);
  }

  function fakeRefresh() {
    if (!liveOn || !hasResult) return;
    setLive('updating');
    setTimeout(() => {
      emit('scan-refreshed', { stats: stats(), volume: currentVolume || null, folders: 3, added: 0, removed: 0, changed: 0, elapsed_ms: 40 });
      setLive('idle');
    }, 500);
  }

  return {
    async invoke(cmd, args) {
      const h = handlers[cmd];
      if (!h) throw new Error(`mock: unknown command ${cmd}`);
      await new Promise((r) => setTimeout(r, 8));
      return h(args || {});
    },
    listen(event, cb) {
      if (!listeners.has(event)) listeners.set(event, []);
      listeners.get(event).push(cb);
      return () => listeners.set(event, listeners.get(event).filter((x) => x !== cb));
    },
  };
}

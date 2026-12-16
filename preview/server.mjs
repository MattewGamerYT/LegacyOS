import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(__dirname, '..');
const PORT = Number(process.env.PORT || 3000);

const ALLOWED_ROOT_FILES = new Set([
  'Cargo.toml',
  'README.md',
  'AUDIT.md',
  'LICENSE',
  'rust-toolchain.toml',
]);

const ALLOWED_PREFIXES = ['kernel/', 'Packages/', 'crates/', 'scripts/', 'etc/', 'xtask/'];

function escapeHtml(str) {
  return String(str)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function isAllowedFile(rel) {
  if (!rel || rel.includes('\0') || rel.startsWith('/') || rel.includes('..')) {
    return false;
  }
  const norm = rel.replace(/\\/g, '/');
  if (ALLOWED_ROOT_FILES.has(norm)) return true;
  return ALLOWED_PREFIXES.some((p) => norm.startsWith(p));
}

function readSafeFile(rel) {
  if (!isAllowedFile(rel)) return null;
  const full = path.resolve(ROOT, rel);
  if (!full.startsWith(ROOT + path.sep) && full !== ROOT) return null;
  try {
    const stat = fs.statSync(full);
    if (!stat.isFile() || stat.size > 512 * 1024) return null;
    return fs.readFileSync(full, 'utf8');
  } catch {
    return null;
  }
}

function listFiles(dirRel, depth = 0, out = []) {
  if (depth > 4 || out.length > 400) return out;
  const full = path.resolve(ROOT, dirRel);
  if (!full.startsWith(ROOT)) return out;
  let entries = [];
  try {
    entries = fs.readdirSync(full, { withFileTypes: true });
  } catch {
    return out;
  }
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const ent of entries) {
    if (ent.name === 'target' || ent.name === '.git' || ent.name === 'node_modules') continue;
    const rel = dirRel ? `${dirRel}/${ent.name}` : ent.name;
    if (ent.isDirectory()) {
      listFiles(rel, depth + 1, out);
    } else if (ent.isFile() && isAllowedFile(rel)) {
      out.push(rel);
    }
  }
  return out;
}

function parseCargoMembers() {
  const cargo = readSafeFile('Cargo.toml') || '';
  const members = [];
  let inMembers = false;
  for (const line of cargo.split('\n')) {
    const t = line.trim();
    if (t.startsWith('members = [')) {
      inMembers = true;
      continue;
    }
    if (inMembers) {
      if (t === ']') break;
      const m = t.match(/^"([^"]+)"/);
      if (m) members.push(m[1]);
    }
  }
  return members;
}

function parseAuditRows() {
  const md = readSafeFile('AUDIT.md') || '';
  const rows = [];
  for (const line of md.split('\n')) {
    if (!line.startsWith('| **')) continue;
    const cols = line.split('|').slice(1, -1).map((c) => c.trim());
    if (cols.length >= 4) {
      rows.push({
        subsystem: cols[0].replace(/\*\*/g, ''),
        before: cols[1].replace(/\*\*/g, ''),
        after: cols[2].replace(/\*\*/g, ''),
        refs: cols[3].replace(/`/g, ''),
      });
    }
  }
  return rows;
}

function renderPage(selectedFile) {
  const members = parseCargoMembers();
  const auditRows = parseAuditRows();
  const sourceFiles = [
    ...Array.from(ALLOWED_ROOT_FILES),
    ...listFiles('scripts'),
    ...listFiles('kernel/src'),
    ...listFiles('crates'),
    ...listFiles('Packages'),
    ...listFiles('xtask/src'),
  ];

  const activeFile = isAllowedFile(selectedFile) ? selectedFile : 'AUDIT.md';
  const fileContent = readSafeFile(activeFile) ?? 'Unable to read selected file.';

  const drivers = members.filter((m) => m.includes('legacy-drv-'));
  const libs = members.filter((m) => m.includes('legacy-lib-') || m.includes('legacy-pkg-'));

  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>LegacyOS Workspace Preview</title>
  <style>
    :root {
      color-scheme: dark;
      --bg: #0f1218;
      --panel: #161b24;
      --border: #262e3d;
      --text: #e6ecf5;
      --muted: #93a1b8;
      --accent: #4c8dff;
      --ok: #3fb978;
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      font-family: ui-sans-serif, system-ui, -apple-system, sans-serif;
      background: var(--bg);
      color: var(--text);
      line-height: 1.5;
    }
    header {
      border-bottom: 1px solid var(--border);
      background: var(--panel);
      padding: 18px 24px;
      display: flex;
      flex-wrap: wrap;
      justify-content: space-between;
      align-items: center;
      gap: 12px;
    }
    h1 { margin: 0; font-size: 18px; font-weight: 600; }
    .sub { color: var(--muted); font-size: 13px; margin-top: 2px; }
    .cmd-bar {
      display: flex;
      gap: 8px;
      flex-wrap: wrap;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
    }
    .cmd {
      background: #0b0e13;
      border: 1px solid var(--border);
      padding: 6px 10px;
      border-radius: 6px;
      color: #c8d6eb;
    }
    main {
      max-width: 1400px;
      margin: 0 auto;
      padding: 20px 24px 36px;
      display: grid;
      gap: 20px;
    }
    .stats {
      display: grid;
      grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
      gap: 12px;
    }
    .card {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 14px 16px;
    }
    .card-label { font-size: 12px; color: var(--muted); }
    .card-val { font-size: 22px; font-weight: 600; margin-top: 4px; }
    .grid {
      display: grid;
      grid-template-columns: 320px 1fr;
      gap: 16px;
      align-items: start;
    }
    @media (max-width: 900px) {
      .grid { grid-template-columns: 1fr; }
    }
    .filelist {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 8px;
      max-height: 540px;
      overflow: auto;
      padding: 8px;
    }
    .filelist a {
      display: block;
      padding: 5px 8px;
      border-radius: 5px;
      color: var(--muted);
      text-decoration: none;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .filelist a:hover { background: #1e2532; color: var(--text); }
    .filelist a.active { background: #223456; color: #ffffff; }
    .viewer {
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 8px;
      overflow: hidden;
    }
    .viewer-head {
      padding: 10px 14px;
      border-bottom: 1px solid var(--border);
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 13px;
      display: flex;
      justify-content: space-between;
      color: #c8d6eb;
    }
    pre {
      margin: 0;
      padding: 14px;
      max-height: 496px;
      overflow: auto;
      font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
      font-size: 12px;
      line-height: 1.45;
      background: #0b0e13;
      color: #d6e1f2;
    }
    table {
      width: 100%;
      border-collapse: collapse;
      font-size: 13px;
      background: var(--panel);
      border: 1px solid var(--border);
      border-radius: 8px;
      overflow: hidden;
    }
    th, td {
      text-align: left;
      padding: 10px 12px;
      border-bottom: 1px solid var(--border);
      vertical-align: top;
    }
    th { background: #1c222e; font-weight: 600; color: #c8d6eb; }
    td.refs { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 12px; color: var(--muted); }
  </style>
</head>
<body>
  <header>
    <div>
      <h1>LegacyOS / amd64 — Rust Kernel Workspace</h1>
      <div class="sub">Bare-metal x86_64 kernel, WayLegacy compositor &amp; .kl/.rpkg driver tree (build locally for QEMU/VirtualBox/bare-metal)</div>
    </div>
    <div class="cmd-bar">
      <span class="cmd">./scripts/build-os.sh</span>
      <span class="cmd">./scripts/make-iso.sh</span>
      <span class="cmd">./scripts/run-vbox.sh</span>
    </div>
  </header>
  <main>
    <section class="stats">
      <div class="card"><div class="card-label">Workspace Crates</div><div class="card-val">${members.length}</div></div>
      <div class="card"><div class="card-label">Hardware Drivers (.kl)</div><div class="card-val">${drivers.length}</div></div>
      <div class="card"><div class="card-label">Core Libraries</div><div class="card-val">${libs.length}</div></div>
      <div class="card"><div class="card-label">Indexed Source Files</div><div class="card-val">${sourceFiles.length}</div></div>
    </section>

    <section class="grid">
      <nav class="filelist" aria-label="Workspace Files">
        ${sourceFiles
          .map(
            (f) =>
              `<a href="/?file=${encodeURIComponent(f)}" class="${f === activeFile ? 'active' : ''}">${escapeHtml(f)}</a>`,
          )
          .join('\n        ')}
      </nav>
      <div class="viewer">
        <div class="viewer-head">
          <span>${escapeHtml(activeFile)}</span>
          <span>${fileContent.split('\n').length} lines</span>
        </div>
        <pre>${escapeHtml(fileContent)}</pre>
      </div>
    </section>

    <section>
      <table>
        <thead>
          <tr><th>Subsystem</th><th>Status Summary</th><th>Files</th></tr>
        </thead>
        <tbody>
          ${auditRows
            .map(
              (r) =>
                `<tr><td><strong>${escapeHtml(r.subsystem)}</strong></td><td>${escapeHtml(r.after)}</td><td class="refs">${escapeHtml(r.refs)}</td></tr>`,
            )
            .join('\n          ')}
        </tbody>
      </table>
    </section>
  </main>
</body>
</html>`;
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url || '/', `http://localhost:${PORT}`);
  if (url.pathname === '/health') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ ok: true }));
    return;
  }
  const fileParam = url.searchParams.get('file') || 'AUDIT.md';
  const html = renderPage(fileParam);
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(html);
});

server.listen(PORT, '0.0.0.0', () => {
  console.log(`LegacyOS workspace preview listening on http://0.0.0.0:${PORT}`);
});

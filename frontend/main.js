const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let current = null;          // { path, format, entries }
let tree = null;             // 根目录树
let cwd = [];                // 当前所在的目录段数组
let selectedNames = new Set(); // 选中的条目完整路径（文件：完整条目名；文件夹：目录路径）
let anchorName = null;       // shift 连选的锚点
let currentRows = [];        // 当前已渲染到 DOM 的行 [{ full, isDir, el }]（虚拟滚动下仅为可见窗口）
let displayItems = [];       // 当前目录过滤+排序后的全部条目（虚拟滚动数据源）
let searchText = '';
let navHistory = [];
let navIndex = -1;
let viewMode = 'details'; // 'details' | 'grid'

// 大列表渲染参数：详细信息按固定行高做虚拟滚动，图标视图分批追加
const ROW_HEIGHT = 30;
const GRID_BATCH = 200;
let detailsSpacer = null;
let detailsRangeStart = -1;
let detailsRangeEnd = -1;
let gridRendered = 0;
let listScrollScheduled = false;

// 每种扩展名对应的中文类型名
const EXT_TYPE = {
  pdf: 'PDF 文档',
  txt: '文本文档', log: '日志文件', md: 'Markdown 文档', markdown: 'Markdown 文档',
  html: 'HTML 网页', htm: 'HTML 网页', css: 'CSS 样式表',
  doc: 'Word 文档', docx: 'Word 文档', rtf: 'RTF 文档',
  xls: 'Excel 工作表', xlsx: 'Excel 工作表', csv: 'CSV 表格',
  ppt: 'PowerPoint 演示文稿', pptx: 'PowerPoint 演示文稿',
  js: 'JavaScript 文件', ts: 'TypeScript 文件', jsx: 'React 组件', tsx: 'React 组件',
  json: 'JSON 文件', xml: 'XML 文件', yaml: 'YAML 文件', yml: 'YAML 文件',
  png: 'PNG 图像', jpg: 'JPG 图像', jpeg: 'JPEG 图像', gif: 'GIF 图像',
  bmp: 'BMP 位图', webp: 'WebP 图像', svg: 'SVG 矢量图', ico: '图标文件',
  mp3: 'MP3 音频', wav: 'WAV 音频', flac: 'FLAC 音频', aac: 'AAC 音频',
  mp4: 'MP4 视频', avi: 'AVI 视频', mkv: 'MKV 视频', mov: 'MOV 视频',
  zip: 'ZIP 压缩包', '7z': '7-Zip 压缩包', rar: 'RAR 压缩包',
  tar: 'TAR 归档', gz: 'GZip 压缩', tgz: 'TAR.GZ 归档',
  exe: '应用程序', dll: '动态链接库', psd: 'Photoshop 文件',
  py: 'Python 脚本', rs: 'Rust 源文件', c: 'C 源文件', h: 'C 头文件', cpp: 'C++ 源文件',
  java: 'Java 源文件', go: 'Go 源文件', sh: 'Shell 脚本', bat: '批处理脚本',
};

// 图标类别规则：按顺序匹配，决定图标底色（CSS 类）
const ICON_RULES = [
  { cls: 'f-pdf', exts: ['pdf'] },
  { cls: 'f-img', exts: ['png', 'jpg', 'jpeg', 'gif', 'bmp', 'webp', 'svg', 'ico', 'tif', 'tiff'] },
  { cls: 'f-md', exts: ['md', 'markdown', 'mdx'] },
  { cls: 'f-web', exts: ['html', 'htm', 'xhtml', 'css', 'scss', 'less'] },
  { cls: 'f-txt', exts: ['txt', 'log', 'nfo'] },
  { cls: 'f-doc', exts: ['doc', 'docx', 'rtf', 'odt'] },
  { cls: 'f-xls', exts: ['xls', 'xlsx', 'csv', 'ods'] },
  { cls: 'f-ppt', exts: ['ppt', 'pptx', 'odp'] },
  { cls: 'f-data', exts: ['json', 'xml', 'yaml', 'yml', 'toml', 'ini', 'conf', 'cfg'] },
  { cls: 'f-code', exts: ['js', 'mjs', 'cjs', 'ts', 'jsx', 'tsx', 'py', 'rs', 'c', 'h', 'cpp', 'hpp', 'cc', 'java', 'go', 'cs', 'php', 'rb', 'sh', 'bash', 'bat', 'ps1', 'sql', 'vue', 'swift', 'kt'] },
  { cls: 'f-audio', exts: ['mp3', 'wav', 'flac', 'aac', 'ogg', 'm4a', 'wma'] },
  { cls: 'f-video', exts: ['mp4', 'avi', 'mov', 'mkv', 'wmv', 'flv', 'webm', 'm4v'] },
  { cls: 'f-zip', exts: ['zip', '7z', 'rar', 'tar', 'gz', 'tgz', 'bz2', 'xz', 'zst'] },
];

function setStatus(msg, type = '') {
  const s = $('status');
  s.textContent = msg;
  s.className = type;
}

function fmtSize(n) {
  if (n === undefined || n === null) return '';
  if (n === 0) return '0 KB';
  const units = ['B', 'KB', 'MB', 'GB'];
  let i = 0; let v = n;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}

function fileKind(name, isDir) {
  if (isDir) return { cls: 'f-dir', label: '', type: '文件夹' };
  const base = (name.split(/[\\/]/).pop() || name);
  const ext = base.includes('.') ? base.split('.').pop().toLowerCase() : '';
  const type = EXT_TYPE[ext] || (ext ? ext.toUpperCase() + ' 文件' : '文件');
  const label = ext ? ext.toUpperCase().slice(0, 4) : 'FILE';
  const rule = ICON_RULES.find(r => r.exts.includes(ext));
  return { cls: rule ? rule.cls : 'f-def', label, type };
}

function splitPath(name) {
  return name.replace(/\\/g, '/').split('/').filter(Boolean);
}

const collator = new Intl.Collator('zh-CN');
const newFolder = () => ({ dirs: new Map(), files: [], size: 0 });

// 建树时累计目录大小，统一路径分隔符。
function buildTree(entries) {
  const root = newFolder();
  for (const e of entries) {
    e.name = e.name.replace(/\\/g, '/');
    const parts = e.name.split('/').filter(Boolean);
    if (!parts.length) continue;
    let node = root;
    const size = e.isDir ? 0 : (e.size || 0);
    node.size += size;
    const depth = e.isDir ? parts.length : parts.length - 1;
    for (let i = 0; i < depth; i++) {
      const p = parts[i];
      if (!node.dirs.has(p)) node.dirs.set(p, newFolder());
      node = node.dirs.get(p);
      node.size += size;
    }
    if (!e.isDir) node.files.push(e);
  }
  return root;
}

function nodeAt(path) {
  let node = tree;
  for (const p of path) {
    node = node.dirs.get(p);
    if (!node) return tree;
  }
  return node;
}

function navigate(path, record = true) {
  cwd = path.slice();
  selectedNames.clear();
  anchorName = null;
  if (record) {
    navHistory = navHistory.slice(0, navIndex + 1);
    navHistory.push(cwd.slice());
    navIndex = navHistory.length - 1;
  }
  render();
}

function goBack() { if (navIndex > 0) { navIndex--; navigate(navHistory[navIndex], false); } }
function goForward() { if (navIndex < navHistory.length - 1) { navIndex++; navigate(navHistory[navIndex], false); } }
function goUp() { if (cwd.length) navigate(cwd.slice(0, -1)); }

function mkCrumb(text, depth) {
  const b = document.createElement('button');
  b.className = 'crumb' + (depth === cwd.length ? ' current' : '');
  b.textContent = text;
  b.onclick = () => navigate(cwd.slice(0, depth));
  return b;
}

function renderBreadcrumb() {
  const bc = $('breadcrumb');
  bc.innerHTML = '';
  const rootName = current ? (splitPath(current.path).pop() || '压缩包') : '压缩包';
  bc.appendChild(mkCrumb(rootName, 0));
  cwd.forEach((p, i) => {
    const s = document.createElement('span');
    s.className = 'crumb-sep';
    s.textContent = '›';
    bc.appendChild(s);
    bc.appendChild(mkCrumb(p, i + 1));
  });
}

// 导航树按压缩包构建一次，滚动时只渲染可见区。
let navTreeSource = null;
let navFolders = [];
let navStart = -1;
let navEnd = -1;
let navActive = null;

function renderNav() {
  if (!tree || !current) return;
  if (navTreeSource !== tree) {
    navTreeSource = tree;
    navFolders = [];
    const stack = [{ node: tree, name: splitPath(current.path).pop(), parent: null, depth: 0 }];
    while (stack.length) {
      const folder = stack.pop();
      navFolders.push(folder);
      const children = [...folder.node.dirs].sort((a, b) => collator.compare(b[0], a[0]));
      for (const [name, node] of children) {
        stack.push({ node, name, parent: folder, depth: folder.depth + 1 });
      }
    }
    navStart = navEnd = -1;
    $('navTree').style.height = navFolders.length * ROW_HEIGHT + 'px';
    $('navTree').parentElement.scrollTop = 0;
  }
  renderNavWindow();
}

function renderNavWindow() {
  const t = $('navTree');
  const pane = t.parentElement;
  const start = Math.max(0, Math.floor(pane.scrollTop / ROW_HEIGHT) - 8);
  const end = Math.min(navFolders.length, Math.ceil((pane.scrollTop + pane.clientHeight) / ROW_HEIGHT) + 8);
  const active = nodeAt(cwd);
  if (navStart === start && navEnd === end && navActive === active) return;
  navStart = start;
  navEnd = end;
  navActive = active;
  const frag = document.createDocumentFragment();
  for (let i = start; i < end; i++) {
    const folder = navFolders[i];
    const el = document.createElement('div');
    el.className = 'nav-item' + (folder.node === active ? ' active' : '');
    el.style.top = (i * ROW_HEIGHT) + 'px';
    el.style.paddingLeft = (10 + folder.depth * 14) + 'px';
    el.innerHTML = '<span class="ni"></span><span></span>';
    el.lastChild.textContent = folder.name;
    el.lastChild.title = folder.name;
    el.onclick = () => {
      const path = [];
      for (let f = folder; f.parent; f = f.parent) path.push(f.name);
      navigate(path.reverse());
    };
    frag.appendChild(el);
  }
  t.replaceChildren(frag);
}

// ---------- 选择逻辑（单击 / Ctrl / Shift / Ctrl+A） ----------
function refreshSelectionUI() {
  currentRows.forEach(r => {
    r.el.classList.toggle('selected', selectedNames.has(r.full));
  });
  const n = selectedNames.size;
  $('selInfo').textContent = n ? `选中 ${n} 个项目` : '';
  updatePreview();
}

// ---------- 右侧预览 / 空格放大 ----------
let previewKey = null;
let previewData = null; // { kind, content, truncated }
let previewSeq = 0;

function hidePreview() {
  $('previewPane').hidden = true;
  previewKey = null;
  previewData = null;
  previewSeq++;
  $('previewModal').hidden = true;
  $('previewBody').innerHTML = '';
}

function assetUrl(p) {
  try {
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.convertFileSrc) {
      return window.__TAURI__.core.convertFileSrc(p);
    }
    if (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.convertFileSrc) {
      return window.__TAURI_INTERNALS__.convertFileSrc(p);
    }
  } catch (_) { /* ignore */ }
  return p;
}

function columnName(index) {
  let n = index + 1;
  let s = '';
  while (n > 0) {
    const r = (n - 1) % 26;
    s = String.fromCharCode(65 + r) + s;
    n = Math.floor((n - 1) / 26);
  }
  return s;
}

function renderTablePreview(container, sheets, isModal) {
  for (const sheet of sheets) {
    const wrap = document.createElement('div');
    wrap.className = 'sheet-wrap' + (isModal ? ' modal' : '');
    const title = document.createElement('div');
    title.className = 'sheet-name';
    title.textContent = sheet.name || '工作表';
    wrap.appendChild(title);

    const rows = Array.isArray(sheet.rows) ? sheet.rows : [];
    let cols = 0;
    for (const row of rows) {
      if (Array.isArray(row) && row.length > cols) cols = row.length;
    }
    if (!rows.length || cols === 0) {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '空工作表';
      wrap.appendChild(note);
      container.appendChild(wrap);
      continue;
    }

    const scroll = document.createElement('div');
    scroll.className = 'sheet-scroll';
    const table = document.createElement('table');
    table.className = 'sheet-table';

    const thead = document.createElement('thead');
    const headRow = document.createElement('tr');
    const corner = document.createElement('th');
    corner.className = 'row-head corner';
    headRow.appendChild(corner);
    for (let c = 0; c < cols; c++) {
      const th = document.createElement('th');
      th.className = 'col-head';
      th.textContent = columnName(c);
      headRow.appendChild(th);
    }
    thead.appendChild(headRow);
    table.appendChild(thead);

    const tbody = document.createElement('tbody');
    rows.forEach((row, r) => {
      const tr = document.createElement('tr');
      const rn = document.createElement('th');
      rn.className = 'row-head';
      rn.textContent = String(r + 1);
      tr.appendChild(rn);
      for (let c = 0; c < cols; c++) {
        const value = Array.isArray(row) && row[c] != null ? String(row[c]) : '';
        const td = document.createElement('td');
        td.textContent = value;
        if (value) td.title = value;
        if (/^-?\d+(\.\d+)?$/.test(value.trim())) td.className = 'num';
        tr.appendChild(td);
      }
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    scroll.appendChild(table);
    wrap.appendChild(scroll);
    if (sheet.truncated) {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '此工作表内容较多，仅显示前一部分';
      wrap.appendChild(note);
    }
    container.appendChild(wrap);
  }
}

function fillPreviewContent(container, isModal) {
  container.innerHTML = '';
  if (!previewData) return;
  if (previewData.kind === 'image') {
    const img = document.createElement('img');
    img.className = isModal ? 'preview-modal-img' : 'preview-img';
    img.src = previewData.content;
    container.appendChild(img);
  } else if (previewData.kind === 'audio') {
    const audio = document.createElement('audio');
    audio.controls = true;
    audio.className = isModal ? 'preview-modal-audio' : 'preview-audio';
    audio.src = assetUrl(previewData.content);
    audio.addEventListener('error', () => {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '无法播放：编码可能不受支持';
      container.appendChild(note);
    });
    container.appendChild(audio);
  } else if (previewData.kind === 'video') {
    const video = document.createElement('video');
    video.controls = true;
    video.className = isModal ? 'preview-modal-video' : 'preview-video';
    video.src = assetUrl(previewData.content);
    video.addEventListener('error', () => {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '无法播放：编码可能不受支持';
      container.appendChild(note);
    });
    container.appendChild(video);
  } else if (previewData.kind === 'pdf') {
    const iframe = document.createElement('iframe');
    iframe.className = isModal ? 'preview-modal-pdf' : 'preview-pdf';
    iframe.src = assetUrl(previewData.content);
    container.appendChild(iframe);
  } else if (previewData.kind === 'table') {
    let sheets = [];
    try { sheets = JSON.parse(previewData.content || '[]'); } catch (_) { sheets = []; }
    if (Array.isArray(sheets) && sheets.length) {
      renderTablePreview(container, sheets, isModal);
      if (previewData.truncated) {
        const note = document.createElement('div');
        note.className = 'preview-note';
        note.textContent = '表格内容较多，仅显示前一部分';
        container.appendChild(note);
      }
    } else {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '无法显示表格内容';
      container.appendChild(note);
    }
  } else if (previewData.kind === 'text') {
    const pre = document.createElement('pre');
    pre.className = isModal ? 'preview-modal-text' : 'preview-text';
    pre.textContent = previewData.content;
    container.appendChild(pre);
    if (previewData.truncated) {
      const note = document.createElement('div');
      note.className = 'preview-note';
      note.textContent = '内容过长，仅显示前一部分';
      container.appendChild(note);
    }
  } else {
    const note = document.createElement('div');
    note.className = 'preview-note';
    note.textContent = previewData.content || '暂不支持预览此类型文件';
    container.appendChild(note);
  }
}

function renderPreviewBody() {
  fillPreviewContent($('previewBody'), false);
  if (!$('previewModal').hidden) renderModalBody();
}

function renderModalBody() {
  fillPreviewContent($('previewModalBody'), true);
}

function openQuickPreview() {
  if (!previewData || selectedNames.size !== 1) return;
  const full = [...selectedNames][0];
  $('previewModalTitle').textContent = splitPath(full).pop();
  renderModalBody();
  $('previewModal').hidden = false;
}

function closeQuickPreview() {
  $('previewModal').hidden = true;
}

async function updatePreview() {
  if (!current || selectedNames.size !== 1) {
    hidePreview();
    return;
  }
  const full = [...selectedNames][0];
  const row = directoryCache.byName.get(full);
  const isDir = row?.isDir;
  const displayName = splitPath(full).pop();
  const pane = $('previewPane');
  pane.hidden = false;
  $('previewTitle').textContent = displayName;

  if (isDir) {
    const node = nodeAt(splitPath(full));
    const cnt = node ? node.dirs.size + node.files.size : 0;
    $('previewMeta').textContent = `文件夹 · ${cnt} 个项目`;
    $('previewBody').innerHTML = '<div class="preview-note">文件夹没有内容预览</div>';
    previewKey = null;
    previewData = null;
    previewSeq++;
    return;
  }

  const entry = row?.entry;
  $('previewMeta').textContent = entry
    ? `${fileKind(displayName, false).type} · ${fmtSize(entry.size)}`
    : '';

  const key = current.path + '|' + full;
  if (previewKey === key) return;
  previewKey = key;
  previewData = null;
  const seq = ++previewSeq;
  $('previewBody').innerHTML = '<div class="preview-note">正在加载预览…</div>';
  try {
    const info = await invoke('preview_file', { path: current.path, name: full });
    if (seq !== previewSeq) return;
    previewData = info;
    renderPreviewBody();
  } catch (e) {
    if (seq !== previewSeq) return;
    previewKey = null;
    const body = $('previewBody');
    body.innerHTML = '<div class="preview-note"></div>';
    body.firstChild.textContent = '无法预览：' + e;
  }
}

function applyRowSelection(full, e) {
  if (e.shiftKey && anchorName) {
    const a = displayItems.findIndex(r => r.full === anchorName);
    const b = displayItems.findIndex(r => r.full === full);
    if (a >= 0 && b >= 0) {
      const lo = Math.min(a, b), hi = Math.max(a, b);
      selectedNames.clear();
      for (let i = lo; i <= hi; i++) selectedNames.add(displayItems[i].full);
      refreshSelectionUI();
      return;
    }
  }
  if (e.ctrlKey || e.metaKey) {
    if (selectedNames.has(full)) selectedNames.delete(full);
    else selectedNames.add(full);
    anchorName = full;
    refreshSelectionUI();
    return;
  }
  // 普通点击：点在已选中的多选项上时保留选择，方便直接拖走整组
  if (!selectedNames.has(full)) {
    selectedNames.clear();
    selectedNames.add(full);
  }
  anchorName = full;
  refreshSelectionUI();
}

// ---------- 拖出解压 ----------
let dragCandidate = null; // { full, x, y }
let dragStarted = false;

function maybeStartDrag(file, e) {
  if (!dragCandidate || dragStarted) return;
  if ((e.buttons & 1) === 0) { dragCandidate = null; return; }
  const dx = e.clientX - dragCandidate.x;
  const dy = e.clientY - dragCandidate.y;
  if (dx * dx + dy * dy < 25) return;
  dragStarted = true;
  dragCandidate = null;

  if (!selectedNames.has(file)) {
    selectedNames.clear();
    selectedNames.add(file);
    anchorName = file;
    refreshSelectionUI();
  }
  const names = [...selectedNames];
  if (!current || names.length === 0) return;
  setStatus(`正在准备拖出 ${names.length} 个项目…`);
  invoke('drag_out', { path: current.path, names })
    .then(() => setStatus('拖到目标位置（资源管理器 / 桌面）松手即可解压', 'ok'))
    .catch((err) => setStatus('拖出失败：' + err, 'err'));
}

window.addEventListener('mousemove', (e) => {
  if (!dragCandidate || dragStarted) return;
  if (!dragCandidate.full) return;
  maybeStartDrag(dragCandidate.full, e);
});
window.addEventListener('mouseup', () => {
  dragCandidate = null;
  dragStarted = false;
});

document.addEventListener('keydown', (e) => {
  const tag = (e.target && e.target.tagName || '').toLowerCase();
  if (tag === 'input' || tag === 'textarea') return;

  if (e.key === 'Escape') {
    if (!$('ctxMenu').hidden) {
      hideContextMenu();
      return;
    }
    if (!$('previewModal').hidden) {
      closeQuickPreview();
      return;
    }
    selectedNames.clear();
    anchorName = null;
    refreshSelectionUI();
    return;
  }
  if (e.key === ' ' || e.code === 'Space') {
    if (!$('previewModal').hidden) {
      e.preventDefault();
      closeQuickPreview();
      return;
    }
    if (previewData && selectedNames.size === 1) {
      e.preventDefault();
      openQuickPreview();
    }
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a' && current) {
    e.preventDefault();
    selectedNames.clear();
    displayItems.forEach(r => selectedNames.add(r.full));
    refreshSelectionUI();
  }
});

function attachItemEvents(el, full, displayName, isDir) {
  el.addEventListener('mousedown', (e) => {
    if (e.button !== 0) return;
    dragCandidate = { full, x: e.clientX, y: e.clientY };
    dragStarted = false;
    applyRowSelection(full, e);
  });
  el.addEventListener('contextmenu', (e) => {
    e.preventDefault();
    if (!selectedNames.has(full)) {
      selectedNames.clear();
      selectedNames.add(full);
      anchorName = full;
      refreshSelectionUI();
    }
    showContextMenu(e.clientX, e.clientY);
  });
  if (isDir) {
    el.addEventListener('dblclick', () => navigate(cwd.concat(displayName)));
  } else {
    el.addEventListener('dblclick', () => openEntry(full));
  }
}

// ---------- 右键菜单 / 修改压缩包 ----------
function hideContextMenu() {
  $('ctxMenu').hidden = true;
}

function showContextMenu(x, y) {
  const menu = $('ctxMenu');
  menu.hidden = false;
  const w = menu.offsetWidth || 120;
  const h = menu.offsetHeight || 34;
  menu.style.left = Math.min(x, window.innerWidth - w - 4) + 'px';
  menu.style.top = Math.min(y, window.innerHeight - h - 4) + 'px';
}

async function reloadArchive() {
  if (!current) return;
  const savedCwd = cwd.slice();
  const info = await invoke('open_archive', { path: current.path });
  current = info;
  tree = buildTree(info.entries);
  let node = tree;
  let ok = true;
  for (const seg of savedCwd) {
    node = node.dirs.get(seg);
    if (!node) { ok = false; break; }
  }
  cwd = ok ? savedCwd : [];
  if (!ok) {
    navHistory = [[]];
    navIndex = 0;
  }
  selectedNames.clear();
  anchorName = null;
  render();
}

async function removeSelectedFromArchive() {
  hideContextMenu();
  if (!current || selectedNames.size === 0) return;
  const names = [...selectedNames];
  setStatus(`正在从压缩包移除 ${names.length} 个项目…`);
  try {
    await invoke('remove_from_archive', { path: current.path, names });
    selectedNames.clear();
    anchorName = null;
    await reloadArchive();
    setStatus(`已移除 ${names.length} 个项目`, 'ok');
  } catch (e) {
    setStatus('移除失败：' + e, 'err');
  }
}

function isArchivePath(p) {
  return /\.(zip|7z|tar|tgz|gz|bz2|xz|zst)$/i.test(p);
}

async function addFilesToArchive(paths) {
  if (!current) return;
  setStatus(`正在添加到压缩包（${paths.length} 个项目）…`);
  try {
    const dir = cwd.join('/');
    await invoke('add_to_archive', { path: current.path, dir, sources: paths });
    await reloadArchive();
    setStatus(`已添加 ${paths.length} 个项目`, 'ok');
  } catch (e) {
    setStatus('添加失败：' + e, 'err');
  }
}

async function handleDroppedFiles(paths) {
  if (!paths || paths.length === 0) return;
  if (current) {
    if (paths.length === 1 && isArchivePath(paths[0])) {
      openArchive(paths[0]);
    } else {
      addFilesToArchive(paths);
    }
  } else {
    openArchive(paths[0]);
  }
}

function makeRow(full, displayName, date, type, size, packed, isDir) {
  const k = fileKind(displayName, isDir);
  const row = window.DuckRender.createFileRow(document, {
    selected: selectedNames.has(full),
    iconClass: k.cls,
    iconLabel: k.label,
    displayName,
    date,
    type: type ?? k.type,
    size,
    packed,
  });
  attachItemEvents(row, full, displayName, isDir);
  return row;
}

function makeGridItem(full, displayName, isDir) {
  const k = fileKind(displayName, isDir);
  const item = window.DuckRender.createGridItem(document, {
    selected: selectedNames.has(full),
    iconClass: k.cls,
    iconLabel: k.label,
    displayName,
  });
  attachItemEvents(item, full, displayName, isDir);
  return item;
}

let sortKey = 'name'; // name | date | type | size | packed
let sortDir = 'asc';  // asc | desc

function sortCompare(a, b) {
  if (a.isDir !== b.isDir) return a.isDir ? -1 : 1; // 文件夹始终在前
  let r = 0;
  if (sortKey === 'date') {
    r = (a.dateRaw || '').localeCompare(b.dateRaw || '');
  } else if (sortKey === 'type') {
    r = collator.compare(a.type, b.type);
  } else if (sortKey === 'size') {
    r = a.sizeNum - b.sizeNum;
  } else if (sortKey === 'packed') {
    r = a.packedNum - b.packedNum;
  } else {
    r = collator.compare(a.display, b.display);
  }
  if (r === 0 && sortKey !== 'name') r = collator.compare(a.display, b.display);
  return sortDir === 'asc' ? r : -r;
}

function updateSortIndicators() {
  document.querySelectorAll('.sort-btn').forEach(btn => {
    const active = btn.dataset.sort === sortKey;
    btn.classList.toggle('active', active);
    const arrow = btn.querySelector('.sort-arrow');
    if (arrow) arrow.textContent = active ? (sortDir === 'asc' ? '▲' : '▼') : '';
  });
}

// 只缓存当前目录。切换视图和搜索复用已排序的条目，换包或修改后节点会改变。
let directoryCache = null;

function buildDisplayItems(node) {
  if (directoryCache?.node !== node) {
    const items = [];
    const byName = new Map();
    for (const [name, child] of node.dirs) {
      const full = cwd.concat(name).join('/');
      const item = { display: name, full, isDir: true, type: '文件夹',
        sizeNum: child.size, packedNum: 0, search: name.toLowerCase() };
      items.push(item);
      byName.set(full, item);
    }
    for (const entry of node.files) {
      const full = entry.name;
      const display = full.slice(full.lastIndexOf('/') + 1);
      const item = { display, full, entry, isDir: false, dateRaw: entry.date,
        sizeNum: entry.size || 0, packedNum: entry.compressedSize || 0, search: full.toLowerCase() };
      items.push(item);
      byName.set(full, item);
    }
    directoryCache = { node, items, byName };
  }
  const cache = directoryCache;
  if (cache.key !== sortKey || cache.dir !== sortDir) {
    if (sortKey === 'type') {
      for (const item of cache.items) item.type ??= fileKind(item.display, false).type;
    }
    cache.items.sort(sortCompare);
    cache.key = sortKey;
    cache.dir = sortDir;
  }
  return searchText ? cache.items.filter(it => it.search.includes(searchText)) : cache.items;
}

function appendDetailsRows(start, end, previous) {
  const frag = document.createDocumentFragment();
  for (let i = start; i < end; i++) {
    const it = displayItems[i];
    const existing = previous.get(i);
    if (existing) {
      currentRows.push(existing);
      previous.delete(i);
      continue;
    }
    const row = makeRow(it.full, it.display, it.isDir ? '' : (it.dateRaw || '—'),
      it.type, fmtSize(it.sizeNum), it.isDir ? '' : fmtSize(it.packedNum), it.isDir);
    row.style.position = 'absolute';
    row.style.top = (i * ROW_HEIGHT) + 'px';
    row.style.left = '0';
    row.style.right = '0';
    currentRows.push({ index: i, full: it.full, isDir: it.isDir, el: row });
    frag.appendChild(row);
  }
  detailsSpacer.appendChild(frag);
}

// 详细信息视图：固定行高虚拟滚动，DOM 中只保留可视区附近的行
function renderDetailsView() {
  const body = $('listBody');
  body.innerHTML = '';
  body.scrollTop = 0;
  currentRows = [];
  detailsRangeStart = -1;
  detailsRangeEnd = -1;
  detailsSpacer = document.createElement('div');
  detailsSpacer.className = 'list-spacer';
  detailsSpacer.style.height = (displayItems.length * ROW_HEIGHT) + 'px';
  body.appendChild(detailsSpacer);
  if (displayItems.length === 0) return;
  renderDetailsWindow();
}

function renderDetailsWindow() {
  if (!detailsSpacer) return;
  const body = $('listBody');
  const viewport = body.clientHeight || 600;
  const overscan = 8;
  const start = Math.max(0, Math.floor(body.scrollTop / ROW_HEIGHT) - overscan);
  const end = Math.min(displayItems.length, Math.ceil((body.scrollTop + viewport) / ROW_HEIGHT) + overscan);
  if (start === detailsRangeStart && end === detailsRangeEnd) return;
  detailsRangeStart = start;
  detailsRangeEnd = end;
  const previous = new Map(currentRows.map(r => [r.index, r]));
  currentRows = [];
  appendDetailsRows(start, end, previous);
  for (const r of previous.values()) r.el.remove();
}

function appendGridBatch() {
  if (gridRendered >= displayItems.length) return;
  const body = $('listBody');
  const end = Math.min(displayItems.length, gridRendered + GRID_BATCH);
  const frag = document.createDocumentFragment();
  for (let i = gridRendered; i < end; i++) {
    const it = displayItems[i];
    const el = makeGridItem(it.full, it.display, it.isDir);
    currentRows.push({ full: it.full, isDir: it.isDir, el });
    frag.appendChild(el);
  }
  gridRendered = end;
  body.appendChild(frag);
}

// 图标视图：先渲染一批，滚动接近底部时再追加下一批
function renderGridView() {
  const body = $('listBody');
  body.innerHTML = '';
  body.scrollTop = 0;
  currentRows = [];
  gridRendered = 0;
  appendGridBatch();
}

function renderList() {
  const body = $('listBody');
  const isGrid = viewMode === 'grid';
  body.classList.toggle('grid-view', isGrid);
  const head = document.querySelector('.list-head');
  if (head) head.hidden = isGrid;

  if (!current) {
    displayItems = [];
    body.innerHTML = '';
    currentRows = [];
    detailsSpacer = null;
    updateSortIndicators();
    return;
  }
  displayItems = buildDisplayItems(nodeAt(cwd));
  if (isGrid) {
    detailsSpacer = null;
    renderGridView();
  } else {
    renderDetailsView();
  }
  updateSortIndicators();
  refreshSelectionUI();
}

function onListScroll() {
  if (listScrollScheduled) return;
  listScrollScheduled = true;
  requestAnimationFrame(() => {
    listScrollScheduled = false;
    if (!current) return;
    if (viewMode === 'details') {
      renderDetailsWindow();
    } else {
      const body = $('listBody');
      if (body.scrollTop + body.clientHeight >= body.scrollHeight - 400) {
        appendGridBatch();
      }
    }
  });
}
$('listBody').addEventListener('scroll', onListScroll);
$('navTree').parentElement.addEventListener('scroll', () => {
  if (current) renderNavWindow();
});
window.addEventListener('resize', () => {
  if (current) renderNavWindow();
  onListScroll();
});

function render() {
  $('empty').hidden = !!current;
  $('smartExtractBtn').disabled = !current;
  $('backBtn').disabled = navIndex <= 0;
  $('fwdBtn').disabled = navIndex >= navHistory.length - 1;
  $('upBtn').disabled = !cwd.length;

  renderBreadcrumb();
  renderNav();
  renderList();

  const node = current ? nodeAt(cwd) : null;
  const count = node ? node.dirs.size + node.files.length : 0;
  $('itemInfo').textContent = current ? `${count} 个项目` : '';
}

async function openArchive(path) {
  if (!path) return;
  setStatus('正在读取压缩包条目…');
  try {
    const info = await invoke('open_archive', { path });
    current = info;
    tree = buildTree(info.entries);
    cwd = [];
    selectedNames.clear();
    anchorName = null;
    searchText = '';
    $('searchInput').value = '';
    navHistory = [[]];
    navIndex = 0;
    render();
    setStatus(`已打开 ${info.entries.length} 个项目`, 'ok');
  } catch (e) {
    setStatus('打开失败：' + e, 'err');
  }
}

async function openEntry(name) {
  if (!current) return;
  setStatus('正在打开 ' + splitPath(name).pop() + ' …');
  try {
    await invoke('open_entry', { path: current.path, name });
    setStatus('已用系统默认程序打开', 'ok');
  } catch (e) {
    setStatus('打开失败：' + e, 'err');
  }
}

let progressTimer = null;

function showProgressPanel() {
  $('progressPanel').hidden = false;
  const fill = $('progressFill');
  fill.className = 'progress-fill';
  fill.style.width = '0%';
  $('progressLabel').textContent = '正在解压…';
  $('progressPct').textContent = '';
}

function stopProgressPolling() {
  if (progressTimer) {
    clearInterval(progressTimer);
    progressTimer = null;
  }
}

function updateProgress(p) {
  const total = p.totalBytes || 0;
  const done = p.doneBytes || 0;
  const fill = $('progressFill');
  if (total > 0) {
    const pct = Math.max(0, Math.min(100, Math.floor((done / total) * 100)));
    fill.classList.remove('indeterminate');
    fill.style.width = pct + '%';
    $('progressPct').textContent = pct + '%';
  } else {
    fill.classList.add('indeterminate');
    $('progressPct').textContent = '';
  }
  if (p.current) $('progressLabel').textContent = '正在解压：' + p.current;
}

async function smartExtract() {
  if (!current || progressTimer) return;
  setStatus('正在智能解压到当前文件夹…');
  try {
    await invoke('smart_extract', { path: current.path });
  } catch (e) {
    setStatus('解压失败：' + e, 'err');
    return;
  }
  showProgressPanel();
  progressTimer = setInterval(async () => {
    try {
      const p = await invoke('get_progress');
      if (p.active) {
        updateProgress(p);
      } else if (p.done) {
        stopProgressPolling();
        const fill = $('progressFill');
        fill.classList.remove('indeterminate');
        if (p.error) {
          fill.classList.add('err');
          $('progressLabel').textContent = '解压失败：' + p.error;
          $('progressPct').textContent = '';
          setStatus('解压失败：' + p.error, 'err');
        } else {
          fill.style.width = '100%';
          fill.classList.add('ok');
          $('progressPct').textContent = '100%';
          const skipNote = p.skipped ? `（跳过 ${p.skipped} 个已存在或不安全的条目）` : '';
          $('progressLabel').textContent = '解压完成：' + p.target + skipNote;
          setStatus('解压完成：' + p.target + skipNote, 'ok');
        }
        setTimeout(() => { $('progressPanel').hidden = true; }, 1800);
      }
    } catch (_) {
      // 轮询出错，下次继续
    }
  }, 100);
}

$('openBtn').addEventListener('click', async () => {
  try {
    const path = await invoke('pick_archive');
    if (path) openArchive(path);
  } catch (e) {
    setStatus('选择文件失败：' + e, 'err');
  }
});
$('smartExtractBtn').addEventListener('click', smartExtract);
$('backBtn').addEventListener('click', goBack);
$('fwdBtn').addEventListener('click', goForward);
$('upBtn').addEventListener('click', goUp);
// 搜索输入按动画帧合并，连续快速输入时不会每个按键都重建一次列表
let searchFrame = 0;
$('searchInput').addEventListener('input', (e) => {
  searchText = e.target.value.toLowerCase();
  if (searchFrame) return;
  searchFrame = requestAnimationFrame(() => {
    searchFrame = 0;
    renderList();
  });
});

function setViewMode(mode) {
  if (viewMode === mode) return;
  viewMode = mode;
  $('viewDetailsBtn').classList.toggle('active', mode === 'details');
  $('viewGridBtn').classList.toggle('active', mode === 'grid');
  renderList();
}
$('viewDetailsBtn').addEventListener('click', () => setViewMode('details'));
$('viewGridBtn').addEventListener('click', () => setViewMode('grid'));
document.querySelectorAll('.sort-btn').forEach(btn => {
  btn.addEventListener('click', () => {
    const key = btn.dataset.sort;
    if (sortKey === key) {
      sortDir = sortDir === 'asc' ? 'desc' : 'asc';
    } else {
      sortKey = key;
      sortDir = 'asc';
    }
    renderList();
  });
});
$('previewModalClose').addEventListener('click', closeQuickPreview);
$('previewModal').addEventListener('click', (e) => {
  if (e.target === $('previewModal')) closeQuickPreview();
});
$('ctxRemove').addEventListener('click', removeSelectedFromArchive);
document.addEventListener('mousedown', (e) => {
  if (!(e.target && e.target.closest && e.target.closest('#ctxMenu'))) {
    hideContextMenu();
  }
});
window.addEventListener('blur', hideContextMenu);

// 先订阅再取出早到的文件。事件 API 不可用时保留轮询兜底。
async function initDropListener() {
  async function takeDroppedFiles() {
    try {
      const paths = await invoke('take_dropped_files');
      if (paths?.length) handleDroppedFiles(paths);
    } catch (err) {
      setStatus('读取拖放文件失败：' + err, 'err');
    }
  }
  try {
    await window.__TAURI__.event.listen('files-dropped', takeDroppedFiles);
  } catch (_) {
    setInterval(takeDroppedFiles, 300);
  }
  await takeDroppedFiles();
}
initDropListener();

render();

// 系统右键菜单 / 命令行启动：仅处理“打开”动作（智能解压由独立进度小窗处理）
async function initLaunchAction() {
  try {
    const action = await invoke('take_launch_action', { mode: 'open' });
    if (!action || !action.paths || !action.paths.length) return;
    await openArchive(action.paths[0]);
  } catch (_) {
    // 启动参数处理失败不影响正常使用
  }
}
initLaunchAction();

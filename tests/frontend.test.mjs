import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function loadRender() {
  const code = readFileSync(path.join(root, 'frontend', 'render.js'), 'utf8');
  const ctx = {};
  ctx.globalThis = ctx;
  vm.runInNewContext(code, ctx);
  return ctx.DuckRender;
}

function fakeDoc() {
  return {
    createElement(tag) {
      return {
        tagName: tag.toUpperCase(),
        className: '',
        children: [],
        _text: '',
        _innerHTML: undefined,
        get textContent() {
          return this._text;
        },
        set textContent(v) {
          this._text = String(v);
        },
        get innerHTML() {
          return this._innerHTML;
        },
        set innerHTML(v) {
          this._innerHTML = v;
          throw new Error('render helpers must not use innerHTML');
        },
        append(...kids) {
          this.children.push(...kids);
        },
      };
    },
  };
}

test('malicious archive filename is rendered via textContent only', () => {
  const DuckRender = loadRender();
  const evilName = '<img src=x onerror=alert(1)>.eviltag';
  const evilType = '<img src=x onerror=alert(2)> 文件';
  const evilDate = '<script>alert(3)</script>';
  const row = DuckRender.createFileRow(fakeDoc(), {
    selected: false,
    iconClass: 'f-def',
    iconLabel: '<IMG',
    displayName: evilName,
    date: evilDate,
    type: evilType,
    size: '1 KB',
    packed: '1 KB',
  });

  assert.equal(row.className, 'file-row');
  const fn = row.children[0];
  const icon = fn.children[0];
  const nameSpan = fn.children[1];
  assert.equal(icon.className, 'file-ico f-def');
  assert.equal(icon.textContent, '<IMG');
  assert.equal(nameSpan.textContent, evilName);
  assert.equal(nameSpan.children.length, 0, '文件名不应产生任何子元素');
  assert.equal(row.children[1].textContent, evilDate);
  assert.equal(row.children[2].textContent, evilType);
});

test('grid item renders malicious filename as text only', () => {
  const DuckRender = loadRender();
  const evilName = '<svg onload=alert(1)>.x';
  const item = DuckRender.createGridItem(fakeDoc(), {
    selected: true,
    iconClass: 'f-def',
    iconLabel: 'SVG',
    displayName: evilName,
  });
  assert.equal(item.className, 'grid-item selected');
  assert.equal(item.children[1].className, 'gname');
  assert.equal(item.children[1].textContent, evilName);
  assert.equal(item.children[1].children.length, 0);
});

test('main.js does not interpolate archive data into innerHTML templates', () => {
  const src = readFileSync(path.join(root, 'frontend', 'main.js'), 'utf8');
  assert.ok(!/innerHTML\s*=\s*`[^`]*\$\{/.test(src), '不应存在带插值的 innerHTML 赋值');
});

// 执行完整主脚本，使用最小 DOM 和本地 IPC 替身模拟 WebView。
function loadBrowser() {
  const ids = new Map();
  const calls = [];
  const element = () => ({
    style: {}, classList: { toggle() {} }, lastChild: {},
    parentElement: { addEventListener() {}, scrollTop: 0, clientHeight: 300 },
    clientHeight: 300, scrollTop: 0,
    append() {}, appendChild() {}, replaceChildren() {}, addEventListener() {}, remove() {},
  });
  const document = {
    createElement: element, createDocumentFragment: element,
    getElementById(id) {
      if (!ids.has(id)) ids.set(id, element());
      return ids.get(id);
    },
    querySelector() {}, querySelectorAll() { return []; }, addEventListener() {},
  };
  const window = {
    DuckRender: loadRender(), addEventListener() {},
    __TAURI__: {
      event: { async listen() {} },
      core: { async invoke(cmd) { calls.push(cmd); return null; } },
    },
  };
  const ctx = vm.createContext({ window, document, calls });
  const run = code => vm.runInContext(code, ctx);
  run(readFileSync(path.join(root, 'frontend', 'main.js'), 'utf8'));
  return run;
}

test('directory totals, filters and ordering survive cache reuse and reload', () => {
  const run = loadBrowser();
  run(`
    current = { path: 'a.zip' };
    tree = buildTree([
      { name: 'dir/sub/a', size: 12 }, { name: 'dir/b', size: 2 },
      { name: 'empty/', isDir: true }, { name: 'a.TXT', size: 7 }, { name: 'b.md', size: 3 }
    ]);
    render();
  `);
  assert.equal(run('tree.size'), 24);
  assert.equal(run("tree.dirs.get('dir').size"), 14);
  assert.equal(run("displayItems.map(i => i.display).join()"), 'dir,empty,a.TXT,b.md');
  run("const cache = directoryCache; searchText = 'txt'; renderList()");
  assert.equal(run('directoryCache === cache && displayItems.length === 1'), true);
  run("searchText = ''; sortKey = 'size'; renderList()");
  assert.equal(run("displayItems.map(i => i.display).join()"), 'empty,dir,b.md,a.TXT');
  run("sortKey = 'type'; renderList(); navigate(['dir'])");
  assert.equal(run("directoryCache.byName.get('dir/b').entry.size"), 2);
  run("tree = buildTree([{ name: 'dir/b', size: 18 }]); render()");
  assert.equal(run("directoryCache.byName.get('dir/b').entry.size"), 18);
});

test('scrolling reuses visible rows and preview requests are deduplicated', () => {
  const run = loadBrowser();
  run(`
    current = { path: 'a.zip' };
    tree = buildTree(Array.from({ length: 1000 }, (_, i) => ({ name: i + '.txt', size: i })));
    render();
    const row = currentRows[10];
    $('listBody').scrollTop = ROW_HEIGHT * 10;
    renderDetailsWindow();
  `);
  assert.equal(run('currentRows.includes(row) && currentRows.length < 30'), true);
  run("applyRowSelection(row.full, {}); refreshSelectionUI(); setViewMode('grid')");
  assert.equal(run("calls.filter(c => c === 'preview_file').length"), 1);
  assert.equal(run('currentRows.length'), 200);
  run("setViewMode('details'); applyRowSelection(displayItems[100].full, { shiftKey: true })");
  assert.equal(run('selectedNames.size'), 91);
});

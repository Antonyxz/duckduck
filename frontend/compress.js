const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
let timer = null;

function setLabel(text) {
  $('label').textContent = text;
  $('label').title = text;
}

function baseName(p) {
  return (p || '').replace(/\\/g, '/').split('/').pop() || '';
}

function displayPaths(action) {
  if (Array.isArray(action.paths) && action.paths.length) return action.paths;
  return action.path ? [action.path] : [];
}

function showError(msg) {
  if (timer) {
    clearInterval(timer);
    timer = null;
  }
  const fill = $('fill');
  fill.classList.remove('indeterminate');
  fill.classList.add('err');
  fill.style.width = '100%';
  $('pct').textContent = '';
  setLabel('压缩失败：' + msg);
  $('closeBtn').hidden = false;
}

async function quit() {
  try {
    await invoke('quit_task');
  } catch (_) {
    // 退出失败时忽略
  }
}

async function start() {
  $('closeBtn').addEventListener('click', quit);

  let action = null;
  try {
    action = await invoke('take_launch_action');
  } catch (_) {
    // ignore
  }
  const paths = displayPaths(action || {});
  if (!paths.length) {
    showError('未找到要压缩的文件或文件夹');
    return;
  }

  const mode = (action && action.mode) || 'compress-zip';
  const format = mode.includes('7z') ? '7z' : 'zip';
  const together = !mode.endsWith('-each');
  const typeLabel = format === '7z' ? '7z' : 'ZIP';
  $('file').textContent =
    paths.length > 1 ? `${paths.length} 个项目` : baseName(paths[0]) || '文件';
  const baseLabel =
    (together ? '正在压缩为 ' : '正在分别压缩为 ') + typeLabel + '…';
  setLabel(baseLabel);

  try {
    await invoke('compress_paths', { paths, format, together });
  } catch (e) {
    showError(String(e));
    return;
  }

  timer = setInterval(async () => {
    try {
      const p = await invoke('get_progress');
      if (p.active) {
        const total = p.totalBytes || 0;
        const done = p.doneBytes || 0;
        const fill = $('fill');
        if (total > 0) {
          const pct = Math.max(0, Math.min(100, Math.floor((done * 100) / total)));
          fill.classList.remove('indeterminate');
          fill.style.width = pct + '%';
          $('pct').textContent = pct + '%';
        } else {
          fill.classList.add('indeterminate');
          $('pct').textContent = '';
        }
        if ((p.totalItems || 0) > 1) {
          const idx = Math.min(p.totalItems, (p.doneItems || 0) + 1);
          const word = together ? '正在压缩' : '正在分别压缩';
          setLabel(`${word}（${idx}/${p.totalItems}）${p.item ? '：' + p.item : ''}`);
        } else if (p.current) {
          setLabel('正在压缩：' + p.current);
        }
      } else if (p.done) {
        clearInterval(timer);
        timer = null;
        const fill = $('fill');
        fill.classList.remove('indeterminate');
        if (p.error) {
          showError(p.error);
        } else {
          fill.style.width = '100%';
          fill.classList.add('ok');
          $('pct').textContent = '100%';
          if ((p.totalItems || 0) > 1) {
            setLabel(`压缩完成：共 ${p.totalItems} 个压缩包`);
          } else {
            const out = baseName(p.target);
            setLabel(out ? '压缩完成：' + out : '压缩完成');
          }
          // 压缩完成后直接退出（小延迟让进度条走满可见）
          setTimeout(quit, 300);
        }
      }
    } catch (_) {
      // 轮询出错，下次继续
    }
  }, 100);
}

start();

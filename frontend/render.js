// 安全的 DOM 构建：压缩包里的任何文本都只能用 textContent 写入，绝不拼接 innerHTML。
(function (root) {
  function el(doc, tag, className, text) {
    const node = doc.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function createFileRow(doc, opts) {
    const row = el(doc, 'div', 'file-row' + (opts.selected ? ' selected' : ''));
    const fn = el(doc, 'div', 'fn');
    fn.append(
      el(doc, 'span', 'file-ico ' + opts.iconClass, opts.iconLabel),
      el(doc, 'span', '', opts.displayName)
    );
    row.append(
      fn,
      el(doc, 'div', 'cell', opts.date),
      el(doc, 'div', 'cell', opts.type),
      el(doc, 'div', 'num', opts.size),
      el(doc, 'div', 'num', opts.packed)
    );
    return row;
  }

  function createGridItem(doc, opts) {
    const item = el(doc, 'div', 'grid-item' + (opts.selected ? ' selected' : ''));
    item.append(
      el(doc, 'span', 'file-ico ' + opts.iconClass, opts.iconLabel),
      el(doc, 'span', 'gname', opts.displayName)
    );
    return item;
  }

  root.DuckRender = { createFileRow, createGridItem };
})(typeof window !== 'undefined' ? window : globalThis);

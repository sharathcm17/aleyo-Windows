// Marks every match of `query` on the page and returns [current, total].
// Uses the highlight API, so the page itself is not changed.
(query, step) => {
  const marks = CSS.highlights, key = Symbol.for("aleyo.find");
  if (!marks) return null;
  let state = window[key];
  if (!state) {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("::highlight(aleyo-all){background:#ffe27a;color:#1a1a1a}::highlight(aleyo-one){background:#ff8a3c;color:#1a1a1a}");
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    state = window[key] = {};
  }
  if (state.query !== query) {
    Object.assign(state, { query, at: 0, ranges: [] });
    if (query) {
      const nodes = [], inline = new Map();
      let text = "", block = null;
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      const blockOf = (e) => {
        if (!inline.has(e)) inline.set(e, getComputedStyle(e).display.startsWith("inline") && e.parentElement ? blockOf(e.parentElement) : e);
        return inline.get(e);
      };
      for (let n; (n = walker.nextNode()); ) {
        const p = n.parentElement;
        if (!p || /^(SCRIPT|STYLE|NOSCRIPT|TEXTAREA|TEMPLATE)$/.test(p.tagName) || p.checkVisibility?.() === false) continue;
        const b = blockOf(p);
        if (b !== block) { text += "\n"; block = b; }
        nodes.push([text.length, n]);
        text += n.data;
      }
      const find = new RegExp(query.trim().replace(/[.*+?^${}()|[\]\\\/]/g, "\\$&").replace(/\s+/g, "\\s+"), "giu");
      const place = (offset, from) => {
        let i = from;
        while (i + 1 < nodes.length && nodes[i + 1][0] <= offset) i++;
        return i;
      };
      let i = 0;
      for (const m of text.matchAll(find)) {
        if (!m[0] || state.ranges.length >= 2000) break;
        i = place(m.index, i);
        const last = place(m.index + m[0].length - 1, i), r = new Range();
        r.setStart(nodes[i][1], Math.min(m.index - nodes[i][0], nodes[i][1].length));
        r.setEnd(nodes[last][1], Math.min(m.index + m[0].length - nodes[last][0], nodes[last][1].length));
        state.ranges.push(r);
      }
    }
  } else if (state.ranges.length) {
    state.at = (state.at + step + state.ranges.length) % state.ranges.length;
  }
  // Emptied before removal, since some engines only repaint then.
  for (const name of ["aleyo-all", "aleyo-one"]) {
    marks.get(name)?.clear();
    marks.delete(name);
  }
  const now = state.ranges[state.at];
  if (!now) return [0, 0];
  marks.set("aleyo-all", new Highlight(...state.ranges));
  const one = new Highlight(now);
  one.priority = 1;
  marks.set("aleyo-one", one);
  const box = now.getBoundingClientRect();
  if (box.top < 0 || box.bottom > innerHeight) now.startContainer.parentElement.scrollIntoView({ block: "center" });
  return [state.at + 1, state.ranges.length];
}

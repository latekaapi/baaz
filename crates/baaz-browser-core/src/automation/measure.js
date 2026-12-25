// The four facts of `browser_measure` (measure.rs), as a function's body.
// Written by Baaz; it reads the page and changes nothing on it.
const MOST = 12;
const root = document.scrollingElement || document.documentElement;
// Not innerHeight: a phone zooms out to fit a page that is too wide.
const {clientWidth: width, clientHeight: height} = document.documentElement;
const at = r => ({x: Math.round(r.left + scrollX), y: Math.round(r.top + scrollY), w: Math.round(r.width), h: Math.round(r.height)});
const styles = new Map();
const style = el => styles.get(el) || (styles.set(el, getComputedStyle(el)), styles.get(el));
const cut = text => { const t = text.replace(/\s+/g, ' ').trim(); return t.length > 40 ? t.slice(0, 39) + '…' : t; };
const list = items => ({count: items.length, items: items.slice(0, MOST)});

// A path a person can follow, from the nearest id.
const path = el => {
  const parts = [];
  for (let e = el; e && e !== document.documentElement && parts.length < 4; e = e.parentElement) {
    if (e.id) { parts.unshift('#' + CSS.escape(e.id)); break; }
    const same = e.parentElement ? [...e.parentElement.children].filter(o => o.localName === e.localName) : [];
    const classes = [...e.classList].slice(0, 2).map(c => '.' + CSS.escape(c)).join('');
    parts.unshift(e.localName + classes + (same.length > 1 ? `:nth-of-type(${same.indexOf(e) + 1})` : ''));
  }
  return parts.join(' > ');
};

// Any CSS colour as [r, g, b, alpha], through the page's own canvas.
const pen = Object.assign(document.createElement('canvas'), {width: 1, height: 1}).getContext('2d', {willReadFrequently: true});
const colours = new Map();
const rgba = css => {
  if (!colours.has(css)) {
    pen.clearRect(0, 0, 1, 1);
    pen.fillStyle = css;
    pen.fillRect(0, 0, 1, 1);
    const [r, g, b, a] = pen.getImageData(0, 0, 1, 1).data;
    colours.set(css, [r, g, b, a / 255]);
  }
  return colours.get(css);
};
const light = ([r, g, b]) => {
  const part = c => (c /= 255) <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  return 0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b);
};
const contrast = (a, b) => { const [x, y] = [light(a), light(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };

const shown = [...document.body.querySelectorAll('*')].filter(el => {
  if (/^(script|style|noscript|template|br|option)$/.test(el.localName) || el.ownerSVGElement) return false;
  const r = el.getBoundingClientRect();
  return r.width > 0 && r.height > 0 && el.checkVisibility({visibilityProperty: true, opacityProperty: true});
});

// 1. Wider than the window: by how much, and the outermost things past it.
const by = Math.max(0, root.scrollWidth - width);
const past = el => el.getBoundingClientRect().right + scrollX > width + 1;
const clipped = el => { for (let e = el.parentElement; e && e !== document.body; e = e.parentElement) if (style(e).overflowX !== 'visible') return true; return false; };
const over = by > 0 ? shown.filter(el => past(el) && !clipped(el) && !(el.parentElement !== document.body && past(el.parentElement))) : [];

// 2. A word on two lines. A break at a hyphen or a slash is the writer's
// own; scripts written without spaces break anywhere.
const broken = [];
const texts = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
const spaceless = /[\u0E00-\u0EFF\u1000-\u109F\u1780-\u17FF\u3040-\u30FF\u3400-\u9FFF\uAC00-\uD7AF]/;
const range = document.createRange();
for (let node = texts.nextNode(); node; node = texts.nextNode()) {
  const el = node.parentElement;
  if (!node.data.trim() || !el || el.closest('script,style,noscript,template,textarea,pre') || !el.checkVisibility({visibilityProperty: true, opacityProperty: true})) continue;
  range.selectNodeContents(node);
  if (range.getClientRects().length < 2) continue;
  for (const word of node.data.matchAll(/[^\s\-\u00AD\u200B\u2010-\u2015\/]+/g)) {
    if (word[0].length < 3 || spaceless.test(word[0])) continue;
    range.setStart(node, word.index);
    range.setEnd(node, word.index + word[0].length);
    const lines = [...range.getClientRects()].filter(r => r.width > 0);
    if (lines.length > 1 && lines.at(-1).top - lines[0].top > lines[0].height / 2) {
      broken.push({word: cut(word[0]), selector: path(el), rect: at(range.getBoundingClientRect())});
    }
  }
}

// 3. A bordered box directly in a bordered box (nothing else beside it on
// the way up), or two parallel borders within 2 px. A control's own border
// is no box, nor is a table's grid.
const SIDES = ['Top', 'Right', 'Bottom', 'Left'];
const control = el => /^(button|input|select|textarea|kbd|td|th|tr|thead|tbody|hr|img|svg|video|canvas)$/.test(el.localName) || /^(button|checkbox|radio|switch|textbox|combobox|tab)$/.test(el.getAttribute('role') || '');
const edge = (el, side) => { const s = style(el); return parseFloat(s[`border${side}Width`]) > 0 && !/^(none|hidden)$/.test(s[`border${side}Style`]) && rgba(s[`border${side}Color`])[3] > 0.05; };
const bordered = new Map(shown.filter(el => !control(el)).map(el => [el, SIDES.filter(side => edge(el, side))]).filter(([, sides]) => sides.length));
const isBox = el => (bordered.get(el) || []).length >= 3;
const boxes = [];
for (const [el, sides] of bordered) {
  const r = el.getBoundingClientRect(), parent = el.parentElement;
  let up = parent, only = true;
  while (up && up !== document.body && !bordered.has(up) && only) { only = up.children.length === 1; up = only ? up.parentElement : up; }
  if (isBox(el) && up && isBox(up)) {
    boxes.push({kind: 'box in a box', selector: path(el), inside: path(up), rect: at(r)});
    continue;
  }
  const holder = bordered.get(parent);
  if (holder) {
    const o = parent.getBoundingClientRect(), s = style(parent), w = side => parseFloat(s[`border${side}Width`]);
    const gaps = {Top: r.top - o.top - w('Top'), Left: r.left - o.left - w('Left'), Right: o.right - w('Right') - r.right, Bottom: o.bottom - w('Bottom') - r.bottom};
    const side = sides.find(side => holder.includes(side) && gaps[side] >= -0.5 && gaps[side] <= 2);
    if (side) { boxes.push({kind: 'doubled border', side: side.toLowerCase(), selector: path(el), inside: path(parent), rect: at(r)}); continue; }
  }
  const next = el.nextElementSibling;
  if (next && bordered.has(next)) {
    const n = next.getBoundingClientRect(), theirs = bordered.get(next);
    const under = n.top - r.bottom, beside = n.left - r.right;
    const down = sides.includes('Bottom') && theirs.includes('Top') && under >= -0.5 && under <= 2;
    const right = sides.includes('Right') && theirs.includes('Left') && beside >= -0.5 && beside <= 2;
    if (down || right) boxes.push({kind: 'doubled border', side: down ? 'bottom' : 'right', selector: path(el), beside: path(next), rect: at(r)});
  }
}

// 4. The filled buttons in view: a fill that stands out from what is behind
// it (a pale grey one does not).
const behind = el => { for (let e = el.parentElement; e; e = e.parentElement) { const c = rgba(style(e).backgroundColor); if (c[3] > 0.5) return c; } return [255, 255, 255, 1]; };
const filled = shown.filter(el => {
  const r = el.getBoundingClientRect(), s = style(el);
  if (r.bottom <= 0 || r.top >= height || r.right <= 0 || r.left >= width || el.disabled) return false;
  const button = el.matches('button,[role=button],input[type=submit],input[type=button]') || (el.localName === 'a' && el.href && parseFloat(s.paddingLeft) >= 6 && parseFloat(s.paddingTop) >= 3);
  if (!button) return false;
  if (/gradient/.test(s.backgroundImage)) return true;
  const own = rgba(s.backgroundColor);
  return own[3] > 0.5 && contrast(own, behind(el)) >= 2;
}).map(el => ({text: cut(el.innerText || el.value || el.getAttribute('aria-label') || ''), selector: path(el), rect: at(el.getBoundingClientRect())}));

return {
  url: location.href, width, height,
  overflow: {by, ...list(over.map(el => ({selector: path(el), rect: at(el.getBoundingClientRect())})))},
  broken_words: list(broken), boxes: list(boxes), filled_buttons: list(filled),
};

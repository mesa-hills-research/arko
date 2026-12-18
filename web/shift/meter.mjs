// The shift meter replays scripted sessions in headless Chromium. It
// records each transcript line's position in device pixels on every frame.
// The script gives each word a unique ID (w1, w2, …) so the meter can find
// the same line in the next frame by its first unique word.
//
// While following, keep the end at the bottom unless the whole transcript
// fits from the top. New output pushes lines up. When the transcript
// shrinks, all lines move down together by the amount it shrank. Opening a
// fold moves the clicked row and earlier lines up by the height revealed,
// less any part that extends below the screen.
//
// While reading earlier output, lines stay put. Opening a fold leaves
// earlier lines in place. The script sometimes scrolls down to read the new
// content before closing it. If closing leaves blank space below the end
// with lines hidden above, move every line down together until the end
// meets the bottom or the start reaches the top.
//
// Allow movement caused by scrolling, End, the marker, sending, or a change
// of view or width. As output arrives above them, “Working…” and a pending
// note can move down into blank space. When the viewport grows (for
// example, after a phone keyboard closes), a following view moves with the
// bottom edge. A reading view restores what the shorter viewport hid before
// reaching the end. Opening and closing a panel with nothing in between
// returns every line to its original pixel.
//
// Then it plays the pixel cases, each in a session of its own at ratios 1,
// 1.25, 1.5, and 2, with the inputs' times set.
//
// Arko's `remote_page_shift` test runs it with the session's side, which
// makes the feed's changes it asks for. Node 24 and its WebSocket are all it
// needs. `--page DIR` serves the page's files from DIR. SHIFT_METER_OUT
// names a file for the tables, and SHIFT_METER_FULL=1 plays every size and
// view with more turns. To look closer, SHIFT_METER_ONLY=1:quiet:up plays
// one session (size, view, following or up), SHIFT_METER_CASES=0 leaves the
// pixel cases out and SHIFT_METER_CASES_ONLY=1 plays only them,
// SHIFT_METER_CASE=<pattern> plays only the pixel cases whose names match it,
// SHIFT_METER_VERBOSE=1 prints each move, and SHIFT_METER_TRACE=<step>
// prints the lines of every frame of the steps it names and the page's
// console. SHIFT_METER_TABS is how many browsers play at once (3).

import net from 'node:net';
import { spawn } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { inflateSync } from 'node:zlib';

const argv = process.argv.slice(2);
const arg = (name) => {
  const at = argv.indexOf(`--${name}`);
  return at >= 0 ? argv[at + 1] : undefined;
};
const FULL = process.env.SHIFT_METER_FULL === '1';
const OUT = process.env.SHIFT_METER_OUT;
const ONLY = process.env.SHIFT_METER_ONLY; // "size:view:reader", for one session
const VERBOSE = process.env.SHIFT_METER_VERBOSE === '1';
const PAGE = arg('page');
const TRACE = process.env.SHIFT_METER_TRACE;
const CASES_ONLY = process.env.SHIFT_METER_CASES_ONLY === '1';
const CASE = process.env.SHIFT_METER_CASE ? new RegExp(process.env.SHIFT_METER_CASE) : null;

// ----- Chromium over the DevTools protocol -----

class Cdp {
  constructor(ws) {
    this.ws = ws;
    this.id = 0;
    this.pending = new Map();
    this.listeners = new Map();
    ws.addEventListener('message', (event) => {
      const message = JSON.parse(event.data);
      if (message.id !== undefined) {
        const waiting = this.pending.get(message.id);
        if (waiting) {
          this.pending.delete(message.id);
          if (message.error) waiting.reject(new Error(`${waiting.method}: ${message.error.message}`));
          else waiting.resolve(message.result);
        }
      } else {
        const key = `${message.sessionId ?? ''}:${message.method}`;
        for (const listen of this.listeners.get(key) ?? []) listen(message.params);
      }
    });
  }

  send(method, params = {}, sessionId, ms = 20000) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`${method} took over ${ms} ms`));
      }, ms);
      const done = (then) => (value) => { clearTimeout(timer); then(value); };
      this.pending.set(id, { resolve: done(resolve), reject: done(reject), method });
      this.ws.send(JSON.stringify({ id, method, params, sessionId }));
    });
  }

  on(sessionId, method, listen) {
    const key = `${sessionId ?? ''}:${method}`;
    if (!this.listeners.has(key)) this.listeners.set(key, []);
    this.listeners.get(key).push(listen);
  }
}

async function launch(path) {
  const profile = mkdtempSync(join(tmpdir(), 'arko-shift-'));
  const chrome = spawn(path, [
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--no-sandbox',
    '--enable-begin-frame-control',
    '--run-all-compositor-stages-before-draw',
    '--disable-gpu',
    '--disable-background-timer-throttling',
    '--disable-renderer-backgrounding',
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  const closed = new Promise((resolve) => chrome.once('close', resolve));
  const url = await new Promise((resolve, reject) => {
    let text = '';
    chrome.stderr.on('data', (data) => {
      text += data;
      const found = text.match(/ws:\/\/\S+/);
      if (found) resolve(found[0]);
    });
    chrome.on('exit', (code) => reject(new Error(`Chromium exited (${code}): ${text}`)));
  });
  const ws = new WebSocket(url);
  await new Promise((resolve, reject) => {
    ws.addEventListener('open', resolve);
    ws.addEventListener('error', reject);
  });
  return {
    cdp: new Cdp(ws),
    async close() {
      chrome.kill();
      await closed;
      rmSync(profile, { recursive: true, force: true });
    },
  };
}

// ----- the session's side (src/remote_shift.rs) -----

class Agent {
  constructor(address) {
    const [host, port] = address.split(':');
    this.socket = net.connect(Number(port), host);
    this.socket.setEncoding('utf8');
    this.id = 0;
    this.waiting = new Map();
    let buffer = '';
    this.socket.on('data', (data) => {
      buffer += data;
      let at;
      while ((at = buffer.indexOf('\n')) >= 0) {
        const line = buffer.slice(0, at);
        buffer = buffer.slice(at + 1);
        const answer = JSON.parse(line);
        const resolve = this.waiting.get(answer.id);
        this.waiting.delete(answer.id);
        if (resolve) resolve(answer);
      }
    });
  }

  /// A step for the session. A step about a worker, a question, or an
  /// approval names it in `id`, which the answer echoes, so that name is the
  /// request's own.
  ask(request) {
    const id = request.id ?? ++this.id;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, (answer) => (answer.error ? reject(new Error(answer.error)) : resolve(answer)));
      this.socket.write(`${JSON.stringify({ ...request, id })}\n`);
    });
  }

  close() {
    this.socket.end();
  }
}

// ----- in the page -----

// The table of gaps (src/remote/spacing.rs), said again here so the checks
// don't read the page's own answer. Each kind's step above and below it, the
// larger of two neighbours' (an open line and what it holds stack), in CSS
// px. The header and the composer stand where a row of the neighbour's kind
// would, so the first and the last row add the half-leading of their line,
// none where their edge is drawn (a bubble, a card, a report). `endOf` is
// the space under the last row, to the bottom of the column.
const TABLE = `(() => {
  const PX = { none: 0, stack: 4, apart: 12, turn: 24 };
  const ABOVE = { User: 'turn', Said: 'apart', Card: 'apart', TurnEnd: 'apart', Work: 'stack', Open: 'stack', Held: 'stack' };
  const BELOW = { User: 'apart', Said: 'apart', Card: 'apart', Open: 'apart', Held: 'apart', Work: 'stack', TurnEnd: 'turn' };
  const step = (a, b) => (a === 'Open' && b === 'Held' ? 'stack' : PX[ABOVE[b]] >= PX[BELOW[a]] ? ABOVE[b] : BELOW[a]);
  const isOpen = (row) => row.matches(':has(> details[open]), .thinking.open');
  const kindOf = (row) => {
    const c = row.classList;
    if (c.contains('user')) return 'User';
    if (c.contains('wline')) return 'Card';
    if (c.contains('turn') || c.contains('conversation')) return 'TurnEnd';
    if (c.contains('result')) return 'Held';
    if (c.contains('working') || c.contains('count') || c.contains('notice') || c.contains('thinking') || c.contains('call')) return isOpen(row) ? 'Open' : 'Work';
    return 'Said';
  };
  const framed = (row) => row.matches('.user, .wline, .report');
  const leadOf = (row) => {
    if (framed(row)) return 0;
    const s = getComputedStyle(row);
    return (parseFloat(s.lineHeight) - parseFloat(s.fontSize)) / 2;
  };
  const nextOf = (kind) => (kind === 'Held' ? 'Open' : kind);
  // (A question card ends on its box's frame.)
  const endLeadOf = (row) => (row.matches('.question:has(> .record-box)') ? 0 : leadOf(row));
  const endOf = (row) => PX[step(kindOf(row), nextOf(kindOf(row)))] + endLeadOf(row);
  return { PX, step, isOpen, kindOf, framed, leadOf, nextOf, endOf };
})()`;

// Counts the stream's events, holds the page's one-second clock and its time,
// and measures the transcript's lines.
const INSTRUMENT = `(() => {
  const meter = { events: 0, ahead: 0, ticks: [] };
  window.__meter = meter;
  const now = Date.now.bind(Date);
  Date.now = () => now() + meter.ahead;
  const every = window.setInterval.bind(window);
  window.setInterval = (callback, ms, ...rest) => {
    if (ms === 1000 && typeof callback === 'function') meter.ticks.push(callback);
    return every(callback, ms, ...rest);
  };
  meter.tick = (ms) => { meter.ahead += ms; for (const tick of meter.ticks) tick(); };
  // (A case holds the status back with holdStatus, as a frame that comes
  // between the stream's events would, until releaseStatus.)
  meter.holdStatus = false;
  meter.heldStatus = [];
  meter.releaseStatus = () => {
    meter.holdStatus = false;
    for (const deliver of meter.heldStatus.splice(0)) deliver();
  };
  meter.holdItems = false;
  meter.heldItems = [];
  meter.releaseItems = () => {
    meter.holdItems = false;
    for (const deliver of meter.heldItems.splice(0)) deliver();
  };
  const Source = window.EventSource;
  window.EventSource = class extends Source {
    addEventListener(type, listen, options) {
      // (The page's stream, which a case can hand events of its own.)
      meter.source = this;
      const counted = function (event) {
        if (['item', 'append', 'change'].includes(type) && meter.holdItems) {
          meter.heldItems.push(() => listen.call(this, event));
          meter.events++;
          return;
        }
        if (type === 'status' && meter.holdStatus) {
          meter.heldStatus.push(() => counted.call(this, event));
          return undefined;
        }
        try { return listen.call(this, event); } finally { meter.events++; }
      };
      return super.addEventListener(type, counted, options);
    }
  };
  if (localStorage && !localStorage.getItem('arko.view.set')) {
    localStorage.setItem('arko.view', '__VIEW__');
    localStorage.setItem('arko.view.set', '1');
  }
  const visible = new WeakMap();
  const shows = (element) => {
    let known = visible.get(element);
    if (known === undefined) {
      const style = getComputedStyle(element);
      known = style.visibility !== 'hidden' && Number(style.opacity) > 0.05;
      visible.set(element, known);
    }
    return known;
  };
  // A word's font, and how far below its box's top its baseline is in it.
  // A word stands on its baseline, so a word drawn in another font on the
  // same baseline, such as a code span's as its closing mark comes, stays
  // where it is.
  const ascents = new Map();
  const canvas = document.createElement('canvas').getContext('2d');
  // (A face that loads draws the same font with other metrics.)
  document.fonts.addEventListener('loadingdone', () => ascents.clear());
  const ascent = (element) => {
    // (From the longhands, as the shorthand is empty where a font's other
    // properties, such as its numerals, have no place in it.)
    const style = getComputedStyle(element);
    const font = \`\${style.fontStyle} \${style.fontWeight} \${style.fontSize} \${style.fontFamily}\`;
    let known = ascents.get(font);
    if (known === undefined) {
      canvas.font = font;
      known = canvas.measureText('x').fontBoundingBoxAscent;
      if (!Number.isFinite(known)) throw new Error(\`no baseline for the font \${font}\`);
      ascents.set(font, known);
    }
    return [font, known];
  };
  // A stream update can land between the painted frame and the measure
  // call. Its new height has not been through the page's resize observer.
  let observed = null;
  let observedRows = null;
  const observePaint = new ResizeObserver(() => {
    observed = observedRows.getBoundingClientRect().height;
  });
  meter.measure = () => {
    const log = document.getElementById('log');
    const rows = document.getElementById('rows');
    if (!log || !rows) return null;
    if (observedRows !== rows) {
      if (observedRows) observePaint.unobserve(observedRows);
      observedRows = rows;
      observed = null;
      observePaint.observe(rows);
    }
    const dpr = devicePixelRatio;
    const content = rows.getBoundingClientRect().height;
    const box = log.getBoundingClientRect();
    const top = box.top;
    const bottom = box.top + log.clientHeight;
    const lines = [];
    let endZone = null;
    const children = rows.children;
    // The notes waiting after the rest, and "Working…" below them, which
    // ride on the end.
    for (let at = children.length - 1; at >= 0; at--) {
      const row = children[at];
      if (row.matches('.working, .user.pending')) endZone = row.getBoundingClientRect().top;
      else break;
    }
    let last = null;
    for (const row of children) {
      const rect = row.getBoundingClientRect();
      if (rect.height > 0) last = { bottom: rect.bottom + parseFloat(getComputedStyle(row).marginBottom || '0') };
      if (rect.bottom <= top || rect.top >= bottom) continue;
      const key = row.getAttribute('data-row') || (row.classList.contains('working') ? 'working' : row.className);
      // The row's lines as drawn. A word joins the line its middle is on,
      // and a line stands where its first word does.
      const mine = [];
      const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
      for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        const text = node.nodeValue;
        if (!text || !text.trim()) continue;
        const parent = node.parentElement;
        if (!parent || !shows(parent)) continue;
        const [font, lift] = ascent(parent);
        const range = document.createRange();
        const pattern = /\\S+/g;
        let match;
        while ((match = pattern.exec(text))) {
          range.setStart(node, match.index);
          range.setEnd(node, match.index + match[0].length);
          const rects = range.getClientRects();
          if (!rects.length) continue;
          const word = rects[0];
          if (word.bottom <= top || word.top >= bottom || word.width === 0) continue;
          const middle = (word.top + word.bottom) / 2;
          let line = mine.find((line) => middle >= line.top && middle <= line.bottom);
          if (!line) {
            line = { top: word.top, bottom: word.bottom, y: Math.round(word.top * dpr), x: Math.round(word.left * dpr), key, words: [] };
            mine.push(line);
          }
          line.words.push([match[0], Math.round(word.top * dpr), Math.round(word.left * dpr), word.top * dpr, (word.top + lift) * dpr, font]);
        }
      }
      lines.push(...mine);
    }
    const jump = document.querySelector('.jump');
    const marker = jump && jump.classList.contains('shown') ? jump.textContent.trim() : '';
    const following = log.classList.contains('pinned') || log.classList.contains('following');
    const dataset = log.dataset;
    return {
      lines: lines.map((line) => [line.y, line.words, line.x, line.key]),
      following,
      choice: dataset.choice || (log.classList.contains('pinned') ? 'follow' : 'read'),
      held: dataset.held === 'true',
      capped: dataset.capped || '',
      marker,
      scrollTop: log.scrollTop,
      scrollHeight: log.scrollHeight,
      clientHeight: log.clientHeight,
      top: Math.round(top * dpr),
      bottom: Math.round(bottom * dpr),
      end: last ? Math.round((last.bottom + parseFloat(getComputedStyle(rows).paddingBottom || '0')) * dpr) : null,
      endRaw: last ? (last.bottom + parseFloat(getComputedStyle(rows).paddingBottom || '0')) * dpr : null,
      content: content * dpr,
      measuredBetweenPaints: observed !== null && content !== observed,
      // (The view's own bottom edge, where the page puts the end, which a
      // view of a fractional height has between the whole pixels its
      // client height rounds to.)
      edgeRaw: box.bottom * dpr,
      endZone: endZone === null ? null : Math.round(endZone * dpr),
      start: children.length ? Math.round(children[0].getBoundingClientRect().top * dpr) >= Math.round(top * dpr) : true,
      dpr,
    };
  };
  meter.lineHeight = () => {
    const rows = document.getElementById('rows');
    const height = parseFloat(getComputedStyle(rows || document.body).lineHeight);
    return Math.round((Number.isFinite(height) ? height : 22) * devicePixelRatio);
  };
})();`;

// ----- what a frame says -----

/// The words the session made, w and a number, a line's own.
const sessionWord = (word) => /^w\d+$/.test(word.replace(/[^\w]/g, ''));
const clean = (word) => word.replace(/[^\w…↓]/g, '');

/// Each line of a frame, by its first word no other line has, else by its
/// text where no other line has that, with its device pixel row.
function lineIds(shot) {
  const seen = new Map();
  const texts = new Map();
  // (Within its row, as the same words can show in two rows, a worker's
  // task in its card and in its report.)
  // A line stands where its own word does, else where its first word
  // does, so a marker glyph that changes beside it doesn't move it.
  const all = shot.lines.map(([y, words, x, key]) => {
    const mine = [...new Set(words.map(([word]) => clean(word)).filter(sessionWord))];
    for (const word of mine) seen.set(`${key}|${word}`, (seen.get(`${key}|${word}`) ?? 0) + 1);
    const text = words.map(([word]) => word).join(' ');
    texts.set(`${key}|${text}`, (texts.get(`${key}|${text}`) ?? 0) + 1);
    return { y, x, key, words, text };
  });
  const out = new Map();
  for (const { y, x, key, words, text } of all) {
    const own = words.find(([word]) => sessionWord(clean(word)) && seen.get(`${key}|${clean(word)}`) === 1);
    if (own) out.set(`${key}|w:${clean(own[0])}`, { y: own[1], x: own[2], raw: own[3], base: own[4], font: own[5], text });
    else if (texts.get(`${key}|${text}`) === 1) {
      // (Where its first word, a marker, is drawn in another glyph.)
      const word = words.find(([word]) => /[A-Za-z0-9]/.test(word)) ?? words[0];
      out.set(`${key}|t:${text}`, { y: word ? word[1] : y, x: word ? word[2] : x, raw: word ? word[3] : y, base: word ? word[4] : y, font: word?.[5], text });
    }
  }
  return out;
}

/// How far a line moved from `was` to `now`, in device pixels (down is
/// more). By its box, unless its word is drawn in another font, when it's by
/// its baseline, as a word restyled in place stands on the same one.
const shift = (was, now) => Math.round(was.font === now.font ? now.raw - was.raw : now.base - was.base);

// ----- the tallies -----

class Tally {
  constructor() { this.frames = 0; this.shifted = 0; this.max = 0; this.total = 0; }
  add(moved) {
    this.frames++;
    if (moved > 0) { this.shifted++; this.max = Math.max(this.max, moved); this.total += moved; }
  }
  cell() {
    if (this.frames === 0) return '–';
    if (this.shifted === 0) return `${this.frames} · 0`;
    return `${this.frames} · **${this.shifted}** · ${this.max} / ${this.total}`;
  }
}

const VIEWS = ['full', 'quiet', 'messages'];

// The controls every run must work at least once.
const COVERED = ['answer panel shown', 'cut line toggled by a click', 'cut line toggled by Enter', 'cut line toggled by Space', "a settled question kept the panel's place"];

class Meter {
  constructor() {
    this.tallies = new Map(); // step|view|reader
    this.sizes = new Map(); // size|view|reader
    this.causes = new Map(); // cause|step|view
    this.allowed = new Map(); // kind|step|view
    this.examples = new Map(); // cause|step|view → [px, text]
    this.trips = new Map(); // what|view → { trips, failed, max }
    this.tripExamples = new Map();
    this.steps = new Set();
    this.blanks = new Map(); // step|view
    // The controls the sessions worked, each time it did what it says, so
    // a run that never reached one fails.
    this.worked = new Map(COVERED.map((what) => [what, 0]));
  }

  work(what) { this.worked.set(what, (this.worked.get(what) ?? 0) + 1); }

  tally(map, key) {
    if (!map.has(key)) map.set(key, new Tally());
    return map.get(key);
  }

  frames() { let n = 0; for (const tally of this.tallies.values()) n += tally.frames; return n; }
  shifted() { let n = 0; for (const tally of this.tallies.values()) n += tally.shifted; return n; }
  tripsFailed() { let n = 0; for (const trip of this.trips.values()) n += trip.failed; return n; }

  table() {
    const head = ['Step'];
    for (const view of VIEWS) for (const reader of ['following', 'scrolled up']) head.push(`${view}, ${reader}`);
    const rows = [head, head.map(() => '---')];
    const all = VIEWS.flatMap((view) => ['following', 'scrolled up'].map((reader) => ({ view, reader, tally: new Tally() })));
    for (const step of ORDER.filter((step) => this.steps.has(step))) {
      const row = [step];
      for (const column of all) {
        const tally = this.tallies.get(`${step}|${column.view}|${column.reader}`);
        row.push(tally ? tally.cell() : '–');
        if (tally) {
          column.tally.frames += tally.frames;
          column.tally.shifted += tally.shifted;
          column.tally.max = Math.max(column.tally.max, tally.max);
          column.tally.total += tally.total;
        }
      }
      rows.push(row);
    }
    rows.push(['All', ...all.map((column) => column.tally.cell())]);
    return markdown(rows);
  }

  sizeTable() {
    const rows = [['Size', 'View', 'Following', 'Scrolled up'], ['---', '---', '---', '---']];
    for (const size of SIZES.filter((size) => [...this.sizes.keys()].some((key) => key.startsWith(`${size.name}|`)))) {
      for (const view of VIEWS) {
        const get = (reader) => this.sizes.get(`${size.name}|${view}|${reader}`)?.cell() ?? '–';
        rows.push([size.name, view, get('following'), get('scrolled up')]);
      }
    }
    return markdown(rows);
  }

  causeTable() {
    const rows = [['Cause', 'Step', ...VIEWS], ['---', '---', ...VIEWS.map(() => '---')]];
    const keys = [...new Set([...this.causes.keys()].map((key) => key.split('|').slice(0, 2).join('|')))].sort();
    for (const key of keys) {
      const [cause, step] = key.split('|');
      const cells = VIEWS.map((view) => {
        const tally = this.causes.get(`${cause}|${step}|${view}`);
        return tally ? `${tally.shifted} · ${tally.max} / ${tally.total}` : '–';
      });
      rows.push([cause, step, ...cells]);
    }
    return markdown(rows);
  }

  allowedTable() {
    const rows = [['Move', 'Step', ...VIEWS], ['---', '---', ...VIEWS.map(() => '---')]];
    const keys = [...new Set([...this.allowed.keys()].map((key) => key.split('|').slice(0, 2).join('|')))].sort();
    for (const key of keys) {
      const [kind, step] = key.split('|');
      const cells = VIEWS.map((view) => {
        const tally = this.allowed.get(`${kind}|${step}|${view}`);
        return tally ? `${tally.shifted} · ${tally.max} / ${tally.total}` : '–';
      });
      rows.push([kind, step, ...cells]);
    }
    return markdown(rows);
  }

  tripTable() {
    const rows = [['Round trip', ...VIEWS], ['---', ...VIEWS.map(() => '---')]];
    const kinds = [...new Set([...this.trips.keys()].map((key) => key.split('|')[0]))].sort();
    for (const kind of kinds) {
      rows.push([kind, ...VIEWS.map((view) => {
        const trip = this.trips.get(`${kind}|${view}`);
        if (!trip) return '–';
        return trip.failed ? `${trip.trips} · **${trip.failed}** · ${trip.max}` : `${trip.trips} · 0`;
      })]);
    }
    return markdown(rows);
  }

  blankTable() {
    const rows = [['Step', ...VIEWS], ['---', ...VIEWS.map(() => '---')]];
    const steps = [...new Set([...this.blanks.keys()].map((key) => key.split('|')[0]))];
    for (const step of ORDER.filter((step) => steps.includes(step))) {
      rows.push([step, ...VIEWS.map((view) => {
        const tally = this.blanks.get(`${step}|${view}`);
        return tally ? `${tally.frames} · ${tally.max} / ${tally.total}` : '–';
      })]);
    }
    return markdown(rows);
  }

  exampleText() {
    let out = '';
    for (const [key, [, text]] of [...this.examples.entries()].sort()) {
      out += `### ${key.split('|').join(', ')}\n\n\`\`\`text\n${text}\`\`\`\n\n`;
    }
    for (const [key, text] of [...this.tripExamples.entries()].sort()) {
      out += `### round trip, ${key.split('|').join(', ')}\n\n\`\`\`text\n${text}\`\`\`\n\n`;
    }
    return out;
  }
}

function markdown(rows) {
  return rows.map((row) => `| ${row.join(' | ')} |`).join('\n') + '\n';
}

// The steps, in the order of a turn.
const ORDER = [
  'message → Working…',
  'Working… → call',
  'Working… → thought',
  'thought streams',
  'thought → call',
  'call joins a row of one file',
  'call joins a row of its kind',
  'call → its result',
  "code run's call starts",
  "code run's call ends",
  'result → reply',
  'thought → reply',
  'reply streams',
  'reply pauses → Working…',
  'Working… → reply goes on',
  'job running → finished',
  'notice',
  'message waits',
  'waiting message read',
  'fold opens near the end',
  'fold closes near the end',
  'approval tray opens',
  'approval tray closes',
  'question comes',
  'question answered',
  'answer panel opens',
  'answer panel closes',
  'slash menu opens',
  'slash menu closes',
  'message box grows',
  'message box shrinks',
  'window shorter',
  'window taller',
  'worker starts',
  'worker ends',
  'turn ends',
];

/// The device pixels the shared lines moved down together. A waiting
/// note or Working… may stay on its line at the end.
function downAlike(before, after) {
  let down = null;
  for (const [id, was] of before.ids) {
    const now = after.ids.get(id);
    if (!now || now.text !== was.text) continue;
    const by = shift(was, now);
    if (by === 0 && before.endZone !== null && was.y >= before.endZone && after.endZone !== null && now.y >= after.endZone) continue;
    if (by <= 0 || (down !== null && by !== down)) return null;
    down = by;
  }
  return down;
}

/// The device pixels every line on the device pixel row `below` and above
/// it went up by from `before` to `after`, where they all went up alike.
function upAlike(before, after, below) {
  let up = null;
  for (const [id, was] of before.ids) {
    const now = after.ids.get(id);
    if (was.y > below || !now || now.text !== was.text) continue;
    const by = -shift(was, now);
    if (by <= 0 || (up !== null && by !== up)) return null;
    up = by;
  }
  return up;
}

/// The blank below the end (device px, unrounded).
const blankBelow = (shot) => Math.max(0, shot.edgeRaw - shot.endRaw);

/// The device pixels a fold closed on the device pixel row `below` brought
/// every line on it and above it down by, from `before` to `after`, where
/// that's the move the meter allows for a close. They all went down alike,
/// and after it the end is on the bottom edge, or the whole of a transcript
/// shorter than the view shows, so the move is the blank the close would
/// have left and no more.
function closedDown(before, after, below) {
  if (after.endRaw === null) return null;
  const blank = Math.round(after.edgeRaw - after.endRaw);
  if (blank !== 0 && !(after.start && blank > 0)) return null;
  let down = null;
  for (const [id, was] of before.ids) {
    const now = after.ids.get(id);
    if (was.y > below || !now || now.text !== was.text) continue;
    const by = shift(was, now);
    if (by <= 0 || (down !== null && by !== down)) return null;
    down = by;
  }
  return down;
}

const CLOSES = 'fold closes near the end';
const OPENS = 'fold opens near the end';

/// Extra blank is only a problem when there is content above the view to
/// bring down with the end.
function excessBlank(shot) {
  return shot.endRaw === null || shot.start ? 0 : Math.round(blankBelow(shot));
}

// ----- sizes -----

const SIZES = [
  { name: 'desktop 1280×800 @1', width: 1280, height: 800, dpr: 1, mobile: false },
  { name: 'phone 390×844 @3', width: 390, height: 844, dpr: 3, mobile: true },
  { name: 'laptop 1440×900 @2', width: 1440, height: 900, dpr: 2, mobile: false },
  { name: 'window 900×560 @1.25', width: 900, height: 560, dpr: 1.25, mobile: false },
  { name: 'laptop 1280×720 @1.5', width: 1280, height: 720, dpr: 1.5, mobile: false },
  { name: 'phone 412×915 @2.625', width: 412, height: 915, dpr: 2.625, mobile: true },
];

// ----- a session in the page -----

class Rng {
  constructor(seed) { this.state = BigInt(seed) * 0x9E3779B97F4A7C15n | 1n; this.state &= (1n << 64n) - 1n; }
  below(n) {
    let x = this.state;
    x ^= (x << 13n) & ((1n << 64n) - 1n);
    x ^= x >> 7n;
    x ^= (x << 17n) & ((1n << 64n) - 1n);
    this.state = x;
    return Number(x % BigInt(Math.max(1, n)));
  }
  chance(percent) { return this.below(100) < percent; }
}

class Run {
  constructor({ cdp, agent, meter, size, view, scrolled, seed }) {
    Object.assign(this, { cdp, agent, meter, size, view, scrolled });
    this.rng = new Rng(seed);
    // The code runs' own numbers, which take the place of `rng` while one
    // plays, so the rest of the session makes the choices it would make
    // without them.
    this.runs = new Rng(seed * 7919 + 1);
    // The numbers for the reader who scrolls down to read a fold they
    // opened and closes it there, so the rest plays as it would without.
    this.reads = new Rng(seed * 104729 + 5);
    this.word = 0;
    this.last = null;
    this.calls = [];
    this.live = 'working';
    this.job = null;
    this.waiting = null;
    this.seq = 0;
    this.opened = null;
    this.owed = 0;
    this.shrunk = 0;
    this.hidden = 0;
    this.jumping = false;
    this.textOpen = false;
    this.workers = 0;
    this.failures = [];
    this.turnOffset = seed % 6;
  }

  words(n) {
    const out = [];
    for (let at = 0; at < Math.max(1, n); at++) out.push(`w${++this.word}`);
    return out.join(' ');
  }

  some(least, more) { return this.words(least + this.rng.below(more)); }

  name(kind) { return `${kind}${++this.word}`; }

  evaluate(expression) {
    return this.cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true }, this.session)
      .then((answer) => {
        if (answer.exceptionDetails) throw new Error(`${expression}: ${answer.exceptionDetails.text} ${answer.exceptionDetails.exception?.description ?? ''}`);
        return answer.result.value;
      });
  }

  /// Opens the page on a session of its own, or on `url`, an earlier
  /// page's. Each page has a browser context of its own, so nothing a page
  /// stored (the view a case picked, a draft) reaches a later one that the
  /// system gave the same port.
  async open({ url: earlier } = {}) {
    const { browserContextId } = await this.cdp.send('Target.createBrowserContext', {});
    this.context = browserContextId;
    const { targetId } = await this.cdp.send('Target.createTarget', { url: 'about:blank', enableBeginFrameControl: true, browserContextId });
    this.target = targetId;
    const { sessionId } = await this.cdp.send('Target.attachToTarget', { targetId, flatten: true });
    this.session = sessionId;
    await this.cdp.send('Page.enable', {}, sessionId);
    await this.cdp.send('Runtime.enable', {}, sessionId);
    // (Each session's page acts as the one with focus, as several play at
    // once.)
    await this.cdp.send('Emulation.setFocusEmulationEnabled', { enabled: true }, sessionId);
    this.cdp.on(sessionId, 'Runtime.exceptionThrown', (event) => {
      this.failures.push(`page exception: ${event.exceptionDetails?.exception?.description ?? event.exceptionDetails?.text}`);
    });
    this.cdp.on(sessionId, 'Runtime.consoleAPICalled', (event) => {
      if (TRACE && event.type === 'log') console.log(`   console [${this.step}]: ${event.args.map((arg) => arg.value ?? arg.description).join(' ')}`);
      if (event.type === 'error') this.failures.push(`console: ${event.args.map((arg) => arg.value ?? arg.description).join(' ')}`);
    });
    await this.metrics(this.size.width, this.size.height);
    if (this.size.mobile) {
      await this.cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 }, sessionId);
      await this.cdp.send('Emulation.setUserAgentOverride', {
        userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/153.0.0.0 Mobile Safari/537.36',
      }, sessionId);
    }
    await this.cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: INSTRUMENT.replace('__VIEW__', this.view) }, sessionId);
    // The page's files as built in this tree, whatever the server was built
    // with, and the requests a case holds back (`holdWholes`).
    this.patterns = PAGE
      ? ['arko-web.js', 'arko-web_bg.wasm', 'app.css', 'boot.js', 'themes.css'].map((name) => ({ urlPattern: `*/${name}*`, requestStage: 'Response' }))
      : [];
    this.heldBack = null;
    this.cdp.on(sessionId, 'Fetch.requestPaused', (event) => {
      if (event.responseStatusCode === undefined && this.heldBack) {
        this.heldBack.push(event.requestId);
        return;
      }
      let body = null;
      try {
        body = PAGE ? readFileSync(join(PAGE, new URL(event.request.url).pathname.slice(1))) : null;
      } catch {
        body = null;
      }
      if (body === null || event.responseStatusCode !== 200) {
        this.cdp.send('Fetch.continueRequest', { requestId: event.requestId }, sessionId).catch(() => {});
        return;
      }
      this.cdp.send('Fetch.fulfillRequest', {
        requestId: event.requestId,
        responseCode: 200,
        responseHeaders: event.responseHeaders.filter((header) => !/^(content-length|content-encoding|etag)$/i.test(header.name)),
        body: body.toString('base64'),
      }, sessionId).catch(() => {});
    });
    if (this.patterns.length) await this.cdp.send('Fetch.enable', { patterns: this.patterns }, sessionId);
    const { url } = earlier ? { url: earlier } : await this.agent.ask({ do: 'session' });
    this.url = url;
    this.frameTime = 1000;
    await this.cdp.send('Page.navigate', { url }, sessionId);
    for (let at = 0; at < 600; at++) {
      await this.beginFrame();
      const ready = await this.evaluate(`!!(window.__meter && document.getElementById('rows') && !document.querySelector('.conn-row'))`).catch(() => false);
      if (ready) break;
      await sleep(10);
    }
    // (A page in a view the run didn't ask for measures something else.)
    const view = await this.evaluate(`localStorage.getItem('arko.view')`);
    if (view !== this.view) this.failures.push(`the page opened in the view ${view}, not ${this.view}`);
    this.lineHeight = await this.evaluate('__meter.lineHeight()');
    await this.settle(null);
  }

  async close() {
    await this.cdp.send('Target.closeTarget', { targetId: this.target }).catch(() => {});
    await this.cdp.send('Target.disposeBrowserContext', { browserContextId: this.context }).catch(() => {});
  }

  async metrics(width, height) {
    this.width = width;
    this.height = height;
    await this.cdp.send('Emulation.setDeviceMetricsOverride', {
      width, height, deviceScaleFactor: this.size.dpr, mobile: this.size.mobile,
    }, this.session);
  }

  async beginFrame() {
    this.frameTime += 1000 / 60;
    await this.cdp.send('HeadlessExperimental.beginFrame', { frameTimeTicks: this.frameTime, interval: 1000 / 60, noDisplayUpdates: false }, this.session);
  }

  /// The page as drawn, in device pixels, as a PNG. Frames are drawn first,
  /// so what the page just changed is painted, and while the screenshot
  /// waits for its frame. (A frame's own screenshot is at the window's
  /// scale, not the emulated pixel ratio.)
  async capture() {
    for (let at = 0; at < 3; at++) await this.beginFrame();
    let done = false;
    const shot = this.cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, this.session)
      .finally(() => { done = true; });
    for (let at = 0; at < 100 && !done; at++) {
      await this.beginFrame();
      await sleep(5);
    }
    const png = Buffer.from((await shot).data, 'base64');
    const [width, height] = [png.readUInt32BE(16), png.readUInt32BE(20)];
    const [wanted, high] = [Math.round(this.width * this.size.dpr), Math.round(this.height * this.size.dpr)];
    if (Math.abs(width - wanted) > 1 || Math.abs(height - high) > 1) {
      throw new Error(`a screenshot of ${width}×${height} device px, not ${wanted}×${high}`);
    }
    return png;
  }

  /// Draws a frame and counts how its lines moved from the last one's,
  /// under the step under way (none for the reader's own moves). Returns
  /// whether the screen stood still.
  async frame() {
    await this.beginFrame();
    const shot = await this.shot();
    if (!shot || shot.measuredBetweenPaints) return false;
    if (TRACE && String(this.step).startsWith(TRACE) && this.last && this.traced !== this.last) {
      console.log(`-- before, top ${this.last.scrollTop} end ${this.last.end} bottom ${this.last.bottom}`);
      for (const [y, words, x, key] of [...this.last.lines].sort((a, b) => a[0] - b[0])) console.log(`   ${y} ${x} ${key} ${words.map(([word]) => word).join(' ').slice(0, 60)}`);
    }
    if (TRACE && String(this.step).startsWith(TRACE)) {
      this.traced = shot;
      console.log(`-- ${this.step} top ${shot.scrollTop} range ${shot.scrollHeight}-${shot.clientHeight} end ${shot.end} bottom ${shot.bottom} following ${shot.following} choice ${shot.choice} marker "${shot.marker}"`);
      for (const [y, words, x, key] of [...shot.lines].sort((a, b) => a[0] - b[0])) console.log(`   ${y} ${x} ${key} ${words.map(([word]) => word).join(' ').slice(0, 60)}`);
    }
    this.followerFollows(shot);
    const moved = this.last ? this.compare(this.last, shot) : 0;
    const same = this.last && moved === 0 && sameLines(this.last, shot) && this.last.scrollTop === shot.scrollTop;
    this.last = shot;
    return same;
  }

  /// Every frame of a follower that nothing holds or caps follows, with no
  /// marker and the end on the bottom edge, no row of it below the edge and
  /// no blank below it, but for a transcript shorter than the view, which
  /// shows from its start. Once a step, the first frame that doesn't fails
  /// the run.
  followerFollows(shot) {
    if (shot.choice !== 'follow' || shot.held || shot.capped) return;
    const below = shot.endRaw !== null && shot.endRaw - shot.edgeRaw >= 1;
    const blank = shot.endRaw !== null && !shot.start && shot.edgeRaw - shot.endRaw >= 1;
    if (shot.following && !shot.marker && !below && !blank) return;
    const step = this.step ?? "the reader's own move";
    this.stranded ??= new Set();
    if (this.stranded.has(step)) return;
    this.stranded.add(step);
    this.failures.push(`a follower nothing held or capped didn't follow at "${step}" (${this.view}), ${shot.following ? 'following' : 'not following'}, marker "${shot.marker}", the end at ${shot.endRaw} against the bottom edge at ${shot.edgeRaw}`);
  }

  /// Runs `input` (a DevTools call that may wait for a frame) while frames
  /// are drawn.
  async during(input) {
    let done = false;
    const sent = input().catch(() => {}).finally(() => { done = true; });
    for (let at = 0; at < 30 && !done; at++) await this.frame();
    // (An input the page never answers, such as a key a dialog took, is
    // let go after its frames.)
    await Promise.race([sent, sleep(200)]);
  }

  async shot() {
    const shot = await this.evaluate('__meter.measure()');
    if (shot) shot.ids = lineIds(shot);
    return shot;
  }

  /// Waits until the page took more of the stream's events than `before`,
  /// or a while.
  async delivered(before, ms = 400) {
    const until = Date.now() + ms;
    for (;;) {
      const now = await this.evaluate('__meter.events');
      if (now > before) {
        await sleep(8);
        return;
      }
      if (Date.now() > until) return;
      await sleep(2);
    }
  }

  async events() {
    return this.evaluate('__meter.events');
  }

  /// Asks the session for `request`, and waits until the page has it.
  async feed(request) {
    const before = await this.events();
    const answer = await this.agent.ask(request);
    await this.delivered(before);
    return answer;
  }

  /// Starts counting frames under `step` (none for the reader's own
  /// moves). `below` is the device pixel row of a fold the reader toggled,
  /// below which lines aren't counted and above which a line counts that
  /// moves at all, and `viewport` says the transcript's height changes.
  begin(step, { below = null, foldTop = null, viewport = false } = {}) {
    this.step = step;
    this.below = below;
    this.foldTop = foldTop;
    this.viewport = viewport;
  }

  /// Draws frames until the screen is still, counted under `step`.
  async settle(step, options = {}) {
    if (step !== undefined) this.begin(step, options);
    let still = 0;
    for (let at = 0; at < 120; at++) {
      still = (await this.frame()) ? still + 1 : 0;
      if (still >= 3 && at >= 3) break;
    }
    this.begin(null);
  }

  /// The highest device pixel row of `before` at which a line changed, went,
  /// or came between the two frames, inside the screen.
  changeAt(before, after) {
    // (Where the view scrolled, a line at an edge may only have come into
    // sight.)
    const still = before.scrollTop === after.scrollTop && before.clientHeight === after.clientHeight;
    const margin = still ? 0 : this.lineHeight;
    const inside = (y, shot) => y >= shot.top - this.lineHeight + margin && y < shot.bottom - margin;
    let at = Infinity;
    for (const [id, line] of before.ids) {
      const now = after.ids.get(id);
      if ((!now && inside(line.y, before)) || (now && now.text !== line.text)) at = Math.min(at, line.y);
    }
    const kept = [...after.ids.entries()].filter(([id]) => before.ids.has(id)).sort((a, b) => a[1].y - b[1].y);
    for (const [id, line] of after.ids) {
      if (before.ids.has(id) || !inside(line.y, after)) continue;
      // (Below the line above it that both frames show.)
      const above = kept.filter(([, other]) => other.y < line.y).pop();
      at = Math.min(at, above ? before.ids.get(above[0]).y + 1 : before.top);
    }
    return at;
  }

  /// Counts how the lines of `after` moved from `before`.
  compare(before, after) {
    const { step, below, viewport } = this;
    if (before.choice === 'read' && after.choice === 'follow') this.followsAgain();
    const following = before.following && after.following;
    const changed = this.changeAt(before, after);
    const blank = Math.max(0, before.bottom - before.end);
    let rows = 0;
    let line = null;
    let room = 0;
    let pushed = 0;
    let highest = null;
    let up = 0;
    let sideways = 0;
    let sidewaysLine = null;
    for (const [id, was] of before.ids) {
      const { y: from, x, text } = was;
      const now = after.ids.get(id);
      if (!now) continue;
      // (By how far it moved, as a line on a half device pixel rounds
      // either way with float noise that moves nothing drawn.)
      const to = from + shift(was, now);
      if (below !== null && from > below) continue;
      if (to < from) up = Math.max(up, from - to);
      // (A line that keeps its text and its row keeps its column too.)
      if (to === from && now.text === text && now.x !== x && !(after.endZone !== null && to >= after.endZone)) {
        if (Math.abs(now.x - x) > sideways) {
          sideways = Math.abs(now.x - x);
          sidewaysLine = { id, from: x, to: now.x, text };
        }
      }
      // (A line whose text changed is the change itself, such as a word
      // that becomes code as its closing mark comes.)
      if (now.text !== text) continue;
      // (In the frame of a toggle, the clicked line and every line above it
      // stay where they were, and the moves below don't apply.)
      const toggled = below !== null;
      // ("Working…" and the notes waiting at the end make room below.)
      if (!toggled && after.endZone !== null && now.y >= after.endZone && (to > from || !following)) {
        room = Math.max(room, Math.abs(to - from));
        continue;
      }
      // (Following, a line may go up as what comes at the end pushes it,
      // but not in the frame of a toggle.)
      let moved = to > from || !following || toggled ? Math.abs(to - from) : 0;
      // (Lines below a change on the screen move with it. Following, they
      // go down into the blank below the end and no further.)
      if (!toggled && from > changed && moved > 0 && (!following || moved <= blank)) {
        pushed = Math.max(pushed, moved);
        moved = 0;
      }
      if (highest === null || from < highest.from) highest = { from, to };
      if (moved > rows) {
        rows = moved;
        line = { id, from, to, text };
      }
    }
    if (step === null || step === undefined) return 0;
    const blankLeft = after.following ? excessBlank(after) : 0;
    if (blankLeft > 0) {
      this.meter.tally(this.meter.blanks, `${step}|${this.view}`).add(blankLeft);
      this.failures.push(`${blankLeft} device px of blank below the end at "${step}" (${this.view})`);
    }
    const key = (kind) => `${kind}|${step}|${this.view}`;
    // A fold closed brings every line down by the blank it would leave.
    if (rows > 0 && below !== null && step === CLOSES && closedDown(before, after, below) !== null) {
      this.meter.tally(this.meter.allowed, key('a fold closed brings the end to the bottom')).add(rows);
      rows = 0;
      line = null;
    }
    // A fold a follower opens grows as output does. Every line on its row and
    // above goes up alike by what the transcript grew past the blank below
    // the end, so the end stays on the bottom edge, or by less where what it
    // opened goes on below the edge.
    const wasAtEnd = before.choice === 'follow' && !before.marker && before.endRaw < Math.ceil(before.edgeRaw) + 1;
    if (rows > 0 && below !== null && step === OPENS && wasAtEnd && after.endRaw !== null) {
      const up = upAlike(before, after, below);
      const past = after.content - before.content - blankBelow(before);
      const ends = after.following && Math.round(blankBelow(after)) === 0;
      const capped = this.foldTop !== null && after.end > after.bottom
        && Math.abs(this.foldTop - up - after.top) <= 1;
      if (up !== null && ((Math.abs(up - past) <= 1 && ends) || (up < past && capped))) {
        this.meter.tally(this.meter.allowed, key("a follower's fold opens")).add(rows);
        rows = 0;
        line = null;
      }
    }
    // A follower's end that gets shorter brings every line down alike by as
    // much as the transcript got shorter, so the end stays on the bottom edge.
    if (rows > 0 && below === null && following && !viewport && after.endRaw !== null) {
      const down = downAlike(before, after);
      if (down !== null && Math.abs(down - (before.content - after.content)) <= 1 && Math.round(blankBelow(after)) === 0) {
        this.meter.tally(this.meter.allowed, key("a follower's end gets shorter")).add(rows);
        rows = 0;
        line = null;
      }
    }
    if (room > 0) this.meter.tally(this.meter.allowed, key('the end makes room')).add(room);
    if (pushed > 0) this.meter.tally(this.meter.allowed, key('below a change on the screen')).add(pushed);
    // While following, a shorter view moves the lines up, and a taller one
    // gives that back first. What is owed starts, when following starts,
    // at what shorter views hid at the bottom while reading, and a taller
    // view while reading takes from both.
    const taller = after.clientHeight - before.clientHeight;
    this.shrunk = Math.max(0, this.shrunk - taller);
    if (taller > 0) this.hidden = Math.max(0, this.hidden - taller);
    else if (before.choice === 'read' && after.choice === 'read') {
      this.hidden += Math.max(0, -taller - blank / after.dpr);
    }
    if (viewport && following) {
      // (What the shorter view hid, by how far the lines on the screen in
      // both frames went up, or where none stayed on it, by how far the
      // transcript scrolled to keep its end in sight, at most what the view
      // lost.)
      const scrolled = Math.max(0, Math.min(-taller, after.scrollTop - before.scrollTop));
      if (taller < 0) this.owed += Math.max(up, Math.round(scrolled * after.dpr));
      // (A taller view brings a follower's lines down with its bottom edge,
      // the end on it.)
      const pinned = after.endRaw !== null && Math.round(blankBelow(after)) === 0;
      const down = rows > 0 ? downAlike(before, after) : null;
      const growth = Math.round(after.edgeRaw - before.edgeRaw);
      const onEdge = pinned && Math.abs(down - growth) <= 1;
      const atStart = after.start && down <= growth + 1;
      if (down !== null && growth > 0 && (onEdge || atStart)) {
        this.meter.tally(this.meter.allowed, key('a taller view brings the end down')).add(rows);
        this.owed = Math.max(0, this.owed - rows);
        rows = 0;
      }
      if (!pinned && taller > 0 && down !== null && down <= this.owed + 1) {
        this.meter.tally(this.meter.allowed, key('a taller view gives back')).add(rows);
        this.owed = Math.max(0, this.owed - rows);
        rows = 0;
      }
    } else if (taller > 0) {
      // (Reading, a taller view gives back what shorter ones took while
      // the reader followed as earlier lines at its top where it would
      // leave blank below the end, every line coming down alike.)
      const down = rows > 0 ? downAlike(before, after) : null;
      const pinned = after.endRaw !== null && Math.round(blankBelow(after)) === 0;
      if (down !== null && (pinned || after.start) && down <= this.owed + 1) {
        this.meter.tally(this.meter.allowed, key("a taller view gives back to a reader")).add(rows);
        rows = 0;
      }
      this.owed = Math.max(0, this.owed - taller * after.dpr);
    }
    if (sideways > rows) {
      rows = sideways;
      line = { ...sidewaysLine, sideways: true };
    }
    const reader = following ? 'following' : 'scrolled up';
    this.meter.steps.add(step);
    this.meter.tally(this.meter.tallies, `${step}|${this.view}|${reader}`).add(rows);
    this.meter.tally(this.meter.sizes, `${this.size.name}|${this.view}|${reader}`).add(rows);
    if (rows > 0 && line) {
      const what = /Working…/.test(line.text) ? 'Working…' : 'other';
      const how = line.sideways ? 'sideways'
        : below !== null ? 'toggled'
        : viewport ? 'the view changed'
        : !following ? 'scrolled up'
        : highest && highest.to > highest.from ? 'all down'
        : before.start && after.start ? 'short'
        : blank > 0 ? 'blank below the end'
        : 'at the end';
      const cause = `${how}, ${what}`;
      this.meter.tally(this.meter.causes, `${cause}|${step}|${this.view}`).add(rows);
      const exampleKey = `${cause}|${step}|${this.view}`;
      const known = this.meter.examples.get(exampleKey);
      if (!known || rows > known[0]) {
        this.meter.examples.set(exampleKey, [rows, describe(this, before, after, line, rows)]);
      }
      if (VERBOSE) console.log(`moved ${rows}px: ${step} ${this.view} ${this.size.name} ${cause} ${line.id} ${line.from}→${line.to} raw ${before.ids.get(line.id)?.raw} → ${after.ids.get(line.id)?.raw}`);
    }
    return rows;
  }

  /// A round trip, the screen after `back` against the one before `out`,
  /// with nothing between. A panel's is checked where the reader is as
  /// before, and `any` checks it whatever they are.
  async trip(kind, out, back, { any = false } = {}) {
    if (!this.last) return;
    const before = this.last;
    const wasFollowing = before.following;
    await out();
    await back();
    const after = this.last;
    const key = `${kind}|${this.view}`;
    if (!this.meter.trips.has(key)) this.meter.trips.set(key, { trips: 0, failed: 0, max: 0 });
    const trip = this.meter.trips.get(key);
    trip.trips++;
    let worst = 0;
    let worstLine = null;
    for (const [id, line] of before.ids) {
      const { y, text } = line;
      const now = after.ids.get(id);
      if (!now) continue;
      const moved = Math.abs(shift(line, now));
      if (moved > worst) { worst = moved; worstLine = { id, from: y, to: now.y, text }; }
    }
    if (worst > 0 && (any || wasFollowing === after.following)) {
      trip.failed++;
      trip.max = Math.max(trip.max, worst);
      if (!this.meter.tripExamples.has(key) || worst > (this.meter.tripMax?.[key] ?? 0)) {
        this.meter.tripMax = { ...(this.meter.tripMax ?? {}), [key]: worst };
        this.meter.tripExamples.set(key, describe(this, before, after, worstLine, worst));
      }
    }
  }

  // ----- the reader -----

  /// The wheel at the transcript's middle, `delta` CSS pixels (up is less
  /// than 0), a step at a time.
  async wheel(delta) {
    const box = await this.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    if (this.size.mobile) {
      // A finger, as the page sees it once the browser has scrolled.
      await this.evaluate(`document.getElementById('log').scrollBy({ top: ${delta}, behavior: 'instant' })`);
      return;
    }
    const steps = Math.max(1, Math.round(Math.abs(delta) / 100));
    for (let at = 0; at < steps; at++) {
      // (Chromium takes an emulated wheel's delta in device pixels.)
      await this.during(() => this.cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseWheel', x: box[0], y: box[1], deltaX: 0, deltaY: (delta / steps) * this.size.dpr,
      }, this.session));
    }
  }

  /// A reader who keeps scrolled up and follows again scrolls up a few lines.
  async scrollUp() {
    if (!this.scrolled || !this.last?.following) return;
    const lines = 2 + this.rng.below(6);
    await this.wheel(-(lines * this.lineHeight) / this.size.dpr);
    await this.settle(null);
  }

  /// A press and a release at `x`, `y` (CSS pixels).
  async click(x, y) {
    for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
      await this.during(() => this.cdp.send('Input.dispatchMouseEvent', {
        type, x, y, button: type === 'mouseMoved' ? 'none' : 'left', clickCount: 1,
      }, this.session));
    }
  }

  async key(key, code, text, modifiers = 0) {
    const keyCode = { Enter: 13, Escape: 27, Backspace: 8, End: 35, '/': 191 }[key] ?? 0;
    await this.during(() => this.cdp.send('Input.dispatchKeyEvent', {
      type: text ? 'keyDown' : 'rawKeyDown', key, code, text, unmodifiedText: text, windowsVirtualKeyCode: keyCode, modifiers,
    }, this.session));
    await this.during(() => this.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: keyCode, modifiers }, this.session));
  }

  async type(text) {
    await this.during(() => this.cdp.send('Input.insertText', { text }, this.session));
  }

  /// The reader clicks the marker, which is End, and follows again.
  async toEnd() {
    this.jumping = true;
    const at = await this.evaluate(`(() => { const j = document.querySelector('.jump.shown'); if (!j) return null; const r = j.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    if (at && this.rng.chance(50)) {
      await this.click(at[0], at[1]);
    } else {
      // End, with the focus out of the message box.
      await this.evaluate('document.activeElement && document.activeElement.blur()');
      await this.key('End', 'End');
    }
    await this.settle(null);
    this.jumped();
  }

  /// Following starts, owing the lines shorter views hid while reading.
  /// (End, the marker, and sending owe more, `jumped`.)
  followsAgain() {
    if (!this.jumping) this.owed = this.hidden * this.size.dpr;
    this.hidden = 0;
  }

  /// End, the marker, or sending went to the end, owing all that shorter
  /// views took.
  jumped() {
    this.owed = Math.max(this.owed, this.shrunk * this.size.dpr);
    this.hidden = 0;
    this.jumping = false;
  }

  /// Toggles the lowest fold among the last lines on the screen, or toggles
  /// back the one the reader toggled.
  async toggle() {
    const opened = this.opened;
    this.opened = null;
    const fold = await this.evaluate(`(() => {
      const log = document.getElementById('log');
      const box = log.getBoundingClientRect();
      const bottom = box.top + log.clientHeight;
      const folds = [...document.querySelectorAll('#rows summary, #rows button.call-line, #rows .record-outcome[aria-expanded]')]
        .map((element) => ({ element, rect: element.getBoundingClientRect() }))
        .filter(({ rect }) => rect.height > 0 && rect.top >= box.top && rect.bottom <= bottom);
      const wanted = ${JSON.stringify(opened)};
      let found;
      if (wanted) {
        found = folds.find(({ element }) => element.closest('[data-row]')?.getAttribute('data-row') === wanted);
      } else {
        const near = folds.filter(({ rect }) => rect.top >= bottom - 8 * ${this.lineHeight / this.size.dpr});
        found = near[near.length - 1];
      }
      if (!found) return null;
      const details = found.element.closest('details');
      const open = details ? details.open : found.element.getAttribute('aria-expanded') === 'true';
      return {
        row: found.element.closest('[data-row]')?.getAttribute('data-row'),
        x: found.rect.left + Math.min(40, found.rect.width / 2),
        y: found.rect.top + found.rect.height / 2,
        top: Math.round(found.rect.top * devicePixelRatio),
        bottom: Math.round(found.rect.bottom * devicePixelRatio),
        open,
      };
    })()`);
    if (!fold) return;
    if (!opened) this.opened = fold.row;
    const step = fold.open ? CLOSES : OPENS;
    // (The clicked line is the summary's first line, its words above its
    // bottom.)
    this.begin(step, { below: fold.bottom - 1, foldTop: fold.top });
    await this.click(fold.x, fold.y);
    await this.settle();
    if (step === CLOSES) this.closedClean();
    // Now and then the reader scrolls down to read what they opened, and
    // closes it there.
    if (!opened && !fold.open && this.reads.chance(50)) {
      await this.wheel(((1 + this.reads.below(12)) * this.lineHeight) / this.size.dpr);
      await this.settle(null);
      await this.toggle();
      return;
    }
    await this.scrollUp();
  }

  /// A fold closed left no blank below the end, unless the whole of a
  /// transcript shorter than the view shows.
  closedClean() {
    const shot = this.last;
    if (!shot || shot.endRaw === null) return;
    const blank = Math.round(shot.edgeRaw - shot.endRaw);
    if (blank > 0 && !shot.start) this.failures.push(`a fold closed and left ${blank} device px of blank below the end (${this.view}, ${this.size.name}, ${shot.choice})`);
  }

  /// The reader shows the cut line of the question card `row` whole, or
  /// cuts it again, by `key` (Enter or Space) on the line, which takes the
  /// focus, where the screen shows it.
  async keyLine(row, key) {
    const line = await this.evaluate(`(() => {
      const log = document.getElementById('log');
      const box = log.getBoundingClientRect();
      const line = document.querySelector('#rows [data-row="${row}"] .record-outcome[aria-expanded]');
      if (!line) return null;
      const rect = line.getBoundingClientRect();
      if (rect.top < box.top || rect.bottom > box.top + log.clientHeight) return null;
      line.focus({ preventScroll: true });
      return { open: line.getAttribute('aria-expanded') === 'true', bottom: Math.round(rect.bottom * devicePixelRatio) };
    })()`);
    if (!line) return;
    this.begin(line.open ? CLOSES : OPENS, { below: line.bottom - 1 });
    await this.key(key, key === ' ' ? 'Space' : key);
    await this.settle();
    if (line.open) this.closedClean();
    await this.scrollUp();
  }

  // ----- the agent -----

  async meanwhile() {
    let notice = false;
    if (this.rng.chance(6)) {
      await this.feed({ do: 'notice', text: this.some(3, 12), warn: this.rng.chance(50) });
      await this.settle('notice');
      notice = true;
    }
    if (this.job && this.rng.chance(10)) {
      await this.feed({ do: 'job_ended', job: this.job });
      this.job = null;
      await this.settle('job running → finished');
    }
    if (!this.waiting && this.rng.chance(2)) {
      const seq = ++this.seq;
      await this.feed({ do: 'note', text: `Also ${this.some(2, 8)}`, seq });
      this.waiting = seq;
      await this.settle('message waits');
    }
    if (this.rng.chance(8)) await this.toggle();
    if (this.rng.chance(FULL ? 3 : 2)) await this.panel();
    return notice;
  }

  async readWaiting() {
    if (!this.waiting) return;
    await this.feed({ do: 'read', seq: this.waiting });
    this.waiting = null;
    await this.settle('waiting message read');
  }

  async think() {
    if (this.live === 'reply') return;
    await this.feed({ do: 'think', text: `${this.some(2, 4)} ` });
    this.live = 'thought';
    await this.settle('Working… → thought');
    for (let at = this.rng.below(5); at > 0; at--) {
      const n = 2 + this.rng.below(10);
      const more = this.rng.below(6) === 0 ? `\n\n${this.words(n)} ` : `${this.words(n)} `;
      await this.feed({ do: 'think', text: more });
      await this.settle('thought streams');
      await this.meanwhile();
    }
  }

  // A code run. Its call and its code come together, then each call its
  // code makes starts and ends on the run's row, a few of them refused, then
  // its result comes. Now and then its code is longer than a preview shows.
  async codeRun() {
    const purpose = this.words(3);
    const lines = this.rng.chance(30) ? 17 + this.rng.below(10) : 1 + this.rng.below(6);
    const code = Array.from({ length: lines }, () => this.some(2, 4)).join('\n');
    const step = this.live === 'thought' ? 'thought → call' : 'Working… → call';
    const { call: run } = await this.feed({ do: 'call', tool: 'run_code', parameters: { code, purpose } });
    this.calls.push({ kind: 'code', target: purpose });
    await this.settle(step);
    await this.meanwhile();
    for (let n = 1 + this.rng.below(4); n > 0; n--) {
      const target = `${this.folder}/${this.words(1)}.rs`;
      const { call } = await this.feed({ do: 'nested', run, tool: 'read_file', parameters: { path: target } });
      await this.settle("code run's call starts");
      await this.meanwhile();
      const refused = this.rng.chance(15);
      await this.feed({
        do: 'nested_end', run, call, tool: 'read_file',
        outcome: refused ? 'refused' : 'finished',
        output: refused ? 'Refused.' : `1 | ${this.some(2, 3)}\n2 | ${this.some(2, 3)}`,
      });
      await this.settle("code run's call ends");
      await this.meanwhile();
    }
    const output = Array.from({ length: 1 + this.rng.below(4) }, () => this.some(1, 4)).join('\n');
    await this.feed({ do: 'result', call: run, tool: 'run_code', output });
    this.live = 'result';
    await this.settle('call → its result');
    await this.meanwhile();
  }

  async call() {
    if (this.runs.chance(15)) {
      [this.rng, this.runs] = [this.runs, this.rng];
      await this.codeRun();
      [this.rng, this.runs] = [this.runs, this.rng];
    }
    const last = this.calls[this.calls.length - 1];
    const folder = this.folder;
    let kind;
    let target;
    let tool;
    let parameters;
    const pick = this.rng.below(20);
    if (pick <= 6) {
      kind = 'read';
      target = `${folder}/${this.name('f')}.rs`;
    } else if (pick <= 11) {
      if (last && ['read', 'edit'].includes(last.kind)) {
        kind = this.rng.chance(75) ? 'edit' : 'read';
        target = last.target;
      } else {
        kind = 'edit';
        target = `${folder}/${this.name('f')}.rs`;
      }
    } else if (pick <= 17 || this.job) {
      kind = 'command';
      target = `cargo test ${this.words(2)}`;
    } else {
      kind = 'job';
      target = `npm run ${this.words(2)}`;
    }
    switch (kind) {
      case 'read': tool = 'read_file'; parameters = { path: target }; break;
      case 'edit': tool = 'edit_file'; parameters = { path: target, old_string: this.words(2), new_string: this.words(3) }; break;
      default: tool = 'shell'; parameters = { command: target }; break;
    }
    const joins = last && kind !== 'job' && (last.kind === kind || (['read', 'edit'].includes(last.kind) && ['read', 'edit'].includes(kind) && last.target === target));
    const step = joins ? (last.kind === kind ? 'call joins a row of its kind' : 'call joins a row of one file')
      : this.live === 'thought' ? 'thought → call' : 'Working… → call';
    const { call } = await this.feed({ do: 'call', tool, parameters });
    this.calls.push({ kind, target });
    await this.settle(step);
    await this.meanwhile();
    const lines = 1 + this.rng.below(6);
    let output;
    switch (kind) {
      case 'read': output = Array.from({ length: lines }, (_, n) => `${n + 1}\t${this.some(2, 6)}`).join('\n'); break;
      case 'edit': output = `Made 1 edit to ${target}.`; break;
      case 'job': {
        const { job } = await this.agent.ask({ do: 'job', text: target, call });
        this.job = job;
        output = `Started ${target} in the background.`;
        break;
      }
      default: output = `Exit code: 0\n${Array.from({ length: lines }, () => `${this.some(2, 5)} ok`).join('\n')}`;
    }
    await this.feed({ do: 'result', call, tool, output });
    this.live = 'result';
    await this.settle('call → its result');
    await this.meanwhile();
  }

  piece() {
    const words = this.some(1, 6);
    if (this.code) {
      if (this.rng.below(5) === 0) { this.code = false; return `\n\`\`\`\n\n${words}`; }
      return `\n${words}`;
    }
    const pick = this.rng.below(100);
    if (pick <= 7) return `\n\n${words}`;
    if (pick <= 17) {
      this.bold = !this.bold;
      return this.bold ? ` **${words}` : ` ${words}**`;
    }
    if (pick <= 23 && !this.bold) return `\n${this.rng.chance(50) ? '-' : `${1 + this.rng.below(3)}.`} ${words}`;
    if (pick <= 26 && !this.bold) return `\n\n## ${words}\n\n`;
    if (pick <= 31) return ` \`${words}\``;
    if (pick <= 35 && !this.bold) { this.code = true; return `\n\n\`\`\`\n${words}`; }
    if (pick <= 37 && !this.bold) return `\n| ${words} | ${this.some(1, 3)} |`;
    return ` ${words}`;
  }

  closeOpen() {
    const close = this.code ? '\n```\n' : this.bold ? '**' : '';
    this.code = false;
    this.bold = false;
    return close;
  }

  async reply() {
    const step = this.live === 'result' ? 'result → reply' : this.live === 'thought' ? 'thought → reply' : 'Working… → reply goes on';
    await this.feed({ do: 'text', text: this.some(1, 4) });
    this.calls = [];
    this.live = 'reply';
    await this.settle(step);
    for (let at = 6 + this.rng.below(FULL ? 24 : 14); at > 0; at--) {
      const piece = this.piece();
      for (const chunk of this.chunks(piece)) {
        await this.feed({ do: 'text', text: chunk });
        await this.settle('reply streams');
      }
      if (await this.meanwhile()) {
        // (The text goes on in an item of its own.)
        this.closeOpen();
        await this.feed({ do: 'text', text: this.some(1, 4) });
        await this.settle('reply streams');
      }
      if (this.rng.chance(FULL ? 6 : 3)) {
        // It pauses, and Working… shows after a while.
        const close = this.closeOpen();
        if (close) {
          await this.feed({ do: 'text', text: close });
          await this.settle('reply streams');
        }
        await this.evaluate('__meter.tick(2600)');
        this.live = 'working';
        await this.settle('reply pauses → Working…');
        if (this.rng.chance(50)) {
          await this.call();
          await this.feed({ do: 'text', text: this.some(1, 4) });
          this.calls = [];
          this.live = 'reply';
          await this.settle('result → reply');
        } else {
          await this.feed({ do: 'text', text: ` ${this.some(1, 4)}` });
          this.live = 'reply';
          await this.settle('Working… → reply goes on');
        }
      }
    }
    const close = this.closeOpen();
    if (close) {
      await this.feed({ do: 'text', text: close });
      await this.settle('reply streams');
    }
  }

  chunks(piece) {
    const cuts = [];
    for (let at = 1; at < piece.length; at++) {
      if (!(/\d/.test(piece[at]) && /\d/.test(piece[at - 1]))) cuts.push(at);
    }
    const at = [...new Set(Array.from({ length: this.rng.below(3) }, () => cuts[this.rng.below(cuts.length)]).filter((cut) => cut !== undefined))].sort((a, b) => a - b);
    const out = [];
    let from = 0;
    for (const cut of at) { out.push(piece.slice(from, cut)); from = cut; }
    out.push(piece.slice(from));
    return out;
  }

  // ----- panels, the message box, and the window -----

  async panel(kind) {
    const pick = kind ?? this.rng.below(6);
    if (pick === 0) {
      await this.trip('approval tray', async () => {
        const { id } = await this.feed({ do: 'approval', name: this.name('p') });
        this.approval = id;
        await this.settle('approval tray opens', { viewport: true });
      }, async () => {
        await this.feed({ do: 'approved', id: this.approval });
        await this.settle('approval tray closes', { viewport: true });
      });
    } else if (pick === 1) {
      const id = `q${++this.word}`;
      // (Every other ask has two questions, the first answered at length,
      // its line cut, which the reader shows whole and cut again while the
      // second is open.)
      const two = this.word % 2 === 0;
      const second = `q${++this.word}`;
      const also = two ? [{ id: second, text: `${this.words(4)}?` }] : [];
      await this.feed({ do: 'ask', id, text: `${this.some(3, 5)}?`, also, waits: false });
      await this.settle('question comes', { viewport: true });
      // The answer panel, opened by Alt+Q and closed by its ×, which leaves
      // the questions as they are, or closed and opened again where it
      // opened by itself as the questions came.
      const shows = () => this.evaluate(`!!document.querySelector('section.answers')`);
      const opens = async () => {
        this.begin('answer panel opens', { viewport: true });
        await this.during(() => this.cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'q', code: 'KeyQ', windowsVirtualKeyCode: 81, modifiers: 1 }, this.session));
        await this.during(() => this.cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'q', code: 'KeyQ', windowsVirtualKeyCode: 81, modifiers: 1 }, this.session));
        await this.settle();
        if (await shows()) this.meter.work('answer panel shown');
      };
      const closes = async () => {
        this.begin('answer panel closes', { viewport: true });
        await this.evaluate(`document.querySelector('section.answers .answers-head button')?.click()`);
        await this.settle();
      };
      const shown = await shows();
      if (shown) this.meter.work('answer panel shown');
      // (A panel that opened by itself leaves the keyboard where it was, and
      // Alt+Q gives it to the panel, so the trip takes it back out.)
      const reopens = async () => {
        await opens();
        await this.evaluate(`document.activeElement?.closest('section.answers') && document.activeElement.blur()`);
        await this.settle();
      };
      await this.trip('answer panel', shown ? closes : opens, shown ? reopens : closes);
      // (Every other ask with one question is settled elsewhere while the
      // reader is in its answer field. Its word takes the panel's place and
      // keeps its room until the reader closes it, so nothing moves, also
      // well past the 5 s such a word once stood for.)
      const typing = !two && this.word % 4 === 1;
      if (typing) await opens();
      const view = `document.getElementById('log').clientHeight`;
      const before = await this.evaluate(view);
      await this.feed({ do: 'answered', id, text: this.words(two ? 40 : 2) });
      await this.settle('question answered', { viewport: !typing });
      if (typing) {
        if ((await this.evaluate(`!!document.querySelector('section.answers.ended')`)) && (await this.evaluate(view)) === before) {
          this.meter.work('a settled question kept the panel\'s place');
        }
        await sleep(6000);
        await this.settle('question answered');
        this.begin('answer panel closes', { viewport: true });
        await this.evaluate(`document.querySelector('section.answers.ended .answers-head button')?.click()`);
        await this.settle();
      }
      if (two) {
        const row = await this.evaluate(`(() => {
          const line = [...document.querySelectorAll('#rows .record-outcome[aria-expanded]')].pop();
          return line ? line.closest('[data-row]').getAttribute('data-row') : null;
        })()`);
        // (By the mouse and by the keyboard, each way.)
        const kept = this.opened;
        for (const by of ['mouse', 'Enter', ' ', 'mouse']) {
          if (!row) break;
          const state = `(() => document.querySelector('#rows [data-row="${row}"] .record-outcome[aria-expanded]')?.getAttribute('aria-expanded') ?? null)()`;
          const was = await this.evaluate(state);
          if (by === 'mouse') {
            this.opened = row;
            await this.toggle();
          } else {
            await this.keyLine(row, by);
          }
          const now = await this.evaluate(state);
          if (was !== null && now !== null && was !== now) {
            this.meter.work(by === 'mouse' ? 'cut line toggled by a click' : by === 'Enter' ? 'cut line toggled by Enter' : 'cut line toggled by Space');
          }
        }
        this.opened = kept;
        await this.feed({ do: 'dismissed', id: second });
        await this.settle('question answered', { viewport: true });
      }
    } else if (pick === 2) {
      await this.focusBox();
      await this.trip('slash menu', async () => {
        this.begin('slash menu opens', { viewport: true });
        await this.type('/');
        await this.settle();
      }, async () => {
        this.begin('slash menu closes', { viewport: true });
        await this.key('Backspace', 'Backspace');
        await this.settle();
      });
    } else if (pick === 3) {
      await this.focusBox();
      await this.trip('message box', async () => {
        this.begin('message box grows', { viewport: true });
        for (let line = 0; line < 3; line++) {
          await this.type(`${this.words(2)}\n`);
        }
        await this.settle();
      }, async () => {
        await this.evaluate(`(() => { const area = document.querySelector('.field textarea'); area.select(); })()`);
        this.begin('message box shrinks', { viewport: true });
        await this.key('Backspace', 'Backspace');
        await this.settle();
      });
    } else if (pick === 4) {
      // (Not below 510 px, where the page takes a landscape phone's
      // smaller chrome, which is another look.)
      const by = Math.max(0, Math.min(Math.round(this.height * 0.15), this.height - 510));
      await this.trip('window', async () => {
        await this.metrics(this.width, this.height - by);
        await this.settle('window shorter', { viewport: true });
      }, async () => {
        await this.metrics(this.width, this.height + by);
        await this.settle('window taller', { viewport: true });
      });
    } else {
      const id = `r${++this.workers}`;
      await this.feed({ do: 'worker', id, text: `Task ${this.words(4)}` });
      await this.settle('worker starts');
      // (Every other worker runs another model, with a profile and a cost,
      // so its card's second line is long, and its time grows past a
      // minute. The card keeps its two lines.)
      if (this.workers % 2 === 0) {
        await this.feed({ do: 'worker_info', id, model: `model-${this.words(1)}`, effort: 'xhigh', profile: `profile-${this.words(1)}`, cost: 12.34 });
        await this.settle('worker starts');
        await this.evaluate('__meter.tick(75000)');
        await this.settle('worker starts');
      }
      await this.feed({ do: 'worker', id, change: 'finished', text: this.words(6) });
      await this.settle('worker ends');
    }
  }

  /// The reader goes through the other views and back, as Ctrl+O three
  /// times does in the terminal.
  async views() {
    const at = VIEWS.indexOf(this.view);
    const order = [...VIEWS.slice(at + 1), ...VIEWS.slice(0, at)];
    const reading = !this.last?.following;
    const blank = this.last ? this.last.bottom - this.last.end : 0;
    const go = async () => { for (const view of order) await this.pickView(view); };
    const back = async () => { await this.pickView(this.view); };
    if (reading || blank <= 0) await this.trip('views', go, back, { any: true });
    else { await go(); await back(); }
  }

  async pickView(view) {
    const index = VIEWS.indexOf(view);
    const menu = await this.evaluate(`(() => {
      const radio = document.querySelectorAll('.views button')[${index}];
      if (radio && radio.offsetParent) { radio.click(); return false; }
      document.querySelector('.view-pick button').click();
      return true;
    })()`);
    await this.settle(null);
    if (menu) {
      await this.evaluate(`document.querySelectorAll('.view-pick .menu button')[${index}].click()`);
      await this.settle(null);
    }
  }

  /// A worker starts and works, the reader opens its view and comes back,
  /// and the main view is as they left it.
  async worker() {
    const id = `r${++this.workers}`;
    await this.feed({ do: 'worker', id, text: `Task ${this.words(4)}` });
    await this.settle('worker starts');
    for (let at = 0; at < 3; at++) {
      await this.feed({ do: 'text', worker: id, text: `${this.some(4, 8)} ` });
    }
    await this.settle('worker starts');
    const card = await this.evaluate(`(() => {
      const cards = [...document.querySelectorAll('#rows .wcard')];
      const log = document.getElementById('log').getBoundingClientRect();
      const card = cards.reverse().find((card) => { const r = card.getBoundingClientRect(); return r.top >= log.top && r.bottom <= log.bottom; });
      if (!card) return null;
      const r = card.getBoundingClientRect();
      return [r.left + 20, r.top + r.height / 2];
    })()`);
    if (card) {
      await this.trip('worker view and back', async () => {
        await this.click(card[0], card[1]);
        await this.settle(null);
        await this.feed({ do: 'text', worker: id, text: `${this.some(4, 8)} ` });
        await this.settle(null);
      }, async () => {
        await this.key('Escape', 'Escape');
        await this.settle(null);
      }, { any: true });
    }
    await this.feed({ do: 'worker', id, change: 'finished', text: this.words(6) });
    await this.settle('worker ends');
  }

  /// The window gets narrower and wide again, which wraps the text again.
  async rewrap() {
    const by = Math.round(this.width * 0.2);
    await this.metrics(this.width - by, this.height);
    await this.settle(null);
    await this.metrics(this.width + by, this.height);
    await this.settle(null);
  }

  /// The reader sends a message, which goes to the end.
  async send() {
    this.jumping = true;
    await this.focusBox();
    await this.type(`Then ${this.words(3 + this.rng.below(8))}`);
    const before = await this.events();
    // (Ctrl+Enter sends on any device, as Enter makes a new line without a
    // fine pointer.)
    await this.key('Enter', 'Enter', '\r', 2);
    await this.delivered(before, 1500);
    await this.settle(null);
    this.jumped();
  }

  async focusBox() {
    // (As a tap or a click puts the focus there, without scrolling.)
    await this.evaluate(`(() => { const area = document.querySelector('.field textarea'); area && area.focus({ preventScroll: true }); })()`);
  }

  // ----- a turn -----

  async turn(at) {
    this.folder = `src/${this.name('d')}`;
    this.calls = [];
    if (this.rng.chance(40)) {
      // The reader sends it, which goes to the end, and scrolls up again.
      await this.send();
      await this.scrollUp();
      await this.feed({ do: 'started' });
    } else {
      await this.scrollUp();
      await this.feed({ do: 'user', text: `Please ${this.words(3 + this.rng.below(12))}` });
    }
    this.live = 'working';
    await this.settle('message → Working…');
    await this.meanwhile();
    // Each turn, one of the panels, and now and then the views, a worker's
    // view or another width.
    await this.panel((at + this.turnOffset) % 6);
    if (at === 0) await this.worker();
    if (at === 1) await this.views();
    if (at === 1) await this.rewrap();
    for (let part = 1 + this.rng.below(3); part > 0; part--) {
      if (this.rng.chance(60)) await this.think();
      for (let n = this.rng.below(6); n > 0; n--) {
        if (this.calls.length && this.rng.chance(40)) await this.think();
        await this.call();
      }
      if (this.rng.chance(30)) await this.readWaiting();
      if (this.rng.chance(20)) await this.think();
      await this.reply();
    }
    await this.readWaiting();
    await this.feed({ do: 'end' });
    await this.settle('turn ends');
    if (this.opened) await this.toggle();
    // A reader who scrolled up comes back to the end now and then.
    if (this.scrolled && at % 2 === 1) await this.toEnd();
  }
}

/// A follower opens the file's lines that a read of the session's last
/// call shows, taller than the screen, which caps the view at its line, and
/// notices come below it. Returns the row's item and an expression for the
/// fold's line, or what went wrong.
async function capByFold(run) {
  const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: 'src/last.rs' } });
  await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 15 }, (_, n) => `${n + 1}\t${run.words(4)}`).join('\n') });
  await run.settle(null);
  await run.press('End', 'End', 0, 35);
  const line = `[...document.querySelectorAll('#rows summary')].find((summary) => summary.textContent.includes('last.rs'))`;
  const id = await run.evaluate(`(${line})?.closest('[data-row]').dataset.id ?? null`);
  if (id === null) return 'no fold for the read';
  await run.evaluate(`(${line}).click()`);
  await run.settle(null);
  const opened = await run.look();
  if (opened.marker !== 'end' || opened.capped !== 'fold') return `the fold didn't cap the view (marker "${opened.marker}", capped "${opened.capped}")`;
  for (let at = 0; at < 22; at++) await run.feed({ do: 'notice', text: `Notice ${run.words(2)}` });
  await run.settle(null);
  return { id: Number(id), line: `(${line})` };
}

function sameLines(a, b) {
  if (a.ids.size !== b.ids.size) return false;
  for (const [id, { y }] of a.ids) if (b.ids.get(id)?.y !== y) return false;
  return true;
}

function describe(run, before, after, line, px) {
  const head = `${run.size.name}, ${run.view}: ${line.id} went from ${line.sideways ? 'column' : 'row'} ${line.from} to ${line.to} (device px, ${px} px), scrollTop ${before.scrollTop} → ${after.scrollTop}, range ${before.scrollHeight}−${before.clientHeight} → ${after.scrollHeight}−${after.clientHeight}, the end at ${before.end} → ${after.end} and the bottom edge at ${before.bottom} → ${after.bottom}, marker "${before.marker}" → "${after.marker}"\n`;
  const show = ([y, words, x, key]) => `${String(y).padStart(5)} ${String(x).padStart(4)} ${key.slice(0, 6).padEnd(6)} ${words.map(([word]) => word).join(' ').slice(0, 50)}`;
  const rows = [...before.lines].sort((a, b) => a[0] - b[0]).map(show);
  const now = [...after.lines].sort((a, b) => a[0] - b[0]).map(show);
  let out = head;
  for (let at = 0; at < Math.max(rows.length, now.length); at++) {
    out += `${(rows[at] ?? '').padEnd(68)} │ ${now[at] ?? ''}\n`;
  }
  return out;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// ----- the pixel cases -----

// The cases of FOLLOWING.md's section 10, each from a session of its own in
// a 1000×700 window, at pixel ratios 1, 1.25, 1.5, and 2. Deltas are in
// device pixels, and the inputs that wait carry their own times, so nothing
// sleeps.
const RATIOS = [1, 1.25, 1.5, 2];

/// The gap under the transcript's last item, to the composer's divider,
/// against the gap between two items of its kind (CSS px), em box to em box
/// for a row of text and frame to frame for a framed one. A kind's gap is
/// the table's step between two rows of its kind (an open row's next is an
/// open row) and its half-leading on both sides. `pair` is the gap of the
/// last two rows of its kind that stand together on the screen, if any.
const LAST_GAP = `(() => {
  const table = ${TABLE};
  const rows = document.getElementById('rows');
  const bottom = document.querySelector('.bottom');
  if (!rows || !bottom) return null;
  const divider = bottom.getBoundingClientRect().top;
  const shown = [...rows.children].filter((row) => row.getBoundingClientRect().height > 0);
  const last = shown[shown.length - 1];
  if (!last) return null;
  const kindOf = (row) => [...row.classList].filter((name) => name !== 'row' && name !== 'still' && name !== 'muted').sort().join(' ') + (table.isOpen(row) ? ' (open)' : '');
  const metrics = (row) => {
    const style = getComputedStyle(row);
    const number = (value) => parseFloat(value) || 0;
    const framed = table.framed(row);
    return {
      lead: table.leadOf(row),
      padTop: framed ? 0 : number(style.paddingTop) + number(style.borderTopWidth),
      padBottom: framed ? 0 : number(style.paddingBottom) + number(style.borderBottomWidth),
    };
  };
  const emTop = (row) => row.getBoundingClientRect().top + metrics(row).padTop + metrics(row).lead;
  const emBottom = (row) => row.getBoundingClientRect().bottom - metrics(row).padBottom - metrics(row).lead;
  const kind = kindOf(last);
  const own = table.kindOf(last);
  let pair = null;
  for (let at = shown.length - 2; at > 0 && pair === null; at--) {
    const [a, b] = [shown[at - 1], shown[at]];
    if (kindOf(a) === kind && kindOf(b) === kind) pair = emTop(b) - emBottom(a);
  }
  const standard = table.PX[table.step(own, table.nextOf(own))] + 2 * metrics(last).lead;
  return { kind, under: divider - emBottom(last), standard, pair, dpr: devicePixelRatio };
})()`;

/// Every shimmering label on the page, with where it stands (the header or
/// the live line), its words, how many text nodes draw them, the box its
/// words' glyphs take (CSS px), the part of it its box shows, and the boxes
/// of the elements in it that run an animation, which sweep its band.
const SHIMMERS = `(() => {
  const box = (rect) => ({ left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom });
  return [...document.querySelectorAll('.shimmer-label.shimmer')].filter((label) => label.getClientRects().length).map((label) => {
    const texts = [];
    const walk = document.createTreeWalker(label, NodeFilter.SHOW_TEXT);
    for (let node = walk.nextNode(); node; node = walk.nextNode()) if (node.data.trim()) texts.push(node);
    const range = document.createRange();
    if (texts.length) range.selectNodeContents(texts[0]);
    const glyphs = box(range.getBoundingClientRect());
    const own = box(label.getBoundingClientRect());
    const shown = { left: Math.max(glyphs.left, own.left), right: Math.min(glyphs.right, own.right), top: glyphs.top, bottom: glyphs.bottom };
    const bands = [label, ...label.querySelectorAll('*')]
      .filter((each) => getComputedStyle(each).animationName !== 'none' && each.getClientRects().length)
      .map((each) => box(each.getBoundingClientRect()));
    return { where: label.closest('#rows') ? 'live line' : 'header', text: texts[0]?.data ?? '', copies: texts.length, glyphs, own, shown, bands };
  });
})()`;

/// What's wrong with a shimmering label as SHIMMERS measured it at the
/// pixel ratio `ratio`, its words drawn more than once or a band whose box
/// doesn't start and end where its words show, within half a device pixel.
function shimmerProblems(label, ratio) {
  const problems = [];
  const half = 0.5 / ratio;
  if (label.copies !== 1) problems.push(`its words are drawn ${label.copies} times`);
  if (!label.bands.length) problems.push('it has no band');
  for (const band of label.bands) {
    if (Math.abs(band.left - label.shown.left) > half || Math.abs(band.right - label.shown.right) > half) {
      problems.push(`its band sweeps ${band.left.toFixed(2)}–${band.right.toFixed(2)} px, and its words show at ${label.shown.left.toFixed(2)}–${label.shown.right.toFixed(2)} px`);
    }
  }
  return problems;
}

/// The pixels of a PNG with 8 bits a channel (RGB or RGBA, not
/// interlaced), as Chromium's screenshots are, and its size.
function pixels(png) {
  const width = png.readUInt32BE(16);
  const height = png.readUInt32BE(20);
  const [depth, type, , , laced] = png.subarray(24, 29);
  if (depth !== 8 || (type !== 2 && type !== 6) || laced) throw new Error(`a PNG of depth ${depth}, type ${type}, interlace ${laced}`);
  const channels = type === 6 ? 4 : 3;
  const chunks = [];
  for (let at = 8; at < png.length;) {
    const length = png.readUInt32BE(at);
    if (png.toString('latin1', at + 4, at + 8) === 'IDAT') chunks.push(png.subarray(at + 8, at + 8 + length));
    at += 12 + length;
  }
  const raw = inflateSync(Buffer.concat(chunks));
  const stride = width * channels;
  const out = Buffer.alloc(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    const line = raw.subarray(y * (stride + 1) + 1, (y + 1) * (stride + 1));
    for (let x = 0; x < stride; x++) {
      const left = x >= channels ? out[y * stride + x - channels] : 0;
      const up = y > 0 ? out[(y - 1) * stride + x] : 0;
      const corner = x >= channels && y > 0 ? out[(y - 1) * stride + x - channels] : 0;
      let add = 0;
      if (filter === 1) add = left;
      else if (filter === 2) add = up;
      else if (filter === 3) add = (left + up) >> 1;
      else if (filter === 4) {
        const p = left + up - corner;
        const [a, b, c] = [Math.abs(p - left), Math.abs(p - up), Math.abs(p - corner)];
        add = a <= b && a <= c ? left : b <= c ? up : corner;
      }
      out[y * stride + x] = (line[x] + add) & 255;
    }
  }
  return { width, height, channels, data: out };
}

/// The ink of the device pixels of `image` in `rect` (CSS px at `ratio`):
/// each pixel's share of the way from the background, the region's most
/// common gray, to `ink`, the gray of its words. Its centroid, in device px.
function inkOf(image, rect, ratio, ink) {
  const x0 = Math.max(0, Math.floor(rect.left * ratio) - 2);
  const x1 = Math.min(image.width, Math.ceil(rect.right * ratio) + 2);
  const y0 = Math.max(0, Math.floor(rect.top * ratio) - 2);
  const y1 = Math.min(image.height, Math.ceil(rect.bottom * ratio) + 2);
  const gray = (x, y) => {
    const at = (y * image.width + x) * image.channels;
    return (image.data[at] + image.data[at + 1] + image.data[at + 2]) / 3;
  };
  const counts = new Map();
  for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) {
    const value = Math.round(gray(x, y));
    counts.set(value, (counts.get(value) ?? 0) + 1);
  }
  const background = [...counts].sort((a, b) => b[1] - a[1])[0]?.[0] ?? 0;
  let [sum, sx, sy] = [0, 0, 0];
  for (let y = y0; y < y1; y++) for (let x = x0; x < x1; x++) {
    const share = Math.min(1, Math.max(0, (gray(x, y) - background) / (ink - background)));
    sum += share;
    sx += share * x;
    sy += share * y;
  }
  return sum ? { sum, x: sx / sum, y: sy / sum } : { sum, x: 0, y: 0 };
}

/// Whether the ink of every shimmering label, drawn with its band halfway
/// across it, stands where the label's ink stands at rest, within half a
/// device pixel. Both are drawn in one color, the one that stands out most
/// from the page's background, so what differs is only where they stand.
async function inkProblems(run, ratio) {
  const labels = await run.evaluate(SHIMMERS);
  // (The page's policy lets no <style> in, so the colors come in a sheet
  // its script makes. The band stops halfway through its sweep.)
  const ink = await run.evaluate(`(() => {
    const [r, g, b] = getComputedStyle(document.body).backgroundColor.match(/[\\d.]+/g).map(Number);
    const ink = (r + g + b) / 3 > 127 ? 0 : 255;
    const color = 'rgb(' + [ink, ink, ink].join(', ') + ')';
    const sheet = new CSSStyleSheet();
    sheet.replaceSync('.shimmer-label { --text: ' + color + ' !important; --muted: ' + color + ' !important; color: ' + color + ' !important; }');
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    window.__meterInk = sheet;
    for (const animation of document.getAnimations()) {
      if (!animation.effect?.target?.closest?.('.shimmer-label')) continue;
      animation.pause();
      animation.currentTime = animation.effect.getComputedTiming().duration / 2;
    }
    return ink;
  })()`);
  const set = await run.evaluate(`(() => {
    const bands = document.getAnimations().filter((animation) => animation.effect?.target?.closest?.('.shimmer-label.shimmer'));
    return bands.length > 0
      && bands.every((animation) => animation.playState === 'paused' && Math.abs(animation.currentTime - animation.effect.getComputedTiming().duration / 2) < 1)
      && [...document.querySelectorAll('.shimmer-label.shimmer, .shimmer-label.shimmer *')].every((each) => getComputedStyle(each).color === 'rgb(${ink}, ${ink}, ${ink})');
  })()`);
  const shimmering = set ? pixels(await run.capture()) : null;
  await run.evaluate(`(() => { for (const label of document.querySelectorAll('.shimmer-label.shimmer')) { label.classList.remove('shimmer'); label.dataset.meterShimmer = '1'; } return true; })()`);
  const rest = set ? pixels(await run.capture()) : null;
  await run.evaluate(`(() => {
    for (const label of document.querySelectorAll('[data-meter-shimmer]')) { label.classList.add('shimmer'); delete label.dataset.meterShimmer; }
    document.adoptedStyleSheets = document.adoptedStyleSheets.filter((sheet) => sheet !== window.__meterInk);
    return true;
  })()`);
  if (!set) return ["the labels' colors and band couldn't be set to compare their ink"];
  const problems = [];
  for (const label of labels) {
    const rect = { left: label.own.left, right: label.own.right, top: Math.min(label.own.top, label.glyphs.top), bottom: Math.max(label.own.bottom, label.glyphs.bottom) };
    const [a, b] = [inkOf(shimmering, rect, ratio, ink), inkOf(rest, rect, ratio, ink)];
    if (!a.sum || !b.sum) {
      problems.push(`${label.where} "${label.text}": no ink ${a.sum ? 'at rest' : 'while it shimmers'}`);
      continue;
    }
    const [dx, dy] = [a.x - b.x, a.y - b.y];
    if (Math.abs(dx) > 0.5 || Math.abs(dy) > 0.5) {
      problems.push(`${label.where} "${label.text}": its ink while it shimmers stands ${dx.toFixed(2)}, ${dy.toFixed(2)} device px off its ink at rest`);
    }
  }
  return problems;
}

/// A command whose line is longer than a phone's, as a push and a look at
/// its CI run make.
const LONG_COMMAND = 'cd /home/ada/proj/wt/release && git push -u origin release-1.4 2>&1 | tail -3; sleep 8; gh run list --repo example/proj --branch release-1.4 --limit 3 --json databaseId,headSha,status,conclusion,event';

class Case extends Run {
  constructor(options) {
    super(options);
    this.base = Date.now() / 1000;
    this.at = 0;
  }

  /// Opens the page, from when its inputs' times count. (Chromium dates an
  /// input from before the page began as its start, which on a slow start
  /// would put inputs meant to be apart at one time.)
  async open(options) {
    await super.open(options);
    this.base = Date.now() / 1000;
    this.at = 0;
  }

  /// An input's time, `ms` after the case began.
  time(ms) {
    this.at = Math.max(this.at, ms);
    return this.base + ms / 1000;
  }

  async look() {
    const shot = await this.shot();
    this.last = shot;
    return shot;
  }

  /// A wheel event of `delta` device pixels (up is less than 0) at `ms`.
  async roll(delta, ms) {
    const box = await this.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await this.during(() => this.cdp.send('Input.dispatchMouseEvent', {
      type: 'mouseWheel', x: box[0], y: box[1], deltaX: 0, deltaY: delta, timestamp: this.time(ms),
    }, this.session));
    await this.settle(null);
    return this.look();
  }

  async press(key, code, ms, keyCode) {
    for (const type of ['rawKeyDown', 'keyUp']) {
      await this.during(() => this.cdp.send('Input.dispatchKeyEvent', { type, key, code, windowsVirtualKeyCode: keyCode, timestamp: this.time(ms) }, this.session));
    }
    await this.settle(null);
    return this.look();
  }

  async marker(ms) {
    const at = await this.evaluate(`(() => { const j = document.querySelector('.jump.shown'); if (!j) return null; const r = j.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    if (!at) return null;
    for (const type of ['mousePressed', 'mouseReleased']) {
      await this.during(() => this.cdp.send('Input.dispatchMouseEvent', { type, x: at[0], y: at[1], button: 'left', clickCount: 1, timestamp: this.time(ms) }, this.session));
    }
    await this.settle(null);
    return this.look();
  }

  /// Holds back the page's requests for the wholes of contents, as a slow
  /// connection would, until `letGo`.
  async holdWholes() {
    this.heldBack = [];
    await this.cdp.send('Fetch.enable', { patterns: [...this.patterns, { urlPattern: '*/api/result/*', requestStage: 'Request' }] }, this.session);
  }

  /// Lets the requests held back go, once one came, and holds no more.
  async letGo() {
    for (let at = 0; at < 200 && !this.heldBack.length; at++) await sleep(10);
    const held = this.heldBack;
    this.heldBack = null;
    for (const requestId of held) await this.cdp.send('Fetch.continueRequest', { requestId }, this.session);
    return held.length;
  }

  /// A transcript taller than the view, at its end and following.
  async fill(paragraphs = 24) {
    await this.feed({ do: 'user', text: `Please ${this.words(6)}` });
    for (let at = 0; at < paragraphs; at++) {
      await this.feed({ do: 'text', text: `${this.some(12, 8)}\n\n` });
    }
    await this.feed({ do: 'end' });
    await this.settle(null);
    return this.look();
  }

  /// Shortens the end by `device` pixels. A reader can scroll up by
  /// `read` pixels first to leave blank below the end.
  async blank(device, read = 0) {
    // (The spacer isn't an item, so the last item keeps its gap, as a
    // closed call's content does.)
    await this.evaluate(`(() => { const rows = document.getElementById('rows'); const spacer = document.createElement('div'); spacer.id = 'case-spacer'; spacer.className = 'closed'; spacer.style.height = '${device / this.size.dpr}px'; rows.appendChild(spacer); })()`);
    await this.settle(null);
    this.grown = await this.look();
    if (read) await this.roll(-read, 0);
    await this.evaluate(`document.getElementById('case-spacer').remove()`);
    await this.settle(null);
    return this.look();
  }

  /// How far the lines moved from `before` to `after`, in device pixels
  /// (down is more), by the lines both show, or null where they differ.
  static moved(before, after) {
    let moved = null;
    for (const [id, line] of before.ids) {
      const now = after.ids.get(id);
      if (!now) continue;
      const by = Math.round(now.raw - line.raw);
      if (moved === null) moved = by;
      else if (moved !== by) return NaN;
    }
    return moved ?? 0;
  }
}

async function pixelCases(cdp, agent) {
  const failures = [];
  const skipped = [];
  let count = 0;
  const play = async (ratio, name, body, view = 'full') => {
    if (CASE && !CASE.test(name)) return;
    count++;
    const run = new Case({ cdp, agent, meter: new Meter(), size: { name: `cases @${ratio}`, width: 1000, height: 700, dpr: ratio, mobile: name.startsWith('touch') }, view, scrolled: false, seed: 7 });
    try {
      await run.open();
      const problem = await body(run, ratio);
      if (problem === 'skipped') skipped.push(`@${ratio} ${name}`);
      else if (problem) failures.push(`@${ratio} ${name}: ${problem}`);
    } catch (error) {
      failures.push(`@${ratio} ${name}: ${error.stack ?? error}`);
    }
    for (const failure of run.failures) failures.push(`@${ratio} ${name}: ${failure}`);
    await run.close();
  };
  count++;
  for (const [start, endRaw, want] of [[true, 660, 0], [false, 660, 40], [false, 699.99, 0]]) {
    const got = excessBlank({ edgeRaw: 700, start, endRaw });
    if (got !== want) failures.push(`pixel case blank below the end: measured ${got}, not ${want}`);
  }
  // Check closing a fold with synthetic frames. Allow all lines at or above
  // the click to move down 30 device pixels if the end meets the bottom or
  // a short transcript starts at the top. Reject uneven, upward, or missing
  // movement, gaps with hidden lines above, and an end below the viewport.
  count++;
  {
    const frame = (lines, end, start = false) => ({
      ids: new Map(lines.map(([id, y]) => [id, { y, raw: y, base: y, font: 'f', text: id }])),
      endRaw: end,
      edgeRaw: 700,
      start,
    });
    const before = frame([['a', 100], ['b', 200], ['c', 300], ['d', 400]], 640);
    const cases = [
      ['down alike, the end on the edge', frame([['a', 130], ['b', 230], ['c', 330], ['d', 380]], 700), 30],
      ['a short transcript', frame([['a', 130], ['b', 230], ['c', 330]], 690, true), 30],
      ['down unequally', frame([['a', 130], ['b', 231], ['c', 330]], 700), null],
      ['up', frame([['a', 70], ['b', 170], ['c', 270]], 700), null],
      ['not at all', frame([['a', 100], ['b', 200], ['c', 300]], 700), null],
      ['blank left with lines hidden above', frame([['a', 130], ['b', 230], ['c', 330]], 690), null],
      ['the end below the edge', frame([['a', 130], ['b', 230], ['c', 330]], 760), null],
    ];
    for (const [name, after, want] of cases) {
      const got = closedDown(before, after, 300);
      if (got !== want) failures.push(`pixel case the close rule: ${name} gave ${got}, not ${want}`);
    }
  }
  // A cap must stop at the control, and a taller view brings the lines
  // down together. A move that misses either rule must still count.
  count++;
  {
    const frame = (ys, content, edge, end = edge) => ({
      ids: new Map(ys.map((y, i) => [i, { y, raw: y, base: y, font: 'f', text: String(i), x: 0 }])),
      lines: [], scrollHeight: content,
      top: 0, bottom: edge, end, endRaw: end, edgeRaw: edge, content, clientHeight: edge,
      choice: 'follow', following: end === edge, marker: end === edge ? '' : 'end',
      endZone: null, scrollTop: content - end, start: false, dpr: 1,
    });
    const compare = (step, before, after, options) => {
      const run = new Run({ cdp, agent, meter: new Meter(), size: { name: 'cases', dpr: 1 }, view: 'full', scrolled: false, seed: 7 });
      run.begin(step, options);
      return run.compare(before, after);
    };
    const before = frame([100, 150, 200], 1000, 700);
    const fold = { below: 200, foldTop: 200 };
    const cases = [
      ['capped at the top', OPENS, frame([-100, -50, 0], 1400, 700, 900), fold, 0],
      ['stopped below the top', OPENS, frame([90, 140, 190], 1400, 700, 1090), fold, 10],
      ['went above the top', OPENS, frame([-150, -100, -50], 1400, 700, 850), fold, 250],
      ['taller view', 'the window gets taller', frame([160, 210, 260], 1000, 760), { viewport: true }, 0],
      ['taller view with unequal moves', 'the window gets taller', frame([150, 160, 180], 1000, 760), { viewport: true }, 50],
    ];
    for (const [name, step, after, options, want] of cases) {
      const got = compare(step, before, after, options);
      if (got !== want) failures.push(`pixel case ${name}: measured ${got}, not ${want}`);
    }
    const short = { ...frame([100, 150, 200], 2500, 1711.5), dpr: 3, clientHeight: 522 };
    const tall = { ...frame([744, 794, 844], 2500, 2355), dpr: 3, clientHeight: 736 };
    const got = compare('the window gets taller', short, tall, { viewport: true });
    if (got !== 0) failures.push(`pixel case taller by a fractional CSS pixel: measured ${got}`);
  }
  const follows = (shot) => shot.choice === 'follow' && shot.following;
  const blankOf = (shot) => shot.bottom - shot.end;
  await play(1, 'tooltips follow the pointer and keyboard without covering a menu', async (run) => {
    await run.metrics(390, 520);
    await run.fill(2);
    await run.press('Tab', 'Tab', 0, 9);
    return run.evaluate(`(async () => {
      const settings = document.querySelector('[aria-label="Settings"][aria-haspopup]');
      const tip = () => document.querySelector('[role="tooltip"]');
      const point = type => settings.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType: 'mouse' }));
      if (!settings || !document.querySelector('[aria-label="Attach"]')) return 'missing accessible name';
      if (document.querySelector('[title], #rows > .row[data-tooltip]')) return 'native tooltip or message time';
      // Run the scheduled callbacks without depending on the wall clock.
      const later = window.setTimeout;
      let pending = [];
      window.setTimeout = fn => pending.push(fn);
      const flush = () => pending.splice(0).forEach(fn => fn());
      try {
        point('pointerover');
        if (tip()) return 'tooltip appeared immediately';
        flush();
        if (tip()?.textContent !== 'Settings') return 'no tooltip on hover';
        const rect = tip().getBoundingClientRect();
        if (rect.left < 4 || rect.right > innerWidth - 4 || rect.top < 4 || rect.bottom > innerHeight - 4) return 'tooltip off screen';
        point('pointerout');
        if (tip()) return 'tooltip stayed on pointer exit';
        settings.focus();
        flush();
        if (tip()?.textContent !== 'Settings') return 'no keyboard tooltip';
        window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
        if (tip()) return 'Escape left the tooltip open';
        settings.click();
        await new Promise(resolve => later(resolve, 0));
        if (!document.querySelector('dialog[open]')) return 'Settings did not open';
        point('pointerover');
        flush();
        if (tip()) return 'tooltip over an open dialog';
      } finally { window.setTimeout = later; }
      return null;
    })()`);
  });
  for (const theme of ['light', 'dark']) {
    await play(1, `selected rows have neutral fill and an inset edge in ${theme} mode`, async (run) => {
      await run.cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: theme }] }, run.session);
      await run.evaluate(`document.querySelector('[aria-label="Settings"][aria-haspopup]').click()`);
      await run.settle(null);
      await run.evaluate(`document.querySelector('button[aria-label="Theme"]').click()`);
      await run.settle(null);
      return run.evaluate(`(() => {
        const neutral = getComputedStyle(document.querySelector('.views [aria-checked="true"]')).backgroundColor;
        const track = document.querySelector('.switch[aria-label="Text replies"]');
        const warning = document.querySelector('.switch[aria-label="Outside the workspace"]');
        if (!track || !warning) return 'missing switch';
        const token = name => {
          track.style.color = 'var(' + name + ')';
          return getComputedStyle(track).color;
        };
        track.setAttribute('aria-checked', 'false');
        const off = getComputedStyle(track).backgroundColor;
        if (new Set(off.slice(4, -1).split(', ')).size !== 1) return 'off track is not grey';
        track.setAttribute('aria-checked', 'true');
        warning.setAttribute('aria-checked', 'true');
        if (getComputedStyle(track).backgroundColor !== token('--accent')) return 'switch lost its accent';
        if (getComputedStyle(warning).backgroundColor !== token('--warn-mark')) return 'missing warning on workspace access';
        const thumb = getComputedStyle(track.querySelector('span'));
        if (thumb.backgroundColor !== 'rgb(255, 255, 255)' || thumb.borderRadius !== '50%') return 'switch thumb is not round and white';
        for (const selector of ['.option[aria-checked="true"]', '.select-list [aria-selected="true"]']) {
          const row = document.querySelector(selector);
          if (!row) return 'missing ' + selector;
          const style = getComputedStyle(row);
          if (style.backgroundColor !== neutral || !style.boxShadow.includes('inset')) return 'missing neutral selection on ' + selector;
        }
        return null;
      })()`);
    });
  }
  for (const [ratio, width] of [[1, 1000], [2, 390]]) {
    await play(ratio, 'Working stays mounted while reads join the last row', async (run) => {
      await run.metrics(width, 520);
      await run.fill(8);
      await run.feed({ do: 'user', text: 'Read the files in src.' });
      const read = (file) => run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${file}.rs` } });
      const finish = ({ call }) => run.feed({ do: 'result', call, tool: 'read_file', output: '1 | fn main() {}' });
      await finish(await read('main'));
      await run.settle(null);
      const started = await run.evaluate(`(() => {
        const row = document.querySelector('#rows > .working');
        if (!row) return false;
        const { top, left, height } = row.getBoundingClientRect();
        const observer = new MutationObserver(records => {
          for (const record of records) {
            if ([...record.removedNodes].some(node => node.contains(row))) window.workingError = 'Working was detached';
          }
        });
        observer.observe(document.body, { childList: true, subtree: true });
        function check() {
          const rect = row.getBoundingClientRect();
          if (!row.isConnected || row !== document.querySelector('#rows > .working')) window.workingError = 'Working was replaced';
          else if (rect.top !== top || rect.left !== left || rect.height !== height) window.workingError = 'Working moved';
          else if (row.textContent !== 'Working…') window.workingError = 'Working changed to ' + row.textContent;
          requestAnimationFrame(check);
        }
        check();
        return true;
      })()`);
      if (!started) return 'Working missing after the first read';
      for (const file of ['lib', 'helper']) {
        const call = await read(file);
        await run.settle(null);
        await finish(call);
        await run.settle(null);
      }
      if (!await run.evaluate(`document.querySelector('#rows > .quiet:nth-last-child(2)')?.textContent.includes('Read 3 files in src')`)) return 'the reads did not merge';
      return run.evaluate('window.workingError || null');
    }, 'quiet');
  }
  for (const view of ['quiet', 'full']) {
    for (const [when, working] of [['same frame', false], ['next frame', false], ['same frame', true], ['next frame', true]]) {
      await play(1, `a capped fold counts new lines delivered in the ${when} (${view}${working ? ', while working' : ''})`, async (run) => {
        await run.metrics(800, 255);
        await run.fill(32);
        if (working) await run.feed({ do: 'user', text: 'Read the last file' });
        const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: 'src/last.rs' } });
        await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 15 }, (_, i) => `${i + 1}\t${run.words(3)}`).join('\n') });
        await run.settle(null);
        await run.press('End', 'End', 0, 35);
        if (!follows(await run.look())) return 'did not start at the end';
        if (working && !await run.evaluate(`!!document.querySelector('#rows > .working')`)) return 'the live line did not show';
        const line = `[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('last.rs'))`;
        await run.evaluate('window.__meter.holdItems = true');
        await run.feed({ do: 'notice', text: 'One new notice' });
        await run.feed({ do: 'notice', text: 'Another new notice' });
        const held = await run.evaluate('window.__meter.heldItems.length');
        if (held !== 2) return `held ${held} notices, not 2`;
        await run.evaluate(`(${line}).click(); ${when === 'same frame' ? 'window.__meter.releaseItems();' : ''} true`);
        if (when === 'next frame') {
          await run.settle(null);
          const opened = await run.look();
          if (opened.marker !== 'end') return `opening alone gave ${opened.marker}`;
          await run.evaluate('window.__meter.releaseItems(); true');
        }
        await run.settle(null);
        const shot = await run.look();
        if (shot.marker !== '2 new lines') return `the marker read ${shot.marker}, not 2 new lines`;
        const offset = await run.evaluate(`(${line}).getBoundingClientRect().top - document.getElementById('log').getBoundingClientRect().top`);
        if (Math.abs(offset) >= 0.5) return `the control stopped ${offset} pixels from the top`;
        await run.evaluate(`(${line}).click()`);
        await run.settle(null);
        const closed = await run.look();
        return follows(closed) && Math.round(blankBelow(closed)) === 0 ? null : `the close left ${closed.choice}, marker ${closed.marker}`;
      }, view);
    }
  }
  await play(1, 'clicking a reply that streams keeps following', async (run) => {
    await run.metrics(800, 255);
    await run.fill(20);
    await run.feed({ do: 'user', text: 'Write an answer' });
    await run.feed({ do: 'text', text: 'The reply starts here.\n\n' });
    await run.settle(null);
    await run.evaluate('window.__meter.holdItems = true');
    await run.feed({ do: 'text', text: Array.from({ length: 18 }, () => run.words(5)).join('\n\n') });
    if (await run.evaluate('window.__meter.heldItems.length') !== 1) return 'the append was not held';
    await run.evaluate(`Array.from(document.querySelectorAll('#rows > .row p')).pop().click(); window.__meter.releaseItems(); true`);
    await run.settle(null);
    const shot = await run.look();
    return follows(shot) && excessBlank(shot) === 0 ? null : `the click left ${shot.end - shot.bottom} px below the view and marker ${shot.marker}`;
  }, 'quiet');
  await play(1, 'a door waiting for its output leaves the end following', async (run) => {
    await run.metrics(800, 255);
    await run.fill(24);
    await run.holdWholes();
    const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: 'src/example.rs' } });
    await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 120 }, (_, i) => `${i + 1}\t${run.words(4)}`).join('\n') });
    await run.settle(null);
    await run.evaluate(`[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('example.rs')).click(); true`);
    await run.settle(null);
    await run.press('End', 'End', 0, 35);
    if (!follows(await run.look())) return 'did not start at the end';
    await run.evaluate('window.__meter.holdItems = true');
    await run.feed({ do: 'text', text: Array.from({ length: 12 }, () => run.words(5)).join('\n\n') });
    if (!await run.evaluate('window.__meter.heldItems.length')) return 'the new reply was not held';
    await run.evaluate(`document.querySelector('#rows button.door').click(); window.__meter.releaseItems(); true`);
    await run.settle(null);
    const fetching = await run.look();
    const requests = await run.letGo();
    if (requests !== 1) return `held ${requests} requests, not 1`;
    return follows(fetching) && excessBlank(fetching) === 0 ? null : `fetching left ${fetching.end - fetching.bottom} px below the view`;
  });
  await play(1, 'a visible door keeps its place as it opens with its preview above the view', async (run) => {
    await run.metrics(1000, 700);
    await run.fill(24);
    const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: 'src/example.rs' } });
    const output = Array.from({ length: 120 }, (_, i) => `${i + 1}\tLine ${i + 1} ${run.words(4)}`).join('\n');
    await run.feed({ do: 'result', call, tool: 'read_file', output });
    await run.settle(null);
    await run.evaluate(`[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('example.rs')).click(); true`);
    await run.settle(null);
    await run.press('End', 'End', 0, 35);
    const door = `(() => {
      const log = document.getElementById('log').getBoundingClientRect();
      const control = document.querySelector('#rows button.door');
      const preview = control.previousElementSibling.getBoundingClientRect();
      const rect = control.getBoundingClientRect();
      return { preview: preview.bottom - log.top, bottom: rect.bottom - log.top,
        x: rect.left + 20, y: Math.max(log.top + 4, rect.top + rect.height / 2), text: control.textContent.trim() };
    })()`;
    for (let at = 0; at < 40 && (await run.evaluate(door)).preview > 24; at++) {
      await run.feed({ do: 'notice', text: `Notice ${at + 1}` });
      await run.settle(null);
    }
    let visible = null;
    for (let height = 670; height <= 730; height += 2) {
      await run.metrics(1000, height);
      await run.settle(null);
      const at = await run.evaluate(door);
      if (at.preview <= 0 && at.bottom >= 14) {
        visible = at;
        break;
      }
    }
    const before = await run.look();
    if (!visible || !follows(before)) return 'the door did not start in view with the preview above it';
    await run.click(visible.x, visible.y);
    for (let at = 0; at < 100 && !(await run.evaluate(door)).text.startsWith('↑'); at++) await run.settle(null);
    await run.settle(null);
    const after = await run.look();
    const opened = await run.evaluate(door);
    if (!opened.text.startsWith('↑')) return 'the door did not open';
    const moved = Math.round(opened.bottom - visible.bottom);
    return moved === 0 && follows(after) ? null : `opening moved the door ${moved} px, ${after.choice}, following ${after.following}`;
  });
  for (const view of ['messages', 'quiet']) {
    await play(1, `closing a child within a capped fold keeps its place (${view})`, async (run) => {
      await run.metrics(800, 255);
      await run.fill(12);
      await run.feed({ do: 'user', text: 'Run a series of commands' });
      for (let at = 0; at < 12; at++) {
        if (view === 'messages' && at % 2 === 0) {
          const read = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/example-${at}.rs` } });
          await run.feed({ do: 'result', call: read.call, tool: 'read_file', output: '1\tfn a() {}\n2\tfn b() {}' });
        } else {
          const cmd = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `echo example_${at}` } });
          await run.feed({ do: 'result', call: cmd.call, tool: 'shell', output: 'exit code 0, 1.0 s\nFirst line\nSecond line' });
        }
      }
      await run.feed({ do: 'end' });
      await run.settle(null);
      const outer = view === 'messages'
        ? `document.querySelector('#rows .count .call-line')`
        : `[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('Ran 12'))`;
      const child = view === 'messages'
        ? `[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('example-0.rs'))`
        : `[...document.querySelectorAll('#rows .member-line')].find(s => s.textContent.includes('example_0'))`;
      const toggle = async (line) => {
        await run.evaluate(`(${line}).click(); true`);
        await run.settle(null);
      };
      await toggle(outer);
      if (follows(await run.look())) return 'the outer fold did not cap';
      await toggle(child);
      const top = `(${child}).getBoundingClientRect().top`;
      const opened = await run.evaluate(top);
      await toggle(child);
      const closed = await run.look();
      if (follows(closed) || Math.abs((await run.evaluate(top)) - opened) >= 0.5) return 'closing the child moved the view';
      await toggle(outer);
      return follows(await run.look()) ? null : 'closing the capped fold did not return to the end';
    }, view);
  }
  for (const notices of [0, 2]) {
    await play(1, `a capped Messages count reveals known calls and counts ${notices} new lines`, async (run) => {
      await run.metrics(800, 255);
      await run.fill(12);
      for (let at = 0; at < 6; at++) {
        const read = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/example-${at}.rs` } });
        await run.feed({ do: 'result', call: read.call, tool: 'read_file', output: '1\tfn main() {}' });
        const check = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `cargo test -p example${at}` } });
        await run.feed({ do: 'result', call: check.call, tool: 'shell', output: 'exit code 0, 1.0 s\nAll tests passed.' });
      }
      await run.settle(null);
      await run.press('End', 'End', 0, 35);
      if (!follows(await run.look())) return 'did not start at the end';
      await run.evaluate('window.__meter.holdItems = true');
      for (let at = 0; at < notices; at++) await run.feed({ do: 'notice', text: `Notice ${at + 1}` });
      if (await run.evaluate('window.__meter.heldItems.length') !== notices) return `did not hold ${notices} notices`;
      await run.evaluate(`document.querySelector('#rows .count .call-line').click(); window.__meter.releaseItems(); true`);
      await run.settle(null);
      const opened = await run.look();
      const want = notices ? '2 new lines' : 'end';
      if (opened.following || opened.end <= opened.bottom) return 'the opening did not cap';
      return opened.marker === want ? null : `the marker read ${opened.marker}, not ${want}`;
    }, 'messages');
  }
  await play(1, 'a capped fold closes to the end after more output comes', async (run) => {
    await run.metrics(800, 255);
    await run.fill(12);
    const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: 'src/last.rs' } });
    await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 15 }, (_, i) => `${i + 1}\t${run.words(3)}`).join('\n') });
    await run.settle(null);
    await run.press('End', 'End', 0, 35);
    const line = `[...document.querySelectorAll('#rows summary')].find(s => s.textContent.includes('last.rs'))`;
    await run.evaluate(`(${line}).click()`);
    await run.settle(null);
    if ((await run.look()).marker !== 'end') return 'the fold did not cap';
    for (let at = 0; at < 12; at++) await run.feed({ do: 'notice', text: `Notice ${at + 1}` });
    await run.settle(null);
    await run.evaluate(`(${line}).click()`);
    await run.settle(null);
    const closed = await run.look();
    return follows(closed) && excessBlank(closed) === 0 ? null : `closing left the marker at ${closed.marker}`;
  }, 'quiet');
  // A page opened on an earlier page's address, as a case's is when the
  // system gives its session that page's port again, starts with nothing
  // the earlier page stored, and in the view it asks for.
  await play(1, 'a page on an earlier page\'s address starts clean', async (run) => {
    await run.evaluate(`localStorage.setItem('arko.view', 'messages'); localStorage.setItem('arko.draft', 'left over'); true`);
    const next = new Case({ cdp, agent, meter: new Meter(), size: run.size, view: 'full', scrolled: false, seed: 7 });
    await next.open({ url: run.url });
    try {
      const [view, draft] = await next.evaluate(`[localStorage.getItem('arko.view'), localStorage.getItem('arko.draft')]`);
      return view === 'full' && draft === null ? null : `it opened in the view ${view} with the draft ${JSON.stringify(draft)}`;
    } finally {
      await next.close();
    }
  }, 'quiet');
  // A question card the agent waits on comes in one event and the status
  // that says it asks in the next, and a frame can come between them. No
  // "Working…" stands under the card then, which would leave its room
  // blank under the card once the status took it away.
  for (const view of ['quiet', 'full', 'messages']) {
    await play(1, `a question card has no Working… under it before the status comes (${view})`, async (run) => {
      await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
      await run.feed({ do: 'text', text: `${run.some(6, 4)}\n\n` });
      await run.settle(null);
      const under = `(() => {
        const rows = [...document.querySelectorAll('#rows > *')];
        const card = rows.findIndex((row) => row.classList.contains('question'));
        return card >= 0 && rows.slice(card + 1).some((row) => row.classList.contains('working'));
      })()`;
      await run.evaluate('__meter.holdStatus = true');
      await run.feed({ do: 'ask', id: 'q1', text: `${run.some(4, 4)}?`, waits: true });
      let frames = 0;
      for (let at = 0; at < 6; at++) {
        await run.frame();
        if (await run.evaluate(under)) frames++;
      }
      const held = await run.evaluate('__meter.heldStatus.length');
      await run.evaluate('__meter.releaseStatus()');
      await run.settle(null);
      if (!held) return 'no status was held back';
      if (!(await run.evaluate(`!!document.querySelector('#rows > .question')`))) return 'no card came';
      return frames ? `"Working…" stood under the new card for ${frames} of 6 frames before the status came` : null;
    }, view);
  }
  // The answer panel opens over a reader who scrolled up a little, a row
  // comes, and the question is settled elsewhere. The panel's height comes
  // back as earlier lines at the top rather than blank below the end, and
  // the reader reads on.
  await play(1, 'a panel that closes while reading leaves no blank below the end', async (run) => {
    await run.metrics(380, 700);
    await run.fill();
    await run.feed({ do: 'ask', id: 'q1', text: `${run.some(4, 4)}?`, choices: ['Yes', 'No'], waits: false });
    await run.settle(null);
    if (!(await run.evaluate(`!!document.querySelector('section.answers:not(.ended)')`))) return 'the answer panel didn\'t open';
    const up = await run.roll(-48, 0);
    if (up.choice !== 'read') return `not reading after a scroll up (${up.choice})`;
    await run.feed({ do: 'notice', text: run.words(4) });
    await run.settle(null);
    await run.feed({ do: 'answered', id: 'q1', text: 'Yes' });
    await run.settle(null);
    const after = await run.look();
    if (await run.evaluate(`!!document.querySelector('section.answers')`)) return 'the panel stayed';
    const blank = Math.round(blankBelow(after));
    if (blank > 0) return `${blank} device px of blank below the end`;
    return after.choice === 'read' ? null : `the reader's choice went ${after.choice}`;
  });
  // A reader before the panel opened scrolls toward the end inside the
  // shorter view and still reads. The panel closing gives them no blank.
  await play(1, 'a reader who scrolls down with the panel open gets no blank as it closes', async (run) => {
    await run.metrics(380, 700);
    await run.fill();
    const up = await run.roll(-200, 0);
    if (up.choice !== 'read') return `not reading after a scroll up (${up.choice})`;
    await run.feed({ do: 'ask', id: 'q1', text: `${run.some(4, 4)}?`, choices: ['Yes', 'No'], waits: false });
    await run.settle(null);
    if (!(await run.evaluate(`!!document.querySelector('section.answers:not(.ended)')`))) return 'the answer panel didn\'t open';
    // (To 10 device px above the end.)
    const shorter = await run.look();
    const down = await run.roll(Math.round(shorter.endRaw - shorter.edgeRaw) - 10, 0);
    if (down.choice !== 'read') return `the scroll down followed (${down.choice})`;
    await run.feed({ do: 'notice', text: run.words(4) });
    await run.settle(null);
    await run.feed({ do: 'answered', id: 'q1', text: 'Yes' });
    await run.settle(null);
    const after = await run.look();
    const blank = Math.round(blankBelow(after));
    if (blank > 0) return `${blank} device px of blank below the end`;
    return after.choice === 'read' ? null : `the reader's choice went ${after.choice}`;
  });
  // A reader opens a worker's view, the window gets taller there, and they
  // come back. They find the blank below the end they left, none or some,
  // and read on.
  for (const blank of [0, 56]) {
    await play(1, `a taller window in a worker's view leaves the main view the blank it had (${blank})`, async (run) => {
      await run.metrics(380, 530);
      await run.fill(36);
      await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
      await run.feed({ do: 'text', text: `${run.some(6, 4)}\n\n` });
      await run.settle(null);
      const was = blank ? await run.blank(blank + 44, 44) : await run.roll(-44, 0);
      if (was.choice !== 'read') return `not reading (${was.choice})`;
      const card = await run.evaluate(`(() => {
        const log = document.getElementById('log').getBoundingClientRect();
        const card = [...document.querySelectorAll('#rows .wcard')].pop();
        if (!card) return null;
        const r = card.getBoundingClientRect();
        return r.top >= log.top && r.bottom <= log.bottom ? { x: r.left + 20, y: r.top + r.height / 2 } : null;
      })()`);
      if (!card) return 'no worker card in sight';
      const before = await run.look();
      await run.click(card.x, card.y);
      await run.settle(null);
      await run.metrics(380, 710);
      await run.settle(null);
      await run.key('Escape', 'Escape');
      await run.settle(null);
      const back = await run.look();
      if (back.choice !== 'read') return `back, the choice is ${back.choice}`;
      const had = Math.round(blankBelow(before));
      const now = Math.round(blankBelow(back));
      return Math.abs(now - had) <= 1 ? null : `back with ${now} device px of blank below the end, not ${had}`;
    });
  }
  for (const ratio of RATIOS) {
    await play(ratio, 'three scrolls up of 0.4 in one gesture', async (run) => {
      const a = await run.fill();
      const b = await run.roll(-0.4, 0);
      const c = await run.roll(-0.4, 16);
      if (Case.moved(a, c) !== 0 || !follows(c)) return `the first two moved ${Case.moved(a, c)} or stopped following`;
      const d = await run.roll(-0.4, 32);
      if (Case.moved(c, d) !== 1 || d.choice !== 'read') return `the third moved ${Case.moved(c, d)} and left the choice ${d.choice}`;
      return b && null;
    });
    await play(ratio, 'up 0.4 and down 0.4, repeated', async (run) => {
      const a = await run.fill();
      let shot = a;
      for (let at = 0; at < 10; at++) shot = await run.roll(at % 2 ? 0.4 : -0.4, at * 16);
      if (Case.moved(a, shot) !== 0 || !follows(shot)) return `moved ${Case.moved(a, shot)}, ${shot.choice}`;
      return null;
    });
    for (const back of [0.5, 1, 3]) {
      await play(ratio, `a flick down to the end, then ${back} the other way`, async (run) => {
        await run.fill();
        await run.roll(-300, 0);
        let shot;
        for (let at = 1; at <= 8; at++) shot = await run.roll(60, 200 + at * 16);
        if (!follows(shot)) return `the flick didn't follow (${shot.choice})`;
        const after = await run.roll(-back, 200 + 9 * 16);
        const moved = Case.moved(shot, after);
        const want = Math.floor(back);
        if (moved !== want) return `moved ${moved}, not ${want}`;
        if ((want > 0) !== (after.choice === 'read')) return `the choice is ${after.choice}`;
        return null;
      });
    }
    for (const past of [0.3, 300]) {
      await play(ratio, `a flick down that ends ${past} past the end`, async (run) => {
        const end = await run.fill();
        const up = await run.roll(-200, 0);
        const gap = up.end - up.bottom;
        await run.roll(gap + past, 200);
        let shot = await run.look();
        if (!follows(shot) || Math.abs(shot.end - shot.bottom) > 1) return `not at the end (${shot.end} against ${shot.bottom}), ${shot.choice}`;
        const before = shot;
        for (let at = 1; at <= 10; at++) shot = await run.roll(40, 200 + at * 16);
        if (Case.moved(before, shot) !== 0 || !follows(shot)) return `the coast moved ${Case.moved(before, shot)}`;
        return end && null;
      });
    }
    await play(ratio, 'a scroll down as far as it goes follows', async (run) => {
      await run.fill();
      await run.roll(-500, 0);
      const shot = await run.roll(5000, 400);
      return follows(shot) && !shot.marker ? null : `${shot.choice}, marker "${shot.marker}"`;
    });
    await play(ratio, 'up 10 reads, an end 40 shorter leaves 30 of blank, and down 0.5 follows with none', async (run) => {
      await run.fill();
      const b = await run.blank(40, 10);
      if (b.choice !== 'read' || blankOf(b) !== 30) return `the end 40 shorter: ${b.choice}, blank ${blankOf(b)}`;
      const c = await run.roll(0.5, 300);
      if (!follows(c) || Math.round(blankBelow(c)) !== 0) return `after down 0.5: ${c.choice}, blank ${blankBelow(c)}`;
      return Case.moved(b, c) === 30 ? null : `the lines moved ${Case.moved(b, c)}`;
    });
    await play(ratio, 'the end gets 25 shorter while following, and every line comes down with it', async (run) => {
      await run.fill();
      const b = await run.blank(25);
      const a = run.grown;
      if (Case.moved(a, b) !== 25) return `the lines moved ${Case.moved(a, b)}`;
      if (!follows(b) || Math.round(blankBelow(b)) !== 0) return `${b.choice}, blank ${blankBelow(b)}`;
      return b.scrollTop + b.clientHeight >= b.scrollHeight - 1 ? null : `the range kept the blank (${b.scrollTop} + ${b.clientHeight} of ${b.scrollHeight})`;
    });
    await play(ratio, 'a flick up, the marker during its coast, and 30 more coast events', async (run) => {
      await run.fill();
      for (let at = 0; at < 8; at++) await run.roll(-120, at * 16);
      const marker = await run.marker(140);
      if (!marker) return 'no marker';
      let shot = marker;
      for (let at = 1; at <= 30; at++) shot = await run.roll(-60, 140 + at * 16);
      return follows(shot) && Case.moved(marker, shot) === 0 ? null : `${shot.choice}, moved ${Case.moved(marker, shot)}`;
    });
    await play(ratio, 'Home during a coast down stays at the start', async (run) => {
      await run.fill();
      await run.roll(-200, 0);
      for (let at = 1; at <= 4; at++) await run.roll(60, 200 + at * 16);
      await run.evaluate('document.activeElement && document.activeElement.blur()');
      await run.press('Home', 'Home', 280, 36);
      let shot;
      for (let at = 1; at <= 10; at++) shot = await run.roll(60, 280 + at * 16);
      return shot.scrollTop === 0 ? null : `at ${shot.scrollTop}`;
    });
    await play(ratio, 'a wheel event up 150 ms after the marker reads', async (run) => {
      await run.fill();
      await run.roll(-600, 0);
      const marker = await run.marker(100);
      if (!marker) return 'no marker';
      const shot = await run.roll(-30, 250);
      return shot.choice === 'read' && Case.moved(marker, shot) > 0 ? null : `${shot.choice}, moved ${Case.moved(marker, shot)}`;
    });
    await play(ratio, 'a flick down, End during its coast, and a wheel event up 20 ms later', async (run) => {
      await run.fill();
      await run.roll(-600, 0);
      for (let at = 1; at <= 3; at++) await run.roll(60, 300 + at * 16);
      await run.evaluate('document.activeElement && document.activeElement.blur()');
      const end = await run.press('End', 'End', 360, 35);
      const shot = await run.roll(-30, 380);
      return shot.choice === 'read' && Case.moved(end, shot) > 0 ? null : `${shot.choice}, moved ${Case.moved(end, shot)}`;
    });
    await play(ratio, 'PageUp leaves the top line two lines above the bottom edge', async (run) => {
      const a = await run.fill(60);
      await run.evaluate('document.activeElement && document.activeElement.blur()');
      const b = await run.press('PageUp', 'PageUp', 0, 33);
      // (The first line whole on the screen moves a screen less two lines.)
      const top = [...a.ids.entries()].filter(([, line]) => line.y >= a.top).sort((x, y) => x[1].y - y[1].y)[0];
      const now = b.ids.get(top[0]);
      if (!now) return 'the top line went';
      const line = await run.evaluate('__meter.lineHeight()');
      const want = Math.round(b.clientHeight * ratio - 2 * line);
      const moved = Math.round(now.raw - top[1].raw);
      return Math.abs(moved - want) <= 1 ? null : `it moved ${moved}, not ${want}`;
    });
    await play(ratio, 'six deltas in one frame and in six frames', async (run) => {
      await run.fill();
      const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
      const sent = [];
      for (let at = 0; at < 6; at++) {
        sent.push(run.cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: box[0], y: box[1], deltaX: 0, deltaY: -50, timestamp: run.time(at) }, run.session));
      }
      for (let at = 0; at < 8; at++) await run.frame();
      await Promise.all(sent);
      const one = await run.look();
      await run.roll(5000, 500);
      for (let at = 0; at < 6; at++) await run.roll(-50, 1000 + at * 16);
      const six = await run.look();
      return one.scrollTop === six.scrollTop && one.choice === six.choice ? null : `${one.scrollTop} ${one.choice} against ${six.scrollTop} ${six.choice}`;
    });
    await play(ratio, 'a scroll down to the old end in the frame a reply grows', async (run) => {
      await run.fill();
      const up = await run.roll(-100, 0);
      const gap = up.end - up.bottom;
      await run.feed({ do: 'user', text: `Then ${run.words(4)}` });
      await run.settle(null);
      const a = await run.look();
      const gapNow = a.end - a.bottom;
      const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
      // (The reply's growth and the wheel come before the same frame.)
      await run.agent.ask({ do: 'text', text: `${run.some(30, 4)}\n\n` });
      await sleep(30);
      const wheel = run.cdp.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: box[0], y: box[1], deltaX: 0, deltaY: gapNow, timestamp: run.time(400) }, run.session);
      for (let at = 0; at < 6; at++) await run.frame();
      await wheel;
      const b = await run.look();
      const moved = -Case.moved(a, b);
      if (moved !== Math.round(gapNow)) return `moved up ${moved}, not the delta ${Math.round(gapNow)} (gap was ${gap})`;
      return b.choice === 'read' && b.end > b.bottom ? null : `${b.choice} with the end at ${b.end} against ${b.bottom}`;
    });
    // A reader's scroll that the page hasn't heard of yet when output comes
    // (a phone's coast goes on in the browser, and its scroll event can come
    // after the page's frame) stays where it took the lines, and reads.
    for (const way of ['up', 'down']) {
      await play(ratio, `a scroll ${way} the page hasn't heard of yet stays the reader's as output comes`, async (run) => {
        await run.fill();
        await run.roll(-600 * ratio, 0);
        await run.evaluate(`(() => {
          document.addEventListener('scroll', (event) => {
            if (window.__unheard) { event.stopImmediatePropagation(); window.__unheard = false; }
          }, true);
          window.__unheard = true;
          document.getElementById('log').scrollBy(0, ${way === 'up' ? -120 : 120});
        })()`);
        const scrolled = await run.look();
        await run.feed({ do: 'text', text: `${run.some(6, 4)}\n\n` });
        await run.settle(null);
        const after = await run.look();
        if (after.choice !== 'read') return `the choice went ${after.choice}`;
        const moved = Case.moved(scrolled, after);
        return moved === 0 ? null : `the lines went ${moved} from where the scroll took them`;
      });
    }
    // The row at the top edge and the one after it go at once (the history
    // lets go of its oldest rows, a row merges into the one above). The
    // lines below them stay where they show.
    await play(ratio, 'the rows at the top edge go, and the lines below them stay', async (run) => {
      await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
      for (let at = 0; at < 40; at++) await run.feed({ do: 'notice', text: run.words(6) });
      await run.settle(null);
      await run.roll(-300 * ratio, 0);
      const before = await run.look();
      const gone = await run.evaluate(`(() => {
        const log = document.getElementById('log').getBoundingClientRect();
        const rows = [...document.querySelectorAll('#rows > .row')];
        const at = rows.findIndex((row) => row.getBoundingClientRect().bottom > log.top + 1);
        if (at < 0 || at + 2 >= rows.length) return false;
        rows[at].remove();
        rows[at + 1].remove();
        return true;
      })()`);
      if (!gone) return 'no rows at the top edge';
      await run.settle(null);
      const after = await run.look();
      const moved = Case.moved(before, after);
      return moved === 0 ? null : `the lines moved ${moved}`;
    });
    await play(ratio, 'a row above the screen grows by 37.5 while reading', async (run) => {
      await run.fill();
      const a = await run.roll(-300, 0);
      await run.evaluate(`(() => { const row = document.querySelector('#rows > *'); row.style.paddingTop = '37.5px'; })()`);
      await run.settle(null);
      const b = await run.look();
      return Case.moved(a, b) === 0 ? null : `the lines moved ${Case.moved(a, b)}`;
    });
    for (const where of ['following', 'reading']) {
      const name = where === 'reading'
        ? 'a fold clicked reading keeps the clicked line\'s row'
        : 'a fold clicked following grows as output does, the end on the bottom edge';
      await play(ratio, name, async (run) => {
        await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
        for (let at = 0; at < 12; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
        // (Reads, closed in Full, so the click opens one under closed ones.)
        for (let at = 0; at < 3; at++) {
          const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
          await run.feed({ do: 'result', call, tool: 'read_file', output: `1\t${run.some(3, 3)}\n2\t${run.some(3, 3)}` });
        }
        await run.feed({ do: 'end' });
        await run.settle(null);
        if (where === 'reading') await run.roll(-20, 0);
        const fold = await run.evaluate(`(() => {
          const log = document.getElementById('log').getBoundingClientRect();
          const all = [...document.querySelectorAll('#rows summary')].filter((s) => { const r = s.getBoundingClientRect(); return r.height > 0 && r.top >= log.top && r.bottom <= log.bottom; });
          const s = all[all.length - 1];
          if (!s) return null;
          const r = s.getBoundingClientRect();
          return { x: r.left + 30, y: r.top + r.height / 2, top: r.top * devicePixelRatio };
        })()`);
        if (!fold) return 'no fold on the screen';
        const before = await run.look();
        await run.click(fold.x, fold.y);
        await run.settle(null);
        const after = await run.look();
        if (where === 'following') {
          // (Every line on its row and above goes up alike, and the end is on
          // the bottom edge.)
          const up = upAlike(before, after, fold.top);
          if (up === null) return 'the lines above it didn\'t go up alike';
          if (!follows(after) || Math.round(blankBelow(after)) !== 0) return `opened: ${after.choice}, following ${after.following}, blank ${Math.round(blankBelow(after))}`;
          return Math.abs(up - (after.content - before.content)) <= 1 ? null : `the lines went up ${up}, the transcript grew ${Math.round(after.content - before.content)}`;
        }
        const top = await run.evaluate(`(() => {
          const s = document.elementFromPoint(${fold.x}, ${fold.y})?.closest('summary');
          return s ? s.getBoundingClientRect().top * devicePixelRatio : null;
        })()`);
        if (top === null || Math.round(top - fold.top) !== 0) return `the line moved ${top === null ? 'away' : Math.round(top - fold.top)}`;
        for (const [id, line] of before.ids) {
          const now = after.ids.get(id);
          if (now && line.y < fold.top && Math.round(now.raw - line.raw) !== 0) return `"${line.text}" above it moved ${Math.round(now.raw - line.raw)}`;
        }
        return after.choice === before.choice ? null : `the choice went ${before.choice} → ${after.choice}`;
      });
    }
    // Hold back a command's full output as a slow connection would. The
    // door opens on either side of the frame its output arrives in, and
    // keeps its place as it opens, the lines above it going up, and as it
    // closes. The view follows on. The closed door counts the lines it
    // opens once the full output has arrived.
    for (const [order, long] of [['after', false], ['before', false], ['after', true]]) {
      const name = long
        ? 'a long door opened at the end while following and closed from its end keeps its place'
        : `a door opened at the end while following keeps its place, its whole coming ${order} the click's frame`;
      await play(ratio, name, async (run) => {
        await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
        for (let at = 0; at < 12; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `cargo build -p ${run.words(1)}` } });
        const output = Array.from({ length: long ? 90 : 30 }, () => `${run.some(2, 4)} ok`).join('\n');
        await run.holdWholes();
        await run.feed({ do: 'result', call, tool: 'shell', output: `exit code 0, 41.0 s\n${output}` });
        await run.feed({ do: 'end' });
        await run.settle(null);
        const door = `(() => {
          const log = document.getElementById('log');
          const box = log.getBoundingClientRect();
          const door = [...document.querySelectorAll('#rows button.door')].pop();
          if (!door) return null;
          const r = door.getBoundingClientRect();
          const held = door.previousElementSibling;
          // (Its lines as the page draws them, one .line each, or as text
          // where it draws none.)
          const drawn = held.querySelectorAll('.line').length;
          const lines = drawn || (held.matches('pre') ? held.textContent.split('\\n').length : 0);
          return { x: r.left + 10, y: r.top + r.height / 2, top: r.top * devicePixelRatio, label: door.textContent, lines, below: r.bottom - (box.top + log.clientHeight), first: held.getBoundingClientRect().top - box.top };
        })()`;
        const shut = await run.evaluate(door);
        if (!shut || shut.below > 0) return `no door on the screen (${JSON.stringify(shut)})`;
        const before = await run.look();
        if (!follows(before)) return `not following before the click (${before.choice})`;
        if (shut.label !== '… more lines') return `the door counted a whole it didn't have ("${shut.label}")`;
        if (order === 'after') {
          await run.click(shut.x, shut.y);
          await run.settle(null);
          if (!(await run.letGo())) return 'the click asked for no whole';
        } else {
          // (A click and its answer with no frame between, as a browser that
          // draws less often may have them.)
          await run.evaluate(`[...document.querySelectorAll('#rows button.door')].pop().click()`);
          if (!(await run.letGo())) return 'the click asked for no whole';
        }
        // (The answer comes in its own time, after the request goes.)
        for (let at = 0; at < 200 && !(await run.evaluate(door)).label.startsWith('↑'); at++) await sleep(10);
        await run.settle(null);
        const open = await run.evaluate(door);
        if (!open.label.startsWith('↑') || open.lines <= shut.lines) return `the door didn't open ("${open.label}", ${shut.lines} → ${open.lines} lines)`;
        const opened = await run.look();
        // (The lines of `a` from device pixel row `from` to `to` that `b`
        // shows too.)
        const still = (a, b, from, to) => {
          for (const [id, line] of a.ids) {
            const now = b.ids.get(id);
            if (now && line.y >= from && line.y < to && Math.round(now.raw - line.raw) !== 0) return `"${line.text}" moved ${Math.round(now.raw - line.raw)}`;
          }
          return null;
        };
        // (The door keeps its place, the lines above it going up alike, and
        // the view follows on.)
        const pinned = follows(opened) && Math.round(blankBelow(opened)) === 0;
        if (Math.round(open.top - shut.top) !== 0) return `opening moved the door ${Math.round(open.top - shut.top)}`;
        if (!long && upAlike(before, opened, shut.top) === null) return 'opening: the lines above it didn\'t go up alike';
        if (!pinned) return `opening: ${opened.choice}, following ${opened.following}, blank ${Math.round(blankBelow(opened))}`;
        // The reader scrolls to the door below and closes it.
        if (open.below > -20) await run.roll((open.below + 20) * ratio, 400);
        const reached = await run.evaluate(door);
        const ready = await run.look();
        if (long && reached.first + shut.lines * 18 > 0) return `the first lines show at the door (${reached.first})`;
        await run.click(reached.x, reached.y);
        await run.settle(null);
        const closed = await run.look();
        const again = await run.evaluate(door);
        if (!/^… [\d,]+ more lines$/.test(again.label) || again.lines !== shut.lines) return `the door didn't close ("${again.label}", ${again.lines} lines)`;
        // (It keeps its place, and so does what's below it.)
        if (Math.round(again.top - reached.top) !== 0) return `closing moved the door ${Math.round(again.top - reached.top)}`;
        const left = Math.round(blankBelow(closed));
        if (left > 0) return `closing left ${left} device px of blank below the end`;
        const below = still(ready, closed, reached.top, Infinity);
        return below ? `closing: ${below}` : null;
      });
    }
    // A follower opens a fold that takes the end off the screen, and goes
    // through the other views and back. In a view where the end shows, the
    // frame follows, and the way back still comes to the block they left.
    const offTheEnd = async (run) => {
      await run.metrics(800, 255);
      await run.fill();
      const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
      await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 15 }, (_, n) => `${n + 1}\t${run.some(3, 3)}`).join('\n') });
      await run.settle(null);
      const fold = await run.evaluate(`(() => {
        const log = document.getElementById('log').getBoundingClientRect();
        const all = [...document.querySelectorAll('#rows summary')].filter((s) => { const r = s.getBoundingClientRect(); return r.height > 0 && r.top >= log.top && r.bottom <= log.bottom; });
        const s = all[all.length - 1];
        if (!s) return null;
        const r = s.getBoundingClientRect();
        return { x: r.left + 30, y: r.top + r.height / 2 };
      })()`);
      if (!fold) return 'no fold on the screen';
      await run.click(fold.x, fold.y);
      await run.settle(null);
      const shot = await run.look();
      if (shot.choice !== 'follow' || shot.end <= shot.bottom) return `the fold left the end on the screen (${shot.choice})`;
      return shot;
    };
    // (Through the other views and back to `view`.)
    const views = async (run, view) => {
      const at = VIEWS.indexOf(view);
      for (const other of [...VIEWS.slice(at + 1), ...VIEWS.slice(0, at)]) await run.pickView(other);
      await run.pickView(view);
      return run.look();
    };
    const sameLines = (before, after) => {
      for (const [id, line] of before.ids) {
        const now = after.ids.get(id);
        if (!now) return `"${line.text}" didn't come back`;
        if (Math.round(now.raw - line.raw) !== 0) return `"${line.text}" came back ${Math.round(now.raw - line.raw)} from its row`;
      }
      return null;
    };
    // A follower opens and closes a call, a thought, or one call in a
    // merged row. Both frames follow, and closing restores the same
    // lines. A reader can open a fold, scroll to the end, go back a little,
    // and close it while reading. A view that grows as the fold closes
    // also leaves the end at the bottom.
    const folds = {
      following: { view: 'full', fold: 'summary' },
      reading: { view: 'full', fold: 'summary' },
      'by Enter': { view: 'full', fold: 'summary', key: true },
      taller: { view: 'full', fold: 'summary' },
      'a thought by Enter': { view: 'full', fold: '.thought', key: true, thought: true },
      "a merged row's call": { view: 'quiet', fold: '.member-line', merged: true },
    };
    for (const [how, kind] of Object.entries(folds)) {
      await play(ratio, `opening and closing a fold near the end puts the end back on the bottom edge (${how})`, async (run) => {
        await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
        for (let at = 0; at < 24; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
        if (kind.thought) {
          await run.feed({ do: 'think', text: Array.from({ length: 16 }, () => run.some(6, 4)).join('\n') });
          await run.feed({ do: 'text', text: run.some(6, 4) });
        } else {
          for (let at = 0; at < (kind.merged ? 2 : 3); at++) {
            const { call } = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
            await run.feed({ do: 'result', call, tool: 'read_file', output: Array.from({ length: 12 }, (_, n) => `${n + 1}\t${run.some(3, 3)}`).join('\n') });
          }
        }
        await run.feed({ do: 'end' });
        await run.settle(null);
        const last = (selector) => `(() => {
          const log = document.getElementById('log').getBoundingClientRect();
          const all = [...document.querySelectorAll('#rows ${selector}')].filter((s) => { const r = s.getBoundingClientRect(); return r.height > 0 && r.top >= log.top && r.bottom <= log.bottom; });
          const s = all[all.length - 1];
          if (!s) return null;
          const r = s.getBoundingClientRect();
          return { x: r.left + Math.min(30, r.width / 2), y: r.top + Math.min(r.height / 2, 10), row: s.closest('[data-row]').getAttribute('data-row') };
        })()`;
        if (kind.merged) {
          // (The row opens to its calls' lines first, and the reader goes
          // down to its end.)
          const row = await run.evaluate(last('.row.quiet summary'));
          if (!row) return 'no Quiet row';
          await run.click(row.x, row.y);
          await run.settle(null);
          const shown = await run.look();
          if (shown.end > shown.bottom) await run.roll(shown.end - shown.bottom + 40, 200);
        }
        if (how === 'taller') {
          // (A shorter view while following moves the lines up, which a
          // taller one gives back.)
          await run.metrics(run.width, run.height - 120);
          await run.settle(null);
        }
        const before = await run.look();
        if (!follows(before) || Math.round(blankBelow(before)) !== 0) return `not following at the end before the open (${before.choice})`;
        if (how === 'reading') await run.roll(-10, 0);
        const fold = await run.evaluate(last(kind.fold));
        if (!fold) return 'no fold on the screen';
        const line = `[...document.querySelectorAll('#rows [data-row="${fold.row}"] ${kind.fold}')].pop()`;
        if (kind.key) {
          await run.evaluate(`${line}.focus({ preventScroll: true })`);
          await run.key('Enter', 'Enter', '\r');
        } else {
          await run.click(fold.x, fold.y);
        }
        await run.settle(null);
        const opened = await run.look();
        if (how === 'reading') {
          if (opened.choice !== 'read' || opened.end <= opened.bottom) return 'opening did not keep the reader above the end';
          await run.roll(opened.end - opened.bottom + 40, 400);
          await run.roll(-2 * run.lineHeight, 800);
          if ((await run.look()).choice !== 'read') return 'not reading before the close';
        } else if (!follows(opened) || Math.round(blankBelow(opened)) !== 0) {
          return `opened: ${opened.choice}, following ${opened.following}, blank ${Math.round(blankBelow(opened))}`;
        }
        const again = await run.evaluate(`(() => {
          const s = ${line};
          const log = document.getElementById('log').getBoundingClientRect();
          const r = s && s.getBoundingClientRect();
          return r && r.top >= log.top && r.top + 10 <= log.bottom ? { x: r.left + Math.min(30, r.width / 2), y: r.top + Math.min(r.height / 2, 10), open: s.getAttribute('aria-expanded') ?? String(!!s.closest('details[open]')) } : null;
        })()`);
        if (!again) return 'the fold\'s line left the screen';
        if (again.open !== 'true') return `the fold didn't open (${again.open})`;
        if (kind.key) {
          await run.evaluate(`${line}.focus({ preventScroll: true })`);
          await run.key('Enter', 'Enter', '\r');
        } else if (how === 'taller') {
          await run.metrics(run.width, run.height + 120);
          await run.evaluate(`${line}.click()`);
        } else {
          await run.click(again.x, again.y);
        }
        await run.settle(null);
        const closed = await run.look();
        const shut = await run.evaluate(`(() => { const s = ${line}; return s.getAttribute('aria-expanded') ?? String(!!s.closest('details[open]')); })()`);
        if (shut !== 'false') return `the fold didn't close (${shut})`;
        const left = Math.round(blankBelow(closed));
        if (left !== 0) return `${left} device px of blank below the end`;
        if (how === 'reading') {
          if (closed.choice !== 'read') return `closed: ${closed.choice}`;
        } else if (!follows(closed)) {
          return `closed: ${closed.choice}, following ${closed.following}`;
        }
        if (how !== 'taller') {
          const back = sameLines(before, closed);
          if (back) return `against before the open: ${back}`;
        }
        if (how === 'reading') {
          await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
          await run.settle(null);
          const after = await run.look();
          if (Case.moved(closed, after) !== 0) return `what came moved the lines ${Case.moved(closed, after)}`;
          if (!after.marker) return 'no marker for what came';
        }
        return null;
      }, kind.view);
    }
    for (const view of ['full', 'quiet']) {
      await play(ratio, `the views and back put every line back after a fold took a follower's end off the screen (${view})`, async (run) => {
        const before = await offTheEnd(run);
        if (typeof before === 'string') return before;
        return sameLines(before, await views(run, view));
      }, view);
    }
    // Choosing the end in another view, with a scroll down of less than a
    // device pixel, lets go of the block the follower left.
    await play(ratio, 'a scroll down of less than a device pixel at the end in another view follows on the way back', async (run) => {
      const before = await offTheEnd(run);
      if (typeof before === 'string') return before;
      await run.pickView('quiet');
      await run.pickView('messages');
      const there = await run.look();
      if (!follows(there)) return `the end didn't show in Messages (${there.choice}, following ${there.following})`;
      await run.roll(0.4, 0);
      await run.pickView('full');
      const back = await run.look();
      return follows(back) && Math.abs(back.end - back.bottom) <= 1 ? null : `back in Full: ${back.choice}, following ${back.following}, the end at ${back.end} against ${back.bottom}`;
    });
    // A reader goes through the views and back from the end of a long
    // content they opened, closes it from there, which keeps its door in
    // place, and goes through the views and back again. The way back comes
    // to where it closed, not to the block they left the first time.
    await play(ratio, 'a long door closed from its end between two trips through the views keeps the screen', async (run) => {
      await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
      for (let at = 0; at < 4; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
      const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `cargo build -p ${run.words(1)}` } });
      const output = Array.from({ length: 90 }, () => `${run.some(2, 4)} ok`).join('\n');
      await run.feed({ do: 'result', call, tool: 'shell', output: `exit code 0, 41.0 s\n${output}` });
      for (let at = 0; at < 16; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
      await run.feed({ do: 'end' });
      await run.settle(null);
      const door = `(() => {
        const log = document.getElementById('log');
        const box = log.getBoundingClientRect();
        const door = document.querySelector('#rows button.door');
        if (!door) return null;
        const r = door.getBoundingClientRect();
        return { x: r.left + 10, y: r.top + r.height / 2, top: r.top * devicePixelRatio, label: door.textContent, middle: box.top + log.clientHeight / 2, first: door.previousElementSibling.getBoundingClientRect().top - box.top };
      })()`;
      const shut = await run.evaluate(door);
      if (!shut) return 'no door';
      await run.roll((shut.y - shut.middle) * ratio, 0);
      const at = await run.evaluate(door);
      await run.click(at.x, at.y);
      for (let wait = 0; wait < 200 && !(await run.evaluate(door)).label.startsWith('↑'); wait++) await sleep(10);
      await run.settle(null);
      const open = await run.evaluate(door);
      if (!open.label.startsWith('↑')) return `the door didn't open ("${open.label}")`;
      await run.roll((open.y - open.middle) * ratio, 400);
      const end = await run.evaluate(door);
      const before = await run.look();
      if (before.choice !== 'read' || end.first > -300) return `not reading at the end of the content (${before.choice}, its first lines at ${end.first})`;
      const first = sameLines(before, await views(run, 'full'));
      if (first) return `the first trip: ${first}`;
      await run.click(end.x, end.y);
      await run.settle(null);
      const closed = await run.look();
      const again = await run.evaluate(door);
      if (again.label.startsWith('↑') || Math.round(again.top - end.top) !== 0) return `closing: "${again.label}", the door moved ${Math.round(again.top - end.top)}`;
      const second = sameLines(closed, await views(run, 'full'));
      return second ? `the second trip: ${second}` : null;
    });
    await play(ratio, 'the thumb dragged up reads, and to the bottom follows', async (run) => {
      await run.fill();
      await run.evaluate(`document.getElementById('log').scrollBy({ top: -40, behavior: 'instant' })`);
      await run.settle(null);
      const up = await run.look();
      if (up.choice !== 'read') return `up: ${up.choice}`;
      await run.evaluate(`(() => { const l = document.getElementById('log'); l.scrollTo({ top: l.scrollHeight, behavior: 'instant' }); })()`);
      await run.settle(null);
      const down = await run.look();
      return follows(down) ? null : `down: ${down.choice}`;
    });
    await play(ratio, 'reading with 30 of blank the thumb sits at the bottom, and a drag up leaves the blank behind', async (run) => {
      await run.fill();
      const a = await run.blank(40, 10);
      if (a.scrollTop + a.clientHeight < a.scrollHeight - 1) return `the thumb isn't at the bottom (${a.scrollTop} + ${a.clientHeight} of ${a.scrollHeight})`;
      await run.evaluate(`document.getElementById('log').scrollBy({ top: ${-20 / ratio}, behavior: 'instant' })`);
      await run.settle(null);
      const b = await run.look();
      if (b.choice !== 'read') return `${b.choice}`;
      return b.scrollTop + b.clientHeight >= b.scrollHeight - 1 ? null : `the range kept the blank that left (${b.scrollTop} + ${b.clientHeight} of ${b.scrollHeight})`;
    });
    await play(ratio, 'a selection dragged past the top edge reads', async (run) => {
      await run.fill();
      // (On a word of a line in the middle of the screen.)
      const shot = await run.look();
      const middle = [...shot.ids.values()].sort((x, y) => x.y - y.y)[Math.floor(shot.ids.size / 2)];
      const top = await run.evaluate(`document.getElementById('log').getBoundingClientRect().top`);
      const box = [middle.x / ratio + 4, middle.y / ratio + 6, top];
      await run.during(() => run.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box[0], y: box[1], button: 'left', clickCount: 1 }, run.session));
      await run.during(() => run.cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box[0], y: box[2] - 30, button: 'left', buttons: 1 }, run.session));
      for (let at = 0; at < 30; at++) await run.frame();
      // (Chromium's headless shell, drawing frames on demand, doesn't
      // scroll a selection dragged past an edge, so there's nothing to
      // check there.)
      const moved = await run.evaluate(`document.getElementById('log').scrollTop`);
      if (!(await run.evaluate('String(getSelection()).length')) || moved === shot.scrollTop) return 'skipped';
      await run.during(() => run.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box[0], y: box[2] - 30, button: 'left', clickCount: 1 }, run.session));
      await run.settle(null);
      const after = await run.look();
      return after.choice === 'read' ? null : `${after.choice}`;
    });
    await play(ratio, 'the count stays with no output', async (run) => {
      await run.fill();
      await run.roll(-400, 0);
      await run.feed({ do: 'text', text: `${run.some(30, 4)}\n\n` });
      await run.settle(null);
      const a = await run.look();
      for (let at = 0; at < 10; at++) await run.frame();
      const b = await run.look();
      return a.marker && a.marker === b.marker ? null : `"${a.marker}" → "${b.marker}"`;
    });
    // A phone's keyboard takes the bottom of the view and gives it back.
    // (180 px keeps the view above 510 px, where the page takes a landscape
    // phone's smaller chrome.)
    await play(ratio, 'the keyboard comes and goes while reading, and nothing moves', async (run) => {
      await run.fill();
      const a = await run.roll(-200, 0);
      await run.metrics(run.width, run.height - 180);
      await run.settle(null);
      await run.metrics(run.width, run.height + 180);
      await run.settle(null);
      const b = await run.look();
      if (b.choice !== 'read') return `the choice is ${b.choice}`;
      return Case.moved(a, b) === 0 ? null : `the lines moved ${Case.moved(a, b)}`;
    });
    await play(ratio, 'the keyboard takes only blank while reading, a message is sent, and it goes', async (run) => {
      await run.fill();
      await run.blank(300 * ratio, 10);
      await run.metrics(run.width, run.height - 180);
      await run.settle(null);
      await run.send();
      const sent = await run.look();
      if (!follows(sent) || Math.abs(blankOf(sent)) > 1) return `sent: ${sent.choice}, blank ${blankOf(sent)}`;
      await run.metrics(run.width, run.height + 180);
      await run.settle(null);
      const b = await run.look();
      if (!follows(b)) return `the choice is ${b.choice}`;
      return blankOf(b) === blankOf(sent) ? null : `blank ${blankOf(b)} below the end, ${blankOf(sent)} as it was sent`;
    });
    await play(ratio, 'following, the end shorter, the keyboard comes, a message is sent, and it goes', async (run) => {
      await run.fill();
      const a = await run.blank(100 * ratio);
      if (!follows(a) || Math.round(blankBelow(a)) !== 0) return `the end shorter: ${a.choice}, blank ${blankBelow(a)}`;
      await run.metrics(run.width, run.height - 180);
      await run.settle(null);
      await run.send();
      const sent = await run.look();
      if (!follows(sent) || Math.abs(blankOf(sent)) > 1) return `sent: ${sent.choice}, blank ${blankOf(sent)}`;
      await run.metrics(run.width, run.height + 180);
      await run.settle(null);
      const b = await run.look();
      if (!follows(b)) return `the choice is ${b.choice}`;
      return blankOf(b) === blankOf(sent) ? null : `blank ${blankOf(b)} below the end, ${blankOf(sent)} as it was sent`;
    });
    // The keyboard comes while reading, the reader opens a worker's view
    // and comes back, and sends. The keyboard going afterwards brings every
    // line down with the bottom edge, and going in the worker's view leaves
    // nothing to bring down.
    for (const away of [false, true]) {
      const where = away ? 'in the worker\'s view' : 'after sending';
      await play(ratio, `the keyboard comes while reading, a worker's view and back, and it goes ${where}`, async (run) => {
        await run.fill();
        await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
        for (let at = 0; at < 6; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
        await run.settle(null);
        await run.roll(-40, 0);
        await run.metrics(run.width, run.height - 180);
        await run.settle(null);
        // (The card above the end, in sight. Scrolled to where it isn't,
        // which keeps the reader reading.)
        const where = `(() => {
          const log = document.getElementById('log').getBoundingClientRect();
          const card = [...document.querySelectorAll('#rows .wcard')].pop();
          if (!card) return null;
          const r = card.getBoundingClientRect();
          return { x: r.left + 20, y: r.top + r.height / 2, above: log.top + 20 - r.top, below: r.bottom + 20 - log.bottom };
        })()`;
        let card = await run.evaluate(where);
        if (!card) return 'no worker card';
        if (card.above > 0) await run.roll(-card.above * ratio, 200);
        else if (card.below > 0) await run.roll(card.below * ratio, 200);
        card = await run.evaluate(where);
        if (card.above > 0 || card.below > 0) return `the worker card is out of sight (${JSON.stringify(card)})`;
        if ((await run.look()).choice !== 'read') return 'the scroll to the card followed';
        await run.click(card.x, card.y);
        await run.settle(null);
        if (away) {
          await run.metrics(run.width, run.height + 180);
          await run.settle(null);
        }
        await run.key('Escape', 'Escape');
        await run.settle(null);
        const back = await run.look();
        if (back.choice !== 'read') return `back, the choice is ${back.choice}`;
        await run.send();
        const sent = await run.look();
        if (!follows(sent) || Math.abs(blankOf(sent)) > 1) return `sent: ${sent.choice}, blank ${blankOf(sent)}`;
        if (!away) {
          await run.metrics(run.width, run.height + 180);
          await run.settle(null);
        }
        const b = await run.look();
        if (!follows(b)) return `the choice is ${b.choice}`;
        const want = away ? 0 : Math.round(180 * ratio);
        if (Math.abs(Case.moved(sent, b) - want) > 1) return `the lines moved ${Case.moved(sent, b)}, not ${want}`;
        return Math.abs(blankOf(b)) <= 1 ? null : `blank ${blankOf(b)} below the end`;
      });
    }
    // A worker's view, with a call, opened and left again before the next
    // frame, so the rows it drew go before the frames they asked for. The
    // page stopping fails the case, as any error in its console does.
    for (const view of ['full', 'quiet']) {
      await play(ratio, `a worker's view opened and left before the next frame, ${view}`, async (run) => {
        await run.fill();
        await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
        const { call } = await run.feed({ do: 'call', worker: 'r1', tool: 'shell', parameters: { command: `ls ${run.words(2)}` } });
        await run.feed({ do: 'result', worker: 'r1', call, tool: 'shell', output: 'exit code 0, 0.1 s' });
        await run.settle(null);
        const left = await run.evaluate(`(async () => {
          const card = [...document.querySelectorAll('#rows .wcard')].pop();
          if (!card) return false;
          card.click();
          await new Promise((resolve) => setTimeout(resolve, 0));
          window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
          return true;
        })()`);
        if (!left) return 'no worker card';
        await run.settle(null);
        return null;
      }, view);
    }
    await play(ratio, 'the keyboard takes only blank while reading, a scroll down follows, and it goes', async (run) => {
      await run.fill();
      const a = await run.blank(300 * ratio, 10);
      if (a.choice !== 'read') return `the choice is ${a.choice}`;
      await run.metrics(run.width, run.height - 180);
      await run.settle(null);
      const b = await run.roll(0.5, 300);
      if (!follows(b) || Math.abs(blankOf(b)) > 1) return `the scroll down: ${b.choice}, blank ${blankOf(b)}`;
      await run.metrics(run.width, run.height + 180);
      await run.settle(null);
      const c = await run.look();
      if (!follows(c)) return `the choice is ${c.choice}`;
      return Math.abs(blankOf(c)) <= 1 ? null : `blank ${blankOf(c)} below the end`;
    });
    for (const narrower of [0, 200]) {
      const width = narrower ? `, the window ${narrower} narrower meanwhile` : '';
      await play(ratio, `a message sent from above the end, then the keyboard goes, leaves no blank${width}`, async (run) => {
        await run.fill();
        await run.roll(-200, 0);
        await run.metrics(run.width, run.height - 180);
        await run.settle(null);
        if (narrower) {
          await run.metrics(run.width - narrower, run.height);
          await run.settle(null);
        }
        await run.send();
        const sent = await run.look();
        // (At a ratio of 1.5 the end may stand a device pixel above the
        // edge as sending puts it there.)
        if (!follows(sent) || Math.abs(blankOf(sent)) > 1) return `sent: ${sent.choice}, blank ${blankOf(sent)}`;
        await run.metrics(run.width, run.height + 180);
        await run.settle(null);
        const b = await run.look();
        if (!follows(b)) return `the choice is ${b.choice}`;
        return blankOf(b) === blankOf(sent) ? null : `blank ${blankOf(b)} below the end, ${blankOf(sent)} as it was sent`;
      });
    }
    for (const lines of [0, 1, 5]) {
      await play(ratio, `the message box grows 3 lines and shrinks with ${lines} lines of blank`, async (run) => {
        await run.fill();
        const line = await run.evaluate('__meter.lineHeight()');
        const a = lines ? await run.blank(lines * line + 10, 10) : await run.look();
        await run.focusBox();
        for (let at = 0; at < 3; at++) await run.type(`${run.words(2)}\n`);
        await run.settle(null);
        await run.evaluate(`document.querySelector('.field textarea').select()`);
        await run.key('Backspace', 'Backspace');
        await run.settle(null);
        const b = await run.look();
        const moved = Case.moved(a, b);
        return moved === 0 ? null : `the lines are ${moved} from their rows`;
      });
    }
    // An iPhone's keyboard over the answer panel. Safari shrinks only the
    // visual viewport for it, and the layout viewport and 100dvh stay, so
    // the case does the same to the page. The answer field with the focus
    // and Send stay above the keyboard, and in the field's list, as the
    // keyboard comes, as the page pans and as the keyboard grows. The
    // message box does once it has the focus. Once the keyboard goes, the
    // panel, its list's scroll, the field, and the transcript's lines are
    // where they were. With two questions, the field is the first's, in the
    // middle of the list.
    for (const [width, height, visual] of [[390, 844, 409], [320, 568, 300]]) {
      for (const questions of [1, 2]) {
        await play(ratio, `touch: the keyboard over the answer panel leaves the field and Send in sight (${width} px, ${questions} questions)`, async (run) => {
          await run.metrics(width, height);
          await run.fill(8);
          const choices = () => Array.from({ length: 5 }, () => run.words(1));
          const also = questions === 2 ? [{ id: 'q2', text: `${run.words(8)}?`, choices: choices() }] : [];
          await run.feed({ do: 'ask', id: 'q1', text: `${run.words(70)}?`, choices: choices(), default: run.words(1), also, waits: false });
          await run.settle(null);
          if (!(await run.evaluate(`!!document.querySelector('section.answers:not(.ended)')`))) return 'the answer panel didn\'t open';
          await run.evaluate(`document.querySelector('section.answers .answers-other').focus()`);
          await run.settle(null);
          // The visual viewport's height and place as an iPhone's keyboard
          // makes them, or the window's again with `null`.
          await run.evaluate(`(() => {
            const viewport = window.visualViewport;
            window.__keyboard = (height, top) => {
              delete viewport.height;
              delete viewport.offsetTop;
              if (height !== null) {
                Object.defineProperty(viewport, 'height', { configurable: true, get: () => height });
                Object.defineProperty(viewport, 'offsetTop', { configurable: true, get: () => top });
              }
              viewport.dispatchEvent(new Event(top ? 'scroll' : 'resize'));
            };
            return true;
          })()`);
          const measure = `(() => {
            const box = (element) => {
              if (!element) return null;
              const r = element.getBoundingClientRect();
              return { top: r.top, bottom: r.bottom, left: r.left, right: r.right };
            };
            const viewport = window.visualViewport;
            const panel = document.querySelector('section.answers');
            const list = panel?.querySelector('.answers-list');
            return {
              shown: { top: viewport.offsetTop, bottom: viewport.offsetTop + viewport.height },
              focus: document.activeElement?.matches('.answers-other') ? 'field' : document.activeElement?.matches('.compose textarea') ? 'message box' : 'elsewhere',
              panel: box(panel),
              list: box(list),
              scrolled: list?.scrollTop,
              field: box(panel?.querySelector('.answers-other')),
              send: box(panel?.querySelector('.answers-foot .btn.primary')),
              messageBox: box(document.querySelector('.compose .field')),
              body: box(document.body),
              page: [document.scrollingElement.scrollTop, document.body.scrollTop, window.scrollY],
            };
          })()`;
          const px = (part) => `${part.top.toFixed(1)}–${part.bottom.toFixed(1)}`;
          const inSight = (shot, when, parts) => {
            for (const [name, part] of parts) {
              if (!part) return `${when}, ${name} is gone`;
              if (part.top < shot.shown.top - 0.5 || part.bottom > shot.shown.bottom + 0.5) {
                return `${when}, ${name} stands at ${px(part)}, outside ${px(shot.shown)} above the keyboard`;
              }
            }
            return null;
          };
          const a = await run.look();
          const before = await run.evaluate(measure);
          if (before.focus !== 'field') return 'the answer field has no focus';
          for (const [keyboard, top, when] of [[visual, 0, 'with the keyboard up'], [visual, 60, 'with the page panned'], [visual - 44, 0, 'with the keyboard taller']]) {
            await run.evaluate(`__keyboard(${keyboard}, ${top})`);
            await run.settle(null);
            const shot = await run.evaluate(measure);
            if (shot.focus !== 'field') return `${when}, the focus is ${shot.focus}`;
            const problem = inSight(shot, when, [['the answer field', shot.field], ['Send', shot.send]]);
            if (problem) return problem;
            if (shot.field.top < shot.list.top - 0.5 || shot.field.bottom > shot.list.bottom + 0.5) {
              return `${when}, the answer field stands at ${px(shot.field)}, outside its list's ${px(shot.list)}`;
            }
          }
          await run.evaluate(`document.querySelector('.compose textarea').focus()`);
          await run.settle(null);
          const boxed = await run.evaluate(measure);
          if (boxed.focus !== 'message box') return `with the keyboard up, a tap on the message box leaves the focus ${boxed.focus}`;
          const problem = inSight(boxed, 'with the message box focused', [['the message box', boxed.messageBox]]);
          if (problem) return problem;
          await run.evaluate(`__keyboard(null, 0)`);
          await run.settle(null);
          const after = await run.evaluate(measure);
          const b = await run.look();
          for (const name of ['panel', 'list', 'scrolled', 'field', 'send', 'messageBox', 'body', 'page']) {
            if (JSON.stringify(after[name]) !== JSON.stringify(before[name])) {
              return `once the keyboard went, ${name} is ${JSON.stringify(after[name])}, not ${JSON.stringify(before[name])} as before`;
            }
          }
          const moved = Case.moved(a, b);
          if (moved !== 0) return `once the keyboard went, the transcript's lines moved ${moved}`;
          // (Neither field may offer to fill in a contact's details or an
          // address. Safari ignores autocomplete="off", so the answer field's
          // name has "search" in it.)
          const offers = await run.evaluate(`[...document.querySelectorAll('section.answers .answers-other, .compose textarea')]
            .filter((field) => field.autocomplete !== 'off' || (field.matches('.answers-other') && !field.name.includes('search')))
            .map((field) => field.outerHTML.slice(0, 120))`);
          if (offers.length) return `fields offer autofill: ${offers.join(', ')}`;
          return null;
        });
      }
    }
    // A row whose words and spinner leave little room still shows its
    // button whole, on one line, inside the row, and its words give way,
    // with at least 8 characters' room. A Quiet row of several calls says
    // what runs first, with nothing after it.
    for (const view of ['quiet', 'full']) {
      await play(ratio, `touch: a running row with Move to background fits a phone (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.settle(null);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        const dir = run.words(3).split(' ').join('/');
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `ls ${dir}` } });
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        const path = run.words(4).split(' ').join('/');
        await run.feed({ do: 'call', tool: 'shell', parameters: { command: `sleep 40; tail -3 ../${path}/target/debug/build/output` } });
        await run.feed({ do: 'movable' });
        const measure = `(() => {
          const line = [...document.querySelectorAll('#rows .call-line')].find((line) => line.querySelector('.call-action:not(.kept)'));
          if (!line) return null;
          const row = line.closest('.row').getBoundingClientRect();
          const button = line.querySelector('.call-action:not(.kept)');
          const what = line.querySelector('.what');
          const right = Math.max(...[...line.querySelectorAll('*')].map((each) => each.getBoundingClientRect().right));
          const zero = document.createElement('span');
          zero.style.cssText = 'position: absolute; display: inline-block; white-space: nowrap; visibility: hidden';
          zero.style.font = getComputedStyle(what).font;
          zero.textContent = '00000000';
          document.body.appendChild(zero);
          const eight = zero.getBoundingClientRect().width;
          zero.remove();
          // (The room the line leaves its words and what follows them, as
          // the page measures it to fit them, web/src/fit.rs.)
          const said = line.querySelector(':scope > .said');
          let after = 0;
          for (let each = said.nextElementSibling; each; each = each.nextElementSibling) {
            const style = getComputedStyle(each);
            const margins = each.className.includes('call-action') ? parseFloat(style.marginLeft) + parseFloat(style.marginRight) : 0;
            after += each.getBoundingClientRect().width + 6 + margins;
          }
          return {
            past: right - row.right,
            line: line.getBoundingClientRect().height,
            button: button.getBoundingClientRect().height,
            clipped: button.scrollWidth > button.clientWidth,
            room: line.getBoundingClientRect().right - said.getBoundingClientRect().left - after,
            // (The page cuts its words itself, where a word ends, with "…".)
            cut: what.scrollWidth > what.clientWidth || what.textContent.endsWith('…'),
            eight,
            note: [...line.querySelectorAll('.outcome')].some((each) => each.textContent.includes('running')),
          };
        })()`;
        // (The status, which says the call may move, comes every 2 s.)
        let shot = null;
        for (let at = 0; at < 40 && !shot; at++) {
          await run.settle(null);
          shot = await run.evaluate(measure);
          if (!shot) await new Promise((done) => setTimeout(done, 100));
        }
        if (!shot) return 'no Move to background';
        if (view === 'quiet' && shot.note) return 'the row says what runs after its words, not first';
        if (shot.past > 0.5) return `the row runs ${shot.past} px past its right edge`;
        if (shot.clipped || shot.button > 24.5) return `the button wraps or is cut (${shot.button} px tall)`;
        if (shot.line > 20.5) return `the line is ${shot.line} px tall`;
        if (!shot.cut) return 'the words fit whole, so nothing gave way';
        if (shot.room < shot.eight - 1) return `the words have ${shot.room} px, under 8 characters (${shot.eight} px)`;
        return null;
      }, view);
    }
    // A long command at a phone's width. The live line is one line in each
    // view, a row keeps its height as its button comes and goes, and the
    // end keeps its place as the call ends (no blank comes below it).
    for (const view of ['quiet', 'full', 'messages']) {
      await play(ratio, `touch: a long command's live line is one line, and its end keeps its place (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(8);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        await run.feed({ do: 'text', text: `${run.some(8, 4)}.` });
        await run.settle(null);
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: LONG_COMMAND } });
        await run.settle('Working… → call');
        const live = `(() => {
          const working = document.querySelector('#rows > .working > .what');
          const line = [...document.querySelectorAll('#rows .call-line')].pop();
          return {
            working: working ? working.getBoundingClientRect().height : 0,
            row: line ? line.closest('.row').getBoundingClientRect().height : 0,
            button: !!(line && line.querySelector('.call-action:not(.kept)')),
            // (Its words as cut and its marker, which the button's room,
            // kept from the start, leaves as they were.)
            words: line ? (line.querySelector('.said') || line).textContent : '',
            mark: line ? (line.querySelector('.mark') || line).textContent : '',
          };
        })()`;
        const before = await run.evaluate(live);
        await run.feed({ do: 'movable' });
        // (The status, which says the call may move, comes every 2 s.)
        let after = before;
        for (let at = 0; at < 40 && view !== 'messages' && !after.button; at++) {
          await run.settle(null);
          after = await run.evaluate(live);
          if (!after.button) await sleep(100);
        }
        // (Each check is made, and the call ends, before the first problem
        // is said, so the meter's own check of the blank sees the end too.)
        const problems = [];
        if (view !== 'messages' && !after.button) problems.push('no Move to background');
        if (Math.max(before.working, after.working) > 20.5) problems.push(`the live line is ${Math.max(before.working, after.working)} px tall`);
        if (Math.abs(after.row - before.row) > 0.5) problems.push(`the row went from ${before.row} to ${after.row} px as its button came`);
        if (view !== 'messages' && after.words !== before.words) problems.push(`its words went from "${before.words}" to "${after.words}" as its button came`);
        if (after.mark !== before.mark) problems.push(`its marker went from "${before.mark}" to "${after.mark}" as its button came`);
        const running = await run.look();
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 9.0 s\nok' });
        await run.feed({ do: 'movable' });
        await run.settle('call → its result');
        const ended = await run.look();
        const grew = Math.round(blankBelow(ended) - blankBelow(running));
        if (grew > 0) problems.push(`${grew} device px of blank came below the end as the call ended`);
        return problems[0] ?? null;
      }, view);
    }
    // A running command's Move to background, and a started job's Stop,
    // come into the room their line kept from the start. The line's words,
    // its marker, and its row's height with what it opens to stay as they
    // were, and so does a note that waits below it. Each row is open first,
    // the command's of its own and the started job's in a Quiet row of two
    // calls (in Full, its own line).
    for (const view of ['quiet', 'full']) {
      await play(ratio, `touch: a call's button comes into the room its line kept (${view})`, async (run) => {
        await run.metrics(320, 844);
        await run.fill(4);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        // (The line whose button comes, which holds its room from the start.)
        const line = `[...document.querySelectorAll('#rows .call-line')].filter((line) => line.querySelector(':scope > .call-action')).pop()`;
        const measure = `(() => {
          const line = ${line};
          const below = [...document.querySelectorAll('#rows > .row')].pop();
          if (!line || !below) return null;
          const details = line.closest('details');
          return {
            words: (line.querySelector('.said') || line).textContent,
            mark: (line.querySelector('.mark') || line).textContent,
            row: line.closest('.row').getBoundingClientRect().height,
            open: details ? details.open : null,
            below: below.getBoundingClientRect().top,
            last: below.contains(line),
            button: !!line.querySelector('.call-action:not(.kept)'),
          };
        })()`;
        const open = async () => {
          await run.settle(null);
          const at = await run.evaluate(`(() => {
            const line = ${line};
            const details = line && line.closest('details');
            if (!details || details.open) return null;
            const r = line.getBoundingClientRect();
            return [r.left + 30, r.top + r.height / 2];
          })()`);
          if (at) await run.click(at[0], at[1]);
        };
        const problems = [];
        const arrives = async (what, step) => {
          await run.settle(null);
          const before = await run.evaluate(measure);
          await step();
          let after = before;
          for (let at = 0; at < 40 && !(after && after.button); at++) {
            await run.settle(null);
            after = await run.evaluate(measure);
            if (!(after && after.button)) await sleep(100);
          }
          if (!before || !after || !after.button) return problems.push(`no ${what}`);
          if (before.button) problems.push(`${what} showed before its step`);
          if (before.last) problems.push(`nothing waits below the line ${what} comes to`);
          if (before.open !== true) problems.push(`the line ${what} comes to isn't open (${before.open})`);
          for (const key of ['words', 'mark', 'row', 'open', 'below']) {
            if (before[key] !== after[key]) problems.push(`${key} went from ${JSON.stringify(before[key])} to ${JSON.stringify(after[key])} as ${what} came`);
          }
        };
        // A command of its own row, open, with a note below.
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `cargo test -p ${run.words(1)} --release` } });
        await open();
        await run.feed({ do: 'note', text: `Also ${run.words(3)}`, seq: 1 });
        await arrives('Move to background', () => run.feed({ do: 'movable' }));
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 9.0 s\nok' });
        await run.feed({ do: 'movable' });
        await run.feed({ do: 'read', seq: 1 });
        // A started job after a quick command, one Quiet row, open, with a
        // note below.
        const ls = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `ls ${run.words(1)}` } });
        await run.feed({ do: 'result', call: ls.call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        const started = await run.feed({ do: 'call', tool: 'terminal_start', parameters: { command: `./migrate ${run.words(2)}` } });
        const job = crypto.randomUUID();
        await run.feed({ do: 'result', call: started.call, tool: 'terminal_start', output: JSON.stringify({ job_id: job, state: 'running' }) });
        await open();
        await run.feed({ do: 'note', text: `And ${run.words(3)}`, seq: 2 });
        await arrives('Stop', () => run.feed({ do: 'job', id: job, call: started.call, text: './migrate' }));
        await run.feed({ do: 'job_ended', job });
        await run.settle(null);
        return problems[0] ?? null;
      }, view);
    }
    // A wait for workers can move to the background too (its tool's mode is
    // Own), so its line keeps the room of Move to background from the start.
    // As the button comes, the line says the same words with the same
    // marker, and its words, its spinner, and the line itself stand where
    // they stood, on a phone and on a wider one.
    for (const view of ['quiet', 'full']) {
      for (const width of [320, 390]) {
        await play(ratio, `touch: a running wait for workers keeps its line as Move to background comes (${view}, ${width})`, async (run) => {
          await run.metrics(width, 844);
          await run.fill(4);
          await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
          const measure = `(() => {
            const line = [...document.querySelectorAll('#rows .call-line')].pop();
            if (!line) return null;
            const box = (selector) => {
              const each = selector ? line.querySelector(selector) : line;
              if (!each) return null;
              const r = each.getBoundingClientRect();
              return [r.left, r.top, r.width, r.height].map((n) => Math.round(n * 100) / 100).join(' ');
            };
            return {
              text: (line.querySelector('.said') || line).textContent,
              mark: (line.querySelector('.mark') || line).textContent,
              line: box(null),
              words: box('.what'),
              spinner: box('.spinner'),
              row: line.closest('.row').getBoundingClientRect().height,
              button: !!line.querySelector('.call-action:not(.kept)'),
            };
          })()`;
          const { call } = await run.feed({ do: 'call', tool: 'wait_for_agents', parameters: {} });
          await run.settle(null);
          const before = await run.evaluate(measure);
          await run.feed({ do: 'movable' });
          let after = before;
          for (let at = 0; at < 40 && !(after && after.button); at++) {
            await run.settle(null);
            after = await run.evaluate(measure);
            if (!(after && after.button)) await sleep(100);
          }
          await run.feed({ do: 'result', call, tool: 'wait_for_agents', output: 'r1 finished.' });
          await run.feed({ do: 'movable' });
          await run.settle(null);
          if (!before || !after || !after.button) return 'no Move to background';
          if (before.button) return 'Move to background showed before the status offered it';
          for (const key of ['text', 'mark', 'line', 'words', 'spinner', 'row']) {
            if (before[key] !== after[key]) return `${key} went from ${JSON.stringify(before[key])} to ${JSON.stringify(after[key])} as Move to background came`;
          }
          return null;
        }, view);
      }
    }
    // A finished worker whose work came before the page's history began
    // shows its report alone in its view, which opens at its end as every
    // worker's view does. A finger drags it and lifts, and it stays where
    // the finger left it. (It went back to its top, as the page measured
    // only the rows and took the view for empty.)
    await play(ratio, 'touch: a worker\'s view of its report alone stays where a finger leaves it', async (run) => {
      await run.metrics(390, 844);
      await run.fill(8);
      await run.feed({ do: 'restored', id: 'r7', task: `Task ${run.words(4)}`, text: Array.from({ length: 30 }, () => run.some(12, 8)).join('\n\n') });
      await run.settle(null);
      await run.evaluate(`document.querySelector('.workers-button')?.click()`);
      await run.settle(null);
      const opened = await run.evaluate(`(() => {
        const card = document.querySelector('dialog .wcard:not(.main)');
        if (!card) return false;
        card.click();
        return true;
      })()`);
      if (!opened) return "no worker's card in the workers sheet";
      await run.settle(null);
      const a = await run.look();
      if (!(await run.evaluate(`/It reported/.test(document.getElementById('log').textContent)`))) return 'the view shows no report';
      // (Where the note stands, in device pixels, and the view.)
      const note = `Math.round(document.querySelector('#log .empty').getBoundingClientRect().top * devicePixelRatio)`;
      const from = await run.evaluate(note);
      const at = await run.evaluate(`document.getElementById('log').scrollTop`);
      // (Up from its end, or down from its top where it opened there.)
      const by = at > 300 ? -300 : 300;
      const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: box[0], y: box[1] }] }, run.session));
      await run.evaluate(`document.getElementById('log').scrollBy({ top: ${by}, behavior: 'instant' })`);
      await run.settle(null);
      const dragged = await run.evaluate(note);
      if (dragged - from !== Math.round(-by * ratio)) return `the drag moved the note ${dragged - from} device px, not ${Math.round(-by * ratio)}`;
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] }, run.session));
      await run.settle(null);
      // (The browser's bars a pixel taller and back, as Safari's go as the
      // page scrolls, which the page settles.)
      for (const height of [843, 844]) {
        await run.metrics(390, height);
        await run.settle(null);
        const left = await run.evaluate(note);
        if (left !== dragged) return `the note went ${left - dragged} device px once the finger lifted, the view ${height} tall (it opened at ${at})`;
      }
      const edge = a.endRaw === null ? null : Math.round(a.edgeRaw - a.endRaw);
      return edge === 0 ? null : `it opened with the end ${edge} device px above the bottom edge`;
    });
    // A fold above a running call opens, the call ends meanwhile, and the
    // fold closes. No line is lower than before, and no blank is left. (Full
    // shows a command's output from the start, so there it's closed first.)
    for (const view of ['quiet', 'full']) {
      await play(ratio, `touch: a fold above a running call, which ends while it's open (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(8);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        const ls = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `ls ${run.words(2).split(' ').join('/')}` } });
        const listing = Array.from({ length: 4 }, () => run.words(2)).join('\n');
        await run.feed({ do: 'result', call: ls.call, tool: 'shell', output: `exit code 0, 0.1 s\n${listing}` });
        await run.feed({ do: 'text', text: `${run.some(8, 4)}.` });
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: LONG_COMMAND } });
        await run.feed({ do: 'movable' });
        for (let at = 0; at < 40; at++) {
          await run.settle(null);
          if (await run.evaluate(`!!document.querySelector('#rows .call-action:not(.kept)')`)) break;
          await sleep(100);
        }
        const fold = `(() => {
          const line = [...document.querySelectorAll('#rows .call-line')].find((line) => /\\bls\\b/.test(line.textContent) && !line.querySelector('.call-action:not(.kept)'));
          if (!line) return null;
          const r = line.getBoundingClientRect();
          return [r.left + 30, r.top + r.height / 2, !!line.closest('details[open]')];
        })()`;
        const shut = await run.evaluate(fold);
        if (shut && shut[2]) {
          await run.click(shut[0], shut[1]);
          await run.settle(null);
        }
        const a = await run.look();
        if (!follows(a)) return `the case began ${a.choice}`;
        const at = await run.evaluate(fold);
        if (!at || at[2]) return 'no closed fold above the running call';
        await run.click(at[0], at[1]);
        await run.settle(null);
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 9.0 s\nok' });
        await run.feed({ do: 'movable' });
        await run.settle(null);
        const again = await run.evaluate(fold);
        if (!again) return 'the fold went';
        await run.click(again[0], again[1]);
        await run.settle(null);
        const c = await run.look();
        for (const [id, line] of a.ids) {
          const now = c.ids.get(id);
          if (now && Math.round(now.raw - line.raw) > 0) return `${id} is ${Math.round(now.raw - line.raw)} device px lower`;
        }
        const left = Math.round(blankBelow(c) - blankBelow(a));
        if (left > 0) return `${left} device px of blank left below the end`;
        return null;
      }, view);
    }
    // Quiet keeps the live line while a short call waits to join its group.
    // Full shows the call at once. In either view, no line moves down and
    // no blank comes below the end when the call starts or ends.
    for (const view of ['quiet', 'full']) {
      await play(ratio, `touch: a short call starts and ends without shifting the feed (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(8);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        const ls = () => `ls ${run.words(2).split(' ').join('/')}`;
        for (let n = 0; n < 2; n++) {
          const ended = await run.feed({ do: 'call', tool: 'shell', parameters: { command: ls() } });
          await run.feed({ do: 'result', call: ended.call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        }
        await run.settle(null);
        const before = await run.look();
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: ls() } });
        await run.feed({ do: 'movable' });
        await run.settle('Working… → call');
        const running = await run.look();
        const rows = `[...document.querySelectorAll('#rows > .row')].filter((row) => row.getBoundingClientRect().height > 0).map((row) => row.className + ' ' + row.textContent.trim().replace(/\\s+/g, ' ').slice(0, 60))`;
        const runningRows = await run.evaluate(rows);
        if (view === 'quiet') {
          if (!/Ran 2 commands/.test(runningRows.at(-2)) || !/working Working…$/.test(runningRows.at(-1))) {
            return `the running call changed the group or the live line: ${runningRows.slice(-3).join(' | ')}`;
          }
          if (runningRows.some((row) => /Running/.test(row))) return 'the pending call had its own row';
        }
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        await run.feed({ do: 'movable' });
        await run.settle('call → its result');
        const ended = await run.look();
        const endedRows = await run.evaluate(rows);
        if (view === 'quiet' && !endedRows.some((row) => /Ran 3 commands/.test(row))) return `it didn't join its group: ${endedRows.slice(-2).join(' | ')}`;
        for (const [from, to] of [[before, running], [running, ended]]) {
          for (const [id, line] of from.ids) {
            const now = to.ids.get(id);
            if (now && now.text === line.text && Math.round(now.raw - line.raw) > 0) return `${id} went ${Math.round(now.raw - line.raw)} device px down`;
          }
          const grew = Math.round(blankBelow(to) - blankBelow(from));
          if (grew > 0) return `${grew} device px of blank came below the end`;
        }
        return null;
      }, view);
    }
    // Finishing a command above an open row must not regroup calls, close
    // rows, or move any line down.
    for (const view of ['quiet', 'full']) {
      await play(ratio, `touch: a call that runs ends while a row below it is open (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(8);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        const ls = () => `ls ${run.words(2).split(' ').join('/')}`;
        const ended = await run.feed({ do: 'call', tool: 'shell', parameters: { command: ls() } });
        await run.feed({ do: 'result', call: ended.call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: ls() } });
        const read = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
        await run.feed({ do: 'result', call: read.call, tool: 'read_file', output: '1 | fn main() {}\n2 | }' });
        await run.settle(null);
        const below = await run.evaluate(`(() => {
          const line = [...document.querySelectorAll('#rows .call-line')].filter((line) => /\\.rs/.test(line.textContent)).pop();
          if (!line) return null;
          const r = line.getBoundingClientRect();
          return [r.left + 30, r.top + r.height / 2];
        })()`);
        if (!below) return 'no row below the running call';
        await run.click(below[0], below[1]);
        await run.settle(null);
        // (The row the reader opened, by its key.)
        const readOpen = `(() => {
          const line = [...document.querySelectorAll('#rows .call-line')].filter((line) => /\\.rs/.test(line.textContent)).pop();
          return !!line && !!line.closest('details[open]');
        })()`;
        if (!(await run.evaluate(readOpen))) return "the row below didn't open";
        const before = await run.look();
        await run.feed({ do: 'result', call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        await run.settle('call → its result');
        const after = await run.look();
        if (!(await run.evaluate(readOpen))) return 'the row below closed as the call ended';
        for (const [id, line] of before.ids) {
          const now = after.ids.get(id);
          if (now && now.text === line.text && Math.round(now.raw - line.raw) > 0) return `${id} went ${Math.round(now.raw - line.raw)} device px down`;
        }
        return null;
      }, view);
    }
    // An open code run whose words fit on its line alone keeps its lines,
    // and so does a row after it, as its first call starts. The count of
    // calls and the call that runs show only in the room its words leave,
    // so its words stay whole and nothing comes in above its code, and the
    // call shows nothing in the run yet, so the run doesn't grow. (The
    // window is as narrow as leaves the count no room beside the words.)
    await play(ratio, "an open code run keeps its lines as its count of calls comes (quiet)", async (run) => {
      await run.metrics(560, 800);
      await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
      const code = Array.from({ length: 4 }, () => run.some(2, 3)).join('\n');
      const { call } = await run.feed({ do: 'call', tool: 'run_code', parameters: { code, purpose: 'rename the setting in every crate' } });
      await run.settle(null);
      const line = `(() => {
        const row = [...document.querySelectorAll('#rows .row.quiet')].pop();
        if (!row) return null;
        const summary = row.querySelector('summary');
        const what = summary.querySelector('.what');
        const r = summary.getBoundingClientRect();
        // (The page cuts its words itself, where a word ends, with "…".)
        return { x: r.left + 30, y: r.top + r.height / 2, open: row.querySelector('details').open, cut: what.scrollWidth > what.clientWidth + 0.5 || what.textContent.endsWith('…') };
      })()`;
      const shut = await run.evaluate(line);
      if (!shut) return 'no Quiet row';
      if (shut.cut) return 'its words are cut before its calls come';
      await run.click(shut.x, shut.y);
      await run.settle(null);
      // (A row after it.)
      await run.feed({ do: 'notice', text: run.some(3, 3) });
      await run.settle(null);
      if (!(await run.evaluate(line)).open) return "the row didn't open";
      const before = await run.look();
      await run.feed({ do: 'nested', run: call, tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
      await run.settle(null);
      const after = await run.look();
      if ((await run.evaluate(line)).cut) return 'the count of calls cut its words on the line';
      const moved = Case.moved(before, after);
      return moved === 0 ? null : `lines moved (${Number.isNaN(moved) ? 'some, not all' : `all, ${moved} device px`}) as its first call started`;
    }, 'quiet');
    // Show a long command in full exactly once. In Full it starts open. In
    // a merged Quiet row the reader opens the individual call.
    for (const view of ['full', 'quiet']) {
      await play(ratio, `touch: a long command's details show the command once (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(4);
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        const first = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `ls ${run.words(2).split(' ').join('/')}` } });
        await run.feed({ do: 'result', call: first.call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        const long = await run.feed({ do: 'call', tool: 'shell', parameters: { command: LONG_COMMAND } });
        await run.feed({ do: 'result', call: long.call, tool: 'shell', output: 'exit code 0, 9.0 s\nok' });
        await run.settle(null);
        const click = async (selector) => {
          const at = await run.evaluate(`(() => { const all = [...document.querySelectorAll(${JSON.stringify(selector)})]; const el = all[all.length - 1]; if (!el) return null; const r = el.getBoundingClientRect(); return [r.left + 30, r.top + r.height / 2]; })()`);
          if (!at) return false;
          await run.click(at[0], at[1]);
          await run.settle(null);
          return true;
        };
        if (view === 'quiet') {
          if (!(await click('#rows .row.quiet summary'))) return 'no Quiet row';
          if (!(await click('#rows .member-line'))) return 'no member line in the open row';
        }
        const copies = await run.evaluate(`[...document.querySelectorAll('#rows .held')].filter((held) => held.textContent.includes('databaseId,headSha')).length`);
        return copies === 1 ? null : `the whole command shows ${copies} times`;
      }, view);
    }
    // Match the gap above the composer divider to the gap between two rows
    // of the last item’s kind. Measure between em boxes, excluding
    // half-leading. Compare margins and line metrics with the gaps on
    // screen. Check a running and finished call, “Working…”, streaming
    // text, and a turn ending. Repeat after opening and closing a fold
    // above.
    for (const view of ['quiet', 'full', 'messages']) {
      await play(ratio, `touch: the composer stands where the next item of the last one's kind would (${view})`, async (run) => {
        await run.metrics(390, 844);
        await run.fill(8);
        const problems = [];
        let at = 0;
        const check = async (what) => {
          await run.settle(null);
          // (End first, as blank an end that got shorter left (rule 1) is
          // not the gap.)
          await run.press('End', 'End', (at += 100), 35);
          const gap = await run.evaluate(LAST_GAP);
          if (!gap) return problems.push(`${what}: nothing to measure`);
          const device = (px) => Math.round(px * gap.dpr);
          if (device(gap.under) !== device(gap.standard)) problems.push(`${what}: ${gap.kind} has ${gap.under} px under it to the composer, and two of its kind ${gap.standard}`);
          if (gap.pair !== null && device(gap.pair) !== device(gap.standard)) problems.push(`${what}: two ${gap.kind} rows on the screen are ${gap.pair} px apart, not ${gap.standard}`);
          return null;
        };
        await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
        await check('"Working…"');
        await run.feed({ do: 'text', text: `${run.some(8, 4)}.` });
        await check('text as it streams');
        const read = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
        await check('a call that runs');
        await run.feed({ do: 'result', call: read.call, tool: 'read_file', output: '1 | fn main() {}' });
        await check('"Working…" after a call');
        // A note waiting at the end, the user's message, whose top margin
        // (24 px) is more than its bottom one (12 px).
        await run.feed({ do: 'note', text: `And ${run.words(3)}`, seq: 1 });
        await check('a note waiting at the end');
        await run.feed({ do: 'read', seq: 1 });
        const ls = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `ls ${run.words(2).split(' ').join('/')}` } });
        await check('a second call that runs');
        // (A fold above, opened and closed, changes nothing at the end.)
        const fold = await run.evaluate(`(() => {
          const line = [...document.querySelectorAll('#rows .call-line')].find((line) => /\\.rs/.test(line.textContent));
          if (!line) return null;
          const r = line.getBoundingClientRect();
          return [r.left + 30, r.top + r.height / 2];
        })()`);
        if (fold) {
          await run.click(fold[0], fold[1]);
          await run.settle(null);
          await run.click(fold[0], fold[1]);
          await check('a call that runs, after a fold above opened and closed');
        }
        await run.feed({ do: 'result', call: ls.call, tool: 'shell', output: 'exit code 0, 0.1 s\na.rs' });
        await check('"Working…" after two calls');
        await run.feed({ do: 'text', text: `${run.some(8, 4)}.` });
        await check('the reply');
        await run.feed({ do: 'end' });
        await check('the turn line');
        // A read last, its content closed (Full keeps it in the column,
        // hidden), as a worker that finished leaves it.
        const last = await run.feed({ do: 'call', tool: 'read_file', parameters: { path: `src/${run.words(1)}.rs` } });
        await run.feed({ do: 'result', call: last.call, tool: 'read_file', output: '1 | fn main() {}' });
        await check('a read with its content closed');
        return problems[0] ?? null;
      }, view);
    }
    await play(ratio, 'touch: a finger lifted without a drag catches up to the end', async (run) => {
      await run.fill();
      const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + 100, r.top + 100]; })()`);
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: box[0], y: box[1] }] }, run.session));
      await run.feed({ do: 'text', text: `${run.some(40, 4)}\n\n${run.some(40, 4)}` });
      await run.settle(null);
      const held = await run.look();
      if (held.ids.size && held.end <= held.bottom) return 'the output didn\'t take the end off the screen';
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] }, run.session));
      await run.settle(null);
      const shot = await run.look();
      return follows(shot) ? null : `${shot.choice}, end ${shot.end} against ${shot.bottom}`;
    });
    // A follower's finger that moves while a line comes, such as a tap that
    // jitters or a swipe at the end that can't scroll further, and lifts.
    // Then another line comes. The view goes on following, with no marker.
    // (Chromium holds back a touch's moves inside its slop, so the jitter
    // case sends the page a touchmove of its own.)
    for (const [how, dx, dy, jitter] of [['moves a pixel sideways', 1, 0, false], ['jitters', 0, 0, true], ['swipes up at the end', 0, -40, false]]) {
      for (const scale of ratio === 2 ? [2, 3] : [ratio]) await play(scale, `touch: a finger that ${how} while a line comes, then lifts, keeps following`, async (run) => {
        await run.fill();
        const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + 100, r.top + 200]; })()`);
        const at = (x, y) => [{ x: box[0] + x, y: box[1] + y }];
        await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: at(0, 0) }, run.session));
        for (let step = 1; step <= 4; step++) {
          await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: at(dx * step / 4, dy * step / 4) }, run.session));
        }
        if (jitter) await run.evaluate(`window.dispatchEvent(new Event('touchmove'))`);
        await run.feed({ do: 'text', text: run.some(3, 2) });
        await run.settle(null);
        const held = await run.look();
        await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] }, run.session));
        await run.settle(null);
        const lifted = await run.look();
        await run.feed({ do: 'text', text: `\n\n${run.some(30, 4)}` });
        await run.settle(null);
        const later = await run.look();
        const say = (shot) => `${shot.choice}${shot.following ? ', following' : ''}, marker "${shot.marker}", end ${shot.end} against ${shot.bottom}, scrollTop ${shot.scrollTop}`;
        if (follows(lifted) && follows(later)) return null;
        return `held: ${say(held)}; lifted: ${say(lifted)}; another line: ${say(later)}`;
      });
    }
    // A follower's press that selects a word, by a drag across it or a
    // double or triple click, while a line comes, then lets go, and another
    // line comes. The view reads, and the selection stays where it was. A
    // drag over the margin selects nothing, and the view follows.
    for (const [how, drag, clicks, margin] of [['drag across a word', 38, 1, false], ['double click', 0, 2, false], ['triple click', 0, 3, false], ['drag over the margin', 4, 1, true]]) {
      await play(ratio, `a follower's ${how} while a line comes ${margin ? 'follows' : 'reads, its selection kept in place'}`, async (run) => {
        const shot = await run.fill();
        const line = [...shot.ids.values()].filter((line) => line.y > shot.top + 70 && line.y < shot.bottom - 100)[2];
        if (!line) return 'no line in the middle of the screen';
        const [x, y] = [margin ? 5 : line.x / ratio + 2, line.y / ratio + 6];
        const mouse = (type, dx, clickCount) => run.during(() => run.cdp.send('Input.dispatchMouseEvent', { type, x: x + dx, y, button: 'left', buttons: type === 'mouseReleased' ? 0 : 1, clickCount }, run.session));
        for (let click = 1; click <= clicks; click++) {
          await mouse('mousePressed', 0, click);
          if (click < clicks) await mouse('mouseReleased', 0, click);
        }
        if (drag) await mouse('mouseMoved', drag, clicks);
        await run.feed({ do: 'notice', text: run.some(3, 2) });
        await run.settle(null);
        const selected = `(() => { const s = getSelection(); return s.isCollapsed ? null : { text: s.toString().trim(), top: Math.round(s.getRangeAt(0).getBoundingClientRect().top * devicePixelRatio) }; })()`;
        const held = await run.evaluate(selected);
        await mouse('mouseReleased', drag, clicks);
        await run.settle(null);
        const released = { shot: await run.look(), selection: await run.evaluate(selected) };
        await run.feed({ do: 'notice', text: run.some(3, 2) });
        await run.settle(null);
        const later = { shot: await run.look(), selection: await run.evaluate(selected) };
        const say = ({ shot, selection }) => `${shot.choice}${shot.following ? ', following' : ''}, marker "${shot.marker}", selection ${JSON.stringify(selection)}`;
        if (margin) return !released.selection && follows(released.shot) && follows(later.shot) ? null : `released: ${say(released)}; another line: ${say(later)}`;
        if (!held) return 'the press selected nothing';
        const kept = (at) => at.shot.choice === 'read' && at.selection?.text === held.text && at.selection.top === held.top;
        return kept(released) && kept(later) ? null : `held: ${JSON.stringify(held)}; released: ${say(released)}; another line: ${say(later)}`;
      });
    }
    // A long press on a phone that selects a word while a line comes, and
    // the finger lifts. The view reads, and the selection stays put.
    await play(ratio, 'touch: a follower\'s long press that selects a word while a line comes reads, its selection kept in place', async (run) => {
      const shot = await run.fill();
      const line = [...shot.ids.values()].filter((line) => line.y > shot.top + 70 && line.y < shot.bottom - 100)[2];
      if (!line) return 'no line in the middle of the screen';
      const [x, y] = [line.x / ratio + 2, line.y / ratio + 6];
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] }, run.session));
      // (As the long press selects the word under it, and its lift leaves
      // the selection, which Chromium's tap would clear.)
      await run.evaluate(`window.addEventListener('touchend', (event) => event.preventDefault(), { passive: false, once: true })`);
      await run.evaluate(`(() => { const at = document.caretRangeFromPoint(${x}, ${y}); const node = at.startContainer; at.setStart(node, 0); at.setEnd(node, Math.min(4, node.length)); const s = getSelection(); s.removeAllRanges(); s.addRange(at); })()`);
      await run.feed({ do: 'notice', text: run.some(3, 2) });
      await run.settle(null);
      const selected = `(() => { const s = getSelection(); return s.isCollapsed ? null : { text: s.toString().trim(), top: Math.round(s.getRangeAt(0).getBoundingClientRect().top * devicePixelRatio) }; })()`;
      const held = await run.evaluate(selected);
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] }, run.session));
      await run.settle(null);
      const released = { shot: await run.look(), selection: await run.evaluate(selected) };
      await run.feed({ do: 'notice', text: run.some(3, 2) });
      await run.settle(null);
      const later = { shot: await run.look(), selection: await run.evaluate(selected) };
      const kept = (at) => at.shot.choice === 'read' && at.selection?.text === held?.text && at.selection.top === held.top;
      return held && kept(released) && kept(later) ? null : `held: ${JSON.stringify(held)}; released: ${released.shot.choice} ${JSON.stringify(released.selection)}; another line: ${later.shot.choice} ${JSON.stringify(later.selection)}`;
    });
    // A follower's fold that took the end off the screen, and the notices
    // that came below it, then the fold's row goes from the feed, or comes
    // back without it after a reconnection. The view follows at the end.
    for (const how of ['the row is removed', 'a reconnection leaves it out', 'a reconnection in another view leaves it out']) {
      await play(ratio, `a follower capped by a fold follows once ${how}`, async (run) => {
        await run.metrics(800, 255);
        await run.fill(15);
        const capped = await capByFold(run);
        if (typeof capped === 'string') return capped;
        const away = how.includes('another view');
        if (away) for (const view of ['full', 'messages']) await run.pickView(view);
        if (how === 'the row is removed') {
          await run.evaluate(`window.__meter.source.dispatchEvent(new MessageEvent('remove', { data: JSON.stringify({ id: ${capped.id} }) }))`);
        } else {
          await run.evaluate(`new Promise((done) => {
            const source = window.__meter.source;
            const fresh = new EventSource(source.url);
            fresh.addEventListener('reset', (event) => {
              fresh.close();
              const snapshot = JSON.parse(event.data);
              snapshot.items = snapshot.items.filter((item) => item.id > ${capped.id} + 1);
              source.dispatchEvent(new MessageEvent('reset', { data: JSON.stringify(snapshot) }));
              done(true);
            });
          })`);
        }
        await run.settle(null);
        if (away) await run.pickView('quiet');
        const shot = await run.look();
        return follows(shot) && !shot.marker && Math.abs(shot.end - shot.bottom) <= 1 ? null : `${shot.choice}${shot.following ? ', following' : ''}, marker "${shot.marker}", the end at ${shot.end} against ${shot.bottom}`;
      }, 'quiet');
    }
    // A follower opens a Quiet row of three commands, and in it the one
    // whose output takes the end off the screen. In another view a
    // reconnection leaves that command out, and back in Quiet the view
    // follows.
    await play(ratio, 'a follower capped by a command in a Quiet row follows once a reconnection in another view leaves it out', async (run) => {
      await run.metrics(800, 350);
      await run.fill(15);
      await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
      for (let at = 0; at < 3; at++) {
        const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: `echo ${run.words(1)}` } });
        await run.feed({ do: 'result', call, tool: 'shell', output: `exit code 0, 1.0 s\n${Array.from({ length: at === 1 ? 16 : 2 }, () => run.some(2, 3)).join('\n')}` });
      }
      await run.settle(null);
      const row = `[...document.querySelectorAll('#rows .row.quiet summary')].pop()`;
      await run.evaluate(`(${row}).click()`);
      await run.settle(null);
      if (!follows(await run.look())) return "the row's calls didn't fit";
      const member = `document.querySelectorAll('#rows .quiet-member[data-member]')[document.querySelectorAll('#rows .quiet-member[data-member]').length - 2]`;
      const id = await run.evaluate(`Number((${member}).dataset.member)`);
      await run.evaluate(`(${member}).querySelector('.member-line').click()`);
      await run.settle(null);
      const opened = await run.look();
      if (opened.capped !== 'fold') return `the command didn't cap the view (capped "${opened.capped}")`;
      for (let at = 0; at < 22; at++) await run.feed({ do: 'notice', text: `Notice ${run.words(2)}` });
      await run.settle(null);
      for (const view of ['full', 'messages']) await run.pickView(view);
      await run.evaluate(`new Promise((done) => {
        const source = window.__meter.source;
        const fresh = new EventSource(source.url);
        fresh.addEventListener('reset', (event) => {
          fresh.close();
          const snapshot = JSON.parse(event.data);
          snapshot.items = snapshot.items.filter((item) => item.id !== ${id} && item.id !== ${id} + 1);
          source.dispatchEvent(new MessageEvent('reset', { data: JSON.stringify(snapshot) }));
          done(true);
        });
      })`);
      await run.settle(null);
      await run.pickView('quiet');
      const shot = await run.look();
      return follows(shot) && !shot.marker && Math.abs(shot.end - shot.bottom) <= 1 ? null : `${shot.choice}${shot.following ? ', following' : ''}, capped "${shot.capped}", marker "${shot.marker}", the end at ${shot.end} against ${shot.bottom}`;
    }, 'quiet');
    // The same follower goes through the other views, or a worker's, and
    // back, where the fold still stands open at the top, and closes it. The
    // view follows at the end.
    for (const trip of ['the views', "a worker's view"]) {
      await play(ratio, `a follower capped by a fold closes it after ${trip} and back, and follows`, async (run) => {
        await run.metrics(800, 255);
        await run.fill(15);
        if (trip !== 'the views') await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
        const capped = await capByFold(run);
        if (typeof capped === 'string') return capped;
        if (trip === 'the views') {
          for (const view of ['full', 'messages', 'quiet']) await run.pickView(view);
        } else {
          await run.evaluate(`document.querySelector('#rows .wcard').click()`);
          await run.settle(null);
          if (!(await run.evaluate(`!!document.querySelector('.banner')`))) return "the worker's view didn't open";
          await run.key('Escape', 'Escape');
        }
        await run.settle(null);
        const back = await run.evaluate(`(() => { const line = ${capped.line}; return line && line.parentElement.open ? Math.round(line.getBoundingClientRect().top - document.getElementById('log').getBoundingClientRect().top) : null; })()`);
        if (back === null || Math.abs(back) > 1) return `back, the fold isn't open at the top (${back})`;
        await run.evaluate(`${capped.line}.click()`);
        await run.settle(null);
        const shot = await run.look();
        return follows(shot) && !shot.marker && Math.abs(shot.end - shot.bottom) <= 1 ? null : `closed: ${shot.choice}${shot.following ? ', following' : ''}, marker "${shot.marker}", the end at ${shot.end} against ${shot.bottom}`;
      }, 'quiet');
    }
    // A follower opens a worker's view, the main agent's output comes
    // meanwhile, and the follower comes back. The main view follows on.
    for (const view of ['full', 'quiet']) {
      await play(ratio, `a follower back from a worker's view after output came follows (${view})`, async (run) => {
        await run.fill();
        await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
        await run.feed({ do: 'text', worker: 'r1', text: `${run.some(4, 8)} ` });
        await run.settle(null);
        const before = await run.look();
        if (!follows(before)) return `not following before (${before.choice})`;
        const opened = await run.evaluate(`(() => {
          const card = [...document.querySelectorAll('#rows .wcard')].pop();
          if (!card) return false;
          card.click();
          return true;
        })()`);
        if (!opened) return 'no worker card';
        await run.settle(null);
        if (!(await run.evaluate(`!!document.querySelector('.banner')`))) return 'the worker view did not open';
        for (let at = 0; at < 3; at++) await run.feed({ do: 'text', text: `${run.some(12, 8)}\n\n` });
        await run.settle(null);
        await run.key('Escape', 'Escape');
        await run.settle(null);
        const back = await run.look();
        return follows(back) && !back.marker ? null : `back: ${back.choice}${back.following ? ', following' : ''}, marker "${back.marker}", end ${back.end} against ${back.bottom}`;
      }, view);
    }
    // On a phone with nothing held, check that the view keeps following
    // without a marker. Include calls and results, text, thinking, worker
    // starts and completions, keyboard changes, and view switches. Some
    // changes share a frame with new output.
    if (ratio === 2) for (const view of ['quiet', 'full']) await play(3, `touch: a follower in ${view} keeps following through calls, workers, the keyboard and the views`, async (run) => {
      await run.metrics(393, 659);
      await run.settle(null);
      await run.fill(10);
      await run.feed({ do: 'started' });
      const problems = [];
      const check = async (what) => {
        await run.settle(null);
        const shot = await run.look();
        if (!follows(shot) || shot.marker) problems.push(`${what}: ${shot.choice}${shot.following ? ', following' : ''}, marker "${shot.marker}", end ${shot.end} against ${shot.bottom}`);
      };
      const live = [];
      let workers = 0;
      let keyboard = false;
      for (let step = 0; step < 80 && problems.length < 3; step++) {
        const pick = run.rng.below(12);
        let what;
        if (pick <= 2) {
          const lines = 1 + run.rng.below(30);
          const { call } = await run.feed({ do: 'call', tool: 'shell', parameters: { command: run.rng.chance(30) ? `cd src\n${run.words(3)}` : run.words(3) } });
          if (run.rng.chance(50)) await check(`step ${step} a call runs`);
          await run.feed({ do: 'result', call, tool: 'shell', output: Array.from({ length: lines }, () => run.some(2, 6)).join('\n') });
          what = `a call with ${lines} lines`;
        } else if (pick === 3) {
          await run.feed({ do: 'text', text: `${run.some(4, 20)}${run.rng.chance(30) ? '\n\n' : ' '}` });
          what = 'text';
        } else if (pick === 4) {
          await run.feed({ do: 'think', text: `${run.some(2, 6)} ` });
          what = 'thinking';
        } else if (pick === 5) {
          const id = `r${++workers}`;
          live.push(id);
          await run.feed({ do: 'worker', id, text: `Task ${run.words(4)}` });
          what = `${id} starts`;
        } else if (pick <= 7 && live.length) {
          const id = live[run.rng.below(live.length)];
          await run.feed({ do: 'text', worker: id, text: `${run.some(4, 12)} ` });
          if (run.rng.chance(50)) {
            const { call } = await run.feed({ do: 'call', worker: id, tool: 'shell', parameters: { command: run.words(4) } });
            await run.feed({ do: 'result', worker: id, call, tool: 'shell', output: run.some(2, 8) });
          }
          what = `${id} works`;
        } else if (pick === 8 && live.length) {
          const id = live.splice(run.rng.below(live.length), 1)[0];
          await run.feed({ do: 'worker', id, change: 'finished', text: run.words(6) });
          what = `${id} ends`;
        } else if (pick <= 10) {
          // The keyboard, with a line in the same frame now and then.
          keyboard = !keyboard;
          if (keyboard) await run.focusBox();
          await run.metrics(393, keyboard ? 659 - 300 : 659);
          if (run.rng.chance(50)) await run.feed({ do: 'text', text: `${run.some(3, 6)} ` });
          if (!keyboard) await run.evaluate('document.activeElement && document.activeElement.blur()');
          what = keyboard ? 'the keyboard comes' : 'the keyboard goes';
        } else {
          await run.pickView(view === 'quiet' ? 'full' : 'quiet');
          if (run.rng.chance(50)) await run.feed({ do: 'text', text: `${run.some(3, 6)} ` });
          await run.pickView(view);
          what = 'the views and back';
        }
        if (what) await check(`step ${step} ${what}`);
      }
      return problems.length ? problems.join('; ') : null;
    }, view);
    await play(ratio, 'touch: a cancelled touch and a lost release end the hold', async (run) => {
      await run.fill();
      const box = await run.evaluate(`(() => { const r = document.getElementById('log').getBoundingClientRect(); return [r.left + 100, r.top + 100]; })()`);
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: box[0], y: box[1] }] }, run.session));
      await run.settle(null);
      if ((await run.evaluate(`document.getElementById('log').dataset.held`)) !== 'true') return 'a finger down doesn\'t hold';
      await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] }, run.session));
      await run.settle(null);
      if ((await run.evaluate(`document.getElementById('log').dataset.held`)) !== 'false') return 'a cancelled touch holds';
      await run.during(() => run.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box[0], y: box[1], button: 'left', clickCount: 1 }, run.session));
      await run.settle(null);
      await run.evaluate(`window.dispatchEvent(new FocusEvent('blur'))`);
      await run.settle(null);
      return (await run.evaluate(`document.getElementById('log').dataset.held`)) === 'false' ? null : 'a lost release holds';
    });
    // The space between the rows is the shared table's in each view, folds
    // closed and open, the header's and the composer's included.
    for (const view of VIEWS) {
      await play(ratio, `every gap is the table's step (${view})`, async (run) => {
        await spacedSession(run);
        const problems = [];
        const check = async (when) => {
          for (const off of await run.evaluate(SPACING)) problems.push(`${when}: ${off}`);
        };
        await check('closed');
        await run.evaluate(OPEN_FOLDS);
        await run.settle(null);
        await check('open');
        // (Quiet's rows of several calls open to a rail of their lines.)
        await run.evaluate(OPEN_MEMBERS);
        await run.settle(null);
        // (A line open on a rail with a line shown after it, so the gap
        // under an open line is measured.)
        const opened = await run.evaluate(`[...document.querySelectorAll('#rows .quiet-calls > :is(.quiet-member.open, .row.thinking.open)')].filter((el) => { const next = el.nextElementSibling; return next && next.getBoundingClientRect().height > 0; }).length`);
        if (view === 'quiet' && !opened) problems.push('no line on a rail opened with one after it');
        await check('its lines open');
        return problems.length ? problems.slice(0, 6).join('; ') : null;
      }, view);
    }
    // A framed block holds what it says alike above and below.
    await play(ratio, 'every framed block holds its content alike top and bottom', async (run) => {
      await spacedSession(run);
      const problems = [];
      await run.evaluate(OPEN_FOLDS);
      await run.settle(null);
      problems.push(...(await run.evaluate(FRAMES)).map((off) => `main: ${off}`));
      // Each worker's view, with its report.
      for (const worker of ['r1', 'r2']) {
        const card = await run.evaluate(`(() => {
          const card = [...document.querySelectorAll('#rows .wcard')].find((card) => card.textContent.includes('${worker}'));
          if (!card) return null;
          card.scrollIntoView({ block: 'center' });
          const r = card.getBoundingClientRect();
          return { x: r.left + 20, y: r.top + r.height / 2 };
        })()`);
        if (!card) return `no card of ${worker}`;
        await run.settle(null);
        await run.click(card.x, card.y);
        await run.settle(null);
        if (!(await run.evaluate(`!!document.querySelector('#rows .row.report')`))) return `no report in ${worker}'s view`;
        problems.push(...(await run.evaluate(FRAMES)).map((off) => `${worker}'s view: ${off}`));
        await run.key('Escape', 'Escape');
        await run.settle(null);
      }
      return problems.length ? problems.slice(0, 6).join('; ') : null;
    }, 'full');
  }
  // A code span that closes while a reply streams draws its words in the
  // code font, on the baselines they stood on. On a phone, following, with
  // the span's first line full, its last words keep a line of their own,
  // which doesn't move.
  await play(3, 'a code span that closes on a wrapped line moves none of its words', async (run) => {
    await run.metrics(390, 844);
    await run.fill();
    await run.feed({ do: 'user', text: `Then ${run.words(4)}` });
    await run.feed({ do: 'text', text: 'w901 w902 w903 w904 w905 w906 `w907 w908 w909' });
    await run.settle(null);
    const open = await run.look();
    if (!follows(open)) return `not following (${open.choice})`;
    await run.feed({ do: 'text', text: '`' });
    await run.settle('reply streams');
    const closed = await run.look();
    const id = [...open.ids.keys()].find((key) => key.endsWith('|w:w908'));
    const was = open.ids.get(id);
    const now = closed.ids.get(id);
    if (!was || !now || was.text !== now.text) return `the span's last words didn't keep a line of their own ("${was?.text}" → "${now?.text}")`;
    if (!(await run.evaluate(`[...document.querySelectorAll('#rows code')].some((code) => code.textContent.includes('w908'))`))) return 'the span didn\'t close';
    const moved = shift(was, now);
    if (moved !== 0) return `"${now.text}" moved ${moved}`;
    if (run.meter.shifted() !== 0) return `${run.meter.shifted()} frames moved a line`;
    // A device pixel's move of the span or of plain text above it counts,
    // in the case's own tallies.
    for (const [what, words, select] of [['code', 'w908', '#rows code'], ['plain text', 'w901', '#rows p']]) {
      const before = await run.look();
      const shifted = run.meter.shifted();
      await run.evaluate(`(() => {
        const element = [...document.querySelectorAll('${select}')].find((each) => each.textContent.includes('${words}'));
        element.style.position = 'relative';
        element.style.top = \`\${1 / devicePixelRatio}px\`;
      })()`);
      await run.settle('a line moves a device pixel');
      const after = await run.look();
      const key = [...before.ids.keys()].find((key) => key.endsWith(`|w:${words}`));
      const by = key && after.ids.get(key) ? shift(before.ids.get(key), after.ids.get(key)) : null;
      if (by !== 1 || run.meter.shifted() !== shifted + 1) return `the ${what} moved a device pixel and the meter measured ${by} in ${run.meter.shifted() - shifted} frames`;
    }
    // So does a span that closes in the frame its row moves a device pixel.
    await run.feed({ do: 'text', text: '\n\nw911 w912 w913 w914 w915 w916 `w917 w918 w919' });
    await run.settle(null);
    const unclosed = await run.look();
    const shifted = run.meter.shifted();
    const events = await run.events();
    await run.agent.ask({ do: 'text', text: '`' });
    await run.delivered(events);
    await run.evaluate(`(() => {
      const row = [...document.querySelectorAll('#rows > *')].find((row) => row.textContent.includes('w918'));
      row.style.position = 'relative';
      row.style.top = \`\${1 / devicePixelRatio}px\`;
    })()`);
    await run.settle('a line moves a device pixel');
    const both = await run.look();
    const key = [...unclosed.ids.keys()].find((key) => key.endsWith('|w:w918'));
    const [from, to] = [unclosed.ids.get(key), both.ids.get(key)];
    if (!from || !to || from.font === to.font) return `the second span's last words didn't keep a line of their own in another font ("${from?.text}" → "${to?.text}")`;
    const by = shift(from, to);
    return by === 1 && run.meter.shifted() === shifted + 1 ? null : `a span closed as its row moved a device pixel, and the meter measured ${by} in ${run.meter.shifted() - shifted} frames`;
  });
  // Every shimmering label, the header's state and the live line, with
  // "Working…" and with a long call's words cut to fit (Messages), draws its
  // words once, and its band is on them. The box the band sweeps starts and
  // ends where its words show, and its ink with the band halfway across
  // stands where its ink at rest does, within half a device pixel, at a
  // phone's width and a desktop's.
  for (const [width, ratios] of [[390, [2, 3]], [1000, [1, 1.5, 2]]]) {
    for (const ratio of ratios) {
      for (const view of ['quiet', 'messages']) {
        await play(ratio, `${width < 720 ? 'touch: ' : ''}a shimmering label's band is on its words at ${width} px (${view})`, async (run) => {
          await run.metrics(width, width < 720 ? 844 : 700);
          await run.feed({ do: 'user', text: `Please ${run.words(4)}` });
          await run.settle(null);
          const problems = [];
          const look = async (state) => {
            // (Until the live line comes, as the page shows it a moment
            // after the step that brings it.)
            for (let at = 0; at < 100 && !(await run.evaluate(`!!document.querySelector('#rows > .working .shimmer-label.shimmer')`)); at++) {
              await run.frame();
              await sleep(20);
            }
            const labels = await run.evaluate(SHIMMERS);
            const where = labels.map((label) => label.where).sort().join(', ');
            if (where !== 'header, live line') problems.push(`${state}: the labels that shimmer are ${where || 'none'}`);
            for (const label of labels) {
              for (const problem of shimmerProblems(label, ratio)) problems.push(`${state}, ${label.where} "${label.text}": ${problem}`);
            }
            for (const problem of await inkProblems(run, ratio)) problems.push(`${state}, ${problem}`);
            return labels;
          };
          await look('Working…');
          if (view === 'messages') {
            await run.feed({ do: 'call', tool: 'shell', parameters: { command: LONG_COMMAND } });
            await run.settle(null);
            const labels = await look('a long command runs');
            const live = labels.find((label) => label.where === 'live line');
            if (live && live.glyphs.right <= live.own.right) problems.push(`a long command runs: the live line "${live.text}" isn't cut`);
          }
          return problems.length ? problems.join('; ') : null;
        }, view);
      }
    }
  }
  // A tap or a click on the Attach button opens the file picker, and one
  // beside it, on the gap or the start of the message box, goes to the box.
  // The picker's input sits on the button unseen and takes no hits, since
  // WebKit lays out the input's own button wider than the circle, over the
  // start of the box.
  for (const [touch, ratio] of [[false, 1], [true, 3]]) {
    await play(ratio, `${touch ? 'touch: ' : ''}only the Attach button opens the file picker`, async (run) => {
      await run.metrics(390, 844);
      await run.settle(null);
      const at = await run.evaluate(`(() => {
        const button = document.querySelector('.compose .attach');
        const field = document.querySelector('.compose .field');
        if (!button || !field) return null;
        const picker = button.querySelector('input[type=file]');
        const b = button.getBoundingClientRect();
        const f = field.getBoundingClientRect();
        let taken = 0;
        for (let y = b.top + 1; y < b.bottom; y += 2) {
          for (let x = 1; x < f.right; x += 2) if (document.elementFromPoint(x, y) === picker) taken++;
        }
        const y = b.top + b.height / 2;
        return {
          button: [b.left + b.width / 2, y],
          beside: [['just past the button', b.right + 0.5], ['the gap', (b.right + f.left) / 2], ['the start of the box', f.left + 12]].map(([where, x]) => [where, x, y]),
          taken,
        };
      })()`);
      if (!at) return 'no Attach button or message box';
      if (at.taken) return `the file input took the hit test at ${at.taken} points of the row`;
      await run.cdp.send('Page.setInterceptFileChooserDialog', { enabled: true }, run.session);
      let opened = 0;
      run.cdp.on(run.session, 'Page.fileChooserOpened', () => { opened++; });
      const press = async (x, y) => {
        if (!touch) return run.click(x, y);
        await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] }, run.session));
        await run.during(() => run.cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] }, run.session));
      };
      const how = touch ? 'tap' : 'click';
      await press(...at.button);
      await run.settle(null);
      if (opened !== 1) return `a ${how} on the button opened the picker ${opened} times`;
      for (const [where, x, y] of at.beside) {
        await run.evaluate('document.activeElement?.blur(); true');
        await press(x, y);
        await run.settle(null);
        if (opened !== 1) return `a ${how} on ${where} opened the picker`;
        if (!await run.evaluate(`document.activeElement === document.querySelector('.compose textarea')`)) {
          return `a ${how} on ${where} left the message box without the focus`;
        }
      }
      return null;
    });
  }
  return { failures, count, skipped };
}

// Include every row type. Add messages, a pending note, text, a list, a
// code block, running and completed calls, thinking, a notice, an answered
// question, a worker card and report, and turn endings.
async function spacedSession(run) {
  const call = async (tool, parameters, output, worker) => {
    const who = worker ? { worker } : {};
    const { call: id } = await run.feed({ do: 'call', tool, parameters, ...who });
    if (output !== undefined) await run.feed({ do: 'result', call: id, tool, output, ...who });
  };
  const lines = (n) => Array.from({ length: n }, (_, at) => `${String(at + 1).padStart(4)} | ${run.words(4)}`).join('\n');
  await run.feed({ do: 'user', text: `Please ${run.words(6)}` });
  await run.feed({ do: 'text', text: run.some(8, 6) });
  await call('shell', { command: `git status ${run.words(1)}` }, 'exit code 0, 0.1 s\n M Cargo.toml');
  await call('read_file', { path: '/home/ada/proj/src/main.rs' }, lines(12));
  // (Quiet merges the two reads into a row whose rail has a line for each.)
  await call('read_file', { path: '/home/ada/proj/src/lib.rs' }, lines(6));
  await run.feed({ do: 'think', text: run.some(10, 6) });
  await call('shell', { command: `cargo check ${run.words(1)}` }, 'exit code 0, 0.2 s\n');
  await run.feed({ do: 'notice', text: run.some(5, 4) });
  await run.feed({ do: 'text', text: `${run.some(6, 4)}\n\n- ${run.words(5)}\n- ${run.words(4)}` });
  await run.feed({ do: 'worker', id: 'r1', text: `Task ${run.words(4)}` });
  await run.feed({ do: 'text', text: run.some(6, 4), worker: 'r1' });
  await call('shell', { command: `cargo test ${run.words(1)}` }, 'exit code 0, 0.3 s\nok', 'r1');
  // (Its report ends with a code block, and r2's with a quote, drawn edges.)
  await run.feed({ do: 'worker', id: 'r1', change: 'finished', text: `${run.some(8, 4)}\n\n- ${run.words(5)}\n- ${run.words(4)}\n\n\`\`\`sh\ncargo test\n\`\`\`` });
  await run.feed({ do: 'worker', id: 'r2', text: `Task ${run.words(4)}` });
  await run.feed({ do: 'worker', id: 'r2', change: 'finished', text: `${run.some(8, 4)}\n\n> ${run.words(6)}` });
  // (r3 runs on with no calls yet, so its card has no last line.)
  await run.feed({ do: 'worker', id: 'r3', text: `Task ${run.words(4)}` });
  await run.feed({ do: 'ask', id: 'q1', text: `${run.some(4, 4)}?` });
  await run.feed({ do: 'answered', id: 'q1', text: run.words(3) });
  await run.feed({ do: 'text', text: `${run.some(6, 4)}\n\n\`\`\`rust\nfn main() {\n    println!("{}", 1);\n}\n\`\`\`` });
  await run.feed({ do: 'end' });
  await run.feed({ do: 'user', text: `And ${run.words(5)}` });
  await run.feed({ do: 'text', text: run.some(6, 4) });
  await call('shell', { command: `cargo build ${run.words(1)}` });
  await run.feed({ do: 'note', text: `Also ${run.words(4)}`, seq: 1 });
  await run.evaluate('__meter.tick(2600)');
  await run.settle(null);
}

// Opens every fold the transcript shows, from the last up, so an open row's
// neighbours are measured too.
const OPEN_FOLDS = `(() => {
  const folds = [...document.querySelectorAll('#rows > .row > details:not([open]) > summary, #rows > .row.count > button[aria-expanded="false"], #rows > .row.thinking:not(.open) > .thought')];
  for (const fold of folds.reverse()) fold.click();
})()`;

// Opens the first line on each open row's rail, a call's or a thought's,
// which a line follows. (One a rail, as a line opened may draw its rail
// again.)
const OPEN_MEMBERS = `(() => {
  for (const rail of [...document.querySelectorAll('#rows .quiet-calls')].reverse()) {
    const first = rail.querySelector(':scope > .quiet-member:not(.open) > .member-line, :scope > .row.thinking:not(.open) > .thought');
    if (first) first.click();
  }
})()`;

// Each gap against the table (TABLE), in CSS px between the rows' boxes, the
// header's and the composer's included. A list of what's off, empty when
// every gap is the table's.
const SPACING = `(() => {
  const { PX, step, kindOf: kind, leadOf: lead, endOf } = ${TABLE};
  const rows = [...document.querySelectorAll('#rows > .row')].filter((row) => row.getBoundingClientRect().height > 0);
  const column = document.getElementById('rows').getBoundingClientRect();
  const off = [];
  const say = (row) => kind(row) + ' "' + row.textContent.trim().replace(/\\s+/g, ' ').slice(0, 24) + '"';
  const test = (what, want, got) => { if (Math.abs(want - got) > 0.5) off.push(what + ' wants ' + want + ', got ' + Math.round(got * 10) / 10); };
  if (!rows.length) return off;
  const first = rows[0];
  const shut = (k) => (k === 'Open' || k === 'Held' ? 'Work' : k);
  test('the header above ' + say(first), PX[step(shut(kind(first)), shut(kind(first)))] + lead(first), first.getBoundingClientRect().top - column.top);
  for (let at = 1; at < rows.length; at++) {
    const a = rows[at - 1];
    const b = rows[at];
    test(say(a) + ' above ' + say(b), PX[step(kind(a), kind(b))], b.getBoundingClientRect().top - a.getBoundingClientRect().bottom);
  }
  const last = rows[rows.length - 1];
  test(say(last) + ' above the composer', endOf(last), column.bottom - last.getBoundingClientRect().bottom);
  // The lines on an open Quiet row's rail, spaced as rows, which the rail
  // starts with.
  const member = (el) => (el.matches('.quiet-member.open, .row.thinking.open') ? 'Open' : el.classList.contains('row') ? kind(el) : 'Work');
  for (const rail of document.querySelectorAll('#rows .quiet-calls')) {
    const members = [...rail.children].filter((el) => el.getBoundingClientRect().height > 0);
    if (!members.length) continue;
    test('the rail above ' + say(members[0]), 0, members[0].getBoundingClientRect().top - rail.getBoundingClientRect().top);
    for (let at = 1; at < members.length; at++) {
      const a = members[at - 1];
      const b = members[at];
      test('on a rail, ' + say(a) + ' above ' + say(b), PX[step(member(a), member(b))], b.getBoundingClientRect().top - a.getBoundingClientRect().bottom);
    }
  }
  return off;
})()`;

// Each framed block's inner space above and below what it holds, to the
// ink, a line of text by its em box and anything drawn by its box, with what
// lies over its corner left out. A list of the blocks that hold it unevenly,
// by more than a pixel (two for code, whose monospaced glyph box sits about
// 0.85 px off its line's middle), and of a bubble or a card that holds it
// other than 12 px from its frame.
const FRAMES = `(() => {
  const KINDS = [['bubble', '.row.user .bubble'], ['report', '.row.report'], ['worker card', '.wcard'], ['question record', '.record-box'], ['code block', '.md pre'], ['output', '.row.output pre']];
  const shows = (el, frame) => {
    for (let e = el; e && e !== frame.parentElement; e = e.parentElement) {
      const s = getComputedStyle(e);
      if (s.display === 'none' || s.visibility === 'hidden' || Number(s.opacity) === 0) return false;
      if (e !== frame && s.position === 'absolute') return false;
      const up = e.parentElement;
      if (up && up.tagName === 'DETAILS' && !up.open && e.tagName !== 'SUMMARY') return false;
    }
    return true;
  };
  const drawn = (s) => (s.backgroundColor && !/rgba\\(.*,\\s*0\\)$/.test(s.backgroundColor) && s.backgroundColor !== 'transparent') || ['Top', 'Bottom', 'Left', 'Right'].some((side) => parseFloat(s['border' + side + 'Width']) > 0);
  const off = [];
  for (const [name, selector] of KINDS) {
    for (const frame of document.querySelectorAll('#rows ' + selector)) {
      const box = frame.getBoundingClientRect();
      if (box.height <= 0) continue;
      const fs = getComputedStyle(frame);
      const inner = { top: box.top + parseFloat(fs.borderTopWidth), bottom: box.bottom - parseFloat(fs.borderBottomWidth) };
      let top = Infinity;
      let bottom = -Infinity;
      const walker = document.createTreeWalker(frame, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
      walker.nextNode();
      for (let node = walker.currentNode; node; node = walker.nextNode()) {
        if (node.nodeType === Node.TEXT_NODE) {
          if (!node.textContent.trim() || !shows(node.parentElement, frame)) continue;
          const size = parseFloat(getComputedStyle(node.parentElement).fontSize);
          const range = document.createRange();
          range.selectNodeContents(node);
          for (const r of range.getClientRects()) {
            const mid = (r.top + r.bottom) / 2;
            if (r.width <= 0.01 || mid < inner.top || mid > inner.bottom) continue;
            top = Math.min(top, mid - size / 2);
            bottom = Math.max(bottom, mid + size / 2);
          }
        } else if (node !== frame && shows(node, frame)) {
          const r = node.getBoundingClientRect();
          if (r.height > 0 && (['svg', 'img'].includes(node.tagName.toLowerCase()) || drawn(getComputedStyle(node)))) {
            top = Math.min(top, Math.max(r.top, inner.top));
            bottom = Math.max(bottom, Math.min(r.bottom, inner.bottom));
          }
        }
      }
      if (top === Infinity) continue;
      const above = top - inner.top;
      const below = inner.bottom - bottom;
      const code = name === 'code block' || name === 'output';
      const said = name + ' "' + frame.textContent.trim().slice(0, 20) + '" holds it ' + Math.round(above * 10) / 10 + ' above and ' + Math.round(below * 10) / 10 + ' below';
      if (Math.abs(above - below) > (code ? 2 : 1)) off.push(said);
      // (A bubble and the cards hold it 12 px from their frame.)
      else if (!code && (Math.abs(above - 12) > 1 || Math.abs(below - 12) > 1)) off.push(said + ', not 12');
    }
  }
  return off;
})()`;

// ----- the runs -----

async function main() {
  const control = arg('control');
  const chromium = arg('chromium');
  if (!control || !chromium) {
    console.error('usage: meter.mjs --control HOST:PORT --chromium PATH');
    process.exit(2);
  }
  const meter = new Meter();
  const sizes = FULL ? SIZES : SIZES.slice(0, 5);
  const turns = FULL ? 4 : 2;
  const plays = [];
  for (const [at, size] of sizes.entries()) {
    for (const [index, view] of VIEWS.entries()) {
      for (const scrolled of [false, true]) {
        const key = `${at}:${view}:${scrolled ? 'up' : 'following'}`;
        if ((ONLY && ONLY !== key) || CASES_ONLY) continue;
        plays.push({ size, view, scrolled, seed: 1 + at * 20 + index * 4 + (scrolled ? 1 : 0) });
      }
    }
  }
  const failures = [];
  const started = Date.now();
  const parallel = Number(process.env.SHIFT_METER_TABS ?? 3);
  let next = 0;
  // (Each plays in a browser of its own, as frames drawn on demand don't
  // share one well.)
  async function worker() {
    const agent = new Agent(control);
    const browser = await launch(chromium);
    while (next < plays.length) {
      const play = plays[next++];
      const run = new Run({ cdp: browser.cdp, agent, meter, ...play });
      try {
        await run.open();
        for (let turn = 0; turn < turns; turn++) await run.turn(turn);
      } catch (error) {
        failures.push(`${play.size.name} ${play.view} ${play.scrolled ? 'scrolled up' : 'following'}: ${error.stack ?? error}`);
      }
      for (const failure of run.failures) failures.push(`${play.size.name} ${play.view}: ${failure}`);
      await run.close();
      if (VERBOSE) console.log(`played ${play.size.name} ${play.view} ${play.scrolled ? 'scrolled up' : 'following'} (${Math.round((Date.now() - started) / 1000)} s)`);
    }
    agent.close();
    await browser.close();
  }
  await Promise.all(Array.from({ length: Math.min(parallel, plays.length) }, worker));
  // The pixel cases, in a browser of their own.
  let caseCount = 0;
  if (process.env.SHIFT_METER_CASES !== '0' && !ONLY) {
    const agent = new Agent(control);
    const browser = await launch(chromium);
    const { failures: missed, count, skipped } = await pixelCases(browser.cdp, agent);
    caseCount = count;
    for (const skip of skipped) console.log(`pixel case skipped: ${skip}`);
    for (const failure of missed) failures.push(`pixel case ${failure}`);
    agent.close();
    await browser.close();
  }
  const tables = `${meter.frames()} frames, ${meter.shifted()} moved a line, ${meter.tripsFailed()} round trips left a line elsewhere. Each cell is frames · frames that moved a line · the most device pixels / all device pixels.\n\n${meter.table()}\n${meter.sizeTable()}\n${meter.causeTable()}\nThe moves the meter allows. Each cell is frames · the most device pixels / all device pixels.\n\n${meter.allowedTable()}\nPanels, the message box and the window, opened and closed with nothing between. Each cell is round trips · those that left a line elsewhere · the most device pixels.\n\n${meter.tripTable()}\nExtra blank below the end while following, by step. Each cell is frames · the most device pixels / all device pixels.\n\n${meter.blankTable()}`;
  if (OUT) writeFileSync(OUT, `${tables}\n## The largest move of each cause, step and view\n\n${meter.exampleText()}`);
  console.log(tables);
  if (caseCount) console.log(`${caseCount} pixel cases, ${failures.filter((failure) => failure.startsWith('pixel case')).length} failed.`);
  const unworked = [...meter.worked].filter(([, times]) => times === 0).map(([what]) => what);
  console.log(`Controls worked: ${[...meter.worked].map(([what, times]) => `${what} ${times}`).join(', ')}.`);
  if (!CASES_ONLY && !ONLY) for (const what of unworked) failures.push(`no session worked the control: ${what}`);
  for (const failure of failures) console.error(failure);
  const ok = failures.length === 0 && (CASES_ONLY || meter.frames() > 500) && meter.shifted() === 0 && meter.tripsFailed() === 0;
  if (!ok && !OUT) console.error(meter.exampleText());
  process.exit(ok ? 0 : 1);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});

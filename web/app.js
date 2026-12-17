/*
 * tuxthing — DOM rendering + WebSocket client.
 * ES2018 only (Chromium 69): no ?. / ?? / class fields / globalThis / modules.
 * All behaviour lives in controls.js; this file only wires DOM + socket to it.
 */
(function () {
  'use strict';

  var CTP = window.CTP;
  var OFFSET_KEY = 'ctp.timeOffset';
  var TZ_KEY = 'ctp.tzOffsetMinutes'; // also read by device/loader/index.html
  var HELP_KEY = 'ctp.helpHidden';
  var TICK_MS = 100;
  var LY_CENTER_Y = 185;              // half of #ly-viewport height
  var PAGE_W = 800;
  var SLIDE_MS = 320;
  var SLIDE_EASE = 'cubic-bezier(0.215, 0.61, 0.355, 1)'; // ease-out
  var SPARK_W = 336;
  var SPARK_H = 54;

  var isDevice = /(?:^|[?&])device=1(?:&|$)/.test(location.search);

  function $(id) { return document.getElementById(id); }

  function lsGet(k) {
    try { return window.localStorage.getItem(k); } catch (e) { return null; }
  }
  function lsSet(k, v) {
    try { window.localStorage.setItem(k, v); } catch (e) { /* ignore */ }
  }

  var storedOffset = parseFloat(lsGet(OFFSET_KEY));
  var storedTz = parseFloat(lsGet(TZ_KEY));
  var resume = null;
  if (isDevice) {
    try {
      var saved = sessionStorage.getItem('ctp.recovery');
      sessionStorage.removeItem('ctp.recovery');
      resume = JSON.parse(saved);
    } catch (e) { /* storage unavailable */ }
  }
  var ctl = CTP.createControls({
    device: isDevice,
    resume: resume,
    timeOffset: isFinite(storedOffset) ? storedOffset : 0,
    tzOffsetMinutes: isFinite(storedTz) ? storedTz : undefined,
    now: Date.now()
  });

  document.body.className = isDevice ? 'device' : 'preview';

  // ------------------------------------------------------------------ DOM refs

  var el = {
    stage: $('stage'), np: $('np'), track: $('track'),
    pages: { nowplaying: $('pg-nowplaying'), lyrics: $('pg-lyrics'), stats: $('pg-stats') },
    bg: $('bg'), bgImg: $('bg-img'),
    art: $('art'), artImg: $('art-img'), artIcon: $('art-icon'), artName: $('art-name'),
    title: $('title'), artist: $('artist'), album: $('album'),
    bar: $('bar'), barFill: $('bar-fill'), elapsed: $('elapsed'), total: $('total'),
    playerName: $('player-name'),
    smallClock: $('small-clock'), bigTime: $('big-time'), bigDate: $('big-date'),
    vol: $('vol'), volFill: $('vol-fill'), volPct: $('vol-pct'),
    volSrc: $('vol-src'), volApp: $('vol-app'), volName: $('vol-name'),
    toast: $('toast'), toastText: $('toast-text'),
    dots: $('dots').getElementsByTagName('span'),
    lyView: $('lyrics-view'), lyArt: $('ly-art'), lyArtImg: $('ly-art-img'),
    lyTitle: $('ly-title'), lyArtist: $('ly-artist'), lyLines: $('ly-lines'), lyStatus: $('ly-status'),
    lyViewport: $('ly-viewport'),
    sCpu: $('s-cpu'), sCpuSub: $('s-cpu-sub'), spCpu: $('sp-cpu'),
    sTemp: $('s-temp'), sTempSub: $('s-temp-sub'), spTemp: $('sp-temp'),
    sGpu: $('s-gpu'), sGpuSub: $('s-gpu-sub'), spGpu: $('sp-gpu'), cardGpu: $('card-gpu'),
    sRam: $('s-ram'), sRamSub: $('s-ram-sub'), spRam: $('sp-ram'),
    help: $('help'), helpToggle: $('help-toggle'), previewNav: $('preview-nav')
  };

  // Last-written values, so we only touch the DOM when something changed.
  var last = {};
  function setText(key, node, val) {
    if (last[key] === val) return;
    last[key] = val;
    node.textContent = val;
  }
  function setClass(key, node, val) {
    if (last[key] === val) return;
    last[key] = val;
    node.className = val;
  }
  function setAttr(key, node, name, val) {
    if (last[key] === val) return;
    last[key] = val;
    node.setAttribute(name, val);
  }
  function setScale(key, node, frac) {
    var v = Math.round(frac * 1000) / 1000;
    if (last[key] === v) return;
    last[key] = v;
    node.style.transform = 'scaleX(' + v + ')';
  }

  // ------------------------------------------------------------------ art

  var failed = {}; // url -> true once it errored

  function srcOf(img) { return img.getAttribute('src'); }
  function setSrc(img, url) {
    if (url) {
      if (srcOf(img) !== url) img.setAttribute('src', url);
    } else if (img.hasAttribute('src')) {
      img.removeAttribute('src');
    }
  }

  function onImgError(ev) {
    var url = srcOf(ev.target);
    if (url) failed[url] = true;
    last.artKey = null; // force re-evaluation
    last.volSrc = null;
    last.lyArtKey = null;
    renderNow();
  }
  el.artImg.addEventListener('error', onImgError);
  el.artIcon.addEventListener('error', onImgError);
  el.lyArtImg.addEventListener('error', onImgError);
  el.volApp.addEventListener('error', onImgError);

  /** Volume popup source row: player icon (or a generic app glyph) + name, or speaker + "System". */
  function renderVolSource(v) {
    var icon = v.target === 'player' ? goodUrl(v.iconUrl) : null;
    var key = v.target + '|' + icon + '|' + v.name;
    if (last.volSrc === key) return;
    last.volSrc = key;
    setSrc(el.volApp, icon);
    el.volSrc.className = icon ? 'img' : (v.target === 'player' ? 'glyph app' : 'glyph sys');
    el.volName.textContent = v.name;
  }

  function goodUrl(u) { return u && !failed[u] ? u : null; }

  function renderArt(p) {
    var art = p ? goodUrl(p.artUrl) : null;
    var icon = !art && p ? goodUrl(p.iconUrl) : null;
    var name = p ? (p.name || '') : '';
    var key = art + '|' + icon + '|' + name;
    if (last.artKey === key) return;
    last.artKey = key;

    if (art) {
      setSrc(el.artImg, art);
      setSrc(el.bgImg, art);
      el.art.className = 'has-art';
      el.bg.className = 'has-art';
    } else {
      setSrc(el.artImg, null);
      setSrc(el.bgImg, null);
      el.bg.className = '';
      if (icon) {
        setSrc(el.artIcon, icon);
        el.art.className = 'fb-icon';
      } else {
        setSrc(el.artIcon, null);
        el.artName.textContent = name;
        el.art.className = 'fb-name';
      }
    }
  }

  // ------------------------------------------------------------------ views

  function renderBigTime(t) {
    if (last.bigTime === t) return;
    last.bigTime = t;
    var i = t.lastIndexOf(' ');
    el.bigTime.textContent = i > 0 ? t.slice(0, i) : t;
    if (i > 0) {
      var s = document.createElement('span');
      s.className = 'ampm';
      s.textContent = t.slice(i + 1);
      el.bigTime.appendChild(s);
    }
  }

  function renderNowPlaying(m) {
    var p = m.player;
    setText('title', el.title, p.title || p.name || '');
    setText('artist', el.artist, p.artist);
    setText('album', el.album, p.album);
    setText('playerName', el.playerName, p.name);
    setClass('np', el.np, 'view st-' + String(p.status).toLowerCase());
    setScale('bar', el.barFill, m.progress);
    setText('elapsed', el.elapsed, m.elapsedText);
    setText('total', el.total, m.totalText);
  }

  // ---- lyrics
  //
  // The whole list is built once per track. Line centres are measured once (after
  // build, on resize / font load) and cached, so a line change only sets one
  // translate3d on #ly-lines plus classes on the ≤10 lines whose emphasis changes.
  // Emphasis is CSS scale + opacity only (same font everywhere → no reflow).

  var ly = { lines: null, key: null, nodes: [], idx: -2, sel: null, centers: null, dirty: true, colCls: null, y: null };

  function lineClass(d) {
    if (d === 0) return 'ly-line cur';
    var a = d < 0 ? -d : d;
    if (a === 1) return 'ly-line n1';
    if (a === 2) return 'ly-line n2';
    return 'ly-line';
  }

  /**
   * Measure the stable layout once (scale() never changes it) and hand it to controls,
   * which uses it for centring, scroll clamping and tap hit-testing.
   */
  function measureLyrics() {
    if (!ly.nodes.length || el.lyLines.offsetHeight === 0) return false; // not displayed
    var tops = [];
    var heights = [];
    var c = [];
    for (var i = 0; i < ly.nodes.length; i++) {
      var n = ly.nodes[i];
      tops.push(n.offsetTop);
      heights.push(n.offsetHeight);
      c.push(n.offsetTop + n.offsetHeight / 2);
    }
    ly.centers = c;
    ly.dirty = false;
    var vp = el.lyViewport; // page sits at x=0 when settled → these are stage coordinates
    ctl.setLyricsGeometry(ly.key, {
      centerY: LY_CENTER_Y, top: vp.offsetTop, left: vp.offsetLeft,
      width: vp.offsetWidth, height: vp.offsetHeight, tops: tops, heights: heights
    });
    return true;
  }

  function markLyricsDirty() {
    ly.dirty = true;
    renderNow();
  }
  window.addEventListener('resize', markLyricsDirty);
  if (document.fonts) {
    if (document.fonts.ready) document.fonts.ready.then(markLyricsDirty);
    if (document.fonts.addEventListener) document.fonts.addEventListener('loadingdone', markLyricsDirty);
  }

  function wantedLineClass(k, idx, sel) {
    var c = idx < 0 ? 0 : idx;
    var d = k - c;
    var cls = d >= -2 && d <= 2 ? (idx < 0 ? lineClass(d + (d >= 0 ? 1 : 0)) : lineClass(d)) : 'ly-line';
    return k === sel ? cls + ' sel' : cls;
  }

  /** Touch only the lines whose emphasis/selection can have changed (≤ 12). */
  function applyLyricClasses(oldIdx, oldSel, idx, sel) {
    var todo = [];
    var k;
    function around(i) { var c = i < 0 ? 0 : i; for (k = c - 2; k <= c + 2; k++) todo.push(k); }
    if (oldIdx !== -2) around(oldIdx);
    around(idx);
    if (oldSel !== null) todo.push(oldSel);
    if (sel !== null) todo.push(sel);
    for (var j = 0; j < todo.length; j++) {
      var n = ly.nodes[todo[j]];
      if (!n) continue;
      var want = wantedLineClass(todo[j], idx, sel);
      if (n.className !== want) n.className = want;
    }
  }

  function setColumnY(y) {
    var v = Math.round(y * 10) / 10;
    if (ly.y === v) return;
    ly.y = v;
    el.lyLines.style.transform = 'translate3d(0,' + v + 'px,0)';
  }

  // Momentum runs on rAF only while moving; each frame sets one transform (no layout reads).
  var momentumRaf = false;
  function momentumFrame() {
    var r = ctl.scrollFrame(Date.now());
    if (r.y !== null && pg.shown === 'lyrics' && !pg.anim && !pg.dragging) setColumnY(r.y);
    if (r.mode === 'momentum') {
      window.requestAnimationFrame(momentumFrame);
    } else {
      momentumRaf = false;
      renderNow();
    }
  }
  function startMomentum() {
    if (momentumRaf) return;
    momentumRaf = true;
    window.requestAnimationFrame(momentumFrame);
  }

  /** fresh = the page just became visible: position without animating. */
  function renderLyrics(m, fresh) {
    var L = m.lyrics;
    var p = m.player;
    setText('lyTitle', el.lyTitle, p ? (p.title || p.name || '') : '');
    setText('lyArtist', el.lyArtist, p ? p.artist : '');
    var art = p ? (goodUrl(p.artUrl) || goodUrl(p.iconUrl)) : null;
    if (last.lyArtKey !== art) {
      last.lyArtKey = art;
      setSrc(el.lyArtImg, art);
      el.lyArt.className = art ? 'has-img' : '';
    }

    if (L.status !== 'ok') {
      setClass('lyView', el.lyView, 'view st-msg');
      setText('lyStatus', el.lyStatus, L.text);
      return;
    }
    setClass('lyView', el.lyView, 'view st-ok');

    var instant = !!fresh;
    if (ly.lines !== L.lines) {
      // new track: build once, reset instantly (no glide from the previous song)
      ly.lines = L.lines;
      ly.key = L.key;
      ly.nodes = [];
      var frag = document.createDocumentFragment();
      for (var i = 0; i < L.lines.length; i++) {
        var d = document.createElement('div');
        d.className = 'ly-line';
        d.textContent = L.lines[i].text || '♪';
        frag.appendChild(d);
        ly.nodes.push(d);
      }
      el.lyLines.textContent = '';
      el.lyLines.appendChild(frag);
      ly.idx = -2;
      ly.sel = null;
      ly.dirty = true;
      instant = true;
    }
    if (!ly.nodes.length) return;
    if (ly.dirty) {
      if (!measureLyrics()) return;
      instant = true;
      L = ctl.render(Date.now()).lyrics; // now with the scroll model (geometry known)
    }

    var sc = L.scroll;
    var idx = L.index;
    var sel = sc ? sc.selected : null;
    var mode = sc ? sc.mode : 'follow';
    if (instant || idx !== ly.idx || sel !== ly.sel) {
      applyLyricClasses(ly.idx, ly.sel, idx, sel);
      ly.idx = idx;
      ly.sel = sel;
    }

    // follow: 600 ms glide · drag/momentum: no transition · held: short ease (overscroll snap-back)
    var colCls = mode === 'follow' ? '' : (mode === 'idle' ? 'snap' : 'manual');
    var y = sc ? sc.y : LY_CENTER_Y - ly.centers[idx < 0 ? 0 : idx];
    if (instant) {
      el.lyLines.className = colCls ? colCls + ' instant' : 'instant';
      setColumnY(y);
      void el.lyLines.offsetHeight; // commit the jump with transitions disabled
      el.lyLines.className = colCls;
      ly.colCls = colCls;
    } else {
      if (ly.colCls !== colCls) {
        ly.colCls = colCls;
        el.lyLines.className = colCls;
      }
      setColumnY(y);
    }

    if (mode === 'momentum') startMomentum();
  }

  // ---- stats

  function avg(arr) {
    var s = 0;
    var n = 0;
    for (var i = 0; i < arr.length; i++) if (typeof arr[i] === 'number') { s += arr[i]; n++; }
    return n ? s / n : null;
  }
  function maxOf(arr) {
    var m = null;
    for (var i = 0; i < arr.length; i++) if (typeof arr[i] === 'number' && (m === null || arr[i] > m)) m = arr[i];
    return m;
  }

  function renderStats(m) {
    var S = m.stats;
    if (last.statsVersion === S.version) return; // redraw only on a new sample (≈1 Hz)
    last.statsVersion = S.version;
    var s = S.sample;
    var h = S.hist;
    var dash = '—';

    setText('sCpu', el.sCpu, s ? CTP.formatPct(s.cpuLoad) : dash);
    var a = avg(h.cpu);
    setText('sCpuSub', el.sCpuSub, a === null ? ' ' : 'avg ' + CTP.formatPct(a) + ' · last ' + h.cpu.length + ' s');
    el.spCpu.setAttribute('points', CTP.sparkPoints(h.cpu, SPARK_W, SPARK_H, 0, 100));

    setText('sTemp', el.sTemp, s ? CTP.formatTemp(s.cpuTemp) : dash);
    var mx = maxOf(h.cpuTemp);
    setText('sTempSub', el.sTempSub, mx === null ? ' ' : 'max ' + CTP.formatTemp(mx));
    el.spTemp.setAttribute('points', CTP.sparkPoints(h.cpuTemp, SPARK_W, SPARK_H));

    var g = s ? s.gpu : null;
    setClass('cardGpu', el.cardGpu, s && !g ? 'card na' : 'card');
    setText('sGpu', el.sGpu, g ? CTP.formatPct(g.load) : dash);
    var gsub = ' ';
    if (g) {
      gsub = CTP.formatTemp(g.temp) + ' · ' + CTP.formatGb(g.vramUsedMb).replace(' GB', '') +
        ' / ' + CTP.formatGb(g.vramTotalMb) + ' VRAM';
    } else if (s) {
      gsub = 'No GPU data';
    }
    setText('sGpuSub', el.sGpuSub, gsub);
    el.spGpu.setAttribute('points', g ? CTP.sparkPoints(h.gpu, SPARK_W, SPARK_H, 0, 100) : '');

    setText('sRam', el.sRam, s ? CTP.formatGb(s.ramUsedMb) : dash);
    var rpct = h.ram.length ? h.ram[h.ram.length - 1] : null;
    setText('sRamSub', el.sRamSub, s ? 'of ' + CTP.formatGb(s.ramTotalMb) + ' · ' + CTP.formatPct(rpct) : ' ');
    el.spRam.setAttribute('points', CTP.sparkPoints(h.ram, SPARK_W, SPARK_H, 0, 100));
  }

  // ------------------------------------------------------------------ pages
  //
  // #track is the only element that slides (translate3d, ~320 ms ease-out). The
  // settled page sits at x=0 inside it; the incoming page is placed once at ±800 on
  // the side it enters from (so wrapping slides the right way). When the slide
  // settles, pages are re-placed and the track reset to 0 in the same frame.

  var pg = { shown: 'nowplaying', incoming: null, incomingDir: 0, x: 0, anim: null, dragging: false };
  var timeScale = 1; // debug: stretch the settle fallback when animations are slowed via CDP

  function placePage(name, x) {
    var e = el.pages[name];
    e.style.transform = 'translate3d(' + x + 'px,0,0)';
    e.classList.add('shown');
  }
  function hidePage(name) {
    el.pages[name].classList.remove('shown');
  }
  function setTrack(x, animate) {
    el.track.style.transition = animate ? 'transform ' + SLIDE_MS + 'ms ' + SLIDE_EASE : 'none';
    el.track.style.transform = 'translate3d(' + x + 'px,0,0)';
    pg.x = x;
  }

  function prepareIncoming(name, dir) {
    if (pg.incoming === name && pg.incomingDir === dir) return;
    if (pg.incoming && pg.incoming !== pg.shown) hidePage(pg.incoming);
    pg.incoming = name;
    pg.incomingDir = dir;
    placePage(name, dir * PAGE_W);
    if (model) renderPage(name, model, true); // one fresh render, then frozen during the slide
  }

  function startSlide(to, dir) {
    prepareIncoming(to, dir);
    setTrack(-dir * PAGE_W, true);
    pg.anim = { to: to, timer: setTimeout(finishSlide, (SLIDE_MS + 120) * timeScale) };
  }

  function startSnapBack() {
    setTrack(0, true);
    pg.anim = { to: null, timer: setTimeout(finishSlide, (SLIDE_MS + 120) * timeScale) };
  }

  function finishSlide() {
    var a = pg.anim;
    if (!a) return;
    pg.anim = null;
    clearTimeout(a.timer);
    if (a.to) {
      hidePage(pg.shown);
      pg.shown = a.to;
      placePage(pg.shown, 0);
    } else if (pg.incoming && pg.incoming !== pg.shown) {
      hidePage(pg.incoming);
    }
    pg.incoming = null;
    pg.incomingDir = 0;
    setTrack(0, false);
    // flush style now so a slide started right after this animates from 0
    void window.getComputedStyle(el.track).transform;
    renderNow();
  }

  el.track.addEventListener('transitionend', function (e) {
    if (e.target === el.track && e.propertyName === 'transform') finishSlide();
  });

  function updatePages(m) {
    if (m.drag) {
      if (pg.anim) finishSlide(); // finger caught a moving page
      var dx = m.drag.dx;
      if (dx !== 0) {
        var dir = dx < 0 ? 1 : -1;
        prepareIncoming(CTP.neighborPage(pg.shown, dir, m.pages), dir); // only enabled pages
      }
      if (pg.x !== dx || !pg.dragging) setTrack(dx, false); // 1:1 with the finger
      pg.dragging = true;
      return;
    }
    var wasDragging = pg.dragging;
    pg.dragging = false;
    if (m.page !== pg.shown) {
      if (pg.anim && pg.anim.to === m.page) return;
      if (pg.anim) finishSlide(); // retargeted mid-slide: settle, then go on
      // m.pageDir: which way the change went (with 2 pages both neighbours are the same page)
      if (m.page !== pg.shown) startSlide(m.page, m.pageDir || CTP.pageDirection(pg.shown, m.page, m.pages) || 1);
    } else if (wasDragging && !pg.anim) {
      if (pg.x !== 0) startSnapBack();
      else if (pg.incoming) { hidePage(pg.incoming); pg.incoming = null; }
    }
  }

  function npShowsClock(m) {
    return !!(m.clockAuto || !m.player);
  }

  function renderPage(name, m, fresh) {
    if (name === 'nowplaying') {
      var clock = npShowsClock(m);
      if (last.npClock !== clock) {
        last.npClock = clock;
        el.pages.nowplaying.classList.toggle('clock', clock);
      }
      if (clock) {
        renderBigTime(m.time);
        setText('bigDate', el.bigDate, m.date);
      } else {
        renderNowPlaying(m);
      }
    } else if (name === 'lyrics') {
      renderLyrics(m, fresh);
    } else if (name === 'stats') {
      if (fresh) last.statsVersion = null;
      renderStats(m);
    }
  }

  // ------------------------------------------------------------------ render

  var model = null;

  var TOAST_CLASS = {
    'mic-muted': 'mic mic-muted', 'mic-live': 'mic mic-live', error: 'error', macro: '', info: ''
  };

  function render(now) {
    var m = ctl.render(now);
    model = m;

    updatePages(m);
    var sliding = pg.dragging || !!pg.anim;

    // fixed chrome follows the settled page (dots update when the slide settles)
    var vis = pg.shown === 'nowplaying' && npShowsClock(m) ? 'clock' : pg.shown;
    var stageCls = 'view-' + vis;
    if (m.seeking) stageCls += ' seeking';
    if (m.seekArmed) stageCls += ' armed';
    if (m.scrubbing) stageCls += ' scrubbing';
    if (!m.connected) stageCls += ' offline';
    if (m.dimmed) stageCls += ' dimmed';
    if (!m.hasTimeline) stageCls += ' no-timeline';
    if (m.micMuted) stageCls += ' mic-muted';
    setClass('stage', el.stage, stageCls);

    setText('smallClock', el.smallClock, m.time);

    // one dot per enabled page (none if only one page is enabled)
    var pi = m.pages.indexOf(pg.shown);
    var dotKey = pi + '|' + m.pages.length;
    if (last.dot !== dotKey) {
      last.dot = dotKey;
      for (var i = 0; i < el.dots.length; i++) {
        el.dots[i].className = i >= m.pages.length || m.pages.length < 2 ? 'dot off' : (i === pi ? 'dot on' : 'dot');
      }
    }

    renderArt(m.player); // also drives the fixed blurred background
    // Only the settled page is updated, and not while sliding (pages are frozen
    // mid-slide; hidden pages are display:none and only keep their data model).
    if (!sliding) renderPage(pg.shown, m, false);

    var v = m.volume;
    setClass('vol', el.vol, (v.visible ? 'show' : '') + (v.muted ? ' muted' : ''));
    if (v.visible || last.volLevel === undefined) {
      renderVolSource(v); // only while visible: no layout work for a hidden popup
      setScale('volFill', el.volFill, v.level / 100);
      setText('volPct', el.volPct, v.level + '%');
      last.volLevel = v.level;
    }

    if (m.toast) {
      setText('toastText', el.toastText, m.toast);
      last.toastKind = TOAST_CLASS[m.toastKind] || '';
    }
    setClass('toast', el.toast, (m.toast ? 'show ' : '') + (last.toastKind || ''));
  }

  // ------------------------------------------------------------------ websocket

  var ws = null;
  var backoff = 1000;
  var reconnectTimer = null;
  var lastSavedOffset = null;

  function saveOffset() {
    var off = ctl.getOffset();
    if (lastSavedOffset === null || Math.abs(off - lastSavedOffset) > 250) {
      lastSavedOffset = off;
      lsSet(OFFSET_KEY, String(Math.round(off)));
    }
    var tz = ctl.getTzOffset();
    if (typeof tz === 'number' && String(tz) !== lsGet(TZ_KEY)) lsSet(TZ_KEY, String(tz));
  }

  function flush() {
    var cmds = ctl.takeCommands();
    if (!cmds.length) return;
    if (!ws || ws.readyState !== 1) return;
    for (var i = 0; i < cmds.length; i++) {
      try { ws.send(JSON.stringify(cmds[i])); } catch (e) { /* closed */ }
    }
  }

  function scheduleReconnect() {
    if (reconnectTimer) return;
    var delay = backoff;
    backoff = Math.min(backoff * 2, 5000);
    reconnectTimer = setTimeout(function () {
      reconnectTimer = null;
      connect();
    }, delay);
  }

  function connect() {
    var sock;
    try {
      sock = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws');
    } catch (e) {
      scheduleReconnect();
      return;
    }
    ws = sock;
    sock.onopen = function () {
      sock.send(JSON.stringify({ type: 'hello', device: isDevice }));
    };
    sock.onmessage = function (ev) {
      var msg;
      try { msg = JSON.parse(ev.data); } catch (e) { return; }
      if (!msg || typeof msg !== 'object') return;
      if (msg.type === 'hello') backoff = 1000;
      if (!ctl.onMessage(msg, Date.now())) return;
      if (msg.type === 'hello' || msg.type === 'state') saveOffset();
      flush();
      renderNow();
    };
    sock.onclose = function () {
      if (ws !== sock) return;
      ws = null;
      ctl.onDisconnect(Date.now());
      renderNow();
      scheduleReconnect();
    };
    sock.onerror = function () {
      try { sock.close(); } catch (e) { /* ignore */ }
    };
  }

  // After an adb tunnel restart Chromium can stall during the WS handshake
  // without firing onclose. Reload only if the PC is reachable again.
  if (isDevice) {
    setInterval(function () {
      if (!ctl.recoveryDue(Date.now())) return;
      var probe = new XMLHttpRequest();
      probe.open('GET', '/health');
      probe.timeout = 3000;
      probe.onload = function () {
        if (probe.status === 200 && probe.responseText === 'ok' && ctl.recoveryDue(Date.now())) {
          try {
            sessionStorage.setItem('ctp.recovery', JSON.stringify(ctl.recoveryState()));
          } catch (e) { /* still recover when storage is unavailable */ }
          location.reload();
        }
      };
      probe.send();
    }, 5000);
  }

  // ------------------------------------------------------------------ keys / knob

  var PREVIEW_KNOB = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 };
  var PREVIEW_PAGE = { PageDown: 1, BracketRight: 1, PageUp: -1, BracketLeft: -1 };
  var previewHeld = Object.create(null);

  function after() {
    flush();
    renderNow();
  }

  document.addEventListener('keydown', function (e) {
    if (!isDevice) {
      if (e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey || e.isComposing) return;
      if (el.previewNav.contains(e.target) && (e.key === 'Enter' || e.key === ' ' ||
          e.code === 'Enter' || e.code === 'Space')) return;
    }
    var now = Date.now();
    if (!isDevice && PREVIEW_KNOB[e.code]) {
      e.preventDefault();
      ctl.knob(PREVIEW_KNOB[e.code], now);
      after();
      return;
    }
    if (!isDevice && PREVIEW_PAGE[e.code]) {
      e.preventDefault();
      if (!e.repeat) ctl.pageStep(PREVIEW_PAGE[e.code], now);
      after();
      return;
    }
    if (ctl.keyDown(e.code, !!e.repeat, now)) {
      if (!isDevice) previewHeld[e.code] = true;
      e.preventDefault();
      after();
      // fire long-press precisely at the threshold
      setTimeout(function () { ctl.tick(Date.now()); after(); }, ctl.getConfig().longPressMs + 5);
    }
  }, true);

  document.addEventListener('keyup', function (e) {
    // Release only presses we claimed, even if focus moved during a hold.
    if (!isDevice) {
      if (!previewHeld[e.code]) return;
      delete previewHeld[e.code];
    }
    if (ctl.keyUp(e.code, Date.now())) {
      e.preventDefault();
      after();
    }
  }, true);

  document.addEventListener('wheel', function (e) {
    if (!isDevice && (e.ctrlKey || !el.stage.contains(e.target))) return;
    e.preventDefault();
    if (ctl.wheel(e.deltaX, e.deltaY, Date.now())) after();
  }, { passive: false, capture: true });

  document.addEventListener('contextmenu', function (e) {
    if (isDevice || !el.previewNav.contains(e.target)) e.preventDefault();
  });
  document.addEventListener('selectstart', function (e) { e.preventDefault(); });

  // ------------------------------------------------------------------ touch / mouse

  var BAR_PAD_X = 14;  // generous hit area around the 8 px progress bar
  var BAR_PAD_Y = 30;

  function relRect(node, sr) {
    var r = node.getBoundingClientRect();
    return { left: r.left - sr.left, top: r.top - sr.top, right: r.right - sr.left, bottom: r.bottom - sr.top };
  }
  function inside(r, x, y, px, py) {
    return x >= r.left - px && x <= r.right + px && y >= r.top - py && y <= r.bottom + py;
  }

  function stagePoint(clientX, clientY) {
    var sr = el.stage.getBoundingClientRect();
    return { x: clientX - sr.left, y: clientY - sr.top, sr: sr };
  }

  function hitTest(pt) {
    var m = model;
    if (!m || m.view !== 'nowplaying' || pg.shown !== 'nowplaying') return { zone: null, bar: null };
    if (m.volume.visible && inside(relRect(el.vol, pt.sr), pt.x, pt.y, 0, 0)) return { zone: 'volume', bar: null };
    if (m.hasTimeline) {
      var br = relRect(el.bar, pt.sr);
      if (inside(br, pt.x, pt.y, BAR_PAD_X, BAR_PAD_Y)) {
        return { zone: 'progress', bar: { left: br.left, width: br.right - br.left } };
      }
    }
    if (inside(relRect(el.art, pt.sr), pt.x, pt.y, 0, 0)) return { zone: 'art', bar: null };
    return { zone: null, bar: null };
  }

  var pointerActive = false;
  var touchId = null;
  var lastTouchAt = -Infinity;

  function down(clientX, clientY) {
    if (!isDevice && el.previewNav.contains(document.activeElement)) document.activeElement.blur();
    if (pg.anim) finishSlide(); // touching a sliding page settles it first
    var pt = stagePoint(clientX, clientY);
    var hit = hitTest(pt);
    pointerActive = true;
    ctl.pointerDown(pt.x, pt.y, hit.zone, hit.bar, Date.now());
    after();
  }
  function move(clientX, clientY) {
    if (!pointerActive) return;
    var pt = stagePoint(clientX, clientY);
    ctl.pointerMove(pt.x, pt.y, Date.now());
    after();
  }
  function up(clientX, clientY) {
    if (!pointerActive) return;
    pointerActive = false;
    var pt = stagePoint(clientX, clientY);
    ctl.pointerUp(pt.x, pt.y, Date.now());
    after();
  }

  function findTouch(list, id) {
    for (var i = 0; i < list.length; i++) if (list[i].identifier === id) return list[i];
    return null;
  }

  el.stage.addEventListener('touchstart', function (e) {
    e.preventDefault(); // no scrolling, no synthesized mouse events
    lastTouchAt = Date.now();
    if (touchId !== null) return; // ignore extra fingers
    var t = e.changedTouches[0];
    touchId = t.identifier;
    down(t.clientX, t.clientY);
  }, { passive: false });

  el.stage.addEventListener('touchmove', function (e) {
    e.preventDefault();
    lastTouchAt = Date.now();
    var t = findTouch(e.changedTouches, touchId);
    if (t) move(t.clientX, t.clientY);
  }, { passive: false });

  function touchEnd(e) {
    e.preventDefault();
    lastTouchAt = Date.now();
    var t = findTouch(e.changedTouches, touchId);
    if (!t) return;
    touchId = null;
    if (e.type === 'touchcancel') {
      pointerActive = false;
      ctl.pointerCancel(Date.now());
      after();
    } else {
      up(t.clientX, t.clientY);
    }
  }
  el.stage.addEventListener('touchend', touchEnd, { passive: false });
  el.stage.addEventListener('touchcancel', touchEnd, { passive: false });

  // Mouse fallback (desktop preview). Ignore compat mouse events right after touches.
  function mouseOk(e) { return e.button === 0 && Date.now() - lastTouchAt > 800; }
  el.stage.addEventListener('mousedown', function (e) {
    if (!mouseOk(e)) return;
    e.preventDefault();
    down(e.clientX, e.clientY);
  });
  document.addEventListener('mousemove', function (e) {
    if (pointerActive && touchId === null) move(e.clientX, e.clientY);
  });
  document.addEventListener('mouseup', function (e) {
    if (pointerActive && touchId === null && e.button === 0) up(e.clientX, e.clientY);
  });

  // ------------------------------------------------------------------ desktop preview

  if (!isDevice) {
    document.title = 'Desktop preview · tuxthing';
    el.help.hidden = lsGet(HELP_KEY) === '1';
    el.helpToggle.setAttribute('aria-expanded', String(!el.help.hidden));
    el.helpToggle.addEventListener('click', function () {
      el.help.hidden = !el.help.hidden;
      el.helpToggle.setAttribute('aria-expanded', String(!el.help.hidden));
      lsSet(HELP_KEY, el.help.hidden ? '1' : '0');
      if (!el.help.hidden) el.help.scrollIntoView({ block: 'nearest' });
    });
  }

  // ------------------------------------------------------------------ loop

  var renderQueued = false;
  function renderNow() {
    if (renderQueued) return;
    renderQueued = true;
    window.requestAnimationFrame(function () {
      renderQueued = false;
      render(Date.now());
    });
  }

  setInterval(function () {
    var now = Date.now();
    ctl.tick(now);
    flush();
    render(now);
  }, TICK_MS);

  placePage('nowplaying', 0);
  render(Date.now());
  connect();

  // exposed for debugging from devtools / CDP
  window.CTP.app = {
    controls: ctl,
    render: renderNow,
    state: function () {
      return { shown: pg.shown, incoming: pg.incoming, x: pg.x, sliding: !!pg.anim, dragging: pg.dragging, lyIdx: ly.idx,
        lySel: ly.sel, lyY: ly.y, lyCls: ly.colCls, scroll: ctl.getScroll(), armed: ctl.isArmed(), scrubbing: ctl.isScrubbing() };
    },
    setTimeScale: function (k) { timeScale = k; }
  };
})();

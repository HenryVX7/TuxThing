(function () {
  'use strict';

  var CTP = window.CTP;
  var nowMs = CTP.steadyClock(Date.now, function () { return performance.now(); });
  var OFFSET_KEY = 'ctp.timeOffset';
  var TZ_KEY = 'ctp.tzOffsetMinutes';
  var HELP_KEY = 'ctp.helpHidden';
  var TICK_MS = 100;
  var QUIET_TICK_MS = 1000;
  var LY_CENTER_Y = 185;
  var PAGE_W = 800;
  var BAR_PX = 300;
  var SLIDE_MS = 320;
  var SLIDE_EASE = 'cubic-bezier(0.215, 0.61, 0.355, 1)';

  var isDevice = /(?:^|[?&])device=1(?:&|$)/.test(location.search);
  var deviceKey = isDevice ? keyFromHash(location.hash) : '';

  function keyFromHash(hash) {
    var found = /^#(?:.*&)?k=([0-9a-f]{64})(?:&|$)/.exec(hash || '');
    return found ? found[1] : '';
  }

  function $(id) { return document.getElementById(id); }

  function lsGet(k) {
    try { return window.localStorage.getItem(k); } catch (e) { return null; }
  }
  function lsSet(k, v) {
    try { window.localStorage.setItem(k, v); } catch (e) {   }
  }

  var storedOffset = parseFloat(lsGet(OFFSET_KEY));
  var storedTz = parseFloat(lsGet(TZ_KEY));
  var resume = null;
  if (isDevice) {
    try {
      var saved = sessionStorage.getItem('ctp.recovery');
      sessionStorage.removeItem('ctp.recovery');
      resume = JSON.parse(saved);
    } catch (e) {   }
  }
  var ctl = CTP.createControls({
    device: isDevice,
    resume: resume,
    timeOffset: CTP.effectiveTimeOffset(storedOffset, Date.now()),
    tzOffsetMinutes: isFinite(storedTz) ? storedTz : undefined,
    now: nowMs()
  });

  document.body.className = isDevice ? 'device' : 'preview';

  // ------------------------------------------------------------------ DOM refs

  var el = {
    stage: $('stage'), np: $('np'), track: $('track'),
    pages: { nowplaying: $('pg-nowplaying'), lyrics: $('pg-lyrics'), sports: $('pg-sports'), discord: $('pg-discord') },
    dcView: $('discord-view'), dcTitle: $('dc-title'), dcCount: $('dc-count'), dcGrid: $('dc-grid'),
    dcPrev: $('dc-prev'), dcNext: $('dc-next'), dcStrip: $('dc-strip'), dcStripText: $('dc-strip-text'),
    dcMsg: $('dc-msg'), dcPanel: $('dc-panel'), dcPName: $('dc-p-name'), dcPFill: $('dc-p-fill'),
    dcPPct: $('dc-p-pct'),
    dcMove: $('dc-move'), dcMute: $('dc-mute'), dcDeafen: $('dc-deafen'), dcLeave: $('dc-leave'),
    dcSheet: $('dc-sheet'), dcSheetBox: $('dc-sheet-box'), dcSheetTitle: $('dc-sheet-title'),
    dcSheetX: $('dc-sheet-x'), dcSheetMsg: $('dc-sheet-msg'), dcSheetPage: $('dc-sheet-page'),
    dcSheetPrev: $('dc-sheet-prev'), dcSheetNext: $('dc-sheet-next'),
    dcSheetCancel: $('dc-sheet-cancel'), dcSheetOk: $('dc-sheet-ok'),
    dcRows: $('dc-sheet-rows').getElementsByTagName('div'),
    spView: $('sports-view'), spGame: $('sp-game'), spBody: $('sp-body'), spTop: $('sp-top'), spMain: $('sp-main'),
    spSub: $('sp-sub'), spLine: $('sp-line'), spText: $('sp-text'), spMarks: $('sp-marks'), spLines: $('sp-lines'),
    spBases: $('sp-bases').querySelectorAll('.sp-base'), spOuts: $('sp-outs').getElementsByTagName('i'),
    clockGame: $('clock-game'), cgText: $('cg-text'),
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
    help: $('help'), helpToggle: $('help-toggle'), previewNav: $('preview-nav')
  };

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
  function setScale(key, node, frac, steps) {
    var v = Math.round(frac * steps) / steps;
    if (last[key] === v) return;
    last[key] = v;
    node.style.transform = 'scaleX(' + v + ')';
  }

  // ------------------------------------------------------------------ art

  var failed = CTP.createFailedImages();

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
    if (url) failed.add(url, nowMs());
    last.artKey = null;
    last.volSrc = null;
    last.lyArtKey = null;
    for (var i = 0; i < dcTiles.length; i++) dcTiles[i].key = null;
    renderNow();
  }
  el.artImg.addEventListener('error', onImgError);
  el.artIcon.addEventListener('error', onImgError);
  el.lyArtImg.addEventListener('error', onImgError);
  el.volApp.addEventListener('error', onImgError);

  function renderVolSource(v) {
    var icon = v.target === 'player' ? goodUrl(v.iconUrl) : null;
    var key = v.target + '|' + icon + '|' + v.name;
    if (last.volSrc === key) return;
    last.volSrc = key;
    setSrc(el.volApp, icon);
    el.volSrc.className = icon ? 'img' : (v.target === 'player' ? 'glyph app' : 'glyph sys');
    el.volName.textContent = v.name;
  }

  function probeImage(url) {
    var probe = new Image();
    probe.onload = function () {
      failed.remove(url);
      renderNow();
    };
    probe.src = url;
  }

  function goodUrl(u) {
    if (!u) return null;
    if (!failed.has(u)) return u;
    if (failed.retry(u, nowMs())) probeImage(u);
    return null;
  }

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
    setScale('bar', el.barFill, m.progress, BAR_PX);
    setText('elapsed', el.elapsed, m.elapsedText);
    setText('total', el.total, m.totalText);
  }

  // ---- lyrics

  var ly = { lines: null, key: null, nodes: [], idx: -2, sel: null, centers: null, dirty: true, colCls: null, y: null };

  function lineClass(d) {
    if (d === 0) return 'ly-line cur';
    var a = d < 0 ? -d : d;
    if (a === 1) return 'ly-line n1';
    if (a === 2) return 'ly-line n2';
    return 'ly-line';
  }

  function measureLyrics() {
    if (!ly.nodes.length || el.lyLines.offsetHeight === 0) return false;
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
    var vp = el.lyViewport;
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

  var momentumRaf = false;
  function momentumFrame() {
    var r = ctl.scrollFrame(nowMs());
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
      L = ctl.render(nowMs()).lyrics;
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

    var colCls = mode === 'follow' ? '' : (mode === 'idle' ? 'snap' : 'manual');
    var y = sc ? sc.y : LY_CENTER_Y - ly.centers[idx < 0 ? 0 : idx];
    if (instant) {
      el.lyLines.className = colCls ? colCls + ' instant' : 'instant';
      setColumnY(y);
      void el.lyLines.offsetHeight;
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

  // ---- discord

  var DC_COLS = 3;
  var DC_TILE_W = 180;
  var DC_TILE_H = 156;
  var DC_GAP = 26;
  var DC_ROW1_X = 70;
  var DC_ROW2_X = 10;
  var DC_TILE_HTML =
    '<div class="dc-halo"></div>' +
    '<div class="dc-av"><img alt=""><span class="dc-ini"></span></div>' +
    '<div class="dc-name"></div>' +
    '<div class="dc-sub"><span class="dc-you">You</span><span class="dc-wave"><i></i><i></i><i></i></span></div>' +
    '<div class="dc-flags">' +
    '<svg class="ic dc-lmute" viewBox="0 0 24 24" aria-hidden="true"><path d="M16.5 12c0-1.77-1.02-3.29-2.5-4.03v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51C20.63 14.91 21 13.5 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06c1.38-.31 2.63-.95 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z"/></svg>' +
    '<svg class="ic dc-mute" viewBox="0 0 24 24" aria-hidden="true"><path d="M19 11h-1.7c0 .74-.16 1.43-.43 2.05l1.23 1.23c.56-.98.9-2.09.9-3.28zm-4.02.17c0-.06.02-.11.02-.17V5c0-1.66-1.34-3-3-3S9 3.34 9 5v.18l5.98 5.99zM4.27 3L3 4.27l6.01 6.01V11c0 1.66 1.33 3 2.99 3 .22 0 .44-.03.65-.08l1.66 1.66c-.71.33-1.5.52-2.31.52-2.76 0-5.3-2.1-5.3-5.1H5c0 3.41 2.72 6.23 6 6.72V21h2v-3.28c.91-.13 1.77-.45 2.54-.9L19.73 21 21 19.73 4.27 3z"/></svg>' +
    '<svg class="ic dc-deaf" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4c3.87 0 7 3.13 7 7v2h-2.92L21 16.92V11c0-4.97-4.03-9-9-9-1.95 0-3.76.62-5.23 1.68l1.44 1.44C9.3 4.41 10.6 4 12 4zM2.27 1.72L1 3l3.33 3.32C3.49 7.68 3 9.29 3 11v7c0 1.66 1.34 3 3 3h3v-8H5v-2c0-1.17.29-2.26.79-3.22L15 17v4h3c.3 0 .59-.06.86-.14L21 23l1.27-1.27z"/></svg>' +
    '</div>';

  var dcTiles = [];
  (function buildTiles() {
    for (var i = 0; i < 6; i++) {
      var t = document.createElement('div');
      t.className = 'dc-tile empty';
      var row = Math.floor(i / DC_COLS);
      t.style.left = (row ? DC_ROW2_X : DC_ROW1_X) + (i % DC_COLS) * (DC_TILE_W + DC_GAP) + 'px';
      t.style.top = row * (DC_TILE_H + DC_GAP) + 'px';
      t.innerHTML = DC_TILE_HTML;
      el.dcGrid.appendChild(t);
      var img = t.getElementsByTagName('img')[0];
      img.addEventListener('error', onImgError);
      dcTiles.push({
        node: t, img: img, key: null, cls: 'dc-tile empty', av: t.querySelector('.dc-av'),
        ini: t.querySelector('.dc-ini'), name: t.querySelector('.dc-name')
      });
    }
  })();

  var DC_AV_COLORS = ['#5865f2', '#757e8a', '#3ba55c', '#faa61a', '#eb459f'];
  function avatarColor(id) {
    var h = 0;
    var str = String(id);
    for (var i = 0; i < str.length; i++) h = (h * 31 + str.charCodeAt(i)) >>> 0;
    return DC_AV_COLORS[h % DC_AV_COLORS.length];
  }

  function renderDiscordTile(slot, t) {
    var cell = dcTiles[slot];
    var cls = 'dc-tile empty';
    var key = '';
    if (t) {
      var av = goodUrl(t.avatarUrl);
      key = t.id + '|' + t.name + '|' + av;
      cls = 'dc-tile' + (av ? ' has-av' : '') + (t.self ? ' self' : '') + (t.muted ? ' muted' : '') +
        (t.deafened ? ' deafened' : '') + (t.speaking ? ' speaking' : '') +
        (t.localMute ? ' lmuted' : '') + (t.selected ? ' sel' : '');
      if (cell.key !== key) {
        cell.key = key;
        setSrc(cell.img, av);
        cell.ini.textContent = av ? '' : t.initials;
        cell.av.style.backgroundColor = av ? '' : avatarColor(t.id);
        cell.name.textContent = t.name;
      }
    } else if (cell.key !== key) {
      cell.key = key;
      setSrc(cell.img, null);
      cell.ini.textContent = '';
      cell.name.textContent = '';
    }
    if (cell.cls !== cls) {
      cell.cls = cls;
      cell.node.className = cls;
    }
  }

  var DC_SLIDE_PX = 90;
  var DC_OUT_MS = 150;
  var DC_IN_MS = 230;
  var dcRoster = { shown: null, anim: null };

  function setGrid(x, opacity, ms, ease) {
    var s = el.dcGrid.style;
    s.transition = ms ? 'transform ' + ms + 'ms ' + ease + ', opacity ' + ms + 'ms ' + ease : 'none';
    s.transform = x ? 'translate3d(' + x + 'px,0,0)' : '';
    s.opacity = opacity === 1 ? '' : String(opacity);
  }

  function startRosterSlide(dir) {
    var a = { dir: dir, phase: 'out' };
    dcRoster.anim = a;
    setGrid(-dir * DC_SLIDE_PX, 0, DC_OUT_MS, 'ease-in');
    setTimeout(function () {
      if (dcRoster.anim !== a) return;
      a.phase = 'in';
      setGrid(dir * DC_SLIDE_PX, 0, 0);
      renderNow();
      window.requestAnimationFrame(function () {
        window.requestAnimationFrame(function () {
          if (dcRoster.anim !== a) return;
          setGrid(0, 1, DC_IN_MS, 'cubic-bezier(0.215, 0.61, 0.355, 1)');
          setTimeout(function () {
            if (dcRoster.anim === a) { dcRoster.anim = null; setGrid(0, 1, 0); }
          }, DC_IN_MS + 20);
        });
      });
    }, DC_OUT_MS);
  }

  function renderDiscord(m) {
    var d = m.discord;
    var rp = d.inCall ? d.rosterPage : null;
    if (rp !== dcRoster.shown) {
      var visible = pg.shown === 'discord' && !pg.anim && dcRoster.shown !== null && rp !== null;
      if (visible) startRosterSlide(rp > dcRoster.shown ? 1 : -1);
      else if (dcRoster.anim) { dcRoster.anim = null; setGrid(0, 1, 0); }
      dcRoster.shown = rp;
    }
    var frozen = !!(dcRoster.anim && dcRoster.anim.phase === 'out');
    var msg = !d.inCall;
    setClass('dcView', el.dcView, (msg ? 'view st-msg' : 'view') + (d.controls.any ? ' has-ctl' : ''));
    setText('dcMsg', el.dcMsg, d.message);
    setText('dcTitle', el.dcTitle, d.header);
    setText('dcCount', el.dcCount, d.countText + (d.pageText ? ' · page ' + d.pageText : ''));
    if (!frozen) for (var i = 0; i < dcTiles.length; i++) renderDiscordTile(i, d.tiles[i]);
    setClass('dcPrev', el.dcPrev, d.canPrev ? 'dc-arrow' : 'dc-arrow off');
    setClass('dcNext', el.dcNext, d.canNext ? 'dc-arrow' : 'dc-arrow off');
    var s = d.selected;
    setClass('dcStrip', el.dcStrip, d.stripText && !s ? 'show' : '');
    if (d.stripText) setText('dcStripText', el.dcStripText, d.stripText);
    setClass('dcPanel', el.dcPanel, s ? (s.localMute ? 'show lmuted' : 'show') : '');
    if (s) {
      setText('dcPName', el.dcPName, s.name);
      setScale('dcPFill', el.dcPFill, s.frac, 1000);
      setText('dcPPct', el.dcPPct, s.percentText);
    }
    renderDiscordControls(d.controls, d.sheet);
  }

  function renderDiscordControls(c, sh) {
    setClass('dcMove', el.dcMove, c.move ? 'dc-btn' : 'dc-btn off');
    setClass('dcMute', el.dcMute, c.mute ? (c.muteOn ? 'dc-btn on' : 'dc-btn') : 'dc-btn off');
    setClass('dcDeafen', el.dcDeafen, c.deafen ? (c.deafOn ? 'dc-btn on' : 'dc-btn') : 'dc-btn off');
    setClass('dcLeave', el.dcLeave, c.leave ? (c.leaveHolding ? 'dc-btn hold' : 'dc-btn') : 'dc-btn off');
    setClass('dcSheet', el.dcSheet, sh ? 'show m-' + sh.mode : '');
    if (!sh) return;
    setText('dcSheetTitle', el.dcSheetTitle, sh.title);
    setText('dcSheetMsg', el.dcSheetMsg, sh.message);
    setText('dcSheetPage', el.dcSheetPage, sh.pageText);
    setClass('dcSheetPrev', el.dcSheetPrev, sh.canPrev ? 'dc-sheet-arrow' : 'dc-sheet-arrow off');
    setClass('dcSheetNext', el.dcSheetNext, sh.canNext ? 'dc-sheet-arrow' : 'dc-sheet-arrow off');
    for (var i = 0; i < el.dcRows.length; i++) {
      var name = sh.rows[i] || '';
      setText('dcRow' + i, el.dcRows[i], name);
      setClass('dcRowC' + i, el.dcRows[i], name ? 'dc-row' : 'dc-row off');
    }
  }

  // ---- sports

  var SP_SLIDE_PX = 70;
  var SP_OUT_MS = 130;
  var SP_IN_MS = 230;
  var spSwitch = { shown: null, anim: null };

  function logoSlot(key, img, fallback) {
    img.addEventListener('error', onImgError);
    img.addEventListener('load', function () { setClass(key + 'Img', img, ''); });
    return { key: key, img: img, fallback: fallback };
  }

  function teamNodes(id) {
    var node = $(id);
    return {
      node: node,
      logo: logoSlot(id, node.querySelector('img')),
      abbr: node.querySelector('.sp-abbr'),
      record: node.querySelector('.sp-record'),
      score: node.querySelector('.sp-score')
    };
  }

  var spTeams = { away: teamNodes('sp-away'), home: teamNodes('sp-home') };
  var cgTeams = {
    away: { logo: logoSlot('cg-away', $('cg-away-logo'), $('cg-away-abbr')), score: $('cg-away') },
    home: { logo: logoSlot('cg-home', $('cg-home-logo'), $('cg-home-abbr')), score: $('cg-home') }
  };

  function renderLogo(slot, t) {
    var url = goodUrl(t.logoUrl);
    setSrc(slot.img, url);
    var ready = !!url && slot.img.complete && slot.img.naturalWidth > 0;
    setClass(slot.key + 'Img', slot.img, ready ? '' : 'wait');
    if (slot.fallback) setText(slot.key + 'Abbr', slot.fallback, url ? '' : t.abbr);
    return !!url;
  }

  function addSpan(parent, cls, text) {
    var node = document.createElement('span');
    node.className = cls;
    if (text) node.textContent = text;
    parent.appendChild(node);
    return node;
  }

  function runOnce(node, ms, delay) {
    node.style.animationDuration = ms + 'ms';
    node.style.animationDelay = delay + 'ms';
  }

  function buildRoll(node, r) {
    var row = document.createElement('span');
    row.className = 'sp-row';
    if (r.shift) {
      row.className += ' shift-' + r.shift.short + '-' + r.digits.length + (r.shift.sameSize ? ' same-size' : '') + (r.shift.back ? ' back' : '');
      runOnce(row, r.shift.ms, r.shift.delay - r.elapsed);
    }
    r.digits.forEach(function (d) {
      if (d.delay === null) {
        addSpan(row, 'sp-digit', d.to);
        return;
      }
      var slot = addSpan(row, 'sp-digit');
      addSpan(slot, 'sp-room', d.to || d.from);
      var reel = addSpan(addSpan(slot, 'sp-window'), r.up ? 'sp-reel up' : 'sp-reel down');
      addSpan(reel, 'sp-face', r.up ? d.from : d.to);
      addSpan(reel, 'sp-face', r.up ? d.to : d.from);
      runOnce(reel, r.rollMs, d.delay - r.elapsed);
    });
    node.textContent = '';
    node.appendChild(row);
  }

  function renderScore(key, node, t) {
    var r = t.roll;
    var digits = r ? r.digits.length : t.score.length;
    setClass(key + 'ScoreCls', node, t.wide || digits > 2 ? 'sp-score wide' : 'sp-score');
    var shown = r ? 'roll ' + r.turn : t.score;
    if (last[key + 'Score'] === shown) return;
    last[key + 'Score'] = shown;
    if (!r) {
      node.textContent = t.score;
      return;
    }
    buildRoll(node, r);
    setTimeout(renderNow, r.ms - r.elapsed + 20);
  }

  function renderSportsTeam(side, t) {
    var n = spTeams[side];
    var key = 'sp-' + side;
    var hasLogo = renderLogo(n.logo, t);
    setClass(key + 'Node', n.node, 'sp-team' + (hasLogo ? '' : ' no-logo') + (t.lost ? ' lost' : '') + (t.ball ? ' ball' : ''));
    setText(key + 'Name', n.abbr, t.abbr);
    setText(key + 'Record', n.record, t.record);
    renderScore(key, n.score, t);
    if (last[key + 'Tint'] !== t.tint) {
      last[key + 'Tint'] = t.tint;
      el.spGame.style.setProperty('--' + side, t.tint);
    }
  }

  function setGame(y, opacity, ms, ease) {
    el.spBody.style.transition = ms ? 'transform ' + ms + 'ms ' + ease : 'none';
    el.spBody.style.transform = y ? 'translate3d(0,' + y + 'px,0)' : '';
    el.spGame.style.transition = ms ? 'opacity ' + ms + 'ms ' + ease : 'none';
    el.spGame.style.opacity = opacity === 1 ? '' : String(opacity);
  }

  function startGameSwitch(dir) {
    var a = { phase: 'out' };
    spSwitch.anim = a;
    setGame(-dir * SP_SLIDE_PX, 0, SP_OUT_MS, 'ease-in');
    setTimeout(function () {
      if (spSwitch.anim !== a) return;
      a.phase = 'in';
      setGame(dir * SP_SLIDE_PX, 0, 0);
      renderNow();
      window.requestAnimationFrame(function () {
        window.requestAnimationFrame(function () {
          if (spSwitch.anim !== a) return;
          setGame(0, 1, SP_IN_MS, SLIDE_EASE);
          setTimeout(function () {
            if (spSwitch.anim === a) { spSwitch.anim = null; setGame(0, 1, 0); }
          }, SP_IN_MS + 20);
        });
      });
    }, SP_OUT_MS);
  }

  function renderSportsMarks(count, index) {
    var key = count + '|' + index;
    if (last.spMarks === key) return;
    last.spMarks = key;
    var html = '';
    for (var i = 0; count > 1 && i < count; i++) html += i === index ? '<i class="on"></i>' : '<i></i>';
    el.spMarks.innerHTML = html;
  }

  function lengthClass(text) {
    return 'len-' + Math.min(text.length, 10);
  }

  function lineRow(cls, name, columns, field) {
    var row = document.createElement('tr');
    row.className = cls;
    function cell(text, kind) {
      var td = document.createElement('td');
      td.className = kind;
      td.textContent = text;
      row.appendChild(td);
      return td;
    }
    cell(name, 'ls-team');
    columns.forEach(function (c, i) {
      if (c.total && i > 0 && !columns[i - 1].total) cell('', 'ls-gap');
      cell(c[field], c.total ? 'ls-total' : 'ls-part');
    });
    return row;
  }

  function renderLineScore(g) {
    var l = g.lineScore;
    var key = l ? g.away.abbr + ' ' + g.home.abbr + ' ' + JSON.stringify(l) : '';
    if (last.spLines === key) return;
    last.spLines = key;
    el.spLines.textContent = '';
    el.spLines.className = l ? 'show' : '';
    if (!l) return;
    var head = lineRow('ls-head', '', l.columns, 'label');
    var widths = { 'ls-team': l.teamPx, 'ls-gap': l.gapPx };
    for (var i = 0; i < head.childNodes.length; i++) {
      head.childNodes[i].style.width = (widths[head.childNodes[i].className] || l.columnPx) + 'px';
    }
    el.spLines.style.width = l.widthPx + 'px';
    el.spLines.appendChild(head);
    el.spLines.appendChild(lineRow('ls-row', g.away.abbr, l.columns, 'away'));
    el.spLines.appendChild(lineRow('ls-row', g.home.abbr, l.columns, 'home'));
  }

  function renderSports(m, fresh) {
    var g = m.sports.game;
    if (!g) return;
    if (fresh && spSwitch.anim) { spSwitch.anim = null; setGame(0, 1, 0); }
    if (g.id !== spSwitch.shown) {
      if (!fresh && spSwitch.shown !== null) startGameSwitch(m.sports.dir);
      spSwitch.shown = g.id;
    }
    renderSportsMarks(m.sports.count, m.sports.index);
    if (spSwitch.anim && spSwitch.anim.phase === 'out') return;
    setClass('spView', el.spView, 'view is-' + g.state + ' k-' + g.kind + (g.stale ? ' stale' : ''));
    renderSportsTeam('away', g.away);
    renderSportsTeam('home', g.home);
    setText('spTop', el.spTop, g.top);
    setText('spMain', el.spMain, g.main);
    setClass('spTopCls', el.spTop, lengthClass(g.top));
    setClass('spMainCls', el.spMain, lengthClass(g.main));
    setText('spSub', el.spSub, g.sub);
    setText('spText', el.spText, g.text);
    renderLineScore(g);
    setClass('spLine', el.spLine, (g.bases ? 'has-bases' : '') + (g.outs === null ? '' : ' has-outs'));
    for (var i = 0; i < 3; i++) {
      setAttr('spBase' + i, el.spBases[i], 'class', g.bases && g.bases[i] ? 'sp-base on' : 'sp-base');
      setClass('spOut' + i, el.spOuts[i], g.outs !== null && i < g.outs ? 'on' : '');
    }
  }

  function renderClockGame(g) {
    setClass('clockGame', el.clockGame, !g ? '' : (g.stale ? 'show stale' : 'show'));
    if (!g) return;
    ['away', 'home'].forEach(function (side) {
      var n = cgTeams[side];
      renderLogo(n.logo, g[side]);
      setText('cg-' + side, n.score, g[side].score);
    });
    setText('cgText', el.cgText, g.text);
  }

  // ------------------------------------------------------------------ pages

  var pg = { shown: 'nowplaying', incoming: null, incomingDir: 0, x: 0, anim: null, dragging: false };
  var timeScale = 1;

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
    if (model) renderPage(name, model, true);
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
    void window.getComputedStyle(el.track).transform;
    renderNow();
  }

  el.track.addEventListener('transitionend', function (e) {
    if (e.target === el.track && e.propertyName === 'transform') finishSlide();
  });

  function updatePages(m) {
    if (m.drag) {
      if (pg.anim) finishSlide();
      var dx = m.drag.dx;
      if (dx !== 0) {
        var dir = dx < 0 ? 1 : -1;
        prepareIncoming(CTP.neighborPage(pg.shown, dir, m.pages), dir);
      }
      if (pg.x !== dx || !pg.dragging) setTrack(dx, false);
      pg.dragging = true;
      return;
    }
    var wasDragging = pg.dragging;
    pg.dragging = false;
    var to = m.clockAuto ? 'nowplaying' : m.page;
    if (to !== pg.shown) {
      if (pg.anim && pg.anim.to === to) return;
      if (pg.anim) finishSlide();
      if (to !== pg.shown) startSlide(to, m.pageDir || CTP.pageDirection(pg.shown, to, m.pages) || 1);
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
        renderClockGame(m.sports.idle);
      } else {
        renderNowPlaying(m);
      }
    } else if (name === 'lyrics') {
      renderLyrics(m, fresh);
    } else if (name === 'sports') {
      renderSports(m, fresh);
    } else if (name === 'discord') {
      renderDiscord(m);
    }
  }

  // ------------------------------------------------------------------ render

  var model = null;
  var tickedAt = 0;

  var TOAST_CLASS = {
    'mic-muted': 'mic mic-muted', 'mic-live': 'mic mic-live', error: 'error', macro: '', info: '',
    track: 'track'
  };

  function render(now) {
    var m = ctl.render(now);
    model = m;

    updatePages(m);
    var sliding = pg.dragging || !!pg.anim;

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

    var pi = m.pages.indexOf(pg.shown);
    var dotKey = pi + '|' + m.pages.length;
    if (last.dot !== dotKey) {
      last.dot = dotKey;
      for (var i = 0; i < el.dots.length; i++) {
        el.dots[i].className = i >= m.pages.length || m.pages.length < 2 ? 'dot off' : (i === pi ? 'dot on' : 'dot');
      }
    }

    renderArt(m.player);
    if (!sliding) renderPage(pg.shown, m, false);

    var v = m.volume;
    setClass('vol', el.vol, (v.visible ? 'show' : '') + (v.muted ? ' muted' : ''));
    if (v.visible || last.volLevel === undefined) {
      renderVolSource(v);
      setScale('volFill', el.volFill, v.level / 100, 100);
      setText('volPct', el.volPct, v.level + '%');
      last.volLevel = v.level;
    }

    if (m.toast) {
      setText('toastText', el.toastText, m.toast);
      var kind = TOAST_CLASS[m.toastKind] || '';
      if (kind !== last.toastKind) {
        el.toast.style.transition = 'none';
        setClass('toast', el.toast, kind);
        void el.toast.offsetWidth;
        el.toast.style.transition = '';
        last.toastKind = kind;
      }
    }
    setClass('toast', el.toast, (m.toast ? 'show ' : '') + (last.toastKind || ''));
  }

  // ------------------------------------------------------------------ websocket

  var ws = null;
  var backoff = 1000;
  var reconnectTimer = null;
  var lastSavedOffset = null;
  var build = null;

  function saveOffset() {
    var off = ctl.getOffset() + nowMs() - Date.now();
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
      try { ws.send(JSON.stringify(cmds[i])); } catch (e) {   }
    }
  }

  function receive(msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'hello') {
      backoff = 1000;
      failed.clear();
      if (isDevice && build && msg.build && msg.build !== build) {
        reloadPage();
        return;
      }
      build = msg.build || build;
    }
    if (!ctl.onMessage(msg, nowMs())) return;
    if (msg.type === 'hello' || msg.type === 'state' || msg.type === 'alive') saveOffset();
    flush();
    renderNow();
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
      var hello = { type: 'hello', device: isDevice };
      if (deviceKey) hello.key = deviceKey;
      sock.send(JSON.stringify(hello));
    };
    sock.onmessage = function (ev) {
      var msg;
      try { msg = JSON.parse(ev.data); } catch (e) { return; }
      receive(msg);
    };
    sock.onclose = function () {
      if (ws !== sock) return;
      ws = null;
      ctl.onDisconnect(nowMs());
      renderNow();
      scheduleReconnect();
    };
    sock.onerror = function () {
      try { sock.close(); } catch (e) {   }
    };
  }

  function reloadPage() {
    try {
      sessionStorage.setItem('ctp.recovery', JSON.stringify(ctl.recoveryState()));
    } catch (e) {   }
    location.reload();
  }

  // Probes the page itself, not /health: a forgotten Car Thing gets 403 for it, and
  // reloading would replace the offline page with Chromium's error page.
  function recover() {
    if (!ctl.recoveryDue(nowMs())) return;
    var probe = new XMLHttpRequest();
    probe.open('HEAD', location.pathname + location.search);
    probe.timeout = 3000;
    probe.onload = function () {
      if (probe.status === 200 && ctl.recoveryDue(nowMs())) reloadPage();
    };
    probe.send();
  }

  if (isDevice) setInterval(recover, 5000);

  // ------------------------------------------------------------------ keys / knob

  var PREVIEW_KNOB = { ArrowUp: 1, ArrowRight: 1, ArrowDown: -1, ArrowLeft: -1 };
  var PREVIEW_PAGE = { PageDown: 1, BracketRight: 1, PageUp: -1, BracketLeft: -1 };
  var PREVIEW_GAME = { KeyJ: 1, KeyK: -1 };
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
    var now = nowMs();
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
    if (!isDevice && PREVIEW_GAME[e.code]) {
      e.preventDefault();
      if (!e.repeat) ctl.gameStep(PREVIEW_GAME[e.code], now);
      after();
      return;
    }
    if (ctl.keyDown(e.code, !!e.repeat, now)) {
      if (!isDevice) previewHeld[e.code] = true;
      e.preventDefault();
      after();
      setTimeout(function () { ctl.tick(nowMs()); after(); }, ctl.getConfig().longPressMs + 5);
    }
  }, true);

  document.addEventListener('keyup', function (e) {
    if (!isDevice) {
      if (!previewHeld[e.code]) return;
      delete previewHeld[e.code];
    }
    if (ctl.keyUp(e.code, nowMs())) {
      e.preventDefault();
      after();
    }
  }, true);

  document.addEventListener('wheel', function (e) {
    if (!isDevice && (e.ctrlKey || !el.stage.contains(e.target))) return;
    e.preventDefault();
    if (ctl.wheel(e.deltaX, e.deltaY, nowMs())) after();
  }, { passive: false, capture: true });

  document.addEventListener('contextmenu', function (e) {
    if (isDevice || !el.previewNav.contains(e.target)) e.preventDefault();
  });
  document.addEventListener('selectstart', function (e) { e.preventDefault(); });

  // ------------------------------------------------------------------ touch / mouse

  var BAR_PAD_X = 14;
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
    if (m && pg.shown === 'discord' && m.view === 'discord') {
      var d = m.discord;
      var sh = d.sheet;
      if (sh) {
        var BTN = [
          [sh.mode === 'confirm', el.dcSheetOk, 'dc-sheet-ok'],
          [sh.mode === 'confirm', el.dcSheetCancel, 'dc-sheet-cancel'],
          [sh.mode !== 'confirm', el.dcSheetX, 'dc-sheet-cancel'],
          [sh.canPrev, el.dcSheetPrev, 'dc-sheet-prev'],
          [sh.canNext, el.dcSheetNext, 'dc-sheet-next']
        ];
        for (var b = 0; b < BTN.length; b++) {
          if (BTN[b][0] && inside(relRect(BTN[b][1], pt.sr), pt.x, pt.y, 4, 4)) return { zone: BTN[b][2], bar: null };
        }
        if (sh.mode === 'list') {
          for (var r = 0; r < el.dcRows.length; r++) {
            if (sh.rows[r] && inside(relRect(el.dcRows[r], pt.sr), pt.x, pt.y, 0, 0)) return { zone: 'dc-sheet-row-' + r, bar: null };
          }
        }
        return { zone: inside(relRect(el.dcSheetBox, pt.sr), pt.x, pt.y, 0, 0) ? 'dc-sheet' : null, bar: null };
      }
      var c = d.controls;
      var CTL = [[c.move, el.dcMove, 'dc-move'], [c.mute, el.dcMute, 'dc-mute'], [c.deafen, el.dcDeafen, 'dc-deafen'], [c.leave, el.dcLeave, 'dc-leave']];
      for (var k = 0; k < CTL.length; k++) {
        if (CTL[k][0] && inside(relRect(CTL[k][1], pt.sr), pt.x, pt.y, 5, 5)) return { zone: CTL[k][2], bar: null };
      }
      if (d.canPrev && inside(relRect(el.dcPrev, pt.sr), pt.x, pt.y, 0, 0)) return { zone: 'roster-prev', bar: null };
      if (d.canNext && inside(relRect(el.dcNext, pt.sr), pt.x, pt.y, 0, 0)) return { zone: 'roster-next', bar: null };
      if (!dcRoster.anim) {
        for (var i = 0; i < dcTiles.length; i++) {
          if (d.tiles[i] && inside(relRect(dcTiles[i].node, pt.sr), pt.x, pt.y, 0, 0)) {
            return { zone: 'dc-tile-' + i, bar: null };
          }
        }
      }
      return { zone: null, bar: null };
    }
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
    if (pg.anim) finishSlide();
    var pt = stagePoint(clientX, clientY);
    var hit = hitTest(pt);
    pointerActive = true;
    ctl.pointerDown(pt.x, pt.y, hit.zone, hit.bar, nowMs());
    after();
  }
  function move(clientX, clientY) {
    if (!pointerActive) return;
    var pt = stagePoint(clientX, clientY);
    ctl.pointerMove(pt.x, pt.y, nowMs());
    after();
  }
  function up(clientX, clientY) {
    if (!pointerActive) return;
    pointerActive = false;
    var pt = stagePoint(clientX, clientY);
    ctl.pointerUp(pt.x, pt.y, nowMs());
    after();
  }

  function findTouch(list, id) {
    for (var i = 0; i < list.length; i++) if (list[i].identifier === id) return list[i];
    return null;
  }

  el.stage.addEventListener('touchstart', function (e) {
    e.preventDefault();
    lastTouchAt = nowMs();
    if (touchId !== null) return;
    var t = e.changedTouches[0];
    touchId = t.identifier;
    down(t.clientX, t.clientY);
  }, { passive: false });

  el.stage.addEventListener('touchmove', function (e) {
    e.preventDefault();
    lastTouchAt = nowMs();
    var t = findTouch(e.changedTouches, touchId);
    if (t) move(t.clientX, t.clientY);
  }, { passive: false });

  function touchEnd(e) {
    e.preventDefault();
    lastTouchAt = nowMs();
    var t = findTouch(e.changedTouches, touchId);
    if (!t) return;
    touchId = null;
    if (e.type === 'touchcancel') {
      pointerActive = false;
      ctl.pointerCancel(nowMs());
      after();
    } else {
      up(t.clientX, t.clientY);
    }
  }
  el.stage.addEventListener('touchend', touchEnd, { passive: false });
  el.stage.addEventListener('touchcancel', touchEnd, { passive: false });

  function mouseOk(e) { return e.button === 0 && nowMs() - lastTouchAt > 800; }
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
      render(nowMs());
    });
  }

  setInterval(function () {
    var now = nowMs();
    if (model && model.quiet && now - tickedAt < QUIET_TICK_MS) return;
    tickedAt = now;
    ctl.tick(now);
    flush();
    render(now);
  }, TICK_MS);

  placePage('nowplaying', 0);
  render(nowMs());
  connect();

  window.CTP.app = {
    controls: ctl,
    render: renderNow,
    receive: receive,
    state: function () {
      return { shown: pg.shown, incoming: pg.incoming, x: pg.x, sliding: !!pg.anim, dragging: pg.dragging, lyIdx: ly.idx,
        lySel: ly.sel, lyY: ly.y, lyCls: ly.colCls, scroll: ctl.getScroll(), armed: ctl.isArmed(), scrubbing: ctl.isScrubbing() };
    },
    setTimeScale: function (k) { timeScale = k; }
  };
})();

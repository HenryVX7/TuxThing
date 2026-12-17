/*
 * tuxthing — controls state machine (DOM-free, ES2018, Chromium 69 safe).
 *
 * Owns input interpretation (keys, knob, touch/mouse gestures), page state
 * (nowplaying → lyrics → stats), auto-clock / wake-only / dim timers, seek mode
 * and progress-bar scrubbing, the volume display model, mic/macro/server toasts,
 * lyrics line selection and stats history.
 * Every entry point takes `now` (local ms, i.e. Date.now()) so it is fully
 * testable; server time is derived as now + offset (offset learned from
 * hello/state.serverTime).
 *
 * Usage:
 *   var ctl = CTP.createControls({device: true, timeOffset: 0, now: Date.now()});
 *   ctl.onMessage(msg, now)          // any server message (hello/state/lyrics/stats/toast/macro_result)
 *   ctl.onDisconnect(now);
 *   ctl.keyDown(code, repeat, now) -> bool handled
 *   ctl.keyUp(code, now) -> bool handled
 *   ctl.wheel(deltaX, deltaY, now) / ctl.knob(+1|-1, now)
 *   ctl.pageStep(+1|-1, now) / ctl.setPage(name, now)
 *   ctl.pointerDown(x, y, zone, barRect, now) / pointerMove(x, y, now) / pointerUp(x, y, now)
 *   ctl.tick(now)                    // call every ~100 ms (timers)
 *   ctl.takeCommands() -> [protocol messages to send]
 *   ctl.render(now) -> render model
 *
 * Exposed on window.CTP in the browser and module.exports in node.
 */
(function (root, factory) {
  'use strict';
  var api = factory();
  if (typeof module === 'object' && module && module.exports) {
    module.exports = api;
  }
  if (root) {
    var ns = root.CTP || {};
    for (var k in api) {
      if (Object.prototype.hasOwnProperty.call(api, k)) ns[k] = api[k];
    }
    root.CTP = ns;
  }
})(typeof window !== 'undefined' ? window : null, function () {
  'use strict';

  var DEFAULT_CONFIG = {
    volumeStep: 2,
    seekStepMs: 5000,
    longPressMs: 600,
    autoClockMs: 30000,
    dimMs: 600000,
    seekIdleMs: 5000
  };

  var VOLUME_OVERLAY_MS = 1500;
  var TOAST_MS = 2000;
  var SEEK_THROTTLE_MS = 150;
  var SEEK_HOLD_MS = 1500;      // keep optimistic position after a seek this long
  var VOLUME_PENDING_TTL_MS = 4000; // safety net if an ack never arrives

  var PAGES = ['nowplaying', 'lyrics', 'stats'];
  var PAGE_TOPICS = { nowplaying: [], lyrics: ['lyrics'], stats: ['stats'] };

  var SWIPE_MIN_PX = 60;
  var SWIPE_MAX_MS = 600;
  var SWIPE_MAX_SLOPE = 0.6;    // |dy| must be ≤ 0.6·|dx| ("mostly horizontal")
  var TAP_MAX_MOVE_PX = 20;
  var DRAG_LOCK_PX = 12;        // movement before a gesture locks to an axis
  var DRAG_COMMIT_FRAC = 0.3;   // slow drags past 30 % of the width also change page
  var STAGE_WIDTH = 800;
  var LYRICS_LEAD_MS = 250;     // start the glide early so the line is centred when sung
  var SCROLL_RESUME_MS = 4000;  // manual lyric scroll → resume auto-follow after this idle time
  var MOMENTUM_FRICTION = 0.95; // velocity kept per 60 Hz frame-equivalent
  var MOMENTUM_LAMBDA = -Math.log(MOMENTUM_FRICTION) / (1000 / 60); // per ms (time-based decay)
  var MOMENTUM_MIN_V = 0.02;    // px/ms: below this momentum stops
  var MOMENTUM_MAX_V = 4;       // px/ms cap on fling velocity
  var VELOCITY_WINDOW_MS = 100; // release velocity from the last 100 ms of movement
  var VELOCITY_STALE_MS = 80;   // finger still for this long before release → no fling
  var RUBBER_BAND = 0.35;       // drag resistance past the first/last line
  var SEEK_TAP_BACKOFF_MS = 200;
  var ARM_TIMEOUT_MS = 3000;    // armed seekbar disarms this long after the last touch ends
  var STATS_HISTORY = 60;

  // Knob direction. Flip KNOB_SIGN to -1 if clockwise turns out to be DOWN on hardware.
  var KNOB_SIGN = 1;
  var UP = 1;
  var DOWN = -1;

  /** DeskThing direction rule. Returns +1 (UP), -1 (DOWN) or 0 (no movement). */
  function wheelDirection(deltaX, deltaY) {
    var dx = Number(deltaX) || 0;
    var dy = Number(deltaY) || 0;
    if (dx === 0 && dy === 0) return 0;
    var dir;
    if (Math.abs(dx) > Math.abs(dy)) {
      dir = dx > 0 ? UP : DOWN;
    } else {
      dir = dy > 0 ? DOWN : UP;
    }
    return dir * KNOB_SIGN;
  }

  /**
   * Classify a finished gesture. Returns +1 (swipe left → next page),
   * -1 (swipe right → previous page) or 0 (not a swipe).
   */
  function classifySwipe(dx, dy, dtMs) {
    var ax = Math.abs(dx);
    var ay = Math.abs(dy);
    if (ax < SWIPE_MIN_PX) return 0;
    if (dtMs >= SWIPE_MAX_MS) return 0;
    if (ay > ax * SWIPE_MAX_SLOPE) return 0;
    return dx < 0 ? 1 : -1;
  }

  /**
   * Decide what a released horizontal page drag does: +1 next, -1 previous, 0 snap back.
   * Either a quick flick (classifySwipe) or a drag past DRAG_COMMIT_FRAC of the width.
   */
  function dragDecision(dx, dy, dtMs, width) {
    var sw = classifySwipe(dx, dy, dtMs);
    if (sw) return sw;
    var w = width || STAGE_WIDTH;
    if (Math.abs(dx) > w * DRAG_COMMIT_FRAC) return dx < 0 ? 1 : -1;
    return 0;
  }

  /**
   * Axis lock for a gesture in progress: 'x' once horizontal movement passes
   * DRAG_LOCK_PX and dominates, 'y' if vertical movement wins first, else null.
   */
  function dragAxis(dx, dy) {
    var ax = Math.abs(dx);
    var ay = Math.abs(dy);
    if (ax >= DRAG_LOCK_PX && ay < ax) return 'x';
    if (ay >= DRAG_LOCK_PX && ay >= ax) return 'y';
    return null;
  }

  /**
   * Armed-seekbar scrub: relative and live. A full stage width of finger travel
   * ≈ the whole track. Returns the clamped target position.
   */
  function scrubTarget(fromMs, dx, lengthMs, width) {
    var w = width || STAGE_WIDTH;
    return clamp(fromMs + dx / w * lengthMs, 0, lengthMs);
  }

  /** Direction to slide from page `from` to page `to` (+1 = content moves left). */
  function pageDirection(from, to, pages) {
    var list = pages || PAGES;
    var n = list.length;
    var d = ((list.indexOf(to) - list.indexOf(from)) % n + n) % n;
    if (d === 0) return 0;
    return d <= n / 2 ? 1 : -1;
  }

  /** Page next to `page` in direction dir (wrapping) within `pages` (default: all pages). */
  function neighborPage(page, dir, pages) {
    var list = pages || PAGES;
    var n = list.length;
    var i = list.indexOf(page);
    if (i < 0) return list[0];
    return list[((i + (dir > 0 ? 1 : -1)) % n + n) % n];
  }

  /**
   * Enabled pages from hello.config.pages, in canonical order. Unknown names are ignored,
   * nowplaying is always kept; anything unusable → all pages (older servers send no list).
   */
  function normalizePages(list) {
    if (!Array.isArray(list)) return PAGES.slice();
    var out = [];
    for (var i = 0; i < PAGES.length; i++) {
      if (PAGES[i] === 'nowplaying' || list.indexOf(PAGES[i]) >= 0) out.push(PAGES[i]);
    }
    return out;
  }

  /** Current lyric index with the glide lead applied (line is centred as it's sung). */
  function lyricsIndexAt(lines, posMs) {
    return lyricsIndex(lines, posMs + LYRICS_LEAD_MS);
  }

  var HANDLED_CODES = {
    Digit1: true, Digit2: true, Digit3: true, Digit4: true,
    KeyM: true, Enter: true, Escape: true
  };
  // Keys that have a long-press action: their short action fires on keyup.
  // Keys without one fire on keydown (lower latency).
  var LONG_ACTION = { Enter: 'seek', Digit2: 'mute', Digit1: 'macro', Digit3: 'macro', Digit4: 'macro' };
  var MACRO_SLOT = { Digit1: 1, Digit3: 3, Digit4: 4 };

  var MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July',
    'August', 'September', 'October', 'November', 'December'];
  var DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];

  function clamp(v, lo, hi) {
    return v < lo ? lo : (v > hi ? hi : v);
  }

  function pad2(n) {
    return n < 10 ? '0' + n : String(n);
  }

  function isNum(v) {
    return typeof v === 'number' && isFinite(v);
  }

  /** ms → "m:ss" (or "h:mm:ss" for ≥ 1 h). */
  function formatDuration(ms) {
    if (typeof ms !== 'number' || !isFinite(ms) || ms < 0) ms = 0;
    var total = Math.floor(ms / 1000);
    var h = Math.floor(total / 3600);
    var m = Math.floor((total % 3600) / 60);
    var s = total % 60;
    if (h > 0) return h + ':' + pad2(m) + ':' + pad2(s);
    return m + ':' + pad2(s);
  }

  /**
   * Break an epoch ms into calendar fields. If tzOffsetMin (minutes east of UTC)
   * is a number, use it; otherwise use the browser's local time zone.
   */
  function dateParts(ms, tzOffsetMin) {
    var d;
    if (typeof tzOffsetMin === 'number' && isFinite(tzOffsetMin)) {
      d = new Date(ms + tzOffsetMin * 60000);
      return { h: d.getUTCHours(), m: d.getUTCMinutes(), dow: d.getUTCDay(),
        day: d.getUTCDate(), month: d.getUTCMonth(), year: d.getUTCFullYear() };
    }
    d = new Date(ms);
    return { h: d.getHours(), m: d.getMinutes(), dow: d.getDay(),
      day: d.getDate(), month: d.getMonth(), year: d.getFullYear() };
  }

  /** 12-hour clock, e.g. "3:07 PM". */
  function formatClock(ms, tzOffsetMin) {
    var p = dateParts(ms, tzOffsetMin);
    var h12 = p.h % 12;
    if (h12 === 0) h12 = 12;
    return h12 + ':' + pad2(p.m) + ' ' + (p.h < 12 ? 'AM' : 'PM');
  }

  /** e.g. "Wednesday, December 16". */
  function formatDate(ms, tzOffsetMin) {
    var p = dateParts(ms, tzOffsetMin);
    return DAYS[p.dow] + ', ' + MONTHS[p.month] + ' ' + p.day;
  }

  // ------------------------------------------------------------ stats helpers

  /** "37%" / "—". */
  function formatPct(v) {
    return isNum(v) ? Math.round(v) + '%' : '—';
  }

  /** "54°C" / "—". */
  function formatTemp(v) {
    return isNum(v) ? Math.round(v) + '°C' : '—';
  }

  /** MiB → "5.0 GB" (one decimal below 100 GB, integer above) / "—". */
  function formatGb(mb) {
    if (!isNum(mb)) return '—';
    var gb = mb / 1024;
    return (gb < 100 ? gb.toFixed(1) : String(Math.round(gb))) + ' GB';
  }

  /** Fixed-size ring buffer of samples (numbers or null). */
  function createRing(size) {
    var buf = [];
    return {
      push: function (v) {
        buf.push(isNum(v) ? v : null);
        if (buf.length > size) buf.shift();
      },
      values: function () { return buf.slice(); },
      clear: function () { buf = []; },
      size: size
    };
  }

  /**
   * SVG polyline "points" for a sparkline. Newest sample at the right edge,
   * `capacity` samples span the full width. Null samples are skipped.
   * If min/max are not numbers they are derived from the data (with padding).
   */
  function sparkPoints(values, width, height, min, max, capacity) {
    var cap = capacity || STATS_HISTORY;
    var nums = [];
    var i;
    for (i = 0; i < values.length; i++) if (isNum(values[i])) nums.push(values[i]);
    if (!nums.length) return '';
    var lo = isNum(min) ? min : Math.min.apply(null, nums) - 2;
    var hi = isNum(max) ? max : Math.max.apply(null, nums) + 2;
    if (hi - lo < 1e-9) hi = lo + 1;
    var step = cap > 1 ? width / (cap - 1) : 0;
    var n = values.length;
    var pts = [];
    for (i = 0; i < n; i++) {
      var v = values[i];
      if (!isNum(v)) continue;
      var x = width - (n - 1 - i) * step;
      var y = height - (clamp(v, lo, hi) - lo) / (hi - lo) * height;
      pts.push(Math.round(x * 10) / 10 + ',' + Math.round(y * 10) / 10);
    }
    return pts.join(' ');
  }

  // ------------------------------------------------------------ lyrics helpers

  /**
   * Normalize state.volume. Older servers send only {level, muted}: treat as system.
   * target 'player' carries playerId/name/iconUrl; anything else is the system sink.
   */
  function normalizeVolume(v, prevLevel) {
    var player = v && v.target === 'player';
    var name = player && typeof v.name === 'string' && v.name ? v.name : (player ? 'Player' : 'System');
    return {
      level: v && typeof v.level === 'number' ? v.level : (typeof prevLevel === 'number' ? prevLevel : 0),
      muted: !!(v && v.muted),
      target: player ? 'player' : 'system',
      playerId: player && typeof v.playerId === 'string' ? v.playerId : null,
      name: name,
      iconUrl: player && typeof v.iconUrl === 'string' && v.iconUrl ? v.iconUrl : null
    };
  }

  // ------------------------------------------------------------ lyric scroll helpers
  //
  // Column offset y = translateY of the lyric column inside its viewport.
  // geom: {centerY, top, left, width, height, tops[], heights[]} in px; tops/heights
  // are the stable layout boxes of each line inside the column (scale() never changes them).

  /** Column offset that centres line i. */
  function centerOffset(geom, i) {
    var k = clamp(i < 0 ? 0 : i, 0, geom.tops.length - 1);
    return geom.centerY - (geom.tops[k] + geom.heights[k] / 2);
  }

  /** Allowed column offsets: first line no lower than centre, last line no higher. */
  function scrollBounds(geom) {
    return { min: centerOffset(geom, geom.tops.length - 1), max: centerOffset(geom, 0) };
  }

  /** Resistance past the bounds while dragging. */
  function rubberBand(y, b) {
    if (y > b.max) return b.max + (y - b.max) * RUBBER_BAND;
    if (y < b.min) return b.min + (y - b.min) * RUBBER_BAND;
    return y;
  }

  /** Exponential-decay momentum, closed form (frame-rate independent). */
  function momentumAt(y0, v0, dtMs) {
    var t = dtMs > 0 ? dtMs : 0;
    var e = Math.exp(-MOMENTUM_LAMBDA * t);
    return { y: y0 + v0 * (1 - e) / MOMENTUM_LAMBDA, v: v0 * e };
  }

  /** Time until a fling at v0 decays below MOMENTUM_MIN_V. */
  function momentumDuration(v0) {
    var a = Math.abs(v0);
    if (a <= MOMENTUM_MIN_V) return 0;
    return Math.log(a / MOMENTUM_MIN_V) / MOMENTUM_LAMBDA;
  }

  /** Release velocity (px/ms) from recent {t, y} samples; 0 if the finger had stopped. */
  function releaseVelocity(samples, now) {
    if (!samples || samples.length < 2) return 0;
    var last = samples[samples.length - 1];
    if (now - last.t > VELOCITY_STALE_MS) return 0;
    var first = null;
    for (var i = samples.length - 1; i >= 0; i--) {
      if (last.t - samples[i].t > VELOCITY_WINDOW_MS) break;
      first = samples[i];
    }
    if (!first || first === last || last.t === first.t) return 0;
    return clamp((last.y - first.y) / (last.t - first.t), -MOMENTUM_MAX_V, MOMENTUM_MAX_V);
  }

  /** Line whose layout box contains viewport-relative y, given column offset; -1 if none. */
  function lineAtY(geom, colY, yInViewport) {
    var cy = yInViewport - colY; // column coordinates
    var tops = geom.tops;
    var lo = 0;
    var hi = tops.length - 1;
    while (lo <= hi) {
      var mid = (lo + hi) >> 1;
      if (cy < tops[mid]) hi = mid - 1;
      else if (cy >= tops[mid] + geom.heights[mid]) lo = mid + 1;
      else return mid;
    }
    return -1;
  }

  /** "<player id>|<title>|<artist>" as the server builds it. */
  function trackKeyOf(p) {
    if (!p) return null;
    function s(v) { return v === null || v === undefined ? '' : String(v); }
    return s(p.id) + '|' + s(p.title) + '|' + s(p.artist);
  }

  /** Index of the last line with t ≤ posMs (lines sorted by t); -1 before the first. */
  function lyricsIndex(lines, posMs) {
    if (!lines || !lines.length) return -1;
    var lo = 0;
    var hi = lines.length - 1;
    var ans = -1;
    while (lo <= hi) {
      var mid = (lo + hi) >> 1;
      if (lines[mid].t <= posMs) {
        ans = mid;
        lo = mid + 1;
      } else {
        hi = mid - 1;
      }
    }
    return ans;
  }

  var STATS_OFF = { version: -1, sample: null, hist: { cpu: [], cpuTemp: [], gpu: [], ram: [] } };

  var LYRICS_STATUS_TEXT = {
    loading: 'Loading lyrics…',
    none: 'No synced lyrics',
    error: 'Couldn’t load lyrics',
    noplayer: 'Nothing playing',
    disabled: 'Lyrics are turned off'
  };

  function copyPlayer(p) {
    if (!p) return null;
    var out = {};
    for (var k in p) {
      if (Object.prototype.hasOwnProperty.call(p, k)) out[k] = p[k];
    }
    return out;
  }

  function mergeConfig(base, extra) {
    var out = {};
    var k;
    for (k in base) out[k] = base[k];
    if (extra) {
      for (k in extra) {
        if (Object.prototype.hasOwnProperty.call(extra, k) && typeof extra[k] === 'number') {
          out[k] = extra[k];
        }
      }
    }
    return out;
  }

  function createControls(opts) {
    opts = opts || {};
    var t0 = typeof opts.now === 'number' ? opts.now : 0;

    var cfg = mergeConfig(DEFAULT_CONFIG, opts.config);
    var device = !!opts.device;
    var connected = false;
    var offlineSince = t0;
    var lastStateAt = t0;
    var offset = typeof opts.timeOffset === 'number' && isFinite(opts.timeOffset) ? opts.timeOffset : 0;
    var tzOffsetMin = typeof opts.tzOffsetMinutes === 'number' && isFinite(opts.tzOffsetMinutes) ? opts.tzOffsetMinutes : null;

    var hasState = false;
    // level/muted are of the knob's current target (the player's stream, or the system sink)
    var volume = { level: 0, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null };
    var volumeAck = 0;
    var players = [];
    var pinned = null;
    var player = null; // local copy; position may be optimistic during/after seek
    var mic = null;    // {present, muted, name} | null

    var resume = (device && opts.resume) || {};
    var page = PAGES.indexOf(resume.page) >= 0 ? resume.page : 'nowplaying';
    var pages = PAGES.slice(); // enabled pages (hello.config.pages)
    var pageDir = 1;
    var lyricsOff = false;
    var clockAuto = resume.clockAuto === true;
    var dimmed = resume.dimmed === true;
    var notPlayingSince = t0;
    var lastInputAt = t0;

    var held = {};        // code -> {downAt, fired}
    var seek = null;      // knob seek mode: {entryPos, lastDetentAt, playerId, title}
    var scrub = null;     // armed-seekbar scrub in progress: {from} (extrapolated position at touch start)
    var armed = false;    // seekbar armed by a tap: horizontal swipes anywhere scrub instead of paging
    var armTouchEndAt = 0;
    var seekOut = { target: 0, pending: false, lastSentAt: -Infinity, lastSentMs: null }; // throttled seek_to sender
    var positionHoldUntil = -Infinity;
    var gesture = null;   // {x0, y0, t0, x, y, zone, swallow}

    var pendingVol = [];  // [{id, steps, at}]
    var nextVolId = 1;
    var volumeShownAt = -Infinity;
    var toast = null;     // {text, at, kind}
    var awaitingCycle = false;

    var lyGeom = null;      // lyric layout from the app: {key, centerY, top, left, width, height, tops, heights}
    // Manual lyric scroll. mode: 'follow' (auto) | 'drag' | 'momentum' | 'idle' (held, waiting to resume)
    var lsc = { mode: 'follow', y: 0, from: 0, v0: 0, t0: 0, samples: [], lastAt: 0, selected: null };

    var lyricsByKey = {};   // trackKey -> {status, lines}
    var lyricsKeys = [];    // insertion order, small LRU

    var stats = null;       // last sample
    var statsVersion = 0;
    var hist = {
      cpu: createRing(STATS_HISTORY),
      cpuTemp: createRing(STATS_HISTORY),
      gpu: createRing(STATS_HISTORY),
      ram: createRing(STATS_HISTORY)
    };

    var outbox = [];

    // ---------------------------------------------------------------- helpers

    function emit(cmd) {
      if (!connected) return false;
      outbox.push(cmd);
      return true;
    }

    function serverNow(now) {
      return now + offset;
    }

    function isPlaying() {
      return !!(player && player.status === 'Playing');
    }

    function positionMs(now) {
      if (!player) return 0;
      var p = typeof player.positionMs === 'number' ? player.positionMs : 0;
      if (player.status === 'Playing' && typeof player.positionAt === 'number') {
        var rate = typeof player.rate === 'number' ? player.rate : 1;
        p += (serverNow(now) - player.positionAt) * rate;
      }
      if (p < 0) p = 0;
      if (typeof player.lengthMs === 'number' && player.lengthMs > 0 && p > player.lengthMs) {
        p = player.lengthMs;
      }
      return p;
    }

    function setLocalPosition(pos, now) {
      if (!player) return;
      player.positionMs = pos;
      player.positionAt = serverNow(now);
    }

    function updateOffset(msg, now) {
      if (msg && typeof msg.serverTime === 'number' && isFinite(msg.serverTime)) {
        offset = msg.serverTime - now;
      }
      if (msg && typeof msg.tzOffsetMinutes === 'number') {
        tzOffsetMin = msg.tzOffsetMinutes;
      }
    }

    function setDimmed(v) {
      if (dimmed === v) return;
      dimmed = v;
      if (device) emit({ type: 'backlight', on: !v });
    }

    function volumeDisplay() {
      // Replay pending (unacked) steps on top of the server level, clamping per
      // step exactly like the server does (wpctl -l 1.0 caps at 100, floor 0).
      var lvl = volume.level;
      var muted = volume.muted;
      for (var i = 0; i < pendingVol.length; i++) {
        var s = pendingVol[i].steps;
        lvl = clamp(lvl + s * cfg.volumeStep, 0, 100);
        if (s > 0) muted = false; // turning up while muted unmutes
      }
      return { level: Math.round(lvl), muted: muted };
    }

    function volumeVisible(now) {
      return now - volumeShownAt < VOLUME_OVERLAY_MS;
    }

    function playerName(id) {
      for (var i = 0; i < players.length; i++) {
        if (players[i].id === id) return players[i].name || players[i].id;
      }
      return null;
    }

    function predictNextPlayer() {
      if (!players.length) return null;
      var cur = pinned || (player ? player.id : null);
      var idx = -1;
      for (var i = 0; i < players.length; i++) {
        if (players[i].id === cur) { idx = i; break; }
      }
      return players[(idx + 1) % players.length];
    }

    function showToast(text, now, kind) {
      toast = { text: text, at: now, kind: kind || 'info' };
    }

    function currentView() {
      if (clockAuto) return 'clock';
      if (page === 'nowplaying') return player ? 'nowplaying' : 'clock';
      return page;
    }

    // ------------------------------------------------------------ wake / pages

    /** Registers input; returns true if this input was consumed as wake-only. */
    function wakeIfNeeded(now) {
      lastInputAt = now;
      var woke = false;
      if (dimmed) {
        setDimmed(false);
        woke = true;
      }
      if (clockAuto) {
        clockAuto = false; // auto-clock only ever covers the nowplaying page
        woke = true;
      }
      return woke;
    }

    function onPlaybackStart(now) {
      notPlayingSince = null;
      clockAuto = false;
      if (dimmed) setDimmed(false);
    }

    function sendSubscription() {
      emit({ type: 'subscribe', topics: PAGE_TOPICS[page].slice() });
    }

    // ------------------------------------------------------------ lyric scroll

    function resetScroll() {
      lsc.mode = 'follow';
      lsc.selected = null;
      lsc.samples = [];
    }

    function currentLyricLines() {
      if (!player) return null;
      var e = lyricsByKey[trackKeyOf(player)];
      return e && e.status === 'ok' && e.lines.length ? e.lines : null;
    }

    /** Scrolling/tapping lyrics is possible: lyrics page showing synced lines we have geometry for. */
    function lyricsReady() {
      if (page !== 'lyrics' || currentView() !== 'lyrics' || !lyGeom) return false;
      var lines = currentLyricLines();
      return !!(lines && lyGeom.key === trackKeyOf(player) && lyGeom.tops.length === lines.length);
    }

    function followOffset(now) {
      return centerOffset(lyGeom, lyricsIndexAt(currentLyricLines(), positionMs(now)));
    }

    /** Momentum position at `now`, hard-clamped; {y, done, at} (at = when it stopped). */
    function momentumState(now) {
      var b = scrollBounds(lyGeom);
      var dur = momentumDuration(lsc.v0);
      var t = Math.min(now - lsc.t0, dur);
      var m = momentumAt(lsc.from, lsc.v0, t);
      if (m.y > b.max || m.y < b.min) return { y: clamp(m.y, b.min, b.max), done: true, at: now };
      return { y: m.y, done: now - lsc.t0 >= dur, at: lsc.t0 + dur };
    }

    /** Column offset currently displayed (follow target or manual position). */
    function scrollOffset(now) {
      if (lsc.mode === 'follow') return followOffset(now);
      if (lsc.mode === 'momentum') return momentumState(now).y;
      return lsc.y;
    }

    /** State transitions that depend only on time: momentum end, 4 s resume. */
    function advanceScroll(now) {
      if (lsc.mode === 'follow') return;
      if (!lyricsReady()) { resetScroll(); return; }
      if (lsc.mode === 'momentum') {
        var m = momentumState(now);
        if (m.done) {
          lsc.mode = 'idle';
          lsc.y = m.y;
          lsc.lastAt = m.at;
        }
      }
      if (lsc.mode === 'idle' && !gesture && now - lsc.lastAt >= SCROLL_RESUME_MS) resetScroll();
    }

    function lyricsDragMove(now) {
      if (lsc.mode !== 'drag') {
        lsc.from = scrollOffset(now); // grab the column where it is (follow target / momentum / held)
        lsc.mode = 'drag';
        lsc.samples = [];
      }
      var raw = lsc.from + (gesture.y - gesture.y0); // content stays under the finger
      lsc.samples.push({ t: now, y: raw });
      if (lsc.samples.length > 12) lsc.samples.shift();
      lsc.y = rubberBand(raw, scrollBounds(lyGeom));
      lsc.lastAt = now;
    }

    function lyricsDragEnd(now) {
      var b = scrollBounds(lyGeom);
      var v = releaseVelocity(lsc.samples, now);
      lsc.samples = [];
      lsc.lastAt = now;
      if (lsc.y > b.max || lsc.y < b.min) {
        lsc.y = clamp(lsc.y, b.min, b.max); // ease back (app animates the snap)
        lsc.mode = 'idle';
      } else if (Math.abs(v) > MOMENTUM_MIN_V) {
        lsc.mode = 'momentum';
        lsc.from = lsc.y;
        lsc.v0 = v;
        lsc.t0 = now;
      } else {
        lsc.mode = 'idle';
      }
    }

    function lyricTap(g, now) {
      if (g.stopTap) return 'momentum-stop'; // a touch that stopped momentum never selects
      if (!lyricsReady()) return null;
      var vx = g.x - lyGeom.left;
      var vy = g.y - lyGeom.top;
      if (vx < 0 || vx > lyGeom.width || vy < 0 || vy > lyGeom.height) return null;
      if (!canSeekNow()) {
        showToast('Can\u2019t seek in this player', now);
        lsc.selected = null;
        return 'tap-noseek';
      }
      var colY = scrollOffset(now);
      var i = lineAtY(lyGeom, colY, vy);
      lsc.lastAt = now;
      if (i < 0) {
        lsc.selected = null;
        return 'tap-none';
      }
      if (lsc.selected === i) {
        var lines = currentLyricLines();
        var target = clamp(lines[i].t - SEEK_TAP_BACKOFF_MS, 0, player.lengthMs);
        queueSeek(target, now);
        flushSeekOut(now, true);
        resetScroll(); // glide to the line we just jumped to
        return 'tap-seek';
      }
      if (lsc.mode === 'follow') {
        lsc.y = colY; // hold the column still while a line is selected
        lsc.mode = 'idle';
      } else if (lsc.mode === 'momentum') {
        lsc.y = colY;
        lsc.mode = 'idle';
      }
      lsc.selected = i;
      return 'tap-select';
    }

    /** App → controls: stable lyric layout (once per track, and on resize / font load). */
    function setLyricsGeometry(key, geom) {
      if (!geom || !geom.tops || !geom.tops.length) { lyGeom = null; resetScroll(); return; }
      if (!lyGeom || lyGeom.key !== key) resetScroll();
      lyGeom = {
        key: key, centerY: geom.centerY, top: geom.top, left: geom.left,
        width: geom.width, height: geom.height,
        tops: geom.tops.slice(), heights: geom.heights.slice()
      };
    }

    /** Per-frame momentum driver for the app's rAF loop: {mode, y}. */
    function scrollFrame(now) {
      advanceScroll(now);
      if (!lyricsReady()) return { mode: 'follow', y: null };
      return { mode: lsc.mode, y: scrollOffset(now) };
    }

    /** quiet: don't send the subscription (caller sends it). dir: slide direction hint. */
    function goPage(name, now, quiet, dir) {
      if (pages.indexOf(name) < 0) return false;
      clockAuto = false;
      if (name === page) return false;
      pageDir = dir || pageDirection(page, name, pages) || 1;
      if (seek) exitSeek('keep', now);
      if (scrub) endScrub(now);
      page = name;
      resetScroll();
      if (armed) disarm(now);
      if (page === 'stats') {
        hist.cpu.clear(); hist.cpuTemp.clear(); hist.gpu.clear(); hist.ram.clear();
        stats = null;
        statsVersion++;
      }
      if (!quiet) sendSubscription();
      return true;
    }

    function stepPage(dir, now) {
      if (pages.length < 2) return;
      goPage(neighborPage(page, dir, pages), now, false, dir > 0 ? 1 : -1);
    }

    /** Apply the enabled page list; leaving a disabled page goes to nowplaying. */
    function setPages(list, now, quiet) {
      pages = normalizePages(list);
      if (pages.indexOf(page) < 0) goPage('nowplaying', now, quiet);
    }

    // ------------------------------------------------------------------ seek

    function canSeekNow() {
      return !!(player && player.canSeek && typeof player.lengthMs === 'number' && player.lengthMs > 0);
    }

    function flushSeekOut(now, force) {
      if (!seekOut.pending) return;
      if (!force && now - seekOut.lastSentAt < SEEK_THROTTLE_MS) return;
      var ms = Math.round(seekOut.target);
      seekOut.pending = false;
      if (ms === seekOut.lastSentMs && now - seekOut.lastSentAt < SEEK_HOLD_MS) return; // identical repeat
      seekOut.lastSentMs = ms;
      emit({ type: 'seek_to', position_ms: ms });
      seekOut.lastSentAt = now;
      positionHoldUntil = now + SEEK_HOLD_MS;
    }

    function queueSeek(target, now) {
      seekOut.target = target;
      seekOut.pending = true;
      setLocalPosition(target, now);
      positionHoldUntil = now + SEEK_HOLD_MS;
      flushSeekOut(now, false);
    }

    function enterSeek(now) {
      if (!canSeekNow()) {
        showToast('Seeking not available', now);
        return false;
      }
      var pos = positionMs(now);
      setLocalPosition(pos, now);
      seek = { entryPos: pos, lastDetentAt: now, playerId: player.id, title: player.title };
      if (armed) disarm(now); // knob seek mode and the armed bar are independent; seek mode wins
      return true;
    }

    function seekStep(dir, now) {
      var cur = positionMs(now);
      seek.lastDetentAt = now;
      queueSeek(clamp(cur + dir * cfg.seekStepMs, 0, player.lengthMs), now);
    }

    /** mode: 'keep' (flush pending target) | 'revert' (seek back to entry) | 'drop' (no send). */
    function exitSeek(mode, now) {
      if (!seek) return;
      if (mode === 'revert') {
        seekOut.pending = false;
        emit({ type: 'seek_to', position_ms: Math.round(seek.entryPos) });
        seekOut.lastSentMs = Math.round(seek.entryPos);
        seekOut.lastSentAt = now;
        setLocalPosition(seek.entryPos, now);
        positionHoldUntil = now + SEEK_HOLD_MS;
      } else if (mode === 'keep') {
        flushSeekOut(now, true);
      } else {
        seekOut.pending = false;
      }
      seek = null;
    }

    function scrubTo(x, now) {
      if (!scrub || !gesture || !canSeekNow()) return;
      queueSeek(scrubTarget(scrub.from, x - gesture.x0, player.lengthMs, STAGE_WIDTH), now);
      if (seek) seek.lastDetentAt = now;
    }

    function endScrub(now) {
      if (!scrub) return;
      scrub = null;
      flushSeekOut(now, true);
    }

    function arm(now) {
      armed = true;
      armTouchEndAt = now;
    }

    function disarm(now) {
      armed = false;
      if (scrub) endScrub(now);
    }

    // --------------------------------------------------------------- actions

    function doShort(code, now) {
      switch (code) {
        case 'Enter':
        case 'Digit2':
          emit({ type: 'play_pause' });
          break;
        case 'Digit1':
          emit({ type: 'previous' });
          break;
        case 'Digit3':
          emit({ type: 'next' });
          break;
        case 'Digit4': {
          emit({ type: 'cycle_player' });
          var nxt = predictNextPlayer();
          showToast(nxt ? (nxt.name || nxt.id) : 'No players', now);
          awaitingCycle = !!nxt;
          break;
        }
        case 'KeyM':
          emit({ type: 'mic_toggle' });
          break;
        case 'Escape':
          if (armed) disarm(now);
          goPage('nowplaying', now);
          break;
        default:
          break;
      }
    }

    function doLong(code, now) {
      if (code === 'Enter') {
        if (currentView() === 'nowplaying') enterSeek(now); // seek mode only from nowplaying
      } else if (code === 'Digit2') {
        emit({ type: 'mute_toggle' });
        volumeShownAt = now;
      } else if (MACRO_SLOT[code]) {
        emit({ type: 'macro', slot: MACRO_SLOT[code] });
      }
    }

    function volumeStep(dir, now) {
      volumeShownAt = now;
      if (!connected) return;
      var id = nextVolId++;
      pendingVol.push({ id: id, steps: dir, at: now });
      emit({ type: 'volume_step', id: id, steps: dir });
    }

    // ------------------------------------------------------------- inputs

    function keyDown(code, repeat, now) {
      if (!HANDLED_CODES[code]) return false;
      if (repeat || held[code]) return true;

      if (wakeIfNeeded(now)) {
        held[code] = { downAt: now, fired: true }; // swallow the rest of this press
        return true;
      }

      if (seek) {
        if (code === 'Enter') {
          exitSeek('keep', now);
          held[code] = { downAt: now, fired: true };
          return true;
        }
        if (code === 'Escape') {
          exitSeek('revert', now);
          held[code] = { downAt: now, fired: true };
          return true;
        }
        exitSeek('keep', now); // any other button leaves seek mode, then acts normally
      }

      if (LONG_ACTION[code]) {
        held[code] = { downAt: now, fired: false };
      } else {
        held[code] = { downAt: now, fired: true };
        doShort(code, now);
      }
      return true;
    }

    function keyUp(code, now) {
      if (!HANDLED_CODES[code]) return false;
      var h = held[code];
      delete held[code];
      if (!h || h.fired) return true;
      if (now - h.downAt >= cfg.longPressMs) {
        doLong(code, now);
      } else {
        doShort(code, now);
      }
      return true;
    }

    function knob(dir, now) {
      if (dir !== UP && dir !== DOWN) return false;
      if (wakeIfNeeded(now)) return true;
      if (seek) {
        seekStep(dir, now);
        return true;
      }
      volumeStep(dir, now);
      return true;
    }

    function wheel(deltaX, deltaY, now) {
      var dir = wheelDirection(deltaX, deltaY);
      if (!dir) return false;
      return knob(dir, now);
    }

    /** Preview keys (PageUp/PageDown, [ ]) — same wake semantics as buttons. */
    function pageStep(dir, now) {
      if (wakeIfNeeded(now)) return true;
      stepPage(dir > 0 ? 1 : -1, now);
      return true;
    }

    function setPage(name, now) {
      if (wakeIfNeeded(now)) return true;
      return goPage(name, now);
    }

    /**
     * Touch / mouse press. x, y in stage pixels. zone is what the app hit-tested:
     * 'art' | 'progress' | 'volume' | null. barRect {left, width} (stage px) is
     * required for 'progress'.
     */
    function pointerDown(x, y, zone, barRect, now) {
      gesture = { x0: x, y0: y, t0: now, x: x, y: y, zone: zone || null, swallow: false, axis: null };
      if (wakeIfNeeded(now)) {
        gesture.swallow = true;
        return true;
      }
      if (lsc.mode === 'momentum' && lyricsReady()) {
        // like iOS: a touch during momentum just stops it (and never counts as a tap)
        lsc.y = scrollOffset(now);
        lsc.mode = 'idle';
        gesture.stopTap = true;
      }
      if (lsc.mode !== 'follow') lsc.lastAt = now;
      if (armed && currentView() === 'nowplaying' && canSeekNow()) {
        gesture.armed = true;
        gesture.scrubFrom = positionMs(now); // relative scrub starts from where playback is now
      }
      return true;
    }

    function pointerMove(x, y, now) {
      if (!gesture) return false;
      gesture.x = x;
      gesture.y = y;
      if (gesture.swallow) return true;
      lastInputAt = now;
      if (!gesture.axis) gesture.axis = dragAxis(x - gesture.x0, y - gesture.y0);
      if (gesture.armed) {
        // armed seekbar: horizontal = scrub (never a page drag), vertical = nothing
        if (gesture.axis === 'x') {
          if (!scrub) scrub = { from: gesture.scrubFrom };
          scrubTo(x, now);
        }
        return true;
      }
      if (gesture.axis === 'y' && lyricsReady()) lyricsDragMove(now);
      return true;
    }

    /**
     * Returns the action taken: 'swipe-next' | 'swipe-prev' | 'drag-cancel' |
     * 'tap-art' | 'tap-volume' | 'arm' | 'disarm' | 'tap-noseek' | 'scrub' |
     * 'lyrics-scroll' | 'tap-select' | 'tap-seek' | 'tap-none' | 'momentum-stop' | null.
     */
    function pointerUp(x, y, now) {
      var g = gesture;
      gesture = null;
      if (!g) return null;
      if (typeof x === 'number') { g.x = x; g.y = y; }
      if (g.swallow) return null;
      lastInputAt = now;
      var dx = g.x - g.x0;
      var dy = g.y - g.y0;
      if (!g.axis) g.axis = dragAxis(dx, dy);
      var isTap = Math.abs(dx) <= TAP_MAX_MOVE_PX && Math.abs(dy) <= TAP_MAX_MOVE_PX && g.axis !== 'x';

      if (g.armed) {
        armTouchEndAt = now; // every touch restarts the 3 s disarm timer
        if (g.axis === 'x') {
          if (!scrub) scrub = { from: g.scrubFrom };
          gesture = g; // scrubTo reads the gesture origin
          scrubTo(g.x, now);
          gesture = null;
          endScrub(now);
          return 'scrub';
        }
        if (!isTap) return null;           // vertical while armed: nothing
        disarm(now);                       // any tap ONLY disarms — tapping the bar again toggles it off
        return 'disarm';
      }
      if (isTap && g.zone === 'progress' && currentView() === 'nowplaying') {
        if (!canSeekNow()) {
          showToast('Can\u2019t seek in this player', now);
          return 'tap-noseek';
        }
        arm(now);
        return 'arm';
      }
      if (g.axis === 'y') {
        if (lsc.mode === 'drag') {
          lyricsDragEnd(now);
          return 'lyrics-scroll';
        }
        return null;
      }
      var sw = 0;
      if (g.axis === 'x') sw = dragDecision(dx, dy, now - g.t0, STAGE_WIDTH);
      else if (!g.axis) sw = classifySwipe(dx, dy, now - g.t0); // no axis: tiny movement, never a swipe
      if (g.axis === 'x' && !sw) return 'drag-cancel'; // the app snaps the page back
      if (sw) {
        stepPage(sw, now);
        return sw > 0 ? 'swipe-next' : 'swipe-prev';
      }
      if (!isTap) return null;
      if (g.zone === 'volume' && volumeVisible(now)) {
        emit({ type: 'mute_toggle' });
        volumeShownAt = now;
        return 'tap-volume';
      }
      if (g.zone === 'art' && currentView() === 'nowplaying') {
        emit({ type: 'play_pause' });
        return 'tap-art';
      }
      if (currentView() === 'lyrics') return lyricTap(g, now);
      return null;
    }

    function pointerCancel(now) {
      var g = gesture;
      gesture = null;
      if (scrub) endScrub(now);
      if (g && g.armed) armTouchEndAt = now;
      if (g && lsc.mode === 'drag') lyricsDragEnd(now);
    }

    // ------------------------------------------------------------- timers

    function tick(now) {
      // Long presses fire at the threshold, without waiting for keyup.
      for (var code in held) {
        if (!Object.prototype.hasOwnProperty.call(held, code)) continue;
        var h = held[code];
        if (!h.fired && now - h.downAt >= cfg.longPressMs) {
          h.fired = true;
          doLong(code, now);
        }
      }

      flushSeekOut(now, false);
      advanceScroll(now);
      if (armed && !gesture && (now - armTouchEndAt >= ARM_TIMEOUT_MS || !canSeekNow() || page !== 'nowplaying')) {
        disarm(now);
      }
      if (seek && !scrub && now - seek.lastDetentAt >= cfg.seekIdleMs) exitSeek('keep', now);

      // Safety net: drop pending volume steps that were never acked.
      if (pendingVol.length && now - pendingVol[0].at > VOLUME_PENDING_TTL_MS) {
        var keep = [];
        for (var i = 0; i < pendingVol.length; i++) {
          if (now - pendingVol[i].at <= VOLUME_PENDING_TTL_MS) keep.push(pendingVol[i]);
        }
        pendingVol = keep;
      }

      if (!isPlaying()) {
        if (notPlayingSince === null) notPlayingSince = now;
        var idleFrom = Math.max(notPlayingSince, lastInputAt);
        if (page === 'nowplaying' && !clockAuto && !seek && !scrub && !gesture &&
            now - idleFrom >= cfg.autoClockMs) {
          clockAuto = true;
        }
        if (!dimmed && now - idleFrom >= cfg.dimMs) setDimmed(true);
      }
    }

    // ------------------------------------------------------------ messages

    function onHello(msg, now) {
      updateOffset(msg, now);
      lastStateAt = now;
      if (msg && msg.config) cfg = mergeConfig(cfg, msg.config);
      connected = true;
      pendingVol = []; // acks are per connection
      if (device) emit({ type: 'backlight', on: !dimmed });
      if (msg && msg.config) setPages(msg.config.pages, now, true); // older servers: all pages
      sendSubscription(); // the new connection starts with no topics
    }

    function onState(msg, now) {
      if (!msg) return;
      lastStateAt = now;
      updateOffset(msg, now);
      var before = hasState ? volumeDisplay() : null;

      var targetChanged = false;
      if (msg.volume) {
        var nv = normalizeVolume(msg.volume, volume.level);
        targetChanged = hasState && (nv.target !== volume.target || nv.playerId !== volume.playerId);
        // Unacked steps were relative to the old target's level: drop them all.
        if (targetChanged) pendingVol = [];
        volume = nv;
      }
      volumeAck = typeof msg.volumeAck === 'number' ? msg.volumeAck : 0;
      var keep = [];
      for (var i = 0; i < pendingVol.length; i++) {
        if (pendingVol[i].id > volumeAck) keep.push(pendingVol[i]);
      }
      pendingVol = keep;
      players = Array.isArray(msg.players) ? msg.players : [];
      pinned = msg.pinned || null;

      // Mic: toast on change (not on the first state we see).
      if (msg.mic && typeof msg.mic === 'object') {
        var nextMic = { present: !!msg.mic.present, muted: !!msg.mic.muted, name: msg.mic.name || '' };
        if (mic && nextMic.present && mic.muted !== nextMic.muted) {
          showToast(nextMic.muted ? 'Mic muted' : 'Mic live', now, nextMic.muted ? 'mic-muted' : 'mic-live');
        }
        mic = nextMic;
      }

      var wasPlaying = isPlaying();
      var prev = player;
      var next = copyPlayer(msg.player);
      var samePlayerTrack = !!(prev && next && prev.id === next.id && prev.title === next.title);

      if (!samePlayerTrack) {
        seekOut.pending = false;
        seekOut.lastSentMs = null; // a new track may legitimately get the same position
        scrub = null;
        armed = false;
        resetScroll();
      }
      if (seek) {
        var stillOk = next && next.id === seek.playerId && next.title === seek.title &&
          next.canSeek && typeof next.lengthMs === 'number' && next.lengthMs > 0;
        if (!stillOk) {
          seek = null; // track/player changed under us: abandon without sending
          seekOut.pending = false;
        }
      }
      if (next && prev && samePlayerTrack && (seek || scrub || now < positionHoldUntil)) {
        // keep our optimistic position while seeking / right after a seek
        next.positionMs = prev.positionMs;
        next.positionAt = prev.positionAt;
        if (!seek && !scrub && prev.status !== next.status) {
          // status changed (e.g. paused): re-anchor so extrapolation stays consistent
          var p = positionMs(now);
          next.positionMs = p;
          next.positionAt = serverNow(now);
        }
      }
      player = next;

      var playing = isPlaying();
      if (playing && !wasPlaying) {
        onPlaybackStart(now);
      } else if (!playing && (wasPlaying || notPlayingSince === null)) {
        notPlayingSince = now;
      }

      if (awaitingCycle) {
        awaitingCycle = false;
        if (pinned) {
          var nm = playerName(pinned);
          if (nm && (!toast || toast.text !== nm)) showToast(nm, now);
        }
      }

      if (before && !targetChanged) {
        // a different target (e.g. player switch) doesn't pop the overlay by itself
        var after = volumeDisplay();
        if (after.level !== before.level || after.muted !== before.muted) volumeShownAt = now;
      }
      hasState = true;
    }

    function onLyrics(msg) {
      if (!msg) return;
      if (msg.status === 'disabled') { lyricsOff = true; return; } // feature off server-side (any/no track key)
      if (typeof msg.trackKey !== 'string') return;
      var status = msg.status;
      if (status !== 'loading' && status !== 'ok' && status !== 'none' && status !== 'error') return;
      lyricsOff = false;
      var lines = [];
      if (status === 'ok' && Array.isArray(msg.lines)) {
        for (var i = 0; i < msg.lines.length; i++) {
          var l = msg.lines[i];
          if (l && isNum(l.t)) lines.push({ t: l.t, text: l.text === null || l.text === undefined ? '' : String(l.text) });
        }
        lines.sort(function (a, b) { return a.t - b.t; });
        if (!lines.length) status = 'none';
      }
      // Keep a few keys so a lyrics message racing ahead of its `state` isn't lost;
      // render() only ever shows the entry for the current player's trackKey.
      if (!lyricsByKey[msg.trackKey]) lyricsKeys.push(msg.trackKey);
      lyricsByKey[msg.trackKey] = { status: status, lines: lines, key: msg.trackKey };
      while (lyricsKeys.length > 4) delete lyricsByKey[lyricsKeys.shift()];
    }

    function onStats(msg) {
      if (!msg || page !== 'stats') return;
      var cpu = msg.cpu || {};
      var gpu = msg.gpu && typeof msg.gpu === 'object' ? msg.gpu : null;
      var ram = msg.ram || {};
      stats = {
        cpuLoad: isNum(cpu.load) ? cpu.load : null,
        cpuTemp: isNum(cpu.temp) ? cpu.temp : null,
        gpu: gpu ? {
          load: isNum(gpu.load) ? gpu.load : null,
          temp: isNum(gpu.temp) ? gpu.temp : null,
          vramUsedMb: isNum(gpu.vramUsedMb) ? gpu.vramUsedMb : null,
          vramTotalMb: isNum(gpu.vramTotalMb) ? gpu.vramTotalMb : null
        } : null,
        ramUsedMb: isNum(ram.usedMb) ? ram.usedMb : null,
        ramTotalMb: isNum(ram.totalMb) ? ram.totalMb : null
      };
      hist.cpu.push(stats.cpuLoad);
      hist.cpuTemp.push(stats.cpuTemp);
      hist.gpu.push(stats.gpu ? stats.gpu.load : null);
      hist.ram.push(isNum(stats.ramUsedMb) && stats.ramTotalMb > 0 ? stats.ramUsedMb / stats.ramTotalMb * 100 : null);
      statsVersion++;
    }

    function onMacroResult(msg, now) {
      if (!msg) return;
      var label = msg.label || ('Macro ' + msg.slot);
      if (msg.phase === 'started') showToast('▶ ' + label, now, 'macro');
      else if (msg.phase === 'failed') showToast('✗ ' + label + ' failed', now, 'error');
    }

    /** Dispatch any server message. Returns true if it was understood. */
    function onMessage(msg, now) {
      if (!msg || typeof msg !== 'object') return false;
      switch (msg.type) {
        case 'hello': onHello(msg, now); return true;
        case 'state': onState(msg, now); return true;
        case 'lyrics': onLyrics(msg, now); return true;
        case 'stats': onStats(msg, now); return true;
        case 'macro_result': onMacroResult(msg, now); return true;
        case 'toast':
          if (typeof msg.text === 'string' && msg.text) showToast(msg.text, now);
          return true;
        default: return false;
      }
    }

    function onDisconnect(now) {
      if (connected) offlineSince = now;
      connected = false;
      pendingVol = [];
      seek = null;
      scrub = null;
      seekOut.pending = false;
      awaitingCycle = false;
    }

    // ------------------------------------------------------------- output

    function takeCommands() {
      var out = outbox;
      outbox = [];
      return out;
    }

    function scrollModel(now) {
      if (!lyricsReady()) return null;
      var lines = currentLyricLines();
      var sel = lsc.selected !== null && lsc.selected < lines.length ? lsc.selected : null;
      return {
        mode: lsc.mode,
        manual: lsc.mode !== 'follow',
        y: scrollOffset(now),
        selected: sel,
        selectedText: sel === null ? '' : formatDuration(lines[sel].t)
      };
    }

    function lyricsModel(pos, now) {
      if (lyricsOff || pages.indexOf('lyrics') < 0) {
        return { status: 'disabled', text: LYRICS_STATUS_TEXT.disabled, lines: null, index: -1, key: player ? trackKeyOf(player) : null };
      }
      if (!player) return { status: 'noplayer', text: LYRICS_STATUS_TEXT.noplayer, lines: null, index: -1, key: null };
      var key = trackKeyOf(player);
      var entry = lyricsByKey[key];
      if (!entry) return { status: 'loading', text: LYRICS_STATUS_TEXT.loading, lines: null, index: -1, key: key };
      if (entry.status === 'ok') {
        return { status: 'ok', text: '', lines: entry.lines, index: lyricsIndexAt(entry.lines, pos), key: key,
          scroll: scrollModel(now) };
      }
      return { status: entry.status, text: LYRICS_STATUS_TEXT[entry.status], lines: null, index: -1, key: key };
    }

    function render(now) {
      var sNow = serverNow(now);
      var pos = positionMs(now);
      var len = player && typeof player.lengthMs === 'number' && player.lengthMs > 0 ? player.lengthMs : null;
      var vd = volumeDisplay();
      var p = null;
      if (player) {
        p = {
          id: player.id,
          name: player.name || playerName(player.id) || '',
          status: player.status || 'Stopped',
          title: player.title || '',
          artist: player.artist || '',
          album: player.album || '',
          artUrl: player.artUrl || null,
          iconUrl: player.iconUrl || null,
          canSeek: !!player.canSeek
        };
      }
      var toastOn = toast && now - toast.at < TOAST_MS;
      return {
        view: currentView(),
        page: page,
        pages: pages,          // enabled pages (carousel + dots)
        pageDir: pageDir,      // direction of the last page change (+1 next / -1 previous)
        clockAuto: clockAuto,
        connected: connected,
        dimmed: dimmed,
        device: device,
        time: formatClock(sNow, tzOffsetMin),
        date: formatDate(sNow, tzOffsetMin),
        player: p,
        playing: isPlaying(),
        positionMs: pos,
        lengthMs: len,
        // Players that don't report a length (e.g. some browser videos) get no bar/times.
        hasTimeline: !!(len && len > 0),
        canScrub: canSeekNow(),
        progress: len ? clamp(pos / len, 0, 1) : 0,
        elapsedText: formatDuration(pos),
        totalText: len ? formatDuration(len) : '-:--',
        seeking: !!seek,
        seekArmed: armed,
        scrubbing: !!scrub,
        // horizontal page drag in progress: content follows the finger by dx px
        drag: gesture && !gesture.swallow && !gesture.armed && !scrub && gesture.axis === 'x' && pages.length > 1 ?
          { dx: gesture.x - gesture.x0 } : null,
        volume: {
          visible: volumeVisible(now),
          level: vd.level,
          muted: vd.muted,
          target: volume.target,      // 'player' | 'system'
          playerId: volume.playerId,
          name: volume.name,
          iconUrl: volume.iconUrl
        },
        micMuted: !!(mic && mic.present && mic.muted),
        toast: toastOn ? toast.text : null,
        toastKind: toastOn ? toast.kind : null,
        // Always present so a page sliding in (not yet current) can render fresh content.
        lyrics: lyricsModel(pos, now),
        // Off the stats page there is no live history (it restarts when the page opens).
        stats: page !== 'stats' ? STATS_OFF : {
          version: statsVersion,
          sample: stats,
          hist: {
            cpu: hist.cpu.values(),
            cpuTemp: hist.cpuTemp.values(),
            gpu: hist.gpu.values(),
            ram: hist.ram.values()
          }
        }
      };
    }

    return {
      keyDown: keyDown,
      keyUp: keyUp,
      wheel: wheel,
      knob: knob,
      pageStep: pageStep,
      setPage: setPage,
      pointerDown: pointerDown,
      pointerMove: pointerMove,
      pointerUp: pointerUp,
      pointerCancel: pointerCancel,
      setLyricsGeometry: setLyricsGeometry,
      scrollFrame: scrollFrame,
      getScroll: function () { return { mode: lsc.mode, y: lsc.y, selected: lsc.selected }; },
      tick: tick,
      onMessage: onMessage,
      onHello: onHello,
      onState: onState,
      onLyrics: onLyrics,
      onStats: onStats,
      onMacroResult: onMacroResult,
      onDisconnect: onDisconnect,
      takeCommands: takeCommands,
      render: render,
      // introspection (tests / app)
      getOffset: function () { return offset; },
      getTzOffset: function () { return tzOffsetMin; },
      getConfig: function () { return cfg; },
      getPage: function () { return page; },
      isDimmed: function () { return dimmed; },
      isSeeking: function () { return !!seek; },
      isScrubbing: function () { return !!scrub; },
      isArmed: function () { return armed; },
      isConnected: function () { return connected; },
      recoveryDue: function (now) {
        // Silence for several periodic states can mean a half-open USB tunnel.
        return device && (connected ? now - lastStateAt >= 30000 : now - offlineSince >= 15000);
      },
      recoveryState: function () { return { page: page, clockAuto: clockAuto, dimmed: dimmed }; },
      pendingVolume: function () { return pendingVol.slice(); },
      volumeDisplay: volumeDisplay,
      positionMs: positionMs
    };
  }

  return {
    createControls: createControls,
    wheelDirection: wheelDirection,
    classifySwipe: classifySwipe,
    dragDecision: dragDecision,
    dragAxis: dragAxis,
    pageDirection: pageDirection,
    neighborPage: neighborPage,
    lyricsIndexAt: lyricsIndexAt,
    centerOffset: centerOffset,
    normalizeVolume: normalizeVolume,
    scrubTarget: scrubTarget,
    ARM_TIMEOUT_MS: ARM_TIMEOUT_MS,
    scrollBounds: scrollBounds,
    rubberBand: rubberBand,
    momentumAt: momentumAt,
    momentumDuration: momentumDuration,
    releaseVelocity: releaseVelocity,
    lineAtY: lineAtY,
    SCROLL_RESUME_MS: SCROLL_RESUME_MS,
    MOMENTUM_FRICTION: MOMENTUM_FRICTION,
    MOMENTUM_MIN_V: MOMENTUM_MIN_V,
    SEEK_TAP_BACKOFF_MS: SEEK_TAP_BACKOFF_MS,
    LYRICS_LEAD_MS: LYRICS_LEAD_MS,
    DRAG_LOCK_PX: DRAG_LOCK_PX,
    DRAG_COMMIT_FRAC: DRAG_COMMIT_FRAC,
    STAGE_WIDTH: STAGE_WIDTH,
    lyricsIndex: lyricsIndex,
    trackKeyOf: trackKeyOf,
    createRing: createRing,
    sparkPoints: sparkPoints,
    formatDuration: formatDuration,
    formatClock: formatClock,
    formatDate: formatDate,
    formatPct: formatPct,
    formatTemp: formatTemp,
    formatGb: formatGb,
    PAGES: PAGES,
    normalizePages: normalizePages,
    PAGE_TOPICS: PAGE_TOPICS,
    LYRICS_STATUS_TEXT: LYRICS_STATUS_TEXT,
    DEFAULT_CONFIG: DEFAULT_CONFIG,
    VOLUME_OVERLAY_MS: VOLUME_OVERLAY_MS,
    TOAST_MS: TOAST_MS,
    SEEK_THROTTLE_MS: SEEK_THROTTLE_MS,
    STATS_HISTORY: STATS_HISTORY
  };
});

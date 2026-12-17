/*
 * tuxthing — controls state machine (DOM-free, ES2018, Chromium 69 safe).
 *
 * Owns input interpretation (keys, knob, touch/mouse gestures), page state
 * (nowplaying → lyrics → stats), auto-clock / wake-only / dim timers, seek mode
 * and progress-bar scrubbing, the volume display model, mic/macro/server toasts,
 * lyrics line selection and stats history, and the dynamic Discord voice page
 * (roster slots, speaking linger, roster paging, per-person volume selection, call
 * controls: M = Discord mute, deafen, hold-to-leave, move sheet).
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
  var TRACK_TOAST_MS = 4000;    // "now playing" pill on the Discord page
  var SEEK_THROTTLE_MS = 150;
  var SEEK_HOLD_MS = 1500;      // keep optimistic position after a seek this long
  var VOLUME_PENDING_TTL_MS = 4000; // safety net if an ack never arrives

  var PAGES = ['nowplaying', 'lyrics', 'stats'];
  // 'discord' is never in hello.config.pages: it is appended while a call is on (or
  // reconnecting). Discord messages go to every client, so it needs no topic.
  var PAGE_TOPICS = { nowplaying: [], lyrics: ['lyrics'], stats: ['stats'], discord: [] };

  var DISCORD_LINGER_MS = 500;  // speaking highlight stays this long after SPEAKING_STOP
  var ROSTER_SIZE = 6;          // 3×2 tiles per roster page
  var DISCORD_RECONNECTING_TEXT = 'Reconnecting to Discord…';
  var DISCORD_USER_STEP = 5;        // per-person volume per knob detent (percent)
  var DISCORD_USER_MAX = 200;
  var DISCORD_OPTIMISTIC_MS = 2000; // keep a local volume/mute until the server reports it, at most this long
  var DISCORD_LEAVE_HOLD_MS = 1000; // hold the Leave button this long
  var DISCORD_SHEET_ROWS = 5;       // channels per page of the move sheet
  var DISCORD_SHEET_LOAD_MS = 8000; // give up waiting for the channel list
  var DISCORD_CAPS = ['selfMute', 'deafen', 'leave', 'move'];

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

  // ------------------------------------------------------------ discord helpers

  /** "Alex Rivera" → "AR", "sam" → "S", "" → "?" (surrogate-pair safe). */
  function initialsOf(name) {
    var words = String(name || '').replace(/^\s+|\s+$/g, '').split(/\s+/);
    var out = '';
    for (var i = 0; i < words.length && out.length < 4; i++) {
      if (i > 0 && i < words.length - 1) continue; // first and last word only
      var ch = Array.from(words[i])[0];
      if (ch) out += ch.toUpperCase();
    }
    return out || '?';
  }

  /** Call-control capabilities: only literal true counts. */
  function normalizeCaps(c) {
    var out = {};
    for (var i = 0; i < DISCORD_CAPS.length; i++) out[DISCORD_CAPS[i]] = !!(c && c[DISCORD_CAPS[i]] === true);
    return out;
  }

  /** Validate a {type:"discord"} message → {status, caps, call} (call null or normalised). */
  function normalizeDiscord(msg) {
    var status = msg && (msg.status === 'connected' || msg.status === 'reconnecting') ? msg.status : 'off';
    var caps = normalizeCaps(msg && msg.caps);
    var c = msg && msg.call && typeof msg.call === 'object' && status === 'connected' ? msg.call : null;
    if (!c) return { status: status, caps: caps, call: null };
    var kind = c.kind === 'server' || c.kind === 'dm' ? c.kind : 'group';
    var list = Array.isArray(c.participants) ? c.participants : [];
    var parts = [];
    var seen = {};
    for (var i = 0; i < list.length; i++) {
      var p = list[i];
      if (!p || typeof p !== 'object') continue;
      var id = typeof p.id === 'string' && p.id ? p.id : '#' + i;
      if (seen[id]) continue;
      seen[id] = true;
      var name = typeof p.name === 'string' && p.name ? p.name : 'Unknown';
      var self = !!p.self;
      parts.push({
        id: id,
        name: name,
        initials: initialsOf(name),
        avatarUrl: typeof p.avatarUrl === 'string' && p.avatarUrl ? p.avatarUrl : null,
        self: self,
        muted: !!p.muted,
        deafened: !!p.deafened,
        speaking: !!p.speaking,
        // your local volume for them (100 = normal) and your local mute; never for yourself
        volume: !self && isNum(p.volume) ? clamp(Math.round(p.volume), 0, DISCORD_USER_MAX) : 100,
        localMute: !self && !!p.localMute
      });
    }
    var me = c.me && typeof c.me === 'object' ? c.me : {};
    return {
      status: status,
      caps: caps,
      call: {
        kind: kind,
        channel: kind === 'server' && typeof c.channel === 'string' && c.channel ? c.channel : null,
        participants: parts,
        me: { mute: me.mute === true, deaf: me.deaf === true } // your own Discord mute / deafen
      }
    };
  }

  /** {type:"discord_channels"} → [{id, name}] (strings only, ≤ 50). */
  function normalizeChannels(list) {
    var out = [];
    if (!Array.isArray(list)) return out;
    for (var i = 0; i < list.length && out.length < 50; i++) {
      var ch = list[i];
      if (!ch || typeof ch.id !== 'string' || !ch.id) continue;
      out.push({ id: ch.id, name: typeof ch.name === 'string' && ch.name ? ch.name : 'Voice channel' });
    }
    return out;
  }

  function discordHeader(call) {
    if (!call) return '';
    if (call.kind === 'server') return call.channel || 'Voice channel';
    return call.kind === 'dm' ? 'Direct call' : 'Group call';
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
    var enabledPages = PAGES.slice(); // hello.config.pages
    var pages = PAGES.slice(); // swipe order: enabled pages (+ 'discord' while a call is on)
    var pageDir = 1;

    // Discord voice page
    var dc = {
      status: 'off',
      call: null,
      stopAt: {},      // id -> local ms of the speaking → not-speaking edge (linger)
      slots: {},       // id -> stable slot index (roster page = floor(slot / 6))
      rosterPage: 0,
      returnTo: 'nowplaying', // page shown before the discord page was opened
      holdAt: -Infinity,      // last tick the discord page suppressed auto-dim
      sel: null,              // id of the person selected for volume (v7.1) | null
      selSlot: -1,            // their slot when selected (slots only change on a reflow)
      opt: {},                // id -> optimistic {volume, volAt, mute, muteAt} until the server reports it
      caps: normalizeCaps(null), // v7.2 call controls the server allows
      meOpt: {},              // optimistic own {mute, muteAt, deaf, deafAt}
      leaveHold: null,        // {at, fired} while the Leave button is held
      sheet: null             // move sheet: {mode: 'loading'|'list'|'confirm', at, channels, page, pick, callKey}
    };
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
      if (name === 'discord') dc.returnTo = page;
      if (seek) exitSeek('keep', now);
      if (scrub) endScrub(now);
      page = name;
      if (toast && toast.kind === 'track' && page !== 'discord') toast = null; // the song pill is Discord-page only
      validateSelection();
      closeSheet();
      dc.leaveHold = null;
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
      enabledPages = normalizePages(list);
      rebuildPages(now, quiet);
    }

    function discordActive() {
      return dc.status === 'reconnecting' || !!dc.call;
    }

    /**
     * Swipe order = enabled pages + 'discord' while active. The discord page never opens
     * by itself; when it disappears while shown we go back to the page shown before it.
     */
    function rebuildPages(now, quiet) {
      var list = enabledPages.slice();
      if (discordActive()) list.push('discord');
      var old = pages;
      pages = list;
      if (pages.indexOf(page) >= 0) return;
      var target = 'nowplaying';
      if (page === 'discord' && pages.indexOf(dc.returnTo) >= 0) target = dc.returnTo;
      var dir = old.indexOf(page) >= 0 && old.indexOf(target) >= 0 ? pageDirection(page, target, old) : 0;
      goPage(target, now, quiet, dir || -1);
    }

    /** Stable slots: people keep their tile; newcomers take the lowest free slot. */
    function assignSlots(parts) {
      var present = {};
      var used = {};
      var i;
      for (i = 0; i < parts.length; i++) present[parts[i].id] = true;
      for (var id in dc.slots) {
        if (!Object.prototype.hasOwnProperty.call(dc.slots, id)) continue;
        if (present[id]) used[dc.slots[id]] = true;
        else delete dc.slots[id];
      }
      var next = 0;
      var maxSlot = -1;
      for (i = 0; i < parts.length; i++) {
        var pid = parts[i].id;
        if (!Object.prototype.hasOwnProperty.call(dc.slots, pid)) {
          while (used[next]) next++;
          dc.slots[pid] = next;
          used[next] = true;
        }
        if (dc.slots[pid] > maxSlot) maxSlot = dc.slots[pid];
      }
      // Gaps left by people leaving may cost a whole roster page: only then reflow (join order).
      var need = Math.max(1, Math.ceil(parts.length / ROSTER_SIZE));
      if (Math.floor(maxSlot / ROSTER_SIZE) + 1 > need) {
        var order = parts.slice().sort(function (a, b) { return dc.slots[a.id] - dc.slots[b.id]; });
        for (i = 0; i < order.length; i++) dc.slots[order[i].id] = i;
      }
    }

    function rosterPageCount() {
      if (!dc.call) return 1;
      var maxSlot = -1;
      for (var i = 0; i < dc.call.participants.length; i++) {
        var s = dc.slots[dc.call.participants[i].id];
        if (s > maxSlot) maxSlot = s;
      }
      return Math.max(1, Math.floor(maxSlot / ROSTER_SIZE) + 1);
    }

    function onDiscord(msg, now) {
      var d = normalizeDiscord(msg);
      var prev = dc.call;
      var prevSpeaking = {};
      var i;
      if (prev) {
        for (i = 0; i < prev.participants.length; i++) {
          if (prev.participants[i].speaking) prevSpeaking[prev.participants[i].id] = true;
        }
      }
      dc.status = d.status;
      dc.caps = d.caps;
      dc.call = d.call;
      if (!d.call) {
        dc.stopAt = {};
        dc.slots = {};
        dc.rosterPage = 0;
        dc.opt = {};
        dc.meOpt = {};
      } else {
        reconcileOptimistic(d.call.participants);
        if (dc.meOpt.mute === d.call.me.mute) delete dc.meOpt.mute;
        if (dc.meOpt.deaf === d.call.me.deaf) delete dc.meOpt.deaf;
        var stopAt = {};
        for (i = 0; i < d.call.participants.length; i++) {
          var p = d.call.participants[i];
          if (p.speaking) continue;
          if (prevSpeaking[p.id]) stopAt[p.id] = now;
          else if (isNum(dc.stopAt[p.id])) stopAt[p.id] = dc.stopAt[p.id];
        }
        dc.stopAt = stopAt;
        assignSlots(d.call.participants);
        dc.rosterPage = clamp(dc.rosterPage, 0, rosterPageCount() - 1);
      }
      rebuildPages(now, false);
      validateSelection(); // they left, moved to another roster group, or the call ended
      validateControls();
    }

    // ---------------------------------------------------- per-person volume (v7.1)

    function findPerson(id) {
      if (!dc.call || id === null) return null;
      var list = dc.call.participants;
      for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
      return null;
    }

    /** Drop optimistic values the server now reports (or for people who left). */
    function reconcileOptimistic(parts) {
      var byId = {};
      for (var i = 0; i < parts.length; i++) byId[parts[i].id] = parts[i];
      for (var id in dc.opt) {
        if (!Object.prototype.hasOwnProperty.call(dc.opt, id)) continue;
        var o = dc.opt[id];
        var p = byId[id];
        if (!p || p.self) { delete dc.opt[id]; continue; }
        if (o.volume !== undefined && p.volume === o.volume) delete o.volume;
        if (o.mute !== undefined && p.localMute === o.mute) delete o.mute;
        if (o.volume === undefined && o.mute === undefined) delete dc.opt[id];
      }
    }

    /** Expire optimistic values the server never confirmed (failure toast, lost update). */
    function expireOptimistic(now) {
      for (var id in dc.opt) {
        if (!Object.prototype.hasOwnProperty.call(dc.opt, id)) continue;
        var o = dc.opt[id];
        if (o.volume !== undefined && now - o.volAt >= DISCORD_OPTIMISTIC_MS) delete o.volume;
        if (o.mute !== undefined && now - o.muteAt >= DISCORD_OPTIMISTIC_MS) delete o.mute;
        if (o.volume === undefined && o.mute === undefined) delete dc.opt[id];
      }
      if (dc.meOpt.mute !== undefined && now - dc.meOpt.muteAt >= DISCORD_OPTIMISTIC_MS) delete dc.meOpt.mute;
      if (dc.meOpt.deaf !== undefined && now - dc.meOpt.deafAt >= DISCORD_OPTIMISTIC_MS) delete dc.meOpt.deaf;
    }

    function userVolume(p, now) {
      var o = dc.opt[p.id];
      return o && o.volume !== undefined && now - o.volAt < DISCORD_OPTIMISTIC_MS ? o.volume : p.volume;
    }

    function userMuted(p, now) {
      var o = dc.opt[p.id];
      return o && o.mute !== undefined && now - o.muteAt < DISCORD_OPTIMISTIC_MS ? o.mute : p.localMute;
    }

    function selectable(p) {
      return !!(p && !p.self && page === 'discord' && dc.status === 'connected' && dc.call &&
        Math.floor(dc.slots[p.id] / ROSTER_SIZE) === dc.rosterPage);
    }

    /** Clear the selection once its person is gone, on another roster group, or off this page. */
    function validateSelection() {
      if (dc.sel === null) return;
      var p = findPerson(dc.sel);
      if (!selectable(p) || dc.slots[p.id] !== dc.selSlot) dc.sel = null; // a reflow moved them
    }

    function selectedPerson() {
      validateSelection();
      return findPerson(dc.sel);
    }

    /** Tap on roster tile `index` (0..5) of the shown group. */
    function tileTap(index, now) {
      if (!dc.call) return null;
      var want = dc.rosterPage * ROSTER_SIZE + index;
      var p = null;
      for (var i = 0; i < dc.call.participants.length; i++) {
        if (dc.slots[dc.call.participants[i].id] === want) { p = dc.call.participants[i]; break; }
      }
      if (!selectable(p)) return null; // yourself, an empty slot, or reconnecting
      if (dc.sel === p.id) {
        dc.sel = null;
        return 'tile-deselect';
      }
      dc.sel = p.id;
      dc.selSlot = want;
      return 'tile-select';
    }

    function optFor(id) {
      if (!dc.opt[id]) dc.opt[id] = {};
      return dc.opt[id];
    }

    /** Knob detent while someone is selected: their volume ±5, clamped; turning never unmutes. */
    function userVolumeStep(p, dir, now) {
      var cur = userVolume(p, now);
      var next = clamp(cur + dir * DISCORD_USER_STEP, 0, DISCORD_USER_MAX);
      if (next === cur) return;
      if (!emit({ type: 'discord_user', id: p.id, volume: next })) return;
      var o = optFor(p.id);
      o.volume = next;
      o.volAt = now;
    }

    function userMuteToggle(p, now) {
      var next = !userMuted(p, now);
      if (!emit({ type: 'discord_user', id: p.id, mute: next })) return;
      var o = optFor(p.id);
      o.mute = next;
      o.muteAt = now;
    }

    // ------------------------------------------------------ call controls (v7.2)

    /** The Discord page is shown with a connected call: the call controls may act. */
    function callControlsOn() {
      return page === 'discord' && currentView() === 'discord' && dc.status === 'connected' && !!dc.call;
    }

    function canMove() {
      return !!(dc.caps.move && dc.call && dc.call.kind === 'server');
    }

    function callKey() {
      return dc.call ? dc.call.kind + '|' + dc.call.channel : '';
    }

    function selfMuted(now) {
      var o = dc.meOpt;
      if (o.mute !== undefined && now - o.muteAt < DISCORD_OPTIMISTIC_MS) return o.mute;
      return !!(dc.call && dc.call.me.mute);
    }

    function selfDeafened(now) {
      var o = dc.meOpt;
      if (o.deaf !== undefined && now - o.deafAt < DISCORD_OPTIMISTIC_MS) return o.deaf;
      return !!(dc.call && dc.call.me.deaf);
    }

    /** M on the Discord page with caps.selfMute: your Discord mute (never the system mic). */
    function discordMuteTarget() {
      return callControlsOn() && dc.caps.selfMute;
    }

    function toggleSelfMute(now) {
      var next = !selfMuted(now);
      if (!emit({ type: 'discord_self', mute: next })) return;
      dc.meOpt.mute = next;
      dc.meOpt.muteAt = now;
      showToast(next ? 'Muted in Discord' : 'Unmuted in Discord', now);
    }

    function toggleDeafen(now) {
      var next = !selfDeafened(now);
      if (!emit({ type: 'discord_self', deaf: next })) return;
      dc.meOpt.deaf = next;
      dc.meOpt.deafAt = now;
      showToast(next ? 'Deafened in Discord' : 'Undeafened in Discord', now);
    }

    function fireLeave(now) {
      var h = dc.leaveHold;
      if (!h || h.fired) return false;
      h.fired = true;
      if (!callControlsOn() || !dc.caps.leave || !emit({ type: 'discord_leave' })) return false;
      showToast('Leaving the call\u2026', now);
      return true;
    }

    function openSheet(now) {
      if (!callControlsOn() || !canMove()) return null;
      if (!emit({ type: 'discord_channels' })) return null;
      dc.sel = null; // the knob goes back to music volume; the sheet owns the page
      dc.sheet = { mode: 'loading', at: now, channels: [], page: 0, pick: null, callKey: callKey() };
      return 'move-open';
    }

    function closeSheet() {
      dc.sheet = null;
    }

    /** Close the sheet / drop a Leave hold when the call, page or caps no longer allow them. */
    function validateControls() {
      if (dc.sheet && (!callControlsOn() || !canMove() || dc.sheet.callKey !== callKey())) closeSheet();
      if (dc.leaveHold && (!callControlsOn() || !dc.caps.leave)) dc.leaveHold = null;
    }

    function onChannels(msg) {
      var sh = dc.sheet;
      if (!sh || sh.mode !== 'loading') return;
      sh.channels = normalizeChannels(msg && msg.channels);
      sh.mode = 'list';
      sh.page = 0;
    }

    function sheetPages() {
      var n = dc.sheet ? dc.sheet.channels.length : 0;
      return Math.max(1, Math.ceil(n / DISCORD_SHEET_ROWS));
    }

    /** Tap while the move sheet is open (zones 'dc-sheet-*'; anything else closes it). */
    function sheetTap(zone, now) {
      var sh = dc.sheet;
      if (zone === 'dc-sheet') return null; // inside the sheet, on nothing
      if (sh.mode === 'confirm') {
        if (zone === 'dc-sheet-ok') {
          var pick = sh.pick;
          closeSheet();
          if (emit({ type: 'discord_move', id: pick.id })) showToast('Moving to ' + pick.name + '\u2026', now);
          return 'move';
        }
        if (zone === 'dc-sheet-cancel') {
          sh.mode = 'list';
          sh.pick = null;
          return 'move-back';
        }
      } else if (sh.mode === 'list') {
        if (zone === 'dc-sheet-prev' || zone === 'dc-sheet-next') {
          sh.page = clamp(sh.page + (zone === 'dc-sheet-next' ? 1 : -1), 0, sheetPages() - 1);
          return 'move-page';
        }
        if (zone && zone.indexOf('dc-sheet-row-') === 0) {
          var ch = sh.channels[sh.page * DISCORD_SHEET_ROWS + parseInt(zone.slice(13), 10)];
          if (!ch) return null;
          sh.mode = 'confirm';
          sh.pick = ch;
          return 'move-pick';
        }
        if (zone === 'dc-sheet-cancel') {
          closeSheet();
          return 'move-close';
        }
      } else if (zone === 'dc-sheet-cancel') {
        closeSheet();
        return 'move-close';
      }
      if (zone && zone.indexOf('dc-sheet-') === 0) return null; // a button not shown in this mode
      closeSheet(); // a tap outside the sheet
      return 'move-close';
    }

    function sheetModel() {
      var sh = dc.sheet;
      if (!sh) return null;
      var n = sheetPages();
      var rows = [];
      if (sh.mode === 'list') {
        for (var i = 0; i < DISCORD_SHEET_ROWS; i++) {
          var ch = sh.channels[sh.page * DISCORD_SHEET_ROWS + i];
          rows.push(ch ? ch.name : null);
        }
      }
      var empty = sh.mode === 'list' && !sh.channels.length;
      return {
        mode: sh.mode,
        title: sh.mode === 'confirm' ? 'Move to ' + sh.pick.name + '?' : 'Move to\u2026',
        message: sh.mode === 'loading' ? 'Loading\u2026' : (empty ? 'No other voice channels' : ''),
        rows: rows,
        page: sh.page,
        pages: n,
        pageText: sh.mode === 'list' && n > 1 ? (sh.page + 1) + ' / ' + n : '',
        canPrev: sh.mode === 'list' && sh.page > 0,
        canNext: sh.mode === 'list' && sh.page < n - 1
      };
    }

    function controlsModel(now) {
      var on = dc.status === 'connected' && !!dc.call;
      var c = {
        move: on && canMove(),
        mute: on && dc.caps.selfMute,
        muteOn: on && selfMuted(now),
        deafen: on && dc.caps.deafen,
        deafOn: on && selfDeafened(now),
        leave: on && dc.caps.leave,
        leaveHolding: !!(on && dc.leaveHold && !dc.leaveHold.fired)
      };
      c.any = c.move || c.mute || c.deafen || c.leave;
      return c;
    }

    function speakingShown(p, now) {
      if (p.speaking) return true;
      var t = dc.stopAt[p.id];
      return isNum(t) && now - t < DISCORD_LINGER_MS;
    }

    /** Touch arrows on the discord page: page the roster (no wrap). */
    function rosterStep(dir, now) {
      var n = rosterPageCount();
      var to = clamp(dc.rosterPage + (dir > 0 ? 1 : -1), 0, n - 1);
      if (to === dc.rosterPage) return false;
      dc.rosterPage = to;
      validateSelection();
      return true;
    }

    function discordModel(now) {
      var active = discordActive();
      var call = dc.call;
      if (!call) {
        var rec = dc.status === 'reconnecting';
        return {
          active: active, status: dc.status, reconnecting: rec, inCall: false,
          message: rec ? DISCORD_RECONNECTING_TEXT : '',
          header: '', count: 0, countText: '', tiles: [null, null, null, null, null, null],
          rosterPage: 0, rosterPages: 1, pageText: '', canPrev: false, canNext: false,
          strip: [], stripText: '', selected: null, controls: controlsModel(now), sheet: null
        };
      }
      var n = rosterPageCount();
      var rp = clamp(dc.rosterPage, 0, n - 1);
      var tiles = [null, null, null, null, null, null];
      var strip = [];
      var selP = selectedPerson();
      var selected = null;
      for (var i = 0; i < call.participants.length; i++) {
        var p = call.participants[i];
        var slot = dc.slots[p.id];
        var sp = speakingShown(p, now);
        if (Math.floor(slot / ROSTER_SIZE) === rp) {
          var vol = userVolume(p, now);
          var lm = userMuted(p, now);
          var muted = p.muted;
          var deaf = p.deafened;
          if (p.self) {
            // your own Discord mute/deafen, optimistic while a change is on its way
            if (dc.meOpt.mute !== undefined) muted = selfMuted(now) || (p.muted && !call.me.mute);
            if (dc.meOpt.deaf !== undefined) deaf = selfDeafened(now) || (p.deafened && !call.me.deaf);
          }
          tiles[slot % ROSTER_SIZE] = {
            id: p.id, name: p.name, initials: p.initials, avatarUrl: p.avatarUrl,
            self: p.self, muted: muted, deafened: deaf, speaking: sp,
            volume: vol, localMute: lm, selected: p === selP
          };
          if (p === selP) {
            selected = {
              id: p.id, name: p.name, volume: vol, localMute: lm,
              frac: vol / DISCORD_USER_MAX,             // bar: 0..200 %, the 100 % mark sits at 0.5
              percentText: vol + '%'
            };
          }
        } else if (sp) {
          strip.push(p.name);
        }
      }
      var count = call.participants.length;
      return {
        active: active, status: dc.status, reconnecting: false, inCall: true, message: '',
        header: discordHeader(call),
        count: count,
        countText: count + (count === 1 ? ' person' : ' people'),
        tiles: tiles,
        rosterPage: rp,
        rosterPages: n,
        pageText: n > 1 ? (rp + 1) + ' / ' + n : '',
        canPrev: rp > 0,
        canNext: rp < n - 1,
        strip: strip,
        stripText: strip.join(', '),
        selected: selected,    // the volume panel replaces the strip while set
        controls: controlsModel(now), // header call controls (v7.2)
        sheet: sheetModel()    // move sheet / confirm dialog, or null
      };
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
          // Discord page with caps.selfMute: your Discord mute; everywhere else: the Linux mic
          if (discordMuteTarget()) toggleSelfMute(now);
          else emit({ type: 'mic_toggle' });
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

      if (dc.sheet && code === 'Escape') {
        closeSheet();
        held[code] = { downAt: now, fired: true };
        return true;
      }

      if (selectedPerson()) {
        // Someone selected for volume: Back only clears the selection (stays on the page);
        // a short knob press toggles their local mute, a long one does nothing.
        if (code === 'Escape') {
          dc.sel = null;
          held[code] = { downAt: now, fired: true };
          return true;
        }
        if (code === 'Enter') {
          held[code] = { downAt: now, fired: false, dcSel: true };
          return true;
        }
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
      if (h.dcSel) {
        var sp = selectedPerson();
        if (sp && now - h.downAt < cfg.longPressMs) userMuteToggle(sp, now);
        return true;
      }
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
      var sp = selectedPerson();
      if (sp) {
        userVolumeStep(sp, dir, now);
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
      validateControls();
      if (dc.sheet) {
        gesture.modal = true; // the move sheet is modal: taps only, no page drags
        return true;
      }
      if (gesture.zone === 'dc-leave' && callControlsOn() && dc.caps.leave) {
        gesture.leave = true;
        dc.leaveHold = { at: now, fired: false };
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
      if (gesture.leave && dc.leaveHold && !dc.leaveHold.fired &&
          (Math.abs(x - gesture.x0) > TAP_MAX_MOVE_PX || Math.abs(y - gesture.y0) > TAP_MAX_MOVE_PX)) {
        dc.leaveHold = null; // sliding off cancels
      }
      if (gesture.modal) return true;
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
     * 'lyrics-scroll' | 'tap-select' | 'tap-seek' | 'tap-none' | 'momentum-stop' |
   * 'roster-next' | 'roster-prev' | 'tile-select' | 'tile-deselect' | 'self-mute' | 'deafen' | 'leave' |
   * 'leave-cancel' | 'move-open' | 'move-page' | 'move-pick' | 'move-back' | 'move' | 'move-close' | null.
   * Discord tiles use zone 'dc-tile-<0..5>' (position in the shown roster group); call controls
   * 'dc-move' | 'dc-mute' | 'dc-deafen' | 'dc-leave'; the move sheet 'dc-sheet-row-<0..4>' | 'dc-sheet-prev' |
   * 'dc-sheet-next' | 'dc-sheet-ok' | 'dc-sheet-cancel' | 'dc-sheet' (inside, on nothing).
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

      if (g.modal) {
        validateControls();
        if (!dc.sheet || Math.abs(dx) > TAP_MAX_MOVE_PX || Math.abs(dy) > TAP_MAX_MOVE_PX) return null;
        return sheetTap(g.zone, now);
      }
      if (g.leave) {
        var lh = dc.leaveHold;
        dc.leaveHold = null;
        if (lh && !lh.fired && isTap && now - lh.at >= DISCORD_LEAVE_HOLD_MS) {
          dc.leaveHold = lh;
          fireLeave(now); // the tick was late: still a full hold
          dc.leaveHold = null;
          return 'leave';
        }
        if (lh && lh.fired) return 'leave';
        if (isTap) return 'leave-cancel'; // released early: never leaves
      }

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
      if ((g.zone === 'roster-prev' || g.zone === 'roster-next') && page === 'discord') {
        var rdir = g.zone === 'roster-next' ? 1 : -1;
        rosterStep(rdir, now);
        return rdir > 0 ? 'roster-next' : 'roster-prev';
      }
      if (g.zone && g.zone.indexOf('dc-tile-') === 0 && page === 'discord' && currentView() === 'discord') {
        return tileTap(parseInt(g.zone.slice(8), 10), now);
      }
      if (g.zone === 'dc-move') return openSheet(now);
      if (g.zone === 'dc-mute' && callControlsOn() && dc.caps.selfMute) {
        toggleSelfMute(now);
        return 'self-mute';
      }
      if (g.zone === 'dc-deafen' && callControlsOn() && dc.caps.deafen) {
        toggleDeafen(now);
        return 'deafen';
      }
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
      dc.leaveHold = null;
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
          if (!h.dcSel) doLong(code, now); // long press while someone is selected: nothing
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

      expireOptimistic(now);
      validateControls();
      if (dc.leaveHold && !dc.leaveHold.fired && gesture && gesture.leave &&
          now - dc.leaveHold.at >= DISCORD_LEAVE_HOLD_MS) {
        fireLeave(now);
      }
      if (dc.sheet && dc.sheet.mode === 'loading' && now - dc.sheet.at >= DISCORD_SHEET_LOAD_MS) closeSheet();
      // The discord page during a call (and while someone is selected) never dims; other
      // pages' timers restart once it stops holding.
      if ((page === 'discord' && discordActive()) || selectedPerson()) dc.holdAt = now;

      if (!isPlaying()) {
        if (notPlayingSince === null) notPlayingSince = now;
        var idleFrom = Math.max(notPlayingSince, lastInputAt, dc.holdAt);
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

      // On the Discord page the music is out of sight: name a new song in a pill.
      if (hasState && page === 'discord' && next && next.title &&
          (!prev || prev.id !== next.id || prev.title !== next.title || prev.artist !== next.artist)) {
        showToast(next.title + (next.artist ? ' \u00b7 ' + next.artist : ''), now, 'track');
      }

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
        case 'discord': onDiscord(msg, now); return true;
        case 'discord_channels': onChannels(msg); return true;
        case 'toast':
          if (typeof msg.text === 'string' && msg.text) showToast(msg.text, now);
          if (dc.sheet && dc.sheet.mode === 'loading') closeSheet(); // the channel list failed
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
      dc.sel = null;  // nothing could be sent anyway; the reconnect resends the roster
      dc.opt = {};
      dc.meOpt = {};
      dc.sheet = null;
      dc.leaveHold = null;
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
      var toastOn = toast && now - toast.at < (toast.kind === 'track' ? TRACK_TOAST_MS : TOAST_MS);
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
        drag: gesture && !gesture.swallow && !gesture.armed && !gesture.modal && !scrub && gesture.axis === 'x' && pages.length > 1 ?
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
        discord: discordModel(now),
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
      onDiscord: onDiscord,
      rosterStep: rosterStep,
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
    initialsOf: initialsOf,
    normalizeDiscord: normalizeDiscord,
    DISCORD_LINGER_MS: DISCORD_LINGER_MS,
    ROSTER_SIZE: ROSTER_SIZE,
    DISCORD_RECONNECTING_TEXT: DISCORD_RECONNECTING_TEXT,
    DISCORD_USER_STEP: DISCORD_USER_STEP,
    DISCORD_USER_MAX: DISCORD_USER_MAX,
    DISCORD_OPTIMISTIC_MS: DISCORD_OPTIMISTIC_MS,
    DISCORD_LEAVE_HOLD_MS: DISCORD_LEAVE_HOLD_MS,
    DISCORD_SHEET_ROWS: DISCORD_SHEET_ROWS,
    DISCORD_SHEET_LOAD_MS: DISCORD_SHEET_LOAD_MS,
    normalizeCaps: normalizeCaps,
    normalizeChannels: normalizeChannels,
    LYRICS_STATUS_TEXT: LYRICS_STATUS_TEXT,
    DEFAULT_CONFIG: DEFAULT_CONFIG,
    VOLUME_OVERLAY_MS: VOLUME_OVERLAY_MS,
    TOAST_MS: TOAST_MS,
    SEEK_THROTTLE_MS: SEEK_THROTTLE_MS,
    STATS_HISTORY: STATS_HISTORY
  };
});

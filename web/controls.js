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
  var IMAGE_RETRY_MS = 60000;
  var TRACK_TOAST_MS = 4000;
  var MIC_TOAST_NAME_MAX = 32;
  var SEEK_THROTTLE_MS = 150;
  var SEEK_HOLD_MS = 1500;
  var REPORT_GRACE_MS = 1000;
  var VOLUME_PENDING_TTL_MS = 4000;

  var PAGES = ['nowplaying', 'lyrics'];

  var DISCORD_LINGER_MS = 500;
  var ROSTER_SIZE = 6;
  var DISCORD_RECONNECTING_TEXT = 'Reconnecting to Discord…';
  var DISCORD_USER_STEP = 5;
  var DISCORD_USER_MAX = 200;
  var DISCORD_OPTIMISTIC_MS = 2000;
  var DISCORD_LEAVE_HOLD_MS = 1000;
  var DISCORD_SHEET_ROWS = 5;
  var DISCORD_SHEET_LOAD_MS = 8000;
  var DISCORD_CAPS = ['selfMute', 'deafen', 'leave', 'move'];

  var SPORTS_TAP_CYCLES = false;
  var SPORTS_ALWAYS_WIDE = { nba: true, wnba: true };
  var SPORTS_ROLL_MS = 560;
  var SPORTS_ROLL_STEP_MS = 120;
  var SPORTS_ROLL_SHIFT_MS = 120;
  var LINE_COLUMNS_MAX = 16;
  var LINE_COLUMN_PX = 70;
  var LINE_ROOM_PX = 616;
  var LINE_TEAM_PX = 80;
  var LINE_GAP_PX = 18;
  var LINE_LABEL_MAX = 4;
  var SPORTS_IDLE_TURN_MS = 10000;
  var OFFLINE_GRACE_MS = 15000;
  var SILENCE_MS = 30000;
  var SPORTS_OFFLINE_DROP_MS = 300000;
  var CALL_RETURN_MS = 60000;
  var SPORTS_STATES = ['pre', 'in', 'post', 'delayed'];
  var TINT_STRENGTH = 0.5;
  var TINT_MIN_CONTRAST = 5.5;
  var TINT_MIN_LUMINANCE = 0.022;
  var TINT_NEUTRAL = '3c4048';

  var SWIPE_MIN_PX = 60;
  var SWIPE_MAX_MS = 600;
  var SWIPE_MAX_SLOPE = 0.6;
  var TAP_MAX_MOVE_PX = 20;
  var DRAG_LOCK_PX = 12;
  var DRAG_COMMIT_FRAC = 0.3;
  var STAGE_WIDTH = 800;
  var STAGE_HEIGHT = 480;
  var LYRICS_LEAD_MS = 250;
  var SCROLL_RESUME_MS = 4000;
  var MOMENTUM_FRICTION = 0.95;
  var MOMENTUM_LAMBDA = -Math.log(MOMENTUM_FRICTION) / (1000 / 60);
  var MOMENTUM_MIN_V = 0.02;
  var MOMENTUM_MAX_V = 4;
  var VELOCITY_WINDOW_MS = 100;
  var VELOCITY_STALE_MS = 80;
  var RUBBER_BAND = 0.35;
  var SEEK_TAP_BACKOFF_MS = 200;
  var ARM_TIMEOUT_MS = 3000;

  var KNOB_SIGN = 1;
  var UP = 1;
  var DOWN = -1;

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

  function classifySwipe(dx, dy, dtMs) {
    var ax = Math.abs(dx);
    var ay = Math.abs(dy);
    if (ax < SWIPE_MIN_PX) return 0;
    if (dtMs >= SWIPE_MAX_MS) return 0;
    if (ay > ax * SWIPE_MAX_SLOPE) return 0;
    return dx < 0 ? 1 : -1;
  }

  function dragDecision(dx, dy, dtMs, width) {
    var sw = classifySwipe(dx, dy, dtMs);
    if (sw) return sw;
    var w = width || STAGE_WIDTH;
    if (Math.abs(dx) > w * DRAG_COMMIT_FRAC) return dx < 0 ? 1 : -1;
    return 0;
  }

  function dragAxis(dx, dy) {
    var ax = Math.abs(dx);
    var ay = Math.abs(dy);
    if (ax >= DRAG_LOCK_PX && ay < ax) return 'x';
    if (ay >= DRAG_LOCK_PX && ay >= ax) return 'y';
    return null;
  }

  function scrubTarget(fromMs, dx, lengthMs, width) {
    var w = width || STAGE_WIDTH;
    return clamp(fromMs + dx / w * lengthMs, 0, lengthMs);
  }

  function pageDirection(from, to, pages) {
    var list = pages || PAGES;
    var n = list.length;
    var d = ((list.indexOf(to) - list.indexOf(from)) % n + n) % n;
    if (d === 0) return 0;
    return d <= n / 2 ? 1 : -1;
  }

  function neighborPage(page, dir, pages) {
    var list = pages || PAGES;
    var n = list.length;
    var i = list.indexOf(page);
    if (i < 0) return list[0];
    return list[((i + (dir > 0 ? 1 : -1)) % n + n) % n];
  }

  function normalizePages(list) {
    if (!Array.isArray(list)) return PAGES.slice();
    var out = [];
    for (var i = 0; i < PAGES.length; i++) {
      if (PAGES[i] === 'nowplaying' || list.indexOf(PAGES[i]) >= 0) out.push(PAGES[i]);
    }
    return out;
  }

  function lyricsIndexAt(lines, posMs) {
    return lyricsIndex(lines, posMs + LYRICS_LEAD_MS);
  }

  var HANDLED_CODES = {
    Digit1: true, Digit2: true, Digit3: true, Digit4: true,
    KeyM: true, Enter: true, Escape: true
  };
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

  function formatDuration(ms) {
    if (typeof ms !== 'number' || !isFinite(ms) || ms < 0) ms = 0;
    var total = Math.floor(ms / 1000);
    var h = Math.floor(total / 3600);
    var m = Math.floor((total % 3600) / 60);
    var s = total % 60;
    if (h > 0) return h + ':' + pad2(m) + ':' + pad2(s);
    return m + ':' + pad2(s);
  }

  // BEGIN effectiveTimeOffset (copied verbatim into device/loader/index.html)
  /**
   * Offset (server - device ms) to use before the server has been heard from.
   * The Car Thing has no battery-backed clock: after a power-up it starts at
   * 2015-01-01, so the offset saved against that clock is ~11 years. Once the
   * device clock is right again (the PC sets it; the sleep daemon restores it at
   * boot), that stale offset would push the time years ahead: when the device
   * clock looks sane (2025 or later) and the saved offset is over a year, use the
   * device clock as is. Otherwise keep the saved offset.
   */
  var CLOCK_SANE_MS = 1735689600000;           // 2025-01-01T00:00:00Z
  var STALE_OFFSET_MS = 365 * 24 * 3600 * 1000;
  function effectiveTimeOffset(stored, deviceNowMs) {
    if (typeof stored !== 'number' || !isFinite(stored)) return 0;
    if (typeof deviceNowMs === 'number' && deviceNowMs >= CLOCK_SANE_MS &&
        Math.abs(stored) > STALE_OFFSET_MS) return 0;
    return stored;
  }
  // END effectiveTimeOffset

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

  function formatClock(ms, tzOffsetMin) {
    var p = dateParts(ms, tzOffsetMin);
    var h12 = p.h % 12;
    if (h12 === 0) h12 = 12;
    return h12 + ':' + pad2(p.m) + ' ' + (p.h < 12 ? 'AM' : 'PM');
  }

  function formatDate(ms, tzOffsetMin) {
    var p = dateParts(ms, tzOffsetMin);
    return DAYS[p.dow] + ', ' + MONTHS[p.month] + ' ' + p.day;
  }

  // ------------------------------------------------------------ lyrics helpers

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

  function centerOffset(geom, i) {
    var k = clamp(i < 0 ? 0 : i, 0, geom.tops.length - 1);
    return geom.centerY - (geom.tops[k] + geom.heights[k] / 2);
  }

  function scrollBounds(geom) {
    return { min: centerOffset(geom, geom.tops.length - 1), max: centerOffset(geom, 0) };
  }

  function rubberBand(y, b) {
    if (y > b.max) return b.max + (y - b.max) * RUBBER_BAND;
    if (y < b.min) return b.min + (y - b.min) * RUBBER_BAND;
    return y;
  }

  function momentumAt(y0, v0, dtMs) {
    var t = dtMs > 0 ? dtMs : 0;
    var e = Math.exp(-MOMENTUM_LAMBDA * t);
    return { y: y0 + v0 * (1 - e) / MOMENTUM_LAMBDA, v: v0 * e };
  }

  function momentumDuration(v0) {
    var a = Math.abs(v0);
    if (a <= MOMENTUM_MIN_V) return 0;
    return Math.log(a / MOMENTUM_MIN_V) / MOMENTUM_LAMBDA;
  }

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

  function lineAtY(geom, colY, yInViewport) {
    var cy = yInViewport - colY;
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

  function trackKeyOf(p) {
    if (!p) return null;
    function s(v) { return v === null || v === undefined ? '' : String(v); }
    return s(p.id) + '|' + s(p.title) + '|' + s(p.artist);
  }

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

  function initialsOf(name) {
    var words = String(name || '').replace(/^\s+|\s+$/g, '').split(/\s+/);
    var out = '';
    for (var i = 0; i < words.length && out.length < 4; i++) {
      if (i > 0 && i < words.length - 1) continue;
      var ch = Array.from(words[i])[0];
      if (ch) out += ch.toUpperCase();
    }
    return out || '?';
  }

  function normalizeCaps(c) {
    var out = {};
    for (var i = 0; i < DISCORD_CAPS.length; i++) out[DISCORD_CAPS[i]] = !!(c && c[DISCORD_CAPS[i]] === true);
    return out;
  }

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
        me: { mute: me.mute === true, deaf: me.deaf === true }
      }
    };
  }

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

  // ------------------------------------------------------------ sports helpers

  function textOrNull(v) {
    return typeof v === 'string' && v ? v : null;
  }

  function normalizeSide(s) {
    s = s && typeof s === 'object' ? s : {};
    return {
      abbr: textOrNull(s.abbr) || '?',
      score: isNum(s.score) ? s.score : null,
      color: typeof s.color === 'string' && /^[0-9a-f]{6}$/i.test(s.color) ? s.color : TINT_NEUTRAL,
      logoUrl: textOrNull(s.logoUrl),
      record: textOrNull(s.record),
      winner: s.winner === true
    };
  }

  function normalizeSituation(s) {
    if (!s || typeof s !== 'object') return null;
    var bases = Array.isArray(s.bases) && s.bases.length === 3 ?
      s.bases.map(function (b) { return b === true; }) : null;
    var out = {
      text: textOrNull(s.text) || '',
      possession: s.possession === 'away' || s.possession === 'home' ? s.possession : null,
      bases: bases,
      outs: isNum(s.outs) ? clamp(Math.round(s.outs), 0, 3) : null
    };
    return out.text || out.possession || bases || out.outs !== null ? out : null;
  }

  function normalizeColumns(c) {
    if (!c || typeof c !== 'object' || !Array.isArray(c.labels) || !c.labels.length) return null;
    var n = c.labels.length;
    var labels = c.labels.every(function (l) { return typeof l === 'string' && l.length > 0 && l.length <= LINE_LABEL_MAX; });
    function row(values) {
      return Array.isArray(values) && values.length === n && values.every(function (v) {
        return v === null || (isNum(v) && v >= 0 && v < 1000 && Math.floor(v) === v);
      });
    }
    return labels && row(c.away) && row(c.home) ?
      { labels: c.labels.slice(), away: c.away.slice(), home: c.home.slice() } : null;
  }

  function normalizeLineScore(l) {
    var parts = normalizeColumns(l);
    if (!parts) return null;
    var totals = l.totals === null || l.totals === undefined ? null : normalizeColumns(l.totals);
    if (l.totals && !totals) return null;
    parts.totals = totals;
    return parts;
  }

  function lineScoreModel(l) {
    function columns(c, total) {
      return c.labels.map(function (label, i) {
        return { label: label, away: c.away[i] === null ? '' : String(c.away[i]), home: c.home[i] === null ? '' : String(c.home[i]),
          total: total };
      });
    }
    var totals = l.totals ? columns(l.totals, true).slice(0, LINE_COLUMNS_MAX - 1) : [];
    var all = columns(l, false).slice(totals.length - LINE_COLUMNS_MAX).concat(totals);
    var columnPx = Math.min(LINE_COLUMN_PX, Math.floor(LINE_ROOM_PX / all.length));
    return {
      columns: all, columnPx: columnPx, teamPx: LINE_TEAM_PX, gapPx: LINE_GAP_PX,
      widthPx: LINE_TEAM_PX + all.length * columnPx + (totals.length ? LINE_GAP_PX : 0)
    };
  }

  function normalizeSports(msg) {
    var list = msg && Array.isArray(msg.games) ? msg.games : [];
    var out = [];
    var seen = {};
    for (var i = 0; i < list.length; i++) {
      var g = list[i];
      if (!g || typeof g !== 'object' || !textOrNull(g.id) || seen['=' + g.id]) continue;
      if (SPORTS_STATES.indexOf(g.state) < 0) continue;
      seen['=' + g.id] = true;
      out.push({
        id: g.id,
        league: textOrNull(g.league) || '',
        state: g.state,
        start: isNum(g.start) ? g.start : null,
        period: textOrNull(g.period),
        clock: textOrNull(g.clock),
        channel: textOrNull(g.channel),
        away: normalizeSide(g.away),
        home: normalizeSide(g.home),
        situation: normalizeSituation(g.situation),
        lineScore: normalizeLineScore(g.lineScore),
        staleSince: isNum(g.staleSince) ? g.staleSince : null
      });
    }
    return out;
  }

  function luminance(rgb) {
    var lin = rgb.map(function (v) {
      var c = v / 255;
      return c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
  }

  function whiteContrast(rgb) {
    return 1.05 / (luminance(rgb) + 0.05);
  }

  function teamTint(hex) {
    var n = parseInt(hex, 16);
    var full = [n >> 16 & 255, n >> 8 & 255, n & 255];
    function at(k) { return full.map(function (v) { return Math.round(v * k); }); }
    var k = TINT_STRENGTH;
    while (k > 0.1 && whiteContrast(at(k)) < TINT_MIN_CONTRAST) k -= 0.02;
    while (k < 1 && luminance(at(k)) < TINT_MIN_LUMINANCE) k = Math.min(1, k + 0.02);
    return at(k);
  }

  function scoreRoll(from, to, sameSize) {
    if (from === to || !/^\d{1,3}$/.test(from) || !/^\d{1,3}$/.test(to)) return null;
    var length = Math.max(from.length, to.length);
    var digits = [];
    var rolling = 0;
    for (var i = 0; i < length; i++) {
      var was = from.charAt(from.length - 1 - i);
      var is = to.charAt(to.length - 1 - i);
      digits.unshift({ from: was, to: is, delay: was === is ? null : rolling++ * SPORTS_ROLL_STEP_MS });
    }
    var rolled = SPORTS_ROLL_MS + (rolling - 1) * SPORTS_ROLL_STEP_MS;
    var shrinks = to.length < from.length;
    return {
      up: Number(to) > Number(from),
      digits: digits,
      rollMs: SPORTS_ROLL_MS,
      shift: from.length === to.length ? null : {
        short: Math.min(from.length, to.length), sameSize: !!sameSize, back: shrinks, delay: shrinks ? rolled : 0, ms: SPORTS_ROLL_SHIFT_MS
      },
      ms: rolled + (shrinks ? SPORTS_ROLL_SHIFT_MS : 0)
    };
  }

  function formatAge(ms) {
    var min = Math.floor(ms / 60000);
    return min < 1 ? '<1 min ago' : min + ' min ago';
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
    var heardAt = t0;
    var offset = typeof opts.timeOffset === 'number' && isFinite(opts.timeOffset) ? opts.timeOffset : 0;
    var tzOffsetMin = typeof opts.tzOffsetMinutes === 'number' && isFinite(opts.tzOffsetMinutes) ? opts.tzOffsetMinutes : null;

    var hasState = false;
    var volume = { level: 0, muted: false, target: 'system', playerId: null, name: 'System', iconUrl: null };
    var volumeKnown = false;
    var volumeCompared = false;
    var volumeAck = 0;
    var players = [];
    var pinned = null;
    var player = null;
    var mic = null;

    var resume = (device && opts.resume) || {};
    var page = PAGES.indexOf(resume.page) >= 0 ? resume.page : 'nowplaying';
    var enabledPages = PAGES.slice();
    var pages = PAGES.slice();
    var pageDir = 1;

    var dc = {
      status: 'off',
      call: null,
      stopAt: {},
      slots: {},
      rosterPage: 0,
      returnTo: 'nowplaying',
      holdAt: -Infinity,
      returning: resume.page === 'discord',
      returnUntil: Infinity,
      sel: null,
      selSlot: -1,
      opt: {},
      caps: normalizeCaps(null),
      meOpt: {},
      leaveHold: null,
      sheet: null
    };
    var tapCycles = opts.sportsTapCycles === undefined ? SPORTS_TAP_CYCLES : !!opts.sportsTapCycles;
    var sp = { games: [], cur: null, picked: false, dir: 1, rolls: { away: null, home: null }, turns: 0 };
    var lyricsOff = false;
    var lyricsReturn = false;
    var clockAuto = resume.clockAuto === true;
    var dimmed = resume.dimmed === true;
    var relight = false;
    var notPlayingSince = t0;
    var lastInputAt = t0;

    var held = {};
    var seek = null;
    var scrub = null;
    var armed = false;
    var armTouchEndAt = 0;
    var seekOut = { target: 0, pending: false, lastSentAt: -Infinity, lastSentMs: null };
    var positionHoldUntil = -Infinity;
    var reported = null;
    var gesture = null;

    var pendingVol = [];
    var nextVolId = 1;
    var volumeShownAt = -Infinity;
    var toast = null;
    var awaitingCycle = false;

    var lyGeom = null;
    var lsc = { mode: 'follow', y: 0, from: 0, v0: 0, t0: 0, samples: [], lastAt: 0, selected: null };

    var lyricsByKey = {};
    var lyricsKeys = [];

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

    function positionHeld(now) {
      return !!(seek || scrub) || now < positionHoldUntil;
    }

    function showReportedPosition(now) {
      if (!player || !reported || positionHeld(now - REPORT_GRACE_MS)) return;
      player.positionMs = reported.positionMs;
      player.positionAt = reported.positionAt;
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
      relight = false;
      if (device) emit({ type: 'backlight', on: !v });
    }

    function volumeDisplay() {
      var lvl = volume.level;
      var muted = volume.muted;
      for (var i = 0; i < pendingVol.length; i++) {
        var s = pendingVol[i].steps;
        lvl = clamp(lvl + s * cfg.volumeStep, 0, 100);
        if (s > 0) muted = false;
      }
      return { level: Math.round(lvl), muted: muted };
    }

    function volumeVisible(now) {
      return volumeKnown && now - volumeShownAt < VOLUME_OVERLAY_MS;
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

    function wakeIfNeeded(now) {
      lastInputAt = now;
      var woke = false;
      if (dimmed) {
        setDimmed(false);
        woke = true;
      }
      if (clockAuto) {
        clockAuto = false;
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
      var topics = enabledPages.indexOf('lyrics') >= 0 ? ['lyrics'] : [];
      if (page === 'sports') topics.push('sports');
      emit({ type: 'subscribe', topics: topics });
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

    function lyricsReady() {
      if (page !== 'lyrics' || currentView() !== 'lyrics' || !lyGeom) return false;
      var lines = currentLyricLines();
      return !!(lines && lyGeom.key === trackKeyOf(player) && lyGeom.tops.length === lines.length);
    }

    function followOffset(now) {
      return centerOffset(lyGeom, lyricsIndexAt(currentLyricLines(), positionMs(now)));
    }

    function momentumState(now) {
      var b = scrollBounds(lyGeom);
      var dur = momentumDuration(lsc.v0);
      var t = Math.min(now - lsc.t0, dur);
      var m = momentumAt(lsc.from, lsc.v0, t);
      if (m.y > b.max || m.y < b.min) return { y: clamp(m.y, b.min, b.max), done: true, at: now };
      return { y: m.y, done: now - lsc.t0 >= dur, at: lsc.t0 + dur };
    }

    function scrollOffset(now) {
      if (lsc.mode === 'follow') return followOffset(now);
      if (lsc.mode === 'momentum') return momentumState(now).y;
      return lsc.y;
    }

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
        lsc.from = scrollOffset(now);
        lsc.mode = 'drag';
        lsc.samples = [];
      }
      var raw = lsc.from + (gesture.y - gesture.y0);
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
        lsc.y = clamp(lsc.y, b.min, b.max);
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
      if (g.stopTap) return 'momentum-stop';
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
        resetScroll();
        return 'tap-seek';
      }
      if (lsc.mode === 'follow') {
        lsc.y = colY;
        lsc.mode = 'idle';
      } else if (lsc.mode === 'momentum') {
        lsc.y = colY;
        lsc.mode = 'idle';
      }
      lsc.selected = i;
      return 'tap-select';
    }

    function setLyricsGeometry(key, geom) {
      if (!geom || !geom.tops || !geom.tops.length) { lyGeom = null; resetScroll(); return; }
      if (!lyGeom || lyGeom.key !== key) resetScroll();
      lyGeom = {
        key: key, centerY: geom.centerY, top: geom.top, left: geom.left,
        width: geom.width, height: geom.height,
        tops: geom.tops.slice(), heights: geom.heights.slice()
      };
    }

    function scrollFrame(now) {
      advanceScroll(now);
      if (!lyricsReady()) return { mode: 'follow', y: null };
      return { mode: lsc.mode, y: scrollOffset(now) };
    }

    function lyricsStatus() {
      if (lyricsOff || (hasState && !(player && player.title))) return 'none';
      var e = player && lyricsByKey[trackKeyOf(player)];
      return e ? e.status : 'loading';
    }

    // An error keeps the page, so opening it can try again.
    function lyricsAvailable() {
      var s = lyricsStatus();
      return s === 'ok' || s === 'error' || (s === 'loading' && page === 'lyrics');
    }

    function pageList() {
      var list = enabledPages.filter(function (n) { return n !== 'lyrics' || lyricsAvailable(); });
      if (sp.games.length) list.push('sports');
      if (discordActive()) list.push('discord');
      return list;
    }

    function goPage(name, now, dir, auto) {
      if (!auto) {
        lyricsReturn = false;
        dc.returning = false;
      }
      if (pages.indexOf(name) < 0) return false;
      clockAuto = false;
      if (name === page) return false;
      pageDir = dir || pageDirection(page, name, pages) || 1;
      if (name === 'discord') dc.returnTo = page;
      var sportsTopic = name === 'sports' || page === 'sports';
      if (seek) exitSeek('keep', now);
      if (scrub) endScrub(now);
      page = name;
      if (toast && toast.kind === 'track' && page !== 'discord') toast = null;
      validateSelection();
      closeSheet();
      dc.leaveHold = null;
      resetScroll();
      if (armed) disarm(now);
      pages = pageList();
      if (name === 'sports') anchorGame();
      clearRolls();
      if (sportsTopic || (name === 'lyrics' && lyricsStatus() === 'error')) sendSubscription();
      return true;
    }

    function stepPage(dir, now) {
      if (pages.length < 2) return;
      goPage(neighborPage(page, dir, pages), now, dir > 0 ? 1 : -1);
    }

    function setPages(list, now) {
      enabledPages = normalizePages(list);
      rebuildPages(now);
    }

    function discordActive() {
      return dc.status === 'reconnecting' || !!dc.call;
    }

    function rebuildPages(now) {
      var old = pages;
      pages = pageList();
      if (pages.indexOf(page) >= 0) {
        if (lyricsReturn && page === 'nowplaying' && lyricsStatus() === 'ok' && pages.indexOf('lyrics') >= 0 &&
            !clockAuto && !seek && !scrub && !armed && !gesture) {
          lyricsReturn = false;
          goPage('lyrics', now, 0, true);
        }
        return;
      }
      lyricsReturn = page === 'lyrics' && enabledPages.indexOf('lyrics') >= 0;
      var target = 'nowplaying';
      if (page === 'discord' && pages.indexOf(dc.returnTo) >= 0) target = dc.returnTo;
      var dir = old.indexOf(page) >= 0 && old.indexOf(target) >= 0 ? pageDirection(page, target, old) : 0;
      goPage(target, now, dir || -1, true);
    }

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
      if (connected && dc.returning && dc.call) {
        dc.returning = false;
        if (now <= dc.returnUntil) goPage('discord', now, 0, true);
      }
      if (connected && page === 'discord' && discordActive()) {
        clockAuto = false;
        setDimmed(false);
      }
      validateSelection();
      validateControls();
    }

    // ---------------------------------------------------- per-person volume (v7.1)

    function findPerson(id) {
      if (!dc.call || id === null) return null;
      var list = dc.call.participants;
      for (var i = 0; i < list.length; i++) if (list[i].id === id) return list[i];
      return null;
    }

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

    function validateSelection() {
      if (dc.sel === null) return;
      var p = findPerson(dc.sel);
      if (!selectable(p) || dc.slots[p.id] !== dc.selSlot) dc.sel = null;
    }

    function selectedPerson() {
      validateSelection();
      return findPerson(dc.sel);
    }

    function tileTap(index, now) {
      if (!dc.call) return null;
      var want = dc.rosterPage * ROSTER_SIZE + index;
      var p = null;
      for (var i = 0; i < dc.call.participants.length; i++) {
        if (dc.slots[dc.call.participants[i].id] === want) { p = dc.call.participants[i]; break; }
      }
      if (!selectable(p)) return null;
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
      dc.sel = null;
      dc.sheet = { mode: 'loading', at: now, channels: [], page: 0, pick: null, callKey: callKey() };
      return 'move-open';
    }

    function closeSheet() {
      dc.sheet = null;
    }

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

    function sheetTap(zone, now) {
      var sh = dc.sheet;
      if (zone === 'dc-sheet') return null;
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
      if (zone && zone.indexOf('dc-sheet-') === 0) return null;
      closeSheet();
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
              frac: vol / DISCORD_USER_MAX,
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
        selected: selected,
        controls: controlsModel(now),
        sheet: sheetModel()
      };
    }

    // ---------------------------------------------------------------- sports

    function gameIndex() {
      for (var i = 0; i < sp.games.length; i++) if (sp.games[i].id === sp.cur) return i;
      return 0;
    }

    function anchorGame() {
      var g = sp.games[sp.picked ? gameIndex() : 0];
      sp.cur = g ? g.id : null;
    }

    function clearRolls() {
      sp.rolls.away = null;
      sp.rolls.home = null;
    }

    function rollIfChanged(side, before, after, now) {
      var from = before[side].score;
      var to = after[side].score;
      if (from === null || to === null || from === to) return;
      sp.rolls[side] = { at: now, turn: ++sp.turns, roll: scoreRoll(String(from), String(to), SPORTS_ALWAYS_WIDE[after.league]) };
    }

    function rollModel(side, now) {
      var r = sp.rolls[side];
      if (!r || !r.roll || now - r.at >= r.roll.ms) return null;
      return Object.assign({ turn: r.turn, elapsed: now - r.at }, r.roll);
    }

    function onSports(msg, now) {
      updateOffset(msg, now);
      var index = gameIndex();
      var before = sp.games[index];
      sp.games = normalizeSports(msg);
      var kept = sp.games.some(function (g) { return g.id === sp.cur; });
      if (!kept) sp.picked = false;
      if (page !== 'sports' && !sp.picked) sp.cur = null;
      else if (!kept) {
        var next = sp.games[Math.min(index, sp.games.length - 1)];
        sp.cur = next ? next.id : null;
        clearRolls();
      }
      var after = sp.games[gameIndex()];
      if (page === 'sports' && before && after && before.id === after.id && before.state !== 'pre' &&
          after.state !== 'pre' && after.staleSince === null) {
        rollIfChanged('away', before, after, now);
        rollIfChanged('home', before, after, now);
      }
      rebuildPages(now);
    }

    function stepGame(dir) {
      var n = sp.games.length;
      if (page !== 'sports' || n < 2) return false;
      sp.cur = sp.games[(gameIndex() + dir + n) % n].id;
      sp.dir = dir;
      sp.picked = true;
      clearRolls();
      return true;
    }

    function gameStep(dir, now) {
      if (wakeIfNeeded(now)) return true;
      return stepGame(dir > 0 ? 1 : -1);
    }

    function stopOfflinePlayer(now) {
      if (connected || !isPlaying() || now - offlineSince < OFFLINE_GRACE_MS) return;
      setLocalPosition(positionMs(now), now);
      player.status = 'Stopped';
    }

    function dropOfflineGames(now) {
      if (connected || !sp.games.length || now - offlineSince < SPORTS_OFFLINE_DROP_MS) return;
      onSports({ games: [] }, now);
    }

    function gameAge(g, now) {
      if (!connected && now - offlineSince >= OFFLINE_GRACE_MS) {
        return Math.max(now - offlineSince, g.staleSince === null ? 0 : serverNow(now) - g.staleSince);
      }
      return g.staleSince === null ? null : Math.max(0, serverNow(now) - g.staleSince);
    }

    function sideModel(g, side, now) {
      var t = g[side];
      var other = g[side === 'away' ? 'home' : 'away'];
      return {
        abbr: t.abbr,
        score: t.score === null || g.state === 'pre' ? '' : String(t.score),
        tint: teamTint(t.color).join(','),
        logoUrl: t.logoUrl,
        record: g.state === 'pre' ? t.record || '' : '',
        lost: g.state === 'post' && other.winner && !t.winner,
        ball: g.state === 'in' && !!g.situation && g.situation.possession === side,
        wide: !!SPORTS_ALWAYS_WIDE[g.league],
        roll: rollModel(side, now)
      };
    }

    function gameModel(g, now) {
      var age = gameAge(g, now);
      var stale = age !== null;
      var status = g.period || { pre: '', in: 'Live', post: 'Final', delayed: 'Delayed' }[g.state];
      var top = '';
      var main = status;
      var sub = '';
      var kind = 'word';
      if (g.state === 'pre') {
        main = g.start === null ? '' : formatClock(g.start, tzOffsetMin);
        sub = stale ? formatAge(age) : g.channel || '';
        kind = 'start';
      } else if (stale) {
        top = status;
        main = formatAge(age);
        kind = 'age';
      } else if (g.state === 'in' && g.clock) {
        top = status;
        main = g.clock;
        kind = 'clock';
      }
      var s = g.state === 'in' || g.state === 'delayed' ? g.situation : null;
      var said = !!s && (!!s.text || !!s.bases || s.outs !== null);
      return {
        id: g.id, league: g.league, state: g.state, stale: stale,
        top: top, main: main, sub: sub, kind: kind,
        away: sideModel(g, 'away', now),
        home: sideModel(g, 'home', now),
        text: s ? s.text : '',
        bases: s ? s.bases : null,
        outs: s ? s.outs : null,
        lineScore: g.state === 'pre' || said || !g.lineScore ? null : lineScoreModel(g.lineScore)
      };
    }

    function idleGame(now) {
      var shown = sp.games.filter(function (g) {
        if (g.state === 'pre') return g.start !== null;
        return g.state !== 'post' && g.away.score !== null && g.home.score !== null;
      });
      if (!shown.length) return null;
      var turn = Math.floor(serverNow(now) / SPORTS_IDLE_TURN_MS);
      var g = shown[turn % shown.length];
      var m = gameModel(g, now);
      var words = g.state === 'pre' ? [m.main, m.stale ? m.sub : ''] : [m.top, m.main];
      return { id: m.id, away: m.away, home: m.home, stale: m.stale, text: words.filter(Boolean).join(m.stale ? ' \u00b7 ' : ' ') };
    }

    function sportsModel(now) {
      var g = sp.games[gameIndex()];
      return {
        count: sp.games.length,
        index: gameIndex(),
        dir: sp.dir,
        game: g ? gameModel(g, now) : null,
        idle: idleGame(now)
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
      if (ms === seekOut.lastSentMs && now - seekOut.lastSentAt < SEEK_HOLD_MS) return;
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
      if (armed) disarm(now);
      return true;
    }

    function seekStep(dir, now) {
      var cur = positionMs(now);
      seek.lastDetentAt = now;
      queueSeek(clamp(cur + dir * cfg.seekStepMs, 0, player.lengthMs), now);
    }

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
        if (currentView() === 'nowplaying') enterSeek(now);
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
        held[code] = { downAt: now, fired: true };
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
        exitSeek('keep', now);
      }

      if (dc.sheet && code === 'Escape') {
        closeSheet();
        held[code] = { downAt: now, fired: true };
        return true;
      }

      if (selectedPerson()) {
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

    function pageStep(dir, now) {
      if (wakeIfNeeded(now)) return true;
      stepPage(dir > 0 ? 1 : -1, now);
      return true;
    }

    function setPage(name, now) {
      if (wakeIfNeeded(now)) return true;
      return goPage(name, now);
    }

    function pointerDown(x, y, zone, barRect, now) {
      gesture = { x0: x, y0: y, t0: now, x: x, y: y, zone: zone || null, swallow: false, axis: null };
      if (wakeIfNeeded(now)) {
        gesture.swallow = true;
        return true;
      }
      validateControls();
      if (dc.sheet) {
        gesture.modal = true;
        return true;
      }
      if (gesture.zone === 'dc-leave' && callControlsOn() && dc.caps.leave) {
        gesture.leave = true;
        dc.leaveHold = { at: now, fired: false };
        return true;
      }
      if (lsc.mode === 'momentum' && lyricsReady()) {
        lsc.y = scrollOffset(now);
        lsc.mode = 'idle';
        gesture.stopTap = true;
      }
      if (lsc.mode !== 'follow') lsc.lastAt = now;
      if (armed && currentView() === 'nowplaying' && canSeekNow()) {
        gesture.armed = true;
        gesture.scrubFrom = positionMs(now);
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
        dc.leaveHold = null;
      }
      if (gesture.modal) return true;
      if (!gesture.axis) gesture.axis = dragAxis(x - gesture.x0, y - gesture.y0);
      if (gesture.armed) {
        if (gesture.axis === 'x') {
          if (!scrub) scrub = { from: gesture.scrubFrom };
          scrubTo(x, now);
        }
        return true;
      }
      if (gesture.axis === 'y' && lyricsReady()) lyricsDragMove(now);
      return true;
    }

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
          fireLeave(now);
          dc.leaveHold = null;
          return 'leave';
        }
        if (lh && lh.fired) return 'leave';
        if (isTap) return 'leave-cancel';
      }

      if (g.armed) {
        armTouchEndAt = now;
        if (g.axis === 'x') {
          if (!scrub) scrub = { from: g.scrubFrom };
          gesture = g;
          scrubTo(g.x, now);
          gesture = null;
          endScrub(now);
          return 'scrub';
        }
        if (!isTap) return null;
        disarm(now);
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
        var vs = page === 'sports' ? dragDecision(dy, dx, now - g.t0, STAGE_HEIGHT) : 0;
        if (vs && stepGame(vs)) return vs > 0 ? 'game-next' : 'game-prev';
        return null;
      }
      var sw = 0;
      if (g.axis === 'x') sw = dragDecision(dx, dy, now - g.t0, STAGE_WIDTH);
      else if (!g.axis) sw = classifySwipe(dx, dy, now - g.t0);
      if (g.axis === 'x' && !sw) return 'drag-cancel';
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
      if (tapCycles && stepGame(1)) return 'game-next';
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
      for (var code in held) {
        if (!Object.prototype.hasOwnProperty.call(held, code)) continue;
        var h = held[code];
        if (!h.fired && now - h.downAt >= cfg.longPressMs) {
          h.fired = true;
          if (!h.dcSel) doLong(code, now);
        }
      }

      flushSeekOut(now, false);
      advanceScroll(now);
      if (armed && !gesture && (now - armTouchEndAt >= ARM_TIMEOUT_MS || !canSeekNow() || page !== 'nowplaying')) {
        disarm(now);
      }
      if (seek && !scrub && now - seek.lastDetentAt >= cfg.seekIdleMs) exitSeek('keep', now);
      showReportedPosition(now);

      if (pendingVol.length && now - pendingVol[0].at > VOLUME_PENDING_TTL_MS) {
        var keep = [];
        for (var i = 0; i < pendingVol.length; i++) {
          if (now - pendingVol[i].at <= VOLUME_PENDING_TTL_MS) keep.push(pendingVol[i]);
        }
        pendingVol = keep;
      }

      expireOptimistic(now);
      validateControls();
      if (relight && connected) {
        relight = false;
        emit({ type: 'backlight', on: !dimmed });
      }
      stopOfflinePlayer(now);
      dropOfflineGames(now);
      if (dc.leaveHold && !dc.leaveHold.fired && gesture && gesture.leave &&
          now - dc.leaveHold.at >= DISCORD_LEAVE_HOLD_MS) {
        fireLeave(now);
      }
      if (dc.sheet && dc.sheet.mode === 'loading' && now - dc.sheet.at >= DISCORD_SHEET_LOAD_MS) closeSheet();
      var away = !connected && now - offlineSince >= OFFLINE_GRACE_MS;
      if ((page === 'discord' && discordActive() && !away) || selectedPerson()) dc.holdAt = now;

      if (!isPlaying()) {
        if (notPlayingSince === null) notPlayingSince = now;
        var idleFrom = Math.max(notPlayingSince, lastInputAt, dc.holdAt);
        if ((page === 'nowplaying' || (page === 'discord' && away)) && !clockAuto && !seek && !scrub && !gesture &&
            now - idleFrom >= cfg.autoClockMs) {
          clockAuto = true;
        }
        if (!dimmed && now - idleFrom >= cfg.dimMs) setDimmed(true);
      }
    }

    // ------------------------------------------------------------ messages

    function onHello(msg, now) {
      updateOffset(msg, now);
      heardAt = now;
      if (msg && msg.config) cfg = mergeConfig(cfg, msg.config);
      connected = true;
      dc.returnUntil = now + CALL_RETURN_MS;
      pendingVol = [];
      if (device) emit({ type: 'backlight', on: !dimmed });
      if (msg && msg.config) setPages(msg.config.pages, now);
      sendSubscription();
    }

    function heard(now) {
      if (device && connected && now - heardAt >= SILENCE_MS) relight = true;
      heardAt = now;
    }

    function onState(msg, now) {
      if (!msg) return;
      heard(now);
      updateOffset(msg, now);
      var before = volumeCompared ? volumeDisplay() : null;
      var volumeRead = msg.audioAvailable !== false;

      var targetChanged = false;
      if (msg.volume && volumeRead) {
        var nv = normalizeVolume(msg.volume, volume.level);
        targetChanged = volumeKnown && (nv.target !== volume.target || nv.playerId !== volume.playerId);
        if (targetChanged) pendingVol = [];
        volume = nv;
        volumeKnown = true;
        volumeCompared = true;
      }
      volumeAck = typeof msg.volumeAck === 'number' ? msg.volumeAck : 0;
      var keep = [];
      for (var i = 0; i < pendingVol.length; i++) {
        if (!volumeRead || pendingVol[i].id > volumeAck) keep.push(pendingVol[i]);
      }
      pendingVol = keep;
      players = Array.isArray(msg.players) ? msg.players : [];
      pinned = msg.pinned || null;

      if (msg.mic && typeof msg.mic === 'object') {
        var nextMic = { present: !!msg.mic.present, muted: !!msg.mic.muted, name: msg.mic.name || '' };
        if (mic && mic.present && nextMic.present && mic.muted !== nextMic.muted) {
          showToast(micToastName(nextMic.name), now, nextMic.muted ? 'mic-muted' : 'mic-live');
        }
        mic = nextMic;
      }

      var wasPlaying = isPlaying();
      var prev = player;
      var next = copyPlayer(msg.player);
      var samePlayerTrack = !!(prev && next && prev.id === next.id && prev.title === next.title);

      if (!samePlayerTrack) {
        seekOut.pending = false;
        seekOut.lastSentMs = null;
        scrub = null;
        armed = false;
        resetScroll();
      }
      if (seek) {
        var stillOk = next && next.id === seek.playerId && next.title === seek.title &&
          next.canSeek && typeof next.lengthMs === 'number' && next.lengthMs > 0;
        if (!stillOk) {
          seek = null;
          seekOut.pending = false;
        }
      }
      reported = next && { positionMs: next.positionMs, positionAt: next.positionAt };
      if (samePlayerTrack && positionHeld(now)) {
        next.positionMs = prev.positionMs;
        next.positionAt = prev.positionAt;
        if (!seek && !scrub && prev.status !== next.status) {
          var p = positionMs(now);
          next.positionMs = p;
          next.positionAt = serverNow(now);
        }
      }
      player = next;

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
        var after = volumeDisplay();
        if (after.level !== before.level || after.muted !== before.muted) volumeShownAt = now;
      }
      hasState = true;
      rebuildPages(now);
    }

    function onLyrics(msg, now) {
      if (!msg) return;
      if (msg.status === 'disabled') { lyricsOff = true; rebuildPages(now); return; }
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
      if (!lyricsByKey[msg.trackKey]) lyricsKeys.push(msg.trackKey);
      lyricsByKey[msg.trackKey] = { status: status, lines: lines, key: msg.trackKey };
      while (lyricsKeys.length > 4) delete lyricsByKey[lyricsKeys.shift()];
      rebuildPages(now);
    }

    function onMacroResult(msg, now) {
      if (!msg) return;
      var label = msg.label || ('Macro ' + msg.slot);
      if (msg.phase === 'started') showToast('▶ ' + label, now, 'macro');
      else if (msg.phase === 'failed') showToast('✗ ' + label + ' failed', now, 'error');
    }

    function micToastName(name) {
      var trimmed = String(name || '').trim();
      if (!trimmed) return 'Microphone';
      return trimmed.length > MIC_TOAST_NAME_MAX ? trimmed.slice(0, MIC_TOAST_NAME_MAX - 1).trim() + '\u2026' : trimmed;
    }

    function onMessage(msg, now) {
      if (!msg || typeof msg !== 'object') return false;
      switch (msg.type) {
        case 'hello': onHello(msg, now); return true;
        case 'state': onState(msg, now); return true;
        case 'alive': heard(now); updateOffset(msg, now); return true;
        case 'lyrics': onLyrics(msg, now); return true;
        case 'macro_result': onMacroResult(msg, now); return true;
        case 'discord': onDiscord(msg, now); return true;
        case 'sports': onSports(msg, now); return true;
        case 'discord_channels': onChannels(msg); return true;
        case 'toast':
          if (typeof msg.text === 'string' && msg.text) showToast(msg.text, now);
          if (dc.sheet && dc.sheet.mode === 'loading') closeSheet();
          return true;
        default: return false;
      }
    }

    function onDisconnect(now) {
      if (connected) offlineSince = now;
      connected = false;
      dc.returning = (page === 'discord' && discordActive()) || (dc.returning && now <= dc.returnUntil);
      pendingVol = [];
      volumeCompared = false;
      reported = null;
      seek = null;
      scrub = null;
      seekOut.pending = false;
      awaitingCycle = false;
      dc.sel = null;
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
      if (lyricsOff || enabledPages.indexOf('lyrics') < 0) {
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
        pages: pages,
        pageDir: pageDir,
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
        hasTimeline: !!(len && len > 0),
        canScrub: canSeekNow(),
        progress: len ? clamp(pos / len, 0, 1) : 0,
        elapsedText: formatDuration(pos),
        totalText: len ? formatDuration(len) : '-:--',
        seeking: !!seek,
        seekArmed: armed,
        scrubbing: !!scrub,
        drag: gesture && !gesture.swallow && !gesture.armed && !gesture.modal && !scrub && gesture.axis === 'x' && pages.length > 1 ?
          { dx: gesture.x - gesture.x0 } : null,
        volume: {
          visible: volumeVisible(now),
          level: vd.level,
          muted: vd.muted,
          target: volume.target,
          playerId: volume.playerId,
          name: volume.name,
          iconUrl: volume.iconUrl
        },
        micMuted: !!(mic && mic.present && mic.muted),
        toast: toastOn ? toast.text : null,
        toastKind: toastOn ? toast.kind : null,
        lyrics: lyricsModel(pos, now),
        discord: discordModel(now),
        sports: sportsModel(now),
        quiet: !isPlaying() && !gesture && !toastOn && !volumeVisible(now) &&
          (dimmed || currentView() === 'clock' || currentView() === 'sports' ||
            (currentView() === 'lyrics' && !connected && lsc.mode === 'follow'))
      };
    }

    return {
      keyDown: keyDown,
      keyUp: keyUp,
      wheel: wheel,
      knob: knob,
      pageStep: pageStep,
      gameStep: gameStep,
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
      onMacroResult: onMacroResult,
      onDiscord: onDiscord,
      rosterStep: rosterStep,
      onDisconnect: onDisconnect,
      takeCommands: takeCommands,
      render: render,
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
        return device && (connected ? now - heardAt >= SILENCE_MS : now - offlineSince >= OFFLINE_GRACE_MS);
      },
      recoveryState: function () { return { page: page, clockAuto: clockAuto, dimmed: dimmed }; },
      pendingVolume: function () { return pendingVol.slice(); },
      volumeDisplay: volumeDisplay,
      positionMs: positionMs
    };
  }

  function steadyClock(wall, ticks) {
    var start = wall() - ticks();
    return function () { return Math.round(start + ticks()); };
  }

  function createFailedImages() {
    var at = {};
    return {
      has: function (url) { return at[url] !== undefined; },
      add: function (url, now) {
        for (var u in at) if (now - at[u] > 2 * IMAGE_RETRY_MS) delete at[u];
        at[url] = now;
      },
      retry: function (url, now) {
        if (at[url] === undefined || now - at[url] < IMAGE_RETRY_MS) return false;
        at[url] = now;
        return true;
      },
      remove: function (url) { delete at[url]; },
      clear: function () { at = {}; },
      size: function () { return Object.keys(at).length; }
    };
  }

  return {
    createControls: createControls,
    steadyClock: steadyClock,
    createFailedImages: createFailedImages,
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
    formatDuration: formatDuration,
    formatClock: formatClock,
    formatDate: formatDate,
    effectiveTimeOffset: effectiveTimeOffset,
    CLOCK_SANE_MS: CLOCK_SANE_MS,
    PAGES: PAGES,
    normalizePages: normalizePages,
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
    normalizeSports: normalizeSports,
    teamTint: teamTint,
    whiteContrast: whiteContrast,
    formatAge: formatAge,
    SPORTS_TAP_CYCLES: SPORTS_TAP_CYCLES,
    scoreRoll: scoreRoll,
    lineScoreModel: lineScoreModel,
    LINE_COLUMNS_MAX: LINE_COLUMNS_MAX,
    SPORTS_IDLE_TURN_MS: SPORTS_IDLE_TURN_MS,
    OFFLINE_GRACE_MS: OFFLINE_GRACE_MS,
    SPORTS_OFFLINE_DROP_MS: SPORTS_OFFLINE_DROP_MS,
    normalizeCaps: normalizeCaps,
    normalizeChannels: normalizeChannels,
    LYRICS_STATUS_TEXT: LYRICS_STATUS_TEXT,
    DEFAULT_CONFIG: DEFAULT_CONFIG,
    VOLUME_OVERLAY_MS: VOLUME_OVERLAY_MS,
    TOAST_MS: TOAST_MS,
    SEEK_THROTTLE_MS: SEEK_THROTTLE_MS
  };
});

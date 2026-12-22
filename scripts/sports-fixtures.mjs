#!/usr/bin/env node
import { mkdir, readFile, readdir, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const USAGE = `usage:
  sports-fixtures.mjs           writes rust/tests/fixtures/sports/
  sports-fixtures.mjs --check   fails if a file there differs from what this script makes

Every team, score, play and time in these files is invented here. Replies recorded from ESPN
must not be committed: change this script instead.`;

const TARGET = join(dirname(fileURLToPath(import.meta.url)), "../rust/tests/fixtures/sports");
const SECOND = 1000;
const MINUTE = 60 * SECOND;

// ---- invented teams ----

const TEAMS = {
  nfl: [
    ["9101", "HAR", "Harbor City Herons", "c2452d", "f2c14e"],
    ["9102", "PIN", "Pine Valley Pioneers", "2456a6", "ffffff"],
    ["9103", "GRA", "Granite Peak Goats", "0b1d33", "e8692a"],
    ["9104", "TID", "Tidewater Terns", "f4f4f4", "1d3a6b"],
    ["9105", "ASH", "Ashford Anvils", "000000", "ffffff"],
    ["9106", "EMB", "Ember Falls Embers", "b83a2e", "000000"],
    ["9107", "MOS", "Mossbank Badgers", "12351f", "000000"],
    ["9108", "CLO", "Cloverfield Crickets", "7a3fa0", "c9b037"],
  ],
  nba: [
    ["9201", "RIV", "Riverbend Rooks", "1f7a5c", "f0d9a0"],
    ["9202", "SUM", "Summit Springs Yaks", "d9541e", "1a1a1a"],
    ["9203", "LAN", "Lantern Bay Lamps", "101828", "f5b82e"],
    ["9204", "COP", "Copper Hill Kettles", "a8562a", "ffffff"],
    ["9205", "WIL", "Willow Creek Otters", "3c78c8", "0a0a0a"],
    ["9206", "FER", "Fernwood Foxes", "ffffff", "8c2f39"],
  ],
  mlb: [
    ["9301", "CED", "Cedar Falls Comets", "17406d", "e0b04a"],
    ["9302", "LIN", "Linden Larks", "8e2433", "ffffff"],
    ["9303", "BRI", "Brighton Bay Buoys", "00857c", "f7f7f7"],
    ["9304", "DUN", "Dune Harbor Dromedaries", "2b1c10", "f0a830"],
    ["9305", "OPA", "Opal Coast Owls", "5b3d8f", "bfc7cf"],
    ["9306", "THI", "Thistledown Thrushes", "97283a", "101010"],
  ],
  nhl: [
    ["9401", "NORD", "Nordhaven Narwhals", "0d0d0d", "6fb4d8"],
    ["9402", "ICE", "Icefield Ibexes", "c8202f", "ffffff"],
    ["9403", "GLA", "Glacier Point Gulls", "0f5fa8", "f36f21"],
    ["9404", "BIR", "Birchwood Bison", "24603a", "f2c94c"],
    ["9405", "FRO", "Frostburg Finches", "d02a34", "000000"],
    ["9406", "SLA", "Slate Island Seals", "454f59", "e6e9ec"],
  ],
  mls: [
    ["9501", "FOX", "Foxglove United", "ffffff", "16325c"],
    ["9502", "MARB", "Marble Bay FC", "c51f3a", "101010"],
    ["9503", "KES", "Kestrel Town", "f0df3c", "1b1b3a"],
    ["9504", "QUA", "Quarry Rovers", "000000", "c8a45a"],
    ["9505", "HOL", "Hollow Creek SC", "2f9e58", "0e0e0e"],
    ["9506", "VES", "Vesper City", "86c5e8", "0b1a30"],
  ],
  wnba: [
    ["9601", "MAP", "Maple Grove Magpies", "4a8ec2", "f7d038"],
    ["9602", "JUN", "Juniper Jackdaws", "a5a7aa", "000000"],
    ["9603", "SOL", "Solstice Swifts", "e2583e", "18233a"],
    ["9604", "COR", "Coral Key Cranes", "d3e8ec", "0c0c0c"],
    ["9605", "TWI", "Twilight Plains Wolves", "6a4aa5", "f5f5f5"],
  ],
};
const ON_THE_SCOREBOARD = { NORD: "NOR" };
const LOGO_FOLDER = { mls: "soccer" };

const listed = (league, abbr) => TEAMS[league].find((team) => team[1] === abbr);

function logoUrl(league, [id, abbr], dark) {
  const name = league === "mls" ? id : abbr.toLowerCase();
  return `https://a.espncdn.com/i/teamlogos/${LOGO_FOLDER[league] ?? league}/500${dark ? "-dark" : ""}/${name}.png`;
}

function teamList(league) {
  const teams = TEAMS[league].map((team) => {
    const [id, abbreviation, displayName, color, alternateColor] = team;
    const logos = [
      { href: logoUrl(league, team, false), rel: ["full", "default"] },
      { href: logoUrl(league, team, true), rel: ["full", "dark"] },
    ];
    return { team: { id, abbreviation, displayName, color, alternateColor, logos } };
  });
  return `${JSON.stringify({ sports: [{ leagues: [{ teams }] }] })}\n`;
}

// ---- events ----

function competitor(league, homeAway, abbr, { score, record, winner, parts, hits, errors }) {
  const team = listed(league, abbr);
  const [id, , displayName, color, alternateColor] = team;
  return {
    homeAway,
    score: String(score),
    ...(winner !== undefined && { winner }),
    ...(hits !== undefined && { hits, errors }),
    ...(parts && { linescores: parts.map((value, i) => ({ value, period: i + 1 })) }),
    records: record ? [{ type: "total", summary: record }] : [],
    team: {
      id,
      abbreviation: ON_THE_SCOREBOARD[abbr] ?? abbr,
      displayName,
      color,
      alternateColor,
      logo: logoUrl(league, team, false),
      ...(league !== "mls" && { logoDark: logoUrl(league, team, true) }),
    },
  };
}

function event(league, id, date, away, home, status, more = {}) {
  const [name, state, shortDetail, displayClock, period] = status;
  const completed = state === "post" && name !== "STATUS_POSTPONED";
  const sides = [home, away].map(([abbr, score, record, parts, hits, errors], i) => {
    const other = i === 0 ? away : home;
    return competitor(league, i === 0 ? "home" : "away", abbr, {
      score,
      record,
      parts,
      hits,
      errors,
      winner: completed ? score > other[1] : undefined,
    });
  });
  const { season = "regular-season", channel = ["Demo Sports", "Demo Plus"], ...game } = more;
  return {
    id,
    date,
    season: { slug: season },
    competitions: [
      {
        timeValid: true,
        status: { displayClock, period, type: { name, state, completed, shortDetail } },
        competitors: sides,
        broadcasts: [
          { market: "away", names: ["Local Vision"] },
          { market: "national", names: channel },
        ],
        ...game,
      },
    ],
  };
}

const SCHEDULED = ["STATUS_SCHEDULED", "pre", "1/6 - 7:00 PM EST", "0:00", 0];
const final = (label, clock, period) => ["STATUS_FINAL", "post", label, clock, period];
const fullTime = (clock) => ["STATUS_FULL_TIME", "post", "FT", clock, 2];

function detail(text, minute, team, player, more = {}) {
  return {
    type: { text },
    team: { id: listed("mls", team)[0] },
    clock: { displayValue: minute },
    scoringPlay: false,
    ownGoal: false,
    shootout: false,
    ...more,
    athletesInvolved: [{ displayName: player }],
  };
}

const goal = (minute, team, player, text = "Goal") =>
  detail(text, minute, team, player, { scoringPlay: true });

const INCONSISTENT = [20, 20, 20, 20];

const SNAPSHOTS = {
  "nfl-live": [
    event("nfl", "1001", "2030-01-06T01:15Z", ["PIN", 10, "5-8", [3, 7, 0]], ["HAR", 17, "8-5", [7, 3, 7]],
      ["STATUS_IN_PROGRESS", "in", "8:41 - 3rd", "8:41", 3],
      {
        situation: {
          down: 2, distance: 6, downDistanceText: "2nd & 6 at PIN 41", possession: "9102",
          lastPlay: { text: " Run off tackle for 4 yards." },
        },
      }),
  ],
  "nfl-post": [
    event("nfl", "1002", "2030-01-05T18:00Z", ["GRA", 16, "4-8-1", [3, 7, 0, 6, 0]], ["TID", 16, "7-5-1", [0, 10, 3, 3, 0]], final("Final/OT", "0:00", 5)),
    event("nfl", "1003", "2030-01-05T21:25Z", ["ASH", 27, "9-4", [7, 6, 0, 14]], ["EMB", 24, "6-7", [0, 14, 7, 3]], final("Final", "0:00", 4)),
  ],
  "nfl-pre": [
    event("nfl", "1004", "2030-01-07T01:15Z", ["MOS", 0, "3-10"], ["CLO", 0, "11-2"], SCHEDULED),
  ],
  "nba-pre": [
    event("nba", "1101", "2030-01-07T01:00Z", ["SUM", 0, "14-15"], ["RIV", 0, "18-10"], SCHEDULED, { channel: ["Demo Three"] }),
    event("nba", "1102", "2030-01-07T03:30Z", ["COP", 0, "9-20"], ["LAN", 0, "16-13"], SCHEDULED),
  ],
  "nba-post": [
    event("nba", "1103", "2030-01-06T01:00Z", ["WIL", 101, "12-17", [22, 27, 30, 22]], ["FER", 112, "20-9", [31, 25, 26, 30]], final("Final", "0.0", 4)),
    event("nba", "1104", "2030-01-06T03:00Z", ["LAN", 95, "16-12", [25, 20, 30, 20]], ["SUM", 90, "14-14", INCONSISTENT], final("Final", "0.0", 4)),
  ],
  "mlb-postponed": [
    event("mlb", "1201", "2030-04-06T23:40Z", ["LIN", 0, "3-4", , 0, 0], ["BRI", 0, "5-2", , 0, 0], ["STATUS_POSTPONED", "post", "Postponed", "0:00", 1]),
    event("mlb", "1202", "2030-04-06T18:10Z", ["OPA", 4, "2-5", [0, 1, 0, 0, 2, 0, 0, 0, 1, 0], 9, 1], ["DUN", 5, "4-3", [2, 0, 0, 0, 0, 1, 0, 1, 0, 1], 10, 0], final("Final/10", "0:00", 10)),
  ],
  "mlb-doubleheader": [
    event("mlb", "1203", "2030-04-08T17:10Z", ["THI", 2, "4-4", [0, 0, 0, 0, 1, 0, 0, 1, 0], 6, 0], ["CED", 0, "3-5", [0, 0, 0, 0, 0, 0, 0, 0, 0], 3, 2], final("Final", "0:00", 9)),
    event("mlb", "1204", "2030-04-08T20:30Z", ["THI", 3, "4-5", [1, 0, 0, 2, 0, 0, 0, 0, 0], 7, 1], ["CED", 7, "4-5", [0, 3, 0, 0, 4, 0, 0, 0], 11, 0], final("Final", "0:00", 9)),
  ],
  "mlb-preseason": [
    event("mlb", "1205", "2030-03-04T18:05Z", ["LIN", 6, "4-3", [2, 0, 0, 0, 3, 0, 0, 0, 1], 12, 0], ["OPA", 3, "2-5", [0, 0, 1, 0, 0, 0, 2, 0, 0], 5, 1], final("Final", "0:00", 9), { season: "preseason" }),
    event("mlb", "1206", "2030-03-04T18:05Z", ["DUN", 1, "3-4", [0, 0, 0, 0, 0, 0, 0, 0, 1], 4, 0], ["LIN", 2, "5-3", [0, 0, 0, 1, 0, 0, 0, 0, 1], 8, 0], final("Final", "0:00", 9), { season: "preseason" }),
  ],
  "nhl-live": [
    event("nhl", "1301", "2030-01-06T02:00Z", ["NORD", 1, "19-14-5", [1, 0]], ["ICE", 2, "9-28-2", [0, 2]],
      ["STATUS_IN_PROGRESS", "in", "End of 2nd", "0:00", 2],
      { situation: { lastPlay: { text: "Faceoff won in the neutral zone" } } }),
    event("nhl", "1302", "2030-01-06T03:00Z", ["GLA", 0, "25-6-3", [0]], ["BIR", 1, "18-9-9", [1]],
      ["STATUS_END_PERIOD", "in", "End of 1st", "0:00", 1],
      { situation: { lastPlay: { text: "End of 1st Period" } } }),
    event("nhl", "1303", "2030-01-06T00:00Z", ["FRO", 5, "16-17-1", [1, 2, 1, 1]], ["SLA", 4, "15-16-7", [0, 1, 3, 0]], final("Final/OT", "0:00", 4)),
    event("nhl", "1306", "2030-01-06T00:00Z", ["BIR", 2, "18-8-9", [1, 0, 1, 0, 0]], ["GLA", 3, "24-6-3", [0, 2, 0, 0, 1]], final("Final/SO", "0:00", 5)),
  ],
  "nhl-pre": [
    event("nhl", "1304", "2030-01-07T00:00Z", ["ICE", 0, "10-28-2"], ["GLA", 0, "25-7-3"], SCHEDULED),
    event("nhl", "1305", "2030-01-07T00:00Z", ["SLA", 0, "15-16-8"], ["FRO", 0, "17-17-1"], SCHEDULED),
  ],
  "mls-post": [
    event("mls", "1401", "2030-06-15T23:30Z", ["KES", 1, "5-6-7"], ["QUA", 1, "4-3-11"], fullTime("90'+7'"),
      { details: [goal("9'", "KES", "Player 11", "Penalty - Scored"), goal("66'", "QUA", "Player 7", "Goal - Header")] }),
    event("mls", "1402", "2030-06-15T23:30Z", ["HOL", 0, "7-4-7"], ["VES", 2, "6-5-7"], fullTime("90'+9'"),
      {
        details: [
          goal("31'", "VES", "Player 10"),
          detail("Red Card", "58'", "HOL", "Player 4"),
          detail("Own Goal", "82'", "VES", "Player 5", { scoringPlay: true, ownGoal: true }),
          detail("Yellow Card", "90'+5'", "HOL", "Player 8"),
        ],
      }),
  ],
  "wnba-post": [
    event("wnba", "1501", "2030-07-10T17:00Z", ["SOL", 88, "9-5", [20, 24, 22, 22]], ["COR", 79, "3-11", [19, 15, 25, 20]], final("Final", "10:00", 4)),
    event("wnba", "1502", "2030-07-10T19:00Z", ["TWI", 97, "8-6", [21, 20, 24, 20, 12]], ["JUN", 92, "7-7", [25, 18, 17, 25, 7]], final("Final/OT", "5:00", 5)),
  ],
};

// ---- dice ----

class Dice {
  constructor(seed) {
    this.state = seed;
  }

  next() {
    this.state = (this.state + 0x6d2b79f5) | 0;
    let mixed = Math.imul(this.state ^ (this.state >>> 15), 1 | this.state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  }

  between(low, high) {
    return low + Math.floor(this.next() * (high - low + 1));
  }

  chance(probability) {
    return this.next() < probability;
  }

  pick(list) {
    return list[this.between(0, list.length - 1)];
  }
}

const other = (side) => (side === "away" ? "home" : "away");
const minutes = (seconds) => `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
const ordinal = (n) => ["1st", "2nd", "3rd", "4th"][n - 1];

class Book {
  constructor(start) {
    this.at = start;
    this.score = { away: 0, home: 0 };
    this.frames = [];
  }

  add(seconds, frame) {
    this.at += Math.max(1, seconds) * SECOND;
    this.frames.push({ at: this.at, ...this.score, ...frame });
  }
}

// ---- football ----

function football(dice, start, names) {
  const book = new Book(start);
  let ball = "home";
  let spot = 25;
  let down = 1;
  let toGo = 10;
  const where = () => {
    if (spot === 50) return "50";
    return spot < 50 ? `${names[ball]} ${spot}` : `${names[other(ball)]} ${100 - spot}`;
  };
  const downText = () => `${ordinal(down)} & ${100 - spot <= toGo ? "Goal" : toGo} at ${where()}`;
  const first = (at) => {
    spot = at;
    down = 1;
    toGo = 10;
  };
  const turnOver = (at) => {
    ball = other(ball);
    first(at);
  };
  for (let period = 1; period <= 4; period++) {
    let left = 15 * 60;
    if (period === 3) {
      ball = "away";
      first(25);
    }
    const note = (seconds, text, more = {}) =>
      book.add(seconds, { period, clock: minutes(left), text, down: downText(), ball, ...more });
    if (period % 2 === 1) note(40, "Kickoff, touchback");
    while (left > 0) {
      left = Math.max(0, left - dice.between(18, 42));
      const pause = dice.between(35, 75);
      const fieldGoal = 100 - spot + 17;
      if (down === 4 && fieldGoal <= 55) {
        const good = dice.chance(0.8);
        if (good) book.score[ball] += 3;
        turnOver(good ? 25 : 100 - spot);
        note(pause, `Field goal ${good ? "good" : "missed"} from ${fieldGoal} yards`);
        continue;
      }
      if (down === 4) {
        const kick = Math.min(99 - spot, dice.between(36, 52));
        turnOver(Math.max(5, 100 - spot - kick));
        note(pause, `Punt of ${kick} yards`);
        continue;
      }
      const [text, gain] = dice.pick([
        (n) => [`Pass complete for ${n + 5} yards`, n + 5],
        (n) => [`Run up the middle for ${n} yards`, n],
        (n) => [`Run off tackle for ${n} yards`, n],
        () => ["Pass incomplete", 0],
        (n) => [`Sack for a loss of ${n} yards`, -n],
        (n) => [`Pass complete for ${n * 2 + 4} yards`, n * 2 + 4],
      ])(dice.between(2, 9));
      if (spot + gain >= 100) {
        book.score[ball] += 7;
        turnOver(25);
        note(pause, `Touchdown, a play of ${gain} yards, extra point good`);
        continue;
      }
      const moved = Math.max(1, spot + gain) - spot;
      spot += moved;
      if (moved >= toGo) first(spot);
      else {
        down += 1;
        toGo -= moved;
      }
      note(pause, text);
    }
    note(5, period === 4 ? "End of the game" : `End of quarter ${period}`, { break: true });
    if (period < 4) book.at += (period === 2 ? 13 : 3) * MINUTE;
  }
  return book.frames;
}

// ---- basketball ----

function basketball(dice, start, quarter) {
  const book = new Book(start);
  let side = "home";
  for (let period = 1; period <= 4 || book.score.away === book.score.home; period++) {
    let tenths = (period > 4 ? 5 : quarter) * 600;
    const clock = () => (tenths >= 600 ? minutes(Math.floor(tenths / 10)) : (tenths / 10).toFixed(1));
    const note = (seconds, text, more = {}) => book.add(seconds, { period, clock: clock(), text, ...more });
    note(20, "Jump ball");
    while (tenths > 0) {
      tenths = Math.max(0, tenths - dice.between(90, 235));
      const [text, points] = dice.pick([
        ["Three-point shot made", 3],
        ["Three-point shot missed", 0],
        ["Layup made", 2],
        ["Jump shot made", 2],
        ["Jump shot missed", 0],
        ["Dunk made", 2],
        ["Turnover, bad pass", 0],
        ["Free throw 2 of 2 made", 1],
      ]);
      book.score[side] += points;
      note(dice.between(20, 45), text);
      if (points === 0 && tenths > 0) note(2, "Defensive rebound");
      if (dice.chance(0.06) && tenths > 0) note(40, "Timeout");
      side = other(side);
    }
    note(4, `End of period ${period}`, { break: true });
    book.at += (period === 2 ? 14 : 2) * MINUTE;
  }
  return book.frames;
}

// ---- hockey ----

function hockey(dice, start) {
  const book = new Book(start);
  for (let period = 1; period <= 3 || book.score.away === book.score.home; period++) {
    const overtime = period > 3;
    let left = (overtime ? 5 : 20) * 60;
    const note = (seconds, text, more = {}) =>
      book.add(seconds, { period, clock: minutes(left), text, ...more });
    note(20, "Faceoff won in the neutral zone");
    while (left > 0) {
      left = Math.max(0, left - dice.between(12, 40));
      const pause = dice.between(20, 60);
      if (left > 0 && dice.chance(overtime ? 0.2 : 0.035)) {
        book.score[dice.pick(["away", "home"])] += 1;
        note(pause, dice.pick(["Goal, wrist shot", "Goal, slap shot", "Goal, power play"]));
        if (overtime) break;
        continue;
      }
      note(pause, dice.pick([
        "Shot saved", "Shot blocked", "Shot wide", "Hit along the boards", "Giveaway",
        "Takeaway", "Icing", "Off-side", "Faceoff won in the attacking zone", "Tripping, 2 minutes",
      ]));
    }
    note(3, `End of period ${period}`, { break: true, ...(!overtime && { clock: "0:00" }) });
    if (!overtime) book.at += 17 * MINUTE;
    if (overtime && book.score.away === book.score.home) return book.frames;
  }
  return book.frames;
}

// ---- baseball ----

function baseball(dice, start) {
  const book = new Book(start);
  const hits = [0, 0];
  const errors = [0, 0];
  for (let inning = 1; inning <= 9; inning++) {
    for (const [half, side] of [["Top", "away"], ["Bottom", "home"]]) {
      const last = inning === 9 && half === "Bottom";
      if (last && book.score.home > book.score.away) return book.frames;
      let outs = 0;
      let bases = [false, false, false];
      let balls = 0;
      let strikes = 0;
      const note = (seconds, text, more = {}) =>
        book.add(seconds, {
          period: inning, text, half, outs, balls, strikes,
          on: bases.map((on) => (on ? "1" : "0")).join(""),
          hits: [...hits], errors: [...errors], ...more,
        });
      const advance = (count) => {
        const runners = [true, ...bases];
        bases = [false, false, false];
        runners.forEach((on, from) => {
          if (!on) return;
          if (from + count > 3) book.score[side] += 1;
          else bases[from + count - 1] = true;
        });
      };
      const walk = () => {
        const free = bases.indexOf(false);
        if (free < 0) book.score[side] += 1;
        else bases[free] = true;
      };
      note(20, `${half} of inning ${inning}`);
      while (outs < 3 && !(last && book.score.home > book.score.away)) {
        balls = 0;
        strikes = 0;
        note(25, "New batter at the plate");
        for (let pitch = 1; ; pitch++) {
          const call = dice.pick(["ball", "ball", "looking", "swinging", "foul", "play"]);
          if (call === "play") {
            note(20, `Pitch ${pitch} : Ball In Play`);
            const [text, hit] = dice.pick([
              ["Single to left field", 1], ["Single up the middle", 1], ["Double to right field", 2],
              ["Home run to left field", 4],
              ["Ground out to shortstop", 0], ["Ground out to second", 0], ["Fly out to center field", 0],
              ["Fly out to left field", 0], ["Line out to third", 0], ["Pop out to first", 0],
              ["Ground out to third", 0], ["Fly out to right field", 0],
            ]);
            if (hit > 0) {
              const batting = side === "away" ? 0 : 1;
              advance(hit);
              hits[batting] += 1;
              if (hits[batting] % 5 === 0) errors[1 - batting] += 1;
            } else outs += 1;
            note(4, text);
            break;
          }
          if (call === "ball") {
            balls += 1;
            note(20, `Pitch ${pitch} : Ball ${balls}`);
            if (balls < 4) continue;
            walk();
            note(3, "Walk");
            break;
          }
          if (call === "foul") strikes = Math.min(2, strikes + 1);
          else strikes += 1;
          note(20, `Pitch ${pitch} : Strike ${strikes} ${call[0].toUpperCase()}${call.slice(1)}`);
          if (strikes < 3) continue;
          outs += 1;
          note(3, `Strikeout ${call}`);
          break;
        }
      }
      if (last) return book.frames;
      if (inning === 9 && book.score.home > book.score.away) return book.frames;
      const between = half === "Top" ? "Mid" : "End";
      outs = 0;
      balls = 0;
      strikes = 0;
      bases = [false, false, false];
      note(8, `${between} of inning ${inning}`, { half: between });
      book.at += 2 * MINUTE;
    }
  }
  return book.frames;
}

// ---- soccer ----

const SOCCER_EVENTS = [
  [23, "home", "goal", "Player 9"],
  [38, "away", "Yellow Card", "Player 6"],
  [57, "away", "goal", "Player 10"],
  [71, "home", "Yellow Card", "Player 3"],
  [92, "home", "goal", "Player 14"],
];

function soccer(dice, start, names) {
  const book = new Book(start);
  const details = [];
  for (const [period, from, added] of [[1, 0, 4], [2, 45, 6]]) {
    const whistle = from + 45;
    const kickoff = book.at;
    book.add(1, { period, ...(period === 2 && { clock: "45'" }) });
    for (let minute = from + 1; minute <= whistle + added; minute++) {
      const clock = minute > whistle ? `${whistle}'+${minute - whistle}'` : `${minute}'`;
      const happened = SOCCER_EVENTS.find(([when]) => when === minute);
      if (!happened && !dice.chance(0.55) && minute !== whistle + added) continue;
      book.at = kickoff + (minute - from) * MINUTE - dice.between(5, 40) * SECOND;
      if (happened) {
        const [, side, kind, player] = happened;
        const scored = kind === "goal";
        if (scored) book.score[side] += 1;
        details.push({ at: book.at + SECOND, ...(scored ? goal(clock, names[side], player) : detail(kind, clock, names[side], player)) });
      }
      const over = minute === whistle + added;
      book.add(1, { period, clock, ...(over && { break: true }) });
    }
    book.at += 15 * MINUTE;
  }
  return { frames: book.frames, details };
}

// ---- whole games ----

const GAMES = {
  nfl: ["2001", "2030-01-13T01:15Z", ["PIN", "6-8"], ["HAR", "9-5"], 5],
  nba: ["2002", "2030-01-13T03:00Z", ["SUM", "15-16"], ["RIV", "19-11"], 9],
  mlb: ["2003", "2030-06-20T16:35Z", ["LIN", "38-36"], ["CED", "41-33"], 1],
  nhl: ["2004", "2030-01-13T00:00Z", ["ICE", "11-29-2"], ["GLA", "26-8-3"], 8],
  mls: ["2005", "2030-06-22T02:00Z", ["MARB", "8-4-6"], ["FOX", "9-5-4"], 6],
  wnba: ["2006", "2030-07-20T17:00Z", ["SOL", "11-6"], ["MAP", "10-7"], 6],
};

const PLAY = {
  nfl: (dice, start, names) => ({ frames: football(dice, start, names) }),
  nba: (dice, start) => ({ frames: basketball(dice, start, 12) }),
  mlb: (dice, start) => ({ frames: baseball(dice, start) }),
  nhl: (dice, start) => ({ frames: hockey(dice, start) }),
  mls: soccer,
  wnba: (dice, start) => ({ frames: basketball(dice, start, 10) }),
};

const WANTED = {
  nfl: ({ away, home }) => away !== home && away + home >= 30 && away >= 10 && home >= 10,
  nba: ({ period }) => period === 5,
  mlb: ({ away, home, half }) => half === "Top" && home > away && away >= 2 && home >= 4 && home <= 9,
  nhl: ({ away, home, period }) => period === 4 && away !== home && away + home >= 5,
  mls: () => true,
  wnba: ({ period }) => period === 4,
};

const FINAL = {
  nfl: final("Final", "0:00", 4),
  nba: final("Final/OT", "0.0", 5),
  mlb: final("Final", "0:00", 9),
  nhl: final("Final/OT", "0:00", 4),
  mls: fullTime("90'+6'"),
  wnba: final("Final", "0.0", 4),
};

function partsOf(frames, side) {
  const last = frames.at(-1);
  const played = side === "home" && last.half === "Top" ? last.period - 1 : last.period;
  let before = 0;
  return Array.from({ length: played }, (_, i) => {
    const points = frames.findLast((frame) => frame.period === i + 1)[side];
    const part = points - before;
    before = points;
    return part;
  });
}

function wholeGame(league) {
  const [id, date, away, home, minutesLate] = GAMES[league];
  const start = Date.parse(date) + minutesLate * MINUTE;
  const names = { away: away[0], home: home[0] };
  for (let seed = 1; seed < 5000; seed++) {
    const { frames, details } = PLAY[league](new Dice(seed), start, names);
    const last = frames.at(-1);
    if (!WANTED[league](last)) continue;
    const sides = [["away", away], ["home", home]].map(([side, [abbr, record]], i) => {
      const parts = league === "mls" ? undefined : partsOf(frames, side);
      return [abbr, last[side], record, parts, last.hits?.[i], last.errors?.[i]];
    });
    const shown = details?.map(({ at, ...rest }) => rest);
    return {
      league,
      event: event(league, id, date, ...sides, FINAL[league], shown && { details: shown }),
      ...(details && { details }),
      frames,
    };
  }
  throw new Error(`no seed makes the wanted ${league} game`);
}

// ---- output ----

function print(value) {
  const lines = Object.entries(value).map(([key, entry]) => {
    if (!Array.isArray(entry)) return `${JSON.stringify(key)}: ${JSON.stringify(entry)}`;
    return `${JSON.stringify(key)}: [\n${entry.map((row) => JSON.stringify(row)).join(",\n")}\n]`;
  });
  return `{\n${lines.join(",\n")}\n}\n`;
}

function everything() {
  const files = new Map();
  for (const league of Object.keys(TEAMS)) {
    files.set(`${league}-teams.json`, teamList(league));
    files.set(`${league}-game.json`, print(wholeGame(league)));
  }
  for (const [name, events] of Object.entries(SNAPSHOTS)) files.set(`${name}.json`, print({ events }));
  return files;
}

async function check(files) {
  const present = await readdir(TARGET);
  const wrong = present.filter((name) => !files.has(name));
  for (const [name, text] of files) {
    const found = present.includes(name) && (await readFile(join(TARGET, name), "utf8"));
    if (found !== text) wrong.push(name);
  }
  if (wrong.length) throw new Error(`not made by this script: ${wrong.join(", ")}\n\n${USAGE}`);
}

async function main() {
  const [option, ...rest] = process.argv.slice(2);
  if (rest.length || (option && option !== "--check")) throw new Error(USAGE);
  const files = everything();
  if (option) return check(files);
  await mkdir(TARGET, { recursive: true });
  for (const [name, text] of files) await writeFile(join(TARGET, name), text);
}

main().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});

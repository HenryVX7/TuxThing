#!/usr/bin/env node
import { mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const API = "https://site.api.espn.com/apis/site/v2/sports";
const PATHS = {
  nfl: "football/nfl",
  nba: "basketball/nba",
  mlb: "baseball/mlb",
  nhl: "hockey/nhl",
  mls: "soccer/usa.1",
  wnba: "basketball/wnba",
};
const DAY_OFFSET_MS = 5 * 60 * 60 * 1000;

const USAGE = `usage:
  sports-record.mjs game <league> <event id> [out.json] [--summary file] [--scoreboard file]
  sports-record.mjs snapshot <league> <yyyymmdd> [out.json] [--scoreboard file] [--events id,id]
  sports-record.mjs teams <league> [out.json] [--teams file]

Files go to ~/.local/share/tuxthing-recordings unless a path is given. A path inside the
repository is refused: recordings are ESPN's data, for local use only. The fixtures in the
repository are invented, see sports-fixtures.mjs.`;

// ---- fetching ----

async function load(file, url) {
  if (file) return JSON.parse(await readFile(file, "utf8"));
  const response = await fetch(url, {
    headers: { "User-Agent": "tuxthing" },
    signal: AbortSignal.timeout(30_000),
  });
  if (!response.ok) throw new Error(`${url} answered ${response.status}`);
  return response.json();
}

function pick(source, keys) {
  const out = {};
  for (const key of keys) {
    if (source?.[key] !== undefined && source[key] !== null) out[key] = source[key];
  }
  return out;
}

// ---- scoreboard events ----

function trimTeam(team) {
  return pick(team, [
    "id",
    "abbreviation",
    "displayName",
    "color",
    "alternateColor",
    "logo",
    "logoDark",
  ]);
}

function trimSituation(situation) {
  if (!situation) return undefined;
  return {
    ...pick(situation, [
      "down",
      "distance",
      "downDistanceText",
      "possession",
      "balls",
      "strikes",
      "outs",
      "onFirst",
      "onSecond",
      "onThird",
    ]),
    ...(situation.lastPlay && { lastPlay: pick(situation.lastPlay, ["text"]) }),
  };
}

function trimDetail(detail) {
  return {
    type: pick(detail.type, ["text"]),
    clock: pick(detail.clock, ["displayValue"]),
    ...(detail.team && { team: pick(detail.team, ["id"]) }),
    ...pick(detail, ["scoringPlay", "ownGoal", "shootout"]),
    athletesInvolved: (detail.athletesInvolved ?? [])
      .slice(0, 1)
      .map((athlete) => pick(athlete, ["displayName"])),
  };
}

function trimEvent(event) {
  const game = event.competitions[0];
  const situation = trimSituation(game.situation);
  return {
    id: event.id,
    date: event.date,
    season: pick(event.season, ["slug"]),
    competitions: [
      {
        ...pick(game, ["timeValid"]),
        status: {
          ...pick(game.status, ["displayClock", "period"]),
          type: pick(game.status.type, ["name", "state", "completed", "shortDetail"]),
        },
        competitors: game.competitors.map((side) => ({
          ...pick(side, ["homeAway", "score", "winner", "hits", "errors"]),
          ...(side.linescores && {
            linescores: side.linescores.map((part) => pick(part, ["value", "period"])),
          }),
          records: (side.records ?? []).slice(0, 1).map((r) => pick(r, ["type", "summary"])),
          team: trimTeam(side.team),
        })),
        broadcasts: (game.broadcasts ?? []).map((b) => pick(b, ["market", "names"])),
        ...(situation && { situation }),
        ...(game.details?.length && { details: game.details.map(trimDetail) }),
      },
    ],
  };
}

function trimTeams(body) {
  const teams = body.sports[0].leagues[0].teams.map(({ team }) => ({
    team: {
      ...pick(team, ["id", "abbreviation", "displayName", "color", "alternateColor"]),
      logos: (team.logos ?? [])
        .filter(({ rel }) => rel.length === 2 && (rel.includes("default") || rel.includes("dark")))
        .map((logo) => pick(logo, ["href", "rel"])),
    },
  }));
  return { sports: [{ leagues: [{ teams }] }] };
}

// ---- frames ----

const clockOf = (play) => play.clock?.displayValue || undefined;

function baseFrame(play) {
  return {
    at: Date.parse(play.wallclock),
    away: play.awayScore,
    home: play.homeScore,
    period: play.period?.number,
    clock: clockOf(play),
    text: play.text?.trim() || undefined,
  };
}

function footballFrames(summary, sideOf) {
  return summary.drives.previous
    .flatMap((drive) => drive.plays)
    .filter((play) => play.wallclock)
    .map((play) => ({
      ...baseFrame(play),
      down: play.end?.downDistanceText,
      ball: sideOf(play.end?.team?.id),
      break: /^End /.test(play.type?.text ?? "") || undefined,
    }));
}

function baseballFrames(summary) {
  let text;
  let score = { away: 0, home: 0 };
  let outs = 0;
  return summary.plays
    .filter((play) => play.wallclock)
    .map((play) => {
      text = play.text?.trim() || text;
      const { clock, ...frame } = baseFrame(play);
      const atBatStarts = play.type?.type === "start-batterpitcher";
      const scoreIsFromTheEndOfTheAtBat = atBatStarts;
      const outsAreFromTheEndOfTheAtBat = atBatStarts || /^Pitch \d/.test(play.text ?? "");
      if (!scoreIsFromTheEndOfTheAtBat) score = pick(frame, ["away", "home"]);
      if (!outsAreFromTheEndOfTheAtBat) outs = play.outs;
      return {
        ...frame,
        ...score,
        text,
        half: play.period.type,
        outs,
        balls: play.resultCount?.balls,
        strikes: play.resultCount?.strikes,
        on: [play.onFirst, play.onSecond, play.onThird].map((r) => (r ? "1" : "0")).join(""),
      };
    });
}

function clockedFrames(summary) {
  return summary.plays
    .filter((play) => play.wallclock)
    .map((play) => ({
      ...baseFrame(play),
      break: /^(End |Period End)/.test(play.type?.text ?? "") || undefined,
    }));
}

function hockeyFrames(summary) {
  return clockedFrames(summary).map((frame) => {
    if (!frame.clock) return frame;
    const [minutes, seconds] = frame.clock.split(":").map(Number);
    const length = frame.period > 3 ? 5 : 20;
    const left = frame.break ? 0 : Math.max(0, length * 60 - minutes * 60 - seconds);
    const clock = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, "0")}`;
    return { ...frame, clock };
  });
}

const SOCCER_DETAIL = /goal|card|penalty/i;

function soccerDetails(summary) {
  return summary.keyEvents
    .filter((event) => event.wallclock && !event.shootout && SOCCER_DETAIL.test(event.type.text))
    .map((event) => ({
      at: Date.parse(event.wallclock),
      ...trimDetail({
        ...event,
        ownGoal: /own goal/i.test(event.type.text),
        athletesInvolved: event.participants?.map((p) => p.athlete),
      }),
      teamId: event.team?.id,
    }));
}

function soccerFrames(summary, sideOf, details) {
  const plays = [
    ...summary.keyEvents,
    ...(summary.commentary ?? []).map((entry) => entry.play).filter(Boolean),
  ].filter((play) => play.wallclock);
  const goals = details.filter((detail) => detail.scoringPlay);
  return plays
    .sort((a, b) => Date.parse(a.wallclock) - Date.parse(b.wallclock))
    .map((play) => {
      const at = Date.parse(play.wallclock);
      const scored = (side) =>
        goals.filter((goal) => goal.at <= at && sideOf(goal.teamId) === side).length;
      return {
        at,
        away: scored("away"),
        home: scored("home"),
        period: play.period?.number,
        clock: clockOf(play),
        break: /halftime|end-/.test(play.type?.type ?? "") && play.type.type !== "end-delay"
          ? true
          : undefined,
      };
    });
}

function settle(frames) {
  const kept = [];
  let last = 0;
  for (const frame of frames.sort((a, b) => a.at - b.at)) {
    last = Math.max(last, frame.at);
    const current = { ...frame, at: last };
    const previous = kept.at(-1);
    if (previous && JSON.stringify({ ...previous, at: 0 }) === JSON.stringify({ ...current, at: 0 }))
      continue;
    kept.push(current);
  }
  return kept;
}

function recording(league, summary, event) {
  const sides = event.competitions[0].competitors;
  const sideOf = (id) => sides.find((side) => side.team.id === String(id))?.homeAway;
  let details = [];
  let frames;
  if (league === "nfl") frames = footballFrames(summary, sideOf);
  else if (league === "mlb") frames = baseballFrames(summary);
  else if (league === "nhl") frames = hockeyFrames(summary);
  else if (league === "mls") {
    details = soccerDetails(summary);
    frames = soccerFrames(summary, sideOf, details);
  } else frames = clockedFrames(summary);
  frames = settle(frames);
  if (!frames.length) throw new Error("the summary has no plays with a wall clock");
  const final = frames.at(-1);
  for (const side of sides) {
    if (String(final[side.homeAway]) !== String(side.score)) {
      throw new Error(
        `the plays end at ${final[side.homeAway]} for the ${side.homeAway} team, the score is ${side.score}`,
      );
    }
  }
  return {
    league,
    event: trimEvent(event),
    ...(details.length && { details: details.map(({ teamId, ...detail }) => detail) }),
    frames,
  };
}

// ---- output ----

function print(value) {
  const lists = ["frames", "events", "details"];
  const lines = Object.entries(value).map(([key, entry]) => {
    if (!lists.includes(key)) return `${JSON.stringify(key)}: ${JSON.stringify(entry)}`;
    const rows = entry.map((row) => JSON.stringify(row)).join(",\n");
    return `${JSON.stringify(key)}: [\n${rows}\n]`;
  });
  return `{\n${lines.join(",\n")}\n}\n`;
}

async function existing(path) {
  try {
    return await realpath(path);
  } catch {
    return join(await existing(dirname(path)), path.slice(dirname(path).length));
  }
}

async function save(out, name, text) {
  const data = process.env.XDG_DATA_HOME || join(homedir(), ".local/share");
  const path = await existing(resolve(out ?? join(data, "tuxthing-recordings", name)));
  const repository = await realpath(join(dirname(fileURLToPath(import.meta.url)), ".."));
  if (!relative(repository, path).startsWith("..")) {
    throw new Error("recordings must stay outside the repository");
  }
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, text);
  console.log(`${path}\nRecordings are for local use and must not be committed.`);
}

const espnDay = (date) =>
  new Date(Date.parse(date) - DAY_OFFSET_MS).toISOString().slice(0, 10).replaceAll("-", "");

async function main() {
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      summary: { type: "string" },
      scoreboard: { type: "string" },
      teams: { type: "string" },
      events: { type: "string" },
    },
  });
  const [command, league, ...rest] = positionals;
  const base = PATHS[league] && `${API}/${PATHS[league]}`;
  if (!base) throw new Error(USAGE);
  if (command === "game" && [1, 2].includes(rest.length)) {
    const [id, out] = rest;
    const summary = await load(values.summary, `${base}/summary?event=${id}`);
    const day = espnDay(summary.header.competitions[0].date);
    const board = await load(values.scoreboard, `${base}/scoreboard?dates=${day}`);
    const event = board.events.find((candidate) => candidate.id === id);
    if (!event) throw new Error(`event ${id} is not on the ${day} scoreboard`);
    await save(out, `${league}-${id}-game.json`, print(recording(league, summary, event)));
  } else if (command === "snapshot" && [1, 2].includes(rest.length)) {
    const [day, out] = rest;
    const board = await load(values.scoreboard, `${base}/scoreboard?dates=${day}`);
    const wanted = values.events?.split(",");
    const events = board.events.filter((event) => !wanted || wanted.includes(event.id));
    await save(out, `${league}-${day}.json`, print({ events: events.map(trimEvent) }));
  } else if (command === "teams" && rest.length < 2) {
    const teams = trimTeams(await load(values.teams, `${base}/teams`));
    await save(rest[0], `${league}-teams.json`, `${JSON.stringify(teams)}\n`);
  } else {
    throw new Error(USAGE);
  }
}

main().catch((error) => {
  console.error(error.message);
  process.exitCode = 1;
});

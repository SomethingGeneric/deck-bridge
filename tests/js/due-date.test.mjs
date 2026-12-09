// Tests for the due-date math in static/app.js.
//
// app.js is a single IIFE that touches the DOM on load, so it cannot be imported. Instead we pull
// the source of `localDate` and `dueInfo` out of the file and evaluate them in a vm context whose
// `Date` has a pinned "now". app.js itself is left untouched.

// Pin the timezone before any Date work so "local calendar day" is deterministic. UTC-5 in winter
// is the case the comment in app.js calls out.
process.env.TZ = "America/New_York";

import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const src = readFileSync(new URL("../../static/app.js", import.meta.url), "utf8");

function extractFunction(name) {
  const start = src.indexOf(`function ${name}(`);
  assert.notEqual(start, -1, `function ${name} not found in app.js`);
  let depth = 0;
  for (let i = src.indexOf("{", start); i < src.length; i++) {
    if (src[i] === "{") depth++;
    else if (src[i] === "}" && --depth === 0) return src.slice(start, i + 1);
  }
  throw new Error(`unbalanced braces in ${name}`);
}

const code = `${extractFunction("localDate")}\n${extractFunction("dueInfo")}\n({ localDate, dueInfo });`;

/** Load the functions with `new Date()` (no args) returning `nowIso`. */
function load(nowIso) {
  const RealDate = Date;
  const now = new RealDate(nowIso).getTime();
  class FakeDate extends RealDate {
    constructor(...args) {
      if (args.length === 0) super(now);
      else super(...args);
    }
    static now() {
      return now;
    }
  }
  return vm.runInNewContext(code, { Date: FakeDate, Number, String, Math });
}

// 20:00 on 9 Dec 2026 in New York == 01:00 UTC on 10 Dec.
const NOW = "2026-12-09T20:00:00-05:00";

test("empty or invalid due date gives null", () => {
  const { dueInfo } = load(NOW);
  assert.equal(dueInfo(""), null);
  assert.equal(dueInfo(null), null);
  assert.equal(dueInfo(undefined), null);
  assert.equal(dueInfo("not a date"), null);
});

test("due later today is 'soon', not overdue, even after the UTC date has rolled over", () => {
  const { dueInfo } = load(NOW);
  // 23:00 local on 9 Dec, stored by Deck as UTC on 10 Dec.
  assert.equal(dueInfo("2026-12-10T04:00:00Z").cls, "soon");
  // Noon local on 9 Dec, already in the past as an instant but still today.
  assert.equal(dueInfo("2026-12-09T17:00:00Z").cls, "soon");
});

test("yesterday is overdue", () => {
  const { dueInfo } = load(NOW);
  assert.equal(dueInfo("2026-12-08T17:00:00Z").cls, "overdue");
});

test("'soon' covers today through two days out, then nothing", () => {
  const { dueInfo } = load(NOW);
  assert.equal(dueInfo("2026-12-10T17:00:00Z").cls, "soon"); // +1
  assert.equal(dueInfo("2026-12-11T17:00:00Z").cls, "soon"); // +2
  assert.equal(dueInfo("2026-12-12T17:00:00Z").cls, ""); // +3
  assert.equal(dueInfo("2027-01-20T17:00:00Z").cls, "");
});

test("day counting survives a DST change", () => {
  // US DST starts 8 Mar 2026; that day is 23h long.
  const { dueInfo } = load("2026-03-07T12:00:00-05:00");
  assert.equal(dueInfo("2026-03-09T12:00:00-04:00").cls, "soon"); // +2
  assert.equal(dueInfo("2026-03-10T12:00:00-04:00").cls, ""); // +3
  assert.equal(dueInfo("2026-03-06T12:00:00-05:00").cls, "overdue"); // -1
});

test("dueInfo returns a label", () => {
  const { dueInfo } = load(NOW);
  const info = dueInfo("2026-12-10T17:00:00Z");
  assert.equal(typeof info.label, "string");
  assert.ok(info.label.length > 0);
});

test("localDate uses the local calendar day, not the UTC one", () => {
  const { localDate } = load(NOW);
  assert.equal(localDate("2026-12-10T04:00:00Z"), "2026-12-09");
  assert.equal(localDate("2026-12-10T05:00:00Z"), "2026-12-10");
  assert.equal(localDate("garbage"), "");
});

test("a date saved from the picker reads back as the same day", () => {
  // Mirrors saveCard: new Date(`${day}T12:00:00`).toISOString(), then localDate on load.
  const { localDate } = load(NOW);
  for (const day of ["2026-12-09", "2026-03-08", "2026-11-01", "2027-01-01"]) {
    const stored = new Date(`${day}T12:00:00`).toISOString();
    assert.equal(localDate(stored), day);
  }
});

import test from "node:test";
import assert from "node:assert/strict";
import { boxText, durationWords, originText, parseDuration, proposalText, readEstimate } from "../js/estimate-model.js";

test("a time is read the way the CLI reads it", () => {
  for (const [text, seconds] of [["900", 900], ["45s", 45], ["40m", 2400], ["40 min", 2400], ["1h30m", 5400], ["1 h 20 min", 4800]]) {
    assert.equal(parseDuration(text), seconds, text);
  }
  for (const text of ["", null, "m", "soon", "4x", "-5m", "1.5h"]) assert.equal(parseDuration(text), null, String(text));
});

test("a box shows words, and plain seconds where words would round", () => {
  assert.equal(durationWords(4800), "1 h 20 min");
  assert.equal(boxText(4800), "1 h 20 min");
  assert.equal(boxText(7200), "2 h");
  assert.equal(boxText(4801), "4801");
  assert.equal(boxText(undefined), "");
});

test("the line under the box gives the reason and what to do", () => {
  assert.equal(proposalText({ estimate: {}, reason: "usually 50 min to 3 h, from 12 tasks" }),
    "Usually 50 min to 3 h, from 12 tasks. Change it if this one is different.");
  assert.match(proposalText({ reason: "only 2 finished tasks like this" }), /^Only 2 .* Say how long/);
  assert.equal(proposalText(null), "");
});

test("where an estimate came from is said in words", () => {
  assert.equal(originText({ from: "given" }), "given");
  assert.equal(originText({ from: "given", by_agent: true }), "given by an agent");
  assert.equal(originText({ from: "history", reason: "usually 4 min, from 9 runs of its own", filled: true }),
    "usually 4 min, from 9 runs of its own; filled in, it had none");
  assert.equal(originText(undefined), "");
});

const boxes = (v) => ({ expected: "", low: "", high: "", costLow: "", cost: "", costHigh: "", ...v });

test("an untouched proposal is taken as it is, a changed one is somebody's own", () => {
  const before = boxes({ expected: "1 h 20 min", low: "50 min", high: "3 h" });
  assert.deepEqual(readEstimate({ ...before }, before, false), { estimate_seconds: null, estimate: null, estimate_auto: true });
  assert.deepEqual(readEstimate({ ...before, expected: "1h" }, before, false),
    { estimate_seconds: 3600, estimate: null }, "the range behind it was the proposal's");
});

test("correcting the time alone is never refused over a range nobody opened", () => {
  const before = boxes({ expected: "1 h 20 min", low: "50 min", high: "3 h", costLow: "1", cost: "2", costHigh: "3" });
  assert.deepEqual(readEstimate({ ...before, expected: "6h" }, before, false), { estimate_seconds: 21600, estimate: null });
  // A task's own cost is not lost by an edit of its time.
  assert.deepEqual(readEstimate({ ...before, expected: "6h" }, before, true).estimate.cost, { low: 1, expected: 2, high: 3 });
  // A range somebody did change is theirs, and is checked.
  assert.throws(() => readEstimate({ ...before, expected: "6h", high: "4h" }, before, false), /ordered/);
});

test("saving another field of a task leaves its estimate alone", () => {
  const before = boxes({ expected: "40 min" });
  assert.deepEqual(readEstimate({ ...before }, before, true), { estimate_seconds: null, estimate: null });
});

test("an old finished task without an estimate can still be edited", () => {
  assert.deepEqual(readEstimate(boxes({}), boxes({}), true), { estimate_seconds: null, estimate: null });
});

test("no estimate, or one that is not a time, is refused with words", () => {
  assert.throws(() => readEstimate(boxes({}), null, false), /how long this will take/);
  assert.throws(() => readEstimate(boxes({ expected: "soon" }), null, false), /not a time/);
  assert.throws(() => readEstimate(boxes({ expected: "0" }), null, false), /not a time/);
  assert.throws(() => readEstimate(boxes({ expected: "40m", low: "10m" }), null, false), /both/);
  assert.throws(() => readEstimate(boxes({ expected: "40m", low: "50m", high: "1h" }), null, false), /ordered/);
});

test("a cost without a range gets the daemon's range around the one number", () => {
  const { estimate } = readEstimate(boxes({ expected: "40m", costLow: "1", cost: "2", costHigh: "3" }), null, false);
  assert.deepEqual(estimate, { time: { low: 1200, expected: 2400, high: 3600 }, cost: { low: 1, expected: 2, high: 3 } });
});

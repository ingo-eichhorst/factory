import test from "node:test";
import assert from "node:assert/strict";
import {
  choiceOf, entryChoice, numbered, pickHint, pickKey, pickProblem, pickedLines, questionState, sendLabel, withPick,
} from "../js/choice-model.js";

const ABC = ["Docs", "Tests", "Version"];
const several = (min, max) => choiceOf({ options: ABC, multi: true, min, max });

test("an item offers one answer, several within bounds, or none at all", () => {
  assert.equal(choiceOf({}), null);
  assert.equal(choiceOf({ options: [] }), null);
  assert.deepEqual(choiceOf({ options: ["a", "b"] }), { options: ["a", "b"], multi: false, least: 1, most: 1 });
  assert.deepEqual(several(), { options: ABC, multi: true, least: 0, most: 3 });
  assert.deepEqual(several(1, 2), { options: ABC, multi: true, least: 1, most: 2 });
});

test("the fewest and the most are enforced before anything is sent", () => {
  assert.equal(pickProblem(several(2, 2), [0]), "Pick at least 2.");
  assert.equal(pickProblem(several(2, 2), [0, 1, 2]), "Pick at most 2.");
  assert.equal(pickProblem(several(2, 2), [0, 2]), "");
  assert.equal(pickProblem(several(), []), "", "none of them is an answer where no minimum says otherwise");
  assert.equal(pickProblem(choiceOf({ options: ABC }), []), "Pick one.");
});

test("how many to pick is said in words, and sending none says so", () => {
  assert.deepEqual(
    [choiceOf({ options: ABC }), several(), several(0, 2), several(1), several(1, 2), several(2, 2)].map(pickHint),
    ["Pick one.", "Pick any number.", "Pick up to 2.", "Pick at least 1.", "Pick 1 to 2.", "Pick 2."],
  );
  assert.equal(sendLabel(several(), []), "Send: none of them");
  assert.equal(sendLabel(several(1), []), "Send");
  assert.equal(sendLabel(several(1), [0, 2]), "Send (2)");
});

test("ticks stay in the options' order, and belong to one question", () => {
  assert.deepEqual(withPick(withPick(withPick([], 2, true), 0, true), 2, true), [0, 2]);
  assert.deepEqual(withPick([0, 2], 0, false), [2]);
  assert.deepEqual(numbered(ABC), ["1. Docs", "2. Tests", "3. Version"]);
  assert.notEqual(pickKey({ run_id: "r1", asked: "aa" }), pickKey({ run_id: "r1", asked: "bb" }));
});

const asked = { kind: "blocked", source: "agent", run_id: "r1", at: "2026-10-01T10:00:00.5Z", message: "which ones?", data: { choice: { options: ABC, multi: true } } };
const answer = { kind: "answer", source: "owner", run_id: "r1", at: "2026-10-01T10:01:00Z", message: "answered", data: { chars: 9, picked: [0, 2], offered_at: asked.at } };

test("an answer says what was picked by the entry that offered it", () => {
  assert.deepEqual(pickedLines(answer, [asked, answer]), ["1. Docs", "3. Version"]);
  assert.deepEqual(pickedLines({ ...answer, data: { picked: [], offered_at: asked.at } }, [asked]), []);
  assert.equal(pickedLines({ kind: "answer", data: { chars: 3 } }, [asked]), null, "typed in words");
  assert.equal(pickedLines(answer, []), null, "the question is not among the entries read");
  // What an older daemon wrote has a list and no choice.
  assert.deepEqual(entryChoice({ data: { options: ["Merge", "Wait"] } })?.options, ["Merge", "Wait"]);
  assert.equal(entryChoice({ data: {} }), null);
  assert.equal(entryChoice(undefined), null);
});

test("a task's question is open until it is answered, then says what was picked", () => {
  const open = questionState([asked], "r1");
  assert.deepEqual([open.question, open.choice.options, open.answered], ["which ones?", ABC, false]);
  const settled = questionState([asked, answer], "r1");
  assert.deepEqual([settled.answered, settled.picked], [true, ["1. Docs", "3. Version"]]);
  assert.equal(questionState([asked, answer, { kind: "answer_unsent", run_id: "r1" }], "r1").answered, false, "it did not go");
  assert.equal(questionState([asked, answer, { ...asked, message: "and now?" }], "r1").answered, false, "asked again");
  const escalated = { kind: "orchestrator_escalated", run_id: "r1", data: { choice: { options: ["Ship it", "Wait"] } } };
  assert.deepEqual(questionState([asked, escalated], "r1").choice.options, ["Ship it", "Wait"]);
  assert.equal(questionState([asked], "another run"), null);
});

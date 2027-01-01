//! Answers to pick from (#463), pure: what a question offers, whether a pick
//! answers it, and what a journal says was picked. The same rules the daemon
//! holds a pick against (`factory_process::choice`); its word is the last one.

/// What the question of an attention item offers, or `null` for one that is
/// answered in words.
export function choiceOf(item) {
  const options = item?.options || [];
  if (!options.length) return null;
  const multi = !!item.multi;
  return { options, multi, least: multi ? item.min ?? 0 : 1, most: multi ? item.max ?? options.length : 1 };
}

/// What a pick is kept under while it is being made: the run and the question
/// it was shown, so ticks never carry over to the next question.
export function pickKey(item) {
  return `${item?.run_id || ""}|${item?.asked || ""}`;
}

/// `picked` with option `i` ticked or not, in the options' order.
export function withPick(picked, i, on) {
  const rest = (picked || []).filter((n) => n !== i);
  return on ? [...rest, i].sort((a, b) => a - b) : rest;
}

/// How many to pick, in words.
export function pickHint(choice) {
  const { options, multi, least, most } = choice;
  if (!multi) return "Pick one.";
  if (least === most) return `Pick ${least}.`;
  if (!least) return most < options.length ? `Pick up to ${most}.` : "Pick any number.";
  return most < options.length ? `Pick ${least} to ${most}.` : `Pick at least ${least}.`;
}

/// Why `picked` is not an answer yet, or `""`.
export function pickProblem(choice, picked) {
  if (picked.length < choice.least) return choice.multi ? `Pick at least ${choice.least}.` : "Pick one.";
  if (picked.length > choice.most) return `Pick at most ${choice.most}.`;
  return "";
}

/// What the send button says: an answer of none of them is one on purpose.
export function sendLabel(choice, picked) {
  if (picked.length) return `Send (${picked.length})`;
  return choice.least ? "Send" : "Send: none of them";
}

/// The options as the numbered lines they are picked and talked about by.
export function numbered(options) {
  return (options || []).map((text, i) => `${i + 1}. ${text}`);
}

/// What a journal entry offers to pick from: its `choice`, or the bare list
/// an older daemon wrote.
export function entryChoice(entry) {
  const data = entry?.data || {};
  return choiceOf(data.choice || { options: data.options });
}

/// The options an `answer` entry picked, as numbered lines, out of the entry
/// that offered them. `null` when it picked none of a choice's -- it was
/// typed -- or when that entry is not in `entries`.
export function pickedLines(entry, entries) {
  const { picked, offered_at: at } = entry?.data || {};
  if (!Array.isArray(picked) || !at) return null;
  const options = entryChoice((entries || []).find((e) => e.at === at && entryChoice(e)))?.options;
  if (!options) return null;
  return numbered(options).filter((_, i) => picked.includes(i));
}

/// The question a run waits on, for the top of its task: the words, what they
/// offer, and -- once answered, until the agent says it went on -- what was
/// picked. `entries` oldest first; `null` when its agent asked nothing.
export function questionState(entries, runId) {
  const mine = (entries || []).filter((e) => !runId || e.run_id === runId);
  const at = mine.findLastIndex((e) => e.kind === "blocked");
  if (at < 0) return null;
  const after = mine.slice(at + 1);
  const answer = after.findLast((e) => e.kind === "answer" || e.kind === "answer_unsent");
  const answered = answer?.kind === "answer" ? answer : null;
  // An orchestrator that left it to the owner may have offered its own.
  const offer = after.findLast((e) => e.kind === "orchestrator_escalated" && entryChoice(e));
  return {
    question: mine[at].message || "",
    choice: entryChoice(offer) || entryChoice(mine[at]),
    answered: !!answered,
    picked: answered ? pickedLines(answered, mine) : null,
  };
}

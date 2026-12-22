//! Read-only scenario observations, independent of process attention.
//! Never convert a signpost into a task/action or count it as waiting work.
import { DRIVER_DEFS, metricTitle, signpostSummary } from "./scenarios-model.js";

/// Which metrics are shares, without asking `/api/metrics` for their units.
function unitOf(metric) {
  if (/^(compliance|bench)\./.test(metric)) return "ratio";
  return DRIVER_DEFS.find((d) => d.metric === metric)?.unit;
}

export function signpostObservations(fact, href = "") {
  return (Array.isArray(fact?.triggered) ? fact.triggered : [])
    .filter((row) => typeof row?.scenario === "string" && typeof row.metric === "string" && typeof row.reason === "string")
    .map((row) => ({
      kind: "signpost", observation: true, tone: "muted",
      // The same short reading the Scenarios page gives (#403).
      title: row.scenario, label: metricTitle(row.metric), reason: signpostSummary(row.reason, unitOf(row.metric)),
      href, age: null, actions: [],
    }));
}

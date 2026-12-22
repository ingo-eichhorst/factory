//! An invented site of the size and shape a real instance has: a root area
//! with two areas, one of them with a third inside, eleven buildings, two
//! yards and four runs.

const BUILDINGS = {
  "harbor/dockside/drydock": ["drydock", "works", 96, 6], "harbor/dockside/rigging": ["rigging", "workshop", 44, 2],
  "harbor/dockside/chandlery": ["chandlery", "warehouse", 61, 3], "harbor/dockside/signals": ["signals", "lighthouse", 33, 2],
  "harbor/dockside/logbook": ["logbook", "library", 52, 4], "harbor/dockside/foundry/pattern-shop": ["pattern-shop", "studio", 48, 2],
  "harbor/dockside/foundry/moulding": ["moulding", "laboratory", 70, 3], "harbor/dockside/foundry/kiln": ["kiln", "office", 38, 1],
  "harbor/quay/tollhouse": ["tollhouse", "bank", 57, 3], "harbor/quay/gazette": ["gazette", "printshop", 45, 2],
  "harbor/quay/mariners-club": ["mariners-club", "clubhouse", 41, 2],
};
const YARDS = { harbor: "harbor", "harbor/dockside": "dockside" };
const AREAS = { "harbor/dockside/foundry": "foundry", "harbor/quay": "quay" };

export function largeSite(now) {
  const scope = (path, name, declared) => ({
    id: name, name, path, roles: [],
    agents: [{ name: declared ? "keeper" : "claude-code", harness: "claude-code", declared, lifetime: "task", active: [] }],
  });
  const scopes = [
    ...Object.entries(YARDS).map(([path, name]) => scope(path, name, true)),
    ...Object.entries(AREAS).map(([path, name]) => scope(path, name, false)),
    ...Object.entries(BUILDINGS).map(([path, [name]]) => scope(path, name, true)),
  ];
  const shapes = Object.fromEntries(Object.values(BUILDINGS).map(([name, , width_tenths, floors]) => [name, { width_tenths, floors }]));
  const run = (i, name, title, minutes, asker) => ({
    run_id: `large-${i}`, task_id: `large-task-${i}`, task_title: title, scope: name, agent: "keeper", status: "running", trigger: "manual",
    started_at: new Date(now - minutes * 60000).toISOString(), ...(asker ? { requested_by: asker } : {}),
    changes: { folders: [{ name: "src", files: 3 }] },
  });
  const runs = [
    run(1, "drydock", "Refit the winch", 34, "harbor"), run(2, "logbook", "Index the voyages", 12),
    run(3, "tollhouse", "Balance the dues", 8, "dockside"), run(4, "pattern-shop", "Cut a new pattern", 51, "drydock"),
  ];
  const names = ["(files)", "src", "docs", "tests", "other-things", "site"];
  const site = {
    scopes: scopes.map((s) => ({
      name: s.name, shape: shapes[s.name] || { width_tenths: 30, floors: 1 }, metrics: { known: true, files: 120, directories: 9, bytes: 900000 },
      building: { kind: Object.values(BUILDINGS).find(([n]) => n === s.name)?.[1] || "office", from: "contents" },
      areas: names.map((name, i) => ({ name, size_bytes: 90000 - i * 9000 })),
    })),
    runs,
  };
  const row = (kind, name, minutes, title, reason) => ({ kind, severity: "high", scope: name, since: new Date(now - minutes * 60000).toISOString(), age_s: minutes * 60, actions: [], title, reason });
  return {
    agents: { scopes }, shapes, site, tasks: [],
    operations: {
      generated_at: new Date(now).toISOString(), flow: [],
      attention: [row("failed_exhausted", "harbor", 300, "Count the buoys", "attempt 3 failed: session_gone"), row("blocked", "gazette", 40, "Set the front page", "Which headline?")],
    },
  };
}

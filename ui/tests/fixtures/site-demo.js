//! An invented site for the site plan's tests and screenshots (#413), in the
//! shapes `/api/site`, `/api/agents`, `/api/operations` and the task snapshot
//! serve. No name here is anybody's: a root with a yard of its own, an area of
//! two buildings, an area of eight with a further area and yard inside it, and
//! one building of every kind. `demoSite("quiet" | "busy" | "trouble" |
//! "crowd")`; a crowd is 22 scopes with 30 sessions (#493), and `crowdIn` puts
//! any number of instances into one scope.

const ROOT = "/demo/meadowbrook";
const NOW = Date.parse("2030-03-04T14:00:00Z");

// name, folder under the root, files, width_tenths, floors, kind, extras
const SMALL = [
  ["meadowbrook", "", 240, 46, 3, "office"],
  ["studio", "studio", 3, 30, 1, "office"],
  ["storefront", "studio/storefront", 1800, 66, 5, "studio"],
  ["brand", "studio/brand", 420, 48, 3, "printshop", { authored: true }],
  ["engineering", "engineering", 90, 40, 3, "office"],
  ["core", "engineering/core", 30000, 102, 8, "works", { truncated: true }],
  ["pipeline", "engineering/pipeline", 260, 44, 3, "workshop"],
  ["handbook", "engineering/handbook", 700, 52, 4, "library"],
  ["datalake", "engineering/datalake", 12000, 82, 6, "warehouse", { truncated: true }],
  ["ledger", "engineering/ledger", 3200, 62, 5, "bank", { authored: true }],
  ["research-lab", "engineering/research-lab", 900, 54, 4, "laboratory", { authored: true }],
  ["telemetry", "engineering/telemetry", 130, 42, 3, "observatory", { authored: true }],
  ["uptime", "engineering/uptime", 3, 30, 1, "lighthouse", { authored: true }],
  ["field", "engineering/field", 40, 36, 2, "office"],
  ["outreach", "engineering/field/outreach", 350, 46, 3, "clubhouse", { authored: true }],
  ["archive", "engineering/field/archive", 0, 40, 2, "office", { unreadable: true }],
];

/// What only the crowd has.
const MORE = [
  ["orchard", "orchard", 30, 36, 2, "office"],
  ["press", "orchard/press", 900, 54, 4, "printshop", { authored: true }],
  ["cellar", "orchard/cellar", 5200, 68, 5, "warehouse", { authored: true }],
  ["tasting", "orchard/tasting", 210, 42, 3, "clubhouse", { authored: true }],
  ["signals", "engineering/signals", 640, 50, 4, "observatory", { authored: true }],
  ["atelier", "studio/atelier", 1500, 60, 5, "workshop"],
];

const FOLDERS = [
  "src", "docs", "tests", "web", "scripts", "data", "assets", "config", "tools", "examples", "benches", "api",
  "server", "client", "styles", "fixtures", "reports", "drafts", "notes", "templates", "vendor-notes", "ops", "spec",
];

function foldersFor(index, files) {
  if (!files) return [];
  const count = files < 10 ? 2 : 3 + ((index * 7) % 21);
  return FOLDERS.slice(0, count).map((name, i) => ({ name, size_bytes: Math.round((files * 3000) / (i + 1.6)) }));
}

const AGENTS = {
  orchard: ["steward"], press: ["setter"], cellar: ["cooper"], tasting: ["host"], signals: ["listener"], atelier: ["maker"],
  meadowbrook: ["foreman", "planner", "reviewer", "scribe", "scout", "keeper"],
  studio: [],
  storefront: ["builder", "tester"],
  brand: ["designer"],
  engineering: [],
  core: ["builder", "reviewer"],
  pipeline: ["operator"],
  handbook: ["writer"],
  datalake: ["curator"],
  ledger: ["bookkeeper"],
  "research-lab": ["analyst"],
  telemetry: ["watcher"],
  uptime: ["watcher"],
  field: ["lead"],
  outreach: ["writer"],
  archive: ["keeper"],
};

const RUNS = [
  // run, scope, agent, task, status, trigger, requested_by, minutes ago, changed folders
  ["run-1", "core", "builder", "Speed up the index", "running", "manual", null, 34, ["src", "tests"]],
  ["run-2", "storefront", "builder", "New checkout page", "running", "agent", "brand", 12, ["web", "styles"]],
  ["run-3", "datalake", "curator", "Nightly import", "running", "schedule", null, 51, ["data"]],
  ["run-4", "handbook", "writer", "Update the onboarding chapter", "verifying", "agent", "handbook", 22, ["docs"]],
  // A second pair of hands in the same folder as run-1.
  ["run-6", "core", "reviewer", "Review the index change", "running", "agent", "engineering", 8, ["src"]],
];
const TROUBLE_RUNS = [
  ["run-5", "ledger", "bookkeeper", "Close the quarter", "blocked", "manual", null, 131, ["data"]],
];

/// The crowd's standing instances: scope, agent, how many, and what each does:
/// its state, the folder it works in, and whether that is only the last known.
const STANDING = [
  ["meadowbrook", "foreman", [["working", "docs"]]],
  ["meadowbrook", "planner", [["resting", "docs", true], ["working", "src"]]],
  ["meadowbrook", "scribe", [["resting", null]]],
  ["meadowbrook", "scout", [["waiting", "tests", false, null, "Compare two calendars"]]],
  // A folder that is only in a worktree so far.
  ["meadowbrook", "keeper", [["working", "ops"], ["resting", "ops", true], ["failed", null]]],
  ["core", "builder", [["working", "src"], ["working", "tests"], ["resting", "src", true]]],
  ["core", "reviewer", [["resting", null]]],
  ["storefront", "tester", [["working", "web"]]],
  ["brand", "designer", [["resting", "assets", true], ["lost", null]]],
  ["pipeline", "operator", [["working", "scripts"]]],
  ["research-lab", "analyst", [["working", null, false, "shared"], ["working", null, false, "shared"]]],
  ["telemetry", "watcher", [["resting", "data", true]]],
  ["uptime", "watcher", [["resting", null]]],
  ["outreach", "writer", [["working", "drafts"]]],
  ["orchard", "steward", [["working", "docs", false, null, "Plan the harvest"]]],
  ["press", "setter", [["resting", "docs", true]]],
  ["cellar", "cooper", [["working", "data"]]],
  ["tasting", "host", [["resting", null]]],
  ["signals", "listener", [["up", "src"]]],
  ["atelier", "maker", [["working", "src"], ["down", null]]],
];

const idOf = (scope, agent, n) => `${scope}/${agent}${n > 1 ? `#${n}` : ""}`;

/// `count` instances of a few agents in one scope, spread over its folders.
export function crowdIn(scope, folders, count, now = NOW) {
  const names = ["builder", "reviewer", "documentation-writer", "release-manager", "tester"];
  const doing = ["working", "resting", "working", "waiting", "resting", "working", "failed"];
  return Array.from({ length: count }, (_, i) => {
    const n = Math.floor(i / names.length) + 1, does = doing[i % doing.length];
    const place = does !== "failed" && i % 6 !== 5;
    return {
      id: idOf(scope, names[i % names.length], n), scope, agent: names[i % names.length], instance: n, doing: does,
      since: { at: new Date(now - i * 60000).toISOString() },
      ...(place ? { place: { folder: folders[(i * 3) % folders.length], at: new Date(now - i * 30000).toISOString(), ...(does === "resting" ? { last: true } : {}) } }
        : does === "failed" ? { error: "the harness did not start" } : { no_place: "shared" }),
    };
  });
}

export const STATES = ["quiet", "busy", "trouble", "crowd"];

export function demoSite(state = "quiet", now = NOW) {
  const crowd = state === "crowd";
  const SCOPES = crowd ? [...SMALL, ...MORE] : SMALL;
  const ago = (minutes) => new Date(now - minutes * 60000).toISOString();
  const ahead = (minutes) => ago(-minutes);
  const runs = state === "quiet" ? [] : state === "busy" ? RUNS : [...RUNS, ...TROUBLE_RUNS];
  const trouble = state === "trouble";
  const tasks = [];
  const task = (scope, title, status, extra = {}) => {
    const id = `task-${tasks.length + 1}`;
    tasks.push({
      id, title, instructions: "", scope, agent: "builder", runtime: "herdr", status,
      created_at: ago(60 * 24 * 3 + tasks.length), updated_at: ago(30), runs: 0, ...extra,
    });
    return id;
  };
  // The root's yard: 41 not started, of which 2 are due.
  const nightly = { kind: "every", seconds: 86400 };
  task("meadowbrook", "Sweep the inbox", "pending", { schedule: nightly, next_run_at: ago(3) });
  task("meadowbrook", "Weekly summary", "pending", { schedule: nightly, next_run_at: ago(9) });
  for (let i = 0; i < 27; i++) task("meadowbrook", `Scheduled chore ${i + 1}`, "pending", { schedule: nightly, next_run_at: ahead(600 + i) });
  for (let i = 0; i < 12; i++) task("meadowbrook", `Idea ${i + 1}`, "pending");
  const runTask = new Map(runs.map((r) => [r[0], task(r[1], r[3], r[4] === "blocked" ? "blocked" : "running")]));
  const stuck = trouble ? task("pipeline", "Publish the release notes", "failed", { error: "attempt 3 failed: run_timeout" }) : null;
  const yardStuck = trouble ? task("meadowbrook", "Rotate the backups", "failed", { error: "attempt 3 failed: session_gone" }) : null;
  // Finished today.
  for (const [scope, title, minutes] of [["core", "Fix the parser", 55], ["core", "Trim the logs", 190], ["handbook", "Spell check", 75], ["meadowbrook", "Morning triage", 240]]) {
    task(scope, title, "done", { updated_at: ago(minutes) });
  }

  const agents = {
    scopes: SCOPES.map(([name, folder]) => ({
      id: `id-${name}`, name, path: folder ? `${ROOT}/${folder}` : ROOT, default_agent: "claude-code",
      runtime: "herdr", task_store: "sqlite",
      // The daemon lists the scope's default harness in every scope, declared
      // or not (`scope_views.rs`), exactly like this.
      agents: [{
        name: "claude-code", adapter: "claude-code", description: "", source: "builtin", lifetime: "task",
        role: "worker", sandbox: "none", autostart: false, state: "task", is_default: true, declared: false,
        deletable: false, active: [],
      }, ...(AGENTS[name] || []).map((agent) => {
        const failed = trouble && name === "telemetry";
        // Two standing agents: one in the root's yard, one in a building. In
        // a crowd most of them are.
        const standing = agent === "foreman" || name === "telemetry" || (crowd && STANDING.some((s) => s[0] === name && s[1] === agent));
        return {
          name: agent, adapter: "claude-code", description: "", source: "builtin",
          lifetime: standing ? "permanent" : "task", role: "worker", sandbox: "none", autostart: standing,
          state: standing ? (failed ? "gone" : "ready") : "task", is_default: false, declared: true, deletable: true,
          error: failed ? "the harness did not start" : undefined,
          active: runs.filter((r) => r[1] === name && r[2] === agent).map((r) => ({
            run_id: r[0], task_id: runTask.get(r[0]), task_title: r[3], status: r[4], attempt: 1, trigger: r[5],
            started_at: ago(r[7]),
          })),
        };
      })],
    })),
    roles: [], scope_roles: {}, available: ["claude-code", "shell"],
  };

  const site = {
    scopes: SCOPES.map(([name, folder, files, width, floors, kind, extra = {}], i) => {
      const unreadable = !!extra.unreadable;
      const bytes = files * 3000;
      const open = runs.filter((r) => r[1] === name).length;
      return {
        name,
        ...(unreadable ? {} : { size_bytes: bytes }),
        areas: foldersFor(i, files),
        truncated: !!extra.truncated,
        metrics: { known: !unreadable, files, source_files: files, bytes, directories: Math.round(files / 9), truncated: !!extra.truncated },
        shape: { tier: unreadable ? "unknown" : "works", score: 500, floors, width_tenths: width, depth_tenths: Math.ceil(width * 0.86), bays: 4 },
        activity: { active_runs: open, blocked_runs: 0, queued_tasks: 0, live_agents: 0, failed_agents: 0, declared_agents: (AGENTS[name] || []).length },
        cues: { level: open ? "busy" : "idle", load_pct: open ? 60 : 0, lit_floors: open ? 1 : 0, beacon: "off", pulse_ms: 0, glow_pct: 0 },
        makeup: { compiled: 0, web: 0, scripts: 0, documents: 0, data: 0, other: files },
        building: { kind, from: unreadable ? "unknown" : extra.authored ? "config" : "contents" },
      };
    }),
    runs: runs.map((r) => ({
      run_id: r[0], task_id: runTask.get(r[0]), task_title: r[3], scope: r[1], agent: r[2], status: r[4], trigger: r[5],
      started_at: ago(r[7]), ...(r[6] ? { requested_by: r[6] } : {}),
    })),
    instances: [
      ...(crowd ? STANDING : [
        ["meadowbrook", "foreman", [["resting", "docs", true]]],
        ["telemetry", "watcher", [trouble ? ["failed", null] : ["resting", null]]],
      ]).flatMap(([scope, agent, each]) => each.map(([doing, folder, last, why, own], i) => ({
        id: idOf(scope, agent, i + 1), scope, agent, instance: i + 1, doing,
        ...(["failed", "lost", "down"].includes(doing) ? {} : { since: { at: ago(4 + i), ...(i ? { at_least: true } : {}) } }),
        ...(doing === "failed" ? { error: "the harness did not start" } : {}),
        // A task it opened for itself (#476): no van, and no run of `runs`.
        ...(own ? { run: { run_id: `own-${scope}-${agent}`, task_id: task(scope, own, "running"), task_title: own, status: "running" } } : {}),
        ...(folder ? { place: { folder, at: ago(last ? 47 : 1), ...(last ? { last: true } : {}) } } : {}),
        ...(!folder && ["resting", "working", "up"].includes(doing) ? { no_place: why || "none_seen" } : {}),
      }))),
      ...runs.map((r) => ({
        id: r[0], scope: r[1], agent: r[2],
        run: { run_id: r[0], task_id: runTask.get(r[0]), task_title: r[3], status: r[4] },
        doing: { running: "working", blocked: "waiting", verifying: "checking" }[r[4]],
        since: { at: ago(r[7]) }, place: { folder: r[8][0], at: ago(2) }, touched: r[8].slice(1),
      })),
    ],
  };

  const exception = (kind, scope, minutes, extra) => ({
    kind, severity: "high", scope, since: ago(minutes), age_s: minutes * 60, actions: [], reason: "", ...extra,
  });
  const attention = trouble
    ? [
        exception("failed_exhausted", "meadowbrook", 300, { task_id: yardStuck, title: "Rotate the backups", reason: "attempt 3 failed: session_gone", actions: ["run_again"] }),
        exception("failed_exhausted", "pipeline", 241, { task_id: stuck, title: "Publish the release notes", reason: "attempt 3 failed: run_timeout", actions: ["run_again"] }),
        exception("blocked", "ledger", 122, { run_id: "run-5", task_id: runTask.get("run-5"), title: "Close the quarter", reason: "Which exchange rate should the statements use?", actions: ["answer", "cancel"] }),
        exception("harness_unhealthy", "telemetry", 17, { agent: "watcher", reason: "the harness did not start" }),
      ]
    : [];

  return {
    now: new Date(now).toISOString(),
    // The shapes the layout takes, by scope name.
    shapes: Object.fromEntries(SCOPES.map(([name, , , width, floors]) => [name, { width_tenths: width, floors }])),
    status: { instance: "Meadowbrook (demo)", root: ROOT, scopes: SCOPES.map((s) => s[0]), version: "demo" },
    agents,
    site,
    operations: {
      generated_at: new Date(now).toISOString(), attention, flow: [],
      aging: { items: [], lines: [] }, health: null, schedules: [],
    },
    tasks,
  };
}

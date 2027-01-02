# Factory

A daemon that gives tasks to coding agents and watches what happens.

## Layout

    crates/factory-kernel    L0: pure shared vocabulary and every live fact schema (Level/Fact, nested statuses, grants and evidence); no other factory-* dependency
    crates/factory-infrastructure L1: backup, running environments, renewal behaviour and their SQLite stores
    crates/factory-environment    L2: sandbox planning, secrets, dependencies, credential expiry store and the session observer seam (#467)
    crates/factory-agents         L3: standing agents, roles, harness health, agent/runtime seams, dispatch context, scope memory and skills
    crates/factory-process        L4: tasks, runs, workflows, intake/ready, generic gates, usage of runs and standing agents, occupancy, TaskStore, run evidence/provenance store, the scope page store (#343) and owner messages (#463)
    crates/factory-assurance      L5: plan/check/Quality, metrics, benchmarks/datasets, benchmark store/timer and knowledge/provider seam 
    crates/factory-direction      L6: authored policy, goals/scenarios/budgets, reporting clock, policy export/report data, GoalsStore and policy receipt store
    crates/factory-composition    outside stack: instance config/scope loading, dashboard/site/Line page projections and the daily report's text (#463)
    crates/factory-interfaces     outside stack: wire protocol, observer event stream and Interface seam
    crates/factory-core      compatibility re-export paths
    crates/factory-plugins   built-in adapters, the plugin host, the registry
    crates/factory-daemon    engine, scheduler, interfaces, the binary
    crates/factory-daemon/src/estimates.rs    L4: no task without an estimate (#476): the life of one after creation; looking one up is pure in factory-process/src/estimates.rs, and creation asks for it in one place, `creation.rs`
    crates/factory-daemon/src/direct.rs       L4: what a standing agent does in its own conversation (#476) as a task; nothing in it may touch the session. The rules are pure in factory-process/src/direct.rs, its bars in occupancy_direct.rs, its figures in direct_figures.rs
    crates/factory-daemon/src/outbox.rs       L4: every message to the owner (#463); the rules, times and words are pure in factory-process/src/owner_messages/
    crates/factory-daemon/src/outbox_manager.rs L4: the orchestrator's turn before the owner's (`manager_first:`), its decisions, the owner's answers and the standing rules; pure half in owner_messages/{manager,rules}.rs
    crates/factory-daemon/src/outbox_page.rs  L4: what the Notifications page reads of it, and its tests to a channel; the numbers are counted in factory-process/src/owner_messages/counts.rs and named in factory-assurance/src/owner_message_metrics.rs
    crates/factory-daemon/src/outbox_report.rs  L4: when the daily report goes, once a day, and its rows
    crates/factory-daemon/src/daily_report.rs  the page that gathers what the daily report says; its words are factory-composition/src/daily_report.rs
    crates/factory-daemon/src/mail.rs         L2: one mail to a channel of kind `email`, through curl
    crates/factory-daemon/src/owner_items.rs  the page that gathers what the outbox reports, and its timer; a new source of messages is added here
    crates/factory-daemon/src/owner_reply.rs  L4: what the owner writes back on a channel (#463), from the bridge and from Telegram; the reading is pure in factory-process/src/owner_messages/replies.rs
    crates/factory-daemon/src/channel_bridge.rs  L2: the queue of a channel with a bridge, its claims and its reports
    crates/factory-daemon/src/session_watch.rs    L2: the one loop that looks at this host's sessions (#468), and who is asked what they used
    crates/factory-daemon/src/workplaces.rs  L4: where each instance works (#493), for the site plan; the rules are pure in factory-process/src/workplaces.rs
    crates/factory-daemon/src/observation_page.rs the page that says whose each session is; putting it together is factory-composition/src/observation.rs
    crates/factory-daemon/src/private_scopes.rs  what an agent from outside a private scope may not name and is not shown; called by `access.rs`, the entry point and the event stream
    crates/factory-daemon/src/access_page.rs  the page that puts what is enforced beside what happened (#469); the rows and their assessment are factory-composition/src/agent_access.rs
    crates/factory-daemon/src/grant_use.rs    L3: counts each answer of `access.rs` per agent and grant, and since when a grant is held; the tables are factory-agents/src/grant_use.rs
    crates/factory-cli       the `factory` binary
    crates/factory-cli/src/bridge/  `factory bridge imessage` (#463): Messages and its database, read-only; the state file other programs read is taken.rs
    ui/                      the web UI, compiled into the daemon
    ui/index.html              the page skeleton and the two view containers
    ui/app.css                 every style
    ui/login.html              what `/` answers without a login; it may load only `ui.rs`'s LOGIN_ASSETS
    ui/js/{login,login-form}.js  that page, and the form it shares with the login an open page asks for
    ui/js/core.js              DOM helpers, client state, the HTTP call, the socket, asking for the login again
    ui/js/{ui,ui-model}.js     what every view shares (#403): pageHelp, confirm/prompt dialogs, toast, the … menu,
                               time/number/id/path text and folded long text; page tabs, links, paged and
                               filtered lists (#415); the model is the pure half, the layer kinds among it
    ui/js/detail.js            overlays (#415): what opens over a page, its address and Back; every page with
                               more than one box uses `pageTabs`, and every tab names what it hides
    ui/js/app.js               the wiring: which page shows, what an event means
    ui/js/refresh.js           the guard between events and refetches: one read per interval, never two at once, none unseen
    ui/js/{tasks,task-form,agents,occupancy,terminal,modal}.js   one per view (modal: the overlay box itself)
    ui/js/choice-model.js       answers to pick from (#463): what a question offers, what is picked, what was; pure
    ui/js/{chat,chat-model}.js  a standing agent as a chat, for a phone: its conversation, one box, the keys a question takes; the pure half
    ui/js/agents-model.js      the roster's standing-instance count, − / + and Start/Stop rules (#329) and Rename (#351), pure
    ui/js/estimate-model.js    estimates in words and back, and what the task form sends for one (#476), pure
    ui/js/schedule.js          a task's schedule between the wire and the form, pure
    ui/js/occupancy-model.js   the occupancy chart's window: live or fixed, zoom, pan, ticks, pure
    ui/js/{dashboard,activity}.js                                the dashboard and the live tail
    ui/js/site.js                                                the site plan page (#413): gathers the facts, owns what surrounds the drawing
    ui/js/{site-model,site-work}.js                              its pure halves: areas, streets, layout, labels; rooms, people, vans, words
    ui/js/{site-scene,site-kinds,site-inside}.js                 the three.js drawing: camera and input, the twelve buildings, floors and vans
    ui/js/site-panel.js                                          the strip of problems and the side panel, as markup
    ui/js/{pages,pages-model}.js                                 the Pages view and page tiles' sandboxed frame, data hand-over and shaping (#343)
    ui/js/theme-boot.js                                          the theme, applied before the first paint; a file so the UI's CSP needs no inline script
    ui/js/{sandboxes,secrets,dependencies}.js                    three of L2's tabs
    ui/js/{observation,observation-model}.js                     L2's Agent observation tab: Live and Unassigned (#468), and the pure half
    ui/js/agent-access-model.js                                  its Access section (#469): a row in words, and the section's markup
    ui/js/secrets-model.js                                       the Secrets tab's declared catalogue (#244), pure
    ui/js/dependencies-model.js                                  Dependencies' pure shaping logic
    ui/js/service-observations-model.js                           Dependencies' partial enforcement evidence and endpoint joins (#157), pure
    ui/js/{benchmarks,knowledge}.js                              L5's two tabs
    ui/js/knowledge-graph.js                                     the knowledge graph's pure layout, filter and tail logic
    ui/js/{suggestions,suggestions-model}.js                     the L5 Improvement Suggestions tab and its pure shaping logic (#275)
    ui/js/{metrics,metrics-model}.js                             the L5 Improvement Metrics tab and its pure shaping logic (#333)
    ui/js/skills-model.js                                        the Inbox's proposed skill changes (#339), pure
    ui/js/{notifications,notifications-model}.js                 the Notifications page (#463): messages, what goes next, the settings form, standing rules; and its pure half
    ui/js/{datasets,bench-runs}.js                               Benchmarks' Datasets and Runs segments
    ui/js/bench-model.js                                         pure helpers for the Benchmarks tab's three segments
    ui/js/{policy,policy-model}.js                               the L6 Policy tab and its pure shaping logic
    ui/js/{goals,goals-model}.js                                 the L6 Goals tab and its pure shaping logic
    ui/js/{budget,budget-model}.js                               the L6 Budget tab and its pure shaping logic (#164)
    ui/js/occupancy-model.js                                     the occupancy chart's lane geometry (#120) and standing rows (#331), pure
    ui/js/usage-model.js                                         a run's and a task's usage block (#117), pure
    ui/js/pending-model.js                                       pending tasks split into due, scheduled later and manual (#124), pure
    ui/js/task-model.js                                          a task's board column, failure/close line and actions (#122), pure
    ui/js/{scenarios,scenarios-model}.js                         the L6 Scenarios tab and its pure shaping logic
    ui/js/{backup,backup-model}.js                               the L1 Backup tab and its pure shaping logic
    ui/js/{mac,mac-model}.js                                     the L1 Mac tab: the host's power mode control and its pure state machine (#260)
    ui/js/{dates,dates-model}.js                                 Important Dates, shared dependency badges and renewal Inbox shaping (#236)
    ui/js/{environments,environments-model}.js                   the Operations tab (#185, in Process since #431) and its pure shaping logic
    ui/js/{web-analysis,web-analysis-model}.js                   its Web analysis tab (#431): visits to the public sites, and the pure half
    ui/js/{funnel,funnel-model}.js                               its Funnel tab: where visitors stop on the way to a goal, and the pure half
    ui/js/{doctor,doctor-model}.js                               the L1 Doctor dependency view and its pure shaping logic
    ui/js/dashboard-model.js                                     the dashboard's tile vocabulary, default layout and row packing (#163), pure
    ui/js/dashboard-tiles-model.js                                metric-tile and view-tile shaping, and which endpoints a layout needs (#162), pure
    ui/js/dashboard-editor-model.js                               the Customise tile editor's catalogue, search and list edits (#160), pure
    ui/js/clock-model.js                                          the CRA Art. 14 reporting clock's pure shaping, shared by Intake, the Inbox and L6 Policy (#157/#170 phase 2)
    ui/vendor/three.min.js     vendored so the site plan draws offline
    examples/plugins         a worked example of an out-of-process adapter
    examples/pages           the reference scope page (#343): calendar/roadmap, map and table over invented data
    examples/web-analysis    the visit counter for a public site (#431): collector, page snippet, systemd unit
    examples/openshell       `sandbox: openshell` (#218): the image recipe, provider profiles, the awesome-herdr block

`README.md` explains the architecture and the plugin protocol. Read it before
changing an adapter trait -- those six traits are the whole point of the shape.

## Working here

    cargo build --workspace
    cargo test --workspace

The end-to-end tests start a headless herdr of their own, on a session of
their own, and strip the live instance's variables from everything they
start, so the suite is safe to run from a Factory run's shell or a herdr pane.
They need `herdr` on PATH and fail without it; set `FACTORY_QA_SKIP_E2E=1`
to skip them on a machine that has none.

Never develop against the company's live `.factory/`: it holds a real database
and real secrets. Make a throwaway instance instead:

    mkdir -p /tmp/dev/projects/demo
    target/debug/factory-daemon --root /tmp/dev init
    target/debug/factory-daemon --root /tmp/dev run

Nothing protects that one the way the tests protect themselves. Inside a
Factory run or any herdr pane the shell carries `HERDR_SOCKET_PATH` and
`HERDR_SESSION` of the live herdr session -- unsetting only the socket still
lands there -- and `FACTORY_SOCKET` and `FACTORY_TOKEN` of the live daemon,
and `FACTORY_SOCKET` beats `--root`. So start a herdr server, the daemon and
the CLI on a session of their own, and name the throwaway's socket:

    dev() {
      env -u HERDR_SOCKET_PATH -u HERDR_CLIENT_SOCKET_PATH -u HERDR_PANE_ID \
          -u HERDR_ENV -u FACTORY_SOCKET -u FACTORY_URL -u FACTORY_BIN \
          -u FACTORY_TOKEN -u FACTORY_TASK_TOKEN -u FACTORY_RUN_TOKEN \
          HERDR_SESSION=dev-demo "$@"
    }
    dev herdr server &
    dev target/debug/factory-daemon --root /tmp/dev run &
    dev target/debug/factory --socket /tmp/dev/.factory/factory.sock status

Keep the root short: macOS caps a unix socket path at about 104 bytes, and a
longer root moves the daemon's socket to the temp directory. `dev herdr server
stop` ends the session when you are done.

The `shell` agent runs the task's instructions as a shell command and reports
the exit status and stdout, so the whole dispatch path can be exercised
without spending a model call. Use it for anything that is not specifically
about an AI harness.

Factory releases are built and scanned outside the daemon with
`examples/factory-dependency-scan.sh built`: it runs `cargo auditable build
--workspace --release` and attaches separate CycloneDX build SBOM and
vulnerability documents. The `running` mode scans only the installed
`~/.local/bin/factory` and `factory-daemon` binaries. The daemon and L1 Doctor
only read those immutable attachments; they never invoke a scanner.

Set the hooks up once per clone, before writing any code, from the primary
checkout:

    git config core.hooksPath "$(git rev-parse --show-toplevel)/.githooks"

The absolute path is the point. `core.hooksPath` is resolved against the
working directory of whichever worktree git is run from, so the obvious
`.githooks` finds nothing in a worktree whose branch predates this directory
-- and finds it silently, with no hook and no complaint. Since the rule below
is that work happens in a worktree, that is the normal case rather than the
edge one. One absolute path is shared by every worktree, because the config is.

Nothing else installs them, and the one in `.githooks/` is the only thing
stopping a push to `main` -- see below.

## Branches, worktrees and pull requests

Code is written on a branch, in a worktree of its own, and reaches `main`
through a pull request. Three rules, and they are one rule really.

**Every piece of coding work gets its own worktree.** Not a checkout that is
already open, and not `main`. Two agents in one working tree edit each other's
files and neither finds out until the build breaks; a worktree costs a
directory and removes the whole class of problem:

    git worktree add -b some-branch-name ../worktrees/some-branch-name main
    cd ../worktrees/some-branch-name

Factory itself now works this way for the tasks it dispatches, for exactly the
same reason -- one worktree per task, made before its first run starts. If it is
right for an agent Factory drives, it is right for one writing Factory.

When the branch is merged, `git worktree remove` it. A worktree left behind is
a stale copy of the repository that something will eventually be built from by
accident.

**`main` is never written to directly.** No commits on it, no pushes to it.
Work lands as a pull request that somebody -- or something -- merges:

    git push -u origin some-branch-name
    gh pr create --fill

Afterwards `git switch main && git pull --ff-only` brings the local `main`
level again. A `--ff-only` that refuses is information: it means `main` has
something local that never went through a review, and that is the thing to fix
rather than force through.

**A task that changed code ends with an open pull request.** That holds for
every run Factory dispatches here: commit, push the branch, `gh pr create`, and
put the pull request's URL in the `--result` of `factory task report --status
done`. A branch left only in a run's worktree is work nobody reviews, and the
worktree is not where anyone looks for it. If the checks cannot be made green,
open it as a draft and say what fails. Merging is the step that waits for a
person -- never merge, approve or enable auto-merge on your own pull request.
That prohibition is about the pull request to `main`: Factory's single-writer
integrator may locally merge child task branches into a dedicated, non-`main`
integration branch so it can test their combined result and open that one PR.
Those internal merges are coordination, not permission to merge the final PR.
Whoever writes a task says so too, and never writes "do not push".
`.agents/skills/implement-github-issue` is the whole procedure for an issue.

**The hook is the enforcement, and it is weaker than it looks.** GitHub does
not do this for us today: the repository is public, and its `protect main`
ruleset exists but is disabled. So `.githooks/pre-push` refuses the push, and
it only runs if `core.hooksPath` was set, to an absolute path -- a fresh clone,
a machine nobody configured, or a relative path read from a worktree all leave
no guard at all, and none of them say so. Set it first; do not assume it is
there. `git rev-parse --git-path hooks/pre-push` says which file git will
actually run, which is the way to check rather than trusting that it is fine.
`--no-verify` gets past the hook, which is deliberate: a bypass should be
something a person typed on purpose and can be asked about afterwards, not
something impossible.

## The rules that matter

- **Six levels, commands down, facts up (#193, ADR 0006).** Two rules, both
  enforced by tests, not review. (1) Commands go only to the level directly
  below, through a `Commands<Self, Port>`; a port carries commands and returns
  acknowledgements and ids, never facts. Exactly five adjacent edges compile
  (`factory-kernel/tests/command_direction.rs`). (2) Every read of what a level
  below knows is `Facts<Reader>::get::<F>()`, with the sealed
  `Producer: Below<Reader>` relation making downward and same-level reads fail
  to compile (`fact_read_direction.rs`); every fact has one producer and a
  catalogue entry (`fact_catalogue.rs`). Facts are read live: no status table,
  no fact log, no stored copy a reader can fall back on. Level crates depend only on L0 and the level below
  (`factory-core/tests/level_dependencies.rs`).
  In the daemon, each level is a service (`engine.lN_service()`) over its own
  state group plus a level-bound `Wiring`; the owner map in
  `factory-daemon/src/level_ownership_tests.rs` places every source file
  (`every_daemon_source_file_has_an_owner`) and its ratchets fail a new
  cross-level state reach, service pull, impersonated fact read, direct
  provider call, extra `Arc<Engine>` in L4/L5 code, or L3 liveness push into L4.
  Their baselines are zero except the counted, deliberate ones below, and a
  baseline may only shrink: delete or lower the line when you remove one, never
  raise it.
  What to do instead: to learn something from below, add a fact (one producer,
  provider in the owning crate, kernel catalogue entry in the same PR) and read
  it; to act below, add a command on the adjacent port; to act above, you
  cannot: L4 is handed exactly two capabilities, `SuppliedFromAbove` (quality
  block at dispatch, functionary binding) and `SpawnAuthority` (may this caller
  spawn a workflow node; it calls `access.rs`, the one authorization check), and
  `above_calls` counts their use. Code that must read across levels for a view
  is a **page**: owned by `Owner::Wiring`, no state of its own, counted per file
  in `PAGE_BASELINE` (reach, services, people, providers), and named in
  `OWNERS` with what it composes. A page is an honest classification, not an
  exemption to grow. `L4Spawner`/`L5Spawner` are the only holders of an
  `Arc<Engine>` in level code; the thin `impl Engine` entry points in L4/L5
  files hand it over and do nothing else. Observers follow the D4 shape: read
  facts on a timer, with a bus event as an early hint only. L3 tells nobody
  about liveness: L4 reads `StandingAgentObservationsFact` from a cursor
  (`l3_pushes_no_liveness_into_l4_through_wiring`).
- A task's status comes from the agent calling `factory task report`, never from
  looking at a terminal and guessing. Runtime status is a liveness signal only --
  except a `blocked` a runtime reports through a lifecycle hook, which is the
  harness itself speaking, not a guess about a terminal, and the daemon may
  mark the run `Blocked` on that alone. A `blocked` a runtime only infers from
  the screen stays a suspicion: it may be shown, never asserted. A turn that
  ended is the same kind of fact: the harness saying so through a lifecycle
  hook -- herdr relaying one for `pi`, or Claude Code's `Stop`/`StopFailure`
  calling `factory task turn-ended` directly -- may fail a run whose agent
  never reported, unless the run is `Blocked` or the harness has background
  work that will wake it. An `idle` read off a screen never may; it may only
  hold such a fact back (a `Stop` another hook can overrule waits for one),
  never stand in for it.
- A task is the standing intent; a run is one attempt at it. Sessions, tokens
  and outcomes belong to the run. The task mirrors its newest run so lists stay
  cheap -- if you add a field to that mirror, clear it too, or a successful
  retry will show the previous attempt's error.
- A scope owns only its `.factory/config.yaml` and its own authored
  policies, `<scope>/.factory/policies/<framework>.yaml` (#390): a policy
  belongs to the scope it is written in, nothing is inherited down the
  tree, and Factory reads those files but never writes them. Runtime state
  stays in the instance root's `.factory/`; never put the database, socket,
  worktrees, or other daemon-owned state inside a scope.
  `.factory/knowledge/`, `.factory/datasets/`, `.factory/policies/` (the
  root scope's own policies, plus its `templates/` and `drafts/`
  subdirectories), `.factory/goals/`, `.factory/scenarios/`,
  `.factory/quality/`, `.factory/vex/`, `.factory/intake/` and
  `.factory/budgets/` are the one
  exception: authored
  content -- pages,
  dataset YAML, policy templates and policies (real and draft), the goals
  direction/cycle files, scenario files, quality profiles, VEX judgments and
  per-scope definitions of ready and monthly budget limits a person or an agent wrote by hand -- that
  nothing in Factory ever deletes
  or regenerates, and that is worth backing up like a scope's own files,
  even though it sits under the instance root's `.factory/` alongside
  everything the daemon does own.
- A channel with a bridge (#463) answers a send with `Receipt::Queued`: nothing
  went yet. What became of it is `ChannelDeliveriesFact`, which L4's outbox reads
  in its own pass; L2 never tells it. Never develop or test the bridge against
  Messages or its database: `--send-command`, `--messages-db` and a fixture with
  invented people are what the tests use. Its console, the journal and every error
  carry ids and states, never a word of a message or who it is to.
- A plugin that fails must never take the daemon down with it.
- Roles bound what an agent does by accident, not what it could do. Every agent
  runs as the owner and can reach the socket; one that omits its token is the
  owner. Never write anything that implies otherwise.
- Over HTTP nobody is the owner without a login. `interfaces/login.rs` is the
  one check, in front of the router: a new route is closed by default, and a
  test asks every route `http.rs` names for its 401. Open a path or accept an
  agent's token on one only in `is_open` or `takes_a_token`; a handler that
  takes a token calls `owner_or_token`. Never except an address, loopback
  included, and never trust a forwarded header: a reverse proxy connects from
  this machine. A password or a login's secret never goes into a log, the
  journal, an error or an argument.
- A role is data, not a match arm: role definitions, grant expansion and reach live in L3's `factory-agents/src/role.rs` (re-exported by `factory-core/src/role.rs`)
  and are checked in one place. A new request has to say which grant it needs --
  the match in `access.rs` has no wildcard arm, so the compiler asks.
- A scope with `private: true` is closed to every agent from outside it,
  whatever its role, for acting and for reading (`private_scopes.rs`). It goes
  by the data: a request naming the scope, or a task, run or agent of it, is
  refused, and its rows are taken out of every answer and event. So a row about
  something of a scope carries that `scope`, or the id of its task or run; a
  new read is added to the lists in that file's tests, which fail without it;
  and what names its subject by a name of its own goes into `scopes_behind`.
- Live facts and their nested schema live in L0, with a `Fact::Producer` and
  a complete typed catalogue test. The shared `Grant` vocabulary lives there
  too and is re-exported by `role.rs`; wildcard expansion stays in L3,
  while receipt deduplication, task-status mapping and conformance evaluation
  stay outside L0.
  L0 never depends on a producing level or gathers evidence itself. Typed
  providers own their live reads. Benchmark/knowledge providers now live in
  L5, the infrastructure expiry store supplies its L1 fact, and L4 supplies
  mirror receipts and Done-only provenance from its own stores. Their daemon
  `facts/` modules only construct physical owner providers. All registered
  live providers have physical level owners; the services and the command
  ladder are described in the layering rule below.
  L4 also owns inventory, scheduled dates, named task/workflow history,
  recovery evidence/import/journal, security reports and release selection.
  Its providers receive only own store capabilities, root and current plain
  scope identities. The shared L0 scope tree is the canonical lookup/ancestry
  algorithm for those identities and authored configuration: preserve name,
  exact-path, unique-leaf precedence and ambiguity errors; ancestry is path
  components, never name prefixes. A timer constructs a fresh provider per
  tick; never freeze scope identities across configuration reloads.
  Spend, frozen run conformance, production and process metrics are L4-owned
  providers too. Keep exact production selection distinct from metric subtrees.
  Operations' run arithmetic canonically re-exports L4; hour measurements use
  authoritative run/blocked-journal unions, shared with the occupancy chart,
  never its inferred-liveness or planned-work view. This is not six-service
  isolation; see the layering rule below for the services and command ports.
  Policy and fact-backed metrics ask `Facts<Reader>::get`. A port returns
  only its fact or a collection of it, never another level's report. The
  kernel read boundary enforces a sealed `Producer: Below<Reader>` relation:
  strictly upward reads only, including adjacent levels. Same-level calls
  stay in their service. The router and page composition use `Facts<People>`
  outside the ladder, not an internal level's identity. L1 infrastructure,
  L2 environment, L3 agent/runtime, L4 process, L5 assurance and L6 direction
  domain owners live in physical crates; core keeps
  compatibility re-exports. A physical owner declares
  `package.metadata.factory.level` and may depend on L0 or only the level
  directly below. The Cargo metadata guard includes aliases, target tables
  and dev/build dependencies. Do not add a core/facade back-edge, even for a
  test: whole-instance integration tests belong outside the ladder. Shared
  schedule, launch, time-span, opaque session-id and error values are L0; domain decisions
  remain in their owning level. The bound is a read-direction and dependency
  constraint, not an authorization boundary.
- Cumulative session usage is L0 vocabulary, and who can say it is L2's
  session observer (`Observer`, #467); only that typed data is parsed, never
  transcript text. An observer only looks: figures, states, ids and fixed
  codes, never what was said, and its word is display and evidence, never
  authorization. Ask it only through `Facts<Reader>`: L2's provider alone
  decides what a missing, failing or silent observer means (unknown, with the
  reason), and no run may fail for it or wait longer than its five seconds.
  Never call it an observer bus; that is the daemon's event stream. Run baselines, deltas and allocation
  belong to the process layer, and so does the ledger of standing agents:
  counted per harness conversation, and what a run read is the run's. The
  agent prompt/reporting seam is owned by L3:
  `TaskBinding.task` takes `AssignedTask`, not the full L4 task. Project a
  process task at dispatch with `AssignedTask::try_from(&task)`; only id,
  title, instructions and workflow/parent identity are typed in L3. Other
  task JSON stays private and opaque, forwarded only for existing plugins.
  Do not add lifecycle accessors or a facade dependency to this payload.
  Shared workflow references and knowledge hints are plain L0 command
  values, not new facts or knowledge-search logic.
  L3 owns the live AgentFact provider and declaration/foreman roster models.
  Configuration and authorization share its one role-chain implementation;
  ancestry is L0 path components, nearest definitions replace whole. Never
  pass a resolved roster or flat role cache into the provider. Constructors
  capture fresh plain declarations per read; preserve order, duplicate-name
  precedence, synthesized foremen, unknown versus empty grants and scope errors.
  Sandbox declarations are canonical L2 data, re-exported by configuration.
- Task/run/workflow/intake behavior, usage deltas and the TaskStore seam live
  in L4. Its generic plans/gates never import L5 requirements or L6 policy
  types. The sole execution-plan compiler is in L5; core's legacy `resolve`
  path only adapts producer declarations to its command inputs. A process
  task's origin is opaque: `.into()` a producer-owned `BenchOrigin` when
  constructing it, and decode it only in the benchmark owner. Keep its legacy
  JSON stable; never add benchmark accessors to L4. Placement (base and reset) rides on the origin;
  L4 reads it through `OriginRef::placement()`.
  Workflow definitions/runs, offline recovery action I/O/journal and deployment
  mirror receipts are L4-owned too. The daemon/Core paths canonically re-export
  those implementations; recovery receipts remain explicit operator evidence,
  never invented task/run status or deployment success.
- Check evaluation and Quality belong to L5, never L6. Project resolved
  policy declarations into `EvaluationSubject<Kind>`; L5 only echoes the
  producer's opaque classification. Quality supplies L5 subjects directly.
  Core keeps canonical compatibility paths, not another evaluator. Live
  lower evidence reads use the L5 Facts identity; knowledge and gate evidence
  are same-level calls. L5's physical evidence service now owns the actual
  lazy gather and Quality judgement. Policy reports/details and Scenarios
  share it; outside wiring supplies concrete owner capabilities, never an
  Engine callback. L6 projects only applicable authored budget caps/errors
  down; L5 reads their live spend. Preserve exact scope, path ancestry,
  shared subtree reads, twice-window stale coverage and unknown evidence.
  L5's live metric service owns selective lower reads, same-level benchmark
  calls, arithmetic, compliance and Quality figures. Its authored Quality
  load/fingerprint/dependency expansion is canonical too. L6 supplies raw
  applicable subjects, counting instructions, receipts and caps, never a
  Policy report/rollup. Request-only page failure preflights stay outside.
  Signposts use an actual L5 provider and canonical evaluator, computing
  their own metrics from raw authored thresholds, subjects, receipts and
  caps. L0 holds only plain observations. Dashboard and Inbox read the
  people-side fact directly; Operations never gathers it or counts it as
  attention. Cache only successful snapshots for a minute, invalidating on
  scenario metadata changes; never cache failed reads or invent task actions.
  L6 retains authored scenario intent and canonical compatibility exports.
  L6's live Budget service owns authored catalogue loading, month windows,
  scope selection and independent-cap assessment. It receives only fresh
  plain scope identities and the actual L4 spend fact capability, reading it
  through `Facts<L6>` with the canonical L0 `SpendQuery`. Never pass Engine
  callbacks, precomputed spend or a budget verdict into the service. The exact
  first instant of a month is known empty and does not read the provider.
  A budget that holds new work (#471) is L6's to author and L4's to act on:
  the limits come down as plain `BudgetLimit`s through `intent.rs`, L4 compares
  its own spend with them (`factory-process/src/budget_hold/`, at dispatch in
  `factory-daemon/src/budget_hold.rs`) and answers `BudgetHoldsFact`. Holding is
  opt-in per budget; an unknown figure, a broken file or a failed read must
  never hold or stop anything; and a run that is going finishes unless a limit
  for single runs stops it. `plan_price.rs` is the one place that prices
  subscription work at the plan's price, and what it cannot price is unknown.
  L6's live Goals service owns catalogue reads, cycle selection, path filtering,
  scoring, label context and manual check-in validation/history. It reads
  `MetricValuesFact` through `Facts<L6>`; the physical L5 provider gathers and
  computes values from raw authored inputs using its own live metric service.
  MetricId/MetricValue are plain canonical L0 vocabulary; the registry and
  arithmetic stay L5. Goals response structs are canonical L6 data with wire
  re-exports. Never pass a metric result into Goals from the outside router.
  Keep request-only compatibility failure checks outside both services; a
  request-local provider read-phase diagnostic may sequence those errors but
  is never metric evidence/status or a level reader's channel. Goal label
  execution still needs its adjacent command migration.
  L6's live policy-intent service owns template, scope-policy and receipt
  reads, lazy raw budget resolution and Quality's selected budget inputs. It
  reads the actual KnowledgeTags port through Facts<L6> and never accepts
  computed tags or an Engine callback. A policy belongs to one scope (#390):
  `policy::load` reads every scope's own `.factory/policies/` fresh, a scope's
  controls are only its own (nothing is inherited), and a parent's view is
  the subtree aggregate over the L0 scope tree by whole path components,
  counting every (scope, control) pair. PolicyDeclaration is canonical L6 but
  only an opaque legacy `policies:` block, kept verbatim and reported as a
  `legacy_policies` finding, never resolved or refused. Constructors capture
  fresh raw scope identities, not resolved policies or flat caches; preserve
  independent ancestor budget caps. Invalid limits stay raw error inputs,
  not absent defaults or L6 compliance verdicts.
  L6's physical Policy report/detail service reads CheckEvaluationFact and
  process inventory through Facts<L6>, owning its declarations, receipt
  history, classification, rollups, findings and remediation links. The
  physical L5 producer owns live gathering and the sole evaluator, returning
  kindless plain L0 observations/status/reference/finding data, never an
  upper report or classification. Precedence and result construction stay
  private L5 behaviour; canonical legacy status/result re-exports keep JSON.
  Preserve shared-gather failure priority over deferred raw budget errors,
  distinct report/detail clock timing and full maps_to subject sets.
  The same L6 service owns live reporting-clock subtree selection, typed
  L2 exploited-finding/L4 confirmed-report reads and receipt-history folds.
  Attestation and withdrawal validation/writes stay with its own append-only
  store. Preserve failure order, exact item scope, corrective anchors and
  deadline deduplication; a withdrawal is a new row, never a status update.
  L6's live Scenarios service owns authored real/draft catalogue selection,
  overlays, goals, backlogs, forecasts and promotion deltas. It reads metrics,
  inventory, production and kindless L5 check facts through Facts<L6>, never
  supplied values or a callback. Request phases preserve outside-only metric
  compatibility error priority. Promotion compares both subject sets against
  one overlay-selected gather via the L5 CheckComparisonFact, then calls its
  same-level remediation service and adjacent command chain. Legacy task
  hydration remains outside; Scenarios response data canonically belongs to
  L6 with unchanged wire re-exports. Remaining command paths still need migration.
  L6's own authored plan inputs feed the actual L5 plan provider, which loads
  fresh Quality profiles and invokes the sole compiler. L0 holds plain generic
  plan data; enforcement and evaluation methods remain outside it. L4's live
  blueprint provider exposes strongly typed authored fields, normalizing legacy
  rows without exposing task/run lifecycle. Preserve every authored field in
  both directions; the schema and projection tests guard against silent drops.
  L5's preview service reads those blueprints and L3's declaration-order roster
  through Facts<L5>, owning validation, part preview, injection, binding and gap
  judgement with the canonical process algorithms. The roster contains only
  raw default/name metadata, never arguments, resolved actors or role verdicts.
  L6 Policy selects workflows and folds typed L5 targets/preview observations;
  whole-store errors are fatal, individual refusals are findings. Preserve
  category overrides, original author labels and deferred failure order.
  Dispatch binds through that same L5 owner, but still compiles plans fresh;
  an advisory preview never becomes execution evidence. No Engine callback,
  precompiled plan or upper report enters the preview service.
  L0 holds only shared receipt/identity data, not
  reporting-clock arithmetic, budget decisions or conformance evaluation.
  L6 still owns authored policy and budget intent. Policy remediation and
  scenario promotion command L5; L5 submits only through its adjacent L4
  creation port. Quality owns its own refusal/deduplication rules in L5.
  Both use live inventory facts, not TaskStore or command-response task state.
  L4 owns full creation validation/persistence/journalling; L3 owns selection
  and runtime validation behind L4's adjacent port. Commands return ids only.
  The router hydrates legacy task payloads through People's live L4
  TaskSnapshotFact, never a level service. The sealed Commands relation allows
  exactly five adjacent edges; no callback into Engine supplies creation.
- Every knowledge page and document belongs to a scope (#423), worked out on
  each read from the one vault: frontmatter `scope:`, else the deepest
  scope folder holding the file, else (documents) the one scope whose pages
  reference it, else the root scope. A scope shows its subtree; a search from
  it adds its ancestors, never a sibling. L5's `knowledge` module decides
  this from plain L0 scope identities, resolves links over the whole vault
  before narrowing, and hands a provider only the allowed page ids
  (`search_scoped`): a provider knows nothing of scopes.
- A dataset is for one scope: its `scope:`, else the one its cases name
  (`Dataset::own_scope`). A write or a bench start with a case of another scope
  is refused, a read only reports it, and settling the scope never changes a
  case, since a version's cases are frozen by digest.
- Benchmark/dataset/knowledge behavior and the KnowledgeProvider seam belong
  to L5. Core's configuration adapter projects resolved agents into L5's
  `ConfigurationInput`; it must never serialize or debug-print raw arguments.
  Group by full arguments, not redacted flags; only model, redacted flags and
  the configuration hash leave the owner. The benchmark store owns its same
  schema in L5, with cross-adapter integration tests outside the ladder.
  A dataset revision has exactly one `BenchRun` (a unique index, not a
  convention): a start is a `BenchAddition` inside it with its own agents,
  concurrency, note and state, and cases and base commits are frozen when a
  case first joins. Work out a start only in `bench_plan`, under
  `bench_edit`. Never delete an attempt that stopped counting: mark it
  `left_out` with the reason. Never average over a run's configurations: a
  reader names one (`judged_configurations`). Runs of older instances are
  folded by `bench_migration` when the store opens, and their ids stay valid
  as aliases, so look a run up with `get_run`, not by comparing ids. L5
  owns the independent benchmark timer; never add its sweep back to L4's
  task/watchdog tick. Keep immediate startup, cadence, no overlapping sweeps,
  missed-tick delay and shutdown behavior. L5 reaches L4 only through
  the L5 to L4 command port and L4 facts, and its timer goes through `L5Spawner`.
- L6's `factory-direction` owns authored policy templates, scope policies and
  their subtree aggregate (#390), goals,
  scenarios, budget intent and reporting-clock arithmetic. It depends only on
  L0 and L5, including in tests. It projects declarations to L5 evaluation
  subjects and plan sources; never import an L4 task or compiler API there.
  Policy report/export data and the live GoalsStore are owned there too,
  with canonical old Core/wire paths and unchanged JSON/SQLite schema.
  The policy receipt store owns only `policy_attestations` in L6; L4's
  `RunEvidenceStore` owns `run_attestations` and `artifact_provenance`.
  The daemon opens both on the same existing instance database, with unchanged
  tables, indexes, append-only records and JSON. Never make L6 store or read
  process evidence directly; upward live reads still use its fact ports.
  Storage ownership is separate from service ownership: the L4 and L6 services
  reach these stores only through their own state.
- L1 owns backup history, deployment/health history and infrastructure expiry
  cache stores. L2 owns the credential expiry cache; L6 owns renewal push
  attempt receipts. Each opens only its own existing tables on the instance
  database. There is no public generic table selector across levels. Failed
  or incomplete metadata discovery retains earlier evidence without freshening
  it; interrupted push claims remain attempted, not delivered or retried as if
  nothing happened. Current-cache retirement and health retention keep their
  existing rules; append-only histories stay append-only. Native probes, timers
  and gatherers run under their level's service.
  L1's live backup, environment metrics/publication, renewal declarations,
  daemon configuration and scope-capacity providers now physically own their
  reads. Wiring supplies only their own stores/cache and fresh plain inputs.
  Backup pages and facts share one gather; environment page decorations from
  L4 stay outside L1. Native read-only host probes and interface/bind derivation
  live in L1 too. The sole shared calendar grid is L0; task misfire decisions
  remain with the scheduler.
  L2's credential presence/expiry, dependency inventory, exploited findings,
  release SBOM and sandbox-evidence providers physically own their live reads
  too. The OpenShell runtime/cleanup records and evidence collector share one
  L2 implementation; daemon paths re-export it. Credentials are metadata-only
  on these reads: never open values or run a source. Authored catalogue dates
  and file changes count on the next read. Preserve exact-scope evidence,
  immutable attachments, bounds, provenance and unknown/partial coverage.
  Attachment metadata and secret metadata are read by pages; attachment commands
  go through the L2 service.
- Wire envelopes, responses, observer events and the unchanged Interface seam
  live in `factory-interfaces`, outside the stack. Whole-instance config/scope
  loading and cross-level page projections live in `factory-composition`.
  Core re-exports canonical paths. Neither outside owner may depend on Core,
  the daemon or plugins; no level may import either, even through an alias or
  dev/target table. They are not extra level services or a fact channel.
  Keep the lossy observer bus and run-token redaction unchanged. Actual mounts,
  `Engine::handle(Envelope)` and the single `access.rs` authorization check
  remain in the daemon.
- Which roles exist is a question about a scope. `Engine::roles_for(scope)`
  resolves the chain -- presets, the root's `roles:`, then each scope's
  `scope.roles` down to that scope -- from the live snapshot, and `authorize`,
  `set_agent_role`, declaration writes and the guide all ask it; never keep a
  second, flat copy. Ancestry is `Scope.path`, never a name, and inheriting a
  definition never widens reach past the agent's own scope.
- A permanent agent is quiet by design. It is checked for whether its session is
  still there and nothing else -- never for whether it has said anything. The
  run timeouts must not reach it.
- The guide (`AgentContext::factory_guide`) and the reporting contract
  (`AgentContext::reporting_contract`) are the only two places Factory tells
  an agent how to use it. Anything else an agent needs to know belongs in one
  of those two, not in a third place invented for the occasion.

# Factory

A daemon that hands tasks to coding agents and watches what happens.

A task is created — by a person, by a schedule, or by another agent. The daemon
opens a session in an agent runtime, starts an agent in it, and gives it the
task along with instructions for how to report back. The agent works, reports
progress, and closes the task. Everything is visible live over a CLI, an HTTP
API, and a web UI.

This is a prototype. It runs, and the parts that do not work yet say so.

## The six seams

Everything Factory can be pointed at something else is one of six traits, and
the daemon cannot tell a built-in implementation from a plugin:

| Adapter | What it decides | Ships with |
| --- | --- | --- |
| **Agent** | how a harness is started, what a task sounds like to it, and how to check it starts | `claude-code`, `pi`, `codex`, `opencode`, `shell` |
| **Agent runtime** | where agents actually run | `herdr` |
| **Session observer** | who says what the agent sessions on this host are doing and using — it only looks; one for the instance, `daemon.session_observer` | `herdr`, and `none` to switch it off |
| **Task store** | where tasks live — the CRUD contract, chosen per scope | `sqlite` |
| **Interface** | how the outside reaches the daemon | `cli` (unix socket), `http` (REST + WebSocket + UI), `telegram` (mounted for each channel with an `inbound:` block, not listed under `daemon.interfaces`) |
| **Knowledge provider** | how the knowledge vault is searched — read side only | `keyword` |

The public compatibility paths are in `crates/factory-core/src/adapter/`.
The session observer's trait, `Observer`, is owned by L2's
`factory-environment`, the Agent and runtime traits by L3's `factory-agents`,
the TaskStore trait by L4's `factory-process`, and KnowledgeProvider by L5's
`factory-assurance`; the Interface seam is owned by the outside-stack
`factory-interfaces`. Core canonically re-exports all six. None knows
about sqlite, herdr, axum, or any other concrete choice.

## Quickstart

```sh
cargo build --workspace

mkdir -p /tmp/demo-factory/projects/demo
target/debug/factory-daemon --root /tmp/demo-factory init --scope projects/demo
target/debug/factory-daemon --root /tmp/demo-factory run
```

Then, in another terminal:

```sh
export FACTORY_ROOT=/tmp/demo-factory
alias factory=target/debug/factory

factory status
factory adapters

# The `shell` agent runs the instructions as a shell command. No model call.
factory task create "say hello" -i "echo hello > hello.txt" --agent shell --estimate 5s --run
factory task list
factory task log <id>

# A real agent, in the same shape.
factory task create "add a test for the parser" \
  -i "Add a test covering empty input, then run the suite." \
  --scope demo --agent claude-code --estimate 40m --run

# Recurring work. A cron schedule is UTC unless it names a timezone.
factory task create "morning sweep" -i "..." --estimate 10m --schedule "0 9 * * 1-5" --timezone Europe/Berlin
factory task create "heartbeat" -i "date >> beat.txt" --agent shell --estimate 1s --schedule "every 5m"

factory watch
```

The web UI is at <http://127.0.0.1:8787>. Give it a password with
`factory login set-password` (see "The login"); a daemon bound past loopback
answers no browser until it has one.

## Task agents and standing agents

Most agents exist for the length of one task. Some should just be there — an
assistant to talk to, a session kept warm in a project you work in every day.
Those are **standing agents**, and a scope declares them:

```yaml
# projects/demo/.factory/config.yaml
version: 1
scope:
  id: 8fc86b67-aeba-4935-a623-d75f59d77acd
  name: demo
  agents:
    - name: watcher
      harness: pi
      lifetime: permanent     # started with the daemon, restarted if it dies
      args: ["--model", "opus"] # arguments for this declaration only
    - name: claude
      harness: claude-code
      lifetime: permanent
      instances: 3            # three standing sessions side by side; absent means 1
      max_sessions: 5         # standing instances and runs together (#179)
    - name: scratch
      harness: shell
      lifetime: temporary     # startable, but nothing starts it on its own
    - name: reviewer
      harness: claude-code
      lifetime: task          # not standing: offered for tasks in this scope
      sandbox: docker         # declared only; openshell is the enforced one -- see Sandboxes
    - name: codex
      harness: codex
      max_sessions: 3         # at most 3 sessions of this agent at once (#179)
    - name: local
      harness: pi
      args: ["--model", "qwen3.8-27b"]
      ack_timeout_seconds: 600 # a local model's slow first turn (#385); absent = the daemon's
```

A permanent agent is **never failed for being quiet** — being quiet is what it
is for. It is only ever checked for whether its session is still there, and
restarted if it is not. The run watchdog, with its acknowledgement and run
timeouts, does not touch it.

On startup the daemon lines up what the config declares against what is still
running, and says which of the three things happened: a session that outlived
the daemon is **adopted** rather than duplicated, a declared agent that is not
up is **started** if it wants starting, and a session whose agent the config no
longer declares is **closed** rather than left for somebody to find next week.

A session outlives the daemon only if its harness does. After the host or
herdr's server restarts, herdr opens every pane again under the id it had, but
with an empty shell in it, so a pane that is there proves nothing: a standing
agent's or a run's session is `gone` once herdr sees no agent in its pane,
nothing but the pane's own shell is in the foreground, and no job of that shell
is suspended (ctrl-z). A permanent agent found like that is brought back **on
the conversation it was last in**, and the empty pane is closed, unless you
have it open in Factory. While an instance is up its conversation is noted on
its row about once a minute, from the harness's own record of the process (see
"Restarting one on its own conversation"); that covers Claude Code and codex.
pi and OpenCode keep no such record and start a new conversation, as does an
agent nothing was said to. If the conversation does not open, or the session
goes again within seconds of opening it, a new one is started and the daemon's
log names the one it left.

`lifetime` may also sit inside the singular `agent:` block, which is how
instances written before standing agents existed already spell it.

### Direct work: what a permanent agent does in its own conversation (#476)

Much of what a permanent agent does has no task: somebody types into its
session and it works. So that this is not invisible, the agent opens a task for
it itself, in the same conversation:

```sh
factory work start "Sort the meeting notes" --estimate 40m
factory work progress "half of them are in" --estimate 60m   # a new estimate is optional
factory work waiting "which folder for the rest?"            # the time until it goes on is not working time
factory work done "All sorted, two were duplicates."         # or: factory work failed "why"
factory work status
```

This is an ordinary task with one run whose trigger is `direct`. It has a
journal, an estimate, a result and a cost, and it is in every list. What is
different about it:

- **The session stays as it is.** The run is bound to the conversation it
  belongs to, and nothing that happens to the run reaches it: cancelling or
  deleting the task, a watchdog, a restart of the daemon or of the agent, all of
  them end at most the task. It has no session of its own, no worktree, no
  timeout and no slot of `max_sessions`.
- **Factory cannot start it.** It is not run, retried, scheduled, moved to
  another agent, reopened or answered from outside. Talk to the agent instead,
  or create a new task.
- **The owner hears nothing of it.** It raises no message, no escalation and no
  task for the orchestrator: whoever it is for is in the conversation. A question
  is a wait (`factory work waiting`), not a blocked run.
- **Only the session itself says what it works on.** It is recognised by its own
  token, one open task per session; a second `start` is refused and names the
  open one. Of two instances of an agent each has its own.
- **The estimate counts working time.** `start` without one is refused, and says
  how the agent's last tasks compared with what it had expected.
- **A task the agent creates meanwhile points back** to what it had open
  (`created_from`).
- **Work that nobody closes is closed after 24 hours without any work on it**, as
  "no result reported", with the time at which it was last worked on. A question
  may wait longer than that, unless its session has been gone for 24 hours: then
  nobody is left who could answer or close it.

The agent knows all this from its guide. Claude Code, codex, pi and OpenCode take
part. With Claude Code the daemon also hears when a turn begins, uses a
tool and ends, so a wait ends by itself when the agent works again, and an agent
that has worked for two minutes without opening a task is reminded once in that
turn. With the others the liveness record says when work goes on, and there is no
reminder.

What is kept of it is the declaration's choice:

```yaml
    - name: watcher
      harness: claude-code
      lifetime: permanent
      track_work: times       # full (the default) | times | off
```

`times` is for an agent whose subjects are nobody's business: title, progress,
question and result are dropped before anything is stored, journaled, published
or logged, and what remains is the title "Work", when it began and ended, and how
long it took. `off` keeps nothing, and the agent is not told of `factory work`.
The setting is read on every call; the stricter of what held when the task was
opened and what holds now counts. An agent that is already running learns of a
changed setting, and of `factory work` at all, when it is restarted on its own
conversation (`factory agent restart`).

**A standing agent can keep several standing sessions (`#329`).** `instances:
3` on a permanent or temporary declaration keeps three of it up side by side;
absent means one, which is what every declaration written before this key
meant. Each instance has its own id, herdr name, state and attach line:
instance 1 keeps exactly the id and herdr name a single standing agent always
had (`demo/claude`, `factory-demo-claude`), so a config that never says
`instances` behaves, and is named, as it did; the others are `demo/claude#2`,
`demo/claude#3`, … with herdr names that carry their number
(`factory-demo-claude-2-<hash>`). Reconciliation works per instance: on
startup every instance that outlived the daemon is adopted, none is started
twice, and a permanent instance whose session dies is brought back as itself.
`instances: 0`, any count on a task agent, and more instances than the
agent's or its scope's `max_sessions` are refused at load, naming the scope
and both numbers: each live instance holds one of those sessions, so there
could never be that many. Exactly as many as `max_sessions` is accepted, since
an agent people only talk to needs nothing more, but it leaves no session for a
run: `factory agent scale` and the roster's + answer with a warning, and a task
for that agent waits until `max_sessions` is raised (`factory agent
max-sessions`, below) or the agent scaled down.

The count can be changed live, without touching the YAML by hand:

```sh
factory agent scale demo claude 3     # keep three up
factory agent scale demo claude +1    # one more; -1 for one fewer
```

The same request is `POST /api/agents/scale` (`{scope, name, instances}` or
`{scope, name, by}`) and the roster's − / + next to Start and Stop; all three
reach one handler, and none of them writes the file itself. The new count is
written into the scope's own `.factory/config.yaml` through the same edit path
the roster's **New agent…** uses -- only that one `instances:` line changes or
is added, every comment and sibling stays where it was, and the file is
parsed back and refused unless it then says exactly what was asked -- and the
live snapshot is updated, so the count survives a restart and the YAML stays
the source of truth. It takes the `agent.configure` grant with scope reach,
like any other declaration edit. Scaling up starts the new instances in the
background when the agent is already up, or when it starts itself and nobody
has stopped it. Scaling down takes the highest-numbered instances above the
count away, but **never forces one down**: an instance whose runtime says it
is working or waiting on an answer, or that a person has in front of them --
its terminal open in Factory, its transcript read or a key typed into it in
the last minute -- is left up, and the answer names it and says why
(`claude in demo: 1 wanted, 2 up; stopped demo/claude#2; demo/claude#3 left up
because it is working -- it stops once it is idle`). The supervisor stops it
on the first tick it is idle, and does not restart it should it die first.
herdr reports no attached client per pane, so a person in `herdr agent
attach` who has not typed anything is not seen. Every scale is announced on
the event stream (an `agent_scaled` event with who asked, which `factory
watch` prints as `agent demo/claude scaled 1 -> 3 by the owner`), in the
daemon log, and in the `factory:agents` journal below.

**The limit can be changed live too:**

```sh
factory agent max-sessions demo claude 6    # at most six sessions of it at once
```

It writes the declaration's `max_sessions:` the way a scale writes
`instances:`, for a standing agent or a task agent, under the same grant and
reach, and is refused where a config load would refuse it: `0`, or fewer than
the instances the agent keeps. It is in force at once. Tasks waiting for a slot
start on the scheduler's next tick, oldest first, as far as the new limit lets
them. A lower limit ends nothing: sessions already open are left to finish, and
no new one starts until enough of them have. The answer warns when the standing
instances still hold every slot. Announced as `agent_max_sessions_set`, on the
event stream and in the journal. Neither this nor a scale costs a run that is
continued later its conversation. Removing the limit, and the scope's own
`max_sessions`, stay edits of `.factory/config.yaml` with a restart of the
daemon.

**Each instance on its own (`#330`).** Every standing instance can be opened,
connected to, stopped and started without touching the others, from the CLI
and from the roster:

```sh
factory agents                                  # a line per instance: id, state, uptime, attach
factory agent attach 'demo/claude#2'            # this terminal becomes #2's; detach returns
factory agent attach 'demo/claude#2' --print    # just print the command
factory agent stop   'demo/claude#2'            # #2 only; #1 and #3 keep running
factory agent restart 'demo/claude#2'           # #2 back on the harness installed now, same conversation
factory agent start  demo claude --instance 2   # #2 only
factory agent start  'demo/claude#2'            # the same, by its id
factory task log factory:agents                 # who started, stopped, attached to, scaled or renamed what
```

An instance's id is `scope/name` for instance 1 and `scope/name#n` for the
others; `stop`, `output`, `input`, `role` and `attach` all take one, and
`scope/name#1` means `scope/name`, so every script and guide written before
instances keeps working. Quote an id with a `#` in it: a shell reads the rest
of the word as a comment, and zsh's extended glob treats `#` as an operator.
`start <scope> <name>` still starts every instance the declaration keeps; with
`--instance n`, or given an id, it starts that one, and refuses a number the
declaration does not keep (`factory agent scale` changes the count).

`factory agent attach <id>` asks the daemon which session that instance is
in -- it never derives a herdr name itself -- and runs the runtime's own
attach command (`herdr --session factory agent attach <runtime-name>`) in
place of itself, so the terminal is herdr's and detaching works the way
herdr's does. Over `--url` (`FACTORY_URL`), where the daemon's herdr may be
on another machine, and with `--print` or `--json`, it prints the command
instead. An instance that is not up has nothing to attach to, and a `shell`
instance is a plain pane with no named agent, so both are refused with the
reason rather than handed a command that would fail -- the roster's Terminal
still opens a shell instance. Resolving the command needs no grant: `factory
agents` prints the same line to anyone. It counts as a person in front of the
instance for the next minute, the same as a read of its screen, so a
scale-down or a stop in the page in that minute says so.

A stopped instance stays stopped -- the meaning `stop` always had: nothing
brings it back on its own, not the supervisor, not a daemon restart's
reconcile, and not a scale-up around it (`instances 2/3 up · stopped 1 of 3`
on the roster, `stopped by the owner 4m ago` on its line). Only a start that
names it, or a start of the whole agent, does.

Before the roster stops an instance it asks the daemon what that would cost
(`POST /api/agents/stop-check`): a person attached -- named the way they were
seen: its terminal open in Factory, its transcript read, a key typed, or
`factory agent attach` run for it, and by whom -- a turn under way, or a
question it is waiting on an answer to. If any, the page says so in place
and waits for **Stop anyway**; if none, it just stops. These are L3's own
observations, the same three a scale-down never stops an instance for. No
task run is ever given a standing agent's session, so "the run it holds" is
the turn its runtime says it is in the middle of; the runs listed under an
agent on the roster have sessions of their own and are not touched by
stopping an instance. The CLI's `stop` does not ask: it is typed on purpose,
and scripts rely on it.

**Restarting one on its own conversation.** A task agent picks up a new
harness or a changed declaration on its next run; a permanent one keeps the
binary and the args it started with, and `stop` then `start` opens a fresh
conversation. `factory agent restart <id>` brings one instance back on the
harness installed now and the args declared now, in the conversation it was
in:

```sh
factory agent restart demo/claude              # demo/claude resumed conversation 59edd824-…
factory agent restart 'demo/claude#2' --json   # {"kind": "restarted", "restart": {"conversation": "59edd824-…", …}}
factory agent restart demo/claude --fresh      # no conversation to go back to: start a new one
```

It is refused, with a non-zero exit and nothing stopped, while the instance
is worth something to somebody -- the same three things a scale-down never
stops one for: a person attached, a turn under way, a question waiting. The
refusal names which and says `busy` (`demo/claude is busy: it is working.
Nothing was stopped; restart it once it is idle`), so a scheduled job can read
it as "try again on the next tick" rather than as a failure. An instance that
is not up, or a surplus one a scale-down is draining, is refused as well.

The conversation is the one the runtime's usage saw this instance's harness
running as -- the same reading `factory task run --continue` resumes a run
from -- and, when that names none (Irrlicht lists a process whose
conversation it does not know as `proc-<pid>`, which is never taken for one),
the one the harness itself keeps for the process in the session: Claude Code's
`~/.claude/sessions/<pid>.json` (`CLAUDE_CONFIG_DIR` if set), or the
`thread-writer-locks/<thread>.lock` a codex process holds open in `~/.codex`
(`CODEX_HOME` if set; asked of `lsof`, of `/proc` on Linux), with herdr naming
the pane's processes. It is written on
the instance's row before anything is stopped. codex writes a thread's
rollout at its first turn, so a thread with none under `sessions/` or
`archived_sessions/` has had nothing said in it, and neither has a Claude Code
conversation with no transcript under `~/.claude/projects/`: there is nothing to
resume and nothing to lose, and the restart starts it fresh without `--fresh` and
says so (`demo/codex restarted fresh: nothing had been said in conversation
01a18d99-…`). With none found, or
an adapter with no resume (`--resume <id>` for claude, `resume <id>` for
codex, `--session <id>` for pi), the restart is refused unless `--fresh`, and
the reason says what was asked and what answered. Before stopping anything it
also checks that the harness starts (its `--version` probe, asked afresh), the
codex model gate and the scope directory, so a restart that could not come
back up leaves the running one alone.

Then the old session is stopped and confirmed gone -- never two processes on
one conversation; one that does not go within ten seconds is left stopped and
says so -- and the instance is started again as the same id and instance,
from its declaration as it reads now, with the resume arguments first, a new
identity token (as every start gets) and any role it was given. Every start,
stop, restart, reconcile and supervision of an instance holds that instance
while it works and reads its row again once it has it, and the supervisor
only tries: an instance in the middle of a restart is left to it, so nothing
starts it a second time in between.

`agent.restart` is its own grant, held by `foreman` and named by any other
role that wants it; neither `agent.stop` nor `agent.start` implies it, since a
restart never leaves one down and never brings up one somebody stopped. Like
a stop it reaches the agent's own declaration with `reach: own`, its own
scope with `reach: scope`, and its own scope and every scope below it with
`reach: subtree` -- and, held with `reach: scope` or `reach: subtree` in the
instance's root scope, every scope's standing agents: a harness is installed
once for the whole host, so bringing every standing agent onto it is the
instance's own upkeep, the way backups are.

**One instance on another harness or model.** Each standing instance can run
on a harness and model of its own, so `demo/claude#2` can be a codex session
beside a Claude Code one:

```sh
factory agent models codex                                     # what it can be started with
factory agent harness 'demo/claude#2' codex --model gpt-6-sol  # #2 only
factory agent harness 'demo/claude#2' codex                    # codex's own default model
factory agent harness 'demo/claude#2' --config                 # back to the declaration
```

On the roster it is **Change…** beside each instance under an agent's Setup.
All of them reach one handler (`POST /api/agents/harness`). An instance that is
up is stopped and started again **on a new session**: a conversation does not
move from one harness to another, so what was said in it is left behind, and
the page says so before it goes ahead. The harness's own record of it stays
where it was, and the answer and the journal name its id. Everything a restart
checks before it stops anything is checked of the new harness first. A busy
instance is refused as a restart refuses it, unless `--force` -- on the page,
**Switch anyway** once it has named what would be interrupted. An instance
that is not up only keeps the choice and starts on it.

The choice is kept with the instance, like a role somebody gave it, and never
written into `config.yaml`: it holds over restarts, a session that dies and a
rename, wins over the declaration until it is cleared, and choosing exactly
what the declaration says clears it. On the declared harness every other
declared argument stays and only the model (`--model`, `-m`, and pi's
`--provider`) is replaced; on another one the declared `args:` are left out,
because they are that program's flags -- its permission mode among them. Tasks
started for the agent are not affected: a run starts from the declaration.
`shell` is refused, since it talks to no model.

The models offered are the harness's own list, asked when the picker opens
(`codex debug models`, `pi --list-models`, `opencode models`; for Claude Code
its aliases, which follow its newest models). Any other name can be typed. A
codex model is refused when the backend's list does not have it, which the
daemon knows once some scope declares a codex agent. It takes the
`agent.configure` grant with scope reach, like the declaration edits it stands
in for.

Starting, stopping, attaching, scaling, limiting, restarting and renaming are journaled with who
asked, under the fixed journal id `factory:agents` (`agent_started`,
`agent_stopped`, `agent_attached`, `agent_scaled`, `agent_max_sessions_set`, `agent_renamed`, `agent_restarted` with the
session it left, the one it came back on and the conversation, and
`agent_start_refused` / `agent_restart_refused` for one that did not happen,
with the reason, and `agent_restart_failed` for one that stopped its session
and did not come back up, naming the conversation to pick up by hand; and the
same three for a harness choice, `agent_harness_chosen`,
`agent_harness_refused` and `agent_harness_failed`; `source`
is `owner` or `agent`, `data.by` names which). L3 keeps what it was asked in a bounded log and L4 reads it from
a cursor on its tick (`StandingAgentActionsFact`), the way it reads L3's
liveness observations, so an entry can trail the action by a tick.

`sandbox` says where an agent's runs execute: `none` (the default),
`openshell`, `docker`, or `srt`. **`openshell` is enforced** (`#218`): every
task run of such an agent starts inside its own [NVIDIA OpenShell][openshell]
sandbox, under the policy its `openshell:` block declares, or does not start
at all -- see [Sandboxes](#sandboxes). `docker` and `srt`
([anthropic-experimental/sandbox-runtime][srt]) are still **declared only**:
read, stored and shown on the L2 Environment page, but an agent declaring one
starts exactly the way one declaring `none` does.

[openshell]: https://github.com/NVIDIA/OpenShell
[srt]: https://github.com/anthropic-experimental/sandbox-runtime

**`max_sessions` is enforced (`#179`).** An agent declaring it may have at
most that many sessions open at once -- a run of it `Dispatching` or already
holding a session, plus one for each live standing instance under the same
name (`instances:`, below). A scope may declare its own `max_sessions` too (in its `scope:`
block, root included), a cap shared across every agent in it; the two apply
together, whichever is tighter. `0` is refused at load, naming the scope,
since it would never run anything. Absent, on either, is unlimited -- today's
behaviour for a config that names neither. A dispatch that would exceed
either cap is **held**, not failed: the task stays `Pending`, carrying a
`slot_wait` (agent, scope, trigger, when it became due, when the hold began)
and a `capacity_held` journal entry, and starts the moment a slot opens --
another run of the same agent ending, or a scope-mate's. Every trigger goes
through the same admission check (manual, a schedule's slot, a queued retry,
a workflow node, a bench attempt), so all are held the same way and released
the same way: FIFO by when they became due, oldest first. `factory status`
prints each capped agent's `in_use/max` and how many are waiting; the
Operations tab's Flow card and `factory stats` show a scope's own cap the
same way they show everything else about a scope (see "Operations" below).
A held task appears in the L4 pending board as "waiting for a slot" rather
than "due" or "manual, not run".
When the agent's own standing instances hold every slot, no run ending will
free one. The `slot_wait` then carries that as `stuck`, and the journal entry,
`factory task show`, the board and a refused `factory task run` all say that the
wait will not clear by itself, and what to change: raise the limit with the
`factory agent max-sessions` command it spells out, or scale the agent down.
Where it is the scope's own `max_sessions` that is full, that is raised in the
scope's `.factory/config.yaml`, with a restart of the daemon.
The wait follows such a change, with one more journal entry and its place in
the queue kept.

`args` works in both the singular `agent:` block and entries in `agents:`. The
daemon appends these arguments after any defaults supplied by the adapter, so a
declaration can override a repeated flag for one scope without changing the
shared adapter. A task that names a bare adapter with no matching declaration
still uses only that adapter's defaults. The `shell` agent does not accept
`args`: it runs the task instructions as the command itself.

A standing agent never gets a task prompt — `prompt()` is only called for a
task run — so it is told about Factory itself through `launch_spec` instead,
the one call every agent gets. `claude`, `pi`, and `opencode` each get the
guide through their own system-prompt mechanism (a file for `claude` and
`pi`, an env var for `opencode`); a task run on those harnesses gets the same
guide the same way, so the prompt itself stays narrower. `codex`'s own
`developer_instructions` config key takes text, not a path, and a
multi-paragraph argument does not survive `herdr agent start` — verified
live, herdr refuses it outright rather than mistyping it — so `codex` takes
the documented fallback: a task run gets the guide above the task in its
prompt, and a standing `codex` agent is told in that one line which file to
read its guide from (#476). `shell` is not a model and gets no guide either
way. A standing agent's session that outlived
the daemon is *adopted* rather than restarted, so it keeps whatever guide it
started with; a role given to it afterward with `factory agent role` is not
reflected in a guide already sitting in a launched session.

**`codex` commands do not see their own session's environment (#147).** Codex
CLI runs every interactive session on one shared background app-server, and
runs shell commands in that server's host process. Both are started once, by
whichever `codex` session comes first, and keep *its* environment. A later
run's commands therefore see an earlier run's `FACTORY_*` values, with a
token that died when that run ended, and an earlier run's `HERDR_*` values,
possibly those of the company's live herdr session. So a `codex` task run's
reporting contract writes the socket and the run token into every command
(`factory --socket … --token … task report <id> --run-token … --status …`,
and `task attach --id … --run-token …`). Flags beat the variables in the CLI,
so reporting works whatever the host inherited. The token is in the prompt,
and so in the harness transcript. It is good only while the run is active.
A standing codex agent's guide names a file instead: `--token-file` reads the
session's own token from `.factory/guides/`, where only the owner can read it,
and wins over `FACTORY_TOKEN` (#476).
Everything else a codex agent runs still sees the stale variables, so
**never start a throwaway instance's codex run while a live one might own
the shared server**: its herdr calls can land in the live session.
`codex --no-daemon` would avoid the shared server, but on Codex 0.157 its
fresh command host timed out on this machine, so it is not used.

Every agent has a **role**, and a task names a **concrete agent**, not a
harness. `assistant` and `scratch` are different agents even when both are pi.

```yaml
# projects/demo/.factory/config.yaml
version: 1
scope:
  id: 8fc86b67-aeba-4935-a623-d75f59d77acd
  name: demo
  agents:
    - name: assistant
      harness: pi
      lifetime: permanent
      role: foreman        # worker is the default
```

- **worker** reads tasks, and updates the ones assigned to it — its own scope,
  its own name. It cannot create tasks, start or cancel runs, or hand its work
  to somebody else.
- **foreman** runs a scope: it creates tasks there, edits any of them, and
  assigns them to the other agents in that scope. Its authority stops at the
  scope boundary — a foreman in `demo` cannot touch `root`.
- **triager** coordinates the intake gate and runs nothing itself: it receives,
  triages, assesses and decides intake items across its scope, but holds no
  `task.*`, `agent.*` or `workflow.*` grant at all — starting a triage run
  (`intake.triage`) is as far as it reaches, and that run executes as the
  scope's own worker or whichever agent it names, never as the triager.

An agent says which one it is by presenting the token Factory put in its
session as `FACTORY_TOKEN`; the CLI sends it on every request. Over the socket
no token means the owner; over HTTP it means nobody, unless the request comes
from a browser that has logged in (see "The login").

Those three are not the whole list. A role is a **name**, a set of **grants**,
and a **reach**, and an instance names as many as its way of working needs:

```yaml
roles:
  runner:
    describe: starts the work that is already on the board, and nothing else
    grants: [task.run, task.cancel]
    reach: scope          # own (its own work), scope (everything in it) or subtree (it and every scope below)
  reviewer:
    describe: works its own tasks and says what it found
    grants: [task.edit, task.report]
    reach: own
```

The grants decide **which** requests an agent may make; the reach decides
**whose** tasks, agents and sessions it may make them about: `own` is the
agent's own work, `scope` everything in its scope, and `subtree` everything in
its scope and in every registered scope below it — by whole path components,
so `projects/factory-other` is not below `projects/factory`, and never an
ancestor or a sibling. For `subtree`, a stored scope name is resolved first,
and one that names no scope, or more than one, is refused rather than guessed;
`own` and `scope` compare the name exactly, as they always have. `task.*`,
`agent.*` and `*` are wildcards; a grant that names nothing is refused at load
rather than ignored, and so is an agent given a role the instance never defined
— the message says which agent it was. The grants are:

    task.create  task.edit  task.delete  task.run  task.cancel  task.report
    agent.start  agent.configure  agent.stop  agent.input  agent.restart  run.input
    workflow.create  workflow.edit  workflow.delete  workflow.run  workflow.cancel
    knowledge.write  dataset.edit  bench.run  policy.attest  goals.checkin
    intake.add  intake.info  intake.triage  intake.assess  intake.decide
    dashboard.edit

Reading is not among them, because reading is open to every agent: one that
cannot see the board cannot coordinate with anyone. The one thing kept out of
it is a [private scope](#private-scopes).

`worker`, `foreman` and `triager` ship written in that same vocabulary — a
worker is `[task.edit, task.report, task.attach, run.input, intake.assess,
intake.decide]` at `reach: own`, a foreman is everything at `reach: scope`, and
a triager is exactly the five `intake.*` grants, named rather than written as
`intake.*`, at `reach: scope` — and none of the three can be redefined. An
instance that could rewrite `worker` from one line would widen every agent
that never asked for a role. `task.*` does not expand to any `intake.*` grant,
and `intake.*` (or `*`) is what does — the two vocabularies are separate on
purpose, so a role written for tasks does not quietly pick up the intake gate.

Before intake had its own grants (`#172`), it reused the task ones: handing
something in was `task.create`, triaging, assessing or deciding one was
`task.edit`. An instance role that named `task.create` or `task.edit` so it
could work the intake gate keeps those task grants, but loses intake access
until it also names the matching `intake.*` grants. And `triager` is now a
name Factory itself defines: an instance or a scope that already names a role
`triager` fails to load, exactly the refusal a `worker` or `foreman`
redefinition already got.

What a grant cannot say is written out in `access.rs`, in the arm it belongs
to: handing a task to somebody else is not editing it, so a role that reaches
only its own work may change what its task says and never whose it is.

### Roles down the scope tree

The instance root's `roles:` hold in every scope. A nested scope can add roles
of its own under `scope.roles` in its own `.factory/config.yaml`, and every
scope below it inherits them:

```yaml
# .factory/config.yaml                  (instance root)
roles:
  runner:
    describe: starts the work that is already on the board, and nothing else
    grants: [task.run, task.cancel]
    reach: scope

# projects/.factory/config.yaml
scope:
  id: 3c0f…
  name: projects
  roles:
    reviewer:
      describe: works its own tasks and says what it found
      grants: [task.edit, task.report]
      reach: own

# projects/demo/.factory/config.yaml
scope:
  id: 8fc8…
  name: demo
  roles:
    reviewer:                 # replaces the inherited reviewer, here and below
      describe: reviews, and may also open follow-up tasks
      grants: [task.create, task.edit, task.report]
      reach: own
  agents:
    - name: critic
      harness: pi
      role: reviewer
```

A scope's roles are, in order: the three built in, the instance root's
`roles:`, then each scope's `scope.roles` from the top of the tree down to the
scope itself. The nearest definition wins. A scope's parent is the nearest configured
scope above it **by path**, never by name: names may contain `/` and are
matched loosely on purpose, so a scope named `projects/other` whose directory
is somewhere else is not below `projects`.

- **An override replaces the whole definition** — description, grants and
  reach. Grants are never merged: a merge could only widen, and nobody reading
  either file could tell what the result was.
- **`worker`, `foreman` and `triager` cannot be redefined at any level**, for
  the same reason they cannot be redefined at the root.
- **Roles never flow up or sideways.** A role defined in `projects/a` does not
  exist in `projects/b` or at the root. An agent given one there is refused,
  and the message lists the roles that scope does have.
- **Inheriting a definition does not inherit authority.** `reach: scope` still
  means the agent's own scope and nothing past it. A foreman in `projects`
  cannot touch a task in `projects/demo`, and a `reach: scope` role inherited
  from `projects` cannot touch a task in `projects`, in a sibling, or in a
  scope below the agent's own. Inheritance decides which roles exist where,
  never how far one reaches. `reach: subtree` is the explicit opt-in to reach
  below: it covers the agent's own scope and every scope under it, and still
  never an ancestor, a sibling, or a company-wide grant only the root scope
  holds. One narrow exception follows a link Factory
  recorded itself: a role holding `task.close` may close and reopen an
  improvement task in the root scope when every suggestion tasked into it is
  in the role's reach (see [Dismiss and done](#suggestions)) -- closing and
  reopening only, never editing, running or deleting it.

The instance root writes its roles only in its top-level `roles:`; a
`scope.roles` block in the root's config is refused at startup, because one
file with two role layers would leave a person guessing which one wins. A
`roles:` block written beside a nested scope's `scope:` block, where that file
never reads it, is refused with the file named rather than silently dropped: a
role that quietly does not exist is only noticed once an agent is refused.
A role that disappears from a chain — somebody edited a parent's file — is
refused at load for every agent declared with it, and `authorize` refuses an
agent still holding it, naming the scope.

### Private scopes

Some of a company's work is not for all of its agents: the books, a client's
case, the owner's mail. Such a scope says so itself:

```yaml
# company/finance/.factory/config.yaml
scope:
  id: 5d2e…
  name: finance
  private: true       # its own agents and the owner, and nobody else
```

It holds for that scope and every scope below it, against every agent from
outside, whatever its role: `grants: ["*"]` with `reach: subtree` on the
instance root reaches everything *except* what is private. An agent in the
private scope, or below it, reads and acts as it did before, and so does the
owner. An agent in another private scope is outside this one.

- **Acting is refused**, with a message that names the scope: on its tasks,
  runs, agents, workflows, suggestions, datasets, sign-offs and key results,
  and on a task elsewhere that would wait for one of its tasks.
- **Reading about it is refused** the same way, and an answer about many scopes
  (the task list, the journal, costs, occupancy, the knowledge search, the event
  stream) comes without its rows. `policy export` is one text, so it is refused
  until it names a scope that holds no private one.
- **The roster still lists it**: that it exists, its agents, their harness and
  whether they are up. Not what they work on, their errors or their terminals.
- **Sums stay sums.** A count over the whole instance counts the private work too.
- **Factory hands nothing out of it either**: the orchestrator never gets its
  questions, as if it stood in `daemon.orchestrator.exclude`, a channel with
  `sensitive: reduced` says nothing of it unless `notifications.sensitive` is
  set, and its pages are never knowledge hints for a task elsewhere.
- **One exception:** `agent.restart` from the instance's root scope. A harness is
  installed once for the whole host, and bringing every standing agent onto the
  new one reads nothing of what they do.

Like a role, this bounds an agent that goes through Factory. It is not a wall:
every agent runs as the same user of the same machine, so what a scope's files
say is protected by [a sandbox](#sandboxes) or by not being there. Discovery
runs at startup, so a scope becomes private with the next restart; a Factory
from before the setting ignores it without a word.

> **This is not a security boundary.** Every agent runs as the owner of the
> instance and can reach the same socket, so an agent that simply leaves the
> token out is indistinguishable from a person. Roles keep an agent that
> follows its instructions inside its job. They do not stop one that does not.

To give every scope a foreman without writing one into each:

```yaml
daemon:
  foreman:
    enabled: true        # off by default: this starts one agent per scope
    harness: pi
    name: foreman
    exclude: [root]      # the instance root is the company, not a project
```

A scope that already declares an agent with `role: foreman` keeps its own.

A role can also be given to a standing agent while it is running, from the
roster or from the CLI, without editing the config:

```sh
factory agent role demo/watcher reviewer   # until somebody says otherwise
factory agent role demo/watcher            # back to what the config says
```

The assignment is kept with the agent, not written into `config.yaml`: the file
stays something a person owns, and the roster says when an agent is wearing a
role its declaration does not give it. The session it is already in keeps
running — a role is checked when an agent asks for something, so the new one
holds from its next request. Only the owner may do this. An agent that could
hand itself a role would not be bounded by the one it has.

```sh
factory agents                       # scopes, their agents, and what each is doing
factory agent start demo watcher     # every instance it keeps
factory agent start demo claude --instance 2   # one instance (or: start 'demo/claude#2')
factory agent stop demo/watcher      # stays stopped until someone asks again
factory agent stop 'demo/claude#2'   # one instance of several (quote the #)
factory agent restart demo/watcher   # stop and start it again, on its own conversation
factory agent attach 'demo/claude#2' # into its terminal; --print to only show the command
factory agent scale demo claude 3    # keep three standing sessions up
factory agent max-sessions demo claude 6   # at most six sessions of it, runs included
factory agent rename demo watcher lookout   # its config, waiting tasks and sessions
factory agent models codex           # what that harness can be started with
factory agent harness 'demo/claude#2' codex --model gpt-6-sol   # one instance on another harness, new session
factory agent output demo/watcher
factory agent input demo/watcher --text "how is it going?" --key enter
factory agent role demo/watcher reviewer
```

The roster can add a declaration to the scope currently selected in the rail.
**New agent…** writes the declaration into that scope's own
`.factory/config.yaml`; it does not create an in-memory-only agent or choose a
scope while **All scopes** is selected. The running daemon adopts the saved
declaration immediately, and a permanent declaration whose autostart box is on
is brought up in the background. The `agent.configure` grant carries this
write only to roles with scope reach; it ships with `foreman`, not `worker`.
Locally declared agents can be deleted from the same selected-scope roster;
deleting a standing declaration also closes its session. Synthesized foremen
and undeclared adapter defaults are shown but cannot be deleted there.

The root scope is edited the same way. Its file is the instance's config too,
so `roles:`, `dashboard:`, `infrastructure:` and the other instance-wide
blocks stay as they are; a nested scope's file with a top-level `roles:` is
refused. The agent an enabled `daemon.orchestrator` names cannot be deleted or
renamed from here, because the daemon would not start again without it.

**Renaming one (`#351`).** A locally declared agent can be renamed from its
roster row -- **Rename…** is offered wherever **Delete** is -- or from the CLI:

```sh
factory agent rename projects/factory pi scratch
factory agent rename projects/factory "Codex Builder" reviewer
```

The same request is `POST /api/agents/rename` (`{scope, from, to}`); all three
reach one handler, and none of them writes the file itself. The new name is
checked as **New agent…** checks one -- trimmed, not empty, no `/`, `#` or
control character, and not the name of another agent in the scope, the
synthesized foreman included -- before anything is written. A rename also
refuses, where **New agent…** does not, the name of the scope's default: the
agent a task naming none goes to, inherited from the instance's
`default_agent` or the harness of the scope's own `agent:`. A declaration on
another harness called that would take every such task; one on that harness
may take the name, as a nameless declaration of it has it. Then the
declaration's `name:` is rewritten in the scope's own `.factory/config.yaml`
through the edit path a scale uses: that one line changes, or a declaration
named after its harness gains `name:` as its first key; every comment stays
where it was, and the file is parsed back and refused unless it then says
exactly what was asked. The live snapshot follows, with no restart. An
unchanged name writes nothing. It takes the `agent.configure` grant with scope
reach. An inherited or foreman agent is renamed where it is declared, or not
at all, and a bare `agent: <harness>` names no agent to rename.

A task names its agent, and that name resolves in the task's own scope to a
declaration first and to a bare adapter second. A task left naming the old
agent would fail to dispatch or -- where the old name is an adapter's too,
like `pi` or `codex` -- quietly run on the bare adapter without the
declaration's arguments, role or sandbox. So the scope's tasks still waiting
for it (pending, scheduled, blocked, queued for a retry, or in intake) move to
the new name, each with an `agent_renamed` line in its journal. Finished tasks,
runs, usage and the journal keep the name they had: history is not rewritten.
A new name that waiting tasks in the scope already use -- a bare adapter's --
is refused, since those tasks would be handed to this agent.

A rename never interrupts work. It is refused, saying which, while a run on
the agent is in flight, or while one of its standing instances is starting,
working, waiting on an answer, has a person at it, or is being stopped or
restarted by somebody else. Otherwise its idle
standing instances are stopped and brought up again under the new name
(`demo/scratch`, `demo/scratch#2`), each keeping its number and any role
somebody gave it; one a person stopped stays stopped, and the count and
autostart are the declaration's, which moved with it. Workflows that name the
agent -- files under the scope's `workflows/`, stored definitions and the runs
of one still going -- are not rewritten: the answer lists them, and the roster
keeps that list at the top of the scope until it is dismissed. Every rename is
announced as an `agent_renamed` event (`agent demo/pi renamed scratch` in
`factory watch`) and journaled under `factory:agents`. Renaming the scope's own
`agent:` declaration when it was named after its harness says one thing more:
tasks created there without `--agent` name that harness, so they no longer
reach it.

CLI arguments are entered one argument per line. A line such as `local model`
is one argument, not two shell words, and their order is preserved in `args:`.
Factory normalizes the separate runtime session name to Herdr's lowercase,
32-character identifier contract without changing the configured agent name.

A Factory scope is a herdr workspace: every standing agent and task run that
belongs to `demo` lands as its own tab inside a workspace labelled `demo`,
resolved by that label if it already exists (a hand-made workspace someone
named `demo` is joined on purpose, not collided with) and created the first
time a `demo` agent starts. The herdr agent name still carries `factory-` as
an outer namespace ahead of the scope, because herdr agent names are global
and Factory adopts any agent already carrying the name it is about to start —
dropping the prefix could make it adopt a person's own hand-made agent by
accident. Each standing instance also carries the command to get into its
terminal yourself — `factory agent attach demo/watcher`, which resolves the
session through the daemon, and underneath it herdr's own `herdr --session
factory agent attach factory-demo-watcher`. A shell session has no named
agent to attach to, so Factory says so instead of printing a command that
would fail.

Stopping a standing agent or ending a task run closes only its own tab, never
the scope's workspace — the workspace is shared by everything else running in
that scope. Workspaces made by earlier versions of Factory (labelled
`factory: …`, one per session) are not migrated; close them by hand.

## Sandboxes

`sandbox: openshell` (`#218`) is the one sandbox Factory enforces. Without it
every agent runs as the owner, with the owner's whole filesystem, keychain and
network. With it, a task run's harness runs inside an [OpenShell][openshell]
sandbox: Landlock and seccomp confine the filesystem and processes, every
outbound connection is checked against a declarative network policy, and
credentials reach the agent only as placeholders that the sandbox's proxy
resolves for the endpoints a provider profile allows. On macOS the workload is
a Linux VM -- Docker Desktop, or the libkrun MicroVM driver on
Hypervisor.framework.

```yaml
# projects/awesome-herdr/.factory/config.yaml
scope:
  agent:
    name: awesome-herdr-curator
    harness: claude-code
    sandbox: openshell
    openshell:
      # image: omitted -- Factory builds and keeps its own; or name one, which it never rebuilds
      providers:             # kept by the daemon from a credential source -- by reference, never by value
        - name: factory-claude
          type: claude-code-oauth
          credential: { secret: claude-oauth-token }   # an entry of the root's secrets: (see "Secrets")
        - name: factory-github
          type: github-publish
          credential: { secret: github-gh-login }
        # - name: factory-ci                            # or a source written inline (#234):
        #   type: generic                               #   it works, and the Secrets tab marks it undeclared
        #   credential: { from: env, name: CI_TOKEN }
        #   expires: 2027-01-31                         #   optional, inline only; the Inbox warns 30 days ahead
        # - factory-legacy   # a bare name: created by hand on the gateway
      upload: workdir        # the run's directory -> /sandbox/work/<its name> (default)
      download: none         # or `workdir`: copy the tree back, never .git
      fast_forward: true     # git merge --ff-only on the host checkout, before the upload and after the run
      # factory_bin: /usr/local/bin/factory   (default: the image's Linux CLI)
      # callback: http://host.openshell.internal:8787   (default: derived from the http bind)
      # gateway: openshell   (default: the CLI's active gateway)
      # cli: /opt/homebrew/bin/openshell       (default: PATH, then Homebrew, then /usr/local)
      policy:                # OpenShell's sandbox policy, verbatim
        filesystem_policy: { ... }
        network_policies: { ... }
```

`examples/openshell/awesome-herdr.config.yaml` is the whole block for the
awesome-herdr curator's weekly audit, policy included; a test loads it, so it
stays one this build accepts.

The block is refused at load, naming the scope's path, when it is present
without `sandbox: openshell` or the other way round, when it misspells a key
(a credential source's included), names no policy, gives a policy that is not
version 1, or a credential source that cannot work -- and when a
`{ secret: <name> }` names nothing the root's `secrets:` declares, or the
provider's own `expires:` disagrees with that secret's (both dates are named).
It holds no secret: a provider is a name, or a name with the place its
credential is read from, and credentials live in OpenShell's credential store.

**Declaring it is the whole setup (`#234`).** For every agent that declares
`sandbox: openshell`, the daemon keeps the prerequisites of its runs in place
in the background -- once at startup (never holding startup up), within
fifteen seconds of a declaration changing, and every five minutes -- and each
agent is `ready`, `preparing`, or `needs` one named thing, with the exact
command that supplies it, on L2 Sandboxes and the roster:

1. **Gateway.** `openshell status`; when a local gateway is not connected,
   `launchctl kickstart gui/<uid>/sh.brew.openshell` (bootstrapping the
   Homebrew plist first if the job is not loaded -- never `-k`, which would
   restart a healthy gateway and its sandboxes), at most once every two
   minutes. L1 Doctor shows the gateway and when Factory last started it.
2. **Image.** With no `image:`, Factory's own: the recipe the daemon carries
   (`examples/openshell/`, herdr/jq pins and the base digest included) and the
   installed `factory` CLI's digest name it, so a change to either is a new
   image, built in the background with `build-image.sh rootfs` into
   `<instance>/.factory/openshell-images/<key>/` and renamed into place when
   complete. Runs keep using the previous image until then. A failed rebuild
   keeps a previously smoke-tested image usable, but raises a stale-image
   warning in Doctor and Inbox with the failed build key, log and rebuild
   command; readiness does not claim that the image is current. The previous
   one is kept after; older ones are removed. The in-image CLI is
   cross-compiled from the Factory checkout the daemon was built from (or
   `FACTORY_OPENSHELL_SOURCE`), into a cargo target directory under
   `openshell-images/`, never the checkout's own `target/`. Needs `cargo` with
   `rustup`, `crane` and `bsdtar` on the host. The recipe downloads a
   digest-pinned, host-native Zig C compiler into its temporary directory
   to compile bundled SQLite for aarch64 musl; it installs no global
   toolchain. The build log is beside the
   image. A named `image:` is only checked, never built.
3. **Profiles.** The two Factory ships (`claude-code-oauth`,
   `github-publish`) are imported when a provider names them.
4. **Providers.** An entry with a `credential:` is created when missing and
   updated when its source's value changes (rotation), the value read fresh
   each pass from the source -- written inline, or the declared secret's a
   `{ secret: <name> }` names (the same source either way, so moving one into
   the catalogue changes nothing on the gateway) -- `{ from: file, path }` (`~` is the daemon's home; refused
   unless a regular file of the daemon's user that nobody else can read or
   write -- `chmod 600`), `{ from: command, run }` (`sh -c`, with Homebrew's
   and `/usr/local`'s `bin` added to launchd's bare PATH, so `gh auth token`
   works), `{ from: env, name }` (the daemon's own environment -- under
   launchd, only what the plist gives it) or `{ from: keychain, service,
   account }`. The value goes to `openshell provider create/update
   --credential <VAR>` through that one child's environment and nowhere else:
   not the config, journal, logs, task records or any command line. A bare
   name is created by hand and only checked for. Failed credential-source
   and credential-bearing provider commands report their exit status,
   never their stdout or stderr; those streams may themselves contain secrets.
5. **Smoke.** After any of that changed, a no-model run in a throwaway
   `factory-s…` sandbox from the image, the agent's own policy (plus one
   read-only `curl` rule for the probes) and its providers: each provider's
   placeholder is present; `api.anthropic.com/v1/models` for a Claude
   provider and `api.github.com/user` for a GitHub one answer through the
   proxy; `git ls-remote` of the scope's GitHub repository works. It fails
   only on what proves a problem -- a transport failure, or a 401/403 saying
   the credential is invalid, expired or revoked; any other answer reached
   the endpoint and passes with a note. The sandbox is deleted (and swept on
   the next start if a crash left it). Only then is the agent `ready`.

**Never a fallback.** A run of an agent whose image or providers the daemon
keeps starts only when that agent is `ready`; otherwise it fails with the
same reason the page shows (an agent not judged yet is waited for, up to 45
seconds). A scheduled task whose agent `needs` something raises a
`sandbox not ready` item in the Inbox as soon as that is known -- not at the
due time. A declared secret's `expires` is an Important dates entry
(`secret:<name>`, see "Secrets"), whose Inbox item names every scope, agent
and provider that uses it; an inline credential's own `expires:` still raises
`credential expiring` per provider.

**Instances never touch each other's.** Every profile and provider the
daemon writes carries this instance's suffix -- the first eight characters
of its id: `factory-claude` is `factory-claude-1a2b3c4d` on the gateway,
`claude-code-oauth` is `claude-code-oauth-1a2b3c4d` -- and nothing without
that suffix is ever created, updated or deleted. A throwaway instance on the
same host and gateway therefore cannot change the live instance's providers,
and providers and profiles a person made by hand stay as they are.

**What a run does.** At dispatch, after the run row exists and before any
session:

1. **Preflight** -- the `openshell` CLI runs, `openshell status` says the
   gateway is connected, and `openshell provider get` finds every named
   provider. Each failure fails the run with that reason. Nothing ever falls
   back to starting the harness on the host.
2. **Create** `factory-<run>` with `--from <image> --policy <file>
   --provider ... --label factory.instance=... --label factory.run=...
   --no-auto-providers --detach`. The policy file is the block's policy with
   `version: 1` and a `factory_callback` rule added -- the image's `factory`
   may reach the daemon's http port on `host.openshell.internal` -- unless the
   policy names a rule of that name itself. A policy the gateway will not
   activate fails the run with OpenShell's own reason, and the sandbox is
   deleted.
3. **Upload** the run's directory to `/sandbox/work/<name>` (git's ignore
   rules applied, as OpenShell does), its `.git` directory separately (the
   filtered upload leaves it out), and `/sandbox/.factory-run`: the guide, the
   hook settings, the prompt, the launcher, and an env file with the run's
   token. The token is never on a command line, where it would sit in the
   host's process table, and the host copy of the env file is removed once
   it is uploaded.
4. **Launch.** The herdr pane runs one short line, `bash '<state>/pane.sh'`,
   whose one command is `openshell sandbox exec --tty` of the in-sandbox
   launcher: it sources the env file and starts `claude` with the same
   arguments as on the host (guide, hook settings, declared args), with the
   prompt as its first message -- typed into a TUI through a pty, a
   multi-line prompt would submit at its first newline. The run is still
   visible in its pane, and `factory task output` still reads it.
   `openshell` runs there under the harness's own argv0 (`exec -a claude`),
   which is how herdr recognises an agent in a pane, so the herdr runtime
   holds the session as the agent it is -- named like any run, listed by
   `herdr agent list`, with herdr's inferred working/idle status, `agent prompt` for
   later input and `herdr agent attach` -- rather than as a shell. If herdr
   never sees the expected harness in the expected pane, or naming it fails,
   dispatch fails and closes only its new tab. It never falls back to shell
   submission: task text must not be executed by a host shell after a failed
   launcher. Detection and rename share one bounded deadline, including a
   hung Herdr client. Shell-harness runs remain ordinary shell panes.
   The image's managed settings switch off dynamic workflows and deny
   `AskUserQuestion` and plan mode: each stops for an answer, and nobody is
   at a sandboxed run's terminal to give one.

The native transport test, `cargo test -p factory-plugins --test openshell_herdr
-- --nocapture`, requires `FACTORY_QA_OPENSHELL_IMAGE` and
`FACTORY_QA_HERDR_BIN` (a wrapper targeting an isolated `qa-*` Herdr session).
It uses a credential-free fixture to verify detection, naming, prompt delivery
and cleanup through a real VM/PTY. It does not prove Claude's screen rules or
the credentialed curator's publishing outcome.

When the run ends -- done, failed, blocked timeout, cancelled -- `close_session`
closes the pane, and then, in the background so the run's own status is
written first, optionally downloads the working tree back into the run's
directory (never `.git`), optionally fast-forwards the host checkout to its
upstream again (`fast_forward`, below), and deletes the sandbox. Each step
is a `sandbox` entry on the run's journal. Before creation the daemon saves
an owner-only cleanup record outside the uploaded files. On start it lists
this instance's sandboxes at both current and previously used gateways;
inactive runs with records finish restoration and deletion, even if their
agent declaration was removed. An unreachable gateway retains the record
for a later restart. Active runs and other instances are left alone.

A blocked run is not terminal in Factory: its session waits for an answer
or verification repair, so its sandbox remains until it resumes or is
cancelled/times out -- the existing `blocked_timeout_seconds`/`--blocked-timeout`
reclaims it, tearing it down the same way any other ended run is.

**Preserving the conversation (`#274`).** Every teardown -- not only a
blocked reclaim -- preserves a claude-code run's conversation before its
sandbox is deleted: the sandbox is per run, so its whole `$HOME/.claude/projects/`
directory holds only this run's session, and downloading it whole needs no
awareness of Claude's own cwd-encoding rule for the project directory
nested underneath. It is kept per *task*, not per run, under
`.factory/openshell/sessions/<task>/` -- the same owner-only permissions as
a cleanup record -- with a small record naming the run it came from, the
session id (when the download holds exactly one `<dir>/<id>.jsonl`), the
sandbox working directory it was captured from, and its size. A later run's
preservation replaces the earlier one; above a 64 MiB cap the content is
dropped and only the size is kept, so the reason a later resume gives is
exact. Only `claude-code` has a conversation worth preserving -- `shell` has
no `Agent::resume_spec` and nothing is captured for it. A failed capture
never keeps the sandbox alive: it is journaled and the sandbox is deleted
regardless, the same as every other teardown step.

A sandboxed claude-code run's `--continue` (and workflow feedback's resume)
now goes through the same `resolve_continue` every other harness does, and
resumes only when a preserved conversation exists for the task, it came
from the exact run being continued, its recorded session id matches the one
`resolve_continue` resolved (from `usage_snapshots`, or the `turn_ended_session_id`
a sandboxed run's `Stop` hook relays over `FACTORY_URL`), its recorded
working directory equals the new dispatch's, and it is within the cap.
Otherwise it dispatches fresh, with the specific reason journaled as a
`continue_fallback` entry, exactly as any other fallback is. In `prepare`,
after the sandbox is created, the preserved directory is uploaded into the
new sandbox's `$HOME/.claude/projects/` before the run's own files are --
the run launches with `--resume` only once that upload actually succeeds; a
failed upload falls back to a fresh launch and leaves the preserved copy for
a later attempt to retry, journaled why. The preserved copy is deleted only
once the new run's session has actually started, so a failure after a
successful upload cannot lose the only copy. `factory task run --continue`
now also accepts a run that ended on the blocked timeout (previously
refused as not an infrastructure failure): resuming after a reclaim is the
point of preserving a blocked sandbox's conversation in the first place. A
task's preserved conversation is removed when the task is closed or
deleted, the same per-task release point its worktree uses.

`openshell sandbox stop`/`start` and reattaching the sandbox directly
(rather than reclaiming it through the blocked timeout) remain a further
lifecycle follow-up, pending whether herdr can reattach `sandbox exec --tty`.

**The three host-shaped problems**, and what this does about each:

- **The callback.** `.factory/factory.sock` does not exist inside a Linux VM.
  The run gets `FACTORY_URL` instead of `FACTORY_SOCKET` --
  `http://host.openshell.internal:<port>`, which OpenShell maps to the gateway
  host's loopback, for a daemon bound to loopback or every address; the bound
  address itself for one bound to a single other address, such as a LAN IP
  (a loopback http interface, when there are several) -- and `factory` sends
  the same request envelope, token
  included, to the http interface's `POST /api/rpc` -- the same
  `Engine::handle` the socket reaches, so roles and grants apply exactly as
  they do there. `factory task report` and the `Stop`/`StopFailure` hooks'
  `factory task turn-ended` both work over it. `--url` does the same by hand,
  with an agent's token: without one it is refused, because over HTTP only a
  login is the owner (see "The login").
  The daemon has to serve the http interface (it does by default).
- **The binaries.** The image carries its own Linux `factory` and `herdr`.
  `examples/openshell/build-image.sh` builds it: Factory's CLI cross-compiled
  to static aarch64 Linux with `rust-lld` and a temporary, digest-pinned Zig
  C cross-compiler (including the bundled SQLite dependency), herdr's and
  jq's Linux releases, Claude Code's managed settings with the allow rules an
  unattended run needs (`git push`, `gh pr create`, `gh pr merge`) and its
  outbound noise turned off (auto-update, the official plugin marketplace,
  telemetry; `#274`), a git config using `gh` for GitHub credentials, a `gh`
  config with its own telemetry off too, and a Claude Code home that has
  finished onboarding and trusts `/sandbox/work`. `docker` mode tags an image
  (`examples/openshell/Dockerfile`); `rootfs` mode needs no container engine
  -- `crane export` flattens the base and bsdtar lays the overlay on top --
  and writes a rootfs tar the MicroVM driver takes as `image:`. The daemon
  rebuilds its own when Factory's CLI or the recipe changes; a named
  `image:` is rebuilt by hand.
- **The working directory.** OpenShell has no bind mounts. The tree goes in
  by upload; work comes back through git's remote, with `fast_forward`
  keeping the host checkout level with what was published, or, for output
  that is not a repository, through `download: workdir`, which never copies
  `.git` back over a live repository. A run in a git worktree is refused --
  its `.git` is a pointer into a repository the sandbox never receives --
  with the way out in the reason: run the task with `--no-worktree`. A bench
  attempt always has a worktree, so `factory bench run` refuses such an agent
  before it starts anything. With `upload: none` neither refusal applies.

**Keeping the checkout level (`fast_forward`).** The host checkout is
fast-forwarded to its branch's upstream twice: before the upload, so a run
works on what was merged since the last one -- the sandbox itself needs no
access to the repository for that -- and after the run, for what the run
published. `git fetch`, then `git merge --ff-only`, never forced. It never
fails or holds up a dispatch: a branch without an upstream, a diverged
checkout, a local change in the way, a held git lock, or a fetch that fails
or takes longer than 60 seconds is a `not fast-forwarded: ...` entry on the
run's journal, and the run gets the checkout as it is. The `sandbox ... is
ready` entry names the commit that was uploaded, with or without
`fast_forward`. In a partial clone the new commit's files are fetched before
the merge starts, those inside the sparse checkout only: files outside it,
and those of older commits, are still not there. A checkout is not moved
while another run is being uploaded from it.

The image recipe pins its NVIDIA base by digest and verifies the official
herdr/jq release asset SHA-256 values. Downloads and redirects must use HTTPS;
both image modes target Linux arm64, matching the cross-built CLI. To change
`HERDR_VERSION` or `JQ_VERSION`, supply its independently verified
`HERDR_SHA256` or `JQ_SHA256` too. `BASE_IMAGE` may override the pinned default.

Guide staging refuses parent-directory traversal and symlinks that resolve
outside the instance's guide directory. Download restoration uses relative
directory handles and refuses host symlink traversal, multiply-linked files
and special files; it never replaces nested repositories' `.git` either.
Failed-create cleanup verifies the exact instance and run labels before
deleting a sandbox, so a name collision cannot remove another run's sandbox.
An upload whose working directory contains the instance's guide/runtime
directory is refused: use a child scope, or `upload: none`, rather than
copying daemon-owned databases and run files into a sandbox.
If restoration fails, the run's downloaded output is retained under its
instance-root OpenShell state directory, marked `recovery`, and the location
is journaled. Sandbox deletion is still attempted. Reconciliation verifies
instance/run labels, does not erase recovery payloads, and retains state when
the gateway cannot delete a sandbox.

Only the `claude-code` and `shell` harnesses are carried in this version:
each harness takes its first prompt differently, and those two are the ones
proven inside a sandbox. Any other is refused at dispatch rather than guessed
at. OpenShell requires `lifetime: task`; permanent and temporary standing
agents are refused at load, since their separate launch path is not sandboxed.

**Host setup, once.** The CLI with a gateway and a runtime, and the one
credential only a person can mint; the daemon does the rest. Steps 2-4 below
are what it does for a declaration with credential sources, and what a
person does by hand for one with a named `image:` and bare provider names:

```sh
claude setup-token                                 # a browser login, once a year
mkdir -p ~/.config/factory/secrets
(umask 077; cat > ~/.config/factory/secrets/claude-oauth-token)   # paste the token, Ctrl-D
```

and its entry in the root's `secrets:` (see "Secrets"), with `expires:` a year
on -- the date the Secrets tab counts down and the Inbox warns about.

```sh
# 1. CLI + gateway (Homebrew formula; MicroVM driver needs e2fsprogs)
curl -LsSf https://raw.githubusercontent.com/NVIDIA/OpenShell/main/install.sh | OPENSHELL_VERSION=v0.1.2 sh
brew install e2fsprogs crane
cat > /opt/homebrew/var/openshell/gateway.toml <<'TOML'
[openshell]
version = 2
[openshell.gateway]
compute_driver = "vm"            # Docker Desktop not required
[openshell.drivers.vm]
driver_dir = "/opt/homebrew/opt/openshell/libexec"
state_dir = "/opt/homebrew/var/openshell/vm-state"
allow_driver_config = true       # a rootfs tar image is staged through driver config
TOML
brew services restart openshell
openshell status                                   # Status: Connected

# 2. The image (rebuild when Factory's CLI changes)
examples/openshell/build-image.sh rootfs           # or: build-image.sh docker

# 3. Provider profiles
openshell profile import -f examples/openshell/claude-code-oauth.yaml
openshell profile import -f examples/openshell/github-publish.yaml

# 4. Providers -- credentials go into OpenShell's store, never Factory's config
claude setup-token                                 # a browser login: a human step
CLAUDE_CODE_OAUTH_TOKEN=<that token> openshell provider create --name factory-claude --type claude-code-oauth --from-existing
GITHUB_TOKEN=<fine-grained token> openshell provider create --name factory-github --type github-publish --from-existing
```

On a subscription, Claude Code's OAuth token from `claude setup-token` is the
credential (`examples/openshell/claude-code-oauth.yaml` places it as a bearer
token on `api.anthropic.com` only); NVIDIA's own `claude-code` profile is the
API-key path. `examples/openshell/github-publish.yaml` is NVIDIA's `github`
profile plus the two GraphQL mutations `gh pr create` and `gh pr merge` send
(`createPullRequest`, `mergePullRequest`): OpenShell 0.1.2 judges a GraphQL
request by the provider's own `/graphql` endpoint, and a policy rule for the
same path does not widen it, while REST and git rules in the policy do
compose with the profile. GraphQL cannot be scoped to a repository -- the
repository is an id in the request body -- so give the provider a
fine-grained token limited to the one repository (contents and pull
requests: write) rather than `gh auth token`'s broad one; the policy then
scopes pushes and REST writes to that repository on top. Warm the image once (`openshell sandbox create --from
<image> --policy <file> --detach`, then delete it) -- a first pull counts
against the run's acknowledgement timeout.

**When a connection is denied.** The policy is default-deny, so a host the
run needs and the policy omits shows up as `action=deny` in the sandbox's
log, with the binary OpenShell identified and the rule it checked:

```sh
openshell logs factory-<run> --since 30m --source sandbox | grep -i denied
openshell rule get factory-<run> --status pending   # the policy advisor's drafted rule
openshell policy get factory-<run> --full           # what is actually enforced
```

Fix it in the scope's `openshell.policy` (the next run picks it up), or, for
the run in flight, `openshell rule approve factory-<run> --chunk-id <id>`. A
`credential_endpoint_mismatch` means the policy let the request out but the
provider's profile does not bind its credential to that endpoint.

## Secrets

Factory injects no credentials. The whole of what it adds to a session is six
`FACTORY_*` variables — the scope, the socket, the callback binary, the token,
and a run's task id and attempt.

That is **not** the same as an agent having no credentials. An agent is a shell
running as the daemon's owner, so it reads whatever that user can read:
`~/.claude/.credentials.json`, `~/.config/gh/hosts.yml`, `~/.netrc`, ssh keys,
a scope's own `.env`, the system keychain. The runtime is a terminal
multiplexer, not a boundary.

**The declared catalogue (`#244`).** The secrets Factory itself depends on --
today, the credentials of OpenShell providers -- are declared once, in the
instance root's `.factory/config.yaml`. An entry says where a secret lives and
what it is for, never what it is:

```yaml
secrets:
  - name: claude-oauth-token
    kind: token            # token | api-key | certificate | ssh-key | password | other
    source: { from: file, path: ~/.config/factory/secrets/claude-oauth-token }
    expires: 2027-10-04    # a date, or never; left out is "unknown"
    renew: "claude setup-token, then (umask 077; cat > ~/.config/factory/secrets/claude-oauth-token)"
    note: the curator's subscription token   # optional
  - name: github-gh-login
    kind: token
    source: { from: command, run: "gh auth token" }
    expires: never
    renew: "gh auth login"
```

`source:` takes the kinds an inline provider credential does (`file` with `~`
and the owner-only check, `command`, `env`, `keychain`). The block is strict:
an unknown key, kind or date is refused at load by name, as is a name declared
twice; only the root's file may hold it. A provider names an entry with
`credential: { secret: <name> }`; its own `expires:` is superseded by the
entry's, and refused when the two disagree.

The L2 Environment page's **Secrets** tab lists each entry: whether a `file`
source is there and owner-only (its metadata, never its content); whether the
source resolved at the provisioner's last pass -- for a `command`, `env` or
`keychain`, that it ran or was found, never what it returned, and a page load
never runs one itself; the expiry as a date, days left and `ok` / `due soon`
(30 days) / `expired` / `never` / `unknown`; the renew line; and every
scope / agent / provider that uses it. Providers still written inline are
listed as **undeclared**, with their scope, agent and provider, so they can be
moved: add an entry whose `source:` is exactly the inline credential, then
replace the credential with `{ secret: <name> }` and move any `expires:` with
it. The provider is given the same value, so nothing on the gateway is
recreated.

**Expiry in the Inbox.** The Important dates ledger (`#236`) reads the
catalogue instead of keeping a copy: every entry is one ledger entry,
`secret:<name>`, read from the live config (so an edited date counts at once),
with the entry's renew line and every scope / agent / provider that uses it as
its dependants. Its Inbox item is the ledger's: at the 30-day lead, 7 days,
1 day and on the day -- one item per secret, however many providers name it.
A provider named from the catalogue gets no date of its own in the ledger
(no derived Claude date, no repeat of the secret's); only one OpenShell itself
reports is kept beside it.

**What is written, and what never is.** The tab's Edit, `PUT
/api/secrets/<name>` and the `secret.set` request (grant `secrets.edit`, the
root scope's, never part of a `*`) write exactly one thing: an existing
entry's `expires`, `renew` and `note`, replaced whole, into the instance
root's `.factory/config.yaml`. Only those keys of that one entry change --
every other line and comment stays as written, and the write is refused,
writing nothing, if the result would differ in anything else or if the
catalogue in the file no longer matches the one the daemon loaded. Each change
is journaled (under `factory:secrets`, shown on the tab) with who made it and
the old and new metadata. Nothing ever writes an entry's `name`, `kind` or
`source`, adds or removes an entry, or touches a scope's file. A value is
never written, read back, logged, journaled, returned by the API or shown:
the provisioner reads a source only to hand the value to the one `openshell
provider create/update` child that needs it and to learn whether it
resolves, and drops it.

Below the catalogue, the tab still reports the well-known locations: for each,
whether a file is there. No value is opened, held, logged, or returned --
`present` is the entire result of each check.

## Channels

A run can hand the owner its result -- a message and files -- through a
**channel** (`#337`): one Factory-owned send path, the same for every
harness, through the callback binary and its `FACTORY_TOKEN`. There are three
kinds: a Telegram bot writing to one chat, described here; a mail to one
address ([below](#a-mail-address-as-a-channel-463)); and Messages on this Mac,
which needs [a bridge](#imessage-through-a-bridge-463). Channels are declared
in the instance root's `.factory/config.yaml`, beside the secrets their tokens
name:

```yaml
secrets:
  - name: telegram-bot-token
    kind: token
    source: { from: keychain, service: factory-telegram-bot }
    expires: never
    renew: "BotFather /token, then store it in the keychain item"

channels:
  - name: owner-telegram
    kind: telegram                   # or email, or imessage
    token: { secret: telegram-bot-token }
    chat: { from: env, name: FACTORY_OWNER_TELEGRAM_CHAT }
    # api: https://api.telegram.org  # optional: a self-hosted Bot API server
    # note: the owner's phone         # optional, one line
```

- `token:` is always `{ secret: <name> }`, an entry of `secrets:` (#244). An
  inline token is refused at load, as is a name the catalogue does not
  declare. Its value never appears in config, a task, the journal, a log or
  an answer: the daemon reads it from its source the moment a send needs it
  and hands it to `curl` on stdin (`--config -`), never on a command line.
- `chat:` is the one recipient -- `{ secret: <name> }` or an inline source
  (`env`, `file`, `command`, `keychain`). It is fixed here: nothing a caller
  sends can name another chat, the way `notify-ingo` has one recipient.
- `api:` is the Bot API's base URL, Telegram's own when left out. It must be
  `https`, or plain `http` only to `127.0.0.1`, `localhost` or `[::1]`: the
  token travels in the URL's path. A credential, query or fragment in it is
  refused.
- Only the root's file may hold `channels:`; a nested scope's is refused at
  startup. The block is strict: an unknown key or kind is refused by name.

**Sending.** `factory notify <channel> "<text>" [--file <path>]...`:

```sh
factory notify owner-telegram "Konferenz-Radar 26.10.: 2 neue CFPs, Top 5 …" \
  --file out/ingo-conference-radar.html
```

- The text goes with `sendMessage`, as plain text. **Over 4096 characters**
  (counted the way Telegram counts, UTF-16 units) it is **split** into
  consecutive messages, cut at the last line break in each message's second
  half, else the last space, else at the limit -- nothing is truncated or
  dropped. More than ten messages' worth is refused, with the advice to send
  it as a file instead.
- Each `--file` (at most five) goes with `sendDocument`, after the text, under
  its own file name. **A file over 50 MB**, the Bot API's limit, is refused
  before anything is read or sent -- by the CLI, and again by the daemon. A
  run's files must be inside its working directory (and not under `.git` or
  `.factory`), opened without following a symlink; the CLI makes a relative
  path absolute from where it was typed, and the daemon reads the file.
- **Repeats** are skipped, as `scripts/notify-ingo` skips them: the same
  message -- channel, text and every file's content -- sent to the same
  channel within 12 hours is not sent again; the command says `skipped` and
  exits 0, so a scheduled task that keeps hitting the same problem messages
  once. A send is recorded (in the instance database's `channel_sends`,
  digest and counts only, never the text) only once everything went, so a
  send that failed halfway is not a repeat and the next attempt sends it
  again -- the error says what had already gone.
- Sending never calls `getUpdates`: a bot token has one poller, and that is
  the channel's own inbound gateway, below.

**Who may send: a standing approval.** A cron schedule never authorizes an
external effect on its own. `--deliver <channel>` on `factory task create`
(or `factory task edit --deliver <channel>`; `--no-deliver` withdraws it) is
the owner's recorded approval for *that task's* result delivery through *that
channel*, with no person in the loop:

```sh
factory task create "Konferenz-Radar" --scope conferenz-radar \
  --schedule "0 9 * * 1" --timezone Europe/Berlin --no-worktree \
  --estimate 20m --deliver owner-telegram
```

- Only the owner gives, moves or withdraws one: a `task.create` or
  `task.update` that carries `deliver` is `Needs::Owner` whatever role asks,
  workflow spawns included, so an agent cannot approve its own sends. The
  channel must be declared. It is journaled on the task -- `delivery_approved`
  at creation or edit, `delivery_withdrawn` -- with who and why.
- A run sends only through the channel its task's `deliver` names, and only
  from the run its token names (the request carries no task or run id). Any
  other channel, a task without an approval, a standing agent: refused, and
  the refusal journaled (`notify_refused`) on the run. The owner, with no
  token, may send through any declared channel; those sends are journaled
  under `factory:channels`.
- The approval covers that delivery and nothing else; every other external
  effect from the run still needs approval as before. A run whose task has one
  is told the exact command in its reporting contract.
- Every send, repeat, refused approval and failure is journaled on the run
  -- `notify_sent`, `notify_skipped`, `notify_refused`, `notify_failed` --
  with the channel, the approval it went under, the text's character and byte
  count and SHA-256, and each file's size and SHA-256. Never the text, a
  file, its name, the token or the chat. A request refused for what it
  carries (a file outside the working directory or over 50 MB, a text too
  long) is answered with the reason and sends nothing.

The daemon reads `--file` paths on the host. A run inside an OpenShell
sandbox (`FACTORY_URL`) can send text, but its paths name nothing there, so
its files are refused as outside its working directory.

### A mail address as a channel (#463)

A channel of kind `email` hands each text to one mail server, for one
address. It only sends: an `inbound:` on it is refused.

```yaml
channels:
  - name: owner-mail
    kind: email
    smtp: smtps://smtp.example.net:465       # or smtp://smtp.example.net:587, with STARTTLS
    user: { from: env, name: FACTORY_MAIL_USER }
    password: { secret: mail-password }      # always an entry of secrets:
    from: { from: env, name: FACTORY_MAIL_FROM }
    to: { from: env, name: FACTORY_OWNER_MAIL }
    # sensitive: full                        # reduced by default
```

- **The server.** `smtps://` is TLS from the first byte. On `smtp://` the
  connection must turn to TLS with STARTTLS before anything is said, or
  nothing is sent; only a server on this machine (`127.0.0.1`, `localhost`,
  `[::1]`) may do without. `user:` and `password:` go together, and both may
  be left out for a server that asks for none. Only use a server that is the
  sender's own: what it does with the mail after taking it is its own affair.
- **What is in it.** The text as plain text, and for the daily report the
  same as HTML beside it. The subject says what it is; of a text sent with
  `factory notify owner-mail "..."` it is the first line. No files, no
  buttons, and no reply comes back: a mail is answered in Factory.
- **Sent once.** A mail the server took is not sent again when the connection
  breaks afterwards. When it breaks between the last line and the server's
  answer, nobody can know; Factory counts that one as sent, and says so
  (`did not confirm it`) instead of risking a second one. Everything before
  that is a failure, and is tried again.
- The login and both addresses reach `curl` on its stdin, like a bot's token.
  They are in no command line, journal, log or error, and a mail's text is in
  none of them either.

### Taking messages in (#338)

A channel with an `inbound:` block is also how the owner reaches Factory
from Telegram: a chat with the assistant, files both ways, and the owner's
schedules managed from the phone.

```yaml
channels:
  - name: owner-telegram
    kind: telegram
    token: { secret: telegram-bot-token }
    chat: { secret: owner-telegram-chat }       # the owner's chat with the bot: its numeric id
    inbound:
      users: { secret: telegram-owner-ids }     # or [123456789]: who may write
      scope: assistant                          # a message becomes a task here...
      agent: assistant                          # ...for this agent
      # files: ~/Library/Application Support/BusinessFactory/telegram   # default .factory/channels/<name>/inbox
      # max_file_bytes: 20971520                # default 20 MB, what Telegram's Bot API lets a bot download
      # language: de                            # the gateway's own lines; en by default
```

- **One consumer per bot token.** The daemon mounts a `telegram` interface
  for each such channel; it is the token's only `getUpdates` consumer. Two
  channels taking messages in through the same token are refused at load.
  While one holds the token, any other consumer is refused with who holds it
  -- another request in this daemon, and another Factory instance on this
  host, which finds an `flock` on `/tmp/factory-telegram-<uid>/<digest>.lock`
  (named by the token's SHA-256, never the token) saying which daemon pid and
  instance holds it. When Telegram itself answers `409` -- someone else polls
  the token, or a webhook is set -- the gateway stops asking rather than
  fight it, journals why, and polls again only after a restart. Factory
  never sets or removes a webhook.
- **The allowlist** is Telegram user ids from the config or a source
  (`{ secret: }`, `env`, `file`, `command`, `keychain`; the value is the ids
  separated by commas or spaces), never from a message. Only a message from
  one of them, in the channel's own chat, is taken. Anything else -- a
  stranger, another chat, a bot, a button pressed by someone else -- is
  ignored and journaled on `factory:channels` (`inbound_ignored`, with the
  sender's and chat's ids and nothing they wrote), never answered, and its
  files are never fetched.
- **A message is a task** for `agent` in `scope`, run at once without a
  worktree, approved to answer on this channel (`deliver`), carrying the
  labels `inbound.channel`, `inbound.message` and `inbound.update`. The owner
  gets an acknowledgement within seconds, and the run's `--result` comes back
  as the answer when the run ends -- there is no fixed timeout but the run's
  own. A run that reports `blocked` has its question passed on, and a
  reply to it answers it when the channel is also the escalation channel
  (below); otherwise it is answered in Factory. The run is told in its reporting
  contract that its result is the answer. Each message is a run of its own,
  in a fresh session: the conversation carries no memory between messages
  beyond what the agent keeps itself. A waiting answer survives a restart:
  the task carries the message it answers, and `inbound.answered` once it
  went. An answer longer than ten Telegram messages goes as a file.
- **It says how long it may take** (#476): `~40m` as its first or last word.
  Without that nothing is started; the answer asks, with what finished work
  proposes (or three lengths) as buttons, and a tap or a message such as `40m`
  starts it. A question waits ten minutes, like the gateway's others.
- **Files in.** A document, photo (the largest size that fits), voice note,
  audio or video from an allowed user is downloaded into the inbox --
  `<files>/<date>/<update>-<n>-<name>`, owner-only, the name reduced to
  letters, digits, `.`, `-` and `_` -- and listed in the task's instructions
  as absolute paths, in lines that start with `#` (a shell reads them as
  comments). Over `max_file_bytes`, by what Telegram says and by what was
  written, it is refused by name and never kept. Voice notes are not
  transcribed.
- **Files out** go through `factory notify` as for any run: the task is
  approved for this channel, and a file must be inside the run's working
  directory -- the scope's directory, since there is no worktree. A file
  from the inbox has to be copied there first to be sent back.
- **Commands** are the owner's, through the same handler as the CLI's, with
  the owner's identity, so each is journaled as the owner's with "on
  Telegram" as the reason: `/jobs` lists scheduled and running tasks;
  `/run <task>` runs one now (`run_requested ... by the owner: asked on
  Telegram`); `/schedule <task> <minute> <hour> <day> <month> <weekday>
  [timezone]` asks first, with Yes/No buttons (or the words "Ja"/"Nein"), and
  only on a yes edits the task (`schedule_changed ... by the owner: confirmed
  on Telegram`). A timezone left out keeps the task's own rather than turning
  the schedule into UTC. A task is named by its id, an id prefix, its title
  or a unique part of it. `/intake <text>` hands a request to intake as a
  relayed `chat` item from provider `telegram`, keyed on the message, as the
  iMessage assistant does with `factory_intake`. `/help` lists them.
- **The assistant's proposals.** The natural-language version -- "Lass den
  Konferenz-Radar jetzt laufen", "verschieb ihn auf Freitag 8 Uhr" -- is the
  assistant's to translate: a result whose last line is `/run <task>`,
  `/schedule <task> ...` or `/jobs` is sent without that line, followed by
  the confirmation question with buttons. Nothing it proposes happens
  without the owner's yes. A question waits ten minutes, in memory only: a
  restart forgets it, and a button pressed after that says it expired.
- **What is journaled** on `factory:channels`: `inbound_started`,
  `inbound_ignored`, `inbound_refused`, `inbound_proposed`,
  `inbound_confirmed`, `inbound_declined` and `inbound_failed`, with ids and
  counts, never a message's text. Every answer and acknowledgement is an
  owner's `notify_sent` there too, with `reply_to`.
- `agent: shell` turns every allowed message into a command on this host:
  it is how the tests drive the gateway, and nothing a real instance should
  use.

`channel.poll` (one `getUpdates`, sorted, files fetched) and `channel.record`
(a line on `factory:channels`) are the two requests the gateway adds; both
are the owner's alone. `notify` gains `reply_to` and `buttons`, also the
owner's alone: a run sends its result, and an answer to a particular message
is never another answer's repeat.

### Questions to the owner, answered by a reply

```yaml
daemon:
  escalation:
    channel: owner-telegram   # must declare inbound:, or no reply could come back
```

With an escalation channel, every question an agent asks with `factory task
report --status blocked` also goes to the owner there, as well as into the
Inbox. The message names the task, its scope, the question, and which task
and attempt asked. **A Telegram reply to it answers it**, the same way the
Inbox's Answer does (`task.answer`): typed into the session while it is
open, or resumed into a new attempt once the session is gone. A question
that offers answers to pick from ([below](#answers-to-pick-from)) lists
them with their numbers and has buttons for them. The gateway confirms what
happened ("1 and 3 taken: typed into attempt 1's session") or says why not;
a reply to a question already answered, from anywhere, is told so, and so is
one under an earlier question of a run that has asked another since.

- **Sent once per question.** An agent repeating its block sends nothing
  new, a different question is sent.
- **Kept in the journal:** an `escalation_sent` entry on the run holds the
  channel, the question, its options and the message ids. A reply finds its
  question there for 14 days.
- **Chat tasks:** a question from a task that came in on the same channel
  goes into that message's thread, and the gateway's own "Waiting for you"
  notice steps aside.
- **The owner's alone:** `escalation.reply`, `escalation.choose` and
  `escalation.pick` are requests only the owner's gateway makes. A reply that
  answers nothing is an ordinary message, as before.

### Answers to pick from

A question can carry the answers it expects, and then it is answered with a
tap or a number instead of a sentence:

```sh
# one of 2 to 4
factory task report "$FACTORY_TASK_ID" --status blocked \
  --message "Merge while CodeScene is red?" --option "Merge as-is" --option "Wait"
# any of up to 12; --min and --max are optional, without --min "none of them" is an answer too
factory task report "$FACTORY_TASK_ID" --status blocked \
  --message "Which of these first?" --multi --max 2 \
  --option "Update the docs" --option "Add a test" --option "Bump the version"
```

Agents learn the flags from their reporting contract. An option is one line
of at most 120 characters, no two are the same, and none reads as a number.
A report that breaks a rule is refused with the reason, in front of the agent
that can still change it. `factory decision escalate` takes the same flags.

| Where | One answer | Several |
| --- | --- | --- |
| Inbox | one press: the first option is the button, the others (on a phone all) are in the `…` menu | tick them, Send |
| Telegram button | a button per option | each press ticks or unticks one in place, Send answers |
| Telegram reply | `2` | `1 3`, `1,3`, `1 und 3`, `all`/`alle`, `none`/`keine`/`nichts` |
| CLI | `factory task answer <id> --pick 2` | `--pick 1,3`, `--pick none` |
| Orchestrator | `factory decision answer --pick 2 --reason ...` | `--pick 1,3` |

Your own words always answer too, and on the CLI and in the Inbox's Answer
dialog they go with a pick as a note.

- **A reply is read by fixed rules, without a model.** A number that is not in
  the list, two numbers for a question with one answer, or too few or too many
  are refused with the reason and the question stays open. Anything with other
  words in it is an answer in words.
- **A pick counts for the question waiting when it arrives.** It is refused
  when that question was answered meanwhile, and when the agent has asked
  another one since the Inbox or the message was drawn.
- **The agent reads** the option's text for one answer, and for several a line
  that names them: `Picked 2 of the 3 options: 1. "Update the docs"; 3. "Bump
  the version"`, then `-- note: ...` if there was one.
- **The journal keeps** what was offered (`choice` on the `blocked` and
  `orchestrator_escalated` entries) and which were picked (`picked`, counted
  from 0, and `offered_at`, the time of the entry that lists them, on the
  `answer` entry). What somebody typed is still never recorded. The task's page
  shows both.
- **Ticks in Telegram** are remembered by the gateway, so two quick presses
  both count. Each button also carries the ticks it was drawn with, and those
  count after a daemon restart: nothing you see ticked is lost. A tick that
  could not be drawn is not counted.
- **Until the agent goes on** the run is still `blocked`, and the Inbox says
  "answered, waiting for the agent" in place of the options.

### An orchestrator decides first

```yaml
daemon:
  orchestrator:
    agent: orchestrator              # declared in the instance root's own scope:
    policy: .factory/orchestrator.md # what it may decide; handed to every decision
    max_decisions_per_task: 3        # then every further question is the owner's
    exclude: [assistant]             # scopes whose questions go straight to the owner
```

With an orchestrator, a question an agent asks with `report --status
blocked` goes to it **at once**, before the owner. The daemon makes a
**decision task** in the root scope for that agent. It is labelled
`decides.task`/`decides.run`, has no worktree, and starts immediately. Its
prompt holds:

- the question;
- the blocked task's instructions, which are its mandate;
- the run's last 40 journal entries and the end of its screen;
- its working directory, to read;
- the policy file's path.

The orchestrator then does exactly one of:

```sh
factory decision answer "<the answer>" --reason "<why, with evidence>"
factory decision answer --pick 1,3 --reason "<why, with evidence>"   # from the options the agent offered
factory decision escalate --reason "<why the owner must decide>" --option "<choice>" --option "<choice>"
```

The prompt lists the options the agent offered, and how many may be picked.

- **An answer** goes to the blocked agent through `task.answer`: typed into
  its session, or resumed into a new attempt. It is recorded as
  `orchestrator_decided`, with the text *and* the reason. A person's answer
  text is never recorded; a decision made on the owner's behalf is.
- **An escalation** is recorded as `orchestrator_escalated` and becomes the
  owner's question, in the Inbox and on the escalation channel, with the
  orchestrator's reason and its options to pick from
  ([above](#answers-to-pick-from)). Without options of its own, the agent's
  still stand.
- **A decision run that ends without deciding** (failed, timed out, done
  with neither) leaves the question with the owner (`orchestrator_silent`).
  A decision that arrives after the question was answered some other way, or
  after the agent asked another one, is dropped (`decision_stale`).

**What never reaches it:**

- a hook-reported block, which may be a permission prompt nobody read;
- an approval hold or a failed required step;
- the orchestrator's own question;
- a chat task's question, where the owner is already in the conversation;
- an excluded scope;
- a task past `max_decisions_per_task`.

**Deciding within the mandate is the policy's job.** The prompt and the
policy file tell it to escalate anything that widens what the task may do
(merging outside its stated rule, releasing, publishing, sending, spending,
deleting) and anything reasonable owners could decide differently at real
cost. As with roles, this bounds what the orchestrator does by accident.
It does not stop an agent that ignores its instructions.

`decision.resolve` takes the decision task's id (`FACTORY_TASK_ID` in its
session) and needs `task.report`, with the same reach as a report: the
orchestrator answers only the question its own task was made for.

With `notifications.manager_first` the orchestrator goes first for everything
that waits for the owner, has a limit on its time, and must say more when it
passes something on: [the manager goes first](#the-manager-goes-first).

### Messages to the owner: the outbox (#463)

Without more configuration, an agent's question reaches the owner's phone
(`daemon.escalation`) and everything else waits in the Inbox until someone
looks. With a `notifications:` block in the instance root's config, all of
it goes through one **outbox**: what the Inbox shows, what a deadline, a
server or a backup needs, and what a run is approved to tell the owner. Each
is one message with a class, and the class says where it goes and when.
**Without the block nothing changes**: no outbox, and every path above works
as it did.

```yaml
notifications:
  language: de                               # the outbox's own words; en by default
  timezone: Europe/Berlin                    # every time of day below; UTC by default
  quiet_hours: { from: "21:00", until: "08:00" }
  link_base: https://factory.example.net     # in front of every link; without it no link is written
  # sensitive: [finance]                     # default: daemon.orchestrator.exclude
  # burst: 3                                 # more than this many at once become one list
  routes:
    urgent:   { channel: owner-telegram, fallback: second-telegram, repeat: { every: 1h, max: 3 } }
    question: { channel: owner-telegram, repeat: { every: 24h, max: 3 } }
    update:   { channel: owner-telegram, send: { at: ["12:00", "18:00"] } }
  rules:
    - match: { kind: failed_exhausted, scope: shop }
      class: urgent
  daily_report: { channel: owner-mail, at: "07:30" }
```

| Class | For what | Goes by default |
|---|---|---|
| `urgent` | a CRA deadline that is near or past, a production server that is down | at once, at night too, again every hour up to three times |
| `question` | an agent's question, an approval, a budget that holds new runs (#471), a run that failed for good, a harness or sandbox that does not work, a credential about to expire, a date in its last day, a backup that failed or is overdue, a possible security report | at once, or when the quiet hours end |
| `update` | a schedule that was late or missed, an agent that went silent, a date further off, a server outside production, a proposed skill change, new intake, a step a budget reached | bundled at 12:00 and 18:00 |
| `report` | what only has to be on record, such as a run that is getting old | with the daily report |

- **Routes.** `question` is the one route that must be there. A class without
  a route of its own goes out on `question`'s channel, and whatever a route
  leaves out is the default in the table. `send:` is `now`, `daily_report`,
  `{ at: ["12:00"] }` or `{ every: 4h }`; `quiet_hours:` is `respect` or
  `ignore`; `repeat: { every: 1h, max: 0 }` switches reminders off;
  `fallback_after:` is how long a channel with a bridge has to send a message
  before the `fallback` does, 10 minutes unless said otherwise.
  `urgent` and `question` cannot wait for the daily report.
- **Rules** are the owner's exceptions: the first whose `kind`, `scope` (with
  the scopes nested below it) and `source` all match decides the class, up or
  down. A `kind` is one of the Inbox's (`blocked`, `failed_exhausted`,
  `schedule_missed`, ...) or `approval`, `deadline`, `date`, `server`,
  `skill_proposal`, `backup`, `intake`, `notify`, `bridge`, `budget`; a
  `source` is `operations`, `clock`, `dates`, `environments`, `skills`,
  `backup`, `intake`, `notify`, `bridge` or `budget`.
  A word it does not know is refused with the list.
- **One thing is one message.** The outbox looks every 15 seconds (servers,
  dates, deadlines, backups, budgets and skill changes every minute) and recognises
  what it has seen.
  What has settled before its bundle goes is not in it; settling also stops
  the reminders. A source that cannot be read settles nothing.
- **When a send fails**, the `fallback` channel is tried in the same moment;
  with none left it is tried again after 1, 5 and 15 minutes and then kept as
  `failed`, with the reason in `factory notifications list`. A changed route
  gives it a new chance.
- **Sent, delivered, read.** A channel with a bridge says later what became
  of a message, and the list shows it. One that was read is not reminded of.
  One that was not sent within `fallback_after:` is taken out of the bridge's
  queue and goes to the fallback, once; so does one that Messages could not
  deliver.
- **Answers.** The owner replies to the message, on a channel with `inbound:`
  or with a bridge. A question takes words or the numbers of its options, or
  the buttons where the channel has any. An approval takes `1` to approve and
  `2` to reject, a failed gate's rework `1` to accept it, and nothing else:
  `yes, but tomorrow` approves nothing. Fixed rules read it, no model, and
  what it does is what the same button in the Inbox does, journaled with the
  reason `replied on <channel>`. One line comes back: what was taken, that it
  is settled already, or what would fit. An approval whose message says
  something else by now is not given by a reply to the old one. What has no
  question in it, such as a failed run, cannot be answered on a channel yet,
  and the line has the link. An answered question is never reminded of, even
  while its agent has not gone on yet. A task that came in on a channel still
  asks in its own conversation.
- **What a channel may carry.** A channel has `sensitive: full` or `reduced`;
  `reduced` is the default for Telegram and for mail. Of a scope named in `sensitive:` (and
  those nested below it) a reduced channel carries only that something waits in it,
  and the link: no title, no text, no options. A reply to such a message, or to a
  list, is answered with the link; its words go to no agent.
- **Kept and not kept.** Messages are in the instance database; a settled one
  loses its words at once, and its row goes after 90 days. The journal
  (`factory task log factory:outbox`) has ids, keys, classes, channels, sizes
  and digests. A title, a text, an option, an answer or a recipient is in
  neither the journal nor the log.
- `daemon.escalation` beside the block is refused at load: `routes.question`
  says the same. `renewals_notify` keeps working, and is no longer needed:
  the outbox reports the same dates.

**From a run or a script:** `factory notify owner "<text>"` puts a text into
the outbox instead of sending it. A run needs its task's approval,
`--deliver owner`, like for any channel, and its reporting contract tells it
the command.

```sh
factory notify owner "Radar: 2 new calls for papers" --class update --key radar
```

`--class` is `update` unless said otherwise; `urgent` is the owner's alone.
A second text with the same `--key` replaces one that has not gone yet. At
most 3000 characters and no file: a file goes through a channel by its name.
The name `owner` is the outbox's while the block is there, so no channel may
have it then.

#### The manager goes first

```yaml
notifications:
  manager_first: { max_wait: 2h, batch: 15m }   # batch is 15m by default
```

The manager is the agent `daemon.orchestrator` names. With `manager_first:`
every new message is its first, and reaches the owner only when it says so or
does not decide in time. A message of class `urgent` goes to both at once.

- **How it is asked.** A question, a failed run or anything else of class
  `question` is one decision task at once. Updates and reports are collected
  and handed over together, one decision task per `batch`, and never two of
  them open at the same time. The task's label `decides.items` has the ids of
  the messages; its prompt says of each what it is, since when, in which
  scope, its facts, its link, and the commands that could help.
- **What it can do**, for each of them, once. An id may be shortened, and is
  not needed when the task holds one thing.

  ```sh
  factory decision settle <id> --reason "<what you did, or why nothing needs doing>"
  factory decision answer "<the answer>" --reason "<why>"      # a blocked run's question only
  factory decision escalate <id> --tried "<what you did or looked up>" --why money \
    --recommend "<what you would do>" --reason "<why the owner must decide>" --option "<choice>" --option "<choice>"
  ```

  `--why` is `money`, `people` (it reaches people outside), `legal`, `secret`,
  `irreversible`, `sensitive` or `preference` (reasonable owners would choose
  differently). Without `--tried`, `--why` and `--recommend` an escalation is
  refused, and the refusal says what is missing. The owner's message shows all
  of it, and never stands in a list with others. Something to approve takes no
  `--option`: the owner approves and rejects it with 1 and 2.
- **What it settles** never reaches a channel, even while its source goes on
  reporting it: no message, no reminder. The owner reads the reason in the
  daily report. It stays in the Inbox as long as it is true. What waits for a
  word, a question or an approval, cannot be settled; it is answered or
  escalated.
- **After `max_wait`** the owner gets it, with one line that the manager did
  not decide: a question now, an update with its next bundle. The same happens at once when the decision task ends without a
  word about it. What the manager decides later is recorded and dropped.
  Without an orchestrator, or with it switched off, what waited for it goes
  to the owner on the next look.
- **Never the manager's:** a scope under `orchestrator.exclude`, here with the
  scopes nested below it; what somebody sent with `factory notify owner`; a
  chat's question; benchmarks; its own decision tasks (that one of them takes
  long is no news for the owner either), and every question its own agent asks
  in any task. Not a word of an excluded scope gets into a decision task,
  which is stored and read by its model.
- **Nothing is asked twice.** An agent that puts its question in other words
  while nobody has answered gets it to the owner, and not to the manager
  again. A new attempt that asks the same as the one before goes on under the
  same message, within 7 days: a reply to it answers the attempt that waits
  now. A run that fails while its question is open is still that question.

Every decision is a `decision` entry in the decision task's journal:
`{ "decision": "answer" | "settle" | "escalate", "reason": "...", "items":
[{ "id", "key", "kind", "scope", "task_id" }] }`, with `"stale": true` when it
came too late. An item has `also_of` when its text holds words of other scopes
too: the daily report counts it under one of those that is sensitive.

#### Answering any message

```sh
factory notifications answer <id> "<what you decide>"       # or --pick 1,3
factory notifications answer <id> "<what you decide>" --always
```

A run's question is answered as `factory task answer` does. Anything else
becomes one task for the orchestrator, "the owner has decided: carry it out";
the message is answered, and nothing more is sent about it. It needs an
orchestrator and a scope that is not kept from it. An approval is not
answered this way: `factory run approve`, `reject` and `rework` are. Nor is
what `factory notify owner` sent, that a bridge is silent, and that a budget is
used up: only a person starts the one and releases the other.

**On the phone** it is the same. The message says so, "Reply to this message
with what is to be done, and the manager carries it out", and the line that
comes back says what was done:

    > 2
    ✓ Nightly import: 2 taken; the manager carries it out.

- A **reply to the message**, on iMessage and on Telegram, is the owner's
  decision: a number picks one of its options, words are words. It does not
  matter whether the manager is still at it or has settled it.
- A **number** counts for the options that this very message showed. When the
  manager offers others afterwards, the line says so, and nothing is done.
- A number **without a reply** needs the same care as an approval (see
  [iMessage](#imessage-through-a-bridge-463)): a task that runs may not be
  undone. Words without a reply are never a decision.
- On Telegram the options are **buttons** too, with ticks and Send where
  several may be picked. Send is in the block's `language:`, like the text
  that says to press it.
- Where nobody would carry it out, the message promises nothing, and a reply
  gets the link to where it can be done. So does a reply to a list, for it
  could mean anything in it.

**Standing rules.** With `--always` (also on `factory task answer`, and as a
checkbox in the Inbox's answer dialog) the answer is also written into the
orchestrator's policy file, for cases like it. Rules stand between
`<!-- factory:standing-rules -->` and `<!-- /factory:standing-rules -->`, with
an id, the date, the scope, what was asked and what was answered. Factory
writes only between the two lines. The same question in the same scope
replaces its earlier rule. A scope that is excluded or under `sensitive:`
makes no rule, and then the answer is refused with it, because a model reads
the file.

```sh
factory rule list
factory rule withdraw <id>
```

Over HTTP: `POST /api/owner-messages/{id}/answer` (`{"text": "...",
"picked": [0], "always": true}`), `GET /api/rules` and `DELETE
/api/rules/{id}`. All of it is the owner's alone.

#### Changing the routes

A change takes effect with the next send, without a restart:

```sh
factory notifications                       # the routes, with every default filled in
factory notifications set --file new.yaml   # replaces the block; --off removes it
factory notifications list [--all]          # what waits, what was sent, what failed
factory notifications preview               # the next bundles and the daily report, as they would read
factory notifications test --class urgent   # a marked test, now
```

`set` checks the whole instance first and writes only this block; the rest of
the file stays as it is. Over HTTP: `GET` and `PUT /api/notifications` (`{"notifications":
{...}}`, or `null` to remove it), `GET /api/owner-messages?show=&class=&limit=`
(`show` is `open`, `settled` or `all`; without it `?open=true` still answers
as `factory notifications list` does), `GET /api/owner-messages/{id}` with
every send of it, `GET /api/notifications/preview`, and `POST
/api/notifications/test` (`{"class": "urgent"}`, and `"channel"` for another
than the class's). A test on a channel with a bridge is answered with a
`delivery`, and `GET /api/notifications/test/{delivery}` says what became of
it. All of it is the owner's alone.

A `GET` of the block has its `version`. A `PUT` that names it as `"replaces"`
is refused when the block is another by then: changed by somebody else, or in
the file since the daemon started. Without `replaces` the last one wins, as
with `factory notifications set`.

#### The daily report

With `daily_report:` in the block the owner gets one
message a day, at `at:` in the block's timezone, also after a quiet day: a
missing one then means that something is wrong. It is made from Factory's own
records, without a model and without asking anybody outside, in `language:`:

1. what needs the owner, with the recommendation where there is one, and in
   one line how much is still with the manager;
2. what the orchestrator decided or settled, and why;
3. what failed, and whether a later run of the same task succeeded;
4. what was finished, by scope, and the pull requests the runs named.
   Factory does not know whether one is merged, and says that;
5. policy controls and goals whose state changed since the last report, and
   the deadlines of the next 14 days;
6. what the runs since the last report cost, and the month against its limits.

Each section is short and counts the rest; every entry has its link.

Where [the manager goes first](#the-manager-goes-first), what it settled is
in 2. with its reason, once. What it escalated is in 1. until it is dealt
with, whatever its class. What the owner answered is no need of theirs any
more; the task that carries it out is under what was finished, or what
failed. A failed run that either of them dealt with is still in 3., which
says so instead of "not fixed". A decision that came too late is in none of
them. The manager's own decision tasks are not in 3. and 4.: when some of
them failed, a line in 2. says how many.

The `report` messages are at the end, and a text from `factory notify` is settled
with that; one of the Inbox stays there until its cause is gone, and is not
in the next report again. One that a section above tells of already, such as
a failed run, is not repeated there.

- **Once a day.** When the daemon was down at the time, the report goes as
  soon as it is up, or when the quiet hours end; after several days there is
  one that reaches back to the last, at most a week. At its own time it goes
  whatever the quiet hours say.
- **When it does not go** it is tried again after 1, 5 and 15 minutes, each
  time written anew, then given up until the next morning. The next one says
  that the last did not arrive and covers its time too. One that was under
  way when the daemon went down is not sent again; the next says that nobody
  knows whether it arrived.
- **Nothing waits for it.** It goes after whatever else was due, and beside
  what comes then: a mail server that does not answer holds up the report for
  some minutes, and no other message. Any other message that goes by mail does
  hold up what comes after it for that long, four and a half minutes at most;
  of what is due at once the urgent ones go first, and chats before mails.
- **Through a bridge** (`kind: imessage`) it counts as sent when the bridge
  says that it went, and its `report` messages are settled when it arrived.
  One that the bridge could not send is tried again like any other. One that
  no bridge took until the next is due is taken back, and that next one says
  so; if a bridge had it in its hands before it fell silent, it says that
  nobody knows.
- **On a chat it is shorter.** There it has at most 8000 characters, which is
  all a bridge takes at once and two messages on Telegram. On a day with more
  than that every section shows fewer entries and counts the rest; what still
  does not fit is left out, from the end, with a line in its place. What needs
  the owner stays, and so do the `report` messages; those beyond 3000
  characters wait for the next report. A mail has all of it.
- **Of a sensitive scope** every section has how many and the link on a
  reduced channel, no title and no amount; its cost is in no total either.
- The first one comes at the next `at:` after the block got its
  `daily_report:`. On a mail channel it is plain text and HTML without images
  or anything loaded from elsewhere; on a chat it is the text.
- Without `daily_report:` the `report` messages are kept and listed, and go
  nowhere.

#### The Notifications page

**Dashboard > Notifications** shows the same and changes it, without the file.
It is about the whole instance, whatever the rail has selected:

- **Messages**: every message, by when it was first reported and the newest
  first, with its state in words ("with the manager until 12:40", "goes at
  18:00", "tried twice, next try 12:05: ..."). "Not sent" is only what reached
  nobody: one that had arrived before the outbox was switched off, or whose
  reminder failed, is still "Sent" or "Read", and says what came after it.
  The filter shows one class, or only what is open or settled. A click opens
  what happened to it, step by step, with a link to what it is about. A settled
  message has lost its words, so the page says what it was about from its kind.
  Questions are answered in the Inbox. Above the list stand the few numbers
  that tell whether it works (see below).
- **Next**: the bundles that wait, as they would read, and when they go. Below
  them the next daily report as it would read now: its time, and on a mail
  channel its subject and the mail as it looks, beside its plain text. The
  mail is in a frame that may run nothing and open nothing, so its links work
  in the mail alone. On a chat it is the text. When the last report did not
  arrive, that stands above it.
- **Settings**: the block as a form. What the block does not say is shown as
  the default and is not written. Nothing is sent before **Save**, and a
  refusal stands at the setting it is about, with everything you typed still
  there. When somebody else changes the block while you type, the page says
  what, and asks whose goes on; it never overwrites it. Channels are picked
  from those the config file declares, each with what it can do and whether its
  bridge is there. Each class and channel, and the daily report, has **Send a
  test**, which says what came of it. Without a block the page offers one with
  the defaults on a channel you pick.
- **Standing rules**: the rules made from answers, where their file is, and a
  button to withdraw each. They are made from an answer, not here.

#### Whether it works

On **Improvement > Metrics** of the company's own scope, while the block is
there, and with `factory metrics --ids`:

| Metric | What it says |
|---|---|
| `owner_messages_per_day.<class>` | messages of this class that reached a channel, per day, with the daily report or on their own; for `question` this is how often the owner was asked. A reminder is no second one, and the daily report itself is none |
| `owner_manager_share` | of the messages the manager had first, the share it settled or answered |
| `owner_questions_twice` | questions that came again as another message within seven days, in the same words about the same thing |
| `owner_answer_time_p50` | the median time from the first send to the owner's answer, in seconds, nights included |
| `owner_delivery_gaps` | sends that did not go as their route says: the fallback stood in, every try failed, or a bridge took longer than `fallback_after:`. And days without the daily report: every try failed, or Factory was down the whole day |

They are worked out from the outbox's own rows, as counts and times: no
title, text, recipient or answer leaves it. They cover 28 days, or `--window`.
The rows are kept for 90 days and begin when the block was switched on, so a
window that reaches further back has no value and says why, never a 0. A daily
report that nobody confirmed is no gap, as with any other message, and
switching the report off forgets which ones did not go. What they cannot tell:
whether an arrived message was seen (on Telegram nobody knows), whether a
question was worth asking, and what the owner asked in other words.

### iMessage, through a bridge (#463)

macOS lets only a program of the owner's own session use Messages, and only
one with Full Disk Access read its database. The daemon, started by launchd,
is neither. So a message on such a channel waits in a queue, and a small
program in a terminal of that session, the **bridge**, fetches it, sends it,
and brings back what became of it and what the owner answered:

```yaml
channels:
  - name: owner-imessage
    kind: imessage
    to: { secret: owner-address }     # the phone number or address of the one recipient; or an inline source
    # sensitive: full                 # the default here: Messages encrypts from end to end
```

```sh
factory bridge imessage --channel owner-imessage
```

- **Once, by hand.** Give the terminal Full Disk Access (System Settings,
  Privacy & Security), and say yes when macOS asks whether it may control
  Messages. Then the bridge runs until it is stopped. It asks the daemon every
  two seconds, over the same socket as every command, and waits for one that
  is away. Each channel has one bridge; a second one is refused, and waits.
- **What it carries** is text, at most 8000 characters a message: no files, no
  buttons. `factory notify owner-imessage "<text>"` says `queued` and is
  journaled as `notify_queued`. What nobody fetched for a day is given up.
- **What the owner writes back** counts when it is a reply to one of the
  messages (press and hold, then Reply), or on its own a number, several, or
  `all` and `none`, while a question that offers them is open there. With
  several open, one line asks which, by letter, and `B 1 3` answers it.
  An approval, a rework, or a decision the manager is to carry out takes a
  number on its own only when the message right before it was Factory's and
  asked about that one thing; in every other case, such as when an assistant
  wrote in between, Factory asks back by letter, and a letter counts only right
  after Factory's own words.
  Everything else in that conversation is left alone, and so are groups, other
  people and tapbacks. `1 3`, `1 und 3`, `alle` and `keine` are read as in the
  [answers to pick from](#answers-to-pick-from).
- **What is over by then is not sent.** What the manager settled, the owner
  answered elsewhere, or its source no longer reports is taken out of the
  queue.
- **Nothing is sent twice.** The daemon hands a message to the bridge for two
  minutes at a time. If the bridge ends before it has said that the message
  went, the next one looks for it in the database before it sends it again,
  and does not send it while it cannot look.
- **When it does not work** there is an urgent message to the owner (`bridge:<channel>`),
  on the fallback: no bridge for 5 minutes while something waits, or for 15
  minutes at all; the database cannot be read; or Messages takes nothing. Only
  a channel that a route or the daily report names needs its bridge.
- **What it shows** on its console is ids and states, never a word of a
  message or the recipient. The queue drops a text once it was sent or given
  up, and its rows after 30 days.

| Option | For what |
|---|---|
| `--send-command <command>` | sends with this instead of Messages: it gets the recipient as the first line of its input and the text after it, and exits 0 when it went |
| `--messages-db <file>` | the database; `~/Library/Messages/chat.db` unless said otherwise |
| `--taken-file <file>` | what the bridge keeps; `~/.local/state/factory/bridge-<channel>.json` unless said otherwise |

Without `--send-command` the bridge runs `osascript` with the recipient and
the text as arguments, so while a message is being sent the other programs of
this Mac can see them in the process list.

**For whoever else answers in that conversation,** such as an assistant, the
file says which of the owner's messages Factory took:

```json
{
  "version": 1,
  "channel": "owner-imessage",
  "bridge": "5f0c...",
  "looked_until": 48211,
  "looked_at": "2026-11-02T09:00:04Z",
  "taken": [{ "rowid": 48209, "guid": "6E1A...", "at": "2026-11-02T09:00:02Z" }]
}
```

`rowid` and `guid` are the ones of the table `message`. Every message of the
owner's up to `looked_until` has been looked at: one that is not in `taken` is
not Factory's. While the bridge runs, `looked_at` is at most a minute old. An
older one means that nobody decides, and a reader should not wait for it. The
file holds the last 500, no text and no address, is replaced as a whole, and
only its owner may read it. `unnamed`, when it is there, is the bridge's own.

The bridge speaks three requests, all of them the owner's alone: `channel.claim`
(it is there, and what is next), `channel.report` (what became of a message)
and `channel.reply` (what the owner wrote).

## Dependencies

The L2 Environment page's **Dependencies** tab keeps two different facts
together without confusing them: components shipped in a scope's product, and
services its agents are expected to reach. It always shows one scope at a
time. The SBOM segment shows the newest document per lifecycle state and every
finding a scan reported; the Services segment shows declarations from that
scope's own config, including whether a credential location matches a row the
Secrets inventory knows is present.

A scope opts in with a strict `dependencies:` block (unknown fields are
refused). An `agents:` filter may name only an agent that same scope declares:

```yaml
scope:
  name: assistant
  dependencies:
    scan_workflow: dependency-scan
    max_age: 30d
    services:
      - name: bank-main
        transport: network          # network | socket | file
        endpoints: [fints.example-bank.de:443]
        effects: read               # read | write
        data: [financial, personal]
        credential: keychain:fints-bank-main  # a location, never a value
        agents: [assistant-finance]  # absent means every declared agent
      - name: bank-exports
        transport: file
        path: ~/Documents/Bank/Exports
        direction: in               # in | out | both
```

A `network` service with a loopback endpoint can also be a scope's
reported metrics source (`#333`) — see "A scope's own reported metrics"
under Goals; the L5 Metrics tab links such a source back to its row here.

Scanning is an ordinary workflow, not an adapter. A scan task produces two
CycloneDX JSON documents (version 1.6 or newer) and sends their bytes through
its authenticated callback:

```sh
factory task attach --kind sbom sbom.cdx.json
factory task attach --kind vulnerabilities vulnerabilities.cdx.json
```

The daemon never follows the task's path. It validates the bytes and stores an
immutable raw copy plus run/attempt/time metadata under
`<root>/.factory/dependencies/<scope>/<run-id>/`; another attachment always
creates another file. The SBOM must declare `metadata.lifecycles` (`pre-build`
for declared, `build` for built, `operations` for running) and must not contain
a `vulnerabilities` field. Vulnerability documents carry `vulnerabilities[]`
whose `affects[].ref` values point into the SBOM by `bom-ref`. See
`examples/dependency-scan.sh` for a declared-state Syft/Grype example; tests
use checked-in CycloneDX fixtures and require neither tool.

For opt-in source call analysis, run `examples/dependency-scan.sh --reachability`.
It adds OSV-Scanner v2's native JSON output to the existing vulnerability
attachment via `examples/dependency-reachability.mjs`, matching advisory
ids/aliases and exact package ecosystem/name/version from the SBOM's PURL.
`factory:reachability`, `factory:reachability-detail` and
`factory:reachability-evidence` are JSON objects keyed by exact `affects[].ref`.
Unsupported packages, missing analysis and ambiguous negative evidence remain
`unknown`; a reported call is `reachable`, and exclusively explicit uncalled
evidence is `unreachable`. These are scanner claims, not exploitability or VEX
verdicts. The helper preserves authored `analysis`, severity and exploit flags.
OSV exit 1 means findings and is accepted; scanner failures attach no evidence.

The finding's reported reachability and analysis detail are shown unchanged in
the CLI, HTTP projection and shared Dependencies/Doctor card. A scalar
`factory:reachability` property is a vulnerability-wide claim; a per-ref object
is component-specific. `analysis.detail` is preserved as prose and never
classified. Duplicate conflicting properties remain explicit conflicting
claims. The original evidence document/run/time is retained even if a later
scan resolves the finding. No claim changes status, policy counts, reporting
deadlines or authored VEX; absent evidence stays unknown.

[OSV call analysis](https://google.github.io/osv-scanner/usage/scan-source/)
requires language tools. Rust support is experimental, compiles the project,
and executes its build scripts: use it only for trusted source in a suitable
sandbox. Unsupported code, including dynamic linkage and some macro-generated
paths, cannot establish a safe verdict. The independent `source-reachability`
node in Factory's workflow scans declared checkout dependencies; its evidence
does not describe installed binaries or the separate built/running documents.

`factory dependencies <scope>` and `GET /api/dependencies?scope=` read the
same projection. A finding is `open` when the newest scan still reports it,
`assessed` when that scan carries CycloneDX `analysis`, `resolved` when a newer
scan of the same lifecycle no longer reports it, and `stale` when the newest
scan is older than the scope's `max_age`. These are derived statuses: there is
no write API for them. `factory:` properties on a vulnerability carry KEV,
EUVD and EPSS signals.

For the `factory` scope only, L2 omits the running document and its findings:
that evidence describes this installed instance and appears in L1 Doctor.
The socket/CLI projection still carries every lifecycle so
`factory dependencies factory` remains the detailed read side.

VEX judgments are authored content at
`<root>/.factory/vex/<scope>/*.cdx.json`, separate from every SBOM. `factory
dependencies vex <scope>` validates them and prints one merged CycloneDX VEX
document for a scan workflow to consume. Factory never edits those files.

Factory's own v2 workflow is checked in as
`workflows/factory-dependency-scan.yaml`. Its `built` node runs
`cargo auditable build --workspace --release`, scans the two release binaries,
and attaches a `build` SBOM plus a separate vulnerability document. Its
`running` node scans exactly `~/.local/bin/factory` and
`~/.local/bin/factory-daemon` (or `FACTORY_INSTALL_DIR`) from their embedded
audit data and attaches the equivalent `operations` documents. Both nodes use
`examples/factory-dependency-scan.sh`; Syft, Grype, jq and cargo-auditable are
workflow tools, not daemon dependencies.

Those Factory SBOMs identify the product by the workspace version and a
`factory:git-sha` property on `metadata.component`. Both binaries expose the
same identity in `--version`, embedded at build time, so the installed scan
does not infer a commit from the current checkout. `factory dependencies
factory` prints that version and commit beside built and running document
rows.

The L1 **Doctor** tab reads `GET /api/doctor`, a read-only projection of the
newest Factory `build` and `operations` documents. The daemon derives
`current` when both identities match, `behind` when both exist and differ, and
`missing` when either document or identity is absent. Doctor shows scan age
and findings from the running state only. The daemon never scans itself, and
Doctor does not yet diagnose daemon health, the store, socket, plugins,
harnesses or repository hygiene; that broader work belongs to #157.

Policy catalogues may read the same evidence:

```yaml
- check: dependencies
  sbom_max_age: 30d
  built_sbom: true
  max_open: { critical: 0, high: 0 }
  exploited_open: 0
```

The scan workflow supplies the build and installed-binary evidence used by
`built_sbom` and Doctor, plus optional declared-source reachability evidence.
For `sandbox: openshell` runs, Dependencies shows observed network endpoints
beside declared services, with allow/deny/block decisions, event time, process,
policy and run/task/agent provenance. L2 reads the supervisor/proxy's native
OCSF security log only after verifying the sandbox's instance and run labels.
It also preserves a private, immutable receipt before deleting the sandbox,
under the instance root's `.factory/logs/service-evidence/`. Receipts survive
daemon restart and are included in backups when `include_logs` is enabled.
The same evidence is returned by `factory dependencies <scope>` and
`GET /api/dependencies?scope=<scope>`; reads do not change sandbox settings.

Coverage is explicitly partial: at most the latest 1,000 log records per
sandbox, eight live sandboxes, 50 captures and 2,000 access records per report.
Bounds and failed collections are visible. URL paths, queries, fragments,
userinfo, request bodies, credentials and raw error output are not retained.
Missing evidence is **unknown**, not unused or compliant. An endpoint match
does not prove access to a declared URL path or successful application traffic.
OpenShell's Landlock configuration records and endpointless socket-relay
records are not actual file/socket access evidence; those transports remain
unknown pending a suitable enforcement source (#157). Observations do not
change VEX, finding status, reportability, policy verdicts or the CRA clock.

The CRA Article 14 reporting clock's 24-hour and 72-hour deadlines
(`#157`, phase 1) read this same evidence -- see "Policies" below.

`Engine::exploited_findings` (daemon `dependencies.rs`) is that clock's L2
read: one `ExploitedFinding` per (scope, vulnerability id) sighted against a
`built` or `running` SBOM that carries `factory:kev` or `factory:euvd` and
whose `analysis.state` is not `not_affected`, `false_positive`, `resolved`,
or `resolved_with_pedigree` -- a `declared` SBOM never counts. Once sighted,
CRA counts from that first sighting's own document time regardless of what a
later scan shows: the item survives a scan that drops or resolves it
(`reported_now: false`), and is excluded only when the *newest* built or
running document that still mentions the vulnerability reports it
`not_affected` or `false_positive`.

## Agent observation

The L2 Environment page's **Agent observation** tab (#468) lists every agent
session on this host, in two lists:

- **Live**: the sessions of agents Factory knows. One row each, with its scope,
  agent and run, its state and since when, its model, tokens, cost and quota,
  and whether it runs in a sandbox.
- **Unassigned**: everybody else's, with the folder each works in and what it
  has cost. A session somebody started by hand in a herdr pane is one.

`factory observe [--scope S]` prints the same, and `GET
/api/observe?scope=&wait=` answers it. With `wait=true`, as the CLI asks, the
answer waits until every session has said what it used. Every agent may read it.
Nothing that was said in a session is read for it, shown or kept.

**Whose a session is.** Factory writes it on every session it starts, as
labels of the herdr pane (source `factory`): `owner_system=factory`,
`owner_scope`, `owner_agent`, and `owner_run` while a run is going. They are
for other programs, such as Irrlicht. Any program on this host can write such
a label, so Factory takes its own record first. A label alone puts a session
in Live only when it names an agent that is declared, and the row then says
"by its label only". Nothing is allowed or billed on a label.

**Who says what.** The observer (`daemon.session_observer`) says which
sessions there are and what they do, and its usage plugin what they used. Where
a pane carries Irrlicht's labels, they come first: `irr_state`, `irr_reason`,
`irr_since`, `irr_cost_usd`, `irr_tokens`, `irr_quota` and `irr_quota_reset`.
Each is taken only in the form it has to have, so a sentence in one is dropped.
Every row names who said each figure. One that nobody knows is a dash with the
reason, a sum with an unknown part is "at least" that much, and what is missing
altogether stands under the lists: no labels, no usage plugin, no observer.

**What it costs to have it open.** One connection to herdr's events serves the
whole instance, the push of agent states to Factory's own runs included; a look
every half minute catches what no event told. A change is published as the
event `sessions_observed` only while somebody looks, at most once a second, and
nothing of it is stored. Sessions are asked what they used only for an open
page or the CLI, at most once a minute each.

**What it does not see.** The `herdr` observer knows herdr's panes. An agent in
any other terminal is not listed, and the page says so. Since when a state
lasts is kept in memory: after a daemon restart, or when nobody could look for
90 seconds, it says "at least".

### Access

The third tab, **Access** (#469), puts side by side for every declared agent
what is **enforced**, and by whom, and what actually **happened**. Only the two
together say whether an agent may do more than it needs. `factory observe
--access [--scope S]` prints it and `GET /api/observe/access?scope=` answers it.
Every agent may read it.

| | happened | did not happen | nobody saw |
|---|---|---|---|
| **allowed, limited** | in order | more allowed than needed | unknown |
| **forbidden, enforced** | attempt refused: look at it | quiet | unknown: the limit holds |
| **nothing enforced** | gap | open risk | blind |

There is a row per agent and area, and one more where part of an area is allowed
and the rest is not. A limit nobody can tell Factory about is "unknown" in every
column.

- **Network.** In an OpenShell sandbox the sandbox enforces its policy, and its
  log says what was reached and what was refused, as counts of entries and of
  different hosts. Such a log is never complete, so what is not in it is unknown
  and never "not used". Outside a sandbox the limit is "nobody".
- **Files, databases, secrets.** What the sandbox enforces, or nobody. For files
  outside a sandbox it is the mode of the agent's own program, as far as its
  arguments name one: `--permission-mode` of Claude Code, `--sandbox` and
  `--ask-for-approval` of Codex. A program started without one goes by its own
  settings, which Factory does not read, and the row says that.
- **Tools.** The mode of the agent's own program, the same way. Inside a sandbox
  too, since a sandbox limits no tool.
- **Factory grants.** Factory's role check sees every request that carries an
  agent's token, so here "not used" can be said. It counts each answer per agent
  and grant, allowed and refused, as one counter a day on the instance's
  database, and keeps 30 days. Reads need no grant and are not counted, and
  neither is the owner. A grant nobody used is called so only when the agent has
  held it for the whole 30 days, as far as Factory has seen. It looks at start
  and once an hour, so the first suggestions come 30 days after the release that
  has this. After more than a day without a look, because the daemon was off or
  ran in an older version, the counts start over. A role is a guard rail and no wall: a request without a token counts
  as the owner's, whoever sent it.

What agents did with files, databases, secrets and tools nobody tells Factory
yet, so it stays unknown. The page names no host, file, database or secret, only
how many. A **suggestion** is a text with its evidence: which grants were not
used, who else with that role used them, and where the role is written. Factory
changes no right itself.

## Knowledge

`<root>/.factory/knowledge/` is a vault Factory keeps — one Obsidian-compatible
directory of Markdown pages and any other document, holding authored content
nothing in Factory regenerates (see the `.factory/` rule above). The L5
**Knowledge** tab draws it as a graph. The old `<root>/knowledge/wiki/` (v1's
fixed path) comes in only through an explicit import; nothing moves on its
own, and there is no fallback read of it.

`factory knowledge` and `GET /api/knowledge` rebuild the index from the files
on every call: no link table to keep in step, and an index request never
writes anything. Every `.md` file is a page and a graph node — frontmatter is
optional, and a page's title falls back to its file name when there is none
or it names no `title`. Every other regular file is a document, stat-ed and
never opened. A page carries tags from frontmatter `tags:`/`keywords:` and
inline `#tag` (Obsidian's rules: not purely numeric, not in code or a
heading, not glued to a URL), and can reference a document through
`![[f.ext]]`, `[[f.ext]]` or `[text](rel/f.ext)`; `[text](page.md)` is a page
edge too. A link resolves page-relative, then root-relative, then by a
unique file name in its own namespace (pages or documents); more than one
match is reported rather than guessed at, and an unresolved or ambiguous
target is a gap, not an error. `present: false` names `legacy` when the old
wiki still exists, and the empty state shows the exact import command.

**The index reads; it does not write.** No page's text and no document's
bytes ever reach the browser or the CLI — only titles, tags, links, and file
metadata. A `sources[]` entry under `data/secrets/` is reported as a finding
and nothing under it is ever opened or even stat-ed; that call is decided
from the string alone, before any filesystem access.

**Every page and document belongs to a scope**, worked out on every read like
the rest of the index; the vault stays one directory. The first rule that
matches wins:

1. a page's frontmatter `scope:`, a scope's name or path;
2. the folder: the deepest registered scope whose path below the root holds the
   file's folder, by whole path components (`projects/shop/returns.md` belongs
   to the scope at `projects/shop`, `projects/shop-old/x.md` does not);
3. a document only: the one scope all the pages that reference it belong to;
4. the scope on the instance root. If the root is not a scope, the file has no
   owner and shows only under "All scopes".

A `scope:` that names no scope, or more than one, is an `unknown_scope`
finding, and the page goes on to rule 2. `pages[]` and `documents[]` carry the
owner's name as `scope`, left out when there is none.

**What a scope shows.** `factory knowledge --scope <scope> [--own]`,
`GET /api/knowledge?scope=&own=` and the tab, which follows the scope rail,
answer with what the scope and its sub-scopes own, or with `own` (the tab's
*Include sub-scopes* switched off) only what it owns itself. Without a scope
it is everything. Links, gaps and ambiguities are resolved over the whole
vault first and narrowed afterwards, so narrowing never makes a gap or an
orphan. `outside: [{id, title, scope}]` names the pages, and documents, in
other scopes that something in view links to or that link to it. An unknown
scope is refused as `bad_request`.

**Writing only ever adds a file.** `factory knowledge import <dir>
[--scope <scope>] [--into <subdir>] [--overwrite]` copies a directory tree
into the vault, preserving relative paths; `factory knowledge add <file>...
[--scope <scope>] [--into] [--overwrite]` adds one or more files, defaulting a
`.md` file to the vault root and everything else to `documents/`. With
`--scope` both work inside that scope's folder of the vault, and `--into` is
relative to it; the root scope's folder is the vault itself. The UI's "Add
documents" does the same with the selected scope, through
`PUT /api/knowledge/files?path=&scope=&overwrite=`, the one write path a
browser can reach, since it cannot name a path on the daemon's own disk.
Nothing here edits or deletes an existing file except an explicit
`--overwrite` replacement. A target that would escape the vault, or a source
under `data/secrets/` or elsewhere under `.factory/`, is refused before a
byte is touched — the latter two refusals never echo the path back. This is
the one place `Grant::KnowledgeWrite` gates: the grant is the root's own,
whatever scope a file is added to, so only the owner or a foreman whose own
scope *is* the instance root may hold it.

**Searching goes through a provider.** `factory knowledge search <words>
[--tag <tag>]... [--scope <scope>] [--limit <n>]` and
`GET /api/knowledge/search?q=&tags=a,b&scope=&limit=` ask the instance's
knowledge provider — `daemon.knowledge_provider`, `keyword` unless the config
names another — and answer with page ids, titles and a one-line reason each
matched, best first, plus the vault's path so a hit is one step from its
file. Never page text: the agent opens the file itself. Searching is a read,
open to every agent, and the guide says so; an agent that names no scope
searches from its own. The limit defaults to 10 and is capped at 50, and a
search with neither words nor tags is refused.

With an asking scope, a search covers that scope, its sub-scopes and the
scopes above it, never a sibling's: the daemon tells the provider which page
ids may be answered, and they are filtered before ranking, neighbours and the
limit. Each hit names its page's `scope`. Without a scope everything is
searched.

The built-in `keyword` provider reads only what the index already carries.
A query term that is one of a page's tags (or the last segment of a nested
one) scores 4, a word of its title 2, a segment of its path 1 when the title
did not already have it; a matched page whose `area` is the asking scope's
last segment gains 1, and every page one link away from a matched page, in
either direction, gains 1 per such page. `--tag` filters matches and
neighbours alike, and on its own is the whole question. Equal scores are
ordered by page id, so the same vault and query always give the same list.
A word that appears only in a page's text is not found — that is a different
provider's job. Writes do not pass through a provider: `import`, `add` and
the upload keep their checks and tell the provider afterwards which files
they wrote, and a provider that cannot keep up is a warning, never a failed
write. A provider keeps at most a derived index, rebuildable from the vault.
See `.specs/adr/0003-knowledge-search.md` in the company repository.

**A task can also be handed pages instead of asking.** With
`knowledge_hints` on (`factory task create --knowledge-hints`, `task edit
--knowledge-hints`/`--no-knowledge-hints`, or the Knowledge box on the task
form) every run of the task is searched for once, as it is dispatched: its
title and instructions are the query, its scope is the asking scope, and the
top five pages travel on the run's binding. A harness agent's prompt lists
them as file paths with the reason each matched; the shell agent gets them as
a `{vault, hits}` JSON file whose path it exports as `FACTORY_KNOWLEDGE_FILE`.
The run's journal records exactly which pages it was handed (a `knowledge`
entry, with the hits as its data), so a prompt can still be explained once the
vault has moved on. Off by default. A search that fails or matches nothing is
journaled and the run starts anyway -- hints are a help, never a reason not
to start.

The Knowledge tab asks the same provider from the Search form above the
graph: the ranked answer is listed with each page's reason, and the hits stay
lit in the graph until the answer is cleared. It is the only search field:
while it is being typed in it narrows the graph by label in the browser, which
asks nobody, and Enter asks the provider. The graph's toggles are under
**Graph options**, and labels keep one size at any width or zoom, hidden
where they would lie over one another.

## Memory and skills

A scheduled run starts cold: whatever the last one learned is gone unless it
happened to edit a file. `#339` gives a scope a small, reviewable memory and
procedures its runs may improve, all of it files in the scope -- versioned
with the project, readable by every harness -- and none of it in the
database.

```yaml
# projects/radar/.factory/config.yaml
version: 1
scope:
  id: e8297aef-da1a-4bc3-981c-843b2b7fc454
  name: radar
  memory:
    facts:   { path: memory/MEMORY.md, max_chars: 2200 }
    profile: { path: memory/USER.md,   max_chars: 1400, shared: owner }
  skills:
    - path: skill/                    # SKILL.md + references/ + templates/
      learn: propose                  # propose | apply | off
```

Both blocks sit under `scope:` like every other per-scope setting; a
top-level `memory:` or `skills:` is refused at startup by name rather than
silently read as nothing. Both are strict: a misspelt key, a `learn:` that is
not one of the three, a path that is absolute, climbs out with `..` or points
into `.factory/` or `.git/`, a `max_chars` of 0 or over 20 000, and two skills
on one path are all refused at load.

**Facts and the owner profile.** `facts` is what this scope's runs record
for the next one ("the owner was accepted at DevLand 2027"); `profile` is who
the owner is -- language, role, topics, how they want to be asked. A path is
relative to the scope's directory, except a `shared: owner` profile's, which
is relative to the instance root: that is the one owner profile, stored once,
which every scope saying `shared: owner` reads and writes, so facts like
language and role are not copied into every `AGENTS.md`. Two scopes that
share it but name a different path or budget stop the daemon at load. A file
is entries separated by a line holding only `§` -- the format Hermes wrote,
so its `MEMORY.md`/`USER.md` move across unchanged. `max_chars` counts
characters as written, separators included, never bytes.

**Every run is handed them.** At dispatch Factory reads the scope's files
once (L3's `ScopeMemory` fact) and the run's prompt carries them in full,
every entry numbered, followed by each skill's `SKILL.md` path -- for
`claude-code`, `codex`, `pi` and `opencode` alike, on a fresh run and a
resumed one, since the run being resumed may itself have changed them. The
shell agent gets the same as JSON at `$FACTORY_MEMORY_FILE`. The run's
journal records what it was handed -- a `memory` entry with each file's
path, size, entry count and a SHA-256 of its entries as handed, and each
skill's handle -- enough to tell one version from another, but never the
text: the files, versioned with the scope, are the record, not the database. A file that cannot be read is said so and
the run starts anyway. A run in an OpenShell sandbox gets the memory text all
the same; a skill's path is the host's, exactly as a knowledge hint's is.
Memory and skills are always the scope's own copy -- its directory, never a
run's worktree -- so what one run records the next one reads, whether or not
anything was merged in between.

**Writing them.** From inside a run, with its own token -- the same
authority `task report` needs (`task.report`), checked the same way -- and
always on the run's own task's scope, never one the caller names:

    factory memory add     --task <id> [--profile] "<one entry>"
    factory memory replace --task <id> [--profile] --entry <n> "<new text>"   # or --match "<text only it holds>"
    factory memory remove  --task <id> [--profile] --entry <n>
    factory memory show    [--scope <scope>]                                   # read: open to everyone

The reporting contract names these when the scope keeps memory. A write
changes one entry and nothing else, by writing a sibling file and renaming it
over the old one (a new file is created `0600`), one write at a time. **The
budget is enforced on write and nothing is ever truncated**: a write that
would go over is refused with what it would come to, every entry and its
size, oldest first, and the fewest oldest entries whose removal makes room.
A duplicate, an ambiguous `--match` and an entry holding a `§` line are
refused the same way, by name. Every write -- and every refusal -- is
journaled on the run (`memory`, with the entry's old and new text as data).

**No secrets.** A write is checked against the shapes of every kind the
secrets catalogue (`#244`) knows -- token, API key, certificate and SSH
private key, password -- whether or not the catalogue declares one of that
kind today: Anthropic, OpenAI, GitHub, GitLab, Slack, Google, AWS, Stripe,
npm, PyPI and Hugging Face prefixes, PEM private-key blocks, JWTs, Telegram
bot tokens, bearer tokens, a password in a URL, `password=`/`api_key:` and
their kin written with a value. Each declared entry adds its own name and,
for an `env` source, its variable written with a value. A match refuses the
write naming only what it looks like ("a GitHub token (kind token)"); the
text is never repeated, logged or journaled, and no catalogue source is ever
resolved to compare against. The same check covers the lines a skill change
adds.

**Skills.** A skill is a directory with a `SKILL.md`, named by `name:`, else
its frontmatter's `name:`, else its directory. A run that finds a better
procedure copies the files it changes into a directory of its own, edits
them there and submits them -- only files that differ change, and `--remove`
deletes one:

    factory skill submit --task <id> <skill> --from <dir> --summary "<why>" [--remove <path>]

What happens next is the skill's `learn:`. **`propose`** (the default) files
the change, with a diff Factory renders against the files as they are and a
hash of each, as an Inbox item: Accept applies it, Reject (with a reason)
turns it down, and the run that filed it hears either in its journal. A
proposal is only ever applied to exactly the files it was made against --
one changed since is refused, and a person rejects it instead. **`apply`**
writes the change at once and journals it. **`off`** refuses: the run
follows the procedure and does not change it. In a run's own worktree a
change it simply edits lands in its pull request as usual; `skill submit`
is what reaches the scope's own copy, which is what the next run reads.

    factory skill list [--scope <scope>]          # every declared skill: learn, last used, waiting changes
    factory skill proposals [--state open|accepted|rejected|applied|all]
    factory skill show <proposal>                 # with its diff
    factory skill accept <proposal>               # the owner's
    factory skill reject <proposal> --reason "..."

**Curation.** A skill no run has been handed for `unused_weeks` is
archived: bundled to `skill.tar.zst` beside a `manifest.json` listing every
file's size and SHA-256, both read back and checked against each other, and
only then removed from the scope. `restore` checks them again and puts the
directory back where it was; it is refused when something is there already.
A skill with a proposal waiting is kept, and a skill Factory has never seen
handed out counts as unused from the first pass that saw it, never from the
epoch. A run of a scope whose skill is archived is told so, with the command
that brings it back.

```yaml
# root .factory/config.yaml
daemon:
  skill_curation:
    schedule: { cron: "0 4 * * 1", timezone: Europe/Berlin }   # weekly; UTC unless it names a timezone
    unused_weeks: 12                                            # the default
```

Without the block nothing is archived on its own. The schedule catches up
once after downtime, the way a backup's does.

    factory skill curate [--unused-weeks <n>] [--dry-run]   # the owner's; a dry run changes nothing
    factory skill archived
    factory skill restore <name> [--scope <scope>]           # the owner's

**Where things live.** Memory and skill files are the scope's own (the owner
profile, the instance root's). What Factory keeps about them is daemon state
under the instance root's `.factory/skills/`: `proposals/<id>.json` (every
change, its diff and its decision), `usage.json` (when each skill was first
seen and last handed to a run), `curation.json` (the last pass) and
`archive/<scope>/<name>-<stamp>/`. The HTTP side is `GET /api/memory?scope=`,
`GET /api/skills`, `GET /api/skills/proposals[?state=&scope=]`, `GET
/api/skills/proposals/{id}`, `POST /api/skills/proposals/{id}/accept|reject`,
`GET /api/skills/archived`, `POST /api/skills/curate` and `POST
/api/skills/restore`.

**Levels.** L3 owns the files: it produces the `ScopeMemory` fact, and its
`Learning` port is the one command handler per kind of write (`write_memory`,
`submit_skill`, `decide_skill`, `skills_handed`). L4 checks the run and its
token, reads the fact at dispatch, commands each write down that port and
journals what L3 says it did. The secret check is L2's (`secret_scan`), a
pure function of the text and the catalogue's declarations.

## Benchmarks

**v1 declared and displayed configurations and ran nothing. v2 adds datasets
and the ability to run a dataset against chosen agents.**

A *configuration* is still what it was: one distinct harness, full arguments,
and sandbox that a task could be dispatched with today, including the foreman
`daemon.foreman` would synthesize. `factory bench` with no subcommand, and
`GET /api/benchmarks`, still show that inventory — the harness itself, and a
model when a declaration's `args` spells out `--model`, `--model=`, or `-m`.
Harness version, tool surface, context policy, and retry budget are recorded
nowhere yet, so every configuration is still `pinned: false`. No argument
value but the extracted model ever reaches a payload — an `args` entry can be
a secret, the same rule the Secrets tab lives by, so everything else is
reduced to its flag with the value elided; a bench attempt's own
configuration snapshot follows the same rule, and its full arguments exist
only long enough to be folded into a sha256 `config_hash` inside the daemon.

A **dataset** is a set of cases, one file at
`<root>/.factory/datasets/<name>.yaml` — authored content, like the knowledge
vault, and the source of truth: it is re-parsed on every read, so a hand edit
shows up on the next call, and `revision` bumps on every write Factory makes
to it. A case carries instructions, and may pin a `base` commit, a `reset`
command that runs before an attempt starts, and a `gate` command whose exit
status is the verdict. `gate` and `reset` run as the owner inside the
attempt's own worktree — the same trust as the `shell` agent, and
the dataset view says so. They run at the worktree's root, which is the root
of the scope's repository: for a scope inside a larger repository, a path in
them is relative to that repository, not to the scope, and existing datasets
depend on that. The agent's session works somewhere else for such a scope:
in the scope's own directory inside the worktree (`<worktree>/company/finance`
for a scope at `company/finance`), where a `--no-worktree` run of it starts
too, so it reads the scope's own `AGENTS.md` (#379). Its relative `--artifact`
and `notify --file` paths start there too, and must stay inside the worktree;
outside the bench, so do a policy's required gates and a workflow exit's
`check:`. If the case's `base` has nothing committed in that directory, the
attempt is not started in the root instead: it ends before dispatch with an
`error` verdict naming the missing path. The run's recorded worktree, which
`bench clean` removes, is still the root. A scope that is its own repository
sees no difference. An attempt in an OpenShell sandbox is the exception: the
sandbox is still handed the worktree root. Datasets are built three ways: by hand
(`factory dataset create` and `case add`), generated from recorded tasks
(`factory dataset from-tasks`, which copies title, instructions and scope,
records `origin` for reference only, and never sets a `gate`), or
bulk-imported (`factory dataset import`, accepting `.jsonl`, `.json`,
`.yaml`/`.yml`, or `.csv`; all-or-nothing, naming every line or row and field
that is wrong).

**A dataset is for one scope.** Every case in it is that scope's work, only
agents that resolve there run it, and its bench runs belong to that scope too.
`scope:` at the top of the file names it, and a case then needs no `scope` of
its own. A file without it is for the one scope its cases name; Factory records
that on its next write and leaves the cases, and so a frozen version, as they
are. `factory dataset create` takes `--scope`; an import, `from-tasks` or
`case add` that would bring in a case of another scope is refused, and names
it. A file edited by hand into two scopes stays readable, with an
`other_scope` finding for each stray case, but no bench run starts from it
until those cases have a dataset of their own.

A dataset has **one bench run per revision**. Starting another agent on
`finance@4` adds its attempts to the run of `finance@4`; only a new revision
starts an empty one. So the run is the side-by-side view of every model that
was ever tried on that version, whether they ran together or weeks apart. The
store enforces it with a unique index, and starts take turns, so two at once
end up in one run.

A run freezes what makes its results comparable. A case joins it the first
time anything runs that case, with its text and with its `base` — its own
pinned commit, or the scope's HEAD at that moment — resolved to the full
commit SHA it names in that scope. Every later attempt of every agent starts
from exactly that commit, however far the scope has moved on, and `git` itself
only ever sees a SHA, never a case-authored string. If the dataset file's
cases differ from what the run was made from while the revision is still the
same (a hand edit), a start is refused and says that `revision:` has to go
up; Factory's own writes raise it themselves. A `base` that does not resolve
to a commit there — a bad revision, or one that has since been rewritten
away — never dispatches: every attempt at that case is `skipped`, with a
reason naming the base, the same as an agent that does not resolve, and the
next start tries again.

**What a start adds.** `--attempts N` means N *judged* attempts per case for
each agent's configuration, and only what is missing is started: with one of
three there, two. Attempts of a configuration still going count, so the same
command twice doubles nothing. One that ended `error`, `skipped` or
`cancelled` was not judged; the same command runs it again, and the old
attempt is marked as replaced and leaves the results, while staying readable.
When nothing is missing the start is refused, and names the way out: more
attempts, or a new version. A configuration is the harness, arguments and
sandbox (`config_hash`), not the agent's name, so an agent whose model or
arguments changed is a row of its own beside its old one, and two agents with
the same configuration share its attempts. Each attempt is one ordinary
Factory task with its own worktree: `--attempts N` is N independent tries,
never "retry until it passes".

Every start keeps its own agents, time, `--attempts`, `--concurrency`
(default 1, how many of its attempts are in flight at once), `--note` and
state inside the run. An agent added while others are going runs at its own
concurrency, so a slow local model never holds another one back; two agents
named in one command share that command's number. The run is `running` while
any of its starts is and `done` otherwise, and a finished start is never
touched by a later one.

**The verdict.** A case's verdict is the exit status of its gate command,
recorded with the exit code, the last 4 KiB of its combined output, and the
attempt's wall-clock time — even when the agent itself reported `failed`, the
gate still runs and is still the judge. Judging a settled attempt — which
means running its gate — never happens on a caller's own path: a report, a
cancel, the scheduler's own watchdog, and restart recovery all merely queue
it, so a slow gate (up to the case's own timeout, ten minutes by default)
never makes `factory task report` itself hang, and never stalls anything
else the scheduler is doing meanwhile. A case with no gate still runs, and
its result is `unverified`: the agent's own report of `done` or `failed`,
shown but never counted in a resolve rate (`pass / (pass + fail)`; `null`
when nothing was gated at all). A case whose reset command fails is
`skipped` before the agent is ever dispatched — a case is never run dirty.
An agent that does not resolve in a case's own scope is `skipped` with the
reason, and the run continues past it. An attempt whose dispatch failed
because the scope's workspace cap was already full (`#387`) is `skipped`
too, the same as a reset failure — the agent was never involved, so it
never counts against the configuration's resolve rate. Free capacity with
`factory bench clean <id>...` (several ids at once) and give the same `bench
run` command again: it starts what was not judged.

`bench run` also looks before it starts (`#387`). Every attempt that this
start would dispatch takes a worktree of its own and keeps it until `bench
clean`, so it needs that many slots whatever its `--concurrency`; attempts that
would only be `skipped` need none, and neither does what the run holds
already. If the scope's directory has fewer free, the start is refused
(`bad_request`) with the number needed, free and the cap, and
nothing is stored or dispatched. It is a check at that moment, not a
reservation: other work, including an earlier start's pending attempts,
can still take a slot afterwards, and the attempt that then finds none is
`skipped` as above. Restart recovery is not checked.

An agent in an OpenShell sandbox with `upload: workdir` is refused in the same
way, by name: that sandbox cannot carry a git worktree, and every attempt runs
in one. An agent with nothing missing in this start is not looked at.

Cancelling settles every attempt that was going, of the whole run or of the
one agent named, as `cancelled`, even one whose judgement was already queued
or under way — that verdict, once written, is never overwritten by a
late judgement landing after the cancel. One lost, timed out, or that never
got as far as a report before its run ended is `error`. Cost and tokens are
still not recorded, and the payload says so rather than showing a `0`.

`factory bench run <dataset> --agent <scope>/<agent> [--attempts N]
[--concurrency N] [--case <id>] [--note "<text>"]` creates the version's run
or adds to it. `POST /api/bench/plan` answers what the same start would do —
whether it adds to an existing run, which cases join, what each agent is
missing, or why it would be refused — and changes nothing; the UI's *Run…*
dialog shows it before anything starts. `factory bench runs` lists one line
per version and `show` one run: a result per configuration, best first, with
when it was added and its note, then every start, the attempts, and apart from
them those that are not in the results, each with why.

`factory bench cancel <id> [--agent <name>]` stops what is going, of everyone
or of one agent; the others are left alone. `factory bench clean <id>...
[--agent <name>]` removes the worktrees and branches of the agents that have
finished, explicitly, and only for the owner; an agent that is still going is
left out, and refused when it is the one named. It takes several ids
(`#387`), one request per id, and a refused id is reported and does not stop
the rest. Restarting the daemon mid-run resumes every start: an attempt already
settled but not yet judged is judged, one that never started is started, and
one still in flight is left to the ordinary run watchdog.

**Runs from before this.** Factory used to make a new run for every start, and
`bench compose` copied several into one to read them side by side. When the
daemon first starts on a database like that, it folds all runs of one
`dataset@revision` into the oldest of them, in one transaction. Nothing is run
or cleaned, and no attempt is lost:

- Every old run becomes a start inside the merged one, under its own id. The
  copies `compose` made are dropped, since the originals are there; its notes
  are kept, and an attempt it left out on purpose stays out of the results.
- Each attempt records the commit it ran from. Where the runs of one version
  used different ones, a case is frozen at the newest that was judged (or is
  still going) there; attempts from another commit are marked and leave the
  results. An unjudged attempt that a later run repeated is marked as replaced.
- Old run ids keep working in `bench show`, HTTP and page links, and lead to
  the merged run. That holds for `cancel` and `clean` too, which then mean the
  merged run: name the agent to clean less.
- Before it changes anything, Factory writes the two bench tables as they were
  to `.factory/bench-before-merge-<time>.sqlite` and logs that path and what it
  merged. A row it cannot read is left alone and logged. If the merge itself
  fails, the daemon starts anyway with the old rows untouched, and only the
  benchmark calls are refused, with the reason. An older Factory cannot read
  merged runs. To go back, stop the daemon, empty both tables and insert the
  copy's rows, naming its five columns for `bench_runs`.

## Policies

A **policy** is a catalogue of **controls** — a regulation, a standard, or the
company's own best practice, broken into checkable items — plus a computed
answer to one question per control: is there current evidence it is met?
Nothing here evaluates a policy to *allow* or *forbid* anything; enforcement
already lives in roles, sandboxes and the Secrets seam. This is deliberately a
picture of the plant, not a policy engine — design §8 of the company spec
defers a rule language evaluated at runtime, and this does not narrow that.
See `.specs/adr/0004-policy-controls.md` in the company repository.

**A policy belongs to one scope** (`#390`). A scope that needs one writes it
in its own directory, `<scope>/.factory/policies/<framework>.yaml`; the root
scope's own policies are `<root>/.factory/policies/<framework>.yaml`. A
scope without one has none — nothing is inherited down the tree. Each
control states its evidence in that scope's own terms: its tasks,
workflows, metrics, datasets. All of it is authored content, like the
knowledge vault and datasets: hand-written, re-parsed on every read, never
written by Factory.

**Templates** are lists of possible controls — the CRA, ISO 27001, the
GDPR, the AI Act — with no evidence. They only help a scope pick its
controls. They live at `<root>/.factory/policies/templates/<name>.yaml`, and
Factory ships starter templates for all four in
`examples/policies/templates/` (ISO 27001's carries the Annex A ids and our
own titles only — the norm text is copyrighted, ADR 0004):

```yaml
# .factory/policies/templates/cra.yaml
template: cra
title: Cyber Resilience Act
kind: regulation                  # regulation | standard | best-practice
controls:
  - id: annex-i-2-1               # [a-z0-9][a-z0-9-]*
    title: Identify and document components (SBOM)
    maps_to: [iso27001/a-5-9]
    remediation: |
      Generic guidance on what evidence usually closes this.
```

A template control with `evidence:` is a finding (`template_evidence`), and
the evidence is ignored. **A scope's policy** picks controls from a template
by id and gives each one that scope's evidence:

```yaml
# projects/irrlicht/.factory/policies/cra.yaml
framework: cra                    # must equal the file stem
template: cra                     # optional: lets controls be picked by id
controls:
  - id: annex-i-2-1               # title, kind, maps_to, remediation come from the template
    evidence:
      - check: task
        task: sbom-export
        max_age: 30d
  - id: annex-i-2-3
    not_applicable: "No product data leaves the host"   # n/a needs a rationale
  # a picked control may set its own `remediation:`, which replaces the template's
```

A policy without `template:` declares its own controls, each with a
`title` and its `evidence` — the shape a scope-specific policy such as a
finance department's (`framework: finance`, its own metrics and its monthly
close task) always had:

```yaml
# company/finance/.factory/policies/finance.yaml
framework: finance
title: Finance
kind: regulation
controls:
  - id: belege
    title: Every booking references its source document (§146 AO, GoBD)
    max_age: 35d                  # Nd, Nh, or Nw; also per check
    evidence:
      - check: metric
        metric: reported.finance.bookings_without_beleg
        below: 0
        max_age: 35d
```

See `examples/policies/cra.yaml` for a complete scope policy and
`crates/factory-direction/src/policy.rs` for every field. The rules:

- A picked control inherits the template's `title`, `kind`, `maps_to` and
  `remediation`; the scope's own `remediation:` replaces the template's. A
  picked control that sets `title`, `kind` or `maps_to` is a finding
  (`template_override`) and the template's value holds.
- An unknown `template:` (`unknown_template`) or a control id the template
  does not define (`unknown_control`) is a finding. With an unknown
  template, the controls still load, each under its own title or its id.
- A picked control with no evidence is a finding (`no_evidence`) and stays
  `open`, so it is still counted.
- `not_applicable` needs a non-empty rationale; an empty one is a finding
  (`empty_rationale`) and the control stays applicable.
- Template controls the scope neither picks nor marks `n/a` are **not
  selected**: listed per scope on the board, in `factory policy` and in the
  export, and never counted. A Statement of Applicability so still accounts
  for every control of the template.
- A control's `max_age` is the minimum of its own and each of its checks'.
- `kind` is set per policy (or template) and may be overridden per control.
  Only `regulation` and `standard` controls count towards a rollup's
  `compliant`; `best-practice` controls are shown but never counted.
- `maps_to` names equivalent controls in other frameworks, declared one way
  and read both, one hop only — never transitive, so loosely related
  controls cannot bootstrap each other into looking compliant. It is
  evaluated **within one scope**: evidence for `iso27001/a-8-8` in project A
  satisfies `cra/annex-i-2-1` in project A, and never in project B. A
  `maps_to` naming no control of any loaded template or policy is a finding.
- A file that fails to parse, names a `framework` (or `template`) other than
  its own file stem, or repeats a control id is a finding naming the file;
  every other file still loads. Neither `templates/` nor `drafts/` is ever
  read as a policy, at any level.
- A policy file at the instance root when the root is not a configured
  scope belongs to nobody and is a finding (`no_owning_scope`).

**The subtree aggregate.** The board at scope `S` shows `S`'s own policies
and every descendant's, one row per owning scope (ancestry by whole path
components, the canonical L0 scope tree — `projects/factory` never
aggregates `projects/factory-other`). An organizational scope with no
policy of its own (`company/`, `projects/`) shows only the aggregate; the
root's view is the whole instance. A framework's rollup at `S` counts every
(scope, control) pair in the subtree, so `S` is compliant for a framework
only when every scope in its subtree that has a policy for it is. A scope in
the subtree **without** a policy for a framework another scope there uses is
listed as "no policy" — never counted as compliant. This is the guarantee
in place of inheritance: visibility. A parent's aggregate shows which
descendants have no policy for a framework, and which template controls
each scope left unselected or marked `n/a`. `compliance.<framework>` and
`open_controls.<framework>` at `S` are this same aggregate rollup.

**The L6 Policy tab** is a list and a detail. The list is every policy in
the subtree selected on the rail, grouped by framework with how many scopes
hold it and how many are compliant, and under each group one row per scope
with its non-zero status counts and whether it is compliant (folded away when
there are more than five) — so a parent scope's list is the aggregate of its
descendants'. A row opens that policy over the page,
`#<scope>/dir/policy/policy/<owner>/<framework>`: its controls, open and stale
first, each with what would close it and a "Create task" button; its `n/a`
controls with their rationale; the template controls it left unselected;
and the workflows whose injected steps it requires. A control opens its own
detail, where it is attested or an attestation withdrawn. What concerns the
subtree rather than one policy has a tab each: the reporting clock
(Deadlines), scopes with no policy for a framework another scope there uses
(Coverage), the templates, the workflow enforcement no listed policy requires,
and every finding.

**Legacy `policies:` blocks.** Earlier versions bound frameworks centrally:
the root's top-level `policies:` (`frameworks` with `scopes`/`except`,
`tighten`, `not_applicable`) and a nested scope's `scope.policies`. Factory
no longer reads either. A config that still has one loads and the daemon
starts — the block is kept verbatim, so a roster rewrite never drops it —
and the board reports a `legacy_policies` finding on that scope naming the
migration: move each framework into that scope's
`.factory/policies/<framework>.yaml`, picking from a template, and delete
the block. A top-level `policies:` written in a nested scope's own file
(where nothing ever read it) is carried into the same finding.

**Checks and statuses.** Evidence is evaluated per check kind, and all thirteen
are evaluated for real: `knowledge` (a vault page tagged
`control/<framework>/<id>`, or a check's own `tag`), `attestation` (an
unexpired, unwithdrawn attestation recorded for the control), `task` and
`workflow` (the newest *finished* run — done, failed or cancelled; a run
still in progress is skipped, so a control never reads `open` for as long as
its own evidence task happens to be running — is `done`, within the
control's effective `max_age`; with none, any done run counts as current; no
finished run at all is `open`, naming an in-progress one if there is one),
and `gate` (a dataset's gated cases — or, with `case`, one named case — all
`pass` in the newest version of that dataset some configuration has finished,
within `max_age`; `unverified` never counts). Every model that was tried is in
that one run, so the check reads one of them, never a mixture: the
configuration judged last, or, with `agent: <name>`, that agent's newest. The
status names which it was. `task`/`workflow` name their target in the
evaluated scope, by id or by exact title; a title matching more than one is
a finding, reported `open` rather than guessed at.

The remaining four read facts the engine resolves once, synchronously, from
the live config snapshot rather than a store — except the `backup_*` names
`daemon` also carries (`#154`), which read L1 Backup's own captured state
(`Engine::backup_fact`: the backup store and one destination listing), and
so are gathered lazily and asynchronously, only when some scope's applied
controls actually name one:

- **`roles { forbid: [grant...] }`** — satisfied when no agent Factory would
  actually dispatch in the scope (`Scope::agents_with`, resolved against
  `Engine::roles_for`) is bound to a role holding any of `forbid`; the
  reasons name the offending agent, its role, and the grant. A scope that
  declares no agent is satisfied outright — nothing there can hold the
  grant. `agents_with`, not the narrower `declared_agents`, is deliberate: a
  synthesized foreman (`daemon.foreman`) is a real agent Factory starts and
  hands work to, and it is hard-coded `Sandbox::None` and the `foreman`
  preset role (every grant there is), so a scope that turns it on shows up
  here and in `sandbox` below rather than being silently exempt because
  nobody wrote it down.
- **`sandbox`** — satisfied when every agent `Scope::agents_with` names for
  the scope has a sandbox other than `none` (`ScopeAgent.sandbox`). Same
  empty-scope and same-foreman rule as `roles`. The evidence says how many of
  those are enforced and names any declared but not enforced (`docker`,
  `srt`), from `AgentFact.sandbox_enforced` (`#218`), so a satisfied control
  never reads as more than it is.
- **`secrets { absent: [location...] }`** — satisfied when none of the named
  locations is present, read from the same inventory the L2 Secrets tab
  itself reports (`Engine::credential_inventory`): presence only, never a
  value. With no `absent` list (a bare `check: secrets` still parses), the
  default is the scope's own `.env`. The known location ids are `anthropic`,
  `github`, `aws`, `netrc`, `ssh` (machine-wide — every agent runs as the
  daemon's owner, so these are the same regardless of scope) and
  `scope_env` (that scope's own `.env`). This amends the ADR's own wording
  — "secrets reach agents only through the Secrets seam" — since there is no
  such seam (see "Secrets" above); what Factory actually records, and so
  what this checks, is a named location's absence.
- **`daemon { fact }`** — satisfied when the named fact about the daemon's
  own configuration holds. Only a small, unambiguous set is supported:
  `foreman_enabled` (`daemon.foreman.enabled`), `http_loopback_only` (every
  mounted `http` interface binds to a loopback address, or none is mounted
  at all — `Some(true)` either way; a `bind` that does not parse as a socket
  address is left undetermined rather than guessed at with a DNS lookup),
  `power_assertion` (`daemon.power_assertion`), and three read off L1
  Backup's own fact (`#154`): `backup_recent` (the newest backup is within
  its schedule, or the unscheduled yardstick, plus grace), `backup_offsite`
  (the destination is not on the same device as the instance root), and
  `backup_verified` (the newest verification of a snapshot still in the
  destination passed, within 30 days). All three read `false` when no
  backup is configured at all, and indeterminate (`open`, "could not be
  determined") when the destination is missing or unmounted — neither
  "yes" nor "no" is honest about an archive nobody can currently list. A
  `fact` outside this whole set is a finding at catalogue load time and
  stays `open`. For example, DSGVO Art. 32(1)(c),(d) (restore availability,
  tested regularly) is not mechanically provable end to end, so it pairs a
  daemon check with a person's attestation:

  ```yaml
  - id: art-32-restore
    title: Availability of personal data can be restored in a timely manner, and restoring is tested regularly (Art. 32(1)(c),(d))
    evidence:
      - check: daemon
        fact: backup_verified
      - check: attestation
  ```
- **`dependencies`** — satisfied when the newest declared SBOM is within
  `sbom_max_age`, a build SBOM exists for the newest release when
  `built_sbom: true`, open findings do not exceed each `max_open` severity
  limit, and KEV/EUVD findings do not exceed `exploited_open`. It reads the
  same derived projection as L2 Dependencies; no policy-specific copy is
  stored.
- **`attested { category, step, max_age }`** (`#158`, phase 1) — whether
  finished runs of `category` actually *conformed* to their own control
  plan's `step`, not just that a person said so: every enforced step's
  newest attestation, by someone other than the run's own agent, passed.
  `max_age` is required, since coverage needs a window. Satisfied when at
  least one `done` run of `category` ended within `max_age` and every one
  that did passed `step`; stale when none did but the newest one in
  `(max_age, 2×max_age]` passed; open when an in-window run is missing or
  failed evidence for `step` (naming up to three, including one never held
  to it at all), or when nothing ended `done` within `2×max_age`. Evidence
  is one L4-owned read (`Engine::attested_runs`, `factory-daemon/src/verification.rs`)
  of finished runs and their `StepAttestation`s, shared with the
  `conformance_rate.<category>`/`gate_fail_rate` metrics below so a run is
  never judged twice; a review or approval step leaves no attestation in v1
  (`#118`), so a check on one reads `open` until that lands. `refs` names
  the task and run behind each reason, the same as `task`/`workflow`.
- **`metric { metric, above, below, max_age }`** (`#278`) — a scope-reported
  or built-in metric (the metrics the "Goals" section below lists, including
  a scope's own `reported.<source>.<metric>`) held to the same inclusive
  bounds and freshness window a Quality `measure: { metric, ... }` uses,
  judged by the exact same arithmetic (`factory_assurance::metrics::judge_metric`
  is the one function both call). A control has only two statuses here,
  though: `met` is `satisfied`; `not_met`, `stale` and no value at all are
  all `open`, with the reason — there is no bucket for "used to be current"
  or "found but wrong" that `open` does not already cover. `compliance.<framework>`,
  `open_controls.<framework>` and `quality.<characteristic>` are refused —
  both as a finding when the catalogue loads, and again if one survives into
  evaluation — since judging a control by a number this same evaluation
  produces would be circular, the same reasoning a Quality measure already
  applies to `quality.*`. An unknown metric id is a finding too, the same as
  an unknown `daemon` fact or `secrets` location. Without this, a scope's own
  reported metrics (`#278`, phase 1) could show progress on the L5 Improvement
  tab but never close an L6 control:

  ```yaml
  - id: belegprinzip
    title: Every booking references its source document (§146 AO, GoBD)
    evidence:
      - check: metric
        metric: reported.finance.beleg_coverage
        above: 0.98
        max_age: 35d
  ```

Neither `roles`/`sandbox`/`secrets`/`daemon`/`dependencies`/`metric` carries a `refs` entry: nothing
behind them is an id a UI could link to yet (an agent name is not one of
`EvidenceRefKind`'s kinds, and a daemon/secrets fact is not tied to any one
record at all) — the L6 Policy tab instead links a gap in one of these to
the level that can close it (Roles, Sandboxes, Secrets, Dependencies, or L1
Infrastructure). A control's status is `satisfied` (a check found current
evidence), `attested` (an unexpired attestation covers it), `stale`
(evidence or an attestation existed but is older than `max_age`, or the
attestation expired), `open` (no evidence), or `n/a` (does not apply here,
with its rationale) — and, wherever the evidence behind it carries an id (a
`task`, `workflow`, `gate` or `attestation` check, never yet a `knowledge`
one), a `refs` list alongside its human reasons, pointing at the task, run,
workflow run, bench run or attestation, for a UI to link straight to. Status
is computed on every read, the same as the knowledge index — no status table
to keep in step. **"Compliant" means the evidence is complete, not that the
company is certified** — a framework's rollup is `compliant` only once every
`regulation` and `standard` control in it is `satisfied`, `attested`, or
`n/a`; `best-practice` controls are counted in their own bucket and never
affect it.

**Attestations** are the one piece of new state this introduces: a person's
recorded word that a control is met, with a pointer to the evidence and an
expiry — the only check kind a person satisfies by saying so. They are
written through the API into the instance database, append-only like the
journal: recording one inserts a row, and withdrawing one inserts another
that references it rather than touching the first, so the history is never
rewritten or lost. `Grant::PolicyAttest` (`policy.attest`) gates both — the
same root-scope rule as `knowledge.write`: an attestation speaks for the
company, not for one project, so only the owner or a foreman whose own scope
*is* the instance root may record or withdraw one.

`factory policy [status] [--scope S] [--framework F] [--json]` shows this:
the aggregate rollup per framework, every open and stale (scope, control)
pair labelled with its owning scope, every unselected template control, the
findings — and, once more than one scope is involved, an APPLICABILITY
section naming the scopes with a policy for each framework and those
without one. `factory policy show <fw>/<id> [--scope S] [--json]` is one
control's full detail in the scope that owns it, including its whole
attestation history there; a scope that does not own the control is
refused, naming the scopes below it that do. `factory
policy attest <fw>/<id> --scope S --evidence <pointer> --expires
<30d|2027-01-01> [--note N]` records one, in the scope that owns the
control; `factory policy withdraw <attestation-id> --reason R` withdraws
it. An attestation speaks only for the scope it is recorded at — an
ancestor's never covers a descendant's policy. `factory policy frameworks
[--json]` lists every framework some scope has a policy for.

**Choosing controls.** `factory policy templates` lists the templates and
the scopes picking from each. `factory policy template show <name>
[--scope S]` lists each control and whether `S` (or, without `--scope`,
every scope picking from it) selected it, marked it `n/a` with its
rationale, or did not select it. `factory policy template skeleton <name>
[--framework F]` prints a policy picking every control to stdout, to save as
`<scope>/.factory/policies/<framework>.yaml` and fill in — Factory never
writes authored content itself. The same requests answer over HTTP:
`GET /api/policy?scope=`, `GET /api/policy/controls/{framework}/{id}?scope=`,
`POST /api/policy/attestations`, `POST /api/policy/attestations/{id}/withdraw`,
`GET /api/policy/templates` and `GET /api/policy/templates/{name}?scope=`.

**Closing a gap.** `factory policy remediate <fw>/<id> --scope S [--agent A]`
creates an ordinary task in `S` — the scope that owns the control — through the exact path `factory task create`
itself uses (`Engine::create`) — its validation, its worktree, its
`Event::TaskCreated`, none of it a hand-rolled copy — titled `Close
<fw>/<id>: <title>` and labelled `policy=<fw>/<id>`. Its instructions are the
catalogue's own `remediation:` text (if the control carries one), the
missing evidence — each unsatisfied check and why, verbatim, the same
reasons the L6 tab and `policy show` themselves print — and a closing line
naming every check that would satisfy the control
(`policy::remediation_instructions`). The remediation text is the scope's
own `remediation:`, or the template's when the scope set none. It needs `task.create` in `S`, under
the exact reach rule `Request::TaskCreate` itself is checked against
(`access.rs` maps both to the same grant and the same caller's-own-scope
check) — this is not a second door into creating a task, it is the one
door. Refused outright when the control is already `satisfied`, `attested`,
or `n/a` at `S` — there is nothing to remediate; refused, naming the scopes
that do own it, when `S` has no policy with the control; refused, naming the
existing task by id and title, when a non-terminal task already carries
that label in `S` — a second `remediate` finds the same task rather than
spawning a duplicate. `POST /api/policy/remediate` (`{control, scope,
agent?}`) answers the same way `POST /api/tasks` does, `{"kind":"task",
"task":{...}}` — a remediation task is an ordinary task in every way but how
it was asked for. The L6 tab offers a "Create task" button on every open or
stale control of a policy's page and in the control-detail modal (never on a satisfied, attested,
or n/a control); after it creates one, the button becomes a link straight to
it, and a refusal shows inline, next to the button — this page uses neither
`alert()` nor `confirm()` anywhere.

**Exporting for an audit.** `factory policy export [--scope S] [--format
md|json]` prints a snapshot to stdout: an instance/scope/produced-at header
and the "compliant means evidence complete, not certified" sentence, then
each framework's applicability — every scope in the subtree with a policy
for it and every scope without one — then per framework its aggregate
rollup, then — scope by scope — every control that scope's own policy
selects, with its status, reasons, `refs` (the task, run, workflow run,
bench run or attestation id behind it, never a page's own text), and its
whole attestation history at that scope (evidence pointer, by, attested,
expires, withdrawn — an audit trail, so a withdrawn or expired one is
shown, not dropped), then the **Statement of Applicability per scope**:
every template control selected (with its status), `n/a` with its
rationale, or not selected — then every `n/a` with its rationale and
declaring scope, then every finding. No page text anywhere in it, only
pointers. `format` defaults to `md`; `json` is the same data
(`policy_export::PolicyExport`, wrapping the `Request::Policy` report plus
each scope's own attestations) as `serde_json::to_string_pretty`, so neither
format can say something the other does not.
`GET /api/policy/export?scope=&format=` answers with the body itself — not
the usual `{"kind":...}` envelope — `Content-Type` `text/markdown;
charset=utf-8` or `application/json; charset=utf-8`, and `Content-Disposition:
attachment; filename="policy-<scope|instance>-<date>.<format>"`, so a browser
click downloads it directly. The L6 tab's header carries an "Export" link
that does exactly that click, for the scope currently selected on the rail.

**The CRA Article 14 vulnerability reporting clock** (`#157`) is L6 Policy's own
projection over evidence two other levels already keep: L2's exploited
findings (`Engine::exploited_findings`, see "Dependencies" above) and L4's
confirmed security reports (`Engine::confirmed_security_reports`, `#170`).
It covers the 24-hour early warning and 72-hour notification
deadlines Art. 14(2)(a)/(b) sets from awareness — a finding's first
qualifying sighting, or a report's `received_at`. The 14-day final report
runs from evidenced corrective/mitigating measure availability, not awareness
or confirmation. A confirmed report that was split (`#170`'s intake split,
`ConfirmedSecurityReport.parent`) counts once, at its split chain's root
awareness, however many parts of it are also confirmed.

`factory_core::reporting_clock::compute` is pure and stateless — no status
table, computed fresh from its three inputs on every read (ADR 0004) — and
is the one place `ClockItemRef` (`finding:<scope>:<vulnerability>` or
`report:<task-id>`, the CLI's own text form for either) and a deadline's
`due`/`overdue`/`met`/`late` state are decided. `factory policy clock
[--scope S]` and `GET /api/policy/clock?scope=` read it, rolled up over a
subtree exactly like `factory policy`/`GET /api/policy` themselves are;
`policy.clock` needs no grant, the same as `policy`.

A submission — an early warning, notification or final report actually sent — is
recorded as an ordinary attestation carrying a `clock: {item, deadline}`
mark, through the same `policy.attest` door and the same root-scope rule
every other attestation goes through:

```sh
factory policy attest cra/art-14 --scope demo \
  --evidence https://example.com/early-warning-sent \
  --clock-item finding:demo:CVE-2026-1234 --deadline early-warning
```

`--expires` defaults to `520w` (ten years — `Duration` has no year unit) once
`--clock-item` is given, since CRA evidence is kept far longer than an
ordinary attestation's expiry is ever checked against; the clock itself
ignores `expires_at` entirely; only a withdrawal ever un-meets a deadline.
`policy_attest` refuses a `clock` mark against any control but `cra/art-14`
(the only control phase 1 wires — `examples/policies/cra.yaml` shows it), an
item that does not exist or whose own scope is not *exactly* the canonical
`--scope` given (a subtree read would otherwise let a root-scope attestation
cover a child's item), an excluded item (a later `not_affected`/
`false_positive` finding has nothing left to report), and a deadline that
already has a live, unwithdrawn submission. A row carrying `clock` is
deliberately never enough on its own to satisfy `cra/art-14`'s `check:
attestation` — `direct_status` skips it — so an ordinary attestation still
has to cover the control as a whole; the clock mark is additional evidence
of one specific deadline, not a substitute.

**The UI (`#170` phase 2)** reads the clock through the same router, never
computing a deadline itself: `ui/js/clock-model.js` is the one pure module
that shapes a `ReportingClock` answer into rows, shared by all three
surfaces —

- **Intake** reads `/api/policy/clock` only once a card on the loaded board
  carries a *confirmed* security report (the only state the clock ever has
  a `report:` item for), and shows that report's own deadlines as badges on
  its card and in the item modal. The clock's computed `report_items`
  membership resolves every split descendant to the root, including nested
  splits, without duplicating Policy or Inbox deadlines.
- **The Inbox** reads the whole instance's clock alongside `/api/operations`
  and adds its own overdue and due-soon deadlines (a `finding:` item too,
  linked to Dependencies) to the daemon's attention queue — a second,
  independent list, since a clock deadline is not one of `operations.rs`'s
  own exception kinds.
- **L6 Policy** shows every item on the clock over the selected subtree —
  `finding:` and `report:` alike, including an excluded finding's own note —
  in the folded section beneath its list of policies, read independently of
  the policy report. It is the one page that lists every item, not only the
  overdue and due-soon ones.

A clock read failure degrades gracefully everywhere: the rest of each page
still renders, and the clock's own section or badges simply have nothing to
show.

Record the corrective/mitigating measure's availability explicitly, with
an evidence pointer and RFC3339 timestamp:

```sh
factory policy attest cra/art-14 --scope demo \
  --evidence https://example.com/mitigation-available \
  --corrective-item report:TASK_ID --available-at 2026-10-01T09:00:00Z
factory policy attest cra/art-14 --scope demo \
  --evidence https://example.com/final-report-sent \
  --clock-item report:TASK_ID --deadline final-report
```

These are append-only policy observations, not countdown state or an upward
call from Intake. `corrective: {item, available_at}` carries the anchor;
`--expires` defaults to `520w` for this record too. Future availability,
duplicate live anchors and final submissions without an anchor are refused.
Withdraw an incorrect record before replacing it; expiry does not erase
its historical anchor. Neither a corrective record nor a submission alone
satisfies the whole policy control. Before an anchor exists, Intake and
Policy say the final report awaits measure evidence; there is no invented
date to put in the Inbox. Afterward all three surfaces show its deadline.
This is the vulnerability rule of Art. 14(2)(c), not the different severe-
incident final-report rule of Art. 14(4)(c). Reachability evidence remains
later work under #157.

## Goals

L6 Direction's other tab: the company's **vision, mission and objectives**,
where key results are computed from data Factory already records wherever
possible rather than self-reported. **Goals enforce nothing** — the same
deferral policies rest on (design §8): nothing here starts, stops, or gates
any work. `factory_core::goals` (the catalogue loader, findings, scoring,
evaluation) and `factory_core::metrics` (the shared registry, also read by
the Scenarios tab below, `#100`) are pure and tested on their own; this
section is what `factory-daemon` builds on top of them.

**The catalogue.** `<root>/.factory/goals/` — authored content, the same
pattern as the knowledge vault, datasets and policies: hand-written, re-read
on every request, never written by Factory. `direction.yaml` is the
long-term frame (vision, mission, values, the north star and its inputs,
obstacles); one `<cycle-id>.yaml` per planning cycle carries that cycle's
`objectives` (each a handful of key results) and its `roadmap` (Now/Next/
Later lanes, ProdPad's confidence lanes rather than promised dates). See
`examples/goals/` for a complete pair and `crates/factory-core/src/goals.rs`
for every field. A key result names exactly one of `metric` (computed) or
`manual: true` (recorded by check-in) — both or neither is a finding, never
a hard failure that takes the rest of the file down with it.

**The metric registry.** A metric is a named, documented projection over
data that already exists — not a query language, so this stays inside
design §8 the same way a policy check does. `factory metrics` (or `GET
/api/metrics`) lists every id this instance can compute:

| id | means | source |
|---|---|---|
| `throughput_week` | finished runs, trailing 7 days | `production.rs`'s daily grid |
| `first_pass_yield` | `first_pass/finished` (done and not rework, over finished), trailing 28 days | `production.rs`'s daily grid |
| `scrap_rate` | `scrapped/finished`, trailing 28 days | `production.rs`'s daily grid |
| `agent_hours` | hours covered by run blocks, with overlaps for one agent counted once; a standing agent's own work is not in it | occupancy `busy_seconds` |
| `blocked_hours` | blocked hours inside those run blocks, included in rather than subtracted from agent hours | occupancy `blocked_seconds` |
| `compliance.<framework>` | share of counted (scope, control) pairs satisfied, attested, or n/a | the selected scope's subtree aggregate (#390) |
| `open_controls.<framework>` | count of counted (scope, control) pairs still open or stale | the selected scope's subtree aggregate (#390) |
| `conformance_rate.<category>` | `conforms()/held()` (every enforced required step's newest non-self attestation passed, among runs held to at least one) over finished runs of `category`, trailing 28 days; a held run whose own failure never reached an agent (`FailKind::is_infrastructure`: an ack timeout, a run timeout, a vanished session, a dispatch that never happened) is excluded from both sides of the ratio | `Engine::attested_runs`'s finished runs and `StepAttestation`s (`factory_core::conformance`, #158) |
| `gate_fail_rate` | failed gate attestations over every gate attestation, across every category and re-verification round, trailing 28 days | `Engine::attested_runs`'s finished runs and `StepAttestation`s (`factory_core::conformance`, #158) |
| `review_reject_rate` | failed independent review decisions over all review decisions on finished runs, trailing 28 days; each step/round counts once (newest duplicate wins), excluding self-review and actors other than the frozen reviewer; missing reviews are unknown | the same L4 `AttestedRun` fact port and append-only run attestations (#158); available in Goals, Scenarios, signposts and dashboard tiles through the existing registry |
| `bench.resolve_rate.<dataset>` | the resolve rate of one configuration: the one judged last in the newest version that any configuration has finished. The value's `reason` names it, its agents and the version; an average over every model tried would say nothing about any of them | `BenchRun::judged_configurations` |
| `goal_tasks_done.<objective>.<kr>` | count of tasks labelled `goal=<objective>/<kr>` whose status is `done` | task labels, through `TaskStore` |
| `quality.<characteristic>` | share of declared quality scenarios under an ISO 25010 characteristic that are met | the selected scope's quality subtree — see "Quality attributes" |
| `reported.<source>.<metric>` | a scope's own domain data (Beleg coverage, unresolved transactions, booking lag, …), read from the JSON document the scope declared through `scope.metrics.source` | the declaring scope's own file, or its declared network dependency service over loopback (#333), read on request — see "A scope's own reported metrics" below (#278) |
| `unit_cost` | API-equivalent USD spent per run ended `done` (failed and cancelled runs' cost included), trailing 28 days | each run's measured usage (`Run.usage`, #117) |
| `tokens_per_run` | mean tokens of every type per finished run, trailing 28 days | each run's measured usage (`Run.usage`, #117) |
| `cost_week` | known API-equivalent USD spent over runs *started* (not ended), and by standing agents, in the trailing 7 days; no value if any of them in the window is unknown, cost-unknown or partial | L4 `CostReport` fact port, the same read `factory cost`, Budget and `GET /api/costs` answer from (#164) |
| `estimate_accuracy` | share of finished runs with an `original_estimate` whose terminal wall time fell inside its `[low, high]`, trailing 28 days | each run's `original_estimate` and wall time (`Run.original_estimate`, #168) |
| `estimate_accuracy.<given\|history\|table\|agent>` | the same, over the estimates from one source; `agent` is what the agent itself said when it took the work on | each run's `estimate_origin` and `agent_estimate` (#476) |
| `estimate_accuracy.direct` | the same over standing agents' own tasks, done or failed, by **working** time: waiting for an answer does not count. In no other `estimate_accuracy` | each direct run's `original_estimate` and `worked_seconds` (#476) |
| `tracked_work_share` | how much of the time standing agents worked in their own conversations belongs to a task, trailing 28 days; work of two minutes or less without one is an answer and counts on neither side, and agents with `track_work: off` are left out; those of a harness that cannot open tasks are not | the liveness record against the direct runs (#476) |
| `ready_rate` | ready decisions over every intake decision event (ready, needs-info, wontfix, split), trailing 28 days | the task journal's intake decision events (#165) |
| `needs_info_rate` | needs-info decisions over every intake decision event, trailing 28 days -- the same shared denominator as `ready_rate` | the task journal's intake decision events (#165) |
| `duplicate_rate` | wontfix decisions closed as a duplicate over every intake decision event, trailing 28 days -- an invalid or out-of-scope wontfix, and a split, count in the denominator only | the task journal's intake decision events (#165) |
| `intake_lead_time` | median (nearest rank) of a ready decision's own time minus the item's `Intake.received_at`, seconds, over items released ready, trailing 28 days | the task journal's intake decision events (#165) |
| `backup_age_hours` | hours since the newest backup snapshot | L1 Backup's own captured state (`BackupFact`, #154) |
| `backup_verified_age_days` | days since the newest verification of a snapshot still in the destination that passed | L1 Backup's own captured state (`BackupFact`, #154) |

**Direct work is in no figure about runs** (#476). Throughput, yield, fail and
rework rates, cycle times, agent and blocked hours, cost and tokens per run and
`estimate_accuracy` are about runs Factory dispatched; each definition says so.
`cost_week` and every cost report include what it used, as the standing agent's.
To look at it on its own: the two metrics above, the DIRECT WORK block of
`factory stats`, and `factory cost --direct`.

`factory metrics --scope <name> --window day|14d|90d [ids…]` and `GET
/api/metrics?ids=a,b&scope=<name>&window=day|14d|90d` select one scope plus
its descendants and one trailing interval. Both parameters are optional.
Without `scope`, scope-aware metrics cover the whole instance. Without
`window`, established defaults stay unchanged: seven days for throughput and
`cost_week` (over runs *started*, unlike the 28-day usage metrics below,
which read `ended_at`), 28 days for production ratios, operations, usage,
and the intake metrics, and 14 days for the hour metrics. An explicit window
overrides all run-backed families, the intake metrics included. Unknown
scopes and unsupported windows are errors, not empty reports.

Every definition in the response registry carries `coverage`:
`scope_aware` means it follows that subtree; `instance_wide` means it does
not. `bench.*` and `goal_tasks_done.*` are deliberately instance-wide
because neither underlying record belongs to a scope; `backup_age_hours`
and `backup_verified_age_days` (#154) are instance-wide for the same
reason L1 Backup itself is -- one instance, one destination. All other
current families are scope-aware.

`throughput_week`/`first_pass_yield`/`scrap_rate` read `production.rs`'s own
daily grid directly rather than re-deriving "finished"/"scrapped"/
"reworked" a second time — that module's own doc comment is the one place
those words are defined. Every metric is computed **lazily**, like a policy
fact: `Request::Metrics { ids, scope, window }` only touches `production`/`policy_report`/
the bench store when some asked id actually needs it, and shares each
backing read across all ids that need it (production reads each exact scope
once when it aggregates a subtree). An
id the registry has never heard of refuses the whole call (a typo should
not come back as a quiet `None`); a metric named in the registry but not
yet computable would come back as `value: None` with its reason, never an
error — none is today. `unit_cost`/`tokens_per_run` count only runs whose
usage the runtime measured start to end; an unmeasured run is left out,
never taken as free, and with none left the value is `None` with a reason.
`estimate_accuracy` follows the same rule for a run with no `original_estimate`
at all -- left out of the share, never scored as a miss. `ids` empty means every non-parameterised metric
(available or not) plus whatever the loaded goals and policy catalogues
themselves name. Two kinds of metric carry a history (`series`), one point
per UTC day. The three production-based metrics have one over the daily
grid's own 53 weeks, each point that metric's own trailing-window definition
evaluated as of that day. A `reported.*` metric has one when the scope's
document gives it a `history` (below). Either way the series' own last point
equals the metric's current value whenever there is one.
A value's `as_of` is when the data behind it is from, not when it was asked
for: `first_pass_yield`/`scrap_rate` are as of the end of the newest day in
their window that finished anything (and have no value at all, with the
reason, when nothing in their trailing 28 days finished — never an older
day's ratio), `bench.resolve_rate.<dataset>` as of
the last judged attempt of the configuration it is about. `throughput_week` stays as of now — a count
over a window ending now is a current fact even when it is zero. The intake
metrics (above) follow the same rule: as of the newest decision event
counted, never the moment asked for. `backup_age_hours`/
`backup_verified_age_days` (#154) are as of the instant L1 Backup's own
state was captured (`BackupFact.at`), read at most once per call; `None`,
with the reason, when no backup is configured, the destination cannot be
reached, no snapshot exists yet, none has ever been verified, or the newest
verification failed — never a bare `0`. This is
what lets a freshness window (a quality scenario's `max_age`) read a value
as stale at all.

**A scope's own reported metrics (`#278`).** The registry above only knows
what Factory itself records. A scope's own domain — the business-factory
`finance` scope's books, for instance — has progress no built-in metric can
see: Beleg coverage, unresolved bank transactions, booking lag. A scope
declares one *source* (a JSON file its own tooling writes, or one of its own
declared network dependency services that answers the same document —
see below) and the metrics it reports through it, beside
`policies`/`quality` in its own `.factory/config.yaml`:

```yaml
scope:
  name: finance
  metrics:
    source:
      id: finance                       # a slug, unique across the instance
      file: ../data/finance/metrics.json  # relative to this scope's own directory
    declare:
      - { id: beleg_coverage, title: Beleg coverage, unit: ratio, better: higher }
      - id: unresolved_transactions
        title: Unresolved transactions
        unit: count
        better: lower
        description: Bank transactions the import could not assign to an account. # optional
        origin: The N26 export, matched against rules.yaml                        # optional
```

`description` says what the number counts and what it leaves out, `origin`
where it is measured before the source's document carries it. The Metrics tab
shows both beside the value, the file or service only second; without them it
names just the file or service. Neither is ever required, and a missing or
blank one is no finding. In the registry (`factory metrics --json`,
`GET /api/metrics`) they are the entry's `description` and `source`.

Each declared metric reads as `reported.<source.id>.<declare[].id>` —
`reported.finance.beleg_coverage` above. `factory metrics`/`GET
/api/metrics` list every declared one with its own `title`, `unit` and
`better` (`higher`/`lower`), not a generic placeholder — `better` is never
defaulted: the registry's own pure vocabulary has no way to guess it
(unlike a built-in metric, there is no live declaration behind
`metrics::resolve` to consult), and a wrong default would mis-score a
Goals key result and point the dashboard's arrow the wrong way for a
metric like `unresolved_transactions`, where *lower* is actually better.
Every field here (`source.id`, `source.file`, `declare[].id/title/unit/
better`) is validated when the declaration is read, never at daemon
startup: a bad slug, a source id already used by another scope, a `file`
that normalizes outside the instance root or through a path component
named `secrets`, a path that is (or passes through) a symlink, a `better`
that is not `higher`/`lower`, or any of these fields simply being left out
— is a *finding*, with that one declared metric (or, for a missing `id`/
`file` on `source` itself, the whole source) left out of what the
registry answers, shown beside the response. None of this ever fails the
scope's own `.factory/config.yaml` to parse or the daemon to start: a
scope written from the example above, with a typo or an omitted field, is
a finding to go fix, not a reason the whole instance stops at its next
restart. A Goals key result bound to a `reported.*` metric is checked
against this same declared direction, not a fixed default, so
`unresolved_transactions` falling toward `0` is never flagged
`wrong_direction` the way it would be if the registry's own generic
placeholder (always `higher`) were used instead.

`file`'s own JSON, written by the scope's tooling at the end of its own
run (the first producer is `finance metrics --json`, in the
business-factory repository, not this one):

```json
{
  "as_of": "2026-10-05T09:00:00Z",
  "metrics": [
    { "id": "beleg_coverage", "value": 0.9,
      "history": [["2026-10-02", 0.82], ["2026-10-03", 0.85]] },
    { "id": "unresolved_transactions", "value": 3 },
    { "id": "booking_lag_p95_days", "value": null, "reason": "no booking date recorded before 2026-11" }
  ]
}
```

**Past values.** `history` is optional: `["YYYY-MM-DD", value]` pairs, one per
UTC day. Factory keeps no history of a reported metric itself — no table, no
cache, no sampling — so the document stays the only store, and a metric
without `history` has a value and no trend. With one, the pairs come back as
that metric's `series` in `factory metrics --json` and `GET /api/metrics`,
and the Goals tab draws them. The series ends with the current `value` on the
day of the metric's own `as_of` (above: 2026-10-05, not the day it was read);
an entry for that day or a later one gives way to it. A `null` value adds no
point and leaves the past ones standing.

Nothing in `history` can fail the document or the current value. An entry that
is not such a pair, a number too large to represent and a day after today are
skipped; the order does not matter, the last entry for a day wins, and the
newest 371 points (53 weeks) are kept. A day left out stays a gap: write no
entry, or `null`, rather than a guess. Only text that is not JSON at all still
fails the whole document, and a bare `NaN`, which Python's `json.dumps` writes
for a missing number, is not JSON. A source outside the selected subtree
returns no series, as it returns no value.

**A source read from a declared service (`#333`).** Where a scope's figures
already live in a running system — the business-factory `finance` scope's
books are in Fava, current on every request — `source` names that system
instead of a file: `service`, one of the scope's own
`dependencies.services`, and `path`, where it answers the document.

```yaml
scope:
  name: finance
  dependencies:
    services:
      - name: fava
        transport: network
        endpoints: [https://factory.<tailnet>.ts.net:8793/buchhaltung, 127.0.0.1:8793]
  metrics:
    source:
      id: finance
      service: fava                   # a declared network service of this scope
      path: /buchhaltung/extension/FactoryMetrics/metrics
    declare:
      - { id: bookings_without_beleg, title: Bookings without Beleg, unit: count, better: lower }
```

Factory reads it over **loopback only**: the service's first endpoint that
is `127.0.0.1`, `localhost` or `[::1]` with a port, written bare or as an
`http://` URL (any path of the endpoint's own is ignored; `path` names the
document). A tailnet endpoint, or any other one, is never used, wherever it
is listed; `localhost` is connected to as the loopback address itself, never
looked up. The read is one plain-HTTP `GET http://<endpoint><path>` with
`Connection: close`: about 2 seconds from connect to last byte, the same
256 KiB bound a file has, no redirect followed (a `3xx` is just a non-`2xx`),
one attempt and no retry. It happens at most once per
`metrics`/`quality`/`goals`/policy read, however many of the source's ids
that read asks for — a `compliance.<framework>` rollup inside the same read
reuses the document rather than asking again — and nothing is cached,
stored, watched or pushed: the file semantics, transposed to HTTP. The
response is exactly the document below. Factory stays domain-free; it
knows nothing about Beancount or Fava.

Each of these is a *finding*, the source kept so its declared metrics still
list, and each reads `None` with the reason — never a config load failure
and never a refused read: a `service` this scope declares no dependency
service by, a `socket` or `file` service, a service with no loopback
endpoint, `file` and `service` both given, and a missing or malformed
`path` (it must start with `/` and hold no spaces, control characters or
`#`). A timeout, a non-`2xx` status, a refused connection, a body that does
not parse and a body over the bound are read failures: `None`, with the
reason, exactly like a missing or unparsable file.

A per-metric `as_of` overrides the document's own; a value's `as_of` is
always one of these two, never the moment it was read — the same freshness
rule every other metric follows. `null` with a `reason` is a first-class
answer, never a crash and never silently `0`. Reading is **computed on
read**: the file is opened read-only, `O_NOFOLLOW` (a symlink swapped in
after validation is refused too), bounded in size, at most once per
`metrics`/`quality`/`goals`/policy request — however many of its own ids that
request asks for — and never cached, copied into a table, watched or
pushed over the observer bus. `value` is `None`, with a reason, for each of:
a source or metric id nobody declared, a missing file, a file that does
not parse or is too large, a refused or failed service read (above), an id
the document does not report, a `null` value
(the file's own `reason`, if it gave one), a non-finite number, and —
scoped reads only — a source declared by a scope outside the selected
subtree (an unscoped read sees every declaring scope). `reason` is the one
piece of free text this family carries; it is bounded in length, shown
verbatim (escaped by the renderer, the same as any other finding's text)
in the CLI and UI, and never stored. A reported metric's own `coverage` is
`scope_aware`, so `quality.<characteristic>` and a Goals key result read it
exactly like a built-in one — see "Quality attributes" below for a worked
`measure:`.

**Scoring.** A key result is scored linearly from `baseline` to `target`,
clamped to `0.0..=1.0`, whichever direction the metric actually improves —
`factory_core::goals::score`. Colour bands differ for the two OKR
disciplines *Measure What Matters* names: a **committed** key result is a
promise, green only once fully met; an **aspirational** one is a stretch,
green once it is clearly winning (`≥ 0.7`). A key result nothing has
computed yet — no metric value, no check-in — carries `score: None`, never
a manufactured `0.0`: "unscored" and "scored red" are different facts.
A percentage of a score never claims more than is true, in the UI and in
`factory goals`: short of the target it reads `>99%`, not `100%`, and with
anything reached it reads `<1%`, not `0%`. A `ratio` value follows the same
rule at one decimal (`31.7%`).

**Progress over time.** Above its objectives the Goals tab draws one chart
with a line per key result: how much of its target the value of each day had
reached, graded by the same `score`, so key results with different units
compare. The number at the end of a line is its number in the legend, which
also says since when values exist and opens the key result. Its overlay draws
the same values in the metric's own unit, from `baseline` to `target`, with
the target as a line; the pointer or the arrow keys read out each day's exact
value. The values are what is already recorded: a manual key result's
check-ins (the last one of a UTC day), and otherwise the metric's own
`series` — the three production metrics and every `reported.*` metric whose
document has a `history`. Days are placed by date. A day without a value is a
gap in the line, a day between two gaps is a dot, and a key result with no
past values says so instead of drawing a line.

**Check-ins.** A manual key result's value moves only through an
append-only check-in — `value`, `confidence` (`0..=10`), an optional note —
the same audit-trail pattern policy attestations use: recording one inserts
a row (`GoalsStore`, `crates/factory-daemon/src/goals/store.rs`), and
nothing ever revises or removes it. Refused when `kr` (`objective/kr`)
names no key result in any loaded cycle, when that key result is computed
rather than `manual: true` (its value comes from its metric, never a
check-in), when `confidence` is outside `0..=10`, or when `value` is not a
finite number. `Grant::GoalsCheckIn` (`goals.checkin`) gates it — the same
root-scope-only rule `policy.attest` follows: a check-in speaks for the
company's own goals, not for one project, so only the owner or a foreman
whose own scope *is* the instance root may record one.
`factory goals checkin <objective>/<kr> --value V --confidence C [--note
N]`, or `POST /api/goals/checkins`. `Event::GoalsChanged` publishes on
every check-in, the same as `Event::PolicyChanged` on an attestation.

**`goal=` labels.** A task serves a key result through the label
`goal=<objective>/<kr>`, following the existing `policy=` label pattern —
no new primitive. `goal_tasks_done` reads it back to count done tasks; the
agent guide names the objective and key result a task serves, when it
carries one, resolved from the goals catalogue once at dispatch.

**Scope.** `Request::Goals { scope, cycle }` narrows to objectives (and
roadmap items) whose own `scope:` is the asked scope or a descendant of it
(`Scope::path`, `Config::ancestors_of` — the same "roll up the subtree"
direction `Request::Policy`'s own scope filter runs); an objective with no
`scope:` of its own belongs to the root. `cycle` names one cycle by id
(refused if none loaded has it); left out, the current cycle (`now` inside
its `[from, to]` window) is used, or none if there isn't one right now —
every cycle still gets its own summary (id, window, status, score) either
way.

`factory goals [status] [--cycle C] [--scope S] [--json]` prints the
status view: vision/mission, the north star and its inputs, then per
objective its key results (value, target, score, band), then the roadmap
by lane, then findings. `factory goals cycles` lists every cycle on disk
with its own status and score. `GET /api/goals?scope=&cycle=` answers the
same `GoalsReport`.

## Scenarios

L6 Direction's third tab (`#100`): play out a what-if — a goal changes, a
regulation tightens, capacity drops — without ever touching the real
config. A **scenario** is an overlay, evaluated in memory against the same
policy evaluator, metric registry and goals catalogue Policy and Goals
themselves read; it never writes a scope's `.factory/config.yaml`, a real
policy catalogue, or the goals catalogue. `factory_core::scenario` (the
loader, the policy overlay, the seeded Monte Carlo forecast, the driver
tree, signposts) is pure and tested on its own; this section is what
`factory-daemon` builds on top of it, the same relationship `policies/mod.rs`
and `goals/mod.rs` have to their own pure modules.

**The catalogue.** `<root>/.factory/scenarios/<name>.yaml` — authored
content, hand-written, re-read on every request, never written by Factory,
the file's own `name` must equal its stem. See `examples/scenarios/` for
two complete ones and `crates/factory-core/src/scenario.rs` for every
field:

```yaml
# .factory/scenarios/ai-act-2027.yaml
name: ai-act-2027
title: EU AI Act applies to our agents from 2027
kind: [policy, drivers, goals, narrative]   # which sections this scenario uses
assumptions: |
  High-risk classification for the customer-facing product; human oversight
  required from the 2027 deadline.
from: 2026-09-01        # when the horizon below is measured from -- see "Staleness"
horizon: 26w             # Nd/Nh/Nw; defaults to 26 weeks
policy:                  # an overlay on each scope's own policies -- add or tighten only
  add_frameworks: [ai-act]      # a draft policy's framework (below), or a template's
  tighten: { cra/annex-i-2-1: { max_age: 14d } }
  drop_not_applicable: []       # controls whose n/a no longer holds in this scenario
drivers:                 # overrides on the built-in driver tree -- see "Drivers"
  capacity_factor: "×0.8"        # quoted: an unquoted +N/-N is a finding, not a guess
goals:                   # KR changes -- see "Goal scenarios"
  - { kr: ship-compliant/cra-open-zero, by: 2027-06-30 }
signposts:                # thresholds on registry metrics -- see "Signposts"
  - { metric: compliance.ai-act, below: 0.5, from: 2027-01-01 }
narrative:                # the qualitative workshop layer -- carried verbatim, never scored
  axes: [regulatory pressure, market demand]
  quadrant: tightening-fast
  drivers: [EU AI Act enforcement date, customer contract renewals]
  premortem: [We under-resourced human oversight and missed the deadline]
```

**Drafts.** `<root>/.factory/policies/drafts/<framework>.yaml` — a policy
(with or without a `template:`) not yet real enough for any scope, only for
a scenario's own `add_frameworks` to name. No policy loader reads
`drafts/`, so a draft never affects the real Policy tab — see
`examples/policies/drafts/ai-act.yaml`. The overlay applies per scope in
the asked subtree (#390): for each scope, `add_frameworks` adds the draft of
that name resolved as if the scope owned it — or, with no draft, every
control of the template of that name with no evidence ("what if this scope
adopted it") — unless the scope already has a real policy for the
framework, which then wins (a draft naming it too is a
`FindingKind::DraftCollidesWithReal` finding). `tighten` shortens a
control's `max_age` in the scope's own policies and never lengthens it;
`drop_not_applicable` clears an `n/a` there.

**Three layers, never mixed into one number** (`scenario.rs`'s own module
doc comment, the issue's own guardrail):

- **Exact:** the policy delta. `overlay_policies` overlays each scope's own
  resolved policies (#390); `evaluate` runs against them exactly the way the
  real Policy tab's own evaluation does — same evidence-gathering
  (`policies::Engine::dataset_level_facts`/`evidence_for_scope`, extracted
  from `policy_report` for exactly this reuse, so a scenario's overlay
  asking a check kind the baseline never needed — an `add_frameworks`
  draft, say — still gets its facts gathered lazily), same `Evidence`
  shape. Deterministic: a control is open or it is not.
- **Probabilistic:** the forecast, goal-scenario probabilities, and the
  tornado — always a p10/p50/p90 band or a ranked swing, never a single
  number, and always the same band for the same seed and inputs (see
  "Determinism").
- **Qualitative:** `narrative` — a 2×2's axes, PESTLE drivers, a
  pre-mortem — carried through verbatim. Nothing here scores or evaluates
  it; turning a pre-mortem point into a real signpost or driver override is
  an edit to the YAML, done by a person, not a computation.

**Determinism.** Every forecast and goal-probability call seeds a
from-scratch splitmix64 PRNG (`scenario::seed_from`, the first 8 bytes of
SHA-256 over the scenario's own name plus whatever it is projecting — a KR
reference, `"forecast"` — joined with a NUL separator) — never `now`, and
never `std`'s `DefaultHasher`, whose algorithm is unspecified and could
change between Rust releases. The same scenario file and the same
production history always produce the same bands.

**Throughput history.** The forecast bootstrap-samples
(Magennis's method — draw one historical week's throughput, with
replacement, per simulated week) from **26 non-overlapping weekly sums**
off `production.rs`'s own 53-week daily grid, ending today —
`THROUGHPUT_HISTORY_WEEKS`, chosen to match `Horizon::default()`'s own 26
weeks, so a scenario with no explicit `horizon:` draws from a history
exactly as long as what it projects forward. Deliberately *not* a bootstrap
sample of the `throughput_week` registry metric's own series: that series
is a *rolling* 7-day sum taken once per day, so any two points within six
days of each other share up to six of their seven days: resampling that
with replacement draws heavily autocorrelated "weeks" and understates real
week-to-week variance, producing bands that read falsely tight. A request
scoped to an ancestor still sees a descendant's own throughput:
`Engine::production`'s own scope filter is exact-match only, so
`Engine::subtree_daily` sums every scope in the asked subtree's own daily
grid, element-wise, rather than asking `production` once for the ancestor
alone.

**Baseline.** What every scenario in a report is compared against,
computed once and shared: the metric values any scenario's drivers,
signposts or goal changes reference; the driver tree's own baseline values
(a registry-backed driver's current metric value; `capacity_factor`'s
neutral `1.0`, the same default `evaluate_outcomes` itself falls back to
when a driver is absent); the current policy rollup over the asked
subtree; and a baseline forecast — `forecast_completion` over the same
throughput history, backlog = every non-terminal task in the subtree right
now, `Horizon::default()`'s 26 weeks. Chosen over a bare metric trend so it
is the *same* `Forecast` shape every scenario's own forecast carries, and a
fan chart can draw the baseline band and a scenario's band on one axis.

**Drivers.** A small, built-in tree tied to the metric registry where one
exists: `throughput_week`, `first_pass_yield`, `scrap_rate`, `rework_rate`
(registry-backed); `capacity_factor` (an assumption — no data source, a
person's own what-if); `unit_cost`, `tokens_per_run` (registry-backed since
#117; enabled when their finished-run cohort is fully measured). The throughput formula:
`effective_throughput = throughput_week × capacity_factor × first_pass_yield`.
An override is authored `×2`/`x2` (multiply), `+20%`/`-20%` (percent
change), `+5`/`-5` **quoted** (delta — YAML reads a bare `+5` as an
integer, losing whether it means a delta or an absolute assumption, so an
unquoted one is a finding, not a guess), or `=0.9` (set, the only variant
that needs no baseline). The tornado varies each driver ±20% one at a time
and ranks the effect on `effective_throughput`, weekly USD or weekly tokens.
Cost outcomes require complete measured baselines; missing outcomes carry reasons.
Driver overrides reach the forecast by scaling, not by replacing, the
throughput history: `effective_throughput` after ÷ before is the factor
every point in the history is multiplied by, so the forecast's bands keep
the real history's own week-to-week shape, just scaled.

**Backlog.** A scenario's own backlog — what its forecast has to clear —
is `newly_open` controls from its subtree-wide policy delta (one
remediation item each) plus every non-terminal task labelled
`goal=<objective>/<kr>` for one of its own `goals:` entries.
`newly_stale` is deliberately excluded: stale evidence needs refreshing,
real work, but a different kind from a from-scratch remediation, and
folding it into the same count would make "backlog" mean two different
sizes of thing at once — `newly_stale` is still visible in the delta
itself.

**Goal scenarios.** Each `goals:` entry re-scores a key result against a
changed `target` and/or `by` (whichever the entry itself sets; left
unset, the key result's own authored `target` or its cycle's own end date)
using the same scaled throughput history the scenario's own forecast uses.
Only a **count-like** key result (`KrShape::CountLike` — a `Unit::Count`
metric whose changed target is *above* the current value, a backlog to
clear) ever gets a probability; a **ratio** key result (every
`compliance.*`, `first_pass_yield`, …) has no rate model to project a
ratio's future value from a throughput history, so it always comes back
`probability: None` with a reason — never a fabricated number. A manual
key result (no bound metric) is always treated as `Ratio` for the same
reason: there is no metric id to read a direction from.

**Signposts.** A threshold (`below`/`above`, either or both) on a registry
metric, evaluated on every read against the same values the baseline
reads — `Quiet`, `Triggered`, `NotYetActive` (before its own `from`), or
`NoData`. Never itself starts, stops, or gates anything (design §8). A
triggered signpost is meant to be visible outside the Scenarios tab too —
on the dashboard, in the inbox, as an **observation**, never an automatic
consequence. L5 owns the canonical threshold evaluator and live
`SignpostFact` provider; it computes the named metrics itself. The Dashboard
and Inbox read `GET /api/signposts` directly through the people-side fact
channel, not through Operations or an L6 report. They render observations in
a separate section with no task actions and no contribution to the waiting
count. A failed read shows an availability warning, not an empty success.
The provider may reuse a successful fact for a minute while scenario-file
metadata is unchanged; errors are not cached. `ScenariosReport::triggered`
keeps its existing flattened wire projection and shares the L5 evaluator.
A signpost
names any registry metric with no scenario code of its own required to
support it -- `backup_age_hours` and `backup_verified_age_days` (`#154`,
"Policy facts and metrics" under "Backup") work exactly the same way as
`throughput_week` or `unit_cost`:
`signposts: [{ metric: backup_age_hours, above: 30 }]` reads `Triggered`
once the newest snapshot is more than 30 hours old, a scenario-authored
signpost on top of the backup job's own drills (`#156`), not a
replacement for them.

**Promote.** `factory scenario promote <name> --scope S [--agent A]`
creates one ordinary task per newly-open control in `S`'s own slice of the
scenario's policy delta, through the exact path `factory task create`/
`factory policy remediate` themselves use (`Engine::create`) — never a
second, hand-rolled door. Titled `Prepare <fw>/<id> for scenario <name>:
<control title>`, labelled both `scenario=<name>` and `policy=<fw>/<id>`,
instructions from the control's own `remediation:` text plus its missing
evidence (`policy::remediation_instructions`, the same text `policy
remediate` itself writes). Skips — never refuses — a control that already
has a non-terminal task carrying that `policy=` label in `S`: a promote
names many controls at once, and one of them already having an open task
is the ordinary case, not a mistake to stop the whole action over. Needs
`task.create` in `S`, the exact reach rule `factory task create` itself is
checked against. `POST /api/scenarios/promote` answers
`{"kind":"scenario_promote","result":{scenario,scope,created,skipped}}`.

**What-if.** `POST /api/scenarios/whatif` (`{scope?, scenario?, drivers}`)
recomputes driver outcomes, the tornado and the forecast with slider
overrides applied server-side — pure and read-only, meant for a driver
panel to call on every slider change, debounced client-side. Layering: the
named scenario's own `drivers:` overrides (none, with `scenario` absent),
then the request's own `drivers` on top, request wins driver by driver, so
a slider can override one driver a scenario also names without resending
its other overrides. Each entry parses with the same authored syntax
(`×2`, `+20%`, `+5`, `=0.9`); a value that does not parse is refused
outright (typed input from a live request, not an authored file `load`
can leave partly wrong and still serve the rest of). Backlog: with
`scenario` named, the same subtree-wide policy-delta and goal-task backlog
the report itself computes for that scenario, over the asked scope subtree
(the whole instance when `scope` is absent) — which means this endpoint recomputes
the policy delta on every call even though backlog genuinely does not
depend on which driver moved; the UI is expected to debounce rather than
this pretending backlog is free. With no `scenario` at all, backlog is
`0.0` and the forecast is honestly a bare throughput projection with
nothing to clear.

**Never writes config.** `factory scenarios`, `factory scenario show` and
`POST /api/scenarios/whatif` are fully read-only. `factory scenario
promote` writes ordinary tasks and nothing else — never a scope's own
`.factory/config.yaml`, never a scenario file, never a real policy
catalogue. A scenario is data a person authored and Factory only ever
reads; turning one into real work is always the one explicit,
owner/agent-driven `promote` action (design §8).

`factory scenario [list] [--scope S] [--json]` prints the board: the
baseline (forecast, policy rollup), one summary line per scenario
(backlog, forecast, triggered signposts), every currently triggered
signpost, then findings. `factory scenario show <name> [--scope S]
[--json]` is one scenario's full detail: forecast, drivers (baseline vs.
overridden, outcomes, tornado), policy delta (subtree and per scope), goal
scenarios, signposts. `GET /api/scenarios?scope=` answers the same
`ScenariosReport` both read from.

## Quality attributes

L5 Improvement's third tab (`#107`): which qualities matter for each scope,
how much, what they trade off against, and whether they are being met —
**measured, never claimed**. Goals say where the company is heading and
Policy which external rules it follows; quality attributes say how *good*
the thing has to be on the way. `factory_core::quality` (the compiled-in
ISO/IEC 25010:2023 catalogue plus the ISO/IEC 25059 AI pack, the profile
loader, the add-or-tighten merge and the evaluator) is pure and tested on
its own; this section is what `factory-daemon` builds on top of it.

**Profiles.** `<root>/.factory/quality/<profile>.yaml` — authored content,
hand-written, re-read on every request, never written by Factory; the file
stem is the profile's id. A profile is an ATAM utility tree: at most seven
attributes, each an ISO 25010 id (`characteristic` or
`characteristic.sub-characteristic`) ranked for importance and difficulty
as H/M/L only, each with SEI six-part scenarios. See `examples/quality/`
for two and `crates/factory-core/src/quality.rs` for every field:

```yaml
# .factory/quality/daemon-service.yaml
attributes:
  - id: reliability.recoverability
    importance: H                    # H | M | L -- never finer
    difficulty: M
    scenarios:
      - id: daemon-restart
        kind: usage                  # usage | change
        source: launchd
        stimulus: daemon restarted while 3 runs are active
        artifact: factory-daemon
        environment: normal operation
        response: runs resume reporting; no run is lost or double-dispatched
        measure:                     # the response measure; without one, a draft
          metric: fail_rate          # continual: a registry metric and a threshold
          below: 0.05                # above/below, inclusive; both is a band
          max_age: 7d                # how old the value may be before it reads stale
  - id: maintainability.modifiability
    importance: H
    difficulty: H
    scenarios:
      - id: agent-diff-health
        measure: { check: task, task: quality-gate, max_age: 7d }   # triggered: a Policy check, as a catalogue writes it
tradeoffs:
  - between: [security.confidentiality, performance-efficiency.time-behaviour]
    point: every agent runs in a sandbox; start-up cost accepted
    decision: knowledge/adr-sandbox.md
```

**Declaration.** The instance root's top-level `quality: [profile, …]`
applies everywhere; a scope's own `scope.quality: [profile, …]` adds
profiles for itself and every scope below it by path
(`Config::quality_chain_for_scope`, ancestry by `Scope.path`, never by
name). Down the chain a descendant may only **add** (attributes,
scenarios) or **tighten** (raise importance, raise `above`, lower `below`,
shorten `max_age`); anything looser is a finding and the inherited value is
kept. A scope whose chain binds nothing is left out of the report: an
undeclared attribute is "not a stated concern", never "failing".

**Statuses.** Each scenario is `met`, `not_met`, `stale`, `no_data` or
`draft`; an attribute is the **worst** of its scenarios. There is no score
anywhere — per scope or company-wide — because an average is how a failing
H attribute hides behind three green L ones.

- A **metric** measure reads the metric registry (the same
  `Engine::metrics` Goals and Scenarios read). An unknown or unavailable
  metric (`unit_cost`) is `no_data` with the registry's reason; a value
  whose `as_of` is older than `max_age` is `stale`, never green.
- A **check** measure is judged by `policy::evaluate` itself, as a
  one-control catalogue, on evidence gathered by the Policy tab's own
  `dataset_level_facts`/`evidence_for_scope` — lazily, only for the check
  kinds some scenario asks. `task`/`workflow` name one in the evaluated
  scope; a name that matches more than one is an `ambiguous_check_target`
  finding. "Never gathered" and "nothing finished yet" are `no_data`, not
  `not_met`.
- An **`attestation`** check is `no_data`, with the reason. The attestation
  store keys a row by a policy `ControlRef` it parses back on every read,
  and a quality scenario's `quality/<attribute>/<scenario>` does not parse,
  so there is no honest way to record one yet. Measure such a scenario
  with a task, workflow or gate check instead.
- A measure naming a `quality.*` metric is a `self_referential_metric`
  finding and always `no_data`: it would be computed from the scenario
  being judged.

**A reported metric as a measure (`#278`).** A scope's own
`reported.<source>.<metric>` reads exactly like any other registry metric —
there is no special case in `evaluate_metric` for it:

```yaml
# .factory/quality/finance-buecher.yaml, scope `finance`
attributes:
  - id: functional-suitability.functional-completeness
    importance: H
    difficulty: M
    scenarios:
      - id: beleg-coverage
        measure: { metric: reported.finance.beleg_coverage, above: 0.98, max_age: 35d }
```

`met`/`not_met`/`stale`/`no_data` follow the same rule as a built-in
metric: no value yet (the scope's own tooling has not written the file, or
has not reported that id) is `no_data`; a value older than `max_age` is
`stale`, never green; `0.98` is inclusive. A Goals key result reads the
same id through the same metric read, with `metric:
reported.<source>.<metric>` in place of a built-in name.

**`quality.<characteristic>`.** The registry's own metric for a Goals key
result or a Scenario signpost to target: of every declared scenario under
one ISO 25010 characteristic, counted once per scope it applies in across
the whole instance, the share that is `met`. Drafts and `no_data` count
against it — declared but not shown to be met is not met. `None`, with the
reason, when nothing is declared under it (that is not "all met").
Company-wide only: a scope name may hold `/`, which a metric id segment
cannot, so there is no per-scope parameter. `Engine::metrics` computes the
metrics a quality evaluation reads in the same pass as the ones it was
asked for, so `production`/`policy_report` are read once per call and
nothing loops; if the quality evaluation fails, only the `quality.*` values
come back `None` with the error as reason — a dashboard or Goals read never
fails over it, and never publishes `quality_changed`.

**The agent guide.** A task's run is told its scope's H-importance
attributes, one line each: every scenario's measure in words, and a status
word (`not met`, `stale`, `no data`) only when it is not met — never a value
or a time, so the guide stays byte-for-byte the same from one dispatch to
the next while nothing moved. Judged once at dispatch, like the policy
frameworks line, and reused for 60 seconds per scope while the profiles'
fingerprint holds — single-flight, so a burst of dispatches into one scope
judges it once. A scope with nothing ranked H gets no block at all, and a
profile that cannot be read never stops a dispatch (a failure is never
cached). A standing agent's
guide carries no block: it is written once for the agent's whole life, and
any status in it would soon be stale.

**Remediation.** `factory quality remediate <attribute>/<scenario> --scope
S [--agent A]` (or `POST /api/quality/remediate`, `{scope, attribute,
scenario, agent?}`) creates an ordinary task through the exact path `factory
task create`/`policy remediate` use, labelled
`quality=<scope>/<attribute>/<scenario>`, with the scenario's six parts, its
measure and why it is not met as instructions. It needs `task.create` in
`S`. It is refused for a `met` scenario, for a `draft` (with no measure
there is no gap, only a measure to write), and for a `no_data` scenario no
task could ever give data to — an `attestation` check, or a `quality.*`,
unknown or unavailable metric — where the fix is an edit to the profile.
Checking for an open task and creating one are not atomic, the same as
`policy remediate`: two calls racing can both create. When a non-terminal task with
that label is already open in `S`, that task comes back with `created:
false` and nothing new is made (`#98`); the report's `open_tasks` names it
per scenario so a reader can show it up front.

**`quality_changed`.** Goals and Policy publish their events on their own
writes; quality has none (a remediation task already fires `TaskCreated`),
and nothing in Factory watches files. So every report fingerprints the
profiles and every scope's chain it loaded, and publishes
`Event::QualityChanged` when that moved since the last read — the issue's
"on the next read". Only a successful `Request::Quality` records it, under
one lock with the comparison, and a read that loaded its profiles earlier
than the recorded one never overwrites it. The first read after a start
publishes nothing.
Evidence changing (a fitness-function task finishing) is not this event;
it arrives as `RunUpdated`.

**Enforces nothing.** A quality attribute starts, stops and blocks nothing
(design §8). Whether a fitness function gates a workflow is that
workflow's business.

`factory quality [status] [--scope S] [--json]` prints one line per scope
and attribute — (importance, difficulty) and its rollup. `factory quality
scope <name>` is one scope's whole tree: every scenario with its measure,
status, reasons and any open remediation task, then its trade-offs.
`factory quality findings [--scope S]` lists what is wrong with the
profiles or the chains that bind them. `GET /api/quality?scope=` answers
the `QualityReport` all three read from: per scope, its evaluated tree and
open tasks; the findings; the nine-characteristic catalogue (every column a
heatmap draws); and the history of any metric a scenario reads, for a
sparkline.

## Suggestions

L5 Improvement's fourth tab (`#275`): what an agent *suffers* on the way to
done, failed or blocked -- a blocked web call, a missing grant, secret, tool
or dependency; stale or misleading documentation; task instructions or a
spec that sent it the wrong way; a workflow, gate or intake step that asked
for the impossible or the pointless -- collected rather than lost in a
transcript nobody reads.

**Filing needs no grant.** `factory task suggest <task> --kind
capability|docs|spec|process|entity|other --target "<what should change>"
--summary "<one line>" [--detail "<more>"] [--wasted-tokens <n>]`, run any
number of times during an active run, authenticated the same way `report`
is -- by the run token, checked by `Engine::check_run_token` exactly as
`report`'s own belt-and-suspenders check is. It is the one write in this
whole area that needs no grant: triager (which never holds `task.report`
either) can still use it, and so could a role an instance wrote with an
empty `grants:` list. Factory fills in the run, task, scope, agent, harness,
the harness's own session id and the run's usage so far itself; the agent
states only `kind`, `target`, `summary`, `detail` and `wasted-tokens`. A
suggestion never contains a secret -- the contract and the guide both say
so, and Factory does not redact, because there is nothing here to redact.
Filing is not a substitute for `--status blocked` when the agent genuinely
cannot continue, and it is not the filing agent's to act on: see "The
improvement agent" below.

**L5 owns the store.** `factory_assurance::suggestion` is the domain model
and state machine; `suggestion_store.rs` keeps one row per suggestion, its
whole history (who, when, what) embedded and append-only -- nothing is ever
deleted. A suggestion's state only ever moves forward: `open` to `tasked`,
`dismissed` or `done`; `tasked` on to `dismissed` or `done` too; `dismissed`
and `done` are both terminal.

**Listing and grouping.** `factory suggestion list [--scope S] [--kind K]
[--target T] [--state S]` and `GET /api/suggestions?scope=&kind=&target=&state=`
answer the same report: every matching suggestion, newest first, folded by
target with a count, how many are still open, and the summed claimed tokens
and recorded cost -- "web access to X blocked" reported by ten runs reads as
one line, not ten, which is the prioritisation signal. `factory suggestion
show <id>` prints one in full, history included.

**The improvement agent.** Nothing here ever becomes work on its own
(`#275`'s "Factory never creates a task from a suggestion"). A person
presses "Create improvement task" in the Suggestions tab, or runs `factory
suggestion task --id <id> [--id <id> ...]` (one suggestion, or a whole
group's ids) -- the only door. It creates one task through L5's existing
adjacent L4 creation port (`factory_assurance::remediation::Service`, the
same one `quality remediate` and `policy remediate` use), linked back to
every named suggestion, and addressed to a dedicated, Business-Factory-wide
improvement agent in the *root* scope -- never the project agent that
complained, which cannot reach what the complaint is usually about (sandbox
policy, roles, the secrets catalogue, docs, specs, workflows). An instance
declares that agent the ordinary way, as a standing agent in the root
scope's own `agents:`, and names it in the root config's `daemon:` block:

```yaml
daemon:
  improvement_agent: improver   # must match a standing agent declared below
agents:
  - name: improver
    harness: pi
    lifetime: permanent
    role: foreman                # needs whatever grants fixing the complaint takes
```

With no `daemon.improvement_agent` set, or one naming an agent the root
scope does not declare, `suggestion task` refuses clearly, naming the
field -- it never silently falls back to the complaining agent's own scope.

**Dismiss and done.** `factory suggestion dismiss <id> --reason "..."` and
`factory suggestion done <id>` (`POST /api/suggestions/{id}/dismiss` and
`.../done`) move a suggestion to a terminal state; both are refused, saying
so, once it has already reached one. Closing the improvement task itself
(`factory task close`/`reopen`) takes `task.close` too, and although the
task lives in the root scope, an agent outside it may do so when every
suggestion tasked into that task is in its reach (`#365`) -- so the agent
that answered the suggestions can also close the task. A group that
includes a suggestion from a scope the agent cannot reach, or a task no
suggestion is tied to any more (one tasked again elsewhere moves its tie),
stays a person's to close.

**Ask the agent.** Because a suggestion records the agent and its harness
session, `factory suggestion ask <id> "<question>"`
(`POST /api/suggestions/{id}/ask`) lets a person ask a follow-up straight
from it. Factory starts a continuation run of the originating task that
resumes the recorded session with the question -- the same resumption
`factory task run --continue` uses (`#178`), down to the same
`resolve_continue` check -- and the answer is recorded on the suggestion
once that run reports. Refused outright, never silently falling back to a
fresh conversation, when the task has a run in progress or the harness
cannot resume (no session recorded, the adapter declares no resume, the
previous session is not confirmed gone).

## Metrics

L5 Improvement's fifth tab (`#333`): the numbers themselves. Whether a
control holds, a key result is on track or a quality scenario is met is
more and more often a metric; this is the one page that shows, for the
selected scope, which metrics it is measured by, what each reads now, how
fresh that is, where it comes from, and who reads it. The measuring is L5's;
L6 only judges against it.

For the selected scope and everything below it, the tab lists every metric
read by an applicable policy control's `check: metric`, by a quality measure
bound in that subtree, or — when the selection is the instance root, whose
goals they are — by a key result of the current cycle, plus every
`reported.*` metric a scope in it declares in `scope.metrics`. The instance
root also lists how the messages to the owner went, while there is an outbox
(see "Whether it works"). A scope
nothing measures lists nothing; one with two such metrics lists exactly two
rows. With every scope selected in the rail, the tab lists the scope that
sits on the instance root. Each row shows:

- the id, title, unit and `better`;
- the value, or `None` with its reason;
- `as_of`, and freshness against the strictest (shortest) `max_age` any of
  its consumers holds it to — `fresh`, `stale`, `no data`, or `no max_age`
  when no consumer gives one;
- the **source**: built-in, or reported — the file path, or the dependency
  service and the loopback endpoint it is read from, linked to that
  service's row on L2 Dependencies (a refused service source names the
  service and why);
- **used by**: each consumer — a control (`gobd/belegprinzip @ finance`),
  a quality scenario (`<attribute>/<scenario>`), a key result
  (`<objective>/<kr>`) — with *met*, *not met*, *stale* or *no data*
  against that consumer's own bounds, through the same `judge_metric` the
  consumer's own tab uses. A quality measure with no finite threshold is
  *draft*, as on the Quality tab; a control reads a `reported.*` value the
  way the Policy tab does, `None` when the source is declared outside the
  control's own scope; a key result is met once it reaches `target` from
  `baseline`'s side. The list names the first three, the worst verdict first
  and each linked to its own page; the metric's overlay has all of them.

`GET /api/metrics?scope=<s>` with no `ids`, and `factory metrics --scope
<s>` with none, answer the same listing: the usual `values`, `registry` and
`findings`, plus `rows` — per metric its `source`, `freshness`, `max_age`
and `consumers`. With `ids`, or with no scope, the answer is what it always
was and carries no `rows`. Every value comes from one ordinary metrics read,
so a service-backed source is asked once per listing. No poll: the tab
reloads when it is shown and when the rail selection changes.
## Scope pages

What a scope's agents produce for a person to look at (`#343`): an HTML page
the scope declares, its agents publish at runtime, and Factory shows under the
scope -- the **Pages** view under Overview -- and as a dashboard tile.
No daemon rebuild and no UI release: a new version is on screen the next time
the view reads.

```yaml
# a scope's .factory/config.yaml
scope:
  name: conferenz-radar
  pages:
    - name: conference-radar      # lowercase letters, digits and -
      title: Konferenz-Radar      # optional; the name when left out
      max_bytes: 20MB             # optional, default 20MB; bytes, or KB/MB/GB, KiB/MiB/GiB
      keep: 10                    # optional, default 10: versions kept for rollback
  dashboard:
    tiles:
      - { page: conference-radar, size: xl }
```

```sh
# inside a run: FACTORY_TOKEN says which run and scope this is
factory page publish conference-radar \
  --title "Konferenz-Radar" \
  --file out/conference-radar-page.html \
  --data data/ingo-conference-radar.json     # optional, handed to the page
factory page list [--scope <scope>]           # declared pages and what is shown
factory page show conference-radar --scope conferenz-radar
factory page rollback conference-radar --scope conferenz-radar --version 3f2a1b9
```

**A page is a plugin of kind `page`.** Unlike the `agent` and `task` kinds
(see "Writing a plugin") it has no process and no manifest: it is declared by
its scope's `pages:` and its content is supplied at runtime. A declared page
with nothing published yet shows "not published yet" with the declaring scope.
A scope's `pages:` is its own -- it is not inherited down the tree -- and is
checked at load: a name that is not a slug, the same name twice, `max_bytes`
outside 1 byte to 32 MiB or `keep` outside 1 to 100 stops startup with the
scope and the entry named.

**Publishing** is one command, `Request::PagePublish`, with one handler for
every way in: `factory page publish` over the socket, `POST /api/rpc` from a
sandboxed run (`#218`) and `POST /api/pages/publish` all reach
`Engine::handle`, so `access.rs` checks the caller before the handler runs.
It needs the `page.publish` grant (`worker` and `foreman` hold it). An agent
publishes only its own scope's pages -- `--scope` left out is that scope, and
a worker publishes only from a run of its own; the owner may publish any
scope's declared page and has to name the scope. The handler refuses, with the
reason and with nothing stored:

- a page the scope does not declare (the message lists what it does declare);
- a page over its `max_bytes`, the HTML and the `--data` together;
- a page whose markup loads something its CSP would block -- a `<script src>`,
  a linked stylesheet, an image, font or CSS `url()` that is not a `data:` URI,
  a frame, an object, `<base>`, a meta refresh, a WebRTC peer connection (which
  no CSP governs). Each finding is listed with its line. This is a preflight of
  the markup, never a substitute for the CSP itself: what a script builds at
  runtime is still refused in the browser.

Every publish from a run is journaled on that run (`page_published`: scope,
page, version, size and sha256).

**Storage.** L4 owns the page store. A version is content-addressed under the
instance's own `.factory/pages/<scope>/<name>/<sha256>/` -- `page.html`,
`data.json` when there is data, `version.json` with who published it, when,
from which run -- never inside the scope's directory, so publishing never
changes a scope's source. A scope name is one percent-encoded directory, so
`a/b`'s pages can never be mistaken for scope `a`'s. The address covers the
HTML and the data, so new data is a new version; the same content again is the
same version, made current. A `current` file names the version shown: a
publish points it at the new one, a rollback at an older one, and either holds
across a restart because it is a file. The newest `keep` versions are kept and
the rest removed -- never the current one, however old. Published versions are
run output, not authored content, so an instance backup's catalogue (see
"Backup") does not copy `.factory/pages/`; the next publish makes a page again.
What is declared and
published is the live L0 fact `ScopePageFact` ("pages of scope S, the version
shown and every version kept"), read on every request; the Pages view, the
dashboard and the CLI read it over the interface and never touch
`.factory/pages/` themselves.

**Isolation.** A page is agent-authored HTML, so it never becomes part of the
UI's own document:

- It is served from its own path, `GET /pages/<scope>/<name>[?v=<sha256>]`,
  with its own Content-Security-Policy: `default-src 'none'; script-src
  'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src
  data:; connect-src 'none'; frame-ancestors 'self'; base-uri 'none';
  form-action 'none'; sandbox allow-scripts` -- plus `nosniff`,
  `Referrer-Policy: no-referrer`, `X-DNS-Prefetch-Control: off` and
  `no-store`. The `sandbox` directive means even a page opened on its own,
  outside the UI, runs in an opaque origin.
- The UI shows it in `<iframe sandbox="allow-scripts">` and nothing more --
  never `allow-same-origin`, forms, popups or top navigation. Its scripts run,
  in an opaque origin: they cannot read the UI's `localStorage` or cookies,
  cannot call `/api/*` as the person looking, and make no network request at
  all; everything a page shows is inline or a `data:` URI.
- The UI itself now has a baseline CSP too: scripts and frames only from
  itself (`script-src 'self'`, `frame-src 'self'`; the theme script moved out
  of `index.html` into `ui/js/theme-boot.js` for it), styles from itself and
  inline, the IBM Plex fonts from Google, sockets back to the host it was
  loaded from, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'self'`.

`crates/factory-daemon/tests/pages_e2e.rs` proves these in a real browser when
Google Chrome is installed: a probe page shown in the UI's Pages view tries the
UI's storage and document, `/api/*` (reads, and a `POST` that would create a
task), `fetch`, XHR, `sendBeacon`, WebSocket, EventSource, images, scripts, CSS,
prefetch, a popup and top-level navigation, and every one is refused, with no
request reaching a canary server; the same probe served plainly outside the
sandbox reaches both, so the test cannot pass by probing nothing. What it
does not prove away, and what is true of browsers rather than of Factory: a
frame may navigate *itself*. To another origin that is refused by the UI's
`frame-src 'self'`, though Chrome may open (and drop) a bare TCP connection to
the target before it checks -- no request is sent. To the UI's own origin it
is a plain `GET`, which changes nothing and whose answer the page can no
longer read. Links in a page therefore do not open anything; show a URL as
text.

**Data.** `--data` is any JSON document, stored with the version and counted
toward `max_bytes`. The page never fetches it: once the frame has loaded, the
UI posts it in, and posts it again whenever the page asks --

```js
// what the UI posts into the frame
{ type: "factory:page-data", scope, name, version, data /* or null */, theme /* "foundry-dark" | "foundry-light" */ }
// what a page may post to ask for it -- the only message the UI answers
window.parent.postMessage({ type: "factory:page-ready" }, "*");
```

so a page template can re-render from fresh data without being republished.
`GET /api/pages/data?scope=&name=&version=` is where the UI reads it.

**In the UI.** The **Pages** view (Overview row) lists the pages of the
selected scope and the scopes below it -- title, version, published when and
by whom -- and opens one full width, with its version history: preview any
kept version, or **Show this version** to roll back (`POST
/api/pages/rollback`; `page.publish` with `scope` reach for an agent). A
dashboard tile `{ page: <name>, size: <s|m|l|xl> }` shows the same frame; see
"Dashboard configuration" below for how the name resolves. A dashboard redraw
leaves a page frame that is still showing the same version alone, so what a
person did in it survives the page's own refreshes.

**Reference page.** `examples/pages/conference-radar.html` with
`examples/pages/conference-radar.json` -- invented conferences only -- is a
month calendar and six-month roadmap of CFP deadlines and events, a world map
drawn as inline SVG, and a filterable, sortable table, all under the CSP above
and re-rendered from the posted data. The tests publish it from a `shell` run
and check it renders on the dashboard with its data.

## Intake

L4 Process's second tab (`#119`), next to Tasks: the inbound quality gate
before anything becomes a task. An item arrives as a task held in
`TaskStatus::Intake` — no run, not on any board a scope works from — and is
triaged against seven built-in readiness axes (scope, specification,
verifiability, observability, context, independence, reversibility), each
pass or fail with one sentence of evidence; a category; a priority from
impact × urgency; a range estimate from a complexity level (1–10); and a
route to a scope and, optionally, a workflow. `factory_core::intake` is pure
— no store, no clock but the one passed in — and `factory-daemon/src/intake.rs`
owns the transitions: receive, triage, assess, decide (`ready`, `needs-info`,
`split`, or `wontfix` with a verified reason).

**GitHub receipt and decomposition (`#180`).** A scope whose `git` is a
GitHub remote polls open issues carrying the explicit `factory:intake` label.
Title, body and comments are copied into one Intake item. While that item is
still in Intake, later edits synchronize; a changed issue in `needs-info`
returns to Received for triage. Once released, Factory is canonical and the
GitHub issue is only an outbound mirror. The source keeps repository, issue
number and GitHub's stable external id as well as the public URL, so a renamed
repository does not create a second item; older URL-only rows are upgraded on
their next poll.

The daemon first probes one fixed labelled-issues REST URL with its ETag.
`304 Not Modified` ends that repository's poll without the heavier
comment-rich read; a changed ETag triggers the full synchronization. This is
deliberately polling rather than a webhook: a local daemon needs no public
endpoint.

An assessment may include two to eight `split` parts. The original shape is
still a proposal for the manual `intake decide <id> split` fallback. A plan
whose parts also provide `owns`, `interface`, and `estimate_seconds` is
executable: `intake assess --decide` validates standalone instructions and
acceptance, an acyclic graph, estimates, and disjoint ownership between
parallel parts. A valid automatic plan starts one generated workflow run,
without another approval stop. Its `expand` node materializes ordinary child
tasks carrying real `parent_task_id`, `decomposition_part`, and task-id
`depends_on` fields; labels are only a compatibility mirror. Root tasks start
immediately. Successors appear scheduled and are dispatched only after their
prerequisites have completed and been merged; their prompts receive each
prerequisite's result as upstream output. The normal L3 session limit still
bounds dispatch. A failed or missing prerequisite never silently releases a
child. Automatic plans are one level deep and do not create GitHub child
issues.

Without `routing.workflow`, each part is one task. With it, an executable
plan names a **part workflow** (`#235`) that every part runs through -- for
example `workflows/epic-part.yaml`: implement, then an independent review that
can send the work back up to five times, inside that part only. Factory copies
the part workflow once per part into the same generated run, so a part is
reviewed before the integrator merges it. The assessment is refused when the
named workflow breaks the part-workflow contract, or when it gives
`routing.inputs`: Factory fills each copy with the part's own values.
`routing.agents` picks an agent per step of the template, for every part. The
decision records which template was used (`decision.part_workflow`), and the
release result names it. A part workflow never runs as itself: an item that is
not a plan cannot be routed to one, and `intake decide <id> ready` refuses a
plan whose route is one, since releasing it as one item would drop the plan.
Expand it with `intake assess --decide` instead. The contract, the reserved inputs and the per-part
integration rule are described under [Workflows](#dynamic-expansion-and-integration-180).

For a GitHub item, Factory fetches `origin/main` once and creates
`factory/issue-<number>`. Each runnable child branches from that integration
ref as it then stands. The workflow's single-writer integrator merges clean,
committed child branches in dependency order -- a part once its last step is
done, from the branch of the step that did the work; a conflict returns only
that part, with concrete rework feedback. After all merges, every part's acceptance
command runs again in the combined worktree. A failed combined check likewise
returns its owning part, up to the expand node's rework limit. On success the
integrator pushes without force and opens one PR to `main`, whose body lists
the internal parts and closes the source issue. Factory never merges, approves
or enables auto-merge on that PR. It records the PR and terminal outcome before
asking the workspace owner to release child and integration worktrees. Dirty,
ignored or unpushed results are retained and journaled, without turning a valid
handoff into a failed workflow; a local-only integration stays until backed up.

**Per-scope definitions of ready (`#169`).** The seven axes are fixed —
compiled in, never removed — but a scope can add its own checks on top of
them, and tighten two of the built-in rules, the same add-or-tighten,
authored-content pattern `quality.rs` uses for quality profiles. See
`crates/factory-core/src/ready.rs` for every field; its module doc records
the one deviation from the issue that first asked for this (below).

- **Files.** `<root>/.factory/intake/ready.yaml` is the root layer: it
  applies to every scope automatically, with no list to bind it — the one
  way this differs from quality's top-level `quality: […]`. Every other
  file, `<root>/.factory/intake/<name>.yaml`, is bound by a nested scope's
  own `scope.intake: [name, …]` for itself and every scope below it by path
  (`Config::intake_chain_for_scope`, ancestry by `Scope.path`, resolved
  root-first — a sibling never inherits, and the instance root's own scope
  entry refuses `scope.intake` outright, since it has no list of its own to
  move a binding to).
- **Schema.**

  ```yaml
  # .factory/intake/security.yaml
  checks:
    - id: threat-model                 # slug; an addition to the seven built-in axes
      pass_condition: "A security-relevant change names its threat model."
      categories: [security-report]    # optional; absent means every category
  max_complexity: 6                    # 1-8, default 8; complexity 9-10 always needs info
  observability_tolerance: low         # medium (default) | low | none
  ```

- **Add or tighten only.** Checks are combined by `id`, first-declared
  order down the chain (a file bound at two layers folds once, at the
  higher one). A descendant redeclaring an inherited check may only widen
  its `categories` (absent is already the widest — every category);
  `max_complexity` and `observability_tolerance` take the stricter of every
  declared value. Anything looser — a narrower `categories`, a higher
  `max_complexity`, a more permissive tolerance — is a finding, and the
  inherited value is kept, never silently loosened.
- **Fail closed.** A file that does not parse, or a name a `scope.intake`
  binds with no file behind it, is never a silent fallback to what an
  ancestor declared: it is a visible finding, and every assessment routed
  to that scope gets its own blocker — "definition of ready for `<scope>`
  could not be read: …" — so the verdict is needs-info until it is fixed. A
  broken nearer file can therefore never weaken inherited readiness without
  anyone seeing it. With no `ready.yaml` and no bindings anywhere, the
  effective definition is exactly today's seven axes, unchanged.
- **Enforcement.** `Assessment` gains a `checks: Vec<CheckResult>`
  (serde-defaulted, so an assessment made before this feature still
  deserialises and validates). `validate` requires exactly one evidenced
  result for every check the routed scope's effective definition applies to
  the assessment's own category, and refuses an unknown or inapplicable id.
  `evaluate` blocks on a failed applicable check, on complexity over the
  scope's own `max_complexity` (independently of the fixed 9-10 rule), and
  on a failed Observability axis whose cost the scope's own tolerance does
  not cover — `medium` (the default) tolerates low or medium cost exactly
  as intake always has; `low` only low; `none` tolerates nothing.
- **Surfaces.** The triage run's instructions list the item's own scope's
  extra checks and limits, and extend the submitted JSON's shape with
  `checks`. `IntakeBoard`'s routes each carry their scope's effective
  definition and findings (`board.axes` itself stays the seven built-in
  axes) — the assess dialog renders the extra checks against the routed
  scope, and `factory intake` / `factory intake list --scope` prints them.
  Every one of these re-reads `.factory/intake/` fresh on each request, the
  same no-cache rule quality and policies follow.
- **Backup.** `.factory/intake/` is authored content, copied whole in every
  snapshot and parsed (never enforced) by `factory backup verify`, which
  warns — never fails the backup — on a file it cannot read.
- **Deviation from the issue text.** The issue names one file,
  `.factory/intake/ready.yaml`, as if it were a scope's own. Two rules argue
  against that literal reading — AGENTS.md's "a scope owns only its
  `.factory/config.yaml`", and `backup::AUTHORED`, which only ever walks
  paths under the instance root — so every definition lives under the
  instance root instead, exactly as quality profiles do, and a nested scope
  opts in with a name rather than a path. (Policies are the one later
  exception, `#390`: a policy is a scope's own commitment, so it lives in
  that scope's `.factory/policies/` and backups take it from there.)

`factory intake [--scope S]` (or `factory intake list --scope S`) prints the
board: every open item by column, the routes it can go to, and — since
`#169` — each route's own extra checks, limits and findings. `factory intake
show <id>` is one item's whole record. `POST /api/intake/<id>/assess` is
where `validate` and `evaluate` are enforced; `GET /api/intake` answers the
`IntakeBoard` the UI and the CLI both read.

**Reference-class estimates and measured accuracy (`#168`).** An assessment's
range is `ir:triage`'s fixed complexity table (1–2: 15–45m, … 7–8: 2.5–5h) by
default, but Factory replaces it with measured evidence when enough exists —
completed work in the *same exact canonical scope* (never a subtree, so one
project never trains another's estimate) and the *same effective category*.

- **The sample.** `Done` tasks whose runs are all terminal, whose last run
  ended in the trailing 90 days, that are not themselves a triage
  bookkeeping task (`intake-triage`) and that have at least one run. A
  task's time is the sum of its runs' wall seconds (the same total `#117`'s
  task comparison measures); its cost is the sum of its runs' final
  measured cost, and only when every run has one — one run with an
  unmeasured or partial reading makes the whole task's cost unknown, never
  zero.
- **Harness narrowing.** The routed agent's own class (scope + category +
  agent) is used instead of scope + category alone, but only when that
  narrower class by itself has at least 5 samples; otherwise the agent is
  not counted as evidence and the wider class is used.
- **Percentiles.** At least 5 samples gives nearest-rank p10/p50/p90, for
  time and, independently (its own sample count), for cost. Fewer gives an
  explicit "insufficient evidence (n of 5)" rather than a guess.
- **Precedence.** The assessor's own range (still only with a named driver
  in the summary) beats the reference class, which beats the complexity
  table. `Triage.estimate_basis` records which one applied — source, scope,
  category, the agent when it narrowed the class, the window, the sample
  counts and percentiles, and the fallback reason — and is what the intake
  card, `factory intake show` and the `triage_verdict` journal entry read to
  say, for example, "p10–p90 of 12 completed bugfix tasks in factory, last
  90 days" or "complexity table: 2 of 5 samples". `intake::Estimate` itself
  gained an optional `expected_seconds` (the explained projection — a
  reference class's p50, or an assessor's own — as opposed to the plain
  average `midpoint()` falls back to without one) and an optional `cost`
  range; both are serde-defaulted, so a `Triage` from before this shipped
  still deserialises exactly as it read before.
- **On release**, the patch now writes the task's full `Estimate` range
  (not only `estimate_seconds`, its expected value) and — the fix this
  issue makes — sets `Task.category` from the assessment itself, not only
  the `category=` label a released task already carried. This means a
  released item now also picks up any control plan (`#118`) declared for
  its category, which an intake-released task did not before: the
  category label was cosmetic, and the field is what `#117`'s reference
  classes and `#118`'s control plan actually key on.
- **Measuring the accuracy** of every estimate, however it was set, is the
  `estimate_accuracy` registry metric (see "Goals") and the cost report's
  own `estimated_runs`/`within_range`/`median_actual_over_expected` (see
  "What a run used").

Left out on purpose: re-estimating at the first turn (`#117` already owns
that), budgets and forecasting (`#164`), and pooling samples across scopes
or up a subtree.

**The security fast lane (`#170` phase 1).** A possible security report gets
ahead of the ordinary queue and nothing may quietly release, split or close
it away.

- **Flagging.** `Intake.security: Option<SecurityFlag>` holds the state
  (`possible` | `confirmed` | `dismissed`), who flagged it and when, a
  reason, and -- once a person has looked -- who decided, when and on what
  evidence (required to dismiss, optional to confirm). Three sources, all
  deterministic, no classifier: `intake add --security` (or the UI
  checkbox) at receipt, `intake flag-security <id> --reason "..."` on an
  item already in the gate, from anyone who could assess it, and an
  assessment whose category is `security-report`, flagged automatically the
  moment it is recorded. Flagging only adds scrutiny, so it needs no more
  than `intake.assess` already grants; refused once the item already
  carries a flag of any kind -- a decided flag is not reopened by a second
  one, and a `possible` one is not restated.
- **The fast lane.** `board()` sorts a `possible` or `confirmed` item ahead
  of everything else in every open column (received, triaging, needs-info),
  oldest first within that band; a `dismissed` one sorts as ordinary. The
  card carries the flag, and the triage instructions say a suspected
  vulnerability is always `security-report`, whatever else it might also
  look like, and is never proposed `wontfix`.
- **No auto-rejection, and no auto-release either.** While a report stays
  `possible`, `check_decision` refuses `ready`, `split` and `wontfix` for
  every caller -- needs-info still goes through, since asking the requester
  is not a rejection. Once confirmed, `wontfix` alone stays refused: a real
  security report is not "won't fix", only a dismissal is. Once dismissed,
  the item is ordinary again.
- **Confirm or dismiss.** `IntakeSecurity { id, verdict: confirm | dismiss,
  evidence }` is the one decision `Needs::Owner` gates outright -- an agent
  may flag, whatever role it holds, but never decide (AGENTS.md's "bounds
  what an agent does by accident, not what it could do", not a stronger
  claim). Both verdicts are journaled (`intake_security_confirmed` /
  `intake_security_dismissed`) with the evidence.
- **Durability.** A confirmed report is CRA evidence: `TaskDelete` refuses a
  task that carries one, naming why, and the record survives release --
  `Intake` (and the flag on it) stays on the task whatever stage or status
  it reaches next.
- **The fact, ahead of fact ports.** `Engine::confirmed_security_reports`
  reads every confirmed report live over a scope's subtree, including an
  item that has since left intake -- `awareness_at` is always
  `Intake.received_at` (for a GitHub-sourced item, the issue's own
  `createdAt`, never the confirmation or fix time). Exposed as
  `Request::IntakeSecurityReports`, `GET /api/intake/security-reports` and
  `factory intake security-reports`; plain serde data with no methods, so
  `#193`'s later L0 fact port can take it unchanged. The CRA reporting
  clock that turns awareness into the 24-hour, 72-hour and 14-day deadlines
  is `#157`, phase 2 of this issue -- intake persists and exposes the fact,
  and never computes a deadline or calls up into the clock itself.
- **Surfaces.** CLI: `intake add --security`, `intake flag-security <id>
  --reason "..."`, `intake security <id> confirm|dismiss [--evidence
  "..."]`, `intake security-reports [--scope]`. HTTP: `POST
  /api/intake/{id}/flag-security`, `POST /api/intake/{id}/security`, `GET
  /api/intake/security-reports`, beside the other intake routes. UI: a
  badge and a left band on a fast-lane card, the flag's detail in the item
  modal, and confirm/dismiss buttons with an evidence prompt -- the browser
  sends no token, so every UI caller already is the owner `IntakeSecurity`
  requires. Once confirmed, the card and item modal also show its reporting
  clock deadlines (`#170` phase 2, `ui/js/clock-model.js`), read through
  `GET /api/policy/clock` -- never computed here either. The agent guide's
  `intake.assess` line mentions `flag-security` and says confirming or
  dismissing is the owner's alone.

Left out on purpose: any countdown state of intake's own (the reporting
clock -- see "Policies" below -- computes deadlines fresh on every read, and
`#170` phase 2 shows a confirmed report's own 24-hour/72-hour/14-day deadlines as
badges on its card and in the item modal, and on the Inbox), notifications,
a text or LLM classifier, and GitHub security advisories. The 14-day final
report appears only after evidenced corrective-measure availability is recorded.

**Outbound: approved GitHub triage comments and labels (`#171`).** Intake's
first outward effect: one maintained triage comment plus labels on the
GitHub issue a decided item came from. The daemon never posts anything on
its own -- a decision only ever records that publishing is possible; a
person, or a role given the standing permission, has to ask for it.

- **The grant.** `intake.publish` is checked exactly like every other intake
  grant (`access.rs`'s `Needs::Grant`), but it is the one outward-effect
  grant intake has, and that is deliberate: left out of the `foreman` preset
  (otherwise `Grant::ALL`) and the `triager` preset, and excluded from
  wildcard expansion (`*`, `intake.*`) -- `Grant::expand` names it exactly
  or not at all. The owner always passes; publishing itself is the
  approval.
- **Areas.** `Assessment.areas: Vec<String>` (serde-defaulted, slug-validated
  like `category`) lets a triager name what part of the system an item
  touches -- `process`, `quality`, `intake` -- carried straight through to
  the released GitHub item's labels.
- **The comment and the label plan, pure (`factory_core::intake`).**
  `triage_comment(item, triage, decision)` renders the triage skill's own
  assessment format, starting with `> *This was generated by AI during
  triage.*` and ending with a hidden marker, `<!-- factory-intake:<item-id>
  -->`, that a re-triage's publish finds and edits in place rather than
  posting again. `github_labels(triage, decision) -> LabelPlan { add,
  remove }`: category maps `bugfix` -> `bug`, `docs` -> `documentation`,
  everything else -> `enhancement`; state maps `ready` -> `ready-for-agent`,
  `needs_info` -> `needs-info`, `wontfix` -> `wontfix` (plus `duplicate` or
  `invalid` for those two wontfix reasons); areas are added as given;
  `remove` is always the other two state labels, so the three stay mutually
  exclusive on the issue. `factory:intake` is never touched -- the poller keys
  on it, and removing it is a person's own decision.
- **Stored state.** `Intake.outbound: Option<Box<OutboundRecord>>`
  (`awaiting_approval` | `published` | `failed`, the comment id and URL, the
  labels applied and skipped, a digest of the last effect, the last error) --
  boxed for the same reason `security` is. A decision on a GitHub-sourced
  item that carries an assessment records a fresh `awaiting_approval`,
  replacing whatever was there; a `Decision::Split` and a possible or
  confirmed security report (see above) never get one -- a vulnerability
  report is never disclosed in a public comment, and `intake publish`
  refuses it again even if something else got an item this far.
- **`factory-daemon/src/github_outbound.rs`.** `intake_publish` accepts only
  a `SourceKind::Github` item whose stored reference passes the poller's own
  canonical-URL validation (`github_intake.rs`'s `parse_canonical_issue_url`,
  shared rather than re-derived). It journals `outbound_attempted` with a
  digest, then: `gh label list` (only a label that exists is applied; one
  that does not is skipped and journaled, never created); `gh api
  .../issues/<n>/comments --paginate` to find the comment carrying this
  item's marker; PATCHes it, or POSTs a new one; `gh issue edit
  --add-label/--remove-label` for whatever the label plan and the
  repository's own labels agree on. Each call gets the poller's 30-second
  timeout. The `gh` program's path is injectable, exactly like the poller's
  own tests inject a fixture in place of the real binary. A failure at any
  point is caught, journaled as `outbound_failed` with the error, and left
  on the record -- never a panic, and never something that stops the
  engine; replaying finds the marker and edits in place, so nothing is
  posted twice even after a crash between the GitHub write and the local
  one.
- **Surfaces.** CLI: `factory intake publish <id>`. HTTP: `POST
  /api/intake/{id}/publish`, beside the other intake routes -- a browser
  that has logged in is the owner, which always passes. UI: "Approve and post to GitHub"
  on a decided GitHub card (needs-info or, since a released item still shows
  its card for the ready window, ready too), with the state, the comment
  link, and any skipped labels or the last error. The agent guide's
  `granted_command_lines` gets an `intake.publish` line, shown only to a
  role that holds it.
- **Left out on purpose:** closing, reopening or assigning the GitHub issue;
  a comment or label for a `split` or an undecided item; GitHub Enterprise;
  webhooks; the Inbox; a non-GitHub source; creating a label that does not
  exist.

**Intake sources: email and chat (`#167`).** Two more source kinds,
`email` and `chat`, alongside `cli`, `ui`, `agent` and `github` -- a way for
a conversational request (a mail, an iMessage) to reach the same quality
gate everything else does, instead of becoming a task directly.

- **Relayed, not trusted.** The daemon runs no mail or chat client of its
  own; something else -- today, the company assistant's `factory_task`
  tool -- reads the message and hands it in. Any caller holding
  `intake.add` may relay one, Owner or Agent alike: `factory intake add
  --source email|chat --provider <name> --reference <message-id>
  --requester <who> [--received-at <RFC3339>]`, or the same fields on `POST
  /api/intake`. The daemon trusts nothing about *what* is claimed beyond
  that it is relaying: `IntakeSource.relayed_by` is always the caller's own
  `Caller::describe()`, recorded next to the claimed `provider` and
  `reference`, never something a caller can spell as somebody else.
- **What a relay must give.** `--reference` is the provider's own message
  id and is required -- the free-text "an issue URL, a mail id" every other
  kind's `reference` already was, made load-bearing here since it is also
  the identity. `--requester` is the sender's own address or handle and is
  required too; unlike an agent's ordinary delegated item (folded into
  `"<on-behalf> (via <caller>)"`), a relay keeps `requester` and
  `relayed_by` as two separate fields. `--received-at` is the provider's own
  receipt time -- refused if it is in the future, defaulted to now when
  absent. `--provider` (`apple-mail`, `imessage`, …) is free text and
  optional. `github` is never accepted this way -- it stays the poller's
  alone -- and `--provider`/`--received-at` without `--source email|chat`
  is refused outright, the same as a missing message id or requester: a
  malformed relay, not a fallback to an ordinary item.
- **Identity and replay.** An email or chat item's identity is `(kind,
  provider, reference)` -- the same shape GitHub's canonical issue URL
  already gave `github`. `Engine::receive_intake` looks an item's identity
  up and creates it under one lock (`#166`'s poller went through the exact
  same path already; this generalises it), so a relay that retries --
  hands in the same message twice, or two callers relay it at once --
  finds the item it already made and returns it unchanged, with no second
  `intake_received` journal entry. `cli`, `ui` and `agent` items are
  unaffected: they still always create, exactly as before, and `#166`'s
  duplicate-candidate search is their only signal that a repeat came in.
- **Surfaces.** `intake show` and the board print the kind, the provider
  when there is one, and who relayed it. `ui/js/intake-model.js` labels
  the two new kinds.
- **Left out on purpose:** an adapter that reads mail or chat itself --
  the daemon is handed items, never fetching them; autonomous ingestion
  by any assistant-side watcher (a human or its own policy decides what
  gets relayed); a Gmail bridge; replies or any other outbound effect;
  updating an item when its source message is later edited; duplicate
  detection across sources.

## Important dates

The Infrastructure **Important dates** tab, `factory dates [--scope NAME]`
(`--json` for the complete report), and `GET /api/important-dates?scope=NAME`
show one expiry ledger for credentials, certificates, domains, licences,
subscriptions and other dated dependencies. The dashboard Customise catalogue
includes **Important dates** (`view: important_dates`): next known future expiry
and due-soon / overdue / unknown counts. Resolved native clocks are excluded
from those counts. Agent/Scope dependencies light badges on the roster and
Sandboxes; environment dependencies light badges on Operations.

No renewal configuration is needed for metadata discovery. In the background,
Factory reads Tailscale's local `status --json` and `serve status --json`, checks
the macOS app-bundled CLI when `tailscale` is not on PATH, checks
the standing HTTPS ports 8790/8791 and any other advertised HTTPS listeners,
and checks configured `environments:` HTTPS URLs. It reads OpenShell's
`gateway list -o json`, inspects gateway peer certificates and the gateway's
public `mtls/ca.crt` and `mtls/tls.crt`. Only `openssl x509 -noout -enddate`
output becomes an observation. Public-file symlinks are refused; private
keys are never passed to a probe. A peer expiry is not a trust, hostname,
readiness or health verdict, and does not require supplying mTLS credentials.

OpenShell `provider list -o json` supplies credential expiry metadata; Factory
never uses `provider get` for the ledger. Each entry of the root's declared
`secrets:` catalogue is an entry of its own, `secret:<name>` (see "Secrets");
a provider named from it by `{ secret: <name> }` is dated by that entry, not
by a row of its own. Where no actual expiry is reported,
a Claude provider may use its declared source file's modification time plus
365 days: **derived**, explicitly approximate, not a claim about the token's
contents. The standard source is `~/.config/factory/secrets/claude-oauth-token`.
Discovery stats that file only, never reads its contents or evaluates any
credential source command, environment variable or Keychain lookup. A cheap
`gh api --hostname github.com --include user` call provides GitHub's expiry
response header. A successful response without it says **no reported expiry**,
not that GitHub has guaranteed the token never expires. Each model a codex
agent asks for is an entry too (`codex-model:<model>`): **served**, or expired
from the first observation that the Codex backend no longer serves it to the
installed client -- see "Codex model availability (#340)".

Declare only what cannot be observed, in the root `renewals:` or a nested
scope's `scope.renewals:`:

```yaml
renewals:
  - name: claude-subscription-token
    kind: credential
    expires: 2027-10-04
    lead: 30d
    affects: [awesome-herdr/awesome-herdr-curator]
    owner: owner
    renew: "claude setup-token, then update the declared token file"
  - name: domain
    kind: domain
    expires: 2027-01-01T00:00:00Z
    affects: [environment:production]
    renew: "renew with the registrar"
```

Dates accept RFC3339, a UTC `YYYY-MM-DD`, or `never`; a missing date is unknown.
Lead defaults to 30 days. `affects` accepts actual scope names, `scope/agent`,
`environment:name` and `provider:name`; unknown labels remain visibly
unresolved, not invented dependencies. `observe: ID` binds a declaration to
an observation id from the JSON report. The documented
`claude-subscription-token` alias binds only an unambiguous matching Claude
credential, narrowed by its actual dependants. Exact observed dates beat
declarations and retain a conflicting declared date beside them; a declaration
beats an approximate derived date. Editing declarations takes effect on the
next read, without restarting. Invalid edits retain last-good metadata and
show a finding; errors never echo raw configuration or subprocess output.

The Inbox has one stable current item per renewal: at lead time, 7 days,
1 day, and expiry. Advancing to a new milestone replaces that item; a renewed
date resolves it. If a credential will lapse before an agent's authoritative
next scheduled run, its item appears immediately even outside the lead
window. This never pauses, blocks, cancels or reschedules a task.

An optional, root-only standing notification hook pushes **only** at 1 day
and expiry. It receives safe entry metadata as JSON on stdin, no task/run
capability tokens, and has a bounded timeout (1s–60s; default 15s):

```yaml
renewals_notify:
  command: /path/to/notify-owner
  timeout: 15s
```

The command is owner-authored opt-in, not an automatically chosen channel.
Its stdout/stderr are discarded. A durable receipt claims each entry/date/
milestone before the attempt: restart or timeout does not duplicate it;
failed/unknown delivery is not retried automatically or called delivered.
The Inbox remains the visible warning. Hook configuration uses the daemon's
normal startup configuration lifecycle.

With the outbox (`notifications:`, see "Messages to the owner"), the hook is
not needed: every milestone is a message there.

Discovery is bounded and refreshes about every five minutes, or after a
configuration change; page/API reads use the current metadata cache and never
wait on probes. Failed or incomplete discovery retains last-known dates,
marked **unknown** with the failure and any existing warning, across restart.
Declarations, infrastructure observations, credential observations and
authoritative scheduled times each cross their producing level's L0 fact
port. L6 combines them with its own policy state; the UI's L1 navigation
location is not an upward read by L1. Policy attestation expiries and CRA
deadlines are projected live and link back to Policy: their own validity,
submission and withdrawal rules are unchanged, with no copied status table
and no duplicate renewal Inbox/push alerts. Nothing renews a resource here.

For isolated fixtures, `FACTORY_RENEWALS_DISCOVERY=0` disables host discovery;
`FACTORY_DATES_METADATA_HOME` isolates both file metadata and the OpenShell
public-certificate config directory. `FACTORY_DATES_OPENSSL`,
`FACTORY_DATES_TAILSCALE`, `FACTORY_DATES_OPENSHELL`, and
`FACTORY_DATES_GITHUB` select fixture tools. Tests include real TLS certificate
inspection, unreadable dummy-token metadata, source-command nonexecution,
native clock behavior, durable push receipts and a real daemon HTTP/CLI
restart/scheduled-warning check. These fixtures do not themselves prove a
particular live gateway or curator credential is installed and usable.
A debug daemon started directly, outside Cargo, needs no `RUST_MIN_STACK`: a
debug `factory-daemon` gives its own tokio threads 8MiB stacks, enough for a
debug build's unoptimised futures. `RUST_MIN_STACK=8388608` in
`.cargo/config.toml` remains for `cargo test`, whose `#[tokio::test]` bodies
run on libtest's threads. Release builds keep tokio's default sizes.

## Line

L4 Process's last tab (`#106`), next to Tasks, Intake and Workflows: how the
line is running, exception first. It was called Operations until `#185` gave
that word to the running systems (see "Operations" below); the API and the
CLI keep their names (`/api/operations`, `factory stats`), and an old
`#<scope>/proc/operations` link opens Line. **A picture, not a controller** (design §8):
nothing here starts, stops or retries anything on its own; the only new
lever is that a person can pause a schedule. `factory_core::operations` is
the pure model -- every word below is defined there, and tested on its own;
`crates/factory-daemon/src/operations.rs` gathers what it reads.

**The projection.** `GET /api/operations?scope=&window=7d|30d[&detail=charts]`
and `factory stats` answer one `OperationsReport`, computed on read from the
store like `/api/production`, with no store of its own. A scope means that
scope and every scope nested under it -- the subtree Policy and Scenarios
read too -- so a parent shows its children's work:

- `attention` -- what needs a human now, most severe first, then oldest.
- `flow` -- per scope, work in flight by state (queued, dispatching,
  running, blocked), queue depth, queue wait p50/p95, sessions in use and
  how many runs are waiting on a retry. `sessions_max` states the scope's
  own `max_sessions` (`#179`, see "Agents" below) where one is declared,
  and stays absent otherwise -- never a made-up limit. An agent's own cap
  is enforced at dispatch but is not summed into this figure: two agents'
  limits do not add into one meaningful scope ceiling. `sessions_in_use`
  counts a run still dispatching or already holding a session -- an
  approval hold with no session yet does not spend one. A task held on
  either cap counts in `queue_depth` as an ordinary queued item, aged from
  when the hold began.
- `aging` -- every run in progress with its age against the p50/p70/p85/p95
  of the scope's finished runs, and its pace. The pace is judged against the
  estimate somebody gave for it, the agent's own first (late past the high
  bound, badly late past 1.5 times that), else the same task's finished runs
  (five or more), else those of the same agent in the same scope (five or
  more), else the value Factory filled in from history or the table, else "not
  enough history" and no colour at all. Never against the whole scope: one gate that
  ends in seconds and fires all day would make every coding run look late.
- `health` -- over the window and the one before it: throughput per day,
  cycle time p50/p85, first-pass yield, rework, scrap and fail rates,
  scrap by `fail_kind`, time to recover, queue wait, and interventions per
  100 runs. A figure that cannot be computed says why instead of reading
  zero, and one read off a fact older runs do not record says from when it
  is on record.
  With `detail=charts` (the tab asks; the Inbox and `factory stats` do
  not), each window also carries `days` -- its 24-hour steps, oldest first, with
  the counts its figures are made of and what stood waiting and in
  progress at each step's end, the step ending now counting the queue --
  and the current one `finished_runs`, the
  newest 2000 runs that finished in it with each done run's cycle time: the
  tab's small multiples, cumulative flow diagram and cycle-time scatter.
- `schedules` -- every scheduled task: due, late, missed or paused, with its
  timezone.

It reads runs overlapping the last 60 days (or two windows, if longer) --
open runs included, plus the newest run of any failed task none of whose
runs fall in that span, so a task that failed with no retry left stays in
the queue however long ago it failed -- open runs' own journals for their last word and a
blocked run's reason, `schedule_skipped` entries from the last day, and
answers and run requests over both windows (`TaskStore::entries_of_kinds`,
one query rather than a walk over every journal; a store that cannot search
returns nothing). Operations never gathers signposts. The Dashboard reads
their separate L5 fact; signpost evaluation and its short cache do not belong
to process attention.

**Exceptions.** Only what a person can act on:

| kind | when | severity |
|---|---|---|
| `blocked` | the run is `Blocked`, said by its agent or a lifecycle hook; the reason is its own words | high |
| `suspected_stuck` | the runtime suspects the run is waiting, or it has said nothing past the p95 line of its pace -- always marked a **suspicion**, never a status | medium |
| `failed_exhausted` | the newest run failed and no retry is left; a failing run that will be retried is a `retrying` count in Flow instead. If its agent's last word was a `blocked` question nobody answered, the reason leads with that question and **Answer** is offered first | high |
| `aging` | running past the p85 (medium) or p95 (high) of its history, or with an estimate past its high bound (medium) or 1.5 times that (high) | medium/high |
| `schedule_late` | a slot passed two ticks ago and nothing was dispatched | medium |
| `schedule_missed` | slots the scheduler passed over (`schedule_skipped`) in the last day | medium |
| `liveness_lost` | a **permanent** agent's session is gone -- never judged on being quiet | high |

A run appears once, as its most severe kind, with any other kinds it matched
in `also`. Each exception lists the actions it allows.

**Actions.** Each is an existing request, or a narrow one beside it, and
each is journaled with who asked (`source: owner` or `agent`, `data.by`) and
why (`data.reason`, when given):

```sh
factory task run <id> --reason "..."          # run again; journals run_requested
factory task cancel <id> --reason "..."       # journals cancel_requested; counts as scrap
factory task close <id> --reason not_planned --note "..."   # task.close; journals closed
factory task edit <id> --pause-schedule --reason "stop the line"
factory task skip-next <id> --reason "..."    # task.skip_next; journals slot_skipped
factory task answer <id> "text" [--reason "..."]   # task.answer: typed, or resumed
factory task answer <id> --pick 1,3 ["a note"]     # from the options the question offers
factory run answer <run-id> "text" --reason "..."   # run.answer
```

**Answering a question** (`task.answer`). An agent that needs a person
reports `blocked` with the question, and the Inbox shows it with an
**Answer** button -- as it shows the question of a run that *failed* while
it waited (the blocked timeout closed its session, or the session was lost).
One answer reaches the agent either way:

- **The session is still open:** the text is typed into it and enter is
  pressed, as `run.answer` does.
- **It is gone, or the run already failed:** a new attempt resumes the same
  conversation, as `--continue` does, with the question and the answer in
  its prompt. If the harness cannot resume, it falls back to a fresh session
  (journaled `continue_fallback`) that still carries both.

The reason is optional, the text is never journaled, and a run held for an
approval or a failed gate is answered by approve, reject or accept-rework
instead. A run's `task_timeout_seconds` counts only time *not* spent
blocked (`Run::blocked_secs`), so a run answered in the morning is not
failed for the night it waited. A Claude Code task run is denied
`AskUserQuestion` and `EnterPlanMode` in its per-run settings: both stop at
the terminal for a person nobody is watching for, so its questions go
through `report --status blocked` instead.

`task.cancel` takes an optional `run` (`run_id` over HTTP): the attempt the
caller was shown. If another run is the task's active one by then -- a
retry that started in the meantime -- the cancel is refused and nothing is
ended.

`task.skip_next` moves the schedule to the slot after the next one -- or the
first one after now, when the next has already passed. A queued retry is
the next thing that would fire, so skipping it ends the streak and brings
back the regular slot it stood in front of (or the first one after now, if
that has passed too). An optional `slot` names the firing the caller means
to skip; if the schedule has moved on since, the skip is refused. Skips and
the scheduler's firing take one lock and re-read the task under it, so a
slot is fired or skipped, never both. It is journaled as
`slot_skipped`, never as `schedule_skipped`: a person's decision is not a
missed slot. `run.answer` types the text into the blocked run's own session
and presses enter; it is refused unless the run is `Blocked` and has a
session, the reason is required, and only the reason is journaled
(`answer`), not the text -- as soon as the text is in the session, so a
keypress that then fails (journaled as `answer_unsent`) never leaves typed
text off the record. The run stays blocked until its agent reports
otherwise; an agent that unblocks itself in the moment between the check
and the typing gets the answer in whatever it is doing next. Over HTTP: `POST /api/tasks/{id}/run`, `.../cancel` and
`.../skip-next` take an optional `{"reason": ...}` body (skip-next also
`slot`), `PATCH
/api/tasks/{id}` a `reason` beside the patch's fields, `POST
/api/tasks/{id}/answer` `{text, reason?}` or `{picked: [0, 2], asked?, text?, reason?}`, and `POST /api/runs/{id}/answer`
`{text, reason}`. Skipping is `task.edit`, like pausing; answering, either
way, is `run.input`, with the same reach -- no new grants.

**Interventions** are what the record shows the owner doing: a manual run
of a task whose previous attempt failed or was cancelled, a cancel by the
owner, and an answer given through `run.answer` by the owner. A run again
or a cancel an agent asked for is not one -- `task.run` journals who asked,
and an agent's cancel is `cancelled_by_agent`. An agent that leaves its
token out *is* the owner to Factory, though, so the count can overstate
what people did: treat it as a ceiling. (Text typed straight into a run's
terminal, not through `run.answer`, leaves no record and is not counted.)

**Live updates.** No event of its own: everything the report reads changes
through `task_updated`, `run_updated`, `task_entry` or `agent_updated`, and
a viewer re-reads on those.

**The tab.** Top to bottom: what changed since this browser last looked
(kept in `localStorage`, a convenience and never a record); the attention
queue, each row with its allowed actions behind a confirmation that takes a
reason (required for an answer), and bulk run again / cancel only after a
preview of every row; flow per scope, with capacity shown as unknown and a
link to Occupancy; Vacanti's Aging WIP chart per scope; process health
7d|30d as small multiples over the previous window's ghost, with the
scatter and the CFD behind toggles; and the schedules. Every chart has a
table twin. One read per load, narrowed by the daemon to the rail's
selection and its subtree. The Dashboard's Inbox is the same attention
list, every scope, less observations, read without the charts' detail. A paused schedule carries a `paused` badge wherever a
scheduled task is drawn.

`factory stats [summary] [--scope S] [--window 7d|30d] [--json]` prints the
attention queue's first five rows, flow, aging, health against the previous
window, what standing agents did of their own in the window (DIRECT WORK, #476:
open, ended and how, waited, how much of the working time had a task, and how
their estimates held; none of it is in the blocks above it), and schedules; `factory stats attention [--scope S]` prints every
exception with its reason and actions.

## Operations

The systems Factory builds and runs (`#185`), as an operator means the word:
for every environment -- staging, production, a review environment -- what
release runs there, whether it is healthy, whether it meets its SLO, and how
releases fare. Not Factory's own production line, which is L4 Line above.
`factory_core::environments` is the pure model and every decision in it;
`crates/factory-daemon/src/environments/` records, checks and reports.

**Environments are declared** in the scope that deploys them, beside its
agents:

```yaml
# a scope's .factory/config.yaml
scope:
  name: factory
  environments:
    - name: production
      tier: production                 # production | staging | ephemeral (the default)
      url: https://factory.example.ts.net:8790
      checks:
        - { kind: http, path: /, expect: 200, every: 60s, timeout: 5s }
      slo: { availability: 99.5%, window: 28d }
    - name: staging
      tier: staging
      promotes_to: production
      url: https://factory.example.ts.net:8791
      checks:
        - { kind: http, path: /, body: '<title>Factory', every: 60s }
        - { name: disk, kind: command, command: 'test "$(df -P . | awk "NR==2{print \$5+0}")" -lt 90' }
      slo: { availability: 99%, window: 28d }
```

An environment's name is unique across the instance, because it names
metrics (`availability.staging`); `promotes_to` may name one in another
scope. A check is `http` (a GET through `curl` on the daemon's `PATH` -- the
daemon has no HTTP client, and what is worth checking is behind TLS -- with
an expected status, 200 unless said, and an optional body substring), `tcp`
(`host`, `port`), or `command` (run with `sh -c` in the scope's directory;
exit 0 is healthy). `every` defaults to 60s and is at least 5s; `timeout`
defaults to 10s and is at most 120s and never longer than `every`. An `http`
check logs in nowhere: for a Factory ask `/`, which answers 200 with the login
page, not `/api/...`, which answers 401.
Optional `slow_after_ms` is a positive integer below the timeout in milliseconds
(e.g. `slow_after_ms: 750`). A successful response above it is recorded as
slow, with its latency and reason, and makes the environment `degraded`.
The classification survives restarts and threshold edits; older samples with
no threshold are not retroactively classified. Slow successes still count as
available in the availability SLO, do not open outage incidents, and do not
fail post-deploy verification. Check dots and history strips show them in amber.
`paused: true` stops an environment's checks: its status reads `unknown`, and a paused
stretch neither spends nor earns error budget. Everything is checked at load.

**Health.** A loop in the daemon runs every due check of every declared,
unpaused environment, reading the configuration fresh each tick. Each check
runs in a task of its own, in its own process group, killed at its timeout;
one that hangs, cannot start or panics is a failed **sample**, and nothing a
check does can take the daemon down. An environment is `up` when every check's
latest answer was healthy and fast, `down` when every one failed, `degraded`
when answers are mixed or a successful answer was slow,
and `unknown` before anything was checked -- with how long it has been so.
Two consecutive failures of a check open an **incident** from the first of
them, the next success closes it, and overlapping incidents of different
checks are one. Only a change of status is published
(`environment_status_changed`), never a sample. Samples are kept 90 days --
the one table here that is pruned, since a sample is an observation and not a
record of anything anyone did -- so an SLO window is at most `90d`.

**Deployments** are recorded by whoever makes them, in an append-only
`deploy_events` table, so the history survives every release and restart:

```sh
id=$(factory deploy start --env staging --commit "$SHA" --describe "$(git describe)" \
       --profile release --via release.sh)          # prints the deployment id
factory deploy finish "$id" --status succeeded      # or failed / rolled-back --reason "..."
factory deploy record --env review13 --commit "$SHA" --status succeeded   # by hand, in one go
factory deploy list [--env staging]
factory release add --scope factory --commit "$SHA" --version v0.4.0
factory release list
factory env [<name>] [--scope S]
```

A deployment records its release (commit, describe, version, profile, dirty,
source, and the commit's committer time -- asked of the scope's repository
when not given -- where lead time starts), its actor (the run and task whose
token recorded it, a standing agent, or the owner), `via` (what recorded it:
`release.sh`), `manual` (the owner with nothing in between), start and end,
status (`running`, `succeeded`, `failed`, `rolled_back`), the reason, and the
release that was running before -- what a rollback targets. **A success is
verified**: the environment's own checks run once, right then, and a
deployment only counts as `succeeded` if they pass; otherwise it is recorded
as `failed` with the failing checks, and `deploy finish` exits non-zero.
`--no-verify` skips that and says so on the record. A new deployment to an
environment with one still `running` ends the old one as failed, naming the
new one, rather than leaving it running forever. An environment nobody
declared -- a throwaway review environment -- is still recorded, as
`ephemeral`, without checks or an SLO. Recording needs `deploy.record` in the
environment's scope; with `own` reach only from a run, and a run finishes only
a deployment it started. Reading is open to every agent.

The **release catalogue** is every `(scope, commit)` a deployment or
`release add` recorded -- builds that actually happened, not git tags --
with where each is running now and how many of its deployments failed.

**Changes and evidence** on a catalogue or deployment row opens
`GET /api/releases/detail?scope=S&commit=SHA[&deployment=ID]`. Deployment
selection uses that attempt's own frozen comparison, not another deployment
of the same version. New records resolve a locally available Git revision
to its full commit and capture a comparison once. `--compare-to SHA` selects
the base explicitly; otherwise a deployment uses its previous installed
release and `release add` uses the previous recorded release in its scope.
Added and removed history are both shown, so rollback and divergent releases
do not look like an empty change. The direct file-change summary is captured
with external diff/text-conversion helpers disabled. Commit subjects and
references are captured too: merge messages identify PR references, closing
keywords identify issue references, and ambiguous bare numbers stay plain
references. These are inferences from Git messages, not verified GitHub issue
state. A recognised GitHub origin supplies history/PR/issue links; no network
fetch or GitHub write is needed. Each direction lists at most 200 commits,
Git output and execution time are bounded, and truncation or unavailable
Git evidence is explicit. Reads never recalculate this evidence after a
branch edit or repository removal, and old records remain honestly unknown.

Record the actual producing run separately from the deploying actor:

```sh
factory release add --scope demo --commit "$SHA" --version v1 \
  --build-run "$BUILD_RUN" --compare-to "$BASE"
factory deploy start --env staging --commit "$SHA" --build-run "$BUILD_RUN"
```

`--build-scope` names the producer when different; otherwise the recording
scope is frozen. Promotion preserves this origin. The release-detail facade
reads L4's typed `ReleaseBuildFact`, which requires a completed run and clean,
immutable artifact provenance matching that producing scope and exact
source commit. It links the task/run journal, artifact digests, SLSA
statements and recorded attestations. Missing artifacts or mismatched,
unfinished or unknown runs are not treated as build proof. L2 independently
produces `ReleaseSbomFact` from build-lifecycle CycloneDX attachments whose
own product identity matches the exact commit and, when given, version.
Older matching attachments remain visible after newer scans. Each SBOM links
to `GET /api/dependencies/documents/ID?scope=S`; the supplied scope must own
that attachment. Declared/operations SBOMs and unrelated products are not
silently substituted for the build. These live evidence reads occur only on
the detail facade, never inside L1 metric production or a recording command.

**Promotion** is an owner action from an environment card or the release
catalogue, or `factory promote staging --deployment <verified-deployment-id>`.
`POST /api/environments/promote` takes `{ "environment": "staging",
"deployment": "<id>" }` and returns the ordinary `workflow_run` payload.
It selects the source's latest successful, verified, clean release by its
full commit id; stale selections, unverified releases, paused checks,
an already-current target and a pending promotion to that target are refused.
The target may belong to another scope, but its repository must contain the
selected commit. The target declares its deployment recipe and a named shell
agent, for example:

```yaml
scope:
  name: demo
  roles:
    releaser:
      extends: worker
      grants: [deploy.record]
      reach: own
  agents:
    - { name: release-shell, harness: shell, lifetime: task, role: releaser, max_sessions: 1 }
  environments:
    - name: staging
      promotes_to: production
      checks: [{ kind: command, command: './health staging' }]
    - name: production
      checks: [{ kind: command, command: './health production' }]
      deploy:
        agent: release-shell
        prepare: './build-and-test'       # optional preflight; defaults to true
        command: './deploy "$FACTORY_ENVIRONMENT" "$FACTORY_RELEASE_COMMIT"'
        timeout: 30m                    # per task; default 30m, maximum 1h
```

The resulting workflow freezes the commit, recipe and applicable `release`
policy plan. Preflight and deployment are separate ordinary `release` tasks,
each with its own commit-pinned workspace. Preflight's required policy gates
must pass before the deploy run is admitted; passing them never approves it.
A locked, owner-bound approval holds deployment **before** the shell starts.
Review the workflow and use its approval action (or
`factory run approve <run-id> --reason 'reviewed release evidence'`). Restarts
preserve this hold and the original commit. `prepare` can validate or publish
an immutable build artifact, but local files it builds are not shared with
the separate deployment workspace. The deployment command must build what
it needs or retrieve that artifact. Both commands receive
`FACTORY_RELEASE_COMMIT`, `FACTORY_ENVIRONMENT` and
`FACTORY_SOURCE_ENVIRONMENT`; the existing task/run context supplies the
recording token. A command may not change the checked-out commit or tracked
source and still claim a successful promotion.

The deploy wrapper records the attempt **before** executing the command and
finishes it with mandatory post-deploy health checks. Its frozen
`strict_verification` receipt prevents `--no-verify`, pausing checks or removing
their declaration from turning an unverified promotion into success. A failed
command or failed check leaves a failed deployment with its run/task actor;
a terminal release run without a finish receipt is failed during run
settlement or startup reconciliation, never inferred successful. Starting a
promotion is owner-only; `deploy.record` alone does not grant that action.
Roles remain accidental-access bounds, not a security boundary against an
agent running as the machine's owner.

**Recovery** restarts or repairs the installed system; it is not a release or
deployment. Declare an explicit recipe on the environment, for example:

```yaml
recover:
  agent: release-shell
  command: './restart-installed "$FACTORY_ENVIRONMENT"'
  timeout: 5m                         # default 5m, maximum 1h
```

The named agent must be a declared shell agent with `task.report` and
`deploy.record`. Use **Recover installed system** on its environment card or
`factory recover production --reason 'repair after failed health checks'`.
`POST /api/environments/recover` accepts `{ "environment": "production",
"reason": "repair after failed health checks" }`. Initiation is owner-only,
the reason is required, and an existing promotion, recovery or deployment
blocks another operation on the same target. The resulting ordinary workflow
freezes the command and reason and holds its `recovery` task for locked owner
approval. Applicable `recovery` policy controls still apply. Editing a recipe
or restarting the daemon does not replace or approve that held command.

The task runs in the scope directory, without a new release worktree. Its
command receives `FACTORY_ENVIRONMENT`, `FACTORY_RECOVERY_REASON` and
`FACTORY_EXPECTED_RELEASE_COMMIT` (the recorded installed release, or empty
when unknown). It must repair what is installed, not build or promote a new
version. After it exits successfully, `factory environment-check <name>`
runs and records the declared checks. Failed, absent or paused checks fail
the task; a command's exit 0 alone is not recovery evidence. The task/run and
its journal preserve the reason, approval and actual outcome across restarts.
The Operations page reads that history through an L4-owned recovery fact,
separate from L1's health metrics. Recovery never writes a deployment receipt,
changes the current release, or increases deployment frequency. Health ticks
never launch recovery automatically.

**Standalone script recovery.** `ensure.sh` records a durable start before
restarting an installed daemon or repairing a running daemon's network routes,
then a finish with its reported per-environment action exit and actual local
HTTP and required-route probe results. Recording uses the current `factory` CLI's
offline `recovery-journal` command: it needs an explicit existing instance
root/database, not a live daemon, socket or HTTP endpoint. If the start cannot
be persisted (including an old or missing CLI), the script refuses to act.
If it dies before finishing, the start remains **awaiting finish receipt**,
not an inferred failed or successful task. A finish cannot be rewritten.
An isolated environment whose released LAN address the host has lost is moved
to the current one on the way, and its receipt names both addresses. One that
is loopback only is probed there and through Tailscale, and is never moved.

For another explicitly invoked owner script, the same reporting primitive is:

```sh
action=$(factory --root /tmp/dev recovery-journal start --scope demo --env production \
  --source operator-script --actor operator --reason 'daemon stopped' \
  --command 'restart the installed daemon')
# Execute the independently authorised repair; capture its actual result.
factory --root /tmp/dev recovery-journal finish "$action" --exit-code 1 \
  --local-http true --network-routes false --detail 'local HTTP answered; required route failed'
```

The reporter executes nothing and does not replace the owner approval on
Factory's recovery workflow. Script invocation remains the operator's own
action, with filesystem-owner trust, not a new authenticated RPC or a grant
to dispatch tasks. Unknown probes are omitted, not reported as passed.
`RELEASED` commit metadata is a reported installed version, not build proof.
These separate L4-owned receipts appear in the Operations page's standalone
recovery journal, never as Factory tasks/runs, deployments, declared health
samples, SLA evidence or changes in DORA cohorts.

Receipts live only under the instance root's `.factory/recovery-outbox/`.
L4 imports valid, scope-checked starts/finishes transactionally and
idempotently into append-only SQLite history at startup, every 30 seconds,
and on Operations page reads. Completed imported receipts are retained in
`.factory/recovery-receipts/`; unfinished or invalid ones remain queued.
Bounded imports reject malformed, oversized, symlinked or conflicting
receipts and report findings without hiding stored history. Keep both receipt
directories when recovering pending filesystem-only evidence; normal database
backups include imported history. No timer or live instance is configured by
this integration.

**Health drill-down.** Select a half-hour check-strip slot (incident overlap
is marked on the strip) or **View latest samples** to inspect stored answers,
including time, latency and failure/slow detail. `GET /api/environments/samples`
accepts `environment`, `check`, optional selected `scope`, UTC `from` and `to`,
`limit` (1–500, default 200), and an optional positive `before` record cursor.
The query is bounded to retained history and one declared environment/check
within the selected scope subtree. Pages are newest-recorded first; the next
page uses `next_before` with the same returned time window, excluding new
records rather than shifting an offset. No samples means no observations,
not a healthy result.

**SLA and release effectiveness** are computed from samples and deployments,
never typed in, and are metrics in the registry like any other -- the Goals
tab, the Scenarios drivers and dashboard tiles can read them:

| metric | what |
|---|---|
| `availability.<env>` | healthy samples over the SLO window (28 days without one) |
| `error_budget.<env>` | what is left of the budget: 1 untouched, 0 spent, below 0 overspent |
| `incidents.<env>` | incidents in the window |
| `mttr.<env>` | mean incident duration, over incidents that ended in the window |
| `deploy_frequency.<env>` | successful deployments per week (DORA) |
| `lead_time_p50.<env>` | committer time to deployment finished, median (DORA) |
| `change_failure_rate.<env>` | finished deployments that failed, were rolled back, or were followed by an incident within an hour and before the next deployment (DORA) |
| `time_to_restore_p50.<env>` | median incident duration (DORA) |

DORA's keys are read per environment; the one at the end of a promotion path
(production) is the one that speaks for the path. A figure with nothing to
compute it from is `None` with the reason -- no samples is not 100%.

The **effectiveness panel** shows nonoverlapping weekly deployment cohorts
over each environment's SLO window (a final shorter period is normalised to
deployments/week), with all four keys and explicit missing values. A failure
within the recorded one-hour horizon remains attached to its original
deployment's period, even across a period boundary; the next deployment's
start, including one still running, ends that attribution. Future incident
or restore observations never enter an earlier observation. The catalogue
also shows per-release change-failure rate over a common 28-day cohort,
including post-deploy incidents, not merely failed deployment commands.
Successful changes still within their observation horizon are marked
`still observing`; their rate is provisional. These are figures from recorded
deployments and sampled incidents, not proof of uninterrupted monitoring.
No finished deployments is unknown, not a 0% failure rate. Recovery actions
remain outside all deployment/change cohorts.

**Approved GitHub deployment mirrors.** A scope may opt an environment into
publishing recorded metadata by adding `github_deployments: { repository:
owner/repo }` to that environment's declaration. Without this exact opt-in,
Factory never publishes it. Recording, finishing, checking health or opening
Operations does not publish anything, even when opted in.

Inspect and explicitly approve the frozen outbound plan:

```sh
factory deploy mirror-plan <deployment-id>
factory deploy publish <deployment-id> --approval <the-plan-digest>
```

The Operations timeline's **Review mirror plan** opens the same repository,
environment, full commit SHA, recorded status and verification bit for approval.
Only clean releases with full immutable commit SHAs can be mirrored. A changed
destination, tier, status or verification requires a fresh plan and approval.
Agents also need the exact `deploy.publish` grant and scope reach; neither `*`,
`deploy.*` nor the built-in foreman includes this outward-write permission.
Roles prevent accidental actions, not access by the machine's owner.

The L4 publisher uses `gh` on the daemon's PATH with its own authentication
for `github.com` and repository Deployments read/write permission. It creates
metadata with task `factory:mirror`, `auto_merge: false` and no GitHub commit
context requirements; these are not a substitute for Factory's release gates.
It publishes the recorded state (`in_progress`, `success`, `failure`, or
`inactive`) with `auto_inactive: false`, leaving other GitHub deployments alone.
It does not run a release or manufacture a deployment, run, health sample or
SLA observation. No private deployment reason, check output, source path,
actor text or Factory token is sent. The initial payload records the Factory
deployment id, scope and initial verification bit; status receipts identify
each later approved snapshot by its digest.

**GitHub emits deployment webhooks.** Repository integrations may react even
to metadata-only deployments. Review those integrations before opting in;
`factory:mirror` is a label, not a security boundary. See GitHub's
[deployment API](https://docs.github.com/en/rest/deployments/deployments).

Approved, created, published and sanitized failed receipts are immutable in
the instance database. The timeline links the repository and shows whether
the current plan was published. Successful retries return their persisted
receipt without another write; retries after a crash discover the remote
deployment by Factory id, scope, SHA, tier and environment, and discover the
status by approval digest. Conflicting identities fail rather than duplicate.
Requests have a 30-second deadline and a 2 MiB response cap, with a 90-second
total publication deadline and at most 32 pages of 100 rows per lookup. A
bounded lookup that cannot prove absence refuses creation. Failures never
copy provider stderr into receipts; correct authentication or permissions and
retry the current approved plan. Only one publication runs at a time.
`GET /api/deployments/<id>/mirror-plan` is read-only; publication is the explicit
`POST /api/deployments/<id>/publish` with `{ "approval": "<digest>" }`.

**The tab** is Process › Operations (`#<scope>/proc/environments`; a link to its
old place under Infrastructure still opens it), its first section Server
status, narrowed by
the rail's scope: environment cards in promotion order (status and since,
current and deploying release, uptime 24h / 7d / SLO window against target,
error budget, last check, a 24-hour strip per check, incidents, the DORA keys
and MTTR); the deployment timeline, running first, failed and rolled-back ones
standing out, with who, via, duration and verification; and the release
catalogue. Polled every 30s and refetched on `deployment_updated` and
`environment_status_changed`. `GET /api/environments?scope=` answers it.

Server status counts environments that are up, down or unknown and names
those that need attention. The Inbox links a down environment to its scope
until the checks recover. HTTPS cards show the certificate expiry from
Important Dates, including whether the last probe failed. Response times come
from the individual checks.

Sites only need a URL and checks. For public GitHub Pages, `github_pages`
names the repository. Once an hour and at startup Factory asks GitHub's
public deployments API for the most recent successful `github-pages`
deployment among the latest five. It shows the date and revision, or a dash
if unavailable. This read is independent of `github_deployments` and the
health check. For a VPS, `server_metrics` names the existing scope metrics
source. The card reads `reported.<source>.server_scan_age_hours`,
`server_update_backlog_days` and `server_critical_findings`. A scan at least
48 hours old, updates pending for seven days, a critical finding or missing
scan evidence calls for attention.

For example, in the ai-cards scope:

```yaml
scope:
  environments:
    - name: aidevelopercards-website
      tier: production
      url: https://aidevelopercards.com
      github_pages: ingo-eichhorst/aidevelopercards.com
      checks:
        - { kind: http, path: /, expect: 200, body: "<title", every: 5m, timeout: 15s }
    - name: aidevelopercards-app
      tier: production
      url: https://app.aidevelopercards.com
      server_metrics: ai-cards
      checks:
        - { kind: http, path: /api/health, expect: 200, every: 5m, timeout: 15s }
```

For irrlicht.io use `github_pages: ingo-eichhorst/Irrlicht` on the website
environment in its own scope.

**Web analysis** (`#431`) is the tab's second section: who visits the public
sites, counted without a third party and without storing anything in the
browser. Three parts, and the daemon is only the last. A collector on a public
server counts and keeps daily totals (`examples/web-analysis`). The scope's own
tooling, a scheduled `shell` task, fetches the totals with a token and writes
them to a file. The scope names that file and Factory reads it fresh on every
call:

```yaml
scope:
  web_analysis:
    file: .factory/metrics/web-analysis.json   # relative to the scope
```

Keep the daemon on the private network. The collector never calls it. The
document is the collector's export (`version: 1`,
`generated_at`, `zone`, `sites`), plus three optional keys the fetch may add:
`collector`, its public address, which fills in the tracking code, and per site
`comparison: { with, days: { "2026-12-26": { visits: [ours, theirs], views:
[ours, theirs] } } }`, shown while an older service is being replaced, and
`history: { source, from, to }`, when the fetch put that service's own days
before the collector's: the page says whose they are, and shows visitors as
unknown rather than zero for days that have visits only. A file
that is missing, over 16 MiB, outside the instance, in a `secrets` directory or
not that document is a reason on the page, never a failed start or request.
`GET /api/web-analysis?scope=` answers with the scope's and its descendants'
files. The page cuts everything else out of the daily totals: periods, trend,
origins, sources, countries, pages, languages, devices, browsers, hours,
weekdays, the latest visits and a CSV download.

**Metrics.** `web_visitors` and `web_page_views` are available to goals and
dashboard tiles. They sum `visitors.all` and `views.all` across the selected
subtree for the last 14 complete days by default (`day`, `14d` or `90d`).
One visitor returning on a different day counts again. The daily series use
the collector's calendar. Missing days between observations count as zero.
Missing coverage, duplicate sites, incompatible days or exports at least two
hours old give a reason instead of a partial total. Days up to a site's
`history.to` are an older service's: both metrics leave them out, and a window
that reaches back to them gives a reason too.

**Funnel** is the section after it, from the same file: how many visitors reach
each step on the way to a site's goal, and where most are lost. The main path is
drawn as a funnel, and so is each path that branches off it; below are a
histogram per step over the same period, and where the visitors came from and
which devices they use, out of the visit totals. Only the scope
knows its steps, so its fetch writes them, per site:
`funnel: { note?, steps: [{ id, label, hint?, since?, of?, days: { "2026-12-26":
3 }, parts?: [{ label, days }] }] }`. A step is held against the one before it; a
step with `of` branches off and is held against the step it names. `since` is the
first day a step was counted: a share covers only the days both of its steps
were, and what is not counted yet is never shown as zero. A step counted for only
part of the period is dashed instead of drawn to scale; the first period on the
page, "Since …", begins on the day every step was counted. The collector counts
steps before there is an account (`kind=step`, once per visitor and day); the
rest is whatever totals the site's own database gives.

**Factory's own environments.** `.claude/skills/release/scripts/release.sh`
records every release with the company daemon, whichever environment it went
to: `deploy start` before the swap, `deploy finish` once the environment is
up and reachable (a start the old CLI could not record is recorded whole at
the end), a failed release as failed. It never fails a release because the
daemon could not be reached. An environment listens on loopback only, where
Tailscale Serve reaches it, unless a person released it with `--bind <LAN
address>`; later releases keep whichever it is. `envs.conf` still gives the
scripts their ports and policies; the `environments:` declaration above, with
the real Tailscale URLs, belongs in the `factory` scope's config once a daemon
that reads it is installed.

**Not yet:** live authored-environment migration, alerting beyond Factory's own events, external
monitoring as a check source, and more than one host.

## Tasks and runs

A **task** is the standing intent: what to do, where, with which agent, and on
what schedule. A **run** is one attempt at it — the session it opened, what it
reported, when it ended.

Running a task a second time makes a second run. A task that failed and is
started again has two runs, numbered `attempt 1` and `attempt 2`, and both are
kept with their own journal, their own outcome, and their own terminal
transcript. The task itself mirrors the newest run, so a list stays cheap to
read; the history lives on the runs.

Creating a task does not start it. There is no queue behind `pending` and no
capacity for a task to wait on: the scheduler starts only a scheduled slot
that has come due (or a queued retry), so an unscheduled task stays `pending`
until someone runs it -- `--run` on create, `factory task run <id>` later, or
the Run button. `task create` says which it is, the task's page says so while
nothing has started it, and the dashboard's **Due** figure counts only what
the scheduler will actually fire -- the same number as Line's
`flow.queue_depth` -- with manual tasks named beside it, not in it (`#124`).

### No task without an estimate (#476)

Whoever creates a task says how long one run will take: `--estimate 40m` on
the CLI, `estimate_seconds` or `estimate` over HTTP, the Estimate box in the
web form, `~40m` at the start or end of a Telegram message. Without one the
task is refused, and the answer names the option and a value:

```text
a task needs an estimate of how long it will take: pass --estimate
(estimate_seconds over HTTP). Work like this is usually 50 min to 3 h, from 12
tasks. Proposed: --estimate 80m, or --estimate auto to take it as it is
```

The proposal is the reference class triage already uses (#168): finished tasks
of the same scope, category and agent. `--estimate auto` takes it as it
stands; the web form has it filled in with its reason, so creating the task
confirms it. With fewer than five finished tasks there is no proposal, and
whoever asks has to say. In Telegram a message without an estimate starts
nothing: the answer asks how long it may take, with the proposal (or three
lengths) as buttons. `GET /api/estimate?scope=…&agent=…&category=…` and
`estimate.propose` on the socket answer the same.

- **One number is a range.** `--estimate 40m` means 40 minutes give or take
  half of it, because a range of one second is never met. `--estimate-low` and
  `--estimate-high` set a range of your own; both take `40m`, `1h30m` or plain
  seconds.
- **What Factory creates itself is never refused**: workflow nodes, triage,
  remediation, improvement, benchmark, promotion and recovery tasks, reviews
  and decisions. They take the definition's estimate, otherwise the reference
  class, otherwise the complexity table.
- **A scheduled task follows its own finished runs**, their median between the
  fast and the slow ones, unless a person set its value.
- **The agent confirms.** Its first report may carry its own estimate
  (`factory task report <id> --status running --estimate 40m`). Where the
  task's value is only the table's it has to: the first report without one is
  refused once, with the reason, and the next is taken either way, because a
  run must never fail over its estimate. An agent without a model is not
  asked. The run keeps the first value (`original_estimate`) and the agent's
  (`agent_estimate`) beside each other.
- **Every estimate says where it came from**: `given`, `history`, `table` or
  `agent`, on the task and on each run. The metric
  `estimate_accuracy.<source>` measures each on its own.
- An estimate can be changed, and `task edit --estimate auto` goes back to the
  proposal, but it cannot be taken away. `--no-estimate` is gone.

**When you upgrade:** scripts that create tasks have to pass an estimate from
now on, or they are refused. Open tasks without one are filled once, in the
same order, marked as filled in, and journaled; finished tasks are not
touched.

### A failure is Blocked; closing is a person's act (#122)

A run that fails stays `failed` -- the attempt really did fail, and every
`FailKind` says why. Its **task** does not: it goes to `blocked`, with
`failure` (the fail kind, the run, the attempt) mirrored beside the run's
`error`, because Blocked is the one column a person has to act on. The
board's card says which kind of block it is -- *attempt 2 failed: ran past
its timeout* reads differently from an agent waiting on a question. It is
never a blocked *run*, so `blocked_timeout_seconds` never finds it and it
cannot time out into another failure.

A scheduled task keeps its retry streak: while a retry is queued it stays in
Scheduled and says it is retrying; once the retries are used up, or with
`retry: none`, it is blocked on the failure instead of looking healthy. Its
schedule keeps firing, and the next run that succeeds clears the block.

A blocked timeout is never retried, whatever the policy: the run was waiting
for a person -- an answer or an approval -- and a retry would only dispatch an
agent to end up waiting on the same thing again, burying what the first
attempt asked under a newer one. It ends any streak in progress and leaves the
task blocked on that attempt, where `factory task answer <id> "<text>"`
resumes its conversation with the answer.

Closed is `done`, or closed on purpose with a reason -- never the default
outcome of a failure:

```sh
factory task close <id> --reason not_planned --note "the client dropped it"
factory task close <id> --reason duplicate --duplicate-of <other-id>
factory task close <id> --reason completed      # it was done by hand
factory task reopen <id> --reason "worth another go"
factory task list --status failed               # blocked by a failed run
factory task list --status closed               # done or cancelled
```

`POST /api/tasks/{id}/close` takes `{reason, duplicate_of?, note?}`,
`POST /api/tasks/{id}/reopen` `{reason?}`. Closing works with no run at all
and is refused while a run is active (cancel it first); it is journaled
(`closed`) with who closed it and the note, and needs the `task.close`
grant, which also covers reopening. A person cancelling a running task still
closes it, as *won't do*. A new run clears the close record and the failure,
like every other mirrored field. Tasks stored as `failed` before this are
moved to blocked-on-that-failure when the daemon starts (`migrated` in their
journal).

Everything a task carries can be set when it is created and changed afterwards
— scope, agent, schedule, labels, and how patient the daemon is with it:

```sh
factory task create "nightly sweep" -i "..." \
  --scope demo --agent assistant --estimate 20m \
  --schedule "0 3 * * *" --timeout 1800 --ack-timeout 120 --label area=infra

factory task edit <id> --agent scratch --schedule "every 15m"
factory task edit <id> --no-schedule --default-timeouts
```

`--ack-timeout` is how long the agent has to say it has started; `--timeout` is
how long the whole run may take. Both fall back to the instance defaults.

A cron schedule's fields are read in UTC unless `--timezone` names an IANA
zone, in which case they are that wall clock's: `--schedule "0 9 * * 1"
--timezone Europe/Berlin` is nine o'clock in Berlin every Monday, in summer
and in winter, and its UTC firing moves with the clock change. On the two days
a year the clock jumps, a firing that falls in the spring-forward gap runs at
the first minute after it, and one in the autumn overlap runs once, not twice.
`--timezone` goes with `--schedule` — an edit restates the whole schedule —
and a name Factory does not know is refused when it is set, not discovered
when it fails to fire. An `every` schedule is an interval and takes no
timezone.

```sh
factory task edit <id> --pause-schedule    # keep the schedule, fire nothing
factory task edit <id> --resume-schedule   # next firing counted from now
```

A paused schedule keeps its expression and the slot it would have fired, and
nothing -- neither a slot nor a queued retry -- fires until it is resumed.
Resuming counts the next firing from the moment of resuming, so the slots
that passed while paused are not caught up in a burst. The same holds for
slots that pass while the task's previous run is still going, or while the
daemon is down: the overdue slot fires once, late, and the journal records the
ones after it as a single `schedule_skipped` entry with how many, the first
and the last.

```sh
factory task run <id>          # a retry is just another run
factory run list <id>          # every attempt, newest first
factory run show <run-id>
factory run log <run-id>       # that attempt's journal
factory run output <run-id>    # its terminal, live or from the transcript
```

Only one run of a task can be in progress at a time — two attempts at once
would race for the same working directory — so starting a second is refused
until the first ends or is cancelled.

### What a run used (#117)

Every run records what it used — tokens by type, API-equivalent cost with the
price table it was priced by, the model — as the **session observer** saw it.
Factory never reads a harness transcript, never learns a harness's file
layout, and never talks to an observability tool directly. Usage reaches it
through one door, L2's `Observer` (#467), which answers in the versioned
contract `factory_core::usage::SessionUsage` (schema 1, cumulative per harness
session). L2 publishes the answer as the fact `SessionUsageFact`, and L3 and
L4 read it there. An observer may also name a digest of its own record of a
session; Factory keeps it with the run's readings.

The observer answers four questions: `usage` of a session, the `sessions` on
this host, how the AI `accounts` in use stand, and a session's tool `access`;
`watch` is an early hint that one of them changed. Each answer is a value,
"not supported", or an error with its reason, and an observer that is silent
for five seconds has failed. Whatever is missing is *unknown* with that
reason; no run fails for it, or waits longer than that. An observer hands over figures,
states, ids and fixed codes, never what was said in a session, and its word
is shown and kept as evidence but never authorises anything. Choose it in the
root's `.factory/config.yaml`; a name nobody registered stops the daemon at
startup, like `knowledge_provider`:

```yaml
daemon:
  session_observer: herdr   # the default; `none` switches observing off
```

The built-in `herdr` observer lists sessions from herdr's own panes, and has
no source for `accounts` and `access` yet. For usage it asks a plugin:
whichever installed herdr plugin offers an action called `usage`
(Irrlicht's) is invoked over herdr's socket API with the
run's pane as `context.focused_pane_id` — the pane reaches the plugin as
`HERDR_PANE_ID` — and its stdout is read back from the plugin command log.
`herdr plugin action invoke` itself cannot be used: it has no pane argument
and acts on whichever pane is focused. Nothing names the plugin; installing or
removing it takes effect on the next run. With two plugins offering `usage`,
`FACTORY_HERDR_USAGE_PLUGIN` picks one. A read is bounded to five seconds.

A run inside an OpenShell sandbox is out of the plugin's sight: the host has
neither the harness's process nor its files. It is asked for its own account
instead. Factory's per-run settings give a sandboxed `claude-code` run a
status line, the documented place Claude Code hands out its session's running
cost; the command behind it (`factory task usage-line`, which shows nothing)
keeps that as a usage document in the sandbox, and L2 reads the file with
`openshell sandbox exec` before the sandbox goes, whichever observer is
chosen. So such a run has
a cost, priced by `claude-code@<version>`, and no token counts: Claude Code
gives a running total only of the money. It is the harness's own word from
inside the sandbox, where the agent could write the file too, not an outside
observation. The sandbox is new with the run, so the baseline is nothing used;
a resumed conversation brings its earlier cost along, which the command takes
off, going by what the status line shows before the first reply. The last
reading is taken a moment after the run reported its end, so the reply that
reported it is in and anything said after it is not. An image whose `factory`
predates the command, and any other agent in a sandbox, leave the run unknown.

A run is read three times: once its session is up and before the task is
handed over (the **baseline**), at every turn end the harness reports, and as
it ends, before the session is closed. Each reading is kept append-only
(`factory run usage <run-id>`), answered or not, and the run's `usage` is the
difference between the baseline and the newest reading that answered — so a
pane reused from an earlier run is never billed twice. Once a reading has seen
the run end, a later one of the closed session changes nothing. Rules:

- **Never a guessed number.** A count the observer could not see is `?`, and a
  total with one unknown part is unknown. A run whose observer had no answer is
  `unknown` with the reason, never `$0.00`; so is an AI agent's run in whose
  pane no harness session was ever seen.
- **A script is a measured zero.** The `shell` agent starts no model, so when
  the observer looked as its run ended and no reading ever saw a harness
  session, the run used nothing: `$0.00`, marked `no_model`. An observer that
  could not look leaves it unknown. A harness the command starts itself is
  counted when a reading sees its session; one that came and went between two
  readings is missed. Spend counts a script's run; `unit_cost`,
  `tokens_per_run` and cost forecasts leave it out.
- **A lower bound says so.** Figures as of a turn end because the last
  reading failed are marked partial ("at least"), and so are those of a run
  that lost sight of a session. A harness process seen before its conversation
  existed, with nothing measured, is not one of those once the conversation is
  there.
- **Prices are snapshotted.** Every cost carries its `pricing_source`.
- Subagents are listed apart from their parent in the contract and are added
  to it.

**Standing agents are booked too (#467).** What a permanent or temporary agent
uses outside any run is read every ten minutes while it is up and once more
right before Factory ends its session, and kept as rows of its own: one per
agent, provider account and hour. They stand in the same sums as the runs, by
the time they were read — into the scope's and the provider's row, and as
`<scope>/<agent> (standing)` or `(standing agents)` where a group means runs.
`unit_cost`, `tokens_per_run` and every estimate stay about runs alone.

- **Nothing is counted twice.** Use is counted per harness conversation. What
  a run read of a conversation is the run's, and nothing of that conversation
  is booked here while the run is open, so an agent that works on a run is in
  the costs once.
- **Nothing is made up.** What a conversation had used before booking began,
  before its session was resumed or before anybody could look is not booked,
  and the row says "at least". So does a session that ended without a last
  reading, unless its conversation comes back and is read then.
- **No answer is unknown, with the reason**, until a later reading answers;
  cumulative figures make up for the gap then.
- An agent whose harness starts no model is not asked. Sessions Factory did
  not start are not booked.
- **A task it opened for its own work (#476) has its own part.** The session is
  read when the task is opened, every ten minutes and when it is closed. What it
  used in between is the task's and not booked here, so a sum is the same
  whether an agent opens tasks or not. If the session goes on in another
  conversation meanwhile, the task keeps what it used in the first. A task whose
  start could not be read is listed as unknown, and its use stays with the
  agent. One whose tokens have no price is a cost that is missing, for the
  totals and for a budget, as with a run. `factory cost` and a
  row's `direct` say how many such tasks are in a sum and what they cost, and
  `factory cost --direct` (`direct=true` over HTTP) shows them alone.

```sh
factory run show <run-id>        # the usage block
factory task show <id>           # every run's usage and the sum
factory cost --by issue --since 7d   # task | issue | scope | agent | provider | workflow
factory cost --by agent --scope projects/factory --since 2026-09-01
factory cost --by provider --since 30d
factory cost --by workflow --since 7d
```

`GET /api/costs?group_by=&from=&to=&scope=`, `GET /api/tasks/{id}/usage` and
`GET /api/runs/{id}/usage` answer the same. Grouping by `issue` reads the
task's `issue=<n>` label; grouping by `workflow` (#164) reads the task's own
`workflow_origin.workflow_id`, labelled with that workflow definition's name
-- `(no workflow)` for a standalone task, `(deleted task)` when the task
itself is gone (its workflow is unknown, never "standalone"). Both
`factory cost` and `GET /api/costs` read the L4-owned `CostReport` fact port,
the one path every consumer of spend -- CLI, HTTP, Budget and `cost_week` --
calls. The plain schema lives in L0; aggregation lives in L4, with no second
aggregate store. Sums are over the runs and standing agents that knew the
number, and beside them is how many did not: an unmeasured one is counted,
never dropped and never free. A row's `standing` says how many standing agents
are in it, their part of the cost, and how many are unknown or a lower bound;
a budget or `cost_week` with one of those is as incomplete as with an
unmeasured run, so the month booking begins reads "at least". The registry metrics `unit_cost`, `tokens_per_run`, `cost_week` and
`estimate_accuracy` (#168) read the same usage and run data (see "Goals").

Each group's row also carries its own estimate-vs-actual (#168):
`estimated_runs` (how many of the group's runs carry an `original_estimate`
at all), `within_range` (of those, how many terminal ones landed inside their
own `[low, high]`), and `median_actual_over_expected` (the nearest-rank
median of actual wall seconds over the estimate's `expected`, over the same
terminal ones). A run with no estimate is in none of the three -- it has no
range to have missed, never a silent zero. `factory cost --by …` prints them
as an `ESTIMATE` column (`3/5 in range, 1.20x median`, or `-` when nothing in
the group carries one); `GET /api/costs` carries the same fields on every
`CostRow`.

Every task carries a time estimate (see "No task without an estimate"), and may
carry a low/expected/high cost beside it. The CLI accepts `--estimate-low`,
`--estimate`, and `--estimate-high` (and the corresponding `--estimate-cost-*`
flags). A single number from before #476 remains a point range.
The effective original estimate is copied onto each run, so later task edits
do not rewrite history. At the first turn end Factory records one re-estimate
from completed runs with the same canonical scope, agent, and task category,
using low/median/high first-turn-to-final factors. With no usable cohort it
records why the re-estimate is unavailable. Run usage compares each run's
wall time and cost with the range it started with, including the
actual/expected ratio and whether the actual landed inside the range; active
time is reported beside them, and has no estimate of its own to be compared
with. A task compares the sum of its runs' actuals with the sum of those same
runs' ranges, and leaves the comparison out when a run carries no estimate.
Every attempt carries the estimate it started with, so a retry adds a second
range beside the failed attempt's: the task's figure answers "these runs
against their estimates", and each run's own comparison is the one to read
for a single attempt.
Neither claims a verdict before it is final: wall time waits for the run to
end, and cost for a complete run-end reading.

For subscription accounts, positive changes in a provider's rate-limit window
are attributed to the runs active during that observation interval in
proportion to their measured token growth. One positive consumer is `direct`;
several are `apportioned`. A measured zero-token run is excluded from the
division, while a missing baseline or token measurement leaves that exact
account/window/interval explicitly unknown. Known shares and unresolved gaps
are both retained, so a later allocatable interval never hides an earlier one.
Intervals are bounded by when the runtime sampled each reading (the contract's
`sampled_at`), not when Factory asked, so a cached or delayed answer is charged
to the runs active when it was sampled; a runtime that gives no sample time
has the request time stand in.

Runtime-specific structured observation work remains an upstream integration;
Budget and Scenario measurements do not depend on that future API.

### Monthly budgets (#164)

L6 Direction's **Budget** tab shows month-to-date spend per scope,
agent, issue, workflow or provider account. Author limits in the instance
root's `.factory/budgets/limits.yaml`, using stable scope **ids** from
the scope's `.factory/config.yaml` (`scope.id`), not names or paths. The
Budget cards also display each id:

```yaml
version: 1
scopes:
  company-stable-id: { monthly_usd: 500 }
  project-stable-id: { monthly_usd: 75 }
```

Missing file or entry means **no authored limit**, never a guessed provider
allowance. Zero is a real limit. Unknown fields, duplicate ids, unsupported
versions, negative/nonfinite limits, nonregular files and files over 1 MiB
are refused explicitly. Unrecognised scope ids remain authored and are
reported as findings. Factory never creates or rewrites the catalogue;
hand edits take effect on the next read, without restarting the daemon.
See `examples/budgets/limits.yaml`.

USD, UTC calendar months. A limit covers its scope and descendants by
`Scope.path`, never a name prefix. A child limit is an additional independent
cap, not a replacement for its parent's. Parent/child spend overlaps:
**never sum the cards**. Selecting a subtree also shows any authored
ancestor caps, explicitly including their spending outside that subtree.
The separate selected-spend total has no such overlap.

Runs are assigned to the month and UTC day they **started**, using the same
`[from, to)` window as costs; historical frozen USD is never repriced. The
observed burn-down is daily known remaining budget, with a disclosed linear
plan; month-end pace extrapolates that measured spend, not an assumed token
price. Unknown/partial/unpriced runs prevent a safe under-budget verdict,
remaining amount or projection. Runs whose task/current scope cannot be
recovered are explicitly unattributed: they might belong to the selected
subtree, so that uncertainty also prevents a safe verdict. Known spend
already above a cap is definitively over, even when the remainder is unknown.

```sh
factory budget --scope projects/demo --by scope
factory budget --by workflow --json
```

`GET /api/budget?scope=&group_by=scope|agent|issue|workflow|provider` and the
socket `budget` request return the same report (default grouping: scope).
Like the existing cost read this is read-only, with an explicit authorization
arm; it does not create a new role grant or imply agent roles are a security
boundary. Authored budgets are included byte-for-byte in backup snapshots,
loader verification and restore, not treated as daemon-owned runtime state.

#### A budget that holds new work (#471)

A budget only reports. Each of these is optional, off when it is left out, and
a file without them means what it always did:

```yaml
version: 1
scopes:
  project-stable-id:
    monthly_usd: 75
    on_exceeded: hold      # report (default) | hold
    counts: api_price      # api_price (default) | plan_price
    warn_at: [50, 80, 100] # percent; each is said to the owner once a month
    run_usd: 5             # what one run may cost
exempt_tasks: [backup-task-id, alert-task-id]
```

- **`on_exceeded: hold`.** Once the known spend of the month reaches
  `monthly_usd`, no new run starts in the scope or in one below it, whoever or
  whatever asks for it: a schedule, a retry, a workflow or a person. Runs that are
  going finish. So that they can, what Factory starts itself for them still runs:
  the review of a run, the orchestrator's decision on a question, and what the
  owner told it to carry out. An approved run goes on, too: it exists already. A
  held task is `pending` and waits like one that waits for a slot: it says which
  budget holds it, since when and until when, journaled once as `budget_held`. It
  starts by itself when the month (UTC) is over, the limit is raised or it is
  released; a schedule that came due several times meanwhile starts one run
  (`budget_slots_passed`), and a `--continue` still goes on with its attempt.
  `task run` on a task that is held is refused with the reason, and so is an answer
  that needs a new attempt, so that no answer is lost. Spend is read at most every
  30 seconds, so a limit can be passed by the runs that start meanwhile and by
  those that are going. Standing agents are neither held nor stopped.
- **Unknown never holds.** Only what is known is compared with the limit. Where
  runs or standing agents without a known cost are at least one in twenty of those
  that used a model, the spend is shown as "at least": a lower bound.
- **Release.** `factory budget release --task <id>` lets one task run in spite of
  every budget, `--scope <scope>` lets that budget go, both for the rest of the
  month and only by the owner, with an optional `--reason`. The Budget tab and a
  held task have a button for it. A release is recorded in the task's journal, or
  for a budget under `factory task log factory:budgets`; there is no taking it
  back, but `exempt_tasks` and the limits are read afresh every time. A released
  task still may not cost more than `run_usd`.
- **`run_usd`.** Every two minutes the daemon reads what each running run under
  such a limit has cost so far. At 80% it types one message into the session: save
  your work and report (`cost_warning`, as with the warning before a timeout).
  Over the limit it stops the run as a timeout does, as failed with `cost_limit`.
  It is not retried, because a retry would cost the same again; `task run
  --continue` resumes it. A run whose cost is unknown is never stopped. With
  several limits over one run, the tightest counts.
- **`counts`** says what the figures are. `api_price` is the API list price of
  the tokens, also for work on a subscription, which is therefore never free.
  `plan_price` counts work on a subscription as its share of what the plan costs:
  the part of the weekly rate-limit window a run is known to have used, times the
  plan's price for a week. It needs the account's price,
  `infrastructure.providers[].plan_monthly_usd`. Work on an API key counts at its
  price either way. Where the share or the price is not known, the run is
  unknown, never free: with several runs at once on one account shares often
  are, and a standing agent's on a subscription always is. Every place that shows
  a limit says which of the two it counts.
- **`warn_at`.** The highest step a budget has reached goes to the owner through
  the channels of [the outbox](#messages-to-the-owner-the-outbox-463) as kind `budget`, each
  step once a month. A budget that holds is a `question`, whether or not
  `warn_at` names 100, until it is released.
- **`exempt_tasks`** are never held and never stopped for what they cost: a
  backup, an alert, whatever protects the instance. What they cost still counts.
  The ids are the full ones of `factory task show`; one that no task has is a
  finding in the Budget tab.

Nothing here stops work by being broken. A limits file that cannot be read holds
no new task and releases none that waits; spend or releases that cannot be read
hold nothing.

L6 owns the limits and never learns of a run; L4 reads them as authored data,
compares its own spend with them at dispatch, and answers `BudgetHoldsFact` for
the Budget tab.

### Budget policy and measured Scenario costs

A policy control can use `evidence: [{check: budget_within}]`. It checks
every authored cap on the selected scope and its ancestors. Each ancestor's
spend covers its entire subtree, including siblings outside the selection.
A definitive overrun is open; fully measured spend within every cap is
satisfied. Missing limits, malformed configuration, unknown, partial or
unattributed spend leave the control open with an explicit
`budget_within: unknown` reason, never an inferred safe verdict.

Scenario's cost drivers use the same L4 `CostReport` fact port as Budget,
with the finished-run cohort `(from, to]` (default: trailing 28 days).
`unit_cost` spreads fully measured finished-run USD, including failures,
over the costed runs that ended done; `tokens_per_run` is the mean fully
measured token count. Registry metrics keep measured-subset values and
disclose missing/partial coverage, but Scenarios require a complete baseline.
An absolute slider override cannot turn absent measurements into a forecast.

Weekly USD = effective throughput × measured unit cost. Weekly tokens =
effective throughput × measured tokens/run; there is no assumed token price.
Missing or invalid measurements omit that outcome with a reason, not zero.
The Scenarios panel enables cost/token sliders when their measured baselines
exist, and offers sensitivity charts for throughput, weekly USD and weekly
tokens. Reports and `POST /api/scenarios/whatif` respect the selected scope
and descendants; the latter accepts an optional `scope` alongside `scenario`
and `drivers`, defaulting to the whole instance for existing clients.

## Workflows

A workflow is reusable Process-level intent: a scoped, finite DAG of ordinary
task templates. A workflow run keeps an immutable snapshot of the definition
revision it started with. Every executable task and review node has a real
task from the start. Roots run immediately; downstream tasks remain pending
under **Scheduled**, showing "waiting on <upstream title>". Gate, approval
and expand nodes are daemon evaluators, not harness tasks. Their eligibility
remains the graph's decision: a gate must pass, and a review is released by
the subject's verifier rather than waiting for the subject to become Done.
Fan-out starts every newly eligible node and fan-in waits for every parent.
A failed or cancelled task stops the attempt and leaves downstream nodes
`skipped` -- a task blocked by a failed run is a failed node, even though
the task itself waits in Blocked for a person; a task blocked on a question
simply pauses it. The task remains authoritative for
all of these states, including after the run itself has an outcome: a sibling
still running when the run fails keeps moving to its own `done`/`failed`/
`cancelled` rather than freezing, and a task deleted out from under an active
node fails that node truthfully instead of leaving it pending forever.

Workflow definitions and runs are daemon orchestration state. They are stored
in additive tables in the instance root's `.factory/factory.db`, never in a
scope config or browser storage, even when that scope uses a plugin task store.
Each spawned task carries `workflow_origin` with the definition, run, and node
IDs. The run persists its chosen task IDs before task creation and records
each successful creation, so restart reconciliation repairs an interrupted
creation using that exact ID without regenerating a deliberately deleted task.
Legacy IDs without receipts are conservatively treated as already created.
A row neither table can decode is skipped (and named in a warning) rather than
failing the whole list or recovery pass; fetching it directly is still an
error, but only for that one id.

**A `workflow.run` grant is not a way to launder the caller into the owner's
authority over tasks.** A run remembers who started it (the owner, or a scoped
agent) and re-checks that actor's *current* role -- not a snapshot of what it
could do at the moment it clicked Run -- against the same `task.create` and
`task.run` authority a hand-typed request would need, every time a node
spawns: the first preflight before anything is persisted, and again at every
later release a downstream fan-out or a restart recovery makes. A role that has
since lost the grant fails just that node (recorded as its error) rather than
the run silently keeping the authority it started with.

Waiting is a one-shot `after: [<task id>, ...]` trigger, exclusive with a
time schedule. Outside workflows, `factory task create "<title>" --after
<id>` (repeatable) starts once every upstream task is Done. Inside workflows,
only the graph releases it, including named exits and required control steps;
the generic dependency scheduler cannot bypass those decisions. Waiting
tasks are not due and do not count in Operations' `flow.queue_depth`.
Conditional tasks say which forward route may skip them. Untaken branches
and all remaining waits at workflow cancellation or failure close as
`not_planned`, including abandon-cancel (which leaves admitted children alone).

`factory task run <id>` refuses a waiting task. An intentional early run needs
`--override-wait --reason "<why>"` (`task.run` and HTTP use `override_wait`);
the journal records the actor, reason and overridden upstream IDs. It does
not override static dependencies outside workflows or the run's control plan.
Parent outputs are still bound at dispatch, not upfront creation, and rebound
for each feedback run.

The web UI exposes **Workflows** beside **Tasks**: the definitions and their
recent runs, the canvas, and an inspector, side by side from 1000 px up and
stacked below that. The toolbar shows only what applies to the current
selection; duplicating and deleting are in `…` menus. Its canvas supports moving,
connecting, duplicating and deleting task nodes, with pan/zoom, zoom/fit
controls, and a properties inspector. A Design/Run toggle switches between
editing the live definition and viewing one specific run: Run mode renders
that run's own immutable `definition` snapshot with live status overlays,
read-only, so a canvas edited since a run started is never what the run
appears to be doing. A "Recent runs" list beside the definitions picks which
run Run mode shows; starting a run switches to it. The ordered textual
summary and keyboard node/edge controls carry the same graph for people who
do not use the canvas, including a link to any node's spawned task. The
workflow panel edits the declared **inputs**, and a task node's inspector
edits its ordered `check:` and `agent:` **exits**. The canvas draws each exit
as a labelled conditional edge with its order, condition and (for a backward
exit) round budget. Run mode distinguishes nodes skipped by a route, shows a
routed node as `done → target`, and still shows each backward round, links to
the tasks earlier rounds superseded, who sent the work back, and the values
the run was started with.

A node's task is dispatched with its **direct parents'** outputs, never a
transitive ancestor's — computed at dispatch from that moment's workflow-run
state, so it survives a restart without `recover_workflows` needing to know
about it. A harness agent (`claude-code`, `pi`, `codex`, `opencode`) gets a
labelled "Output from the workflow steps this task follows" section in its
prompt, one entry per parent with its title, node/task id, and result (or a
plain "no result reported"). The `shell` agent instead writes the same
outputs as JSON to a file and exports its path as `FACTORY_UPSTREAM_FILE`, so
a downstream command can do `cat "$FACTORY_UPSTREAM_FILE"` to see what its
parents said — the acceptance bar is that literal command. Either way, each
parent's result is tail-truncated to a byte budget first, so one noisy
upstream step can't blow up every prompt downstream of it.

### Dynamic expansion and integration (#180)

An `expand` node is a daemon-owned fan-out boundary. It does not run an
agent: its immutable `expand.children` list identifies the task nodes produced
from an Intake decomposition. The generated graph carries the parts' declared
dependencies, so independent roots may run together while a dependent child
waits until its predecessors have reached the integration branch. The web
canvas labels the node `EXPAND` and shows its child count in Design and Run
views.

`expand.join.tolerate` is the number of failed independent children the join
may accept; zero is the default `all_succeeded` behavior used by integrated
code plans. `expand.cancel` is `terminate` by default, which cancels running
children with their parent, or `abandon`, which leaves already-dispatched
children alone. Integration-backed expands also carry a bounded
`max_rework_rounds`: merge conflicts and acceptance failures return the
responsible child with the same task identity and a new run. A resumable
harness continues its session; other runtimes start a fresh run from the
current integration ref. All of this state—the base ref, merge ledger, checks,
PR URL and cleanup—is stored on the workflow run, so restart reconciliation
continues rather than opening a second PR or losing which branches were
accepted.

**Part workflows (`#235`).** An executable plan's `routing.workflow` names a
template that `start_decomposition_workflow` copies once per part, instead of
emitting one task node per part. A definition declares itself one with a
`part:` block, which says which node plays which role:

```yaml
# workflows/epic-part.yaml, abridged
name: epic-part
scope: factory
part:
  deliverable: implement   # its worktree branch is merged; rework goes to it
  terminal: review         # its `done` releases the merge
nodes:
  - id: implement
    task: { title: "Implement {{part_id}}: {{part_title}}", worktree: true, instructions: "..." }
  - id: review
    task: { title: "Review {{part_id}}: {{part_title}}", worktree: true, instructions: "..." }
    exits: [{ to: implement, agent: "concrete findings the implementer can fix alone", max_rounds: 5 }]
edges:
  - { id: implement-review, from: implement, to: review }
```

- **The contract.** It is checked when a definition with `part:` is stored,
  when an assessment names it, and again when the plan expands, so a
  template edited in between fails with the same words.
  - Exactly one **entry** node (no incoming edge) and exactly one
    **terminal** node (no outgoing edge), both task nodes. `part.terminal`,
    if given, has to be that node.
  - Exactly one **deliverable**: a task node that works in a worktree.
    `part.deliverable` names it. It may be left out only when one task node
    is the only one with a worktree.
  - No expand node: decomposition stays one level deep.
  - Every exit stays inside the template, and a backward exit is bounded as
    usual.
  - No input but the reserved part inputs, whether declared or written as
    `{{...}}`, and none of them spliced into a command the daemon runs (an
    exit's `check:`, a gate's command).
  - It must not open a pull request or mark one ready. The integrator owns
    the one PR. Factory cannot see this, so the template's instructions
    have to say it, as `epic-part.yaml`'s do.

  Refusals name what is wrong, for example `a part workflow needs exactly
  one terminal node (one with no outgoing edge); it has 2: review, docs`,
  `node "review" exit 1 leads to "ship", which is outside this part
  workflow`, or `node "implement" uses {{issue}}, which is not a part input`.
- **Reserved inputs.** Each copy's titles, instructions and label values get
  `{{part_id}}`, `{{part_title}}`, `{{part_instructions}}`,
  `{{part_acceptance}}`, `{{part_owns}}`, `{{part_interface}}`,
  `{{parent_title}}`, `{{parent_instructions}}` and `{{integration_branch}}`
  -- the local branch every part is cut from and merged into
  (`factory/issue-<n>`, or `factory/task-<id>`), or a sentence saying there is
  none in a scope that cannot make worktrees. A step that sends work back
  names its target as it is in the copy: `--send-to {{part_id}}-implement`,
  never the bare template id, which no longer exists. Underscores, not dots:
  an input name is `[A-Za-z_][A-Za-z0-9_-]*`, so `{{part.x}}` would not be a
  placeholder. A task node that uses none of them still learns its part. Its
  title gets `: <part title>` appended. The brief a part without a template is
  given (its instructions, "Done when", owned surface, interface and the
  parent request) follows the node's own instructions, or replaces them when
  it has none.
- **Expansion.** Every template node becomes `<part>-<node>`. Edges, exit
  targets and gate `subject`s are rewritten to match. Two parts whose ids
  would collide (`a` + `b-c` and `a-b` + `c`) are refused by name. `expand`
  leads into every root part's entry. For each `depends_on`, the
  prerequisite's terminal leads into the dependant's entry.
  `expand.children` lists every copied task node. Each copied task node
  carries `parent_task_id`, `decomposition_part` and the parent/part labels,
  as a single-node part does. Its agent is `routing.agents[<step>]`, else
  the template node's, else `routing.agent`. Its category is the node's,
  else the template's, else the item's. The part's `estimate_seconds` goes
  on the deliverable; other steps keep the template's estimates. In a scope
  that cannot make worktrees, every copy runs without one, as single-node
  parts do. Control-plan injection runs after expansion, so every copied
  task node gets its locked gates. `factory workflow lint` on a part
  workflow shows exactly that, over two sample parts (`b` after `a`), and so
  does the Policy tab's workflow enforcement. A control plan's `before:` rule
  naming a template step (`before: publish`) is checked against that step in
  every copy (`a-publish`). Each part is laid out as one row, and the canvas
  draws a labelled box around each part's nodes. A part workflow cannot be
  started as itself (`factory workflow start` refuses it): it would run once,
  for no part, with its placeholders still in braces.
- **Worktrees a step shares.** Factory resumes a step's session in its
  worktree, reuses that worktree for the next round, and releases it at the
  end only while its HEAD is still on the branch Factory made for it. So a
  step that needs another step's work, like `epic-part.yaml`'s review, points
  its own branch at it (`git reset --hard <their branch>`) and diffs against
  `{{integration_branch}}`. It never detaches HEAD or switches branch.
- **Integration, per part.** `IntegrationPart.node_id` stays the
  **deliverable**: the newest run of that node supplies the worktree and
  branch to merge, `merged_nodes` is keyed by it, and a merge conflict or
  failed combined check is sent back to it. The new `terminal_node` names
  the node whose `done` releases the merge. A part is merged once its
  terminal is done in the current round, with its exits decided, and every
  part it depends on (read through the graph, gates included) is already
  merged. A part's own later steps never wait for its earlier ones to be
  merged. A dependant's entry waits until each prerequisite's terminal is
  done **and** that part is merged.
- **Rework after integration.** The deliverable is continued at once with
  the integrator's feedback, as before. Every node of the part on the path
  from the deliverable to the terminal goes back to `unstarted` for a new
  round on its same task, and so do the part's gates below the terminal.
  This reuses the #149 round machinery (`round`, the waiting `after`,
  stale-run checks), so the review runs again on the fix before the part is
  merged, and an old `done` never releases it. Integration rework counts
  against `expand.max_rework_rounds` per part (`integration_rounds`), apart
  from the review's own `max_rounds`. A review loop never spends integration
  rework, and integration rework never spends the review's rounds. When the
  budget is used up, the deliverable fails and the run fails, as before. A
  node's rework count says how many of its rounds were integration's:
  `rework 2 (1 from integration)` on the canvas, and "Workflow rework round 2
  (1 sent back by a workflow step, 1 by integration)" in the prompt. A
  send-back's findings go to the one node that exit names, so two parts'
  reviews sending back at once each reach their own implementer.
- **Stored runs.** A run written before this change has no `terminal_node`.
  Each of its parts is the one node `node_id`, which plays all three roles,
  and it loads and integrates as it always did. A plan without a template
  generates exactly the definition it always did.

`workflows/github-issue.yaml` is not a part workflow and is refused as one: its
`implement` opens its own PR, `ready` marks it ready (both collide with the
integrator), and `triage` repeats what intake already did.

### Inputs and ordered exits (#140, #149)

A workflow can be told what to work on, and a review step can send work back.

```yaml
# factory workflow create --file ticket.yaml
name: ticket
scope: factory
inputs:
  - { name: issue, description: "GitHub issue number" }
nodes:
  - id: implement
    task: { title: "Implement #{{issue}}", instructions: "...", labels: { issue: "{{issue}}" } }
  - id: review
    task: { title: "Review #{{issue}}", instructions: "..." }
    exits:
      - { to: implement, agent: "concrete findings the implementer can fix alone", max_rounds: 5 }
edges:
  - { id: e1, from: implement, to: review }
```

- **Inputs.** A definition declares `inputs:`; a run is started with a value
  for each (`factory workflow start <id> --input issue=42`, or
  `POST /api/workflows/{id}/run` with `{"inputs": {"issue": "42"}}`, or the
  form the UI's Run button opens). A missing or undeclared one refuses the
  start. `{{name}}` in a task node's title, instructions and label values is
  replaced verbatim in the run's snapshot, so the run shows what actually ran
  and the stored definition keeps its placeholders. Once a definition
  declares any input, a `{{name}}` it does not declare is refused as a typo;
  with none declared, braces are left alone (`{{.Names}}` belongs to some
  other tool). A gate's command is never substituted -- the daemon runs it
  itself. A label `issue={{issue}}` is what `factory cost --by issue` groups
  by.
- **Ordered exits.** A task node's `exits:` are checked top to bottom after
  its agent reports `done`; the first match wins. `check:` runs a bounded
  shell command in that node's session directory -- the scope's own
  directory, inside the node's worktree or not, as a required gate does
  (#379): `0` holds, `1` does not, any other result blocks the node with its
  output. `agent:` holds only when the agent
  reports `done --send-to <to>`; the reporting contract lists the allowed
  targets, their exact rules, and rounds left. If nothing matches, all plain
  outgoing edges remain the default. A forward exit needs a matching plain
  edge. A backward exit points to an ancestor task node, stays off `edges` so
  the graph remains acyclic, and requires `max_rounds`.

  Taking an exit is exclusive. A forward skip marks bypassed nodes
  `skipped_by_route` with a reason such as `skipped (review -> ready)`; those
  nodes count as finished, and a child is eligible when every predecessor is
  done or skipped by route and at least one is done. A backward exit sends the
  path from `to` through the reporting node back to `unstarted`. Each node
  keeps its task id and title and starts a new run. Each moves one round past
  its own, so no node is sent back onto a round it already ran, even when a
  gate or integration rework moved it ahead of the sender. `workflow_round`
  records the round, and the target run's `feedback` freezes the sender's
  findings, which reach that target only.
  The canvas links each attempt to that same task's run history. `to`'s next
  run is dispatched with the sender's `--result` as an extra upstream entry,
  "... sent this work back -- rework round k of N". Once every round is used,
  another `--send-to` is refused and
  tells the agent to report `blocked` with the open findings. A superseded
  task's late state changes are ignored. Existing legacy `(rework N)` tasks
  and `superseded_task_ids` remain readable; history is not rewritten. Stored legacy
  `rework: { to, max_rounds }` definitions and run snapshots load as one
  `agent:` exit, so an in-flight loop keeps its remaining rounds.
- **Feedback sessions.** Nodes default to `session: resume`: implementers
  and reviewers reuse the previous recorded conversation and worktree when
  the safety checks below allow it. Set `session: fresh` (also in the node
  inspector) for independent review; injected verification reviewers use
  fresh sessions. Ordinary retries start fresh conversations, but reuse the
  task's workspace. Every feedback run receives
  new reporting commands and a new token, even when it resumes. Rework rate
  and first-pass yield count feedback runs as rework even after a successful
  previous attempt; healthy scheduled firings are not rework.
- **Failures do not route.** `failed` means the attempt broke and fails the
  workflow node like any other failure. Review findings that should go back
  are a successful `done --send-to`, so the review task closes completed and
  is not counted as a failure or left in the attention queue.
- **Escalating to a person** is what it always was: the agent reports
  `blocked`. The node, and so the run, waits, and the block shows in the
  Inbox until someone answers.

```sh
factory workflow list
factory workflow show <id>
factory workflow update <id> --file ticket.yaml
factory workflow start <id> --input issue=42
factory workflow runs <id>
factory workflow run <run-id>        # nodes, tasks, rework rounds
factory workflow cancel <run-id>
```

## Compliant workflows

Release outputs can be captured with
`factory task report --status done --artifact dist/release.tar` and queried
with `factory run provenance <run-id> --json` or
`GET /api/runs/{id}/provenance`. The daemon emits append-only, unsigned
in-toto/SLSA v1-format evidence only after the frozen required steps pass.
See [artifact provenance](docs/artifact-provenance.md) for the byte/source
checks, format, limits and local trust model (#158).

A run used to be `done` the moment its own agent said so. Policy controls and
quality attributes already *state* what good work includes -- an SBOM, a
security scan, tests -- but nothing obliged a run to go through those steps or
to prove it had (`#118`). Now a control, or a quality attribute, can say which
steps a **category** of work must pass, and the line enforces it: a run that
owes a step is only `done` once the step has left evidence, produced by the
daemon, an independent agent, or a person rather than by the agent that did
the work.

```yaml
# .factory/policies/house.yaml -- a control's `requires:`
- id: tested
  title: Changes are tested
  requires:
    - { applies_to: [feature, bugfix], step: tests, gate: "cargo test --workspace" }
    - { applies_to: [feature, bugfix], step: review, by: independent }
    - { applies_to: [release], step: approval, by: person }
    - { applies_to: [release], step: sbom, gate: "make sbom", before: publish }
    - { applies_to: ["*"], step: lint, gate: "cargo clippy -- -D warnings", timeout_seconds: 900 }
```

The same `requires:` list goes on an attribute of a quality profile
(`.factory/quality/<profile>.yaml`), where it is named `quality/<attribute>`.

- **Categories.** A task (`factory task create --category feature`) or a
  workflow (`category:` on its definition, overridable per node) says what kind
  of work it is. Leaving it out is the category `default`, never "no plan":
  `applies_to: [default]` catches uncategorised work, and `*` catches every
  category. A category is a name (`[a-z0-9][a-z0-9_-]*`); nothing else is
  checked.
- **The control plan** for a scope and category is resolved from what already
  applies there: the `requires:` of the run's own scope's policies (#390 —
  nothing is inherited from an ancestor's policy), plus the `quality:`
  chain, add or tighten only. The same step and command required twice is
  one step naming both controls; the same step with two commands runs both;
  a timeout only shortens. The one way a requirement leaves the plan is an
  `n/a` with a rationale on its control, and the plan lists that as a
  waiver.
- **Injection at dispatch.** When a workflow run starts, each task node's plan
  is merged into the run's immutable snapshot as locked control nodes.
  `approval` is a prerequisite before the task launches; deterministic `gate`
  nodes and then `review` nodes follow the task in plan order; whatever
  followed the node now follows its last control. Gates go after *every* task
  node, not only the last ones, because every node works in a worktree of its
  own. An authored gate node for the same step satisfies the requirement
  instead. A standalone task is planned as an implicit one-node workflow
  through exactly the same injection. The stored definition never changes, and
  a run keeps the plan it started with: the steps are fixed on the run at
  dispatch (`Run::required_steps`), and the agent is told them in its
  reporting contract.
- **`verifying`, and the `done` gate.** A run with required steps that reports
  `done` becomes `verifying`. The daemon runs each gate itself -- the bench
  gate runner, `sh -c` in the run's session directory, exit 0 passes, ten
  minutes unless the requirement says otherwise -- in plan order, stopping at
  the first failure. The session directory is the scope's own directory: the
  scope itself for a `--no-worktree` task, and the same directory inside the
  run's worktree otherwise (`<worktree>/company/finance` for a scope at
  `company/finance` in a larger repository, #379), so a scope-relative gate
  passes or fails the same with or without a worktree. The tree it judges is
  still the whole worktree. Every gate
  appends an **attestation**: the step, who ran it (`factory-daemon`), the
  verdict, exit code, output tail, and the commit and dirtiness of the tree
  it judged. The run is `done` only when every required step has a passing
  attestation from this round and not from the executing agent. Otherwise it
  goes to **`blocked`**, with the reason as its journal's block line -- so it
  is in the Inbox, answerable like any other block. Its session stays open:
  the agent fixes the problem, reports `done` again, and the gates run again.
  While a run verifies the agent may add a note or give the run up, nothing
  else; the run timeout and the session-gone check do not apply to it, and a
  restart verifies it again from the start. Bench attempts are not planned --
  their own case gate already judges them.
- **Gate nodes mirror, never execute.** In a workflow run, a gate node's status
  is read off its subject run's attestations; it never spawns a task, and a
  node downstream of it starts only once the work the gate judged is itself
  `done`.
- **`factory workflow lint`** is the author's preview: the effective plan per
  category, which steps a run would get injected and which authored gates
  already satisfy one, waivers, findings (a gate step with no command -- it
  can never pass, so every such run blocks), and ordering violations (a
  `before: publish` whose `publish` node can start with no scan before it), and
  any review for which the scope has no independent functionary. The Policy
  tab shows the same injected placement and functionary gaps for stored
  workflows.

```sh
factory workflow lint <workflow-id>                 # what a run of it gets
factory workflow lint --task <task-id>              # a task, as its one-node workflow
factory workflow lint --scope demo --category release
factory run attestations <run-id>                   # the evidence a run carries
factory run approve <run-id> --reason "release owner checked it"
factory run reject <run-id> --reason "missing release evidence"
factory run rework <run-id>                         # accept the verifier's proposal
```

The same over HTTP: `GET /api/workflow-lint?workflow=|task=|scope=&category=`,
`GET /api/runs/{id}/attestations`, and `POST /api/runs/{id}/{approve,reject,rework}`.
Attestations live in the append-only `run_attestations` table next to
`policy_attestations`.

An approval holds the run before an agent session starts. A review is assigned
to the first declared concrete task agent in stable scope order whose name is
not the subject executor; that choice is frozen in the run snapshot. The
reviewer reports plain `done` to pass or `done --send-to <subject-node>` with
concrete findings to reject. A failed gate or rejected review blocks with an
evidence-backed rework proposal. Accepting it uses the workflow's bounded
send-back path, or a same-task retry for standalone work, for at most five
rounds before a person must resolve it. Gate, Review, and Approval are distinct
locked cards on the Workflows canvas, and approval/rejection/rework decisions
are available in the Inbox. The `attested` policy check, conformance metrics,
and Goals/Scenarios wiring (#158 phase 1) use these enforced controls too;
release provenance remains a later phase of #158.

## How a task actually runs

1. `task.create` resolves the scope, agent, and runtime — from the request, then
   the scope's local config, then the instance defaults — and refuses right away
   if any of them names an adapter that does not exist.
2. `task.run` checks the agent's harness starts (see "Harness health" below),
   then opens a run, mints a callback token for it, and asks the runtime for a
   session in the scope's directory.
3. The agent adapter produces the prompt and, through the harness's own
   system-prompt mechanism, injects a short guide to Factory itself — what it
   is, who this agent is, and which commands its role allows. The prompt
   itself stays narrower: the task, the working directory, and the reporting
   contract — the exact commands the agent is to run. The guide never repeats
   those; it just says where to find them. A scope that keeps memory or
   skills has them in the prompt too, read from its files at dispatch (see
   [Memory and skills](#memory-and-skills)). The same values are in the
   session's environment as `FACTORY_TASK_ID`, `FACTORY_TASK_TOKEN`,
   `FACTORY_SOCKET`, and `FACTORY_BIN` -- or, for a run inside an OpenShell
   sandbox, `FACTORY_URL` in place of `FACTORY_SOCKET` (see
   [Sandboxes](#sandboxes)).
4. The agent runs `factory task report <id> --status running …`, then finishes
   with `done`, `failed`, or `blocked`. The report lands on whichever run of
   that task is in progress; the token says it is that run's agent speaking.
5. On a terminal report the daemon keeps the last of the terminal output as a
   journal entry on the run and closes the session.

**Status comes from the agent, not from the terminal.** A runtime can say
whether a session is alive; it cannot say whether the work is finished, and
anything that reads that from a terminal's appearance will be wrong sometimes.
Runtime status is used only to notice sessions that died -- with one carved-out
exception. Some runtimes (herdr, for `pi`) have a harness that tells them
directly, through a lifecycle hook, that the agent is waiting on a human: that
is a report, not a guess, so the daemon trusts it enough to mark the run
`Blocked` on its own, with no callback from the agent at all. The same runtime
guessing `blocked` from the screen's appearance -- what it does for `claude`,
`codex` and `opencode` -- is not trusted the same way: it is recorded as a
suspicion the UI can show, and it changes no status and stops no timeout.

The same carve-out covers a turn that ended without a report -- an agent whose
session went quiet mid-task, or whose response an API error cut off. For `pi`,
herdr's own hook says the session is idle, and the daemon fails the run on the
next tick. herdr has no hook for `claude`, only a guess from the screen, so a
`claude-code` run carries its own: Factory writes a per-run settings file
(passed as `--settings`, never into the worktree) with Claude Code `Stop` and
`StopFailure` hooks that call `factory task turn-ended` the moment the turn
ends. They are `async`, so they never hold a turn up, and Claude Code merges
them with the worktree's own `.claude/settings.json` hooks rather than
replacing them. A `StopFailure` -- an API error, which no hook can override --
fails the run at once. A `Stop` is only held on the run, because any other
`Stop` hook in the session (the scope's own, or the user's) may keep the turn
going; it stands after 30 seconds, on a tick where the session also looks
idle, unless the agent reports something first. The screen can hold that back
but never trigger it. Either way the run is left alone if it is `Blocked`
(waiting for a person is what it was told to do) or if Claude Code still has a
background task or session cron that will wake it; otherwise it fails with a
reason saying which hook fired and, for an API error, what the API said.
`codex` and `opencode` have neither, and still answer to the timeouts below.

Three timeouts catch the rest:

- `ack_timeout_seconds` (180 by default) — the agent is up but has not said a
  word. This is what an agent sitting on a first-run trust prompt or a login
  looks like. A harness that never started at all is caught before this, by
  the probe below; an acknowledgement timeout also makes the next dispatch to
  that harness probe it again rather than trust an earlier answer.
- `task_timeout_seconds` (3600 by default) — a cap on the whole run, counted
  from `started_at` less the time it spent blocked: the run has not finished
  within this many seconds of work, however often it has reported in
  between.
- `blocked_timeout_seconds` (86400 by default) — a run a hook reported
  `Blocked` is exempt from the two above and given this much longer clock
  instead, counted from when the block began rather than when the run did, so
  a person has a real chance to see it and answer before the daemon gives up.
  Giving up fails the run as `blocked_timeout`, which a scheduled task's retry
  policy never retries: the task stays blocked on that attempt until someone
  acts on it.

What a run costs can end it as well, where its budget has a `run_usd`: see
[A budget that holds new work](#a-budget-that-holds-new-work-471).

A run gets one warning before `task_timeout_seconds` ends it. Once it has used
80% of that time, on the same clock, the daemon types a message into its session:
save your work and report now. It is sent once per run, a restart of the daemon
included (`timeout_warned_at` on the run), and journaled as `timeout_warning`. A
session that sits on a prompt is not typed at, because Enter would answer the
prompt; the daemon tries again on each tick until the prompt is gone or the time
is up. A `shell` run is never warned: its pane would run the text as a command.

All three are daemon-wide, and a task may set any of them for itself
(`--ack-timeout`, `--timeout`, `--blocked-timeout`). An agent may set its own
`ack_timeout_seconds` too, in its declaration next to `harness` and `args`
(`#385`), for an agent whose first turn is slow on every task. A local model is
the usual case: pi with Qwen3.8 27B on a local server spent 35 s on prefill and
then about 140 s reasoning before its first tool call, so it was failed at 180 s
while it was working. Raising the daemon-wide value would let every other agent
sit on a trust prompt or a login for as long before anyone noticed; declaring
`ack_timeout_seconds: 600` on that one agent leaves them alone. Its runs,
benchmark attempts included, answer to that value; a task that sets its own
still beats it; and `factory agents` shows it as `ack 600s` when it differs
from the daemon's. It must be a positive whole number of seconds, or the
config is refused at load. The other two timeouts have no per-agent form.

A run whose session is no longer there fails `session_gone`, `Blocked` or not,
because it can never report again. Failing a run closes its session, so the
daemon makes sure first:

- **Only herdr itself saying `pane_not_found` reads as gone.** herdr must be
  running and asked. Its server not running, `herdr` failing to start, or an
  answer that is not herdr's JSON is `unknown`, which fails nothing.
- **The pane must read gone on three ticks in a row**, which is ten to fifteen
  seconds at the default tick.

On 2026-10-22 a single failed probe did this to a live, blocked session that
was waiting on its owner's answer. The daemon was out of file descriptors, so
`herdr` never started, and that was read as gone. The daemon now raises its
soft open-file limit at startup from launchd's 256 towards the hard limit,
capped at 10240, and logs the change.

None of the three above notice a host that cannot execute at all. A run's
`task_timeout_seconds` is spent by wall clock, and wall clock keeps moving
while a sleeping host has nothing running -- so `power_assertion` (on by
default) holds an OS-level "do not sleep" assertion for as long as any run is
active, released the moment the last one ends. macOS only for now
(`caffeinate`, behind a seam so every other platform reads the setting and
no-ops); the host-level power settings that let this happen in the first
place are a separate fix, and this is only ever the defence-in-depth for the
moments that one does not reach.

### Harness health (#131)

A harness binary can stop starting without anything changing in Factory: on
2026-09-25 a freshly installed codex hung in `_dyld_start` on `codex
--version`, and every task handed to it sat in `dispatching` for three minutes
and then failed as an `ack_timeout` that blamed the agent. So before a
dispatch, the daemon checks the harness starts.

Factory also disables each built-in harness's own launch-time update check for
both task runs and standing agents: codex gets `-c` with
`check_for_update_on_startup=false`, Claude Code gets `DISABLE_AUTOUPDATER=1`,
pi gets `PI_SKIP_VERSION_CHECK=1`, and OpenCode gets
`OPENCODE_DISABLE_AUTOUPDATE=true`. These are ephemeral adapter defaults;
Factory does not rewrite a person's harness configuration, and scope-declared
arguments still follow the codex default so an explicit declaration can
override it. Scheduled host upgrades, including the active-run guard,
serialization, post-upgrade checks, and alerting, are separate work tracked in
[#173](https://github.com/ingo-eichhorst/factory/issues/173).

- **The probe is declared, not run, by the adapter.** `Agent::health_probe()`
  (a default method on the Agent seam, `None` unless overridden) names a
  command; every built-in harness answers `<harness> --version`, `shell` and
  plugins declare none. The daemon runs it -- its own process group, no stdin,
  `SIGKILL`ed with its group at the timeout, in a task of its own so a panic is
  a logged `JoinError` -- so a probe that hangs or panics cannot stall or take
  down the daemon.
- **A harness is as healthy as the programs it starts from its own folder.**
  codex answers `--version` while macOS holds the `codex-code-mode-host` every
  one of its tool calls goes through, and each run then dies as an
  `ack_timeout`. So the probe also names companions -- for codex,
  `codex-code-mode-host` and `codex-exec-server`, the list `repair-harness`
  has -- and each one that sits beside the real binary is asked `--help`, with
  the same timeout. One that does not answer makes the harness unhealthy, and
  everything below follows: the task is held, the reason names the companion,
  the repair is `repair-harness codex`, and `auto_repair` acts on it when it is
  on. A companion the installed version does not have is skipped.
- **Cached per binary, one probe at a time.** The program is resolved on the
  daemon's `PATH` (a name with a `/` is used as it is), and the answer is kept
  per resolved path: a healthy one for `cache_seconds`, an unhealthy one for
  `retry_seconds`. Five dispatches in one tick probe once. A healthy answer
  that covered companions is the exception: only the dispatches already
  waiting for it share it, and the next one probes again. macOS has held a
  companion again within five minutes of a repair, and a probe that answers
  costs milliseconds.
- **A harness that does not answer, or exits non-zero, blocks the task before
  a run exists.** No run row, no session, nothing failed: the task goes to
  `blocked` with a reason naming the binary and the repair, e.g. ``codex does
  not start: `/opt/homebrew/bin/codex --version` did not answer in 10s. A
  person can repair it with `scripts/repair-harness codex` ``, and a
  `harness_unhealthy` journal entry. Other tasks for it are held the same way,
  not failed one by one. It is one `harness_unhealthy` exception per binary in
  the Line "needs a human" list, and a row under `HARNESSES` in `factory
  infra` (and on the L1 Infrastructure page), with every task it holds.
- **Held tasks are released on their own.** At most every `retry_seconds` the
  daemon looks at every task `blocked` with no run whose newest journal entry
  is a hold from the last seven days, probes its harness once, and releases
  the ones that answer: dispatched with the trigger they were held with, or --
  for a scheduled task held past its slot -- set back to `pending` for the
  scheduler to fire, so it never starts twice. The journal is the
  whole record of a hold, so a restart loses nothing. A person's own `task
  run` never trusts a cached failure -- it probes again, since that is what
  they do right after repairing it.
- **Repair is a script a person runs.** `scripts/repair-harness <name>`
  resolves the binary to its Homebrew cask folder, verifies the code signature
  and the expected developer team (OpenAI `2DC432GLL2` for codex, Anthropic
  `Q6L2SF6YDW` for Claude Code) and refuses on any mismatch, copies the folder
  beside itself without extended attributes, checks the copy answers
  `--version` and its companions `--help`, and swaps it in by rename, keeping
  the old folder as `<version>.stuck`. It never deletes anything, so every
  repair leaves one more copy of the install on disk. A codex that is already
  running is not stopped: its process stays on the old files, now under the
  `.stuck` name, until it is restarted. The repair overrides a decision macOS
  is holding, so the daemon runs it only when the owner sets `auto_repair:
  true` with a `repair_script` -- once per unhealthy stretch, bounded, the
  signature check applying all the same. v1 supports cask installs only:
  Claude Code's own installer, npm packages and ad-hoc signed formulas are
  refused with the reason.

```yaml
daemon:
  harness_health:
    enabled: true            # the default
    timeout_seconds: 10      # how long `--version`, and each companion's `--help`, may take
    cache_seconds: 180       # how long a healthy answer is trusted; one that covered companions never is
    retry_seconds: 60        # how often an unhealthy one is probed again
    repair_script: /Users/me/factory/scripts/repair-harness   # named in the reason
    auto_repair: false       # opt-in: run it without a person
```

The probe runs with the daemon's own environment. A daemon started by launchd
sees launchd's `PATH`, not a login shell's, so a harness a pane can find but
the daemon cannot is reported as not found -- give the service the same `PATH`
the panes have.

### Codex model availability (#340)

The ChatGPT Codex backend serves its model list **per client version**. On
2026-10-21 the codex pinned on the company host (0.157.0, see #173) was not
offered `gpt-6.1-sol`, the default in `~/.codex/config.toml`, while 0.163.0
was. A run then failed on its first turn with an HTTP 400 (`The 'gpt-6.1-sol'
model is not supported when using Codex with a ChatGPT account`), the TUI sat
at the prompt, and the run never reported. Factory now finds that out before
a dispatch.

- **L1 observes.** The important-dates observation job (every five minutes,
  and within fifteen seconds of a configuration change) asks the backend which
  models it serves to the installed codex, whenever some scope declares a
  codex agent -- at most once an hour per client version, since the answer is
  about half a megabyte and changes when a model is launched or retired. The client's version comes from the install's own package
  manifest (a Homebrew cask's `codex-package.json`, npm's `package.json`) and
  only otherwise from a bounded `codex --version`. The login is codex's own
  ChatGPT login in `$CODEX_HOME/auth.json` (default `~/.codex`), read
  in-process and handed to one `curl` as request headers **on stdin** -- never
  an argument, which any process on the host could read, never the
  environment, never a log line, a fact, an issue or a message. Factory never
  refreshes the login; a refused one (HTTP 401) is reported, and codex renews
  it the next time it starts. Only the listed slugs survive the answer.
- **The verdict is `CodexModelsFact`.** For each declared codex agent: the
  model it will ask for -- its own `--model`/`-m`/`-c model=`, a profile's
  `model` (`-p`, or `profile` in `config.toml`), the top-level `model` in
  `config.toml`, in codex's own order -- and whether the backend lists it,
  hidden models included. `config.toml` is read fresh on every read, so pinning
  a served model takes effect at once; a new client version or list waits for
  the next observation. Only *not listed* is a verdict. No list yet (the daemon
  just started), no ChatGPT login, an API-key login, a backend that did not
  answer or listed nothing, an agent that names no model or uses another model
  provider (`--oss`, `model_provider`): all unknown, and unknown refuses
  nothing.
- **L3 refuses.** Before a run exists -- after the harness probe, before
  admission -- a codex agent whose model is not served is refused by L3's
  preflight: the task goes to `blocked` with no run, no worktree and no
  session, and its reason names the model, where it came from and the served
  list, e.g. ``codex: model gpt-6.1-sol (`model` in the host's codex
  config.toml) is not served to codex 0.157.0 with this host's ChatGPT login;
  served: gpt-6-astra, gpt-6-sol, gpt-6-luna, gpt-5.6-sol, gpt-5.6-terra,
  gpt-5.6-luna. Declare a served model with `--model <name>` in the agent's
  args, set `model` in the codex config.toml, or upgrade codex. The run was
  not started``. A standing codex agent fails to start with the same reason.
  The adapter never calls the backend itself.
- **People see it.** `factory infra` (and the L1 Infrastructure page) has a
  `CODEX MODELS` section: the client version, when the list was fetched, the
  `config.toml` default and every codex agent with its model, where it came
  from and `served` / `NOT SERVED` / `unknown`, and the served list. Showing
  the page never fetches anything.
- **Like an expiring credential.** Each model a codex agent asks for is an
  entry in Important Dates (`factory dates`, source `codex_model`): *served*
  while the backend lists it, **expired** from the first observation that it
  does not -- a model retired by the backend included -- with the agents that
  depend on it. That is an Inbox item and, with `renewals_notify`, a push; it
  keeps the date it was first seen unserved, so it stays one item, and it
  resolves when the model is served again.

```yaml
# root .factory/config.yaml
infrastructure:
  codex_models:
    enabled: true            # the default; false neither asks nor refuses
    endpoint: https://chatgpt.com/backend-api/codex/models   # the default
```

The login is only ever sent to an `https://` endpoint, or to plain `http://`
on this host's loopback (a test's fake backend); anything else is an issue,
and nothing is sent. curl is held to those two protocols and follows no
redirect. The observation honours `FACTORY_RENEWALS_DISCOVERY=0` like every other
discovery, and finds codex on the same augmented `PATH` the other probes use.

### Continuing after an infrastructure failure (#178)

`factory task run --continue <id>` (also `task.run`'s `continue` field on the
socket and HTTP interfaces) resumes a task's newest run instead of starting a
fresh one. It is refused outright unless that run is terminal and ended on an
infrastructure failure -- `FailKind::AckTimeout`, `RunTimeout`, `SessionGone`,
or `DispatchFailed` after a session had already come up -- or was stopped as
`BlockedTimeout` or `CostLimit`, never on an ordinary application failure. Workflow feedback automatically uses the same
resume mechanism; ordinary retries stay fresh. Everything below that gate is a
fallback, never an error: a `--continue` that cannot actually resume still
dispatches, exactly as a plain `task run` would, with a `continue_fallback`
journal entry naming the one reason it fell back.

- **Resume capability is an adapter declaration.** `Agent::resume_spec(&self,
  session_id: &str) -> Option<ResumeSpec>` sits beside `health_probe` on the
  Agent seam: declared, never run, `None` by default and for every
  out-of-process plugin (the plugin protocol does not change). `claude-code`
  answers `--resume <id>`, `codex` answers the subcommand `resume <id>`;
  `pi` answers `--session <id-or-path>`, the id without the
  `<timestamp>_` of the file name the runtime records a pi session under;
  `opencode` and `shell` declare none, which sends `--continue` straight
  to the fresh-session fallback for them. `ResumeSpec::args` is prepended to
  the launch, ahead of anything `launch_spec` or a scope's own declared args
  add, so a subcommand like codex's stays first.
- **Which session.** The previous run's newest usage snapshot entry whose
  `adapter` matches this run's and which names a conversation, not a process
  (`proc-<pid>`), or -- failing that -- the session id a
  `turn-ended` hook payload named (Claude Code's `Stop`/`StopFailure` always
  carries one), kept on the run. Never "the latest session in this
  directory."
- **Which workspace.** A task with a worktree of its own reuses the previous
  run's exact directory and branch, once `resolve_continue` confirms it is
  still one of the scope's registered worktrees (`git worktree list
  --porcelain`) -- no fresh `git worktree add`, and no bench reset, which
  would wipe the very work being resumed.
- **Falls back to fresh, journaled with the reason, when:** the task's agent
  or adapter changed since the previous run; no session id was recorded; the
  adapter declares no resume; the worktree is gone or on another branch;
  the role, policies, goal, quality attributes, scope, runtime, the agent's
  declaration (other than `max_sessions` and `instances`), the task's title,
  instructions or worktree setting, or the harness's release series changed --
  `2.1` for Claude Code `2.1.306`, so the nightly patch upgrade does not cut
  off a run blocked overnight, while a minor release does (a run with no
  checkpoint, or with one from a Factory that hashed other inputs, also falls
  back); eight consecutive resumes have been used; or the runtime does not
  confirm the previous session is gone (`AgentRuntime::status`, asked at
  `--continue` time) -- Factory never runs two processes on one conversation,
  so an unconfirmed answer refuses rather than risks it. A new guide text is
  not a reason: every resumed run, in a sandbox or not, is launched with the
  current guide.
- **What changed.** A resumed prompt includes bounded, read-only git changes
  since the previous run ended, for both its branch and the locally recorded
  `origin/main` (local `main` when no remote ref exists), plus GitHub's PR
  conflict signal when readable. Missing baselines or unreadable PRs are
  explicitly unknown. This never fetches, merges, resets or edits files.
  Concurrent dispatches claim the task under the admission lock; only one
  may launch, and a stale continuation cannot overwrite a newer attempt.
- **New run, new token, and a short prompt.** The resumed turn's prompt is a
  brief continue note plus the new run's reporting contract, not the task
  replayed in full -- the resumed conversation already has the original
  instructions. The contract itself gains one sentence, only on a run that
  actually resumed: any report command earlier in the conversation's history
  belongs to the run that just ended and is void. A report with that stale
  token is refused with "a newer run of task `<id>` exists; use the latest
  reporting commands" rather than the generic wrong-token message, in both
  `Engine::caller_for` and `Engine::check_run_token` -- the token itself is
  never kept, in the clear or otherwise: `Run::spent_token_sha256` and
  `Run::superseded_token_sha256s` hold only `run::token_digest`'s SHA-256, so
  the daemon can recognise that a rejected token *used to be* this task's
  without anything that could authorize a request ever being persisted.
- **Usage.** A resumed session's baseline falls back to the previous run's
  own `RunEnd` reading when this run's `Dispatch` snapshot does not yet show
  that session -- see `usage::run_usage_with_prior`.
- **Manual gate.** The owner runs one real resume each with `codex` and
  `claude` on a throwaway instance before trusting this in production; the
  automated tests exercise every fallback with stub adapters and runtimes,
  never a real harness login.

### Workspace lifetime and release (#178)

Conversation lifetime is independent of filesystem lifetime. L4 sends a
`WorkspaceSpec` (`task` or `run`) in its assignment; L3 asks the L2 workspace
owner to provision it. Ordinary tasks reuse one registered workspace across
their runs, including fresh conversations and infrastructure retries. A
missing workspace or changed branch permits a new workspace while preserving
the old ownership receipt. Reuse is refused if an earlier process on those
files is not confirmed gone. Bench attempts retain their fresh, reset,
run-scoped workspaces as evidence until the owner's explicit bench cleanup.

The owner persists receipts before git creation in
`.factory/worktrees/.workspace-owner.json`. L4 sends release identities only
when a standalone task closes (not when an attempt fails), or a workflow is
terminal with no live, verifying, approval-held or person-blocked sibling.
The owner alone checks and removes directories and branches. Git removal is
never forced: uncommitted, untracked **and ignored** files, changed branches,
or commits absent from both remote-tracking refs and the scope HEAD cause
refusal, recorded as `workspace_retained` with the path and reason. Identical
refusals do not flood the journal; successful deletion is `workspace_released`.
Factory does not push salvage branches or discard ignored files on your behalf.
Keep build output outside task workspaces when automatic reclamation is wanted.

Startup after run/workflow reconciliation and each scheduler tick sweep the
durable receipts. Unknown/manual directories are never swept; recorded legacy
run workspaces are adopted on startup only at their exact generated run path,
after registration, repository and branch validation (also when reused). Admission
and owner locks serialize cleanup with new run reservations/provisioning.
A hard **128-workspace cap per repository scope**, including retained and
bench evidence, refuses new allocations rather than evicting live or unsaved
work. Reuse remains available at the cap. Close and back up the retained work,
or explicitly clean bench evidence, to free slots. Workspace commands do not
change the adapter traits; the broader crate-level ladder remains #193.

The real Codex/Claude owner-run resume gate above remains open; automated
runtime doubles and shell integration do not substitute for that evidence.

## Configuration

The instance root's `.factory/config.yaml` owns daemon-wide settings and may
also configure the root directory as a scope. Daemon state — the database,
socket, plugins, and task worktrees — stays in this root `.factory/`.

```yaml
version: 1
instance:
  id: 7138c969-31ce-46bc-9f10-677d1f85c457
  name: my-company

daemon:
  task_store: sqlite
  interfaces:
    - kind: cli              # unix socket at .factory/factory.sock
    - kind: http
      bind: 127.0.0.1:8787   # 0.0.0.0:8787 to reach it from the network
  tick_seconds: 5
  ack_timeout_seconds: 180
  task_timeout_seconds: 3600
  blocked_timeout_seconds: 86400
  default_agent: claude-code
  default_runtime: herdr
  power_assertion: true        # hold the host awake while a run is active
  harness_health:              # check a harness starts before a dispatch (#131)
    enabled: true
    timeout_seconds: 10
  skill_curation:              # optional: archive skills no run used (#339)
    schedule: { cron: "0 4 * * 1", timezone: Europe/Berlin }
    unused_weeks: 12

infrastructure:              # optional: the AI accounts behind the agents, and backups
  providers:
    - name: claude-max
      vendor: anthropic
      kind: subscription       # subscription | api-key
      plan: Max 20x            # free text, optional
      harnesses: [claude-code] # default binding for every agent on these
  backup:                    # see "Backup" below
    destination: /Volumes/Backup/factory
    schedule: { cron: "0 3 * * *", timezone: Europe/Berlin }
  codex_models:              # is each codex agent's model served (#340)
    enabled: true

secrets:                     # optional: the declared secrets catalogue, see "Secrets"
  - name: telegram-bot-token
    kind: token
    source: { from: keychain, service: factory-telegram-bot }

channels:                    # optional: where a run can send the owner its result, see "Channels"
  - name: owner-telegram
    kind: telegram
    token: { secret: telegram-bot-token }
    chat: { from: env, name: FACTORY_OWNER_TELEGRAM_CHAT }
    inbound:                   # optional: take the owner's messages in, see "Taking messages in"
      users: [123456789]
      scope: assistant
      agent: assistant
  - name: owner-mail           # a mail address, see "A mail address as a channel"
    kind: email
    smtp: smtps://smtp.example.net:465
    from: { from: env, name: FACTORY_MAIL_FROM }
    to: { from: env, name: FACTORY_OWNER_MAIL }

scope:                       # optional: make the instance root a scope too
  id: cc23161d-82b9-4e75-8d88-e5195bc6d6e8
  name: root
```

Every other scope owns a `.factory/config.yaml` in its own directory. That file
is both the opt-in marker discovery looks for and the source of the scope's
stable ID, name, agents, and overrides. Its path comes from the directory, so it
is not repeated in YAML:

```yaml
# projects/demo/.factory/config.yaml
version: 1
scope:
  id: 8fc86b67-aeba-4935-a623-d75f59d77acd
  name: demo
  agent: pi                  # this scope's default, overriding the instance's
  agents:
    - name: reviewer
      harness: claude-code
      lifetime: task
    - name: assistant
      harness: claude-code
      lifetime: permanent    # a standing agent: started with the daemon
      instances: 2           # standing sessions kept up (#329); absent = 1
      max_sessions: 4        # cap on instances + runs of it; absent = no cap
  task_store: file-store     # this scope's tasks live somewhere else
  memory:                    # optional: handed to every run (#339)
    facts:   { path: memory/MEMORY.md, max_chars: 2200 }
    profile: { path: memory/USER.md, max_chars: 1400, shared: owner }
  skills:                    # optional: procedures a run may improve (#339)
    - path: skill/
      learn: propose         # propose | apply | off
  pages:                     # what its agents may publish (#343, "Scope pages")
    - { name: status, title: Status, max_bytes: 5MB, keep: 10 }
```

An agent declaration, in `agents:` or the singular `agent:` block, takes
`name` (default: the harness), `harness`, `lifetime` (`task`, `permanent` or
`temporary`), `role`, `autostart`, `args`, `sandbox`/`openshell`,
`provider`, `max_sessions`, `ack_timeout_seconds` (see the three timeouts
in "How a task actually runs") and, for a standing agent, `instances` -- see
"Task agents and standing agents" above. A name may not contain `/` or `#`:
`#` is what a standing instance's id carries its number behind. To change a
name, `factory agent rename <scope> <from> <to>` (or the roster's
**Rename…**) rewrites `name` in place, giving a nameless declaration one, and
moves the tasks still waiting for the agent and its standing sessions with it;
workflows that name it are listed, not rewritten. It refuses a name another
agent of the scope has, the foreman's included, and the scope's default unless
the declaration runs on that harness.

Only directories with a valid local scope block appear in the CLI or UI. A
configured scope is nested below its nearest configured ancestor in the rail;
ordinary directories get no row and cannot be selected or receive work.
Discovery is performed at daemon startup; add or remove a marker, then restart
to refresh the scope list. Duplicate IDs and names, malformed files, and
missing IDs or names stop startup with the files involved named in the error.

### Policies live in each scope (#390)

There is no policy block in any config file. A scope's policies are files in
its own directory — `<scope>/.factory/policies/<framework>.yaml`, the root
scope's in `<root>/.factory/policies/` — picking controls from the
templates in `<root>/.factory/policies/templates/` (see "Policies" above):

```text
.factory/policies/templates/cra.yaml          # a template: possible controls, no evidence
.factory/policies/dsgvo.yaml                  # the root scope's own policy
projects/irrlicht/.factory/policies/cra.yaml  # irrlicht's own CRA policy
company/finance/.factory/policies/finance.yaml
```

The root's top-level `policies:` and a nested scope's `scope.policies` —
`frameworks` with `scopes`/`except` (#332), `tighten` and `not_applicable` —
are no longer read. A config that still carries either loads unchanged and
the daemon starts; the Policy board reports a `legacy_policies` finding on
that scope naming the migration. A backup takes every scope's own
`.factory/policies/` along with the root's.

### Where a scope's tasks live

`daemon.task_store` names the engine for the instance; a scope that names its
own overrides it. That is how one project's tasks can be issues in a tracker
while another's stay in the built-in sqlite, and it is the whole of the
configuration: the adapter has to be registered, as a built-in or a plugin, and
a scope naming one that is not registered stops the daemon at startup rather
than quietly landing that project's tasks in the wrong database.

What does not move with the task is the ledger. Runs, the journal, the standing
agents and the liveness history stay in the instance's default store, whatever
engine holds the task:

| | where the scope says | the instance's default store |
| --- | --- | --- |
| the task, and its schedule | yes | |
| runs: attempt, token, session, start and end | | yes |
| journal entries | | yes |
| standing agents, liveness history | | yes |

That is not a limitation dressed up as a design. An issue has a title, a body
and a state; it has nowhere to put an attempt number or a callback token, and
an `AgentSession` is not something a tracker has heard of. Keeping one ledger
is also what makes `active_runs()` complete, so the watchdog and the scheduler
never have to ask every engine in turn whether it has forgotten a run.

The practical consequence for whoever writes a store adapter is six methods:
`create`, `get`, `list`, `update`, `delete`, `due`. The daemon asks a scope's
store nothing else. `examples/plugins/file-store/` refuses the rest out loud, so
a store that is asked something it should not be says so instead of guessing.

The engine a scope uses is shown in the Roster, and is not editable there
-- see the last section of this file for why.

### Dashboard configuration (#159)

The dashboard's layout is a `dashboard:` block, inherited down the scope
tree exactly the way `roles:` is -- the root's own top-level `dashboard:`,
then each nested scope's `scope.dashboard`, from the top of the tree down to
the scope being asked about:

```yaml
# root .factory/config.yaml, top level (like `roles:`)
dashboard:
  tiles:
    - { metric: throughput_week, size: s }
    - { metric: compliance.cra, size: s }
    - { view: throughput, size: l }

# a nested scope: projects/demo/.factory/config.yaml
scope:
  id: 8fc86b67-aeba-4935-a623-d75f59d77acd
  name: demo
  dashboard:                    # replaces the inherited layout whole, here and below
    tiles:
      - { view: kpis, size: s }
      - { metric: unit_cost, size: m }
```

A tile is exactly one of `metric` (any registry `MetricId` -- see "Goals"
above for the registry, including a bound family like `compliance.cra`),
`view` (one of a fixed catalogue: `kpis`, `throughput`, `on_the_line`,
`production_year`, `by_scope`, `agent_hours_by_scope`,
`agent_hours_by_agent`, `occupancy_strip`, `inbox`, `compliance`, `cost`)
or `page` (`#343`, a scope page -- see "Scope pages" above),
plus a `size` of `s`, `m`, `l` or `xl`. `kpis` is today's KPI row. No tile
takes a query, a filter or a `group_by` -- design §8's rule against a query
language holds here exactly as it does for metrics and policy checks; a
metric family's own bound segment (`compliance.cra`) is the only
parameter a tile ever carries.

A `page` tile names a page by its bare name -- the nearest scope that declares
it, from the scope whose `dashboard:` block names it up through its ancestors
(the root's own scope for the top-level block) -- or as `<scope>/<name>`, exactly
that scope's page, wherever it sits; that is how the instance root's dashboard
shows a page a project scope publishes. A page name never contains `/`, so the
last one splits them. `Payload::Dashboard` carries the answer beside the tiles,
`page_scopes: { "<page:>": "<declaring scope>" }`, so the UI never resolves it
itself (`Factory::page_tile_scopes`).

**Resolution**, in one place (`Config::dashboard_for_scope`, the same chain
`roles_for_scope` walks by `Scope.path`, never by name or up the tree): the
nearest `dashboard:` block wins **whole**, never merged tile-by-tile with
what an ancestor declared -- a layout is always one list a person can read
top to bottom. With no `dashboard:` block anywhere in the chain, the
dashboard renders its built-in default (today's page, unchanged; the list
itself lives in `ui/js/dashboard-model.js`, not in this config).
**Removing the block reveals whatever it was overriding** -- the config file
already is the reset, so `Request::DashboardReset` (below) does nothing more
than remove it.

**Validation, at load**, in the same style an unknown role is refused: a
`dashboard:` block with no tiles is refused outright
(`` dashboard needs at least one tile; remove the `dashboard:` block to inherit ``)
-- a layout
that draws nothing is not a smaller valid layout, the same rule an empty
workflow or an empty quality attribute list already follows, and the fix
is named in the message. An unknown metric id (or a family named unbound,
like bare `compliance` with no framework) is a config error naming the
block and the tile (`invalid request: scope "demo"
dashboard.tiles[2].metric "compliance" is not a known metric`); a tile
naming both `metric` and `view`, or neither, the same way. A metric the
registry knows but cannot compute yet is **not** an error -- the tile is
valid and shows its own reason, exactly as an unavailable metric already
does elsewhere. A `page` tile naming a page no scope in its chain declares is
refused the same way (`scope "demo" dashboard.tiles[0].page "roadmapp" is not a
page "demo" or a scope above it declares; it declares conference-radar,
roadmap; ...`), checked once discovery has run, since `<scope>/<name>` may name
any scope. `view` and `size` are closed enums, so an unrecognised
value is refused by the parser itself, the file and the bad value both
named, the same as an unrecognised `lifetime:` or `sandbox:` elsewhere in
this file. The instance root writes its dashboard only in its top-level
`dashboard:`; a `scope.dashboard` block in the root's own config is
refused at startup, and a `dashboard:` block written beside a nested
scope's `scope:` block (where that file never reads it) is refused with
the file named, the same two mistakes `roles:` already guards against.

**Reading it**: `Request::Dashboard { scope }` (wire op `"dashboard"`) answers
`{ tiles: [...] | null, source: "<scope name>" | null }` -- `tiles: null`
means "use the built-in default", paired always with `source: null`;
otherwise `source` names the scope whose block answered (the root's own
configured scope name, for its top-level block, or the instance name when
the root never opted itself into being a scope at all). Never a magic
string like `"root"` or `"default"`: a scope can be named either of those,
so `source` is always either `null` or a real name a caller could look up.
`scope` left out resolves the instance root's own; an unknown scope name
is refused (404 over HTTP), unlike `roles_for`'s tolerant fallback to the
built-in roles for a scope that has since gone -- a dashboard request
names a place to show, and a place that resolves to nothing has none to
show. `GET /api/dashboard?scope=demo` or `factory dashboard --scope demo`
read the same thing.

**Writing it** (`#160`, phase 5): `Request::DashboardSet { scope, tiles }`
saves `scope`'s own layout whole, and `Request::DashboardReset { scope }`
removes it, revealing whatever it was overriding -- both answer with the
same `Payload::Dashboard { tiles, source }` a follow-up read would. Unlike
the read, `scope` is required on both: writing means naming which scope's
own block this is, the same reason `Request::RoleDefine`/`AgentConfigure`
require it rather than falling back to the caller's own. The instance
root's own configured scope writes the top-level `dashboard:`; any other
scope writes `scope.dashboard` in its own config -- the same split, and the
same one-write-path-under-a-lock discipline, `role.rs`'s layer writes
already follow. Validated the same way loading does (`Config::validate`,
whole, before a byte is written), so an empty `tiles`, an unknown metric or
a bad size is refused with the block and the tile named and nothing
written; `Request::DashboardReset` is refused with a clear message when
`scope` writes no block of its own to remove. Both need `dashboard.edit` in
`scope` -- an ordinary grant (`foreman` gets it through `Grant::ALL`,
`worker` and `triager` do not), checked with the target scope as the
subject and reach the same way `agent.configure` is: `own` reach may not
edit a dashboard at all, `scope` reach stops at the caller's own scope.
`Event::DashboardChanged { scope }` is published on either, beside
`Event::RolesChanged`. HTTP: `PUT /api/dashboard?scope=` (body `{tiles}`)
and `DELETE /api/dashboard?scope=`, on the same route the read answers.
The web UI's Dashboard > Customise (`ui/js/dashboard.js`, catalogue and
list edits in `ui/js/dashboard-editor-model.js`) is the one place either is
called from today; no CLI, the same choice role writes already made.

The dashboard page itself (`ui/js/dashboard.js`) fetches this alongside
`/api/production` on load and on a scope change, never on a window change
-- a layout does not depend on how far back the history cards look -- and
falls back to its own built-in default on a failed fetch, so a slow or
unreachable daemon never draws a blank page. #162 (phase 3) gave every
registry `metric` id and the rest of #150's view catalogue --
`agent_hours_by_scope`/`agent_hours_by_agent`, `occupancy_strip`, `inbox`,
`compliance`, `cost` -- their own renderer, so a placeholder now only draws
for a `view` id outside the vocabulary, which the parser's own closed enum
should already have refused before a layout reaches this page at all. Those
tiles read four more shared answers -- `/api/metrics`, `/api/occupancy`,
`/api/operations`, `/api/policy`, `/api/costs` -- each fetched at most once
per render cycle and only when the resolved layout actually names a tile
that needs it, so the built-in default (which names none of them) starts no
new request. `/api/metrics` (`ids=` collected from every `metric` tile in one
request, never one per tile) and `/api/costs` (a fixed `group_by=scope`,
never an arbitrary parameter) follow the dashboard's own scope and window,
the same as `/api/production`. `/api/occupancy` carries no `scope` on the
wire at all (`Request::Occupancy`); its tiles follow the window (`minutes=`)
and narrow the answer to the selected subtree client-side with `inScope`,
the same as the occupancy chart itself -- and since the endpoint clamps a
window past thirty days, an agent-hours tile's own qualifier says the span
it actually got, not the one asked for. `/api/policy` follows the scope only,
no window (a compliance rollup is a live snapshot, not a trailing sum). The
`inbox` tile reuses the Inbox nav view's own unscoped fetch and model rather
than a second copy, narrowing what it shows to the selected scope
client-side the same way, so a scope change never needs a second request.

### The AI accounts behind the agents

An agent declaration says which harness it runs, not which account pays for
that harness's model calls. The root config says that, in an
`infrastructure.providers` list, and `factory infra` (or
`GET /api/infrastructure`, the L1 Infrastructure page) shows it next to the
host and the daemon: each provider's name, vendor, kind and plan, and every
agent it serves.

```yaml
# root .factory/config.yaml
infrastructure:
  providers:
    - name: claude-max
      vendor: anthropic
      kind: subscription
      plan: Max 20x
      plan_monthly_usd: 100      # optional: what it costs, for a budget with `counts: plan_price`
      harnesses: [claude-code]
    - name: openrouter
      vendor: openrouter
      kind: api-key
      env: OPENROUTER_API_KEY    # the variable's NAME; its value is never read
      harnesses: [pi, opencode]
```

```yaml
# any scope's own config
scope:
  agents:
    - name: model-lab
      harness: claude-code
      provider: openrouter       # overrides the harness default
```

**Declared, never discovered.** Factory does not open
`~/.claude/.credentials.json`, `~/.pi/agent/auth.json`, the Keychain or any
`.env` to find out which accounts exist, and nothing about a provider is ever a
secret: `env:` is the *name* of the variable an api-key's key lives in, shown
as written, and the variable itself is never read.

The binding rule: an agent's own `provider:` wins; otherwise it gets the one
provider whose `harnesses:` lists its harness. `shell` makes no model call and
never has a provider. A model agent nothing claims is not an error -- it is
listed as **unassigned**, which is the answer to what to declare next. The
synthesized foreman is bound like any other agent, by its harness.

Refused when the config loads, naming what is wrong: a `provider:` that names
no declared provider (also refused by the Roster before it writes the file), two
providers claiming the same harness, the same provider name twice, `env:` on a
`subscription`, `plan_monthly_usd:` on an `api-key` or below zero, a `kind`
other than `subscription` or `api-key`, a provider claiming `shell` or a shell
agent naming one, and an `infrastructure:` block in a nested scope's own file --
only the root's is read.

The provider cards also show the latest 5-hour and weekly rate-limit windows,
when each resets, freshness and attribution quality, a snapshot-derived
trend, and the active agents and run instances bound to the account. The
readings of every run bound to the account form one timeline, so the trend
spans a handoff from one run to the next. A reading is dated by its sample
time: one older than fifteen minutes, or one whose runtime did not say when
it sampled, is marked stale. Its `direct` or `apportioned` badge is the
attribution of the interval that reading closed, fixed when it was sampled
rather than read off who is running now. Missing, stale, or unattributable
readings say so rather than rendering as zero. The same
snapshots supply per-run plan share and `factory cost --by provider`; Factory
records token and API-equivalent cost measurements only when the configured
session observer supplies them.

The host half of the page is read live on every request, from `sysctl` and
`libc` rather than a subprocess per field: model, chip, cores, memory, OS,
uptime, load and the root filesystem. Any of those that cannot be read is
`null`, never a failed request, and only macOS answers all of them.

### Backup

`.factory/` holds the only copy of the company's operating history -- the
database, the knowledge vault, the policies, goals, scenarios, quality
profiles and VEX judgments -- and git tracks none of it. The root config
names where a copy goes, and the daemon takes one on a schedule:

```yaml
# root .factory/config.yaml
infrastructure:
  backup:
    destination: /Volumes/Backup/factory     # an external disk, NAS mount or synced folder
    schedule: { cron: "0 3 * * *", timezone: Europe/Berlin }
    keep: { daily: 7, weekly: 4, monthly: 6 } # grandfather-father-son
    include_logs: false                       # also .factory/guides/ and .factory/logs/
    encrypt_to: age1...                       # optional (#152): encrypt every snapshot to this recipient
```

A snapshot is one `factory-backup-<instance>-<utc>.tar.zst` holding:

- `.factory/factory.sqlite`, copied with `VACUUM INTO` on a connection of its
  own -- one read transaction, so the copy is consistent while the daemon
  writes, and never a file copy, which WAL would make torn -- then checked with
  `PRAGMA integrity_check` before anything is archived;
- the root `.factory/config.yaml` and every registered scope's own;
- `.factory/{knowledge,datasets,policies,goals,scenarios,quality,vex,intake,budgets}/`, whole;
- every scope's own declared `backup.include` directories (`#279`, below);
- a `manifest.json`, written last: instance, daemon version (there is no
  build commit compiled in, so none is claimed), the database's
  `user_version`, tables and integrity result, and the path, size and sha256
  of every other file.

Never in it: `.factory/secrets.yaml` or anything under a `secrets/`
directory (not even opened), `.env` files, symbolic links (not followed --
each is named in the manifest instead), the `-wal`/`-shm` files, the socket,
`.factory/worktrees/`, and scope source code, which is backed up by pushing
it to its git remote. Each file is read once and hashed and archived from the
same bytes, so the manifest cannot disagree with the archive. The archive is
written as a hidden `.partial` and renamed into place only when complete and
synced.

**A scope's own data outside git (`#279`).** `.factory/` is backed up, and
source code is backed up by pushing it to its git remote -- but a scope's
data that lives in neither, gitignored on purpose (business records, personal
data, anything too large or too sensitive for a repository), falls through
both. A scope declares it in its own `.factory/config.yaml`:

```yaml
# a scope's own .factory/config.yaml
scope:
  name: finance
  backup:
    include: [../data/finance, ../data/invoices]   # relative to the scope directory
```

Each entry is resolved against the scope's own directory and must stay
inside the instance root once every `..` is resolved by path component, never
by string prefix. Snapshots archive every file found there -- in the
manifest with its path, size and sha256, exactly like `.factory/` above --
at its path relative to the instance root, the same convention every other
archived file already follows, so an unpacked snapshot is laid out exactly
like the instance it came from. `verify` checks these files by checksum
exactly like any other, failing on one missing, changed or unlisted; `restore
--into <new-root>` puts them back at the same relative paths, never over the
live instance. The same exclusions hold inside a declared directory without
exception: anything under a `secrets/` component is never opened, `.env`
files are never archived, and a symbolic link is never followed (named in
the manifest instead, like any other excluded file).

A declaration is never a load-time failure -- scope configs are read once, at
daemon startup, and a directory that does not exist *yet* is routine: it is
created later, without a restart, and is included starting with the very
next snapshot with no further action. Only a declaration that is
structurally unsafe is refused: it escapes the instance root, sits under (or
is itself) a `secrets/` component, or is itself a symbolic link. A refusal is
a finding, reported wherever the directory would otherwise be shown --
`factory backup status`'s and the L1 Backup page's own "Scope data" section
-- never a reason the daemon fails to start or any other scope's backup is
affected. The same section shows, per declared directory, its file count and
total size in the newest snapshot, resolved fresh from the live config on
every read -- so a missing directory shows as missing right up until it is
created, and a refused one keeps showing why for as long as the declaration
stays that way.

Such data is typically the most sensitive a snapshot holds -- personal data,
business records -- so `encrypt_to` (below) is strongly recommended whenever
a scope declares one.

**Encryption (`#152`).** `infrastructure.backup.encrypt_to` names a single
native X25519 recipient (`age1…`, from `age-keygen` or an equivalent); an SSH
or plugin recipient (`age1yubikey1…`, `ssh-ed25519 …`) is refused when the
daemon starts, not silently downgraded to plaintext. With it set, the
tar/zstd stream is written straight through an
[`age`](https://age-encryption.org) stream encryptor into the same hidden
`.partial` file, so no plaintext byte ever reaches the destination; the
archive is named `factory-backup-<instance>-<utc>.tar.zst.age` instead of
`...tar.zst`, and a destination holding both is one retention history.
Whether a given archive is encrypted is read from its own bytes (the age
format's magic header), never from its name or the live config, so a renamed
file or a config changed after the fact is never misreported. The daemon
never stores the recipient's matching identity -- only an owner, supplying
one with `--identity <file>` on `verify` or `restore`, can decrypt a
snapshot; a config asking for encryption gets it, but nothing here can prove
that encrypted snapshot restores without a person doing so by hand.

    factory backup [status]          the hero: age against the schedule, destination, last verify, warnings
    factory backup list              every snapshot, verified or not, and the rule that keeps it
    factory backup run               take one now, then apply retention
    factory backup verify [<name>] [--identity <file>]
                                      prove one would restore; an encrypted snapshot needs --identity; exits
                                      non-zero on a failed check
    factory backup restore <name> --into <new-root> [--identity <file>]
                                      verify, then restore into a new root

`GET /api/backup`, `POST /api/backup/run` and
`POST /api/backup/verify?snapshot=` are the same three over HTTP, and the
**L1 › Backup** page draws them. `run` and `verify` need `backup.run`, which
only an agent in the root scope may hold, like `policy.attest`; reading is
open to every agent. The HTTP verify endpoint never accepts an identity --
decrypting an encrypted snapshot is CLI-only and owner-only, the same as
restore, whatever grants a role holds.

**Restore** is CLI-only and owner-only; there is deliberately no HTTP or UI
endpoint and no role grant for it. It runs the same archive-path, manifest,
checksum, database-schema and authored-content checks as `verify`, staging the
exact checked files in a temporary sibling of `<new-root>`. Only after every
required check passes does one rename make the root visible. `<new-root>` must
not exist or must be empty, and may never be the running instance. A corrupt,
incomplete, unsafe or database-incompatible archive leaves neither a partial
root nor a staging directory. The command prints the exact
`factory-daemon --root <new-root> run` and `factory --root <new-root> status`
commands for a switch-over, but never stops a daemon, switches roots or starts
the restored instance itself. Both plaintext and encrypted archives are
supported; an encrypted one needs `--identity <file>` holding the one native
age identity that matches its recipient, or restore is refused before
anything is staged.

**Verify** unpacks a snapshot into a temporary directory -- never over the
instance -- refusing any entry that would land outside it, then checks every
sha256 against the manifest (a file missing, changed or unlisted fails it),
runs `integrity_check` on the database copy and compares its schema version,
loads the root config, and loads every authored-content directory with the
loader the daemon uses: policies and drafts, goals, scenarios, quality
profiles, CycloneDX VEX judgments, datasets and the knowledge index. A file
one of those loaders cannot parse is a warning, not a failure: the checksums
have already proved it is byte for byte what was backed up, so it is broken
in the live instance too. Every verification is recorded; the page's "last
verified" only counts snapshots still in the destination. An encrypted
snapshot (`#152`) decrypts first, given `--identity <file>`; a `decrypt`
check names the identity's public recipient. Without an identity, verifying
an encrypted snapshot is refused outright -- `snapshot X is encrypted; run
factory backup verify X --identity <file>` -- and nothing is recorded: that
is a fact about the request, not a verdict on the archive. A wrong identity
still runs and is recorded, failing only the `decrypt` check.

**The job.** Once a minute the daemon looks whether the schedule's next slot
after the later of the last attempt and the newest archive has passed, so a
daemon that was down at 03:00 takes that night's backup as soon as it is
back, once. **Retention** runs only after a backup succeeded, only on file
names that are this instance's archives -- nothing else in a shared folder is
ever listed or deleted -- and never deletes the newest. Each rule keeps the
newest snapshot of each of its most recent days, ISO weeks or months (in the
schedule's timezone) that have one.

**Verification drills (`#156`).** `infrastructure.backup.verify_schedule`
(`{ cron, timezone }`, the same shape as `schedule`) is a second, independent
schedule for `factory backup verify` itself, so a restore is proven on a
cadence, not only when somebody remembers to run one:

```yaml
infrastructure:
  backup:
    destination: /Volumes/Backup/factory
    schedule: { cron: "0 3 * * *", timezone: Europe/Berlin }
    verify_schedule: { cron: "0 4 * * 0", timezone: Europe/Berlin } # weekly drill
```

The same job loop runs it, right after the backup check: a drill is due at
the verification schedule's next slot after the newest verification recorded
of *any* trigger -- a manual `factory backup verify` satisfies it too -- or
after the daemon booted if nothing has ever been verified, so a daemon down
across several slots drills exactly once when it returns, the same catch-up
the backup itself gets. When a backup and a drill are due on the same tick,
the backup runs first and the drill waits for a later tick, so it always
verifies the fresh snapshot rather than racing it. The drill calls the same
`backup_verify` a person would, unnamed (the newest snapshot) and with no
identity, so it takes the same `backup_busy` exclusion and records the same
`backup_verified` event and row, `by: "schedule"` -- pass or fail feeds
`last_verified` and the policy facts and metrics below exactly as a manual
verify does. Busy or no snapshot yet record nothing, so the slot stays due
and the next tick tries again; a corrupted archive is recorded `ok: false`,
same as a manual verify's own failure. An encrypted newest snapshot
(`#152`) is never drilled -- the job never holds an identity -- so it is a
skip, not a failure: nothing is recorded, and the reason (`newest snapshot
is encrypted; verify it with --identity`) is logged once per due slot,
never once a minute for as long as it stays that way. `factory backup
status` prints the drill's own schedule and its next slot as `next drill`,
and the skip reason when one applies; the L1 › Backup page's hero shows the
same next to "Next backup". `verify_schedule` is optional and
`BackupConfig` stays `deny_unknown_fields`, so an existing config without it
is unchanged and an older daemon refuses the new key outright rather than
silently ignoring it. Out of scope: taking a backup as part of a drill,
auto-restore, and a backup-specific scenario path -- see "Signposts" below
for how a scenario reads backup age instead.

**Warnings are facts, not guesses:** no backup configured; the last attempt
failed, with its reason; the destination missing (only its last component is
ever created -- a missing parent is most likely an unmounted disk, and
creating `/Volumes/Backup/factory` on the system disk would be the backup that
looks fine and is not); the destination on the **same device** as the
instance (same `st_dev`), which is a copy, not a backup; the newest backup
stale (one slot missed, plus two hours' grace) or overdue (two); no schedule;
no snapshot in the destination verified, or the last verification failed; a
scope's repository ahead of its upstream, with no remote, or with no upstream
at all; and Time Machine not configured. A destination inside the instance's
own `.factory/` is refused. The code and Time Machine warnings hold whether
or not a backup is even configured -- source code is backed up by pushing
it, not by this snapshot -- so they still follow the "no backup configured"
warning rather than being skipped by it.

**Code and Time Machine (`#155`).** Scope source code is backed up by
pushing it to its git remote, never by the snapshot above, so the page says
what `git` itself reports for each registered scope's repository: its
current branch's remote and how many commits are not on it, **as of the
last fetch** -- this never fetches, pushes or configures anything. Two
scopes whose directories are the same repository (a nested scope sharing
the root's checkout) are probed once and share one row's worth of fact.
Every state is explicit rather than guessed: `no_directory`,
`not_a_repository`, `no_commits`, `detached_head`, `no_remote`, `no_upstream`,
`tracked` (with the remote, the upstream and the exact count ahead) or
`inspection_failed` when a `git` probe itself failed or timed out. A remote
URL is only ever shown redacted -- `user:password@`/`token@` userinfo is
stripped from an `http(s)` URL before it reaches the wire; a
scp-like `git@host:owner/repo.git` or an `ssh://` URL carries no such
userinfo and is shown as is. On macOS, `tmutil destinationinfo` is read the
same read-only way and reported `configured` (naming each destination),
`not_configured`, or `unavailable` when `tmutil` could not be asked; every
other platform reads `unsupported`. Unknown, failed or unsupported states are
shown as unknown -- never claimed as a problem or as fine.
`factory backup status` prints a `CODE` block and a `TIME MACHINE` line
alongside the snapshot status; the L1 › Backup page draws the same as a
"Code" table and a Time Machine fact, regardless of whether a backup is
configured at all. When any scope declares `backup.include` (`#279`), the
same command prints a `SCOPE DATA` block -- one line per declared
directory, its live status (ready, not yet created, or a refusal) and the
newest snapshot's own file count and size -- and the page draws the same as
a "Scope data" table, also regardless of whether a backup is configured.

Every backup and verification is an event -- `backup_completed`,
`backup_failed`, `backup_verified` -- and a row in an append-only
`backup_events` table. A failure is never a crash: a full disk or an
unmounted volume is a `backup_failed` with the reason, a warning on the page
and a line in the log.

**Policy facts and metrics (`#154`).** One `BackupFact` -- `configured`, the
newest snapshot's timestamp, and `recent`/`offsite`/`verified`, each an
`Option<bool>` -- is derived from the same captured state as the page above,
off `Engine::backup_fact(now)`, but never the repository or Time Machine
probes: a policy report or a metric call never spawns `git` or `tmutil`. No
backup configured reads `false` on all three; a destination missing or
unmounted reads indeterminate on all three, since even "no" would be a
guess about an archive nobody can currently list. The "Policies" section
above documents the three `daemon` facts this backs
(`backup_recent`/`backup_offsite`/`backup_verified`) and the "Goals"
section the two registry metrics (`backup_age_hours`/
`backup_verified_age_days`) it also backs. `encrypt_to` (`#152`) needs no
special case here: an encrypted newest snapshot counts toward
`backup_verified` only once an owner has actually verified it with its
identity, exactly as a plaintext one does.

A scope's declared `backup.include` directories (`#279`) need no special
case here either, for the same reason: `backup_verified` already means "the
newest snapshot's every listed file checked out by checksum", and a
declared directory's files are just more entries in that same manifest --
checked, passed or failed, exactly like `.factory/` itself. The one thing
`backup_verified` cannot see is a declaration never fed into any snapshot at
all because it was refused or still missing at every backup since: that is
the "Scope data" section's own finding, visible on the page and in `factory
backup status`, never folded into this one fact. A policy control that wants
coverage of a scope's own data specifically -- `gobd/datensicherung`, say --
still has to read that finding itself; `backup_verified` only ever answers
for the snapshot as a whole.

### The host's power mode (#260)

The L1 **Mac** tab shows the Mac's energy mode -- *Automatic*, *High
performance*, *Energy saving*, which `pmset` numbers `powermode 0`, `2` and
`1` -- as a three-way segmented control. `GET /api/host/power-mode` (the
`host.power_mode` request, `factory power-mode`) reads `pmset -g custom` for
AC and battery separately, `pmset -g cap` for whether the host offers the
modes (`lowpowermode` / `highpowermode`), and asks `sudo -n -k -l -l -u root --
/usr/bin/pmset -a powermode N` for each offered mode. This never executes the
command, ignores cached credentials and requires the matching verbose rule's
explicit `!authenticate` (NOPASSWD) setting; exit zero from a listing alone
does not prove passwordless write permission. AC and battery that disagree read *mixed*. Off
macOS the answer is "not applicable", never an error.

`POST /api/host/power-mode` with `{"mode": "automatic" | "high_performance" |
"energy_saving"}` (the `host.power_mode.set` request, `factory power-mode
high-performance`) runs `sudo -n -k -u root -- /usr/bin/pmset -a powermode N` for every
power source, then reads it back. Missing, failed or disagreeing read-back
returns an error, not success; an accepted write is still journaled with its
confirmation status. An unreadable before-state refuses the write. Any other body -- a number, an unknown name,
an extra field, nothing -- is a 400 before the engine is asked; the number
comes from a `match` over the closed enum, and the command runner takes only
`&'static str` arguments, so nothing a caller sent reaches a command. The
daemon is a launchd job with no TTY, so `sudo -n` never prompts: setting works
only once the owner installs a drop-in scoped to exactly the three commands,
which the tab shows (with the user the daemon runs as) until it is there:

    factory ALL=(root) NOPASSWD: /usr/bin/pmset -a powermode 0, /usr/bin/pmset -a powermode 1, /usr/bin/pmset -a powermode 2

at `/etc/sudoers.d/factory-pmset`, checked with `visudo -cf` before it is
installed `0440` root-owned. The `host.power` grant is explicit vocabulary
and never part of a `*` or a `foreman`, but even an explicitly granted agent
cannot write: only the owner through UI/CLI changes the mode, and
the click is the confirmation. Each change is journaled under `factory:host`
with who, from and to. Tests never run a real `pmset` or `sudo`: under
`cfg(test)` there is no runner unless a test injects a fake.

## Writing a plugin

A plugin is any program that reads one JSON object per line on stdin and writes
one per line on stdout. No shared ABI, no Rust, no rebuilding the daemon.

Put it in `.factory/plugins/<name>/` with a manifest:

```yaml
name: my-agent
kind: agent                  # agent | task  (a page is declared by its scope, below)
description: what it is
command: ["python3", "adapter.py"]
timeout_seconds: 30
```

The protocol:

```
in   {"id": 1, "method": "agent.prompt", "params": {...}}
out  {"id": 1, "result": {...}}
out  {"id": 1, "error": {"message": "..."}}
```

Every plugin answers `describe`. The daemon calls it at startup, so a plugin
that is broken says so then rather than when a task needs it. A plugin that
will not load is reported and skipped; it never stops the daemon.

An **agent** plugin answers two more methods. `agent.launch_spec` says how the
runtime should bring the agent up — either a harness the runtime knows by name
(`{"kind": {"named": "gemini"}}`) or a command to run in the session
(`{"kind": {"command": ["my-agent", "--headless"]}}`). `agent.prompt` returns
the text to submit. Both are given the task, the working directory, the path to
the `factory` binary, the callback token, the knowledge pages the run was
handed (`knowledge` on the binding, only when the task asked for them),
`reporting_contract` — the exact
wording the built-in agents use to say how to report back — and
`factory_guide` — the same wording they use to say what Factory is, who this
agent is, and which commands its role allows. Paste both rather than
rewriting them.

A **task** plugin answers `task.create`, `task.get`, `task.list`, `task.update`,
`task.delete`, `task.append_entry`, `task.entries`, `task.due`, and the run
side: `run.create`, `run.get`, `run.update`, `run.list`, `run.active`,
`run.active_all`, and `run.entries`. That is what it takes to back tasks with an
issue tracker instead of the local database.

`examples/plugins/shell-plugin/` is a complete, working example in about eighty
lines of Python. Copy it. `examples/plugins/file-store/` is the same for the
task-store seam -- tasks in one JSON file, and a refusal of everything that
belongs in the instance's ledger store instead.

There is no plugin kind for a session observer yet: the registry takes
built-in ones only, and the `herdr` observer already asks a herdr plugin for
its `usage` action. That action's JSON is the #117 contract; an optional
`digest` per session names the observer's own record of it.

A plugin may not take the name of an adapter that already exists; the registry
refuses the collision rather than silently shadowing a built-in.

A **page** is the third kind (`#343`), and the only one with no process: a
scope declares it under `scope.pages`, an agent supplies its HTML at runtime
with `factory page publish`, and the UI shows it sandboxed -- see "Scope
pages". Nothing goes in `.factory/plugins/` for one.

## Interfaces

Both interfaces speak one request envelope, so they cannot drift apart. The
socket carries it directly, one JSON object per line:

```sh
echo '{"op":"task.list","params":{}}' | nc -U .factory/factory.sock
```

HTTP maps REST onto the same thing — `GET /api/tasks`, `POST /api/tasks`,
`POST /api/tasks/{id}/run`, `GET /api/tasks/{id}/runs`, `GET /api/runs/{id}`,
`GET /api/runs/{id}/entries`, `GET /api/tasks/{id}/entries` (`?task_only=true`
for only the task's own lines, none of its runs'), `GET /api/runs/{id}/output`,
`GET /api/runs/{id}/usage`, `GET /api/tasks/{id}/usage`,
`GET /api/costs?group_by=&from=&to=&scope=`, `GET /api/agents`,
`POST /api/agents/scale`, `POST /api/agents/rename` (`{scope, from, to}`),
`POST /api/agents/start` (`{scope, name}` for
every instance, plus `instance` for one), `POST /api/agents/stop-check` and
`POST /api/agents/attach` (`{id}`; see "Task agents and standing agents"
above), `POST /api/agents/harness` (`{id, harness, model, force}`, or `{id}`
alone for the config's), `GET /api/harness-models?harness=`,
`GET /api/agent-runtime`, `GET /api/environment`, `GET /api/observe?scope=&wait=`, `GET /api/observe/access?scope=`, `GET /api/infrastructure`,
`GET /api/backup`, `POST /api/backup/run`, `POST /api/backup/verify?snapshot=`,
`GET`/`PUT /api/notifications`, `GET /api/owner-messages?show=&class=&limit=`,
`GET /api/owner-messages/{id}`,
`POST /api/owner-messages/{id}/answer`, `GET /api/rules`, `DELETE /api/rules/{id}`,
`GET /api/notifications/preview`, `POST /api/notifications/test` and
`GET /api/notifications/test/{delivery}` (see
"Messages to the owner" above),
`GET /api/knowledge?scope=&own=`,
`GET /api/knowledge/search?q=&tags=&scope=&limit=`,
`PUT /api/knowledge/files?path=&scope=&overwrite=` (raw bytes, its own 50 MiB body
limit), `GET /api/benchmarks`, dataset CRUD under `/api/datasets` (plus
`POST /api/datasets/{name}/cases`, `.../import` and `.../from-tasks`, and
`DELETE /api/datasets/{name}/cases/{id}`), bench runs under
`POST /api/bench/runs` (creates the version's run or adds to it),
`POST /api/bench/plan` (the same body; says what that would do and changes
nothing), `GET /api/bench/runs[?dataset=]`, `GET /api/bench/runs/{id}`,
`POST /api/bench/runs/{id}/cancel[?agent=]` and `.../clean[?agent=]`, policy status and detail under `GET /api/policy?scope=` and
`GET /api/policy/controls/{framework}/{id}?scope=`, attestations under
`POST /api/policy/attestations` and
`POST /api/policy/attestations/{id}/withdraw`, closing a gap under
`POST /api/policy/remediate`, an audit export under `GET
/api/policy/export?scope=&format=` (a download, not the ordinary envelope —
see "Policies" above), computed metrics under `GET /api/metrics?ids=a,b`
(empty `ids` is every non-parameterised metric plus whatever the loaded
goals and policy catalogues imply), the L6 Goals tab under
`GET /api/goals?scope=&cycle=`, check-ins under
`POST /api/goals/checkins` (see "Goals" above), the L6 Scenarios tab under
`GET /api/scenarios?scope=`, turning one into real work under
`POST /api/scenarios/promote`, and recomputing driver outcomes and the
forecast under `POST /api/scenarios/whatif` (see "Scenarios" above), the
L5 Quality attributes tab under `GET /api/quality?scope=` and a scenario's
remediation task under `POST /api/quality/remediate` (see "Quality
attributes" above),
L4 Line tab under `GET /api/operations?scope=&window=`, skipping a
schedule's next slot under `POST /api/tasks/{id}/skip-next` and answering
a blocked run under `POST /api/runs/{id}/answer` (see "Line" above),
the Operations tab under `GET /api/environments?scope=` and its Web analysis
under `GET /api/web-analysis?scope=`, a deployment's
start and end under `POST /api/deployments` and
`POST /api/deployments/{id}/finish`, and `POST /api/releases` (see
"Operations" above),
scope pages (`#343`) under `GET /api/pages?scope=`,
`GET /api/pages/page?scope=&name=`, `GET /api/pages/data?scope=&name=&version=`,
`POST /api/pages/publish` and `POST /api/pages/rollback`, a page itself at
`GET /pages/<scope>/<name>?v=` under its own CSP (see "Scope pages"),
workflow CRUD under
`/api/workflows`, workflow-run
start/list/cancel under `/api/workflows` and `/api/workflow-runs`, and
`POST /api/rpc` for the raw envelope (its body may be as large as the
biggest page a scope may declare, 96 MiB, where every other route keeps
axum's 2 MB default). `GET /ws`
is the event stream: a snapshot of every task first, then one message per event.

Adding an interface — mcp, or anything else — means translating to that
envelope, not inventing a second API. The `telegram` interface (#338) is
one: mounted for each channel with an `inbound:` block (it is not a
`daemon.interfaces` kind), it turns what the
owner writes into `task.create`, `task.run`, `task.update`, `task.list`,
`intake.add` and `notify` envelopes, handled as the owner's -- see "Taking
messages in".

### The login

The web interface has one user, the owner, and one password. Set it on the
machine that runs Factory:

```sh
factory login set-password       # asks twice, shows nothing
factory login status             # set since when, how many logins are open
factory login logout-everywhere  # every browser has to log in again
```

There is no default password, and these three work for the owner only.
`set-password` works over the control socket only, never from a browser, so it
is also the way back in when the password is forgotten. It ends every login.

**Who is let in.** `interfaces/login.rs` checks every request before the
router sees it, so a route added later is closed until somebody opens it there.

| | a browser that logged in | an agent's token | anything else |
|---|---|---|---|
| `GET /` | the UI | the login page | the login page, with 200 |
| the login page's own files, `POST /api/login` | open | open | open |
| `POST /api/rpc`, `/api/pages/publish`, `/api/tasks/{id}/report`, `/api/tasks/{id}/suggest` | the owner, or the agent whose token the body carries | that agent, with its role | 401; an unknown or expired token 403 |
| everything else, both WebSockets included | the owner | 401 | 401 |

So `factory --url` without an agent's token is refused, and so is a script that
calls the API with `curl`. On the machine itself leave `--url` out: the control
socket asks for no login. `factory agent configure <scope> --file agent.yaml`
does there what `POST /api/agents/configure` does for the UI.

**Without a password** a listener past loopback answers agents and nobody else,
and its page names the command to run. A loopback listener works as it did
before there was a login, with a warning at every start, but only for a browser
that asked for `localhost` or a loopback address. A request for any other name
came through a proxy, or from a site that pointed its own name at this machine,
and is refused. **With a password** there is no exception for any address, and
no header such as `X-Forwarded-For` or `Tailscale-User-Login` counts: anyone on
the network can send one.

**A login** is a random secret in a cookie that scripts cannot read
(`HttpOnly`, `SameSite=Strict`, and `Secure` when the browser came over https).
It lasts 30 days from its last use and survives a restart of the daemon. Log
out under L1 Infrastructure, "Daemon and Mac". When a login ends, its open
sockets close, and an open page asks for the password over what it shows, so
nothing typed into it is lost.

**Where a request comes from.** Every changing request and both WebSockets have
to come from the interface's own page: the browser's `Origin` has to match the
`Host` it asked for. A reverse proxy therefore has to pass the browser's `Host`
on, which `tailscale serve` does.

**Guessing** slows down for everyone at once, because behind a proxy every
address looks the same. After five wrong passwords the next try waits 1 s, then
2 s, and so on up to a minute; a quarter of an hour without a failure starts
over. During a wait the right password is not checked either, so somebody who
keeps guessing can keep others from logging in. Open logins go on working, and
`set-password` clears the wait.

**What is kept.** `.factory/secrets/login.json`, mode 0600: the password as an
Argon2id hash, each login as the SHA-256 of its secret. No backup contains it,
so a restored instance needs a password set. A file that cannot be read lets
nobody in until a new password is set. `factory task log factory:login` shows
logins, failures (the first at once, the rest counted every ten minutes),
log-outs and new passwords, without password, secret or address.

**Refused requests** of agents are in `factory task log factory:access`: a
token nobody issued, and a request the agent's role or run does not allow, with
who asked, for what, and why not. The first is written at once, the same one
again counted every ten minutes. No token is written down. A browser without a
login (401) is not listed there. `.factory/factory.sqlite`, which holds these
journals beside every task and token, is mode 0600.

**What it protects against** is other devices and people on the network. It does
not protect against a process that runs as the same user: that one can use the
control socket, which asks for no login. It does not encrypt either. Over plain
`http://` the password and the cookie can be read on the way, so put https in
front of it (`tailscale serve`, or a reverse proxy) on a network you do not
trust. A daemon older than the login ignores the password: going back to one
opens the interface again.

## The web UI

The header is one slim row (`#403`): the wordmark, the instance's name (its
root path is in the tooltip), the seven areas as plain text tabs, the
connection dot and the theme switch. **Overview** and the six levels each
have their views in the row below. On a narrow window the areas, the views
and the scope list each become a row that scrolls sideways rather than
wrapping. The scope list stays beside the view under the header and scrolls
by itself when it is long.

The views are **Dashboard**, **Pages** (`#343`, see "Scope pages"), **Site
plan**, **Activity**, **Inbox** and **Notifications** (`#463`, see "The
Notifications page"), then those of each level. Switching between
them is a small registry: one container shown, one tab lit, and whatever that
view needs to start or stop doing while it is not the one on screen. A view is
shown as soon as the daemon has said what the instance and its scopes are; the
task list, by far the biggest thing the page reads, arrives over the socket
behind it, and a view that counts tasks says it is loading until then.

A page shows its content first. What explains a page sits behind the **?**
beside its title; errors and findings stay on the page, and so does one line
wherever it limits what the page may be read to mean (Roles are guard-rails,
not a security boundary; every agent can reach the credentials Secrets lists).
Questions and notices are the page's own dialogs and toasts, never the
browser's.

Three things work the same on every page (`#415`):

- **Tabs.** A page that has more than one box shows one at a time, as tabs
  with a count and, where something wants attention, a dot. A tab with nothing
  in it stays, muted. The tab is part of the address
  (`#<scope>/<level>/<page>/<tab>`), so a reload and back/forward keep it.
- **Overlays.** Whatever opens from a click (a task, an agent, a policy and its
  controls, a key result, a metric, a release, a day's detail) opens over the
  page, full screen on a phone. It has an address of its own after the page's,
  Back and Escape close it, and one opened from another goes back to it.
  Closing a form asks before it throws away what you typed.
- **Links.** A task, run, agent or scope named anywhere is a link to it.

A list holds one line per entry and shows the first 20 (10 per board column),
with **Show more** below; a long table has a filter field.

A task or run state has one colour everywhere: queued grey, running blue,
blocked amber, done green, failed red. Green, amber and red also mean ok, warn
and bad where the page speaks of health rather than of a state. There are six
text sizes, none below 11 px outside a drawing.

**Tasks** is a board or a table (`#403`), with one filter field over title,
scope and agent. The board's columns are Blocked, In progress, Due and waiting
(a slot that has come due, a queued retry, a wait for a `max_sessions` slot),
Scheduled, Manual and Closed; they are equally wide, fill the window and scroll
by themselves, and each shows its newest 10 until asked for more. A card says
the title, the scope and agent, and the one thing that matters now, in one
line: its age, its schedule in words, or why it failed.

Clicking a task opens its overlay: title and status, then what it failed on
or produced, once; then its instructions, runs, journal, terminal and usage,
with ids, worktree path, branch and the rest under **Details**. Run or Cancel
is the one primary button, and Close and Delete are in the `…` menu (Delete
asks first). The terminal is shown from the moment a run exists — live from the
session while it runs, and the transcript kept at the end once it does not — so
there is never a button to press to find out what an agent is doing.

**New task** asks for a title, instructions, a scope, an agent, **When** (now,
manually or on a schedule) and an **Estimate**, filled in from finished work
like it with the reason under the box (#476); worktree, knowledge hints, an
estimated range and cost, timeouts and labels are under **More options**, which opens by itself when an
edited task uses any of them. Its one button follows **When**: *Create and run*
for now, *Create task* otherwise. Closing any overlay puts the keyboard back
where it was.

**Intake** is the same board over the four stages of the quality gate. A
overlay opens per item; closing it as won't fix and flagging it as a security
report are in its `…` menu.

Both pages show a terminal, and it is a real one. The daemon asks the runtime
for whole frames -- the grid herdr has already rendered, roughly four times a
second, sent only when it changed -- and every keystroke goes back as the bytes
a terminal would send. Arrows, Tab, Ctrl-C and an agent's own escape hatch all
work, because herdr passes the bytes to the pane untouched and there is no
table of key names in between to fall behind what a keyboard can do. Click the
screen and type — there is nothing else under it, because there is nothing a
button could do that a key does not. A run that has ended has no session left
to mirror, and then what is shown is the transcript the daemon kept.

The page has two themes, **foundry dark** and **foundry light**, switched by the
icon in the header and remembered per browser. Dark is what a page with nothing stored
gets. There is no `prefers-color-scheme` rule anywhere: a stored choice and an
OS query fighting over the same tokens is a bug that only turns up on somebody
else's laptop. The terminal keeps its dark ground in both, because an agent
draws for a dark pane and inverting it would invert its own colours.

The type is IBM Plex, loaded from Google Fonts. A machine with no internet
falls back to a system stack and the page is still readable, just not
condensed — the only thing this page fetches from anywhere but the daemon.

There is no terminal emulator in the page. herdr's frames have already had
every cursor move and scroll applied, so what arrives is text and colour, and
eighty lines turn that into HTML.

**Occupancy** is a chart: one row per agent, grouped by scope, drawn against a
shared clock. A bar is a task, and its colour is its state: working, done,
failed, closed, waiting for you. The kinds of evidence are kept apart:

- a **filled bar** is a run, or what a standing agent does in its own
  conversation (see "Direct work"): the agent said when it began and ended. A
  run is on its agent's row, an agent's own work in the lane of the session it
  happened in;
- the **dotted outline** ahead of an open bar reaches to its expected end, by
  the agent's newest estimate. A dispatched run's estimate is time on the clock;
  an agent's own work is measured in working time, so its outline moves on while
  it waits for you. Where the first estimate was used up there is a **mark**,
  and the bar is lighter from there on;
- a **striped foot** is time it waited for a person;
- a **dashed bar** past the now line is a schedule's next firing, drawn as
  wide as that task's estimate, which follows its own finished runs unless a
  person set it (#476);
- a **striped block without a fill** is work without a task: a standing agent
  was seen working for more than two minutes and had no task open. That is the
  liveness record's word, what the runtime saw on the screen, so it has no name;
- the **thin line** under a lane is that session being up at all (#331), with a
  mark where a stretch ended: it went away and came back, it is gone, or a
  person stopped it. For an agent with `track_work: off` the line also says when
  its terminal was busy, and nothing else does.

Pointing at a bar, or the first tap on a phone, opens a **card**: the task, where
it came from, what it took against its estimate, how long it waited and what
came of it. A click, or the button in the card, opens the task. A bar too short
for its title has it in the card only, and the legend names what is on the chart
and nothing else.

Standing agents come first in each scope, under their own heading, with a
`permanent` or `temporary` badge and their current state as a coloured dot;
**Standing only** hides everything else. The right-hand column is a task agent's
busy share of the window. For a standing agent it is what it does now (`working`,
`ready`, `waits for you`) over how much of its working time in the window belongs
to a task (`67% tracked`); how long it was up and the slots it holds against its
`max_sessions`, the same count `factory status` and admission use, are in the
tooltip. Both the uptime and the liveness come from
L4's record of L3's observations, which starts when Factory started keeping
it; a daemon restart reads as a session that went away and came back, because
nothing watches a session while the daemon is down. The chart looks a quarter of
a window ahead of now, so the next
scheduled run has room to be read. A group heading is the scope's name (its
path is in the tooltip), and task agents with nothing in the window fold into
one "n idle agents" line (`#403`); a narrow chart takes fewer ticks.

**Roster** is the list, tabbed into the agents that are up, those on demand
and all of them: each scope (name and path), then one row per agent —
a state dot with a word, name and harness, role, and what it is doing. A row
has one button, whichever fits (**Start task…**, **Terminal** while it runs,
**Start**); everything else is in its menu, **Delete** last and confirmed
(`#403`). A standing agent shows `instances 2/3 up` with − / +
to change how many standing sessions it keeps (`#329`; offered where the
declaration is the scope's own), and, once it has more than one, a line per
instance with its id, state, uptime and what its runtime last said it was
doing (`#330`); one draining after a scale-down is marked so, one a person
stopped says who, and one somebody is in front of is tagged `attended`. Each
instance's line has its own **Terminal** (the live terminal below, for that
instance's session), **Connect** (shows and copies `factory agent attach
<id>`, with herdr's own line underneath as the fallback; off for a shell
pane, which has none) and **Stop** or **Start** for that instance only. With
a single instance those are the row's own buttons. The row's Start brings up
whichever instances are down and its Stop takes every live one down. Any Stop
asks the daemon first and, when a person is attached or the instance is in
the middle of something, says which in the page and waits for **Stop anyway**
-- see "Task agents and standing agents". A standing agent can be started,
stopped, and opened —
the agent's overlay has its facts, instances and runs, and its terminal is live, and there is a line to type into it with keys for Enter,
Esc, ↑, ↓ and Ctrl-C. That is enough to answer the prompt an agent is sitting
on, which is usually a first-run trust dialog or a login. Every agent also
offers **Start task…**, which opens the create form with that scope and agent
already chosen. A task run's terminal takes the same input.

Next to **Terminal** a standing agent has a **Chat**, which is the one to use
on a phone: a terminal opens no keyboard there. It reads the conversation from
the file the harness itself keeps (Claude Code, codex and pi), so it is the
same conversation the terminal shows, whoever wrote in it: what was said is
text, and what the agent did in between is one line that opens. What you send
goes in with Enter; while the agent works it waits, marked *sent, not read
yet*, until the agent takes it, and **Interrupt** presses Escape. A question
on the agent's screen -- a permission prompt, a menu -- is in no conversation
file, so then the chat shows that screen with keys to answer it, and sends
nothing as a message: its Enter would be an answer. A harness whose
conversations Factory cannot read has its screen there and the same box. The
conversation is read for the owner alone (`agent.chat`), not for other agents:
unlike a screen, it is everything that was ever said to that one.

**Agent-runtime** shows the connection underneath those sessions. It groups
scopes that use the same effective runtime and asks the adapter for a
read-only diagnostic. For Herdr that includes its session and socket, client
and server versions and protocols, compatibility, restart-needed state and
capabilities. An unsupported adapter or failed probe remains a card with an
honest state; it does not take the daemon or the other runtime cards down.

**Roles** (`#<scope>/harn/roles`) has three tabs: the built-in roles, the
roles this scope writes or inherits, and **Who has which**, a matrix of roles
against grants. A role is one line saying what it may do ("Runs a scope: 34
permissions"); its overlay has what it is for, what it may and may not do, in
the phrases the daemon checks with, how far it reaches, in words, which agents
in the scope hold it (one given by `factory agent role` marked apart from a
declared one), and **Edit** / **Delete**. Where it was defined — `built-in`,
`instance`, `inherited from projects`, `defined here`, or `defined here ·
overrides projects` — links to that scope, and scopes below the selected one
that add or override roles are listed as links, so one scope's view is not
mistaken for the whole tree. With **All scopes** it shows the inheritance
itself: the built-in and instance roles once, then each scope that defines
roles, nested by path, with what it adds and what it replaces.

**New role…**, **Edit**, **Delete** and **Override here** act on the selected
scope and write its own `.factory/config.yaml` — `scope.roles`, or the top-level
`roles:` for the instance root — leaving every other line of the file where it
was. **Override here** copies an inherited role into this scope for editing; a
child never edits its parent's file. Grants are picked from the daemon's own
list and reach from own, scope or subtree, never typed. Changing a role
definition is the owner's alone (`role.define` and `role.delete` need the owner, not
`agent.configure`): an agent that could rewrite a role would not be bounded by
the one it holds. Redefining `worker` or `foreman` is refused, and so is
deleting a definition any agent still resolves to — declared or given, in that
scope or below — with every holder named; so is any save that would leave an
agent on a role nothing defines. A changed role holds from each agent's next
request; a guide already in a running session is not rewritten. The page says
in its own markup, not in anything it fetches, that roles are guard-rails and
not a security boundary.

The other pages of the Agent, Environment and Infrastructure levels share
one look (`#403`): a status as a dot and a word first, evidence folded, dates
in the reader's own clock, and colour only for a state that needs attention.
**Sandboxes** tabs what is sandboxed, what is not ("No sandbox" means the
agent runs on this machine without limits) and the evidence. **Secrets** tabs
declared, undeclared, locations and changes, folds "used by" and copies a renew
command with one button. **Dependencies** tabs documents, findings, services
and enforcement; with no scope selected it lists the scopes that have data.
**Important dates** is what is due (overdue, then unknown, then the soonest)
beside the full list. **Infrastructure**, **Doctor**, **Operations** and
**Backup** are tabbed the same way, one subject a tab.

**Dashboard** tabs what is happening now, history, the scopes and (where there
are any) scenario signposts. It is a resolved list of tiles (`GET /api/dashboard?scope=`, `#159`;
the built-in default is five KPI tiles, a by-scope table and an inbox). The
five default tiles still read the same `state.tasks`/`state.scopes` every
other view already holds, nothing fetched specially for them; a registry
`metric` tile or one of #150's newer view tiles (agent hours, occupancy
strip, compliance, cost -- `#162`) reads `/api/metrics`, `/api/occupancy`,
`/api/policy` or `/api/costs` instead, one shared request per endpoint per
render cycle, fetched only when the resolved layout actually names a tile
that needs it. An `inbox` tile puts the same list on the
dashboard: every blocked, failed and cancelled task, and every schedule
that missed its own next run, newest first. `blocked` is a real, first-class
status — "the agent needs a human before it can go on" — so this is never a
stub of one; what the daemon genuinely does not record is the *question*
itself, and the closest thing to an answer is the journal entry the agent
wrote when it blocked, shown if it wrote one.

The **Inbox** view tabs what needs you, renewals, proposed skill changes and
scenario signposts. Each item is a title line, a reason, its age and its
action. Items that stopped for the same reason sit
under one heading with a count, and each stays reachable and answerable on its
own. The Line's "Needs attention" uses the same rows (`#403`).

**Activity** is a live tail, not an archive: every event this page has seen
since it was opened, filterable by kind and by free text. There is a `/ws`
stream and a journal per task, but no queryable history behind either yet, so
the banner says plainly that nothing earlier than "now" is shown here.

**Site plan** draws the same scopes as one 3D model of a works site (`#413`),
seen from above with the roofs off or from the side with them on. A scope with
scopes below it is an **area**, a walled plot with its own streets; a scope
with none is a **building**. An area's own work -- its declared agents and
tasks -- is in its **yard**, an open plot beside its buildings. Streets join
every door to the main gate.

Open a building (click it, its label, or its row in the panel) to look inside:
a room for each of its largest folders, a common room, goods in (tasks due or
waiting for a slot), goods out (finished today), a red bay (out of retries),
and the agents. Rooms are only roughly to scale.

**Every instance is a figure** (`#493`): each open run, and each instance of a
standing agent that is up, at work or not. Two instances of one agent are two
figures (`keeper`, `keeper #2`); an instance and the task it is at are one, also
a task it opened for itself (`#476`). An instance that should be up and is not
is there too, in red. One that was stopped on purpose, and a task agent without
a run, are only in the panel. A room shows up to five figures and `+N` for the
rest; the panel lists all. Picking a figure opens the instance on its agent's
page, or the task of a run in a session of its own.

A figure stands where its instance works, the first of these that is known:

1. the folder changed last in the git checkout its session works in, also when
   the agent made that worktree itself;
2. the folder its session is in, when that is below the scope's own;
3. the last place known for this session, with its age.

Which checkout that is comes from the session observer: the folder of the
session and those of the programs it runs, never a conversation or a terminal.
Git is asked for folder names only, and at most every ten seconds while
somebody looks at the plan, every minute otherwise. When several sessions are
at work in one checkout, a change is given to none of them, unless only one
can have made it. What a worktree held before a session came there is not its
work, unless it made that worktree. Whoever has no place is in the common room, and the panel
says why: nothing changed yet, others work in the same folder, or the session
cannot be seen. A free instance stays, in grey, where it worked last. Places
are kept in memory, so after a restart of the daemon they are found again with
the next change.

A **van** is one open run: it drives the streets from the scope that asked for
it (or the main gate) to the scope doing it, halts while the run waits for a
person, and drives back when it ends. Its label says agent, task, route and
age. Tasks that are not due, or that nobody started, move nothing and leave no
crate; the panel counts them.

**What is wrong** is the Inbox's own attention list, so the two cannot
disagree: a strip above the drawing, and on each place a frame, a diamond and
the reason in words. Amber waits for a person, red is broken, and nothing else
on the page is either colour. With nothing selected the panel summarises the
site; with a place selected it shows that place's problems, work, queue,
agents and size.

Every building has a kind, which decides its outline and silhouette: `works`,
`studio`, `workshop`, `library`, `warehouse`, `office`, `bank`, `laboratory`,
`observatory`, `lighthouse`, `printshop` or `clubhouse`. A scope names one in
its config:

```yaml
scope:
  building: bank
```

Without it, the files decide between works (compiled source), studio (web),
workshop (scripts), library (documents), warehouse (data) and office (a mix);
an unknown name is drawn as if absent and the panel says so.
`factory-composition/src/building.rs` is the one place that decides kind and
size. **Size** comes from a bounded walk of the scope's directory
(`/api/site`, cached for five minutes) that skips dependencies, build output
and linked git worktrees; it sets a building's footprint and floors, and its
steps are sticky so a metric on a threshold does not flip the shape. Where a
directory cannot be read the panel says the size is not recorded, never zero,
and a walk that hit its cap says its numbers are a lower bound.

Frames are drawn only while something moves. Reduced motion parks every van
and jumps the camera; a browser without WebGL gets the same facts as text.

**Benchmarks** gets a segmented control — **Datasets**, **Runs** and
**Configurations** — each with its own hash route
(`#<scope>/imp/benchmarks/datasets/<name>`, `.../runs/<id>`,
`.../configurations`) that boots directly and survives reload and
back/forward. All three follow the rail: a dataset, its runs and a
configuration's agents show under the scope they are for and the scopes above
it, never under a sibling. In **Datasets**, selecting one opens its overlay
with cases and findings, *Add case* and *Run…* (which says whether it creates
the version's bench run or adds to it, and what each agent is missing, before
it starts and switches to **Runs**) beside a `…` menu for
*Add from tasks…*, *Import…* and *Delete dataset…*. **Runs** lists one line per
dataset version; its overlay has a results table with a row per configuration
(pass rate, attempts, mean time, when it was added, its note), best first, what
is going now with a *Cancel* for each agent, an attempts matrix of case ×
configuration whose verdict chips link to each attempt's task, a chart of pass
rate against mean time, and, folded away, the attempts that are not in the
results and why. It updates live on `bench_run_updated` and offers *Remove
worktrees…* for the agents that have finished. A point on the chart carries the
number its configuration has in the results table, and the key below it names
that number's agent and model; times are exact to the second. A run is always
shown whole, with the daemon's own numbers. **Configurations** is one line
each, the recorded and unrecorded fields and the declaring agents in its
overlay.

The rest of L5 and L6 are tabbed by question. **Goals**: objectives (map
with the progress over time, roadmap, orbit or table), strategy, findings.
**Budget**: limits (one row of spent, limit, remaining and month-end pace per
scope, what it counts, and the release of one that holds) and spend. **Policies**: the list, deadlines, coverage, templates,
enforcement and findings; a policy and its controls open over it. **Scenarios**: board, compare, drivers, policy what-if,
signposts and findings. **Quality** leads with the heatmap. **Knowledge**:
graph, pages, tags, documents, gaps and findings. **Suggestions** tabs open,
tasked and closed; a suggestion with a task offers *Open task*. **Metrics**
shows each value and its direction, and a metric's overlay says who reads it,
each reader a link.

## Architecture: six levels, commands down, facts up

Factory is six levels: L1 Infrastructure, L2 Environment, L3 Agent, L4 Process,
L5 Improvement and L6 Direction, over a pure kernel (L0). Two rules decide every
edge between them, recorded as ADR 0006 and enforced by tests rather than review.

1. **Commands go only to the level directly below.** A level holds a
   `Commands<Self, Port>` for the adjacent level and nothing else. A port carries
   commands and returns acknowledgements and ids, never facts. Five edges exist
   (L6 to L5, L5 to L4, L4 to L3, L3 to L2, L2 to L1).
2. **Every read of something a level below knows is a fact read.** A level asks
   `Facts<Reader>::get::<F>()`; the level that produces `F` implements its
   provider; the kernel's sealed `Producer: Below<Reader>` relation allows
   strictly upward reads only, including from the adjacent level. Facts are read
   live (ADR 0004): there is no status table and no fact log.

Where the code lives:

- **Level crates** (`factory-infrastructure`, `-environment`, `-agents`,
  `-process`, `-assurance`, `-direction`) each declare
  `package.metadata.factory.level` and may depend only on L0 and the crate
  directly below. `factory-composition` and `factory-interfaces` sit outside the
  stack and no level may depend on them.
- **Level services** in the daemon (`L1Service` ... `L6Service`, entered through
  `engine.lN_service()`) hold only their own state and a level-bound `Wiring`,
  which offers the command port below, fact reads as that level, and the
  capabilities the level was handed. `Engine` still owns the state groups and
  is the entry point pages use, but level code reaches another level only
  through the port or fact read above; `Engine::handle(Envelope)` routes each
  request to its level's service, and `access.rs` is still the single
  authorization check.
- **Pages** compose several levels for a view (the occupancy chart, the
  environments report, the Important Dates page, Quality, the signposts and
  similar). A page is owned by the router side (`Owner::Wiring`), owns no state,
  and is not a level. Pages are the honest classification of code that must read
  across levels, and their reach is counted and may only shrink (see below).
- **Spawners and capabilities** are the few things a level is handed beyond its
  port. `L4Spawner`/`L5Spawner` hold the one capability-limited `Arc<Engine>` a
  spawned task needs; `SuppliedFromAbove` (the quality block at dispatch and
  functionary binding) and `SpawnAuthority` (may this caller spawn a workflow
  node, answered by `access.rs`) are how L4 asks the levels above. Each is
  counted by a ratchet.

What enforces it:

| Rule | Enforced by |
| --- | --- |
| A level crate depends only on L0 and the level below, including aliases, target tables and dev/build edges | `factory-core/tests/level_dependencies.rs` (`physical_level_crates_depend_only_on_kernel_and_the_directly_lower_level`, `aliases_target_tables_and_dev_build_edges_cannot_reach_outside_the_ladder`, `kernel_cannot_depend_on_any_level_or_the_compatibility_facade`); the kernel names no Factory dependency (`no_factory_dependency.rs`) |
| Exactly five adjacent command edges compile; a command port two levels down cannot be named | `factory-kernel/tests/command_direction.rs` |
| Fact reads are upward only; downward and same-level reads fail to compile; a level-bound `Wiring` reaches only producers below it | `factory-kernel/tests/fact_read_direction.rs` |
| Every fact has one producer, readers and a catalogue entry | `factory-kernel/tests/fact_catalogue.rs` (`catalogue_is_complete_unique_and_has_readers`, `a_new_fact_impl_cannot_be_left_out_of_the_catalogue`) |
| Daemon level code names no other level's state, calls no other level's service, reads no fact as another level, calls no provider directly, holds `Arc<Engine>` only through a spawner, and L4 asks above only through the two capabilities | `factory-daemon/src/level_ownership_tests.rs` (`cross_level_reach_only_shrinks`, `pulls_into_a_level_service_from_other_levels_only_shrink`, `a_level_never_reads_facts_as_another_level_and_only_shrinks`, `direct_provider_calls_in_level_code_only_shrink`, `l4_code_holds_an_arc_engine_only_through_the_spawner_and_the_rest_only_shrinks`, `what_l4_asks_of_the_levels_above_only_shrinks`, `l4_service_has_no_core_handle`) |
| L3 pushes no liveness into L4; L4 reads L3's observation log by cursor | `l3_pushes_no_liveness_into_l4_through_wiring` |
| Pages stay within their counted reach | `pages_only_shrink`; `people_reads_stay_with_the_router_and_only_shrink`; `every_daemon_source_file_has_an_owner` places every file |

The daemon is one crate, so its ratchets are textual (comments and test code are
not scanned) and each baseline may only shrink. Reach across levels, service
pulls, people reads, impersonated fact reads, direct provider calls and the
liveness bridge are all at zero. What remains counted is deliberate: the pages
(`PAGE_BASELINE`), the spawners' `Arc<Engine>`, and the two L4 capabilities.

## What this prototype does not do yet

- **Runtime, interface and knowledge plugins.** The manifest accepts
  `kind: runtime`, `kind: interface` and `kind: knowledge`, and the daemon says
  plainly that it will not load them. The traits are there; the proxies are
  not.
- **No schema migrations.** The database carries a version; one written by a
  different version is dropped and rebuilt. The daemon warns when it does this.
  Fine for a prototype, not for anything you would miss.
- **Liveness only exists from when Factory started writing it down.** herdr
  answers "what is this agent doing now" and keeps no history, so the daemon
  records every change it observes into an append-only table. Nothing before
  the first recording exists, and the chart says so rather than drawing a flat
  line back to the beginning of time. The runtime is polled, so a flip and a
  flip back between two ticks leaves no trace.
- **The roster's Terminal is instance 1's.** A standing agent with several
  instances lists each one with its own attach line, and `factory agent
  stop/output/input` take any instance's id, but the roster opens a terminal
  on, and stops, the declaration as a whole (#330).
- **A task you give always opens its own session**, even when it names a standing
  agent. An agent can make a task of what it does in its own conversation (see
  "Direct work"), but Factory cannot send a task into an existing session — so
  it keeps its context — which is a different feature, with its own questions
  about whose transcript is whose.
- **The socket is the security boundary.** It is `0600` in `.factory/`, and the
  callback token only stops one running agent from closing another's run by
  mistake. Whatever runs as the same user can use it, and is the owner there.
  The HTTP interface lets in the owner's login and agents with their token (see
  "The login"). That is worth a good password: whoever logs in can start a task
  **and has a full keyboard on every agent's terminal** — arrows, Ctrl-C, and
  whatever escape hatch the agent itself offers, which for most of them is a
  shell. That bypasses the scope and agent config entirely and runs as whoever
  runs the daemon.
- **A scope's task engine is configuration, not a control.** The Roster says
  which engine a scope's tasks live in; changing it means editing
  that scope's `.factory/config.yaml` and restarting. A selector that rewrote the
  configuration from a browser is a different decision, and it has not been
  made.
- **First-run agent prompts.** An agent that has never seen a directory may ask
  a human to trust it before it will read the task. Factory cannot answer that
  for you. For a harness whose runtime reports through a lifecycle hook (`pi`,
  today), this now surfaces as a hook-reported `Blocked` run rather than
  silence, and is governed by `blocked_timeout_seconds` instead of the run
  timeout. For every other harness it is still exactly what it always was: the
  task times out and tells you where to look.
- **One herdr workspace per scope, one tab per session, closed on completion.**
  Ending a run or stopping a standing agent closes only its own tab; the
  workspace stays for the rest of the scope. A task that never reaches a
  terminal state leaves its session open on purpose, so it can be looked at.

The L0 kernel now owns every live fact schema and its nested vocabulary
(#193 phase 2), including conformance evidence. Existing core paths re-export
these types. Providers, wildcard authorization, intake deduplication and
conformance evaluation remain outside L0. The kernel has no Factory crate
dependency. The first phase-3 batch adds typed pull ports: producer-owned
providers assemble policy evidence, and metrics read backup, conformance
and environment figures through the same channel. Line reads its capacity
configuration through a port. Queries preserve selective names and windows;
responses can contain only the selected fact or a collection of it. No
status table or fact log is introduced.

The next phase-3 batch removes the metric registry's direct process and
benchmark reads. L4 publishes production buckets and run/intake/occupancy/
goal-task measurements; L5 publishes the counts and evidence timestamps of the
benchmark configuration judged last. Metrics and Scenarios read these through typed
ports, preserving unknown values, existing window rules, scoped production
and series/current-value agreement. Production's old wire names re-export
the L0 schema unchanged. Shared subtree resolution now belongs to the common
scope model, not L6 Policy, so lower levels do not import a policy helper.
This does not finish the complete live service migration.

Standing-task inventory reads also use an L4-owned port. Its L0 metadata
contains the task id, title, persisted scope, labels and authoritative
open/closed flag, not the full task or its run history. Policy remediation
lookups, quality report links and scenario backlog/goal counts retain store
ordering, exact-scope versus selected-subtree semantics and live updates.
Quality names L5 on its adjacent upward inventory read. Remediation writes
and Quality's full-task command response go through the command ladder
described under Architecture.

The live read API now enforces `Producer: Below<Reader>` in L0 and in the
daemon's typed wiring. The sealed relation allows exactly the fifteen
strictly upward pairs among L1–L6, including adjacent reads. Downward and
same-level fact reads fail to compile; ordinary same-level calls stay inside
their service. Page/API composition uses `Facts<People>` outside the ladder,
which can read all six producers and cannot itself be a producing level.
An external-crate compiler test checks every pair against the actual `get`
method, including rejection of attempts to extend the relation. This is a
read-direction constraint, not authorization or completed service isolation.
The first physical owners are `factory-infrastructure` (L1: backup,
running environments, renewals) and `factory-environment` (L2: sandbox
plans, secrets, dependencies and their declarations). They contain the
actual validation and decision code, not forwarding modules. Shared
schedule, launch, time-span and error values live in L0, so backup and
sandbox planning do not import L4/L3 domain types. Existing core paths
re-export the same types; whole-instance configuration tests stay in core
outside the ladder. Cargo metadata guards every normal, dev, build and
target-specific edge by canonical package name, including renamed
dependencies: a level may name only L0 or its directly lower level.

L1's live backup, environment metrics/publication, renewal declaration,
daemon-settings and scope-capacity providers now live physically in
`factory-infrastructure`. They receive only own stores/cache and fresh plain
declarations; no Engine, full-instance facade or callback enters the owner.
Backup reports and facts share the same one history/destination gather, without
repository or Time Machine probes in the fact. Environment history feeds both
the page and metrics; upper-level recovery, mirror and promotion decorations
stay outside L1. Renewal files retain their live bounded parser, distinct
root/scope last-good keys and visible findings. Read-only native host probes
and the canonical interface configuration/bind derivation belong to L1 too.
L0 owns shared cron/timezone grid arithmetic, not task misfire decisions.
Every registered live fact provider has a physical level owner; the
service and command-port split that followed is described under Architecture.

L2's six remaining live providers now physically belong to
`factory-environment`: credential presence and expiry, dependency inventory,
exploited findings, release SBOMs and sandbox enforcement evidence. They receive
plain current identities/declarations, filesystem paths and their own expiry
store, not an Engine/facade or upper-level callback. Presence uses metadata
only; catalogue expiry never resolves a credential source. Dependency reports
and facts share the same immutable-attachment reader and exact-scope selection.
OpenShell execution/cleanup records and its evidence collector move together
into L2, with canonical daemon re-exports. Their command argv, ownership checks,
fail-closed behavior, evidence bounds/redaction and restart/cleanup contracts
stay the same. Attachment authorization and task journaling still sit outside
L2 and now go through the L3-to-L2 command port and L2's service, as
described under Architecture.

L2 also owns the session observer seam (#467): the `Observer` trait and the
provider that turns its answers into the facts `SessionUsageFact`,
`ObservedSessionsFact`, `AccountStandingsFact` and `SessionAccessFact`. It is
the one place that decides what a missing, failing or silent observer means,
and the one that reads a sandboxed session's own account. Between two looks it
remembers, in memory only, since when each session is in its state and what it
last said it used (`observed_sessions`, #468). Whose a session is it reads from
the session's labels, which L3 writes; it never asks L3. Agent observation is
therefore a page outside the ladder: `observation_page.rs` gathers L2's
sessions, L3's standing agents and L4's open runs, and
`factory-composition/src/observation.rs` puts them together.

L3's `factory-agents` owns standing-agent state, role resolution, harness
health and both agent adapter traits. The opaque session identifier and the
cumulative session-usage contract are L0 vocabulary. Core's existing runtime,
role, harness, agent and usage paths are canonical re-exports. Run usage
snapshots, differences and provider-window allocation remain process code;
they do not move into the session observer. L3 publishes each standing
agent's readings as `StandingAgentUsageFact`; L4 books them in a ledger of its
own (`standing_usage`). Roles are still resolved from
the live scope chain and checked by the one router authorization check.

L3's live AgentFact provider owns declaration deduplication, synthesized
foremen and sandbox/grant projection. The declaration models and foreman
configuration live in L3, with canonical configuration re-exports; the sandbox
declaration lives in L2. A single L3 role-chain implementation serves both
configuration/authorization and facts, using L0 path ancestry and nearest
whole-definition replacement. Constructors supply fresh plain declarations,
never a resolved roster, role cache, Engine callback or higher-level object.
Alias errors, ordering, foreman exclusions/harness defaults, unresolved versus
empty grants and invalid-programmatic-config fallback remain unchanged.

The agent prompt/reporting context and its guide now live in L3 too. Its
`TaskBinding.task` is an `AssignedTask` dispatch snapshot: id, title,
instructions, workflow identity/workspace ref and parent identity, not L4's
task lifecycle or scheduler API. The producer's other task fields stay
private and opaque to L3, forwarded only by serde to preserve the existing
out-of-process plugin JSON. Rust callers constructing a binding project a
core task with `AssignedTask::try_from(&task)` (or `(&task).try_into()?`);
this is a field-type API change, not a new plugin protocol. Shared workflow
references and knowledge hints are plain L0 command values, not live facts
or search/evaluation logic. Core is only the compatibility/conversion bridge;
L3 never depends on it. The trait methods, guide and reporting text are unchanged.

This is a partial service migration: live provider implementations have left
the daemon, but runtime service wiring and command routing remain there.
`factory-process` (L4) now owns the actual
task/run lifecycle model, workflow planning and state, intake/ready rules,
run usage deltas and provider-window allocation, occupancy schemas and the
complete TaskStore seam. Dispatch projection into L3 is owned by L4 too.
Core keeps identical canonical paths; existing workflow/compiler integration
tests stay outside the ladder, without an upper-level dev dependency.

L0 holds plain generic execution-plan data; L4 keeps gate verification. L5's
`factory-assurance` owns requirement validation and the sole compiler of
policy and quality sources into that plan; L4 imports no declaration or
compiler from above. The old core `resolve` path is only the adaptation
bridge from policy declarations to L5's plain command inputs, not a second
compiler. Waivers, tightened timeouts, deterministic order and enforced
findings keep their existing behavior. L5 also owns the actual check evaluator,
Quality loading/folding/judging, conformance evaluation, budget assessment and
metric vocabulary. L6 retains authored policy declarations, classifications,
budget catalogues and reporting-clock arithmetic. It projects resolved controls
to L5's `EvaluationSubject<Kind>`; L5 echoes that opaque classification without
interpreting it. Quality uses its own L5 subjects, never synthetic L6 controls.
Core paths remain canonical re-exports/adapters, preserving stored and wire JSON.
Shared identifiers and authored receipt values are L0 data, not new live facts.
Lazy evaluation gathering reads lower facts as L5, with ordinary same-level
calls for knowledge tags and benchmark gates. L5 also owns benchmark runs,
result aggregation/configuration hashing and argument redaction, datasets,
knowledge indexing/writes and the unchanged KnowledgeProvider seam. Its live
benchmark store owns its SQLite tables, holds one run per dataset revision and
folds older ones together when it opens. Core projects scope/foreman
declarations into L5's private-argument `ConfigurationInput`; no full config
hub or agent-lifecycle dependency enters L5. Stored and wire JSON is unchanged.
The benchmark progress backstop has an independent L5 timer: immediate first
tick, the same startup cadence, delayed missed ticks, one sweep at a time and
explicit shutdown. L4's process scheduler no longer sweeps benchmark runs.
The service and command-path split that followed is described under
Architecture.

`Task.bench_origin` is an L4 `OriginRef`, opaque to process. It has no
benchmark-field API; the benchmark owner alone decodes its legacy object
reference. Serde preserves existing stored/plugin JSON (and can carry future
string ids). Rust callers assigning a `BenchOrigin` convert with `.into()`;
this field-type change does not change the plugin protocol. Opacity is an
ownership API, not a security boundary. L5 owns origin decoding and its timer;
base and reset placement ride on the origin, and L4 reads them generically
through `OriginRef::placement()` without naming a benchmark field.
Only the small shared slug/identifier validator moves from dataset to L0;
no task, run, intake, workflow, plan compilation or usage accounting enters
the kernel.

L6's `factory-direction` now owns authored policy templates and scope
policies, their subtree aggregate (#390), classification/rollups, goals scoring, scenario overlays/forecasts, budget
intent and reporting-clock arithmetic. It depends only on L0 and L5, with no
Core/facade, skipped-level or plugin dev dependency. Declaration projection
into L5 plan sources belongs to L6, and the sole plan compiler stays in L5.
Policy report/export data is owned in L6 rather than importing the wire
protocol; existing `protocol` and Core paths re-export canonical types with
unchanged JSON. The live GoalsStore/check-in schema and its full tests move
with the goal owner. Policy receipt storage is owned by L6 too:
`factory-direction::policy_store::PolicyStore` initializes only the existing
`policy_attestations` table. L4's `RunEvidenceStore` separately owns
`run_attestations` and `artifact_provenance`. The daemon opens both on the same
instance database and routes verification, artifact capture and the process
fact provider to L4; policy/reporting-clock reads keep the L6 receipt store.
The old daemon policy path canonically re-exports L6, without a mixed-store
wrapper. SQLite tables/indexes, serialized evidence, duplicate/withdrawal
rules, malformed-row handling, batch/tie ordering and restart persistence
remain unchanged; opening existing databases neither rewrites nor moves rows.
No status table, new fact log, schema-version migration or extra database is
introduced. Physical ownership of the stores and the services over them are described
under Architecture.

The remaining explicit SQLite store modules now live with their domains too:
L1 owns backup events, deployment/health history and infrastructure expiry
observations; L2 owns credential expiry observations; L4 owns workflow
definitions/runs, recovery action journalling and deployment mirror receipts;
L6 owns renewal push attempt receipts. Offline operator recovery receipt I/O
also belongs to L4, with the old Core API canonically re-exported. Daemon store
paths name the physical owners, not implementations or forwarding services.
All keep their existing tables, indexes, JSON, upgrade rules and history on
the same instance database. Expiry stores are concrete owner types, not a
shared generic selector that can choose another level's table. Failed and
incomplete probes retain last-known evidence without freshening its observed
date; cache retirement and health sample pruning remain unchanged. A push
claim interrupted before delivery stays an unknown attempt across restart.
No scanner, task status, fact log or new adapter seam is introduced. Moving
these stores does not isolate the live gatherers, probes, timers or router.

The wire protocol, observer event stream and unchanged generic Interface
seam now live in `factory-interfaces`, outside the six-level ladder.
`factory-composition` owns whole-instance configuration/scope loading and
dashboard/site/Line page projections needed by those responses. These are
real implementations, not forwarding shells, and import canonical domain
owners directly; neither imports Core, the daemon or plugins. The metadata
guard forbids every level from depending on either outside owner, including
renamed normal/dev/build/target edges. They cannot be a facade escape hatch.
Existing Core paths still name the same types, with all wire JSON and plugin
adapter methods intact. The observer stream remains lossy, with no subscribers
normal and whole-run tokens/digests redacted before publication; it is not a
fact log. Concrete HTTP/socket mounts, the actual router and its single
`Engine::handle(Envelope)`/`access.rs` authorization entry remain in the daemon.
Page projections that compose several levels are pages, counted by the
page ratchet under Architecture.

The live benchmark resolution, gate and knowledge-tag providers now live in
L5's `factory-assurance`, holding only its benchmark store and instance root.
The infrastructure expiry store itself provides its L1 fact, and L4's
workflow store provides deployment mirror receipts. L4's provenance provider
uses only the task-store seam and run-evidence store: only authoritative Done
runs expose rows matching that run, task, finish time and captured artifact.
Both upward fact reads and ordinary same-level reads use these actual owners,
not an Engine-backed forwarding provider. The daemon only constructs them;
query windows, 200-run/receipt bounds, settlement rules, live file reads,
unknown values and existing error identities are unchanged.

L4 also owns the live task inventory, scheduled dates, named task/workflow
history, environment-recovery evidence, offline receipt import/journal,
confirmed security reports and release-build selection. The router passes
only the task/workflow/evidence stores, instance root and current plain scope
identities; no Engine, configuration facade or callback enters those providers.
L0's shared scope tree now supplies the same configured-name/path/leaf lookup
and path-component ancestry used by configuration and its consumers. Ambiguous
legacy aliases still fail, removed identities still group under their old name,
and exact selection never silently becomes a subtree. Stored-scope membership,
20-run history bounds, receipt conflicts and clean Done-release filters remain
unchanged. The recovery timer remains outside the stack and
constructs a fresh provider on every tick.

The live spend, frozen run conformance, production and process-metric providers
now also belong to L4. They receive only its task, workflow and evidence stores
and a fresh plain scope tree. The production endpoint preserves exact scope
selection; metrics preserve subtree selection and their existing windows,
freshness and unknown-value reasons. Process owns the run-history arithmetic
that the outside-stack Operations page re-exports. Hour metrics read only
authoritative run/blocked-journal history, using the same interval geometry as
the occupancy chart, without coupling measurement availability to its planned
work or inferred-liveness decorations. The chart's full view remains outside
this provider. Original production fixtures moved with the implementation;
there is no second metric evaluator or new status table.

Remediation now follows the actual L6 → L5 → L4 command chain. L6 owns
policy refusals, promotion ordering and duplicate selection; L5 owns Quality
refusals/deduplication and turns remediation intent into a task submission.
L4 owns the complete creation validation, store write, creation journal and
outward notifications; L3 owns agent selection and runtime validation behind
its adjacent selection port. No owner calls back into Engine to create a task.
The sealed `Commands<Caller, Port>` boundary permits exactly the five adjacent
edges, tested by compiling all level pairs. Ports return acknowledgements/ids,
not task state. Duplicate checks are live `Facts<L5/L6>` inventory reads; the
outside router alone reconstructs legacy task responses through L4's opaque
live `TaskSnapshotFact`. Authorization remains at the one existing entry.
Every command between levels goes through such an adjacent port.

L5's live check-evidence service now owns lazy lower-fact reads and Quality
judgement. Policy reports, control details and Scenarios share that one
gatherer; Quality calls it directly rather than re-entering Policy. Every
lower read uses the kernel's `Facts<L5>` boundary; knowledge and benchmark
gates remain ordinary calls to L5's own provider. L6 sends only authored
budget caps and errors, never spend or a precomputed verdict. Exact-scope
history, path-based receipt ancestry, twice-window stale lookbacks, shared
subtree reads and unknown/missing evidence are preserved. The outside wiring
constructs real physical providers, with no Engine callback entering L5.
L5 also owns the actual live metric service: registry resolution, lazy
production/process/spend/conformance/backup/environment fact reads, same-level
benchmark reads, series arithmetic and Quality/compliance figures. Quality
profile loading, fingerprints and recursion-safe metric dependencies live
there too. L6 projects raw applicable controls, receipts and budget limits;
L5 evaluates them, never asking for a Policy page or accepting an upper-level
rollup. The outside request retains historical Policy page failure preflights
without passing their decorations into L5.

Signposts are an actual L5-produced L0 fact. The provider receives raw
authored thresholds, policy subjects, receipts and caps, then uses L5's live
metric service and canonical evaluator itself. It holds no Engine callback
and accepts no precomputed metric values or upper-level verdicts. Its own
short in-memory cache preserves successful snapshots only, invalidates on
scenario-file metadata changes and never persists a status table. Dashboard
and Inbox read the people-side fact directly; Operations never gathers it.
Authored scenario intent remains in L6, which re-exports the canonical L5
threshold/evaluator types for unchanged scenario projections.

L6's live Budget service owns catalogue rereads, path-based scope selection,
UTC-month windows and independent-cap assessment. Outside wiring supplies
only fresh plain scope identities and the physical L4 spend provider; L6
reads it through `Facts<L6>`, never an Engine callback or precomputed spend.
The plain `SpendQuery` is shared L0 data with canonical legacy re-exports.
At the exact month boundary, an empty window remains known empty without a
provider read. This completes Budget's request path, not the six-service split.
What L4 does about a budget that holds (#471) is L4's own `BudgetHoldsFact`,
asked only about budgets that say `hold`; L6 never decides whether a run starts.

L6's live Goals service now owns catalogue reads, cycle selection, scope
filtering, scoring, label context and manual check-in validation/history. It
reads the plain L0 `MetricValuesFact` through `Facts<L6>`; the physical L5
provider computes it using the same live metric service and raw authored
inputs, never an Engine callback or supplied metric values. Metric identity
and value schemas are canonical L0 data, with unchanged legacy re-exports;
registry resolution and arithmetic remain L5. The Goals response structs
are canonical L6 data, re-exported by the existing wire paths.
Request-only Policy compatibility checks remain outside both services. A
request-local L5 read-phase diagnostic preserves their error priority; it is
never evidence, a cached metric/status, or something a level reader uses.
Goal label execution goes through the same ladder.

L6's live policy-intent service now owns template and scope-policy reads
(#390), current policy receipts and raw budget inputs for metrics, Goals,
Signposts, Policy, Quality and Scenarios. Its knowledge-tag read uses the
actual L5 capability through `Facts<L6>`. Policy configuration canonically
re-exports L6's declaration type, now only an opaque legacy block reported
as a finding; the service receives fresh raw scope identities, never
resolved policies or a Policy report. It rereads limits only when a check or Quality plan needs them,
preserving invalid authored intent as error data for the L5 evaluator. No
spend or compliance judgement is computed in this input service.

Policy report/detail reads now belong to a physical L6 service. It owns
applicability, receipt history, authored classifications, rollups, findings
and remediation links, reading the actual L5 `CheckEvaluationFact` and L4
inventory through `Facts<L6>`. The L5 producer gathers lower evidence live
with its existing service, then calls the sole unchanged check evaluator.
The fact contains only plain L0 observations, statuses, references and
findings, never L6 classifications or a Policy report. Status precedence
and result construction stay private to L5; legacy status/result types are
canonical L0 re-exports with unchanged JSON. Shared lower failures precede
deferred raw-budget errors, and report/detail clock timing stays distinct.
The same L6 service now owns reporting-clock subtree selection, live typed
L2 exploited-finding and L4 confirmed-report reads, receipt history and the
canonical deadline fold. It owns attestation/withdrawal validation and writes
to its existing append-only store too, preserving error priority, exact item
scope, corrective anchors and submission deduplication. The router supplies
only raw caller/request inputs and physical providers; it retains its one
authorization check and existing receipt-change events. Workflow preview
decorations now use the live L5 preview fact described below. These paths
run through the L6 service.

The live Scenarios service now belongs to L6 too: authored real/draft
catalogues, overlays, goal changes, backlog, forecasts and promotion deltas
are selected and folded there. It reads live metrics, process inventory,
production and L5 check observations through `Facts<L6>`, not supplied
results or an Engine callback. Report and what-if phases let outside wiring
preserve request-only metric error priority without handing metrics back in.
Promotion uses L5's plain `CheckComparisonFact`: both declaration sets are
evaluated against one overlay-selected evidence gather, preserving the
original lazy reads. L6 submits the selected work through its same-level
remediation service and the L6→L5→L4 command chain; only ids return, with
legacy task payload hydration outside. Scenarios response data is canonical
L6 vocabulary with unchanged wire re-exports. Its remediation
commands go down the ladder.

Execution plans and workflow previews now have physical live owners too.
L6 loads its own applicable authored policy requirements; the L5 plan provider
loads current Quality profiles and invokes the sole unchanged compiler. L0
holds only generic plan data. L4 supplies strongly typed authored workflow
blueprints, normalizing legacy rows without exposing task/run lifecycle.
The L5 preview service reads those facts, validates and expands part previews
with the canonical process algorithms, compiles live plans, injects generic
steps, and binds functionaries from L3's declaration-order roster fact. The
same binding is used when dispatch freezes a run; preview results never replace
fresh dispatch-time compilation. No Engine callback or upper report enters L5.
L6 Policy owns workflow selection and failure folds through `WorkflowTargetsFact`
and `WorkflowPreviewFact`; neither port returns a lower-level report. Store-wide
failures remain fatal and individual lint refusals remain findings. The router
only prepares raw authored inputs and hydrates the unchanged people-side lint
response. Timers that outlive a request are daemon-resident workers over a level service.

The company decision is recorded in
[ADR 0006](https://github.com/not-ingo/business-factory/blob/main/.specs/adr/0006-command-ladder-and-fact-ports.md),
with ADR 0004 amended to name the evidence channel. Every registered fact
provider has a physical producing-level owner, and the six level services and
the command ladder between them are in place (#193); see Architecture.

## Layout

    crates/factory-kernel    L0: pure shared vocabulary and every live fact schema (Level/Fact, nested statuses, grants and evidence); no other factory-* dependency
    crates/factory-infrastructure L1: backup, running environments, renewal behaviour and their SQLite stores
    crates/factory-environment    L2: sandbox planning, secrets, dependencies, credential expiry store and the session observer seam (#467)
    crates/factory-agents         L3: standing agents, roles, harness health, agent/runtime seams, dispatch context, scope memory and skills
    crates/factory-process        L4: tasks, runs, workflows, intake/ready, generic gates, usage of runs and standing agents, occupancy, TaskStore, run evidence/provenance store and the scope page store (#343)
    crates/factory-assurance      L5: plan/check/Quality, metrics, benchmarks/datasets, benchmark store/timer and knowledge/provider seam
    crates/factory-direction      L6: authored policy, goals/scenarios/budgets, reporting clock, policy export/report data, GoalsStore and policy receipt store
    crates/factory-composition    outside stack: instance config/scope loading and dashboard/site/Line page projections
    crates/factory-interfaces     outside stack: wire protocol, observer event stream and Interface seam
    crates/factory-core      compatibility re-export paths
    crates/factory-plugins   built-in adapters, the plugin host, the registry
    crates/factory-daemon    the six level services, the pages that compose them, the router, scheduler, interfaces, the binary
    crates/factory-daemon/src/session_watch.rs    L2: the one loop that looks at this host's sessions (#468), and who is asked what they used
    crates/factory-daemon/src/workplaces.rs  L4: where each instance works (#493), for the site plan; the rules are pure in factory-process/src/workplaces.rs
    crates/factory-daemon/src/observation_page.rs the page that says whose each session is; putting it together is factory-composition/src/observation.rs
    crates/factory-cli       the `factory` binary
    ui/                      the web UI, compiled into the daemon
    ui/index.html              the page skeleton and the two view containers
    ui/app.css                 every style
    ui/js/core.js              DOM helpers, client state, the HTTP call, the socket
    ui/js/app.js               the wiring: which page shows, what an event means
    ui/js/{tasks,task-form,agents,occupancy,terminal,modal}.js   one per view
    ui/js/{detail,ui,ui-model}.js                                the three shared parts: overlays, page tabs, links, paged lists (#415)
    ui/js/{dashboard,activity}.js                                the dashboard and the live tail
    ui/js/site.js                                                the site plan page (#413): gathers the facts, owns what surrounds the drawing
    ui/js/{site-model,site-work}.js                              its pure halves: areas, streets, layout, labels; rooms, people, vans, words
    ui/js/{site-scene,site-kinds,site-inside}.js                 the three.js drawing: camera and input, the twelve buildings, floors and vans
    ui/js/site-panel.js                                          the strip of problems and the side panel, as markup
    ui/js/{pages,pages-model}.js                                 the Pages view and page tiles' sandboxed frame, data hand-over and shaping (#343)
    ui/js/theme-boot.js                                          the theme, applied before the first paint; a file so the UI's CSP needs no inline script
    ui/js/{sandboxes,secrets,dependencies}.js                    three of L2's tabs
    ui/js/{observation,observation-model}.js                     L2's Agent observation tab: Live and Unassigned (#468), and the pure half
    ui/js/secrets-model.js                                       the Secrets tab's declared catalogue (#244), pure
    ui/js/dependencies-model.js                                  Dependencies' pure shaping logic
    ui/js/skills-model.js                                        the Inbox's proposed skill changes (#339), pure
    ui/js/{notifications,notifications-model}.js                 the Notifications page (#463): messages, what goes next, the settings form, standing rules; and its pure half
    ui/js/{benchmarks,knowledge}.js                              L5's two tabs
    ui/js/knowledge-graph.js                                     the knowledge graph's pure layout, filter and tail logic
    ui/js/{backup,backup-model}.js                               the L1 Backup tab and its pure shaping logic
    ui/js/{budget,budget-model}.js                               the L6 Budget tab and its pure shaping logic (#164)
    ui/js/{environments,environments-model}.js                   the Operations tab (#185, in Process since #431) and its pure shaping logic
    ui/js/{web-analysis,web-analysis-model}.js                   its Web analysis tab (#431): visits to the public sites, and the pure half
    ui/js/{funnel,funnel-model}.js                               its Funnel tab: where visitors stop on the way to a goal, and the pure half
    ui/js/{doctor,doctor-model}.js                               the L1 Doctor dependency view and its pure shaping logic
    ui/vendor/three.min.js     vendored so the site plan draws offline
    examples/plugins         a worked example of an out-of-process adapter
    examples/pages           the reference scope page (#343): calendar/roadmap, map and table over invented data
    examples/openshell       `sandbox: openshell` (#218): the image recipe, provider profiles, the awesome-herdr block

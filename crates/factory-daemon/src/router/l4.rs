//! Requests served by L4 Process. The arms are moved verbatim from the single
//! `dispatch_request` match; `Request::level` decides which file a request lands in.
use crate::access::Caller;
use crate::budget_hold::Releasing;
use crate::engine::*;
use crate::operations::Answer;
use factory_core::protocol::ShowMessages;
use super::misrouted;

impl Engine {
    pub(super) async fn route_l4(
        self: &Arc<Self>,
        caller: &crate::access::Caller,
        req: Request,
    ) -> Result<Payload> {
        match req {
            Request::Occupancy { minutes, from, to } => Ok(Payload::Occupancy {
                occupancy: self.occupancy(minutes, from, to).await?,
            }),
            Request::Production { minutes, bin, scope } => Ok(Payload::Production {
                production: self.production(minutes, bin, scope).await?,
            }),
            Request::SiteFootprint => Ok(Payload::SiteFootprint {
                footprint: self.site_footprint().await?,
            }),
            // No event of its own: every fact it reads changes through
            // `TaskUpdated`, `RunUpdated`, `TaskEntry` or `AgentUpdated`
            // already, and a viewer re-reads on those.
            Request::Operations { scope, window, detail } => {
                let mut report = self.operations_report(scope.as_deref(), window, detail).await?;
                report.direct = self.l4_service().direct_figures(scope.as_deref(), window.days(), report.generated_at).await?;
                Ok(Payload::Operations { report: Box::new(report) })
            }
            Request::RunScreen { id } => {
                let run = self.l4_service().require_run(&id).await?;
                match self.run_screen(&run).await? {
                    Some(screen) => Ok(Payload::Screen { screen }),
                    None => Err(FactoryError::BadRequest(
                        "this run has no session to show".into(),
                    )),
                }
            }
            Request::RunInput { id, text, keys } => {
                self.run_input(&id, text.as_deref(), &keys).await?;
                Ok(Payload::Ok)
            }
            Request::RunAnswer { id, text, reason } => {
                let asked = crate::operations::Asked::new(caller, Some(reason));
                self.l4_service().answer_run(&id, &text, &asked).await?;
                Ok(Payload::Ok)
            }
            Request::TaskAnswer { id, text, picked, asked, reason, always } => {
                let by = crate::operations::Asked::new(caller, reason);
                // What would refuse the rule refuses the answer with it: half
                // of what was asked for is not what was asked for.
                let rule = match always {
                    true => Some(self.l4_service().rule_of_task(&id, &text, &picked, Utc::now()).await?),
                    false => None,
                };
                let answer = Answer { text: &text, picked: &picked, asked: asked.as_deref() };
                let said = self.answer_task(id, answer, &by).await?;
                Ok(Payload::Text { text: self.with_rule(said, rule, &by.by).await })
            }
            // A reply on the owner's channel, or a press of one of a
            // question's buttons (`escalation.rs`): the same answer, once
            // the message is known to carry a question still waiting.
            Request::EscalationReply { channel, message, text } => {
                let sent = self.l4_service().escalated_question(&channel, Some(message), None).await?;
                let (text, picked) = sent.read(&text)?;
                self.answer_escalated(sent, &text, &picked, caller, format!("replied on {channel}")).await
            }
            // The orchestrator's decision (`escalation.rs`): an answer is
            // carried out as the orchestrator's `task.answer`.
            Request::DecisionResolve { id, decision } => {
                let reason = match &decision {
                    factory_core::protocol::Decision::Answer { reason, .. } => Some(format!("the orchestrator decided: {reason}")),
                    factory_core::protocol::Decision::Escalate { .. } | factory_core::protocol::Decision::Settle { .. } => None,
                };
                let text = match self.l4_service().resolve_decision(&id, decision).await? {
                    crate::escalation::Decided::Answer { task, text, picked, asked } => {
                        let by = crate::operations::Asked::new(caller, reason);
                        self.answer_task(task, Answer { text: &text, picked: &picked, asked: Some(&asked) }, &by).await?
                    }
                    crate::escalation::Decided::Escalated => "escalated to the owner".to_string(),
                    crate::escalation::Decided::Settled => "settled; the owner is not told of it".to_string(),
                    crate::escalation::Decided::Stale => {
                        "it was answered, or went to the owner, in the meantime; your decision was recorded and dropped".to_string()
                    }
                };
                Ok(Payload::Text { text })
            }
            Request::EscalationChoose { channel, run, option, message } => {
                let sent = self.l4_service().escalated_question(&channel, message, Some(&run)).await?;
                self.answer_escalated(sent, "", &[option], caller, format!("chose on {channel}")).await
            }
            Request::EscalationPick { channel, run, message, picked, send } => {
                if !send && self.l4_service().tick_item(&channel, &run, message, &picked).await? {
                    return Ok(Payload::Ok);
                }
                let sent = self.l4_service().escalated_question(&channel, Some(message), Some(&run)).await?;
                if send {
                    return self.answer_escalated(sent, "", &picked, caller, format!("chose on {channel}")).await;
                }
                self.l4_service().redraw_ticks(&channel, &sent.run, sent.waiting.choice.as_ref(), message, &picked, sent.language).await?;
                Ok(Payload::Ok)
            }

            Request::Notify { channel, text, files, reply_to, buttons } => Ok(Payload::Notified {
                notified: Box::pin(self.l4_service().notify(caller, &channel, text, files, reply_to, buttons)).await?,
            }),
            Request::NotifyOwner { text, class, key } => Ok(Payload::Notified {
                notified: self.l4_service().notify_owner(caller, text, class, key, Utc::now()).await?,
            }),
            Request::Notifications => Ok(Payload::Notifications { notifications: self.l4_service().notifications(Utc::now()).await? }),
            Request::NotificationsSet { notifications, replaces } => {
                self.write_notifications(notifications, replaces.as_deref())?;
                self.l4_service().notifications_changed(&caller.describe(), Utc::now()).await?;
                Ok(Payload::Notifications { notifications: self.l4_service().notifications(Utc::now()).await? })
            }
            Request::NotificationsPreview => Ok(Payload::NotificationsPreview {
                preview: self.notifications_preview(Utc::now()).await?,
            }),
            Request::NotificationsTest { class, channel } => Ok(Payload::NotificationsTest {
                test: self.l4_service().notifications_test(class, channel).await?,
            }),
            Request::NotificationsTested { delivery } => Ok(Payload::NotificationsTested {
                delivery: self.l4_service().notifications_tested(&delivery, Utc::now()).await?,
            }),
            Request::OwnerMessages { open_only, limit, show, class } => {
                let Some(show) = show.or(class.map(|_| ShowMessages::All)) else {
                    return Ok(Payload::OwnerMessages { messages: self.l4_service().owner_messages(open_only, limit).await?, total: None });
                };
                let (messages, total) = self.l4_service().owner_messages_page(show, class, limit).await?;
                Ok(Payload::OwnerMessages { messages, total: Some(total) })
            }
            Request::OwnerMessage { id } => {
                let (message, sends) = self.l4_service().owner_message(&id).await?;
                Ok(Payload::OwnerMessage { message: Box::new(message), sends })
            }
            Request::OwnerMessageAnswer { id, text, picked, always } => {
                let by = crate::operations::Asked::new(caller, None);
                let rule = match always {
                    true => Some(self.l4_service().rule_of_message(&id, &text, &picked, Utc::now()).await?),
                    false => None,
                };
                let said = self.answer_item(&id, &text, &picked, &by).await?;
                Ok(Payload::Text { text: self.with_rule(said, rule, &by.by).await })
            }
            Request::Rules => Ok(Payload::Rules { rules: self.l4_service().standing_rules()? }),
            Request::RuleWithdraw { id } => Ok(Payload::Rules { rules: self.l4_service().withdraw_rule(&id, &caller.describe()).await? }),
            Request::BudgetRelease { scope, task, reason } => {
                let what = match (scope, task) {
                    (Some(scope), None) => Releasing::Budget(scope),
                    (None, Some(task)) => Releasing::Task(task),
                    _ => return Err(FactoryError::BadRequest("release one task or the budget of one scope".into())),
                };
                Ok(Payload::BudgetReleased { release: self.l4_service().release_budget(what, reason, &caller.describe()).await? })
            }
            // `#463`: what the owner wrote where a bridge reads along.
            Request::ChannelReply { channel, text, in_reply_to, channel_id, at, after } => Ok(Payload::ChannelReplied {
                outcome: {
                    let written = crate::owner_reply::Written {
                        text: &text,
                        in_reply_to: in_reply_to.as_deref(),
                        at: at.unwrap_or_else(chrono::Utc::now),
                        after: after.as_deref(),
                    };
                    Box::pin(self.channel_reply(&channel, &channel_id, written)).await?
                },
            }),
            Request::ChannelRecord { channel, record } => {
                self.l4_service().record_inbound(&channel, record).await?;
                Ok(Payload::Ok)
            }
            // The one handler `factory agent rename`, `POST /api/agents/rename`
            // and the roster's Rename reach (`#351`). L4's, not L3's: the runs on
            // the agent and the tasks waiting for it decide whether it is safe and
            // move with it; L4 asks L3 for the declaration and the sessions. The
            // instances that were up start again in the background, as a scale's do.
            Request::AgentRename { scope, from, to } => {
                let by = caller.describe();
                let source = match caller {
                    crate::access::Caller::Owner => "owner",
                    crate::access::Caller::Agent { .. } => "agent",
                };
                let (rename, to_start) = self.l4_service().rename_agent(&scope, &from, &to, &by, source).await?;
                if rename.changed {
                    tracing::info!(scope = %rename.scope, from = %rename.from, to = %rename.to, by = %by, "renamed: {}", rename.summary());
                    self.shared.bus.publish(Event::AgentRenamed {
                        scope: rename.scope.clone(),
                        from: rename.from.clone(),
                        to: rename.to.clone(),
                    });
                }
                if !to_start.is_empty() {
                    let engine = self.clone();
                    let (scope, name) = (rename.scope.clone(), rename.to.clone());
                    tokio::spawn(async move {
                        for instance in to_start {
                            let l3 = engine.l4_service().wiring.l3();
                            let started = factory_agents::dispatch::Roster::start_instance(l3.port(), &scope, &name, instance).await;
                            if let Err(error) = started {
                                tracing::warn!(scope, name, instance, "could not start a renamed instance: {error}");
                            }
                        }
                    });
                }
                Ok(Payload::Renamed { rename })
            }
            Request::TaskCreate(new) => {
                let by_agent = matches!(caller, crate::access::Caller::Agent { .. });
                let task = self.l4_service().create_asked(new, by_agent).await?;
                // Which scope wanted the work (`#413`): the site plan's answer
                // for a run nobody asked for by name. A person's task records
                // nothing.
                if matches!(caller, crate::access::Caller::Agent { .. }) {
                    let asked = crate::operations::Asked::new(caller, None);
                    let words = format!("created {}", asked.words());
                    self.l4_service()
                        .entry(&task.id, asked.entry(crate::worksite::CREATED_BY_KIND, words, serde_json::json!({})))
                        .await;
                }
                Ok(Payload::Task { task })
            }
            Request::TaskGet { id } => Ok(Payload::Task {
                task: self.l4_service().require(&id).await?,
            }),
            Request::Work(ask) => Ok(Payload::Work { work: self.l4_service().work(ask).await? }),
            Request::EstimatePropose { task, scope, agent, category } => {
                let proposal = match task {
                    Some(id) => self.l4_service().propose_for(&self.l4_service().require(&id).await?).await?,
                    None => {
                        let new = factory_core::task::NewTask { scope, agent, category, ..Default::default() };
                        self.l4_service().propose_estimate(&new).await?
                    }
                };
                Ok(Payload::EstimateProposal { proposal })
            }
            Request::TaskList(filter) => Ok(Payload::Tasks {
                tasks: self.l4.store.list(&filter).await?,
            }),
            Request::TaskUpdate { id, mut patch, reason } => {
                let asked = crate::operations::Asked::new(caller, reason);
                let delivery = self.l4_service().delivery_change(&id, &mut patch).await?;
                let by_agent = matches!(caller, crate::access::Caller::Agent { .. });
                self.l4_service().direct_change(&id, &mut patch).await?;
                self.l4_service().estimate_change(&id, &mut patch, by_agent).await?;
                let schedule = self.l4_service().schedule_change(&id, &patch).await?;
                let task = self.update(&id, patch, Some(&asked)).await?;
                if let Some(change) = schedule {
                    self.l4_service().record_schedule_change(&task, change, &asked).await;
                }
                if let Some(change) = delivery {
                    self.l4_service().record_delivery_change(&task, change, &asked).await?;
                }
                Ok(Payload::Task { task })
            }
            Request::TaskSkipNext { id, reason, slot } => {
                let asked = crate::operations::Asked::new(caller, reason);
                Ok(Payload::Task {
                    task: self.l4_service().skip_next(&id, slot, &asked).await?,
                })
            }
            Request::TaskDelete { id } => {
                // A confirmed security report is CRA evidence (`#170`):
                // checked before anything else touches the run or the row,
                // whatever the task's current status or stage.
                if let Some(task) = self.l4.store.get(&id).await? {
                    if let Some(reason) = factory_core::intake::confirmed_security_delete_guard(&task) {
                        return Err(FactoryError::BadRequest(reason));
                    }
                }
                // A standing agent's own work (`#476`) has neither a session
                // to close nor a slot to free: its conversation goes on.
                if let Some(run) = self.l4.store.active_run(&id).await?.filter(|run| !run.is_direct()) {
                    self.l4_service().close_session(&run).await;
                    // Deleting the task ends the run without ever reaching
                    // `finish_run` (there is no row left to mirror), so the
                    // slot it held is freed here instead (`#179`).
                    if let Ok(Some(task)) = self.l4.store.get(&id).await {
                        self.l4_service().enqueue_capacity_release(&task.scope, &run.agent);
                    }
                }
                // `#274`: released with the task, not by a periodic sweep.
                self.l4_service().remove_preserved_session(&id);
                let deleted = self.l4.store.delete(&id).await?;
                if deleted {
                    self.shared.bus.publish(Event::TaskDeleted { id });
                }
                Ok(Payload::Deleted { deleted })
            }
            Request::TaskRun { id, reason, continue_run, override_wait } => {
                let task = self.l4_service().require(&id).await?;
                crate::direct::refuse_direct(&task, "started by Factory")?;
                // The gate (`#119`): an item still in intake has not been
                // released, and nothing but a decision releases it.
                if task.status == TaskStatus::Intake {
                    return Err(FactoryError::BadRequest(
                        "this task is still in intake: triage it and release it (factory intake decide) before it can run".into(),
                    ));
                }
                let blockers = self.l4_service().dependency_blockers(&task).await?;
                if (task.after.is_some() || !blockers.is_empty()) && !override_wait {
                    let waiting = if task.after.is_some() {
                        self.l4_service().waiting_description(&task).await?
                    } else {
                        blockers.join(", ")
                    };
                    return Err(FactoryError::BadRequest(format!(
                        "this task is waiting for: {}{}",
                        waiting,
                        if task.after.is_some() { "; use --override-wait --reason to run early" } else { "" }
                    )));
                }
                // A task is a standing intent; a run is one attempt at it. Two
                // attempts at once would race for the same working directory.
                if let Some(run) = self.l4.store.active_run(&id).await? {
                    return Err(FactoryError::BadRequest(format!(
                        "attempt {} of this task is still {}; cancel it before starting another",
                        run.attempt,
                        run.status.as_str()
                    )));
                }
                // Already waiting for a slot (`#179`): a second request would
                // only spawn a second hold attempt on the same wait, and the
                // journal would say so twice for no reason.
                if let Some(wait) = &task.slot_wait {
                    if let Some(hold) = &wait.account {
                        return self.start_held(caller, &task, hold, (override_wait, continue_run), reason).await;
                    }
                    if let Some(budget) = &wait.budget {
                        return Err(FactoryError::BadRequest(format!(
                            "this task is held by the budget of {} since {}; new runs start again at {}. To run it in \
                             spite of that, a person releases it: factory budget release --task {id}",
                            budget.scope,
                            wait.since.to_rfc3339(),
                            budget.until.to_rfc3339(),
                        )));
                    }
                    let next = match &wait.stuck {
                        Some(why) => format!("this will not clear by itself: {why}"),
                        None => "cancel or close it, or wait for a slot to open".into(),
                    };
                    return Err(FactoryError::BadRequest(format!(
                        "this task is already waiting for a {} slot, since {}; {next}",
                        wait.agent,
                        wait.since.to_rfc3339(),
                    )));
                }
                // `#178`: `--continue` is refused outright -- not merely
                // fallen back from -- unless the task's newest run is
                // terminal and ended on an infrastructure failure.
                // `resolve_continue` decides, per session, whether that run
                // can actually be resumed; this only decides whether asking
                // is sensible at all.
                let continue_from = if continue_run {
                    let Some(prev) = self.l4.store.runs(&id, 1).await?.into_iter().next() else {
                        return Err(FactoryError::BadRequest("this task has no previous run to continue".into()));
                    };
                    if !prev.status.is_terminal() {
                        return Err(FactoryError::BadRequest(format!(
                            "attempt {} of this task is still {}; cancel it before continuing",
                            prev.attempt,
                            prev.status.as_str()
                        )));
                    }
                    // `#274`: a blocked-timeout reclaim is not one of
                    // `FailKind::is_infrastructure`'s members -- that set
                    // also excludes a run from L5 conformance's held-failure
                    // category, which a blocked timeout should not join --
                    // so it is accepted here by name instead of widening
                    // that shared membership. Resuming after reclaim is the
                    // whole point of preserving a blocked sandbox's
                    // conversation: a person who was waiting to answer
                    // should be able to pick the same session back up.
                    let infra = match prev.fail_kind {
                        Some(kind) if kind.is_infrastructure() => {
                            kind != FailKind::DispatchFailed || prev.last_session.is_some()
                        }
                        Some(FailKind::BlockedTimeout | FailKind::CostLimit) => true,
                        _ => false,
                    };
                    if !infra {
                        return Err(FactoryError::BadRequest(format!(
                            "attempt {} of this task ended {}, which is not an infrastructure failure; \
                             --continue is only for an ack timeout, a run timeout, a cost limit, a \
                             session gone, a blocked timeout, or a dispatch failure after a session had already come up",
                            prev.attempt,
                            prev.fail_kind.map_or(prev.status.as_str(), FailKind::as_str),
                        )));
                    }
                    Some(prev)
                } else {
                    None
                };
                // Who asked, written down before the run exists: the record
                // otherwise says only that a run was `manual`, which a
                // person and an agent both are (`#106`).
                // Stamped here, not inside the spawned dispatch: the queue
                // wait of a manual run starts when it was asked for.
                let due = Due::now();
                if override_wait {
                    let mut released = task.clone();
                    released.after = None;
                    if !self.l4_service().dependency_blockers(&released).await?.is_empty() {
                        return Err(FactoryError::BadRequest("--override-wait overrides after, not static decomposition dependencies".into()));
                    }
                    if reason.as_deref().is_none_or(|reason| reason.trim().is_empty()) {
                        return Err(FactoryError::BadRequest("--override-wait requires a non-empty --reason".into()));
                    }
                    self.l4_service().override_waiting(&task, caller, reason.as_deref().expect("checked reason")).await?;
                }
                // `queued_at` is what ties this entry to the run it starts,
                // which does not exist yet: the Operations report leaves a
                // run an agent asked for out of the interventions by it.
                let asked = crate::operations::Asked::new(caller, reason);
                let words = if let Some(prev) = &continue_from {
                    format!("{} (continuing attempt {})", asked.words(), prev.attempt)
                } else {
                    asked.words()
                };
                self.l4_service().entry(
                    &id,
                    asked.entry(
                        crate::operations::RUN_REQUESTED_KIND,
                        format!("run requested {words}"),
                        serde_json::json!({ "queued_at": due.queued_at }),
                    ),
                )
                .await;
                let engine = self.clone();
                // Dispatch can take a minute: opening a pane, waiting for an
                // agent to be ready. The caller gets its answer now.
                tokio::spawn(async move {
                    match continue_from {
                        Some(prev) => engine.l4_service().start_run_due_continue(&id, due, prev).await,
                        None => engine.l4_service().start_run_due(&id, Trigger::Manual, due).await,
                    }
                });
                Ok(Payload::Ok)
            }
            Request::TaskCancel { id, reason, run } => {
                // Who asked is the one thing that tells a person's
                // intervention from an agent tidying up -- see `FailKind`
                // for the limit of that.
                let kind = match caller {
                    crate::access::Caller::Owner => FailKind::CancelledByPerson,
                    crate::access::Caller::Agent { .. } => FailKind::CancelledByAgent,
                };
                let run = self.l4_service().cancel_task_run(&id, run.as_deref(), kind).await?;
                let asked = crate::operations::Asked::new(caller, reason);
                self.l4_service().entry(
                    &id,
                    asked
                        .entry("cancel_requested", format!("cancelled {}", asked.words()), serde_json::json!({}))
                        .in_run(&run.id),
                )
                .await;
                self.sync_workflow_for_task(&id).await;
                Ok(Payload::Run { run: run.redacted() })
            }
            Request::TaskClose { id, reason, duplicate_of, note } => {
                let asked = crate::operations::Asked::new(caller, note);
                let task = self.l4_service().close_task(&id, reason, duplicate_of, &asked).await?;
                self.sync_workflow_for_task(&id).await;
                Ok(Payload::Task { task })
            }
            Request::TaskReopen { id, reason } => {
                let asked = crate::operations::Asked::new(caller, reason);
                let task = self.l4_service().reopen_task(&id, &asked).await?;
                self.sync_workflow_for_task(&id).await;
                Ok(Payload::Task { task })
            }
            Request::TaskReport { id, report } => {
                // Feedback now carries a richer run snapshot. Keep the
                // report/verification chain off every request's future,
                // including small reads on axum's default worker stack.
                let run = Box::pin(self.l4_service().report(&id, report)).await?;
                self.sync_workflow_for_task(&id).await;
                // A question goes on -- to the orchestrator, whose decision
                // run starts here, or to the owner -- off the report's own
                // path: neither may hold up the agent.
                if run.status == factory_core::run::RunStatus::Blocked {
                    let engine = self.clone();
                    let blocked = run.id.clone();
                    tokio::spawn(async move {
                        if let Some(decision) = engine.l4_service().on_blocked(&blocked).await {
                            engine.l4_service().start_run_due(&decision, Trigger::Manual, Due::now()).await;
                        }
                    });
                }
                Ok(Payload::Run { run: run.redacted() })
            }
            // `#339`: memory and skill writes from a run, checked and
            // journaled by L4, written by L3.
            Request::MemoryWrite { id, write } => Ok(Payload::MemoryWritten {
                receipt: self.l4_service().memory_write(&id, write).await?,
            }),
            Request::SkillSubmit { id, submission } => Ok(Payload::SkillProposal {
                proposal: self.l4_service().skill_submit(&id, submission).await?,
            }),
            Request::SkillAccept { id } => Ok(Payload::SkillProposal {
                proposal: self.l4_service().skill_decide(&id, true, &caller.describe(), None).await?,
            }),
            Request::SkillReject { id, reason } => Ok(Payload::SkillProposal {
                proposal: self.l4_service().skill_decide(&id, false, &caller.describe(), Some(reason)).await?,
            }),
            Request::TaskTurnEnded { id, turn } => {
                self.turn_ended(&id, turn).await?;
                self.sync_workflow_for_task(&id).await;
                Ok(Payload::Ok)
            }
            Request::TaskEntries { id, limit, task_only } => Ok(Payload::Entries {
                entries: if task_only {
                    self.l4.store.task_own_entries(&id, limit.unwrap_or(200)).await?
                } else {
                    self.l4.store.entries(&id, limit.unwrap_or(200)).await?
                },
            }),
            Request::TaskOutput { id, lines } => {
                let latest = self.l4.store.runs(&id, 1).await?.into_iter().next();
                Ok(Payload::Text {
                    text: match latest {
                        Some(run) => self.output(&run, lines.unwrap_or(200)).await,
                        None => String::new(),
                    },
                })
            }

            // Intake (`#119`). Every write publishes `TaskCreated` or
            // `TaskUpdated` itself; the board is a read over tasks. The
            // big ones are boxed: releasing starts a workflow and splitting
            // makes tasks, and inline they would size every request's
            // future -- enough to overflow a test thread's stack. `add`
            // joined them in `#167`: relaying grew `NewIntake` and
            // `IntakeSource` enough that the HTTP interface's own deeper
            // extractor-and-routing chain, on top of this dispatch, on top
            // of `intake_add`'s own chain, overflowed the default stack a
            // socket caller's shallower path did not.
            Request::IntakeAdd(new) => Ok(Payload::Task { task: Box::pin(self.l4_service().intake_add(caller, new)).await? }),
            Request::IntakeBoard { scope } => Ok(Payload::IntakeBoard {
                board: Box::pin(self.l4_service().intake_board(scope.as_deref())).await?,
            }),
            Request::IntakeTriage { id, agent } => Ok(Payload::Task {
                task: Box::pin(self.intake_triage(caller, &id, agent)).await?,
            }),
            Request::IntakeAssess { id, assessment, decide } => Ok(Payload::Task {
                task: Box::pin(self.intake_assess(caller, &id, assessment, decide)).await?,
            }),
            Request::IntakeDecide { id, decision } => Ok(Payload::Task {
                task: Box::pin(self.intake_decide(caller, &id, decision)).await?,
            }),
            Request::IntakeInfo { id, text } => Ok(Payload::Task {
                task: self.l4_service().intake_info(caller, &id, &text).await?,
            }),
            Request::IntakeFlagSecurity { id, reason } => Ok(Payload::Task {
                task: self.l4_service().intake_flag_security(caller, &id, &reason).await?,
            }),
            Request::IntakeSecurity { id, verdict, evidence } => Ok(Payload::Task {
                task: self.l4_service().intake_security_decision(caller, &id, verdict, &evidence).await?,
            }),
            Request::IntakeSecurityReports { scope } => Ok(Payload::IntakeSecurityReports {
                reports: self.l4_service().confirmed_security_reports(scope.as_deref()).await?,
            }),
            Request::IntakePublish { id } => Ok(Payload::Task {
                task: Box::pin(self.l4_service().intake_publish(caller, &id)).await?,
            }),

            Request::WorkflowCreate(draft) => Ok(Payload::Workflow {
                workflow: self.l4_service().create_workflow(draft).await?,
            }),
            Request::WorkflowGet { id } => Ok(Payload::Workflow {
                workflow: self.l4_service().workflow_definition(&id).await?,
            }),
            Request::WorkflowList { scope } => Ok(Payload::Workflows {
                workflows: self.l4.workflows.definitions(scope.as_deref()).await?,
            }),
            Request::WorkflowUpdate { id, workflow } => Ok(Payload::Workflow {
                workflow: self.l4_service().update_workflow(&id, workflow).await?,
            }),
            Request::WorkflowDelete { id } => Ok(Payload::Deleted {
                deleted: self.l4_service().delete_workflow(&id).await?,
            }),
            Request::WorkflowStart { id, inputs } => Ok(Payload::WorkflowRun {
                run: Box::pin(self.start_workflow(&id, inputs, caller)).await?,
            }),
            Request::WorkflowRunGet { id } => Ok(Payload::WorkflowRun {
                run: self.l4_service().workflow_run(&id).await?,
            }),
            Request::WorkflowRunList { workflow_id, scope, limit } => Ok(Payload::WorkflowRuns {
                runs: self.l4.workflows.runs(workflow_id.as_deref(), scope.as_deref(), limit.unwrap_or(50)).await?,
            }),
            Request::WorkflowRunCancel { id } => Ok(Payload::WorkflowRun {
                run: Box::pin(self.l4_service().cancel_workflow(&id)).await?,
            }),
            Request::WorkflowLint { workflow, task, scope, category } => Ok(Payload::WorkflowLint {
                lint: self.workflow_lint(workflow, task, scope, category).await?,
            }),
            Request::RunAttestations { id } => Ok(Payload::Attestations {
                attestations: self.l4_service().run_attestations(&id).await?,
            }),
            Request::RunProvenance { id } => Ok(Payload::RunProvenance {
                records: crate::facts::Facts::<factory_kernel::People>::new(self).get::<factory_kernel::ArtifactProvenance>(&id).await?,
            }),
            // `#343`: one command handler for the CLI, `POST /api/rpc` and
            // `POST /api/pages/publish` alike. Every page arm boxes its future,
            // so a page's file I/O never grows this router's own state -- which
            // every other L4 request carries on its stack in a debug build.
            Request::PagePublish { scope, name, title, html, data } => {
                let publish = crate::pages::PublishPage { scope, name: name.clone(), title, html, data };
                let (scope, version) = Box::pin(self.l4_service().publish_page(caller, publish)).await?;
                Ok(Payload::PageVersion { scope, name, version })
            }
            // The pages and their versions are the `ScopePageFact`, read
            // live over the People side like any page composition.
            Request::Pages { scope } => Ok(Payload::Pages {
                pages: Box::pin(
                    crate::facts::Facts::<factory_kernel::People>::new(self)
                        .get::<factory_kernel::ScopePageFact>(&factory_process::pages::ScopePagesQuery { scope, name: None }),
                )
                .await?,
            }),
            Request::PageGet { scope, name } => Ok(Payload::Page {
                page: Box::pin(self.scope_page(&scope, &name)).await?,
            }),
            Request::PageContent { scope, name, version, part } => Ok(Payload::PageContent {
                content: Box::pin(self.l4_service().page_content(&scope, &name, version.as_deref(), part)).await?,
            }),
            Request::PageRollback { scope, name, version } => {
                let scope = Box::pin(self.l4_service().rollback_page(caller, &scope, &name, &version)).await?;
                Ok(Payload::Page { page: Box::pin(self.scope_page(&scope, &name)).await? })
            }
            Request::RunApprove { id, reason } => Ok(Payload::Run {
                run: Box::pin(self.decide_approval(
                        caller,
                        &id,
                        factory_core::control_plan::AttestationVerdict::Pass,
                        &reason,
                    ))
                    .await?
                    .redacted(),
            }),
            Request::RunReject { id, reason } => Ok(Payload::Run {
                run: Box::pin(self.decide_approval(
                        caller,
                        &id,
                        factory_core::control_plan::AttestationVerdict::Fail,
                        &reason,
                    ))
                    .await?
                    .redacted(),
            }),
            Request::RunRework { id } => Ok(Payload::Run {
                run: Box::pin(self.accept_rework(caller, &id)).await?.redacted(),
            }),

            Request::RunList { task_id, limit } => Ok(Payload::Runs {
                runs: self
                    .l4.store
                    .runs(&task_id, limit.unwrap_or(50))
                    .await?
                    .into_iter()
                    .map(|r| r.redacted())
                    .collect(),
            }),
            Request::RunGet { id } => Ok(Payload::Run {
                run: self.l4_service().require_run(&id).await?.redacted(),
            }),
            Request::RunUsage { id } => {
                let run = self.l4_service().require_run(&id).await?;
                Ok(Payload::UsageSnapshots {
                    snapshots: self.l4.store.usage_snapshots(&run.id).await?,
                })
            }
            Request::TaskUsage { id } => Ok(Payload::TaskUsage {
                usage: self.l4_service().task_usage(&id).await?,
            }),
            Request::Costs { group_by, from, to, scope, direct } => Ok(Payload::Costs {
                report: crate::facts::Facts::<factory_kernel::People>::new(self)
                    .get::<factory_kernel::CostReport>(&factory_core::usage::SpendQuery {
                        scope, from, to, group_by, direct_only: direct, ..Default::default()
                    })
                    .await?,
            }),
            Request::RunEntries { id, limit } => Ok(Payload::Entries {
                entries: self.l4.store.run_entries(&id, limit.unwrap_or(200)).await?,
            }),
            Request::RunOutput { id, lines } => {
                let run = self.l4_service().require_run(&id).await?;
                Ok(Payload::Text {
                    text: self.output(&run, lines.unwrap_or(200)).await,
                })
            }
            other => Err(misrouted(other.level())),
        }
    }

    /// One declared page as the `ScopePageFact` reads it, exactly that
    /// scope's (`#343`).
    async fn scope_page(&self, scope: &str, name: &str) -> Result<factory_kernel::ScopePageFact> {
        let canonical = self.factory_snapshot().scope(scope)?.name.clone();
        crate::facts::Facts::<factory_kernel::People>::new(self)
            .get::<factory_kernel::ScopePageFact>(&factory_process::pages::ScopePagesQuery {
                scope: Some(canonical.clone()),
                name: Some(name.to_string()),
            })
            .await?
            .into_iter()
            .find(|page| page.scope == canonical)
            .ok_or_else(|| FactoryError::BadRequest(format!("scope {canonical:?} declares no page {name:?}")))
    }
}

impl Engine {
    /// `task.answer`, and every way of reaching it (`escalation.*`): typed
    /// into the session while it is open, otherwise the new attempt that
    /// resumes the conversation is started here, off the request's path --
    /// dispatch can take a minute, as for `task.run`. The line says which.
    /// One that picked options says which first: "1 and 3 taken".
    pub(crate) async fn answer_task(self: &Arc<Self>, id: String, answer: Answer<'_>, asked: &crate::operations::Asked) -> Result<String> {
        let taken = |picked: Option<crate::operations::Picked>| {
            picked.map(|p| format!("{}: ", factory_core::choice::taken(&p.options))).unwrap_or_default()
        };
        Ok(match self.l4_service().answer_task(&id, answer, asked).await? {
            crate::operations::Answered::Typed { attempt, picked } => format!("{}typed into attempt {attempt}'s session", taken(picked)),
            crate::operations::Answered::Resume { prev, note, picked } => {
                let attempt = prev.attempt;
                let engine = self.clone();
                let due = Due::now();
                tokio::spawn(async move {
                    engine.l4_service().start_run_due_answered(&id, due, *prev, note).await;
                });
                format!("{}attempt {attempt}'s session is gone; a new attempt resumes its conversation with the answer", taken(picked))
            }
        })
    }

    /// The owner's word on the owner message `id` (`#463`), however it came:
    /// `picked` from what it offers, from 0, or `text`, or both. A run's
    /// question is answered as `task.answer` does; anything else becomes one
    /// task for the orchestrator. `via` says who answered and, as its reason,
    /// how -- "replied on <channel>", as an answer to a question has it. The
    /// line says what was done.
    pub(crate) async fn answer_item(self: &Arc<Self>, id: &str, text: &str, picked: &[usize], via: &crate::operations::Asked) -> Result<String> {
        use crate::outbox_manager::Answering;
        match self.l4_service().answer_owner_message(id, text, picked, via, Utc::now()).await? {
            Answering::Question { task, asked } => self.answer_task(task, Answer { text, picked, asked: asked.as_deref() }, via).await,
            Answering::CarryOut { task } => {
                self.l4_spawner().spawn_start_run_due(task.clone(), Trigger::Manual, Due::now());
                let taken = if picked.is_empty() { String::new() } else { format!("{}: ", factory_core::choice::taken(picked)) };
                Ok(format!("{taken}the orchestrator carries it out (task {task})"))
            }
        }
    }

    /// `said`, and what became of the standing rule that was asked for with
    /// it. The answer is given by now, so a rule that could not be written is
    /// said and is no error.
    async fn with_rule(&self, said: String, rule: Option<factory_process::owner_messages::rules::StandingRule>, by: &str) -> String {
        let Some(rule) = rule else { return said };
        match self.l4_service().write_rule(&rule, by).await {
            Ok(()) => format!("{said}; always so from now on (rule {})", rule.id),
            Err(e) => format!("{said}; but the standing rule could not be written: {e}"),
        }
    }

    /// A question on the owner's channel (`escalation.*`), answered there.
    async fn answer_escalated(
        self: &Arc<Self>,
        sent: crate::escalation::Sent,
        text: &str,
        picked: &[usize],
        caller: &Caller,
        how: String,
    ) -> Result<Payload> {
        let asked = sent.waiting.key();
        let answer = Answer { text, picked, asked: Some(&asked) };
        let by = crate::operations::Asked::new(caller, Some(how));
        Ok(Payload::Text { text: self.answer_task(sent.task, answer, &by).await? })
    }

    /// `task.run` of a task that waits for the reset of an AI account
    /// (`#470`): refused, unless a person says to start it anyway. Then it is
    /// tried again as it was asked for, by the one worker that tries waiting
    /// tasks.
    async fn start_held(
        &self,
        caller: &Caller,
        task: &Task,
        hold: &factory_kernel::AccountHold,
        (anyway, continue_run): (bool, bool),
        reason: Option<String>,
    ) -> Result<Payload> {
        if !anyway {
            return Err(FactoryError::BadRequest(format!(
                "this task is {}: factory task run {} --override-wait --reason \"...\"",
                FactoryError::AccountHeld(hold.clone()),
                task.id
            )));
        }
        if !matches!(caller, Caller::Owner) {
            return Err(FactoryError::Denied(format!(
                "{} may not start a run on an account that is held until its reset; only the owner may",
                caller.describe()
            )));
        }
        if continue_run {
            return Err(FactoryError::BadRequest(
                "this task starts the way it was asked for before it had to wait; leave out --continue".into(),
            ));
        }
        self.l4_service().start_despite(task, hold, crate::operations::Asked::new(caller, reason)).await?;
        self.l4_service().enqueue_waiting_task(&task.id);
        Ok(Payload::Ok)
    }
}

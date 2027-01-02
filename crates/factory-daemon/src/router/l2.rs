//! Requests served by L2 Environment. The arms are moved verbatim from the single
//! `dispatch_request` match; `Request::level` decides which file a request lands in.
use crate::engine::*;
use super::misrouted;

impl Engine {
    pub(super) async fn route_l2(
        &self,
        caller: &crate::access::Caller,
        req: Request,
    ) -> Result<Payload> {
        match req {
            // Boxed, like intake's: inline, these size every request's
            // future past a worker thread's stack in a debug build.
            Request::Environment => {
                let (sandboxes, credentials) = Box::pin(self.environment()).await?;
                let (secrets, undeclared, secret_changes) = Box::pin(self.secrets_view()).await;
                Ok(Payload::Environment {
                    sandboxes,
                    credentials,
                    secrets,
                    undeclared,
                    secret_changes,
                })
            }
            Request::Observe { scope, wait } => Ok(Payload::Observation {
                report: Box::pin(self.observation(scope.as_deref(), wait)).await?,
            }),
            Request::ObserveAccess { scope } => Ok(Payload::AgentAccess {
                report: Box::pin(self.agent_access(scope.as_deref())).await?,
            }),
            Request::ObserveAccounts { scope } => Ok(Payload::AiAccounts {
                report: Box::pin(self.ai_accounts(scope.as_deref())).await?,
            }),
            Request::SecretSet { name, metadata } => Ok(Payload::Secret {
                secret: Box::pin(self.set_secret(caller, &name, metadata)).await?,
            }),
            Request::Dependencies { scope } => {
                let mut report = self.dependencies_report(&scope).await?;
                report.service_evidence = Some(crate::facts::Facts::<factory_kernel::People>::new(self)
                    .get::<factory_kernel::SandboxServiceEvidenceFact>(&report.scope).await?);
                Ok(Payload::Dependencies { report })
            }
            Request::DependenciesVex { scope } => Ok(Payload::Text {
                text: self.dependencies_vex(&scope).await?,
            }),
            Request::DependencyDocument { scope, id } => {
                let (attachment, document) = self.dependency_document(&scope, &id).await?;
                Ok(Payload::DependencyDocument { attachment, document })
            }
            // `#338`: the one getUpdates there is for a bot token. Boxed:
            // it waits on Telegram and fetches files.
            Request::ChannelPoll { channel, consumer, offset, wait } => Ok(Payload::ChannelUpdates {
                batch: Box::pin(self.l2_service().poll(&channel, &consumer, offset, wait)).await?,
            }),
            // `#463`: a bridge's two calls about what it sends.
            Request::ChannelClaim { channel, bridge, problem } => Ok(Payload::ChannelClaimed {
                claim: Box::pin(self.l2_service().claim(&channel, &bridge, problem, chrono::Utc::now())).await?,
            }),
            Request::ChannelReport { channel, id, state, channel_id, error } => {
                self.l2_service().report_delivery(&channel, &id, state, channel_id, error, chrono::Utc::now()).await?;
                Ok(Payload::Ok)
            }
            Request::TaskAttach { id, token, kind, filename: _, bytes } => {
                let attachment = self.attach_dependency(&id, kind, bytes, Some(&token)).await?;
                Ok(Payload::Attachment { attachment })
            }
            other => Err(misrouted(other.level())),
        }
    }
}

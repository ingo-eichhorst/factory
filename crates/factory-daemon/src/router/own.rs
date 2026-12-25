//! Requests served by the entry point itself (no level owns these). The arms are moved verbatim from the single
//! `dispatch_request` match; `Request::level` decides which file a request lands in.
use crate::engine::*;
use super::misrouted;

impl Engine {
    pub(super) async fn route_own(
        &self,
        caller: &crate::access::Caller,
        req: Request,
    ) -> Result<Payload> {
        match req {
            Request::Status => Ok(Payload::Status {
                status: self.status().await?,
            }),
            Request::Adapters => Ok(self.shared.registry.list().into()),

            Request::LoginStatus => Ok(Payload::Login { login: self.shared.login.report() }),
            Request::LoginSetPassword { password } => Ok(Payload::Login {
                login: self.set_login_password(caller, password).await?,
            }),
            Request::LogoutEverywhere => Ok(Payload::Login {
                login: self.logout_everywhere(caller).await?,
            }),
            Request::Subscribe => Err(FactoryError::BadRequest(
                "this interface does not stream events on the request channel".into(),
            )),
            other => Err(misrouted(other.level())),
        }
    }
}

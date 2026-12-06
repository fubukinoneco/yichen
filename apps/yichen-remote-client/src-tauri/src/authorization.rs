use yichen_contracts::{RemoteAuthenticatedSession, RemoteRequestEffect, RemoteWireRequest,
    ServerAuthorizationManagementRequest as Action, ServerAuthorizationManagementResponse as ResultBody};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, RemoteClient, SourceSelection, state::Scope};

impl RemoteClient {
    pub fn manage_server_authorization(&self, selection: &SourceSelection, action: Action) -> Result<ResultBody, ClientError> {
        // Local-only actions are refused before admission, authentication or a network send.
        let (effect, _) = authorization_effect_and_key(&action)?;
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let started = std::time::Instant::now();
        let result = if effect == RemoteRequestEffect::ReadOnly {
            read_with_reauthentication(|| self.authenticated_session(&scope, None),
                |session| self.send_authorization(&scope, session, &action, effect),
                |session| { self.check(&scope)?; if self.core.sessions.invalidate_if_current(session)? {
                    self.core.pool.invalidate_source(&scope.workspace_id);
                } Ok(()) })
        } else {
            let result = self.authenticated_session(&scope, None)
                .and_then(|session| {
                    let result = self.send_authorization(&scope, &session, &action, effect);
                    if result.as_ref().is_err_and(|error| session_requires_authentication(error.code())) && self.check(&scope).is_ok() {
                        if self.core.sessions.invalidate_if_current(&session).unwrap_or(false) {
                            self.core.pool.invalidate_source(&scope.workspace_id);
                        }
                    }
                    result
                });
            result
        };
        self.core.diagnostics.record(FeedbackStage::Authorization, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        // Permission/CAS rejection does not retire unrelated projections. The existing
        // connection/maintenance owner, not this module, publishes connection failures.
        result
    }

    fn send_authorization(&self, scope: &Scope, session: &RemoteAuthenticatedSession, action: &Action,
        effect: RemoteRequestEffect) -> Result<ResultBody, ClientError> {
        let request = authorization_request(&scope.workspace_id, session, action, unix_time_ms()?)?;
        let mut connection = self.checkout(scope, session)?;
        self.check(scope)?;
        let sent = exchange_raw(&mut connection, &RemoteWireRequest::Session { request: Box::new(request.clone()) }, &random_hex::<16>()?)
            .map_err(ClientError::from).and_then(|response| authorization_result(&request, response));
        let result = if effect == RemoteRequestEffect::Mutation { authorization_mutation_result(sent)? } else { sent? };
        let published = self.publish_capability_success(scope, session).map_err(ClientError::from);
        if effect == RemoteRequestEffect::Mutation { authorization_mutation_result(published)?; } else { published?; }
        connection.finish_success();
        Ok(result)
    }
}

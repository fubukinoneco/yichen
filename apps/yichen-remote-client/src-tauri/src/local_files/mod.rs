use serde::{Deserialize, Serialize};
use yichen_contracts::{LocalFileDirectoryTargetsPage, LocalFileDirectoryTargetsRequest, LocalFileEnterPublishedEntryRequest,
    LocalFileEntryView, LocalFileListPage, LocalFileListRequest, LocalFilePublishedEntriesPage, LocalFilePublishedEntriesRequest,
    RemoteAuthenticatedSession, RemoteWireRequest};
use yichen_interconnect::client::*;

use crate::{FeedbackStage, RemoteClient, SourceSelection, state::Scope};

mod response;
#[cfg(test)]
mod tests;

#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalFilesRead {
    PublishedEntries { request: LocalFilePublishedEntriesRequest },
    DirectoryTargets { request: LocalFileDirectoryTargetsRequest },
    EnterPublishedEntry { request: LocalFileEnterPublishedEntryRequest },
    List { request: LocalFileListRequest },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LocalFilesResult {
    PublishedEntries { page: LocalFilePublishedEntriesPage },
    DirectoryTargets { page: LocalFileDirectoryTargetsPage },
    EnterPublishedEntry { entry: LocalFileEntryView },
    List { page: LocalFileListPage },
}

impl RemoteClient {
    pub fn read_local_files(&self, selection: &SourceSelection, read: LocalFilesRead) -> Result<LocalFilesResult, ClientError> {
        read.validate()?;
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let started = std::time::Instant::now();
        let result = read_with_reauthentication(|| self.authenticated_session(&scope, None),
            |session| self.send_local_files_read(&scope, session, &read),
            |session| { self.check(&scope)?; if self.core.sessions.invalidate_if_current(session)? {
                self.core.pool.invalidate_source(&scope.workspace_id);
            } Ok(()) });
        self.core.diagnostics.record(FeedbackStage::LocalFiles, result.as_ref().map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }

    pub(crate) fn send_local_files_read(&self, scope: &Scope, session: &RemoteAuthenticatedSession, read: &LocalFilesRead)
        -> Result<LocalFilesResult, ClientError> {
        {
            let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
            Self::check_locked(&inner, scope)?;
            let record = &inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?.record;
            if !record.local_files_available() { return Err("remote.content_unavailable".into()); }
            if !session_matches_member_card(&scope.workspace_id, record.member_card.as_ref(), session) {
                return Err("remote.request_context_changed".into());
            }
        }
        let request = read.request(&scope.workspace_id, session, unix_time_ms()?)?;
        let mut connection = self.checkout(scope, session)?;
        self.check(scope)?;
        let wire = exchange_raw(&mut connection, &RemoteWireRequest::Session { request: Box::new(request.clone()) }, &random_hex::<16>()?)?;
        let data = session_response(&request, wire)?;
        let result = read.result(data)?;
        self.publish_capability_success(scope, session)?;
        connection.finish_success();
        Ok(result)
    }
}

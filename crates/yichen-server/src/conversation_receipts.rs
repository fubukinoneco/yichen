use super::{PostgresConversationStore, ServerConversationError, ServerConversationErrorKind,
    from_i64, load_member_context, to_i64};
use yichen_contracts::{ServerConversationMessageReceipt, ServerConversationMessageReceiptRequest,
    ServerConversationMessageSendResult, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION};

impl PostgresConversationStore {
    pub fn message_receipt(&self, request: &ServerConversationMessageReceiptRequest)
        -> Result<ServerConversationMessageReceipt, ServerConversationError> {
        request.validate().map_err(|_| ServerConversationError::invalid())?;
        let mut client = self.lock_client()?;
        let mut transaction = client.build_transaction().read_only(true).start()
            .map_err(|_| ServerConversationError::database())?;
        let context = load_member_context(&mut transaction, &request.session, request.now_unix_ms, false)?;
        let row = transaction.query_opt(
            "SELECT request_fingerprint, operation, result_json, expires_at_unix_ms
             FROM yichen_server.remote_capability_replays
             WHERE workspace_id=$1 AND member_id=$2 AND idempotency_key=$3
               AND expires_at_unix_ms>$4",
            &[&context.workspace_id, &context.member_id, &request.mutation_id, &to_i64(request.now_unix_ms)?],
        ).map_err(|_| ServerConversationError::database())?;
        let mut receipt = ServerConversationMessageReceipt { mutation_id: request.mutation_id.clone(),
            request_fingerprint: request.request_fingerprint.clone(), result: None, expires_at_unix_ms: None };
        if let Some(row) = row {
            let fingerprint: String = row.get(0);
            let operation: String = row.get(1);
            if fingerprint != request.request_fingerprint || operation != WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION {
                return Err(ServerConversationError::new(ServerConversationErrorKind::IdempotencyConflict));
            }
            let result: ServerConversationMessageSendResult = serde_json::from_str(row.get::<_, String>(2).as_str())
                .map_err(|_| ServerConversationError::corrupt())?;
            result.validate().map_err(|_| ServerConversationError::corrupt())?;
            if result.message.author_member_id != context.member_id { return Err(ServerConversationError::corrupt()); }
            receipt.result = Some(result);
            receipt.expires_at_unix_ms = Some(from_i64(row.get(3))?);
        }
        receipt.validate().map_err(|_| ServerConversationError::corrupt())?;
        transaction.commit().map_err(|_| ServerConversationError::database())?;
        Ok(receipt)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AttachmentSubmission(bool);

impl AttachmentSubmission {
    pub(crate) fn for_native_command(operation: Option<&str>, has_attachments: bool) -> Self {
        Self(
            has_attachments
                && matches!(
                    operation,
                    Some("llm.interactive.turn.start" | "llm.interactive.turn.queue")
                ),
        )
    }

    pub(crate) fn rejection(self, failed_request: bool, code: &str) -> Option<&'static str> {
        if !self.0 || !failed_request {
            return None;
        }
        // Only the synchronous start/queue rejection is an absence-of-admission proof.
        // The same code in a later turn.state belongs to an already admitted turn.
        [
            "llm.interactive.attachment_model_unsupported",
            "llm.interactive.attachment_media_unsupported",
            "llm.interactive.attachment_too_large",
            "llm.interactive.attachment_unavailable",
        ]
        .into_iter()
        .find(|known| *known == code)
    }
}

#[cfg(test)]
mod tests {
    use super::AttachmentSubmission;

    #[test]
    fn only_an_attached_start_or_enqueue_reports_exact_pre_admission_failures() {
        for code in [
            "llm.interactive.attachment_model_unsupported",
            "llm.interactive.attachment_media_unsupported",
            "llm.interactive.attachment_too_large",
            "llm.interactive.attachment_unavailable",
        ] {
            for operation in ["llm.interactive.turn.start", "llm.interactive.turn.queue"] {
                let submission = AttachmentSubmission::for_native_command(Some(operation), true);
                assert_eq!(submission.rejection(true, code), Some(code));
                assert_eq!(submission.rejection(false, code), None);
                assert_eq!(
                    AttachmentSubmission::for_native_command(Some(operation), false)
                        .rejection(true, code),
                    None
                );
            }
            for operation in [
                None,
                Some("llm.interactive.events.read"),
                Some("llm.interactive.queue.start"),
                Some("conversation.framework.attachment.select"),
                Some("llm.interactive.turn.steer"),
            ] {
                assert_eq!(
                    AttachmentSubmission::for_native_command(operation, true).rejection(true, code),
                    None
                );
            }
        }
    }

    #[test]
    fn transport_uncertainty_and_post_admission_failure_are_not_classified_as_rejection() {
        let submission =
            AttachmentSubmission::for_native_command(Some("llm.interactive.turn.start"), true);
        for code in [
            "llm.workbench.request_failed",
            "llm.workbench.protocol_timed_out",
            "llm.interactive.result_unknown",
            "llm.interactive.context_media_unverified",
            "llm.interactive.attachment_future_unsupported",
        ] {
            assert_eq!(submission.rejection(true, code), None);
        }
    }
}

//! Keep internal failures within the public HistoryReasonSchema vocabulary.

pub(crate) fn normalize(reason: &str) -> &str {
    match reason {
        "RECORD_INVALID"
        | "RECORD_EMPTY_AFTER_REDACTION"
        | "RECORD_UNSUPPORTED"
        | "TIMESTAMP_INVALID"
        | "TURN_INVALID"
        | "TURN_INCOMPLETE"
        | "AFTER_CAPTURE_START"
        | "FORGET_TURN"
        | "CHILD_TASK"
        | "LAUNCH_DIRECTORY_UNKNOWN"
        | "FILE_INVALID"
        | "SOURCE_UNSAFE"
        | "SETTINGS_UNAVAILABLE"
        | "SOURCE_MISSING"
        | "SOURCE_CHANGED"
        | "SOURCE_BUSY"
        | "TRANSCRIPT_UNAVAILABLE"
        | "CONVERSATION_TOO_LARGE"
        | "EVENT_FRAME_TOO_LARGE"
        | "READER_FAILED"
        | "DB_FAILED"
        | "SCOPE_DENIED"
        | "CONFLICT"
        | "CANCELLED" => reason,
        _ => "DB_FAILED",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn history_reason_mapping_preserves_the_public_contract() {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../../contracts/generated/admin-history/import.contract.v1.json"
        ))
        .unwrap();
        let reasons = schema["outputSchema"]["properties"]["sources"]["items"]["properties"]["issues"]["propertyNames"]["enum"]
            .as_array()
            .unwrap();
        for reason in reasons {
            assert_eq!(
                normalize(reason.as_str().unwrap()),
                reason.as_str().unwrap()
            );
        }
    }
}

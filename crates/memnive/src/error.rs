use serde_json::Value;
use std::borrow::Cow;

#[derive(Debug)]
pub(crate) struct DispatchError {
    pub code: Cow<'static, str>,
    pub rpc_code: i32,
    pub message: Cow<'static, str>,
    pub reason: Option<&'static str>,
    pub retryable: bool,
    pub values: Option<Box<Value>>,
    pub(crate) log_cause: Option<Box<str>>,
}
impl DispatchError {
    pub fn new(code: &'static str, rpc_code: i32, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code: code.into(),
            rpc_code,
            message: message.into(),
            reason: None,
            retryable: false,
            values: None,
            log_cause: None,
        }
    }
    pub fn unsupported() -> Self {
        Self::new(
            "UNSUPPORTED",
            -32004,
            "Operation is not implemented for this provider",
        )
    }

    pub fn internal() -> Self {
        Self::new("INTERNAL", -32603, "Internal error")
    }
    pub(crate) fn internal_with_cause(cause: impl std::fmt::Display) -> Self {
        Self {
            log_cause: Some(cause.to_string().into_boxed_str()),
            ..Self::internal()
        }
    }
}
impl From<DispatchError> for memnive_protocol::error::RpcError {
    fn from(error: DispatchError) -> Self {
        Self {
            code: error.code,
            rpc_code: error.rpc_code,
            message: error.message,
            reason: error.reason,
            retryable: error.retryable,
            values: error.values,
        }
    }
}
pub(crate) type DispatchResult<T = Value> = Result<T, DispatchError>;
impl From<serde_json::Error> for DispatchError {
    fn from(error: serde_json::Error) -> Self {
        // Data errors can quote the value that failed deserialization.
        if error.is_data() {
            Self::internal_with_cause(format_args!(
                "Invalid JSON data at line {}, column {}",
                error.line(),
                error.column()
            ))
        } else {
            Self::internal_with_cause(format_args!("JSON: {error}"))
        }
    }
}

use serde_json::{Value, json};
use std::borrow::Cow;

#[derive(Debug)]
pub struct RpcError {
    pub code: Cow<'static, str>,
    pub rpc_code: i32,
    pub message: Cow<'static, str>,
    pub reason: Option<&'static str>,
    pub retryable: bool,
    pub values: Option<Box<Value>>,
}
impl RpcError {
    pub fn new(code: &'static str, rpc_code: i32, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            code: code.into(),
            rpc_code,
            message: message.into(),
            reason: None,
            retryable: false,
            values: None,
        }
    }
    pub fn internal() -> Self {
        Self::new("INTERNAL", -32603, "Internal error")
    }
    pub fn response(self, id: &Value, request_id: Option<&Value>) -> Value {
        let mut data = json!({"code":self.code,"retryable":self.retryable});
        if let Some(id) = request_id {
            data["requestId"] = id.clone();
        }
        if let Some(reason) = self.reason {
            data["reason"] = reason.into();
        }
        if let Some(values) = self.values {
            data["values"] = *values;
        }
        json!({"jsonrpc":"2.0","id":id,"error":{"code":self.rpc_code,"message":self.message,"data":data}})
    }
}

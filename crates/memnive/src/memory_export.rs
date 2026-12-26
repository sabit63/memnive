//! Shared Worker batching and Markdown export for the CLI and MCP.
use crate::{ipc::WorkerIpcClient, presentation::export::Export};
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

/// Export calls use batches of eight IDs; changing this affects the retry scope.
const BATCH_SIZE: usize = 8;

/// A Worker call failed either at the transport layer or in the Worker operation.
pub(crate) enum ExportError {
    Worker(Value),
    Io(io::Error),
}

/// Caller-provided connection for one Worker export request at a time.
pub(crate) trait WorkerRequest {
    async fn request(&mut self, params: Value) -> Result<Value, ExportError>;
}

/// Remove only the entry-point budget. All Worker arguments stay unchanged.
pub fn take_budget(input: &mut Value) -> io::Result<usize> {
    let value = input
        .as_object_mut()
        .and_then(|object| object.remove("charBudget"));
    match value {
        None => Ok(64000),
        Some(value) => value
            .as_f64()
            .filter(|n| n.fract() == 0.0 && (1000.0..=256000.0).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "charBudget must be an integer from 1000 to 256000.",
                )
            }),
    }
}

/// Batch IDs through the caller's Worker connection and render complete records.
pub(crate) async fn collect<R>(
    params: &Value,
    known_at: Option<&Value>,
    budget: usize,
    request: &mut R,
) -> Result<Value, ExportError>
where
    R: WorkerRequest,
{
    let mut export = Export::new(known_at, budget);
    if !memnive_protocol::contract::operation_input("memory.export", params) {
        let value = request.request(params.clone()).await?;
        push_records(&mut export, &value)?;
        return Ok(export.finish());
    }

    let ids = params["ids"]
        .as_array()
        .expect("validated export IDs")
        .clone();
    let mut start = 0;
    let mut count = BATCH_SIZE.min(ids.len());
    while start < ids.len() {
        let end = (start + count).min(ids.len());
        let mut batch = params.clone();
        batch["ids"] = json!(&ids[start..end]);
        let value = match request.request(batch).await {
            Ok(value) => value,
            Err(error)
                if end - start > 1
                    && matches!(&error, ExportError::Worker(reply) if payload_too_large(reply)) =>
            {
                count = (end - start) / 2;
                continue;
            }
            Err(error) => return Err(error),
        };
        if !push_records(&mut export, &value)? {
            return Ok(export.finish());
        }
        start = end;
    }
    Ok(export.finish())
}

fn push_records(export: &mut Export, value: &Value) -> Result<bool, ExportError> {
    if !memnive_protocol::contract::operation_output("memory.export", value) {
        return Err(ExportError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid Worker export output",
        )));
    }
    for item in value["items"].as_array().expect("validated export items") {
        if !export.push(item) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn payload_too_large(reply: &Value) -> bool {
    reply["error"]["code"] == "PAYLOAD_TOO_LARGE"
        || reply["error"]["data"]["code"] == "PAYLOAD_TOO_LARGE"
        || reply["result"]["error"]["code"] == "PAYLOAD_TOO_LARGE"
}

/// Return the usual JSON-RPC reply, replacing only its successful value with Markdown.
pub async fn request(
    client: &mut WorkerIpcClient,
    input: Value,
    request_id: &str,
    budget: usize,
) -> io::Result<Value> {
    let mut worker = IpcRequest {
        client,
        request_id,
        first_call: true,
    };
    let result = collect(&input, None, budget, &mut worker).await;
    match result {
        Ok(value) => Ok(json!({
            "jsonrpc":"2.0",
            "id":request_id,
            "result":{"ok":true,"requestId":request_id,"value":value}
        })),
        Err(ExportError::Worker(reply)) => Ok(reply),
        Err(ExportError::Io(error)) => Err(error),
    }
}

struct IpcRequest<'a> {
    client: &'a mut WorkerIpcClient,
    request_id: &'a str,
    first_call: bool,
}

impl WorkerRequest for IpcRequest<'_> {
    async fn request(&mut self, params: Value) -> Result<Value, ExportError> {
        let request_id = if std::mem::take(&mut self.first_call) {
            self.request_id.to_owned()
        } else {
            Uuid::now_v7().to_string()
        };
        let reply = self
            .client
            .request("memory.export", params, &request_id)
            .await
            .map_err(ExportError::Io)?;
        if reply.get("error").is_some() || reply["result"]["ok"] == false {
            return Err(ExportError::Worker(reply));
        }
        Ok(reply["result"]["value"].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeWorker {
        batches: Vec<Value>,
    }

    impl WorkerRequest for FakeWorker {
        async fn request(&mut self, params: Value) -> Result<Value, ExportError> {
            let ids = params["ids"].as_array().expect("batch IDs");
            self.batches.push(params.clone());
            if ids.len() > 4 {
                return Err(ExportError::Worker(
                    json!({"ok":false,"error":{"code":"PAYLOAD_TOO_LARGE"}}),
                ));
            }
            Ok(json!({
                "items":ids.iter().map(|id| {
                    let index = u64::from_str_radix(
                        id.as_str().unwrap().rsplit('-').next().unwrap(),
                        16,
                    ).unwrap();
                    json!({
                        "scopeId":"00000000-0000-4000-8000-000000000001",
                        "attributes":{
                            "inputId":id,
                            "savedAt":"2026-01-01T00:00:00Z",
                            "savedTimeZone":"UTC"
                        },
                        "body":format!("body-{index}")
                    })
                }).collect::<Vec<_>>()
            }))
        }
    }

    #[test]
    fn export_budget_is_the_only_removed_argument() {
        let mut input = json!({"ids":["id"],"scopes":["scope"],"charBudget":1000.0});
        assert_eq!(take_budget(&mut input).unwrap(), 1000);
        assert_eq!(input, json!({"ids":["id"],"scopes":["scope"]}));
        assert_eq!(take_budget(&mut input).unwrap(), 64000);
        for budget in [
            json!(null),
            json!("1000"),
            json!(999),
            json!(256001),
            json!(1000.5),
        ] {
            assert_eq!(
                take_budget(&mut json!({"charBudget":budget}))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[tokio::test]
    async fn export_batches_ids_retries_payload_errors_and_preserves_scopes() {
        let ids = (1..=9)
            .map(|index| Value::String(format!("00000000-0000-4000-8000-{index:012x}")))
            .collect::<Vec<_>>();
        let scopes = json!(["00000000-0000-4000-8000-000000000001"]);
        let params = json!({"ids":ids,"scopes":scopes.clone()});
        let mut worker = FakeWorker {
            batches: Vec::new(),
        };
        let Ok(output) = collect(&params, None, 64000, &mut worker).await else {
            panic!("Worker export batching failed");
        };

        let batch_sizes = worker
            .batches
            .iter()
            .map(|batch| batch["ids"].as_array().unwrap().len())
            .collect::<Vec<_>>();
        assert_eq!(batch_sizes, [8, 4, 4, 1]);
        assert!(worker.batches.iter().all(|batch| batch["scopes"] == scopes));
        assert_eq!(output["truncated"], false);
        let markdown = output["markdown"].as_str().unwrap();
        assert_eq!(markdown.matches("## Memory").count(), 9);
        for id in 1..=9 {
            assert!(markdown.contains(&format!("body-{id}")));
        }
    }

    #[tokio::test]
    async fn export_does_not_bypass_the_worker_id_limit_when_batching() {
        let ids = (1..=101)
            .map(|index| Value::String(format!("00000000-0000-4000-8000-{index:012x}")))
            .collect::<Vec<_>>();
        let params = json!({"ids":ids});
        let mut worker = FakeWorker {
            batches: Vec::new(),
        };
        assert!(matches!(
            collect(&params, None, 64000, &mut worker).await,
            Err(ExportError::Worker(_))
        ));
        assert_eq!(worker.batches.len(), 1);
        assert_eq!(worker.batches[0]["ids"].as_array().unwrap().len(), 101);
    }
}

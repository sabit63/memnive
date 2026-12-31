//! File readers stay on a blocking thread. The async owner drops the authenticated
//! socket on cancellation, even if a reader is waiting for a database reply.
use super::{Client, Link, encode, error_reply, exchange, failure, operation, status};
use crate::{
    contract_validation::dashboard::Contract,
    dashboard_staging::Store,
    error::{DispatchError, DispatchResult},
    platform::PlatformPaths,
    worker::{
        WorkerResponse,
        dispatcher::{self, CoreDispatcher},
        relay::{self, HANDSHAKE, Stream},
    },
};
use memnive_core::Cancel;
use memnive_protocol::{
    contract,
    relay::{Admission, Handshake, ImportCounts, Transfer, TransferFrame, TransferReply},
};
use serde_json::{Value, json};
use std::{io, path::Path};
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, oneshot},
    time::timeout,
};

struct Pending {
    action: Transfer,
    reply: oneshot::Sender<TransferReply>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Progress {
    batches: usize,
    rows: usize,
    saved: usize,
}
impl Progress {
    pub(super) fn annotate(&self, reply: &mut WorkerResponse) {
        let values = &mut reply.value["error"]["data"]["values"];
        values["confirmedBatches"] = json!(self.batches);
        values["confirmedRows"] = json!(self.rows);
        values["confirmedSaved"] = json!(self.saved);
    }

    fn acknowledge(
        &mut self,
        expected: usize,
        counts: impl Iterator<Item = ImportCounts>,
    ) -> Option<()> {
        let mut rows = 0usize;
        let mut saved = 0usize;
        for c in counts {
            for n in [c.saved, c.duplicates, c.conflicts, c.invalid] {
                rows = rows.checked_add(n)?;
            }
            saved = saved.checked_add(c.saved)?;
        }
        if rows != expected {
            return None;
        }
        self.rows = self.rows.checked_add(rows)?;
        self.saved = self.saved.checked_add(saved)?;
        self.batches += 1;
        Some(())
    }

    fn record(&mut self, action: &Transfer, reply: &TransferReply) -> Option<()> {
        match (action, reply) {
            (Transfer::Import { rows, .. }, TransferReply::Imported { outcomes }) => self
                .acknowledge(
                    rows.len(),
                    std::iter::once(ImportCounts::from_outcomes(outcomes)),
                ),
            (Transfer::History { rows, .. }, TransferReply::Stored { counts }) => {
                self.acknowledge(rows.len(), counts.values().copied())
            }
            (Transfer::Register { .. }, TransferReply::Registered)
            | (Transfer::Export { .. }, TransferReply::Export { .. })
            | (Transfer::Environments { .. }, TransferReply::Environments { .. })
            | (
                Transfer::Inspect,
                TransferReply::Projects { .. }
                | TransferReply::Ready
                | TransferReply::Preview { .. },
            ) => Some(()),
            _ => None,
        }
    }
}

struct Stop(Cancel);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Download {
    store: Store,
    id: Option<String>,
}
impl Drop for Download {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            let _ = self.store.remove(id);
        }
    }
}

fn invalid() -> DispatchError {
    DispatchError::new("INVALID_ARGUMENT", -32602, "Invalid transfer parameters")
}
fn unavailable() -> DispatchError {
    failure(&status("unreachable"))
}

fn prepare(request: &Value) -> DispatchResult<Value> {
    let (method, original) = operation(request);
    let mut input = original.clone();
    let dashboard = request["method"] == "dashboard.admin.execute.v1";
    if !input.is_object() {
        return Err(invalid());
    }
    if dashboard {
        if input.get("roots").is_some() {
            return Err(invalid());
        }
        if method == "admin.data.export" {
            if input.get("destination").is_some()
                || request["params"]["transfer"]["kind"] != "export"
            {
                return Err(invalid());
            }
            input["destination"] = json!("terminal");
        }
    }
    dispatcher::validate_input(method, &input)?;
    let mut wire = request.clone();
    let params = if dashboard {
        &mut wire["params"]["input"]
    } else {
        &mut wire["params"]
    };
    for field in ["source", "destination", "directory"] {
        if let Some(path) = params[field].as_str() {
            if !Path::new(path).is_absolute() {
                return Err(invalid());
            }
            params[field] = json!("terminal");
        }
    }
    let fields = params.as_object_mut().ok_or_else(invalid)?;
    fields.remove("directory");
    fields.remove("roots");
    Ok(wire)
}

impl Link {
    pub(in crate::worker::relay) async fn transfer_stream(
        &mut self,
    ) -> io::Result<Box<dyn Stream>> {
        #[cfg(test)]
        if let Some(socket) = self.transfer_socket.take() {
            return Ok(socket);
        }
        self.open_transfer().await.map(|(stream, _)| stream)
    }

    pub(super) async fn open_transfer(&mut self) -> io::Result<(Box<dyn Stream>, uuid::Uuid)> {
        let upstream = &self.client.upstream;
        let mut stream = self.client.connect().await?;
        if !relay::compatible(&relay::negotiate(stream.as_mut()).await?) {
            return Err(relay::snapshot::channel::upstream_error(
                io::ErrorKind::Unsupported,
                relay::invalid(),
            ));
        }
        relay::send(
            &mut stream,
            &Handshake::Transfer {
                registration_id: upstream.registration_id.clone(),
                token: upstream.token.clone(),
                environment: self.client.environment.clone(),
            },
        )
        .await?;
        let Admission::Accepted { database_id } = relay::read(&mut stream, 4096).await? else {
            return Err(relay::snapshot::channel::upstream_error(
                io::ErrorKind::PermissionDenied,
                relay::invalid(),
            ));
        };
        let hello = self.hello.as_ref().ok_or_else(relay::invalid)?;
        let response = exchange(&mut stream, &hello.request, &encode(hello)?).await?;
        if response.closed
            || response.value["result"]["generation"].as_str() != self.generation.as_deref()
        {
            return Err(relay::invalid());
        }
        Ok((stream, database_id.parse().map_err(|_| relay::invalid())?))
    }

    pub(super) async fn transfer(&mut self, request: &Value) -> WorkerResponse {
        let wire = match prepare(request) {
            Ok(wire) => wire,
            Err(e) => return error_reply(request, e, false),
        };
        let (method, _) = operation(request);
        let _serial = if method.starts_with("admin.history.") {
            Some(self.client.history.clone().lock_owned().await)
        } else {
            None
        };
        let mut stream = match timeout(HANDSHAKE, self.transfer_stream()).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return error_reply(request, super::transfer_failure(&error), false),
            Err(_) => return error_reply(request, unavailable(), false),
        };
        let (tx, mut rx) = mpsc::channel(1);
        let cancel = Cancel::new();
        let _stop = Stop(cancel.clone());
        let client = self.client.clone();
        let local = request.clone();
        let mut task = tokio::task::spawn_blocking(move || run(&client, &local, &cancel, &tx));
        let mut progress = Progress::default();
        let mut result = loop {
            self.import = method.ends_with(".import").then_some(progress);
            let pending: Pending = tokio::select! {
                result = &mut task => {
                    match result {
                        Ok(Ok((value, mut download))) => {
                            download.id = None;
                            break WorkerResponse { value, closed: false };
                        }
                        Ok(Err(error)) => break error_reply(request, error, false),
                        Err(_) => break error_reply(request, DispatchError::internal(), false),
                    }
                }
                _ = stream.read_u8() => return self.connection_failure(request, false),
                Some(pending) = rx.recv() => pending,
            };
            let write = matches!(
                &pending.action,
                Transfer::Import { .. } | Transfer::History { .. } | Transfer::Register { .. }
            );
            let frame = TransferFrame {
                request: wire.clone(),
                generation: self.generation.clone().expect("established session"),
                action: pending.action,
            };
            let Ok(bytes) = encode(&frame) else {
                break error_reply(
                    request,
                    DispatchError::new(
                        "PAYLOAD_TOO_LARGE",
                        -32000,
                        "Import batch exceeds the relay frame limit",
                    ),
                    false,
                );
            };
            self.writing = write;
            let response = exchange(&mut stream, &wire, &bytes).await;
            drop(bytes);
            let value = match response {
                Ok(mut reply)
                    if !reply.closed
                        && reply.value["id"] == wire["id"]
                        && reply.value["jsonrpc"] == "2.0"
                        && reply.value.get("result").is_some() =>
                {
                    serde_json::from_value::<TransferReply>(reply.value["result"].take())
                        .ok()
                        .filter(|v| progress.record(&frame.action, v).is_some())
                }
                Ok(reply)
                    if contract::error_response().is_valid(&reply.value)
                        && reply.value["error"]["data"]["requestId"] == wire["requestId"] =>
                {
                    break reply;
                }
                _ => None,
            };
            let Some(value) = value else {
                return self.connection_failure(request, false);
            };
            self.writing = false;
            let _ = pending.reply.send(value);
        };
        if result.value.get("error").is_some() && method.ends_with(".import") {
            progress.annotate(&mut result);
        }
        result
    }
}

fn run(
    client: &Client,
    request: &Value,
    cancel: &Cancel,
    tx: &mpsc::Sender<Pending>,
) -> DispatchResult<(Value, Download)> {
    let paths =
        PlatformPaths::for_home(&client.home).map_err(DispatchError::internal_with_cause)?;
    let peer = client.environment.id.parse().map_err(|_| invalid())?;
    let (method, original) = operation(request);
    let dashboard = request["method"] == "dashboard.admin.execute.v1";
    let mut input = original.clone();
    let mut download = Download {
        store: Store {
            root: paths.root.join("run/dashboard"),
        },
        id: None,
    };
    if dashboard && method == "admin.data.export" {
        let (id, path) = download
            .store
            .reserve()
            .map_err(DispatchError::internal_with_cause)?;
        download.id = Some(id);
        input["destination"] = json!(path);
    }
    let value = dispatcher::transfer::run(&paths, peer, method, &input, cancel, &|action| {
        cancel.check()?;
        let (reply, rx) = oneshot::channel();
        tx.blocking_send(Pending { action, reply })
            .map_err(|_| unavailable())?;
        rx.blocking_recv().map_err(|_| unavailable())
    })?;
    let mut result = CoreDispatcher::operation_result(method, &value, &request["requestId"])?;
    if dashboard {
        result = json!({"schemaVersion":1,"operation":method,"result":result});
        if let Some(id) = &download.id {
            result["transfer"] = download
                .store
                .download(id)
                .map_err(DispatchError::internal_with_cause)?;
        }
        if !Contract::AdminResponse.valid(&result) {
            return Err(DispatchError::internal());
        }
    }
    cancel.check()?;
    Ok((
        json!({"jsonrpc":"2.0","id":request["id"],"result":result}),
        download,
    ))
}

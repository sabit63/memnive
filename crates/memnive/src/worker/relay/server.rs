use super::{
    HANDSHAKE, HEARTBEAT, REQUEST, Registry, Stream, compatible, invalid, negotiate, read, send,
};
use crate::{
    scope_host::Metadata,
    worker::{WorkerClient, WorkerConnection, WorkerResponse},
};
use memnive_protocol::{
    frame::MAX_JSON_PAYLOAD_BYTES,
    methods,
    relay::{Admission, CaptureRequest, Environment, Handshake, Hello, Operation, Reply},
};
use serde_json::Value;
use std::{
    future::poll_fn,
    io,
    sync::{Arc, Mutex},
    task::Poll,
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncReadExt,
    net::{TcpListener, TcpSocket},
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

pub(in crate::worker) struct Server {
    task: JoinHandle<()>,
    listener: Arc<Mutex<Option<TcpListener>>>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        // An aborted task may not be polled before the next Worker binds.
        self.listener.lock().expect("relay listener").take();
    }
}

impl Server {
    pub(in crate::worker) fn start(
        port: u16,
        mut client: WorkerClient,
        registry: Arc<Registry>,
    ) -> io::Result<Self> {
        // Idle TCP sessions must leave all local IPC slots available.
        client.connections = Arc::new(tokio::sync::Semaphore::new(64));
        let socket = TcpSocket::new_v4()?;
        // Allow immediate restarts after a session closed in TIME_WAIT.
        #[cfg(unix)]
        socket.set_reuseaddr(true)?;
        socket.bind((std::net::Ipv4Addr::UNSPECIFIED, port).into())?;
        let handle = client.runtime.clone().expect("Worker runtime");
        let _guard = handle.enter();
        let listener = Arc::new(Mutex::new(Some(socket.listen(128)?)));
        let incoming = listener.clone();
        let task = tokio::spawn(async move {
            let accept = || {
                poll_fn(|cx| {
                    incoming
                        .lock()
                        .expect("relay listener")
                        .as_ref()
                        .map_or(Poll::Pending, |socket| socket.poll_accept(cx))
                })
            };
            let mut peers = JoinSet::new();
            let mut cleanup = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = cleanup.tick() => registry.snapshots.expire(),
                    _ = peers.join_next(), if !peers.is_empty() => {},
                    next = accept() => match next {
                        Ok((stream, _)) if peers.len() < 128 => {
                            if super::configure(&stream).is_ok() {
                                peers.spawn(serve(stream, client.clone(), registry.clone()));
                            }
                        }
                        Ok(_) => {},
                        Err(_) => sleep(std::time::Duration::from_millis(100)).await,
                    },
                }
            }
        });
        Ok(Self { task, listener })
    }
}

enum Origin {
    Entry(Environment, bool),
    Worker(super::WorkerPeer),
    Snapshot(String),
}

async fn admit(
    stream: &mut impl Stream,
    registry: Arc<Registry>,
) -> io::Result<Option<(Origin, watch::Receiver<()>)>> {
    if !compatible(&negotiate(stream).await?) {
        return Ok(None);
    }
    let handshake: Handshake = read(stream, 4096).await?;
    let snapshot = matches!(handshake, Handshake::Snapshot { .. });
    let transfer = matches!(handshake, Handshake::Transfer { .. });
    let environment = match &handshake {
        Handshake::Snapshot { environment, .. }
        | Handshake::Transfer { environment, .. }
        | Handshake::Register { environment, .. }
        | Handshake::Worker { environment, .. }
        | Handshake::Authenticate { environment, .. } => environment,
    };
    if [&environment.name, &environment.os, &environment.os_version]
        .into_iter()
        .any(|s| s.trim().is_empty() || s.chars().count() > 64 || s.contains(char::is_control))
    {
        return Err(invalid());
    }
    let (reply, authenticated) = tokio::task::spawn_blocking(move || -> io::Result<_> {
        Ok(match handshake {
            Handshake::Register { environment, code } => (
                registry.register(&code, &environment, Instant::now())?,
                None,
            ),
            Handshake::Worker {
                environment,
                token,
                registration_id,
            } => match registry.authenticate(&registration_id, &token, &environment) {
                Some(signal) => (
                    Admission::Accepted {
                        database_id: registry.database_id()?.to_string(),
                    },
                    Some((
                        Origin::Worker(super::WorkerPeer {
                            revoked: signal.clone(),
                            registration: registration_id
                                .parse::<uuid::Uuid>()
                                .map_err(|_| invalid())?
                                .to_string(),
                            environment,
                        }),
                        signal,
                    )),
                ),
                None => (Admission::Rejected, None),
            },
            Handshake::Snapshot {
                environment,
                token,
                registration_id,
            }
            | Handshake::Transfer {
                environment,
                token,
                registration_id,
            }
            | Handshake::Authenticate {
                environment,
                token,
                registration_id,
            } => match registry.authenticate(&registration_id, &token, &environment) {
                Some(signal) => (
                    Admission::Accepted {
                        database_id: registry.database_id()?.to_string(),
                    },
                    Some((
                        if snapshot {
                            Origin::Snapshot(
                                registration_id
                                    .parse::<uuid::Uuid>()
                                    .map_err(|_| invalid())?
                                    .to_string(),
                            )
                        } else {
                            Origin::Entry(environment, transfer)
                        },
                        signal,
                    )),
                ),
                None => (Admission::Rejected, None),
            },
        })
    })
    .await??;
    send(stream, &reply).await?;
    Ok(authenticated)
}

pub(super) async fn serve(
    mut stream: impl Stream,
    client: WorkerClient,
    registry: Arc<Registry>,
) -> crate::Result<()> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE;
    let Some((environment, mut revoked)) = timeout(HANDSHAKE, admit(&mut stream, registry.clone()))
        .await
        .map_err(|_| invalid())??
    else {
        return Ok(());
    };
    let registration = revoked.clone();
    tokio::select! {
        biased;
        // A restore queues its reply before invalidating every registration.
        // Flush that ready response before observing the generation change.
        result = async {
            match environment {
                Origin::Entry(environment,transfer) => session(&mut stream,client,environment,registration,deadline,transfer).await,
                Origin::Snapshot(id) => super::snapshot::serve(&mut stream,&client,&registry,&id,registration).await,
                Origin::Worker(peer) => worker_session(&mut stream,client,peer).await,
            }
        } => result,
        _ = revoked.changed() => Ok(()),
    }
}

async fn worker_session(
    stream: &mut impl Stream,
    client: WorkerClient,
    peer: super::WorkerPeer,
) -> crate::Result<()> {
    let _permit = client
        .connections
        .clone()
        .try_acquire_owned()
        .map_err(|_| invalid())?;
    loop {
        let mut first = [0];
        if stream.read(&mut first).await? == 0 {
            return Ok(());
        }
        let received = Instant::now();
        timeout(REQUEST, async {
            let mut frame = first.as_slice().chain(&mut *stream);
            let request = read(&mut frame, MAX_JSON_PAYLOAD_BYTES).await?;
            // Both frames share the connection, registration and timeout. Never
            // enqueue a partial turn or accept an interleaved operation.
            let answer = if let CaptureRequest::PersonaPrompt { turn, .. } = &request {
                let CaptureRequest::PersonaReply {
                    turn: other,
                    text,
                    occurred_at,
                } = read(stream, MAX_JSON_PAYLOAD_BYTES).await?
                else {
                    return Err(invalid().into());
                };
                if turn != &other {
                    return Err(invalid().into());
                }
                Some(crate::capture::persona::Message { text, occurred_at })
            } else {
                None
            };
            let (reply, response) = tokio::sync::oneshot::channel();
            client.send(crate::worker::Command::Capture {
                received,
                _permit: client.permit().await?,
                peer: Box::new(peer.clone()),
                request: Box::new(request),
                answer,
                reply,
            })?;
            let result = response.await.map_err(|_| invalid())??;
            send(stream, &result).await?;
            Ok::<_, crate::RuntimeError>(())
        })
        .await
        .map_err(|_| invalid())??;
    }
}

async fn session(
    stream: &mut impl Stream,
    client: WorkerClient,
    environment: Environment,
    registration: watch::Receiver<()>,
    deadline: tokio::time::Instant,
    transfer: bool,
) -> crate::Result<()> {
    let mut connection = tokio::time::timeout_at(deadline, async {
        let hello: Hello = read(stream, MAX_JSON_PAYLOAD_BYTES).await?;
        if hello.request["method"] != "system.hello" {
            return Err(invalid().into());
        }
        let request_id = hello.request["requestId"].clone();
        let mut connection = client.connect().await?;
        let host = Metadata {
            path: hello.path,
            remote: hello.remote,
        };
        let response = connection
            .prepared(
                hello.request,
                memnive_core::Cancel::new(),
                Some(Ok(host)),
                super::Context::Peer(environment, registration),
            )
            .await?;
        let closed = response.closed;
        respond(stream, response, &request_id).await?;
        Ok::<_, crate::RuntimeError>((!closed).then_some(connection))
    })
    .await
    .map_err(|_| invalid())??;
    if let Some(connection) = connection.as_mut() {
        loop {
            // Idle sessions are legitimate. Bound partial frames once the first byte arrives.
            let mut first = [0];
            if stream.read(&mut first).await? == 0 {
                break;
            }
            let mut frame = first.as_slice().chain(&mut *stream);
            if transfer {
                let frame: memnive_protocol::relay::TransferFrame =
                    timeout(REQUEST, read(&mut frame, MAX_JSON_PAYLOAD_BYTES))
                        .await
                        .map_err(|_| invalid())??;
                if frame.request.get("credential").is_some()
                    || !methods::transfer(super::client::operation(&frame.request).0)
                {
                    return Err(invalid().into());
                }
                let context = super::Context::Transfer {
                    generation: frame.generation,
                    action: Box::new(frame.action),
                };
                if !dispatch(stream, connection, frame.request, context, HEARTBEAT).await? {
                    break;
                }
                continue;
            }
            let frame: Operation = timeout(REQUEST, read(&mut frame, MAX_JSON_PAYLOAD_BYTES))
                .await
                .map_err(|_| invalid())??;
            if !allowed(&frame.request) {
                break;
            }
            if !execute(stream, connection, frame).await? {
                break;
            }
        }
    }
    Ok(())
}

fn allowed(request: &Value) -> bool {
    let method = request["method"].as_str().unwrap_or_default();
    let (inner, input) = super::client::operation(request);
    request.get("credential").is_none()
        && methods::relay_enabled(inner)
        && (method == inner || crate::dashboard_protocol::is_admin_operation(inner))
        && !methods::transfer(inner)
        && (inner != "admin.worker.logs" || input.get("work").is_some())
}

async fn respond(
    stream: &mut impl Stream,
    response: WorkerResponse,
    request_id: &Value,
) -> io::Result<()> {
    let WorkerResponse { value, closed } = response;
    let id = value["id"].clone();
    match send(stream, &Reply::Response { value, closed }).await {
        // Encoding fails before the first byte, so the stream is still aligned.
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            let value = crate::worker::ipc_server::oversized(&id, Some(request_id));
            send(stream, &Reply::Response { value, closed }).await
        }
        result => result,
    }
}

async fn execute(
    stream: &mut impl Stream,
    connection: &mut WorkerConnection,
    frame: Operation,
) -> crate::Result<bool> {
    execute_with_heartbeat(stream, connection, frame, HEARTBEAT).await
}

async fn execute_with_heartbeat(
    stream: &mut impl Stream,
    connection: &mut WorkerConnection,
    frame: Operation,
    heartbeat: Duration,
) -> crate::Result<bool> {
    let Operation {
        request,
        time_zone,
        persona_enabled,
    } = frame;
    let requires_zone = request["method"]
        .as_str()
        .is_some_and(methods::relay_requires_time_zone);
    match (requires_zone, time_zone.as_deref()) {
        (true, Some(zone))
            if !zone.is_empty() && zone.len() <= 64 && !zone.contains(char::is_control) => {}
        (false, None) => {}
        _ => return Err(invalid().into()),
    }
    dispatch(
        stream,
        connection,
        request,
        super::Context::Operation {
            time_zone,
            persona_enabled,
        },
        heartbeat,
    )
    .await
}

async fn dispatch(
    stream: &mut impl Stream,
    connection: &mut WorkerConnection,
    request: Value,
    context: super::Context,
    heartbeat: Duration,
) -> crate::Result<bool> {
    let long = methods::waits_without_deadline(super::client::operation(&request).0);
    let request_id = request["requestId"].clone();
    let work = connection.prepared(request, memnive_core::Cancel::new(), None, context);
    let mut byte = [0];
    tokio::pin!(work);
    let response = loop {
        tokio::select! {
            // The relay is sequential. EOF or another frame abandons this request.
            _ = stream.read(&mut byte) => return Ok(false),
            result = &mut work => break result?,
            _ = sleep(heartbeat), if long => {
                timeout(HEARTBEAT, send(stream, &Reply::Alive)).await.map_err(|_| invalid())??;
            }
            _ = sleep(REQUEST), if !long => return Err(invalid().into()),
        }
    };
    let closed = response.closed;
    timeout(REQUEST, respond(stream, response, &request_id))
        .await
        .map_err(|_| invalid())??;
    Ok(!closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Command;
    use serde_json::json;
    use std::sync::mpsc;
    use uuid::Uuid;

    #[test]
    fn tcp_rejects_host_only_methods_and_credentials() {
        for method in [
            "capture.save",
            "capture.forget",
            "capture.policy",
            "admin.worker.stop",
            "admin.integration.list",
            "admin.data.export",
            "admin.data.import",
            "dashboard.admin.execute.v1",
        ] {
            assert!(!allowed(&json!({"method":method})));
        }
        for method in ["persona.direction.show", "persona.direction.update"] {
            assert!(allowed(&json!({"method":method})));
        }
        assert!(allowed(&json!({"method":"admin.persona.inventory"})));
        assert!(allowed(
            &json!({"method":"dashboard.admin.execute.v1","params":{"operation":"admin.persona.inventory"}})
        ));
        for operation in [
            "admin.remote.code",
            "admin.remote.devices",
            "admin.remote.revoke",
            "persona.context",
            "admin.persona.direction.show",
            "admin.persona.direction.update",
            "admin.persona.icon.update",
            "admin.persona.create",
            "admin.persona.fork",
            "admin.persona.discard",
            "admin.persona.embedding",
            "admin.persona.work-boundary",
            "admin.persona.export",
            "admin.persona.conversations",
            "admin.persona.evidence",
            "admin.persona.history",
            "admin.persona.memories",
            "admin.persona.memory",
            "admin.persona.seed",
            "admin.persona.state",
            "admin.persona.inspect",
            "admin.persona.usage.intervals",
            "admin.persona.usage.show",
            "admin.persona.learning",
            "admin.persona.belief.delete",
            "admin.persona.delete",
            "admin.persona.recover",
            "admin.persona.select",
        ] {
            assert!(!allowed(&json!({"method":operation})));
            assert!(!allowed(
                &json!({"method":"dashboard.admin.execute.v1","params":{"operation":operation}})
            ));
        }
        assert!(!allowed(
            &json!({"method":"admin.provider.test","credential":{}})
        ));
    }

    #[tokio::test]
    async fn oversized_replies_report_the_limit_and_keep_the_connection() {
        let (mut local, mut remote) = tokio::io::duplex(4096);
        let request_id = json!(Uuid::now_v7());
        let body = "x".repeat(MAX_JSON_PAYLOAD_BYTES);
        let response = WorkerResponse {
            value: json!({"id":7,"result":body}),
            closed: false,
        };
        respond(&mut remote, response, &request_id).await.unwrap();
        let Reply::Response { value, closed } = read(&mut local, 4096).await.unwrap() else {
            panic!("response")
        };
        assert!(!closed);
        assert_eq!(value["id"], 7);
        assert_eq!(value["error"]["data"]["code"], "PAYLOAD_TOO_LARGE");
        assert_eq!(value["error"]["data"]["requestId"], request_id);
    }

    #[tokio::test]
    async fn disconnect_cancels_in_flight_dispatch() {
        let (sender, commands) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let mut connection = client.connect().await.unwrap();
        let (local, mut remote) = tokio::io::duplex(4096);
        let request = json!({"jsonrpc":"2.0","method":"memory.find","params":{"words":"asteroid"},"id":1,"requestId":Uuid::now_v7()});
        let mut work = Box::pin(execute(
            &mut remote,
            &mut connection,
            Operation {
                persona_enabled: false,
                request,
                time_zone: None,
            },
        ));
        tokio::select! {
            biased;
            result=&mut work=>panic!("unexpected response {result:?}"),
            ()=std::future::ready(())=>{}
        }
        assert!(matches!(commands.try_recv().unwrap(), Command::Open { .. }));
        let Command::Request {
            cancel,
            reply: _reply,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("pending request")
        };
        assert!(!cancel.is_cancelled());
        drop(local);
        assert!(!timeout(HANDSHAKE, work).await.unwrap().unwrap());
        assert!(cancel.is_cancelled());
    }

    #[tokio::test]
    async fn long_requests_signal_liveness_while_dispatch_is_blocked() {
        let heartbeat = Duration::from_millis(100);
        let (sender, commands) = mpsc::channel();
        let client = WorkerClient::new(sender);
        let mut connection = client.connect().await.unwrap();
        let (mut local, mut remote) = tokio::io::duplex(4096);
        let task = tokio::spawn(async move {
            let frame = Operation {
                persona_enabled: false,
                time_zone: None,
                request: json!({"jsonrpc":"2.0","method":"dashboard.admin.execute.v1","params":{"operation":"admin.backup.create"},"id":1,"requestId":Uuid::now_v7()}),
            };
            execute_with_heartbeat(&mut remote, &mut connection, frame, heartbeat).await
        });
        let signal: Reply = timeout(heartbeat + Duration::from_secs(3), read(&mut local, 4096))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(signal, Reply::Alive));
        assert!(matches!(commands.try_recv().unwrap(), Command::Open { .. }));
        let Command::Request { reply, .. } = commands.try_recv().unwrap() else {
            panic!("pending request")
        };
        reply
            .send(Ok(WorkerResponse {
                value: json!({"id":1}),
                closed: false,
            }))
            .unwrap();
        assert!(task.await.unwrap().unwrap());
        let (value, closed) = loop {
            match read(&mut local, 4096).await.unwrap() {
                Reply::Alive => continue,
                Reply::Response { value, closed } => break (value, closed),
            }
        };
        assert_eq!(value, json!({"id": 1}));
        assert!(!closed);
    }
}

use super::*;

// Drive a deferred reply for dispatcher tests that own their CoreDispatcher directly.
// The caller services the same database commands as the Worker loop.
pub(in crate::worker) fn run_deferred(
    dispatcher: &CoreDispatcher<'_>,
    mut operation: BackgroundRequest,
    response: WorkerResponse,
    request: &Value,
    cancel: Cancel,
    read_settings: Option<crate::worker::dispatcher::history::ReadSettings>,
) -> Value {
    if let Some(read_settings) = read_settings {
        let BackgroundRequest::History(plan) = &mut operation else {
            panic!("a settings reader requires a history operation");
        };
        plan.read_settings = read_settings;
    }
    let (send, commands) = mpsc::channel();
    std::thread::scope(|scope| {
        let task = scope.spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let client = WorkerClient::new(send);
                let (reply, receive) = oneshot::channel();
                BackgroundTasks::default().spawn(
                    &client,
                    operation,
                    cancel,
                    PendingReply::new(response, request, reply, client.permit().await.unwrap()),
                );
                receive.await.unwrap().unwrap().value
            })
        });
        for command in commands {
            let Command::HistoryDatabase(request) = command else {
                panic!("expected a history database request");
            };
            request.execute(dispatcher);
        }
        task.join().unwrap()
    })
}

pub(in crate::worker) async fn run_disconnected_embedding(
    operation: BackgroundRequest,
    response: WorkerResponse,
    request: &Value,
) -> Value {
    let (send, commands) = mpsc::channel();
    let client = WorkerClient::new(send);
    let (reply, receive) = oneshot::channel();
    let mut tasks = BackgroundTasks::default();
    tasks.spawn(
        &client,
        operation,
        Cancel::new(),
        PendingReply::new(response, request, reply, client.permit().await.unwrap()),
    );
    // The current-thread runtime cannot poll the job before this first await.
    assert_eq!(tasks.active_count(), 1);
    assert_eq!(tasks.handover_active_count(), 0);
    drop(commands);
    receive.await.unwrap().unwrap().value
}

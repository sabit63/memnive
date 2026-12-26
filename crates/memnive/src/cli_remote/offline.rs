use super::{
    Error, PlatformPaths, Result, Store, Value, WorkerSettings, cli_setup, drain, remaining,
    review, switch,
};
use crate::cli_args::Offline;

pub(super) async fn run(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    args: Offline,
) -> Result<Value> {
    if !old.is_client() {
        return Err(Error::state("Already offline."));
    }
    let download = if args.download || args.no_download {
        args.download
    } else if args.confirm.interactive() {
        match cli_setup::ask(
            "Download the upstream database? (yes/no/cancel)",
            None,
            &["yes", "no", "cancel"],
        )?
        .as_str()
        {
            "yes" => true,
            "no" => false,
            _ => return Err(Error::cancelled()),
        }
    } else {
        return Err(Error::usage(
            "Specify --download or --no-download and --yes.",
        ));
    };
    if !args.confirm.interactive() && !args.confirm.yes {
        return Err(Error::usage("Use --yes to confirm the change."));
    }
    if download {
        return download_database(paths, old, args.confirm).await;
    }
    let store = Store::for_home(&paths.home)?;
    let snapshot = drain(&paths.home, &store).await?;
    let count = remaining(snapshot.pending);
    if !snapshot.pending.empty() && !args.keep_pending && !args.confirm.interactive() {
        return Err(Error::state(format!(
            "{count}. Use --keep-pending to send them the next time you go online."
        )));
    }
    review(
        args.confirm,
        &format!(
            "Keep {count}, including pending persona conversations and cancellations, for the next online session and use the existing local database without downloading memories?"
        ),
    )?;
    switch(paths, old, Some(&old.offline()), &store, &snapshot, false).await
}

async fn download_database(
    paths: &PlatformPaths,
    old: &WorkerSettings,
    confirm: super::Confirm,
) -> Result<Value> {
    use memnive::Download;
    let cancel = memnive_core::Cancel::new();
    let mut download = Download::plan(paths, old, cancel.clone())
        .await
        .map_err(|e| Error::state(format!("Cannot start the download. Still online: {e}")))?;
    let warning = format!(
        "{} local memories have not been uploaded. Replace the local database and Scope permissions after making a pre-restore backup?",
        download.unuploaded
    );
    if !confirm.interactive() {
        eprintln!(
            "{} local memories have not been uploaded. Backing up the local database and Scope permissions before replacement.",
            download.unuploaded
        );
    }
    if let Err(e) = review(confirm, &warning) {
        download.discard().await;
        return Err(e);
    }
    let flag = cancel.clone();
    let signal = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            flag.cancel();
        }
    });
    let result = async {
        let store = Store::for_home(&paths.home)?;
        let snapshot = drain(&paths.home, &store).await?;
        transfer(paths, &mut download, &store, &snapshot)
            .await
            .map_err(TransferError::into_cli)
    }
    .await;
    signal.abort();
    let cancelled = cancel.is_cancelled() && WorkerSettings::read(paths)?.as_ref() == Some(old);
    if result.is_ok() || cancelled || !download.resumable() {
        download.discard().await;
    }
    if cancelled {
        return Err(Error::cancelled());
    }
    result
}

pub(super) enum TransferError {
    Pending(super::Pending),
    Interrupted(std::io::Error),
    Current(std::io::Error),
    Switch(super::SwitchError, Option<std::io::ErrorKind>),
    Failed(Error),
}

impl From<Error> for TransferError {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

impl TransferError {
    fn into_cli(self) -> Error {
        match self {
            Self::Pending(pending) => Error::state(format!(
                "Cannot download with {}. Retry after delivery.",
                remaining(pending)
            )),
            Self::Interrupted(e) => Error::state(format!(
                "Download interrupted. Still online. Retry memnive remote offline --download: {e}"
            )),
            Self::Current(e) => e.into(),
            Self::Switch(error, _) => error.into_cli(),
            Self::Failed(error) => error,
        }
    }
}

pub(super) async fn transfer(
    paths: &PlatformPaths,
    download: &mut memnive::Download,
    store: &Store,
    snapshot: &super::Switch,
) -> std::result::Result<Value, TransferError> {
    if !snapshot.pending.empty() {
        return Err(TransferError::Pending(snapshot.pending));
    }
    for _ in 0..4 {
        download
            .receive()
            .await
            .map_err(TransferError::Interrupted)?;
        let (lease, _) = super::stopped_worker(&paths.home).await?;
        match download.current().await {
            Ok(true) => {
                let next = download.offline();
                let changed = download.install(&lease, store, snapshot);
                let kind = changed.as_ref().err().map(std::io::Error::kind);
                let mut result = super::finish_switch(paths, Some(&next), Some(lease), changed)
                    .await
                    .map_err(|error| TransferError::Switch(error, kind))?;
                if let Some(id) = download.backup_id {
                    result["preRestoreBackupId"] = serde_json::json!(id);
                }
                return Ok(result);
            }
            stale => {
                super::launch(paths, lease).await?;
                stale.map_err(TransferError::Current)?;
            }
        }
    }
    Err(Error::state("Upstream data changed repeatedly. Retry the download.").into())
}

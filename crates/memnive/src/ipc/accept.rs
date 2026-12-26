use super::{LocalListener, ServerStream};
use std::{future::Future, io, time::Duration};
use tokio::time::Instant;

pub(crate) trait Acceptor {
    type Stream;
    fn accept(&mut self) -> impl Future<Output = io::Result<Self::Stream>> + Send;
}
impl Acceptor for LocalListener {
    type Stream = ServerStream;
    async fn accept(&mut self) -> io::Result<Self::Stream> {
        self.accept_stream().await
    }
}
pub(crate) async fn accept_with_retry<L: Acceptor>(
    listener: &mut L,
    retry_at: &mut Instant,
) -> L::Stream {
    loop {
        tokio::time::sleep_until(*retry_at).await;
        match listener.accept().await {
            Ok(stream) => return stream,
            // Keep the backoff even when another select branch cancels this future.
            Err(_) => *retry_at = Instant::now() + Duration::from_millis(100),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use tokio::sync::oneshot;

    struct TestListener {
        errors: VecDeque<io::Error>,
        attempts: usize,
    }
    impl Acceptor for TestListener {
        type Stream = usize;
        async fn accept(&mut self) -> io::Result<Self::Stream> {
            self.attempts += 1;
            self.errors.pop_front().map_or(Ok(42), Err)
        }
    }

    #[tokio::test]
    async fn accept_recovers_after_errors() {
        let mut listener = TestListener {
            errors: [io::Error::from(io::ErrorKind::ConnectionAborted)].into(),
            attempts: 0,
        };
        let mut retry_at = Instant::now();
        let started = tokio::time::Instant::now();
        let accepted = tokio::time::timeout(
            Duration::from_secs(3),
            accept_with_retry(&mut listener, &mut retry_at),
        )
        .await
        .expect("accept must recover");
        assert_eq!(accepted, 42);
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn accept_backoff_allows_shutdown() {
        let (stop, stopped) = oneshot::channel::<()>();
        let mut listener = TestListener {
            errors: [io::Error::from(io::ErrorKind::WouldBlock)].into(),
            attempts: 0,
        };
        let mut retry_at = Instant::now();
        // A completed peer can cancel the accept branch before shutdown.
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                accept_with_retry(&mut listener, &mut retry_at),
            )
            .await
            .is_err()
        );
        let accepting = accept_with_retry(&mut listener, &mut retry_at);
        tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                drop(stop);
            },
            async {
                tokio::select! {
                    biased;
                    _ = stopped => {},
                    _ = accepting => panic!("listener stopped before shutdown"),
                }
            },
        );
        assert_eq!(
            listener.attempts, 1,
            "accept errors must back off without spinning"
        );
    }
}

use std::{os::fd::AsFd, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixStream},
    sync::{oneshot, Semaphore},
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout, Instant},
};

const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RELAY_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_ACTIVE_CONNECTIONS: usize = 64;

pub(crate) struct BoundRelay {
    listener: TcpListener,
    unix_socket: PathBuf,
    reservation: std::net::TcpListener,
}

impl BoundRelay {
    pub(crate) async fn bind(address: &str, unix_socket: PathBuf) -> Result<Self, String> {
        let listener = TcpListener::bind(address)
            .await
            .map_err(|error| format!("failed to reserve privileged controller relay: {error}"))?;
        let reservation =
            std::net::TcpListener::from(listener.as_fd().try_clone_to_owned().map_err(
                |error| format!("failed to retain controller port reservation: {error}"),
            )?);
        Ok(Self {
            listener,
            unix_socket,
            reservation,
        })
    }

    pub(crate) fn start(self) -> RelayHandle {
        let (shutdown, receiver) = oneshot::channel();
        let task = tokio::spawn(run(self.listener, self.unix_socket, receiver));
        RelayHandle {
            shutdown: Some(shutdown),
            task: Some(task),
            reservation: Some(self.reservation),
        }
    }
}

pub(crate) struct RelayHandle {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), String>>>,
    reservation: Option<std::net::TcpListener>,
}

impl RelayHandle {
    pub(crate) async fn stop(mut self) -> Result<(), String> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let result = match self.task.take() {
            Some(task) => task
                .await
                .map_err(|error| format!("controller relay task failed: {error}"))?,
            None => Ok(()),
        };
        self.reservation.take();
        result
    }

    pub(crate) async fn wait(&mut self) -> Result<(), String> {
        let task = self
            .task
            .as_mut()
            .ok_or_else(|| "controller relay task is unavailable".to_string())?;
        let joined = task.await;
        self.task.take();
        match joined {
            Ok(Ok(())) => Err("controller relay exited unexpectedly".into()),
            Ok(Err(error)) => Err(error),
            Err(error) => Err(format!("controller relay task failed: {error}")),
        }
    }

    #[cfg(test)]
    pub(crate) fn abort_task(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.reservation.take();
    }
}

async fn run(
    listener: TcpListener,
    unix_socket: PathBuf,
    mut shutdown: oneshot::Receiver<()>,
) -> Result<(), String> {
    run_with_limits(
        listener,
        unix_socket,
        &mut shutdown,
        MAX_ACTIVE_CONNECTIONS,
        RELAY_IDLE_TIMEOUT,
    )
    .await
}

async fn run_with_limits(
    listener: TcpListener,
    unix_socket: PathBuf,
    shutdown: &mut oneshot::Receiver<()>,
    max_connections: usize,
    idle_timeout: Duration,
) -> Result<(), String> {
    let mut connections = JoinSet::new();
    let permits = Arc::new(Semaphore::new(max_connections));
    loop {
        tokio::select! {
            _ = &mut *shutdown => break,
            accepted = listener.accept() => {
                let (tcp, _) = accepted.map_err(|error| format!("controller relay accept failed: {error}"))?;
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    drop(tcp);
                    continue;
                };
                let unix_socket = unix_socket.clone();
                connections.spawn(async move {
                    let _permit = permit;
                    let mut unix = timeout(RELAY_CONNECT_TIMEOUT, UnixStream::connect(&unix_socket))
                        .await
                        .map_err(|_| "private controller connection timed out".to_string())?
                        .map_err(|error| format!("private controller connection failed: {error}"))?;
                    relay_connection(tcp, &mut unix, idle_timeout).await
                });
            }
            completed = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = completed {
                    log::warn!("controller relay connection task failed: {error}");
                }
            }
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    Ok(())
}

async fn relay_connection(
    mut tcp: TcpStream,
    unix: &mut UnixStream,
    idle_timeout: Duration,
) -> Result<(), String> {
    let mut tcp_open = true;
    let mut unix_open = true;
    let mut tcp_buffer = [0_u8; 16 * 1024];
    let mut unix_buffer = [0_u8; 16 * 1024];
    let idle = sleep(idle_timeout);
    tokio::pin!(idle);

    while tcp_open || unix_open {
        tokio::select! {
            bytes = tcp.read(&mut tcp_buffer), if tcp_open => {
                let bytes = bytes.map_err(|error| format!("controller relay TCP read failed: {error}"))?;
                if bytes == 0 {
                    tcp_open = false;
                    unix.shutdown().await
                        .map_err(|error| format!("controller relay Unix shutdown failed: {error}"))?;
                } else {
                    unix.write_all(&tcp_buffer[..bytes]).await
                        .map_err(|error| format!("controller relay Unix write failed: {error}"))?;
                    idle.as_mut().reset(Instant::now() + idle_timeout);
                }
            }
            bytes = unix.read(&mut unix_buffer), if unix_open => {
                let bytes = bytes.map_err(|error| format!("controller relay Unix read failed: {error}"))?;
                if bytes == 0 {
                    unix_open = false;
                    tcp.shutdown().await
                        .map_err(|error| format!("controller relay TCP shutdown failed: {error}"))?;
                } else {
                    tcp.write_all(&unix_buffer[..bytes]).await
                        .map_err(|error| format!("controller relay TCP write failed: {error}"))?;
                    idle.as_mut().reset(Instant::now() + idle_timeout);
                }
            }
            _ = &mut idle => return Err("controller relay connection idle timeout".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixListener,
        sync::oneshot,
        time::timeout,
    };

    #[tokio::test]
    async fn reserves_tcp_port_and_relays_to_private_unix_socket() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("controller.sock");
        let unix = UnixListener::bind(&socket).unwrap();
        let bound = BoundRelay::bind("127.0.0.1:0", socket).await.unwrap();
        let address = bound.listener.local_addr().unwrap();
        let relay = bound.start();
        let server = tokio::spawn(async move {
            let (mut stream, _) = unix.accept().await.unwrap();
            let mut bytes = [0_u8; 4];
            stream.read_exact(&mut bytes).await.unwrap();
            stream.write_all(&bytes).await.unwrap();
        });
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0_u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");
        relay.stop().await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn closes_an_idle_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let (mut private, _private_peer) = UnixStream::pair().unwrap();

        let relay = tokio::spawn(async move {
            relay_connection(server, &mut private, Duration::from_millis(30)).await
        });
        let error = timeout(Duration::from_secs(1), relay)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error, "controller relay connection idle timeout");
        drop(client);
    }

    #[tokio::test]
    async fn rejects_connections_above_the_fixed_limit() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("controller.sock");
        let unix = UnixListener::bind(&socket).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
        let relay = tokio::spawn(async move {
            run_with_limits(
                listener,
                socket,
                &mut shutdown_rx,
                1,
                Duration::from_secs(5),
            )
            .await
        });

        let mut first = TcpStream::connect(address).await.unwrap();
        first.write_all(b"x").await.unwrap();
        let (mut private, _) = unix.accept().await.unwrap();
        let mut byte = [0_u8; 1];
        private.read_exact(&mut byte).await.unwrap();

        let mut rejected = TcpStream::connect(address).await.unwrap();
        let closed = timeout(Duration::from_secs(1), rejected.read(&mut byte))
            .await
            .expect("over-limit connection was not closed");
        match closed {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) => {}
            other => panic!("unexpected over-limit read result: {other:?}"),
        }

        let _ = shutdown_tx.send(());
        relay.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn crashed_task_keeps_port_reserved_until_supervisor_releases_handle() {
        let root = tempfile::tempdir().unwrap();
        let socket = root.path().join("controller.sock");
        let _unix = UnixListener::bind(&socket).unwrap();
        let bound = BoundRelay::bind("127.0.0.1:0", socket).await.unwrap();
        let address = bound.listener.local_addr().unwrap();
        let mut relay = bound.start();

        relay.abort_task();
        let error = relay.wait().await.unwrap_err();
        assert!(error.contains("controller relay task failed"));
        assert!(
            TcpListener::bind(address).await.is_err(),
            "relay task crash released the supervisor port reservation"
        );

        relay.stop().await.unwrap();
        TcpListener::bind(address)
            .await
            .expect("relay handle release did not free the public port");
    }
}

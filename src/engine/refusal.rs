//! Reports a refused connection as soon as the server refuses it.
//!
//! Connection pools retry a refused connection until their deadline. The user then waits for the
//! whole deadline and only learns that it passed, which makes a wrong port look like a slow server.
use std::{future::pending, io::ErrorKind, time::Duration};

use anyhow::{Error, Result};
use tokio::{net::TcpStream, time::sleep};

use crate::i18n::tf;

/// How long the connection may take before the port is checked separately.
const CHECK_DELAY: Duration = Duration::from_millis(300);

/// Waits for `connect`, and fails early when `host` refuses connections to `port`.
///
/// Every other problem is left to `connect`, which knows more about it.
pub(super) async fn or_refused<T, E: Into<Error>>(
    host: &str,
    port: u16,
    connect: impl Future<Output = Result<T, E>>,
) -> Result<T> {
    tokio::select! {
        biased;
        result = connect => result.map_err(Into::into),
        error = refused(host, port) => Err(error),
    }
}

/// Resolves only if the server refuses a connection.
async fn refused(host: &str, port: u16) -> Error {
    sleep(CHECK_DELAY).await;
    match TcpStream::connect((host, port)).await {
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            Error::from(error).context(tf!(
                "{host}:{port} 拒绝了连接，请检查主机、端口以及数据库是否已启动",
                "{host}:{port} refused the connection. Check the host, the port and that the \
                 database is running"
            ))
        }
        _ => pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::{future::pending, time::Duration};

    use anyhow::Result;
    use tokio::{net::TcpListener, time::timeout};

    use super::or_refused;

    #[tokio::test]
    async fn test_should_report_a_refused_connection_before_the_deadline() -> Result<()> {
        // The listener is dropped here, so nothing accepts connections on the port.
        let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
        let waiting = or_refused("127.0.0.1", port, pending::<Result<()>>());
        let error = timeout(Duration::from_secs(5), waiting).await?.unwrap_err();
        assert!(error.to_string().contains(&port.to_string()));
        Ok(())
    }

    #[tokio::test]
    async fn test_should_wait_for_a_server_that_accepts() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let waiting = or_refused("127.0.0.1", port, pending::<Result<()>>());
        assert!(timeout(Duration::from_secs(1), waiting).await.is_err());
        Ok(())
    }
}

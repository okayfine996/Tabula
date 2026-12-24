//! Batches read as a stream of events, and cancellation of a running batch.
use std::{borrow::Cow, fmt};

use futures_util::{
    io::{AsyncRead, AsyncWrite},
    stream::{BoxStream, TryStreamExt},
};

use crate::{
    tds::{
        codec::{BatchRequest, PacketHeader, TokenRow},
        stream::{ReceivedToken, TokenStream},
    },
    Client, Column, SqlReadBytes,
};

/// One event of a running batch.
#[derive(Debug)]
#[non_exhaustive]
pub enum BatchItem {
    /// A result set starts.
    Columns(Vec<Column>),
    /// A row of the current result set.
    Row(TokenRow<'static>),
    /// A statement ended.
    Done {
        /// The row count, unless the statement has none or `NOCOUNT` is on.
        rows: Option<u64>,
        /// The statement ran inside a procedure, function or trigger.
        nested: bool,
    },
    /// Output of `PRINT`, `DBCC`, `BACKUP` and similar commands.
    Message {
        /// The message number. `PRINT` uses 0.
        number: u32,
        /// The text.
        text: String,
    },
}

/// The events of a batch. Server errors are returned after the last event.
pub struct BatchStream<'a> {
    tokens: BoxStream<'a, crate::Result<ReceivedToken>>,
}

impl fmt::Debug for BatchStream<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchStream").finish_non_exhaustive()
    }
}

impl BatchStream<'_> {
    /// Reads the next event.
    pub async fn next(&mut self) -> crate::Result<Option<BatchItem>> {
        while let Some(token) = self.tokens.try_next().await? {
            return Ok(Some(match token {
                ReceivedToken::NewResultset(meta) => BatchItem::Columns(meta.columns().collect()),
                ReceivedToken::Row(row) => BatchItem::Row(row),
                ReceivedToken::Done(done) | ReceivedToken::DoneProc(done) => BatchItem::Done {
                    rows: done.count(),
                    nested: false,
                },
                ReceivedToken::DoneInProc(done) => BatchItem::Done {
                    rows: done.count(),
                    nested: true,
                },
                ReceivedToken::Info(info) => BatchItem::Message {
                    number: info.number,
                    text: info.message,
                },
                _ => continue,
            }));
        }
        Ok(None)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Client<S> {
    /// Sends a batch without `sp_executesql`, so that temporary tables, `SET` options and
    /// transactions stay in the session.
    ///
    /// If the returned stream or this future is dropped early, call [`cancel`](Self::cancel)
    /// before using the client again.
    pub async fn batch<'a>(
        &'a mut self,
        sql: impl Into<Cow<'_, str>>,
    ) -> crate::Result<BatchStream<'a>> {
        self.connection.flush_stream().await?;
        let request = BatchRequest::new(sql, self.connection.context().transaction_descriptor());
        let id = self.connection.context_mut().next_packet_id();
        self.connection
            .send(PacketHeader::batch(id), request)
            .await?;
        Ok(BatchStream {
            tokens: TokenStream::new(&mut self.connection).try_unfold(),
        })
    }

    /// Stops the running batch with an attention signal and discards its results.
    ///
    /// The session and its open transaction remain usable. After an error, the caller must drop
    /// the client.
    pub async fn cancel(&mut self) -> crate::Result<()> {
        self.connection.attention().await
    }

    /// Whether the session has an open transaction, as reported by the server.
    pub fn in_transaction(&self) -> bool {
        self.connection.context().transaction_descriptor() != [0; 8]
    }
}

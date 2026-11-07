use std::{net::SocketAddr, time::Instant};

use yichen_interconnect::{PinnedServerCertificate, binary_data::{BinaryChunkResponse, BinaryDataClient,
    BinaryDataError, BinaryDataLimits, BinaryRangeRequest}};

/// One original binary client and its pump runtime for the whole transfer turn.
/// The runtime is retained by the native owner after an unfinished close.
pub(crate) struct ByteChannel {
    runtime: tokio::runtime::Runtime,
    client: BinaryDataClient,
}

impl ByteChannel {
    pub(crate) fn connect(peer: SocketAddr, pinned: &PinnedServerCertificate, deadline: Instant)
        -> Result<Self, BinaryDataError> {
        let remaining = deadline.checked_duration_since(Instant::now()).filter(|value| !value.is_zero())
            .ok_or(BinaryDataError::Timeout)?;
        let mut limits = BinaryDataLimits::default();
        limits.handshake_timeout = limits.handshake_timeout.min(remaining);
        let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(1).enable_all().build()
            .map_err(|_| BinaryDataError::Unavailable)?;
        let client = runtime.block_on(async {
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),
                BinaryDataClient::connect(peer, pinned, limits))
                .await.map_err(|_| BinaryDataError::Timeout)?
        })?;
        Ok(Self { runtime, client })
    }

    pub(crate) fn download(&self, ticket: &str, range: &BinaryRangeRequest, deadline: Instant)
        -> Result<BinaryChunkResponse, BinaryDataError> {
        self.runtime.block_on(async {
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), self.client.download(ticket, range))
                .await.map_err(|_| BinaryDataError::Timeout)?
        })
    }

    pub(crate) fn upload(&self, ticket: &str, range: &BinaryRangeRequest, bytes: &[u8],
        sha256: &str, deadline: Instant) -> Result<String, BinaryDataError> {
        self.runtime.block_on(async {
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline),
                self.client.upload(ticket, range, bytes, sha256))
                .await.map_err(|_| BinaryDataError::Timeout)?
        })
    }

    pub(crate) fn close_until(&mut self, deadline: Instant) -> bool {
        self.runtime.block_on(self.client.close_until(tokio::time::Instant::from_std(deadline))).is_ok()
    }
}

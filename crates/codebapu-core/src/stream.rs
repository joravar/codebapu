use futures::{Stream, StreamExt, TryStreamExt};
use tokio::io::AsyncBufReadExt;
use tokio_stream::wrappers::LinesStream;
use tokio_util::io::StreamReader;

use crate::ProviderError;

/// Fails with the status and body when the server did not answer 2xx.
pub async fn check_status(resp: reqwest::Response) -> Result<reqwest::Response, ProviderError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(ProviderError::Status { status: status.as_u16(), body })
}

/// Splits a streaming HTTP body into lines.
pub fn lines(resp: reqwest::Response) -> impl Stream<Item = Result<String, ProviderError>> + Send {
    let bytes = resp.bytes_stream().map_err(std::io::Error::other);
    LinesStream::new(StreamReader::new(bytes).lines()).map(|r| r.map_err(ProviderError::from))
}

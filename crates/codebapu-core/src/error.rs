#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("could not reach the model server: {0}")]
    Http(#[from] reqwest::Error),
    #[error("stream read failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("unexpected response from the model server: {0}")]
    Json(#[from] serde_json::Error),
    #[error("model server returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("model server error: {0}")]
    Api(String),
    #[error("invalid configuration: {0}")]
    Config(String),
}

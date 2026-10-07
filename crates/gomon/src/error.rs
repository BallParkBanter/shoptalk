//! Errors for the gomon client.

#[derive(Debug, thiserror::Error)]
pub enum GomonError {
    /// The Mattermost side: the `ru.corp.comms` plugin's REST routes.
    #[error("mattermost: {0}")]
    Api(#[from] mattermost_api::Error),

    /// The media API answered with `{"error":{"code","message"}}`.
    ///
    /// `code` is what callers branch on (`invalid_transition`, `forbidden`,
    /// `not_found`, …); `message` is written for developers, often in English.
    #[error("media api {status} {code}: {message}")]
    Media {
        status: u16,
        code: String,
        message: String,
    },

    /// Transport failure talking to the media API (DNS, TLS, connect).
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),

    #[error("webrtc: {0}")]
    WebRtc(#[from] webrtc::Error),

    #[error("signal websocket: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),

    #[error("protobuf: {0}")]
    Decode(#[from] prost::DecodeError),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    /// The server said something the protocol does not allow.
    #[error("protocol: {0}")]
    Protocol(String),

    #[error("timed out waiting for {0}")]
    Timeout(&'static str),

    /// The signal connection went away.
    #[error("disconnected: {0}")]
    Disconnected(String),
}

impl GomonError {
    /// The media API's error code, if this is a media API error.
    pub fn code(&self) -> Option<&str> {
        match self {
            GomonError::Media { code, .. } => Some(code),
            _ => None,
        }
    }

    /// The HTTP status of a media API error.
    pub fn status(&self) -> Option<u16> {
        match self {
            GomonError::Media { status, .. } => Some(*status),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, GomonError>;

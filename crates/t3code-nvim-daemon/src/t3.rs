//! Making T3 clients: the server's origin and the saved token, read fresh each time (T3's
//! port changes when it restarts; `login` replaces the token).
use std::path::PathBuf;
use t3code_nvim_mcp::{T3Error, R, T3};

/// Builds [`T3`] clients for the daemon's workers and ops.
#[derive(Clone, Debug)]
pub struct Factory {
    /// A fixed origin, or `None` for T3's `server-runtime.json`.
    pub server_url: Option<String>,
    /// The token file.
    pub token_file: PathBuf,
}

impl Factory {
    /// The saved token, or `""`.
    pub fn token(&self) -> String {
        std::fs::read_to_string(&self.token_file).map(|s| s.trim().to_string()).unwrap_or_default()
    }

    /// The server's origin.
    pub fn origin(&self) -> R<String> {
        match &self.server_url {
            Some(u) => Ok(u.trim_end_matches('/').to_string()),
            None => t3code_nvim_mcp::server_origin().map(|o| o.trim_end_matches('/').to_string()),
        }
    }

    /// A client with this token.
    pub fn client_with(&self, token: String) -> R<T3> {
        Ok(T3::connect(self.origin()? + "/mcp", token))
    }

    /// A client with the saved token.
    pub fn client(&self) -> R<T3> {
        self.client_with(self.token())
    }

    /// Save a new token (mode 600).
    pub fn save_token(&self, token: &str) -> R<()> {
        crate::store::write_atomic(&self.token_file, format!("{token}\n").as_bytes())
            .map_err(|e| T3Error::Local(format!("saving the token to {}: {e}", self.token_file.display())))
    }
}

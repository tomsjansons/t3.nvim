//! t3code-nvim's side effects around sending to a thread, behind two seams:
//!
//! - [`Uploads`]: T3's own attachments (prepare, POST the bytes, send with attachments), for
//!   threads on this machine. [`T3Uploads`] implements it over any `T3Api`.
//! - [`RemoteFiles`]: copying files to, and fetching them from, a linked machine.
//!   [`SshRemoteFiles`] does it over SSH with a shared connection.
//!
//! Plus the [`ImageMap`] (`~/.cache/t3code-nvim/images.json`) that remembers which local images went
//! with what t3code-nvim sent, and [`send_with_files`], the orchestration over all three.
pub mod complete;
pub mod files;
pub mod images;
pub mod proc;
pub mod remote;
pub mod send;
pub mod uploads;

pub use files::{expand_user, FileSpec, Kind, Prepared};
pub use images::{remote_cache_path, text_key, ImageMap};
pub use remote::{check_host, output_of, sh_command, shell_quote, ssh_host, RemoteFiles, SshRemoteFiles, MAX_FETCH};
pub use send::{launch_with_files, send_with_files, stage_files, SendCtx, Staged};
pub use uploads::{PreparedUpload, T3Uploads, Uploads};

#[cfg(test)]
mod tests;

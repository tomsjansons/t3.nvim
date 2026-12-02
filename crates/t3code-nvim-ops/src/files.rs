//! Files to send: where they are, what they're called, and whether T3 treats them as images.
use std::path::{Path, PathBuf};
use t3code_nvim_mcp::{T3Error, R};
use t3code_nvim_model::Get;
use t3code_nvim_proto::FileRef;

/// A file to send, as a client names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSpec {
    /// Its path (`~/` is expanded).
    pub path: String,
    /// The name to send it as, when not the file's own.
    pub name: Option<String>,
}

impl FileSpec {
    /// From the bridge's `{"path", "name"?}` objects.
    pub fn from_value(v: &serde_json::Value) -> FileSpec {
        FileSpec { path: v.st("path").to_string(), name: v.s("name").map(String::from) }
    }

    /// From a protocol file entry; `None` for inline bytes (`data_b64`), which the daemon
    /// spools to a file first.
    // the daemon (t3code-nvim-daemon `ops::spool`) writes `FileRef::Data` to a file and sends that path
    pub fn from_ref(f: &FileRef) -> Option<FileSpec> {
        match f {
            FileRef::Path { path, name } => Some(FileSpec { path: path.clone(), name: name.clone() }),
            FileRef::Data { .. } => None,
        }
    }
}

/// How T3 shows an attachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// PNG, JPEG, GIF or WebP.
    Image,
    /// Anything else.
    File,
}

impl Kind {
    /// T3's name for it (`"image"` / `"file"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::File => "file",
        }
    }
}

/// A file checked and typed, ready to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The local file.
    pub path: PathBuf,
    /// The name it's sent as.
    pub name: String,
    /// Its MIME type (from the extension).
    pub mime: String,
    /// Image or file.
    pub kind: Kind,
}

/// `~/x` → `$HOME/x`.
pub fn expand_user(p: &str) -> PathBuf {
    let home = t3code_nvim_mcp::paths::home;
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// Check each file exists and type it.
pub fn prepare(files: &[FileSpec]) -> R<Vec<Prepared>> {
    files.iter().map(prepare_one).collect()
}

fn prepare_one(f: &FileSpec) -> R<Prepared> {
    let path = expand_user(&f.path);
    if !path.is_file() {
        return Err(T3Error::NotFound(format!("no such file: {}", path.display())));
    }
    let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mime = mime_guess::from_path(&path).first().map(|m| m.essence_str().to_string());
    let mime = mime.unwrap_or_else(|| "application/octet-stream".into());
    let kind = if ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&mime.as_str()) {
        Kind::Image
    } else {
        Kind::File
    };
    Ok(Prepared { path, name: f.name.clone().unwrap_or(fname), mime, kind })
}

/// The lower-cased extension with its dot (`".png"`), or `""`.
pub fn suffix_lower(p: &str) -> String {
    Path::new(p).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
}

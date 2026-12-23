// Read boundary for Gmail attachments and path boundary helpers for attachment downloads.
//
// createDraft and updateDraft read local files and mail them, on behalf of an
// agent that routinely reads untrusted content (inbox messages, Docs, web
// pages). Unconstrained, one injected instruction turns them into an
// exfiltration channel for ~/.ssh or ~/.aws. Reads are confined to directories
// the operator lists in GMAIL_ATTACHMENT_ROOTS, and attachments are refused
// outright while it is unset.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use futures_util::future::try_join_all;
use regex::Regex;

use crate::config::is_remote_mode;
use crate::error::{ToolError, ToolResult};

// Gmail refuses messages over 25 MB. Base64 grows a file by 4/3 and the CRLF
// every 76 characters adds another 2.6%, so 18,000,000 raw bytes encode to
// about 24.63 MB: under the limit whether Gmail counts in MB or MiB.
pub const ATTACHMENT_BYTE_LIMIT: usize = 18_000_000;

#[derive(Debug, Clone)]
pub struct AttachmentFile {
    pub filename: String,
    pub content: Vec<u8>,
}

/// Platform path list delimiter (`:` on Unix, `;` on Windows).
pub fn path_list_delimiter() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

/// Returns true if `child` is equal to `parent` or resides inside `parent`.
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

/// Lexically resolves a path against the current working directory, collapsing
/// `.` and `..` segments without touching the filesystem.
pub fn resolve_path(target: &Path) -> PathBuf {
    let abs = if target.is_absolute() {
        target.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(target)
    };

    let mut normalized = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                }
            }
            Component::Normal(seg) => normalized.push(seg),
        }
    }
    normalized
}

/// Resolves symlinks on `target` if it exists; falls back to lexical resolution.
pub fn canonicalize_or_resolve(target: &Path) -> PathBuf {
    match std::fs::canonicalize(target) {
        Ok(p) => p,
        Err(_) => resolve_path(target),
    }
}

/// Canonicalizes a path that may not exist yet: resolves symlinks on the
/// deepest existing ancestor, then re-appends the remaining non-existent tail.
pub fn canonicalize_allowing_missing(target: &Path) -> PathBuf {
    let absolute = resolve_path(target);
    let mut current = absolute.as_path();
    let mut missing_tail: Vec<OsString> = Vec::new();

    while !current.exists() {
        if let Some(name) = current.file_name() {
            missing_tail.push(name.to_os_string());
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent,
            _ => break,
        }
    }

    let real_ancestor = match std::fs::canonicalize(current) {
        Ok(p) => p,
        Err(_) => return absolute,
    };

    let mut result = real_ancestor;
    for seg in missing_tail.into_iter().rev() {
        result.push(seg);
    }
    resolve_path(&result)
}

/// Resolves `save_path` and returns an error if it escapes all allowed roots.
pub fn ensure_within_download_roots(
    save_path: &Path,
    roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let resolved = resolve_path(save_path);
    let real_target = canonicalize_allowing_missing(&resolved);
    let real_roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| canonicalize_allowing_missing(r))
        .collect();

    if !real_roots.iter().any(|root| is_inside(&real_target, root)) {
        let formatted_roots = real_roots
            .iter()
            .map(|r| format!("\"{}\"", r.display()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "savePath must stay inside the allowed download directory. \
             \"{}\" resolves to \"{}\", which is outside {}. \
             Pass a path inside that directory, or set GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS to allow another one.",
            save_path.display(),
            real_target.display(),
            formatted_roots
        ));
    }

    Ok(resolved)
}

pub fn windows_device_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(\..*)?$")
            .unwrap()
    })
}

pub fn windows_config_file_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(desktop\.ini|autorun\.inf)$").unwrap())
}

fn invisible_char_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Cf}\p{Zl}\p{Zp}]").unwrap())
}

fn short_name_shape_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([^.]{1,8})(\.[^.]{1,3})?$").unwrap())
}

fn tilde_digits_end_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"~\d+$").unwrap())
}

/// Whether a name has the shape of a Windows 8.3 short name (`GIT~1`,
/// `PROGRA~1`, `REPORT~1.PDF`): a base of at most 8 characters ending in `~N`,
/// and an extension of at most 3.
pub fn looks_like_short_name(segment: &str) -> bool {
    let Some(caps) = short_name_shape_regex().captures(segment) else {
        return false;
    };
    caps.get(1)
        .is_some_and(|m| tilde_digits_end_regex().is_match(m.as_str()))
}

fn segment_problem(segment: &str, is_windows: bool) -> Option<&'static str> {
    if invisible_char_regex().is_match(segment) {
        return Some("contains an invisible character");
    }
    if segment.starts_with('.') {
        return Some("is hidden (starts with \".\")");
    }
    if windows_config_file_regex().is_match(segment) {
        return Some("is a file Windows Explorer reads as configuration");
    }
    if is_windows {
        if segment.contains(':') {
            return Some("names an alternate data stream");
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Some("ends in a dot or space, which Windows drops");
        }
        if looks_like_short_name(segment) {
            return Some("looks like an 8.3 short name");
        }
        if windows_device_regex().is_match(segment) {
            return Some("is a Windows device name");
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeSegment {
    pub segment: String,
    pub problem: &'static str,
}

/// First unsafe path segment below the deepest matching root, or `None`.
pub fn unsafe_segment_below_root(
    save_path: &Path,
    roots: &[PathBuf],
    is_windows: bool,
) -> Option<UnsafeSegment> {
    let literal_target = resolve_path(save_path);
    let real_target = canonicalize_allowing_missing(&literal_target);

    let deepest = |target: &Path, candidates: &[PathBuf]| -> Option<PathBuf> {
        candidates
            .iter()
            .filter(|r| is_inside(target, r))
            .max_by_key(|r| r.as_os_str().len())
            .cloned()
    };

    let real_roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| canonicalize_allowing_missing(r))
        .collect();
    let real_root = deepest(&real_target, &real_roots)?;

    let literal_roots: Vec<PathBuf> = roots.iter().map(|r| resolve_path(r)).collect();
    let literal_root = deepest(&literal_target, &literal_roots);

    let mut tails: Vec<PathBuf> = Vec::new();
    if let Ok(tail) = real_target.strip_prefix(&real_root) {
        tails.push(tail.to_path_buf());
    }
    if let Some(lr) = literal_root
        && let Ok(tail) = literal_target.strip_prefix(&lr)
    {
        tails.push(tail.to_path_buf());
    }

    for tail in tails {
        for comp in tail.components() {
            if let Component::Normal(seg) = comp {
                let seg_str = seg.to_string_lossy();
                if let Some(problem) = segment_problem(&seg_str, is_windows) {
                    return Some(UnsafeSegment {
                        segment: seg_str.into_owned(),
                        problem,
                    });
                }
            }
        }
    }

    None
}

/// Parses `GMAIL_ATTACHMENT_ROOTS`: absolute directories, delimited by `:` (`;` on
/// Windows), that attachments may be read from. Returns them canonicalized, so a
/// root behind a symlink (macOS `/tmp` -> `/private/tmp`) still compares.
pub fn parse_attachment_roots(value: Option<&str>, is_remote: bool) -> ToolResult<Vec<PathBuf>> {
    if is_remote || is_remote_mode() {
        // In remote mode a path names a file on the shared server, not the caller's machine.
        return Err(ToolError::user(
            "Attachments are not available when the server runs in httpStream mode.",
        ));
    }

    let env_val;
    let raw = match value {
        Some(v) => v,
        None => {
            env_val = std::env::var("GMAIL_ATTACHMENT_ROOTS").unwrap_or_default();
            &env_val
        }
    };

    let entries: Vec<&str> = raw
        .split(path_list_delimiter())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if entries.is_empty() {
        return Err(ToolError::user(
            "Attachments are disabled because GMAIL_ATTACHMENT_ROOTS is not set. Set it in the MCP \
             server env to the absolute directories attachments may be read from, delimited by \":\" \
             (\";\" on Windows).",
        ));
    }

    let home = dirs::home_dir()
        .map(|h| canonicalize_or_resolve(&h))
        .unwrap_or_else(|| PathBuf::from("/"));

    let mut roots = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry_path = Path::new(entry);
        if !entry_path.is_absolute() {
            return Err(ToolError::user(format!(
                "GMAIL_ATTACHMENT_ROOTS entries must be absolute paths, got \"{entry}\"."
            )));
        }
        let root = canonicalize_or_resolve(entry_path);
        if is_inside(&home, &root) {
            return Err(ToolError::user(format!(
                "GMAIL_ATTACHMENT_ROOTS entry \"{entry}\" contains the home directory, which would expose \
                 SSH keys and cloud credentials. List a folder that holds only files meant to be sent."
            )));
        }
        roots.push(root);
    }

    Ok(roots)
}

#[cfg(unix)]
pub(crate) const fn o_nofollow_flag() -> i32 {
    #[cfg(all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "riscv32"
        )
    ))]
    {
        0x20000
    }
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    {
        0x10000
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        0x0100
    }
    #[cfg(not(any(
        all(
            target_os = "linux",
            any(
                target_arch = "x86_64",
                target_arch = "x86",
                target_arch = "riscv64",
                target_arch = "riscv32",
                target_arch = "aarch64",
                target_arch = "arm"
            )
        ),
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        0
    }
}

struct CheckedFile {
    file_path: String,
    real_path: PathBuf,
    size: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    dev: u64,
}

/// Checks every path against the roots and the size cap, then reads them.
/// Nothing is read until all paths pass, so a rejected set costs no file reads.
///
/// Comparison happens after realpath, which rejects `../` traversal and
/// symlinks that point out of a root alike.
pub async fn load_attachments(
    file_paths: &[String],
    roots: &[PathBuf],
) -> ToolResult<Vec<AttachmentFile>> {
    let mut checked: Vec<CheckedFile> = Vec::with_capacity(file_paths.len());
    let formatted_roots = roots
        .iter()
        .map(|r| format!("\"{}\"", r.display()))
        .collect::<Vec<_>>()
        .join(", ");

    for file_path in file_paths {
        if !Path::new(file_path).is_absolute() {
            return Err(ToolError::user(format!(
                "Attachment paths must be absolute, got \"{file_path}\"."
            )));
        }

        // One message for missing, unreadable, and outside-the-roots alike, without
        // the resolved path: anything more tells an injected prompt whether
        // ~/.ssh/id_ed25519 exists or where a symlink leads.
        let not_found = || {
            ToolError::user(format!(
                "Attachment \"{file_path}\" was not found inside GMAIL_ATTACHMENT_ROOTS ({formatted_roots})."
            ))
        };

        let real_path = match tokio::fs::canonicalize(file_path).await {
            Ok(p) => p,
            Err(_) => return Err(not_found()),
        };
        if !roots.iter().any(|root| is_inside(&real_path, root)) {
            return Err(not_found());
        }

        // Checked before open(): opening a FIFO blocks until a writer shows up.
        let meta = tokio::fs::metadata(&real_path)
            .await
            .map_err(|_| not_found())?;
        if !meta.is_file() {
            return Err(ToolError::user(format!(
                "Attachment \"{file_path}\" is not a regular file."
            )));
        }

        #[cfg(unix)]
        let (ino, dev) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ino(), meta.dev())
        };

        checked.push(CheckedFile {
            file_path: file_path.clone(),
            real_path,
            size: meta.len(),
            #[cfg(unix)]
            ino,
            #[cfg(unix)]
            dev,
        });
    }

    let total: u64 = checked
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.size));
    if total > ATTACHMENT_BYTE_LIMIT as u64 {
        return Err(ToolError::user(format!(
            "Attachments total {total} bytes, over the {ATTACHMENT_BYTE_LIMIT}-byte limit per \
             message (Gmail refuses messages over 25 MB once base64 encoded)."
        )));
    }

    let futures = checked.into_iter().map(|entry| async move {
        tokio::task::spawn_blocking(move || read_checked_attachment(entry))
            .await
            .map_err(|e| ToolError::user(format!("Failed to read attachment: {e}")))?
    });

    try_join_all(futures).await
}

fn read_checked_attachment(entry: CheckedFile) -> ToolResult<AttachmentFile> {
    use std::io::Read;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(o_nofollow_flag());
    }

    let mut file = opts.open(&entry.real_path).map_err(|e| {
        ToolError::user(format!(
            "Failed to open attachment \"{}\": {e}",
            entry.file_path
        ))
    })?;

    let opened = file.metadata().map_err(|e| {
        ToolError::user(format!(
            "Failed to stat attachment \"{}\": {e}",
            entry.file_path
        ))
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.ino() != entry.ino || opened.dev() != entry.dev {
            return Err(ToolError::user(format!(
                "Attachment \"{}\" changed while it was being read.",
                entry.file_path
            )));
        }
    }

    if !opened.is_file() {
        return Err(ToolError::user(format!(
            "Attachment \"{}\" changed while it was being read.",
            entry.file_path
        )));
    }

    let mut content = Vec::with_capacity(entry.size as usize);
    file.read_to_end(&mut content).map_err(|e| {
        ToolError::user(format!(
            "Failed to read attachment \"{}\": {e}",
            entry.file_path
        ))
    })?;

    if content.len() as u64 != entry.size {
        return Err(ToolError::user(format!(
            "Attachment \"{}\" changed while it was being read.",
            entry.file_path
        )));
    }

    let filename = Path::new(&entry.file_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.file_path.clone());

    Ok(AttachmentFile { filename, content })
}

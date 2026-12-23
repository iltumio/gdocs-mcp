//! Path boundary for `downloadFile`'s `savePath`.
//!
//! `downloadFile` runs on behalf of an AI agent that routinely reads untrusted
//! content (Drive documents, exported text). Both `fileId` and `savePath` are
//! therefore attacker-influenceable through indirect prompt injection, and in
//! local stdio mode `savePath` reaches the filesystem directly — an arbitrary
//! file write primitive (CWE-22 / CWE-73) if unconstrained.
//!
//! This enforces an allowed-roots boundary, resolves symlinks so a symlinked
//! directory cannot be used to escape, allows configuring roots via
//! `GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS`, and checks for unsafe path segments below
//! the root (hidden files/dirs, invisible Unicode chars, Windows config/device/8.3 names).

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsafeSegment {
    pub segment: String,
    pub problem: &'static str,
}

fn path_delimiter() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

/// Lexically normalizes a path without touching the filesystem.
/// Resolves `.` and `..` components cleanly.
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {
                    // Cannot ascend above root
                }
                _ => out.push(".."),
            },
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolves `target` against `base` (equivalent to Node's `path.resolve(base, target)`).
pub fn resolve_against(base: &Path, target: &Path) -> PathBuf {
    if target.is_absolute() {
        lexical_normalize(target)
    } else {
        lexical_normalize(&base.join(target))
    }
}

fn resolve_from_cwd(target: &Path) -> PathBuf {
    if target.is_absolute() {
        lexical_normalize(target)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        resolve_against(&cwd, target)
    }
}

/// Parses `GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS`: a platform-delimited list of
/// directories that `downloadFile` may write to. Defaults to `cwd`.
pub fn parse_download_roots(value: Option<&str>, cwd: &Path) -> Vec<PathBuf> {
    let env_val;
    let raw = match value {
        Some(v) => v,
        None => {
            env_val = std::env::var("GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS").unwrap_or_default();
            &env_val
        }
    };

    let entries: Vec<PathBuf> = raw
        .split(path_delimiter())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|entry| resolve_against(cwd, Path::new(entry)))
        .collect();

    if entries.is_empty() {
        vec![lexical_normalize(cwd)]
    } else {
        entries
    }
}

fn is_inside(child: &Path, parent: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

/// Deepest ancestor of `target` that exists on disk, as a literal path.
fn nearest_existing_ancestor(target: &Path) -> PathBuf {
    let mut current = target.to_path_buf();
    loop {
        if current.exists() {
            return current;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return current,
        }
    }
}

/// Canonicalizes a path that may not exist yet: resolves symlinks as far as the
/// filesystem allows, then re-appends the portion that has still to be created.
fn canonicalize_allow_missing(target: &Path) -> PathBuf {
    let absolute = resolve_from_cwd(target);
    let ancestor = nearest_existing_ancestor(&absolute);
    let real_ancestor = match fs::canonicalize(&ancestor) {
        Ok(p) => p,
        Err(_) => return absolute,
    };
    match absolute.strip_prefix(&ancestor) {
        Ok(tail) if !tail.as_os_str().is_empty() => lexical_normalize(&real_ancestor.join(tail)),
        _ => real_ancestor,
    }
}

/// Resolves `save_path` and returns an error if it would write outside `roots`.
///
/// Comparison happens after symlinks are resolved on both sides, rejecting
/// `../` traversal and symlinked-directory escapes alike.
pub fn ensure_within_download_roots(
    save_path: &Path,
    roots: &[PathBuf],
) -> Result<PathBuf, String> {
    let resolved = resolve_from_cwd(save_path);
    let real_target = canonicalize_allow_missing(&resolved);
    let real_roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| canonicalize_allow_missing(r))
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

fn windows_device_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(\..*)?$")
            .unwrap()
    })
}

fn windows_config_file_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(desktop\.ini|autorun\.inf)$").unwrap())
}

fn invisible_char_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\p{Cf}\p{Zl}\p{Zp}]").unwrap())
}

fn short_name_regex() -> &'static Regex {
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
    if let Some(caps) = short_name_regex().captures(segment)
        && let Some(base) = caps.get(1)
    {
        return tilde_digits_end_regex().is_match(base.as_str());
    }
    false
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

/// First unsafe path segment below the deepest matching root, or `None`.
///
/// Segments of the root itself are not checked, so a root may live inside a
/// hidden folder. The deepest root wins regardless of order.
pub fn unsafe_segment_below_root(
    save_path: &Path,
    roots: &[PathBuf],
    is_windows: bool,
) -> Option<UnsafeSegment> {
    let literal_target = resolve_from_cwd(save_path);
    let real_target = canonicalize_allow_missing(&literal_target);

    let deepest = |target: &Path, candidates: &[PathBuf]| -> Option<PathBuf> {
        candidates
            .iter()
            .filter(|r| is_inside(target, r))
            .max_by_key(|r| r.as_os_str().len())
            .cloned()
    };

    let real_roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| canonicalize_allow_missing(r))
        .collect();
    let real_root = deepest(&real_target, &real_roots)?;

    let literal_roots: Vec<PathBuf> = roots.iter().map(|r| resolve_from_cwd(r)).collect();
    let literal_root = deepest(&literal_target, &literal_roots);

    let mut tails = Vec::new();
    if let Ok(tail) = real_target.strip_prefix(&real_root) {
        tails.push(tail.to_path_buf());
    }
    if let Some(ref lr) = literal_root
        && let Ok(tail) = literal_target.strip_prefix(lr)
    {
        tails.push(tail.to_path_buf());
    }

    for tail in tails {
        for comp in tail.components() {
            if let Component::Normal(os_seg) = comp {
                let segment = os_seg.to_string_lossy();
                if let Some(problem) = segment_problem(&segment, is_windows) {
                    return Some(UnsafeSegment {
                        segment: segment.into_owned(),
                        problem,
                    });
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_roots_defaults_and_splits() {
        let cwd = Path::new("/tmp/example");
        assert_eq!(
            parse_download_roots(Some(""), cwd),
            vec![PathBuf::from("/tmp/example")]
        );
        let delim = path_delimiter();
        let combined = format!("downloads{delim}/var/data");
        assert_eq!(
            parse_download_roots(Some(&combined), cwd),
            vec![
                PathBuf::from("/tmp/example/downloads"),
                PathBuf::from("/var/data"),
            ]
        );
        let blanks = format!("  {delim} {delim} ");
        assert_eq!(
            parse_download_roots(Some(&blanks), cwd),
            vec![PathBuf::from("/tmp/example")]
        );
    }

    #[test]
    fn ensure_within_roots_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("workdir");
        let outside = base.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let plain = root.join("report.md");
        assert_eq!(
            ensure_within_download_roots(&plain, std::slice::from_ref(&root)).unwrap(),
            plain
        );

        let nested = root.join("nested").join("deeper").join("report.md");
        assert_eq!(
            ensure_within_download_roots(&nested, std::slice::from_ref(&root)).unwrap(),
            nested
        );

        let traversal = root.join("..").join("outside").join("evil.sh");
        let err =
            ensure_within_download_roots(&traversal, std::slice::from_ref(&root)).unwrap_err();
        assert!(err.contains("outside"));
        assert!(err.contains("GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS"));

        #[cfg(unix)]
        {
            let link = root.join("link");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let escaped = link.join("evil.sh");
            assert!(ensure_within_download_roots(&escaped, std::slice::from_ref(&root)).is_err());
        }

        let allowed_second = outside.join("report.md");
        assert_eq!(
            ensure_within_download_roots(&allowed_second, &[root.clone(), outside.clone()])
                .unwrap(),
            allowed_second
        );
    }

    #[test]
    fn unsafe_segments_checks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();

        assert!(
            unsafe_segment_below_root(&root.join("report.pdf"), std::slice::from_ref(&root), false)
                .is_none()
        );
        assert!(
            unsafe_segment_below_root(
                &root.join("sub/dir/report.pdf"),
                std::slice::from_ref(&root),
                false
            )
            .is_none()
        );
        assert_eq!(
            unsafe_segment_below_root(
                &root.join(".git/hooks/pre-commit"),
                std::slice::from_ref(&root),
                false
            )
            .unwrap()
            .segment,
            ".git"
        );
        assert_eq!(
            unsafe_segment_below_root(
                &root.join("\u{200c}.git/config"),
                std::slice::from_ref(&root),
                false
            )
            .unwrap()
            .segment,
            "\u{200c}.git"
        );
        assert_eq!(
            unsafe_segment_below_root(
                &root.join("photos/desktop.ini"),
                std::slice::from_ref(&root),
                false
            )
            .unwrap()
            .segment,
            "desktop.ini"
        );
        assert_eq!(
            unsafe_segment_below_root(
                &root.join("GIT~1/hooks/pre-commit"),
                std::slice::from_ref(&root),
                true
            )
            .unwrap()
            .segment,
            "GIT~1"
        );
        assert!(
            unsafe_segment_below_root(
                &root.join("GIT~1/hooks/pre-commit"),
                std::slice::from_ref(&root),
                false
            )
            .is_none()
        );
        assert!(
            unsafe_segment_below_root(
                &root.join("backup~2024.zip"),
                std::slice::from_ref(&root),
                true
            )
            .is_none()
        );

        let hidden_root = root.join(".cache");
        assert!(
            unsafe_segment_below_root(
                &hidden_root.join("x.pdf"),
                std::slice::from_ref(&hidden_root),
                false
            )
            .is_none()
        );
        assert!(
            unsafe_segment_below_root(
                &hidden_root.join("x.pdf"),
                &[root.clone(), hidden_root.clone()],
                false
            )
            .is_none()
        );
    }
}

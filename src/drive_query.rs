/// Escapes a string for safe interpolation into Google Drive API query strings.
/// Backslashes must be escaped first, then single quotes (order matters).
pub fn escape_drive_query(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_backslash_and_single_quote() {
        assert_eq!(escape_drive_query("a'b\\c"), "a\\'b\\\\c");
        assert_eq!(escape_drive_query("foo\\'bar"), "foo\\\\\\'bar");
    }
}

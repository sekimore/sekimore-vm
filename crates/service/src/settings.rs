//! What is said of a mistake in the person's settings file.

/// The line of the byte `at`, from 1.
pub fn line(text: &str, at: usize) -> usize {
    let before = text.bytes().take(at);
    before.filter(|b| *b == b'\n').count() + 1
}

/// In one line, without the lines of the file that toml would show: there can be a password in them.
pub fn mistake(text: &str, e: &toml::de::Error) -> String {
    let at = e.span().map_or(0, |s| s.start);
    format!("line {}: {}", line(text, at), e.message().trim_end())
}

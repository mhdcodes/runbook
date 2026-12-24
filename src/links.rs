//! Only http: and https: links leave the app, opened in the system browser. Everything else,
//! including relative links and file:, is ignored.

pub fn external_url(href: &str) -> Option<String> {
    // No base URL: a relative link is an error instead of resolving against something.
    let url = url::Url::parse(href).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::external_url;

    #[test]
    fn allows_http_and_https() {
        for href in ["https://example.com/a?b#c", "http://localhost:8080/"] {
            assert_eq!(external_url(href).as_deref(), Some(href));
        }
    }

    #[test]
    fn ignores_everything_else() {
        for href in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@b.c",
            "other.md",
            "./other.md",
            "/etc/passwd",
            "//example.com",
            "#heading",
            "",
        ] {
            assert_eq!(external_url(href), None, "{href}");
        }
    }
}

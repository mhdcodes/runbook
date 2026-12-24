//! The start of a shell's startup output, as plain text, for the "Shell didn't start" notice.

use std::sync::LazyLock;

use fancy_regex::Regex;

const MAX_LINES: usize = 10;

pub fn startup_excerpt(output: &str) -> String {
    /// CSI sequences (colours, cursor moves), OSC sequences (titles), and other two-byte
    /// escapes.
    static ESCAPES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\x1b\[[0-?]*[ -/]*[@-~]",
            r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)?",
            r"|\x1b[@-Z\\-_]"
        ))
        .expect("a valid pattern")
    });
    let text = ESCAPES.replace_all(output, "").replace("\r\n", "\n");
    let lines: Vec<&str> = text
        .split('\n')
        // A bare \r returns to the start of the line: what follows overwrites it.
        .map(|line| line.rsplit('\r').next().unwrap_or_default().trim_end())
        .skip_while(|line| line.is_empty())
        .take(MAX_LINES)
        .collect();
    lines.join("\n").trim_end_matches('\n').to_owned()
}

#[cfg(test)]
mod tests {
    use super::startup_excerpt;

    #[test]
    fn keeps_the_first_lines_as_plain_text() {
        let output = "\r\n\x1b[1;31mError:\x1b[0m bad\r\n\x1b]0;title\x07line 2\r\n\r\n";
        assert_eq!(startup_excerpt(output), "Error: bad\nline 2");
        assert_eq!(
            startup_excerpt("loading 10%\rloading 99%\rready\n"),
            "ready"
        );
        assert_eq!(startup_excerpt(""), "");
        assert_eq!(startup_excerpt("\x1b[?2004h\r\n  \n"), "");
    }

    #[test]
    fn stops_after_the_line_limit() {
        let output: Vec<String> = (1..=20).map(|n| format!("line {n}")).collect();
        assert_eq!(startup_excerpt(&output.join("\n")), output[..10].join("\n"));
    }
}

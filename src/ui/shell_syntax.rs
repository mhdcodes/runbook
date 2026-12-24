//! Colours for bash: commands, flags, strings, variables. A tokenizer that keeps its state from
//! one line to the next, so strings and here-documents can span lines.

/// The words coloured as commands and keywords.
const WORDS: &[&str] = &[
    "true", "false", "if", "then", "do", "else", "elif", "while", "until", "for", "in", "esac",
    "fi", "fin", "fil", "done", "exit", "set", "unset", "export", "function", "ab", "awk", "bash",
    "beep", "cat", "cc", "cd", "chown", "chmod", "chroot", "clear", "cp", "curl", "cut", "diff",
    "echo", "find", "gawk", "gcc", "get", "git", "grep", "hg", "kill", "killall", "ln", "ls",
    "make", "mkdir", "openssl", "mv", "nc", "nl", "node", "npm", "ping", "ps", "restart", "rm",
    "rmdir", "sed", "service", "sh", "shopt", "shred", "source", "sort", "sleep", "ssh", "start",
    "stop", "su", "sudo", "svn", "tee", "telnet", "top", "touch", "vi", "vim", "wall", "wc",
    "wget", "who", "write", "yes", "zsh",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Plain,
    Command,
    Flag,
    Text,
    Variable,
    Number,
    Operator,
    Comment,
}

/// What the text is inside of, innermost last.
enum Inside {
    /// Up to `close`, with nested `open`s.
    Quoted {
        open: char,
        close: char,
        token: Token,
    },
    /// At the quote that starts a string.
    QuoteStart(char),
    /// Just after a `$`.
    Dollar,
    Heredoc(String),
}

struct Line<'a> {
    text: &'a str,
    at: usize,
}

impl Line<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.at += next.len_utf8();
        Some(next)
    }

    fn eat(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.at += expected.len_utf8();
        }
        found
    }

    fn eat_while(&mut self, wanted: impl Fn(char) -> bool) {
        while self.peek().is_some_and(&wanted) {
            self.next();
        }
    }

    fn skip_to_end(&mut self) {
        self.at = self.text.len();
    }
}

/// Each line's runs, as lengths in bytes that add up to the line's.
pub fn highlight(source: &str) -> Vec<Vec<(usize, Token)>> {
    let mut inside = Vec::new();
    source
        .split('\n')
        .map(|text| {
            let mut line = Line { text, at: 0 };
            let mut runs: Vec<(usize, Token)> = Vec::new();
            while line.at < text.len() {
                let start = line.at;
                let token = tokenize(&mut line, &mut inside);
                let len = line.at - start;
                match runs.last_mut() {
                    _ if len == 0 => {}
                    Some((last, known)) if *known == token => *last += len,
                    _ => runs.push((len, token)),
                }
            }
            runs
        })
        .collect()
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn quoted(open: char, token: Token) -> Inside {
    let close = match open {
        '(' => ')',
        '{' => '}',
        other => other,
    };
    Inside::Quoted { open, close, token }
}

fn tokenize(line: &mut Line, inside: &mut Vec<Inside>) -> Token {
    match inside.last() {
        None => base(line, inside),
        Some(&Inside::Quoted { open, close, token }) => string(line, inside, open, close, token),
        Some(&Inside::QuoteStart(quote)) => {
            inside.pop();
            inside.push(quoted(quote, Token::Text));
            line.next();
            if line.peek().is_none() {
                Token::Text
            } else {
                tokenize(line, inside)
            }
        }
        Some(Inside::Dollar) => dollar(line, inside),
        Some(Inside::Heredoc(end)) => {
            if line.at == 0 && line.text == end {
                inside.pop();
            }
            line.skip_to_end();
            Token::Text
        }
    }
}

fn base(line: &mut Line, inside: &mut Vec<Inside>) -> Token {
    let start = line.at;
    line.eat_while(char::is_whitespace);
    if line.at > start {
        return Token::Plain;
    }
    let Some(first) = line.next() else {
        return Token::Plain;
    };
    match first {
        '\\' => {
            line.next();
            Token::Plain
        }
        '\'' | '"' | '`' => {
            // What backticks run has no colour of its own.
            let token = if first == '`' {
                Token::Plain
            } else {
                Token::Text
            };
            inside.push(quoted(first, token));
            if line.peek().is_none() {
                token
            } else {
                tokenize(line, inside)
            }
        }
        '#' => {
            let shebang = start == 0 && line.eat('!');
            line.skip_to_end();
            if shebang {
                Token::Plain
            } else {
                Token::Comment
            }
        }
        '$' => {
            inside.push(Inside::Dollar);
            tokenize(line, inside)
        }
        '+' | '=' => Token::Operator,
        '-' => {
            line.eat('-');
            line.eat_while(is_word);
            Token::Flag
        }
        '<' if line.text[line.at..].starts_with("<<") => {
            line.at += 2;
            Token::Operator
        }
        '<' if line.peek() == Some('<') => {
            inside.push(Inside::Heredoc(heredoc_end(line)));
            Token::Text
        }
        _ => {
            if first.is_ascii_digit() {
                line.eat_while(|c| c.is_ascii_digit());
                if line.peek().is_none_or(|next| !is_word(next)) {
                    return Token::Number;
                }
            }
            line.eat_while(|c| is_word(c) || c == '-');
            let word = &line.text[start..line.at];
            if line.peek() == Some('=') && word.contains(is_word) {
                Token::Variable
            } else if WORDS.contains(&word) {
                Token::Command
            } else {
                Token::Plain
            }
        }
    }
}

/// Reads `<EOF`, `<-EOF`, `< 'EOF'` after a first `<`, and gives the word that ends it.
fn heredoc_end(line: &mut Line) -> String {
    line.next();
    line.eat('-');
    line.eat_while(char::is_whitespace);
    if let Some(quote @ ('\'' | '"')) = line.peek() {
        let rest = &line.text[line.at + 1..];
        if let Some(end) = rest
            .find(['\'', '"'])
            .filter(|end| rest[*end..].starts_with(quote) || *end > 0)
        {
            line.at += end + 2;
            return rest[..end].to_owned();
        }
    }
    let start = line.at;
    line.eat_while(|c| !c.is_whitespace() && c != '\'' && c != '"');
    line.text[start..line.at].to_owned()
}

fn string(
    line: &mut Line,
    inside: &mut Vec<Inside>,
    open: char,
    close: char,
    token: Token,
) -> Token {
    let mut escaped = false;
    while let Some(next) = line.next() {
        if next == close && !escaped {
            inside.pop();
            break;
        }
        if next == '$' && !escaped && open != '\'' && line.peek() != Some(close) {
            inside.push(Inside::Dollar);
            break;
        }
        if !escaped && open != close && next == open {
            inside.push(quoted(open, token));
            return if line.peek().is_none() {
                token
            } else {
                tokenize(line, inside)
            };
        }
        if !escaped && matches!(next, '\'' | '"') && !matches!(open, '\'' | '"') {
            inside.push(Inside::QuoteStart(next));
            line.at -= 1;
            break;
        }
        escaped = !escaped && next == '\\';
    }
    token
}

fn dollar(line: &mut Line, inside: &mut Vec<Inside>) -> Token {
    // Inside a string, the `$` itself was read with the text before it.
    match line.next() {
        Some(open @ ('\'' | '"' | '(' | '{')) => {
            let token = match open {
                '(' => Token::Plain,
                '{' => Token::Variable,
                _ => Token::Text,
            };
            inside.pop();
            inside.push(quoted(open, token));
            if line.peek().is_none() {
                token
            } else {
                tokenize(line, inside)
            }
        }
        first => {
            if !first.is_some_and(|c| c.is_ascii_digit()) {
                line.eat_while(is_word);
            }
            inside.pop();
            Token::Variable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(source: &str) -> Vec<(&str, Token)> {
        let mut found = Vec::new();
        for (text, runs) in source.split('\n').zip(highlight(source)) {
            let mut at = 0;
            for (len, token) in runs {
                found.push((&text[at..at + len], token));
                at += len;
            }
            assert_eq!(at, text.len(), "{text:?}");
        }
        found
    }

    #[test]
    fn colours_commands_flags_and_strings() {
        assert_eq!(
            tokens("sudo ls -la --all \"a b\" 42 # note"),
            [
                ("sudo", Token::Command),
                (" ", Token::Plain),
                ("ls", Token::Command),
                (" ", Token::Plain),
                ("-la", Token::Flag),
                (" ", Token::Plain),
                ("--all", Token::Flag),
                (" ", Token::Plain),
                ("\"a b\"", Token::Text),
                (" ", Token::Plain),
                ("42", Token::Number),
                (" ", Token::Plain),
                ("# note", Token::Comment),
            ]
        );
    }

    #[test]
    fn colours_variables_in_and_out_of_strings() {
        assert_eq!(
            tokens("NAME=x echo \"hi $NAME!\""),
            [
                ("NAME", Token::Variable),
                ("=", Token::Operator),
                ("x ", Token::Plain),
                ("echo", Token::Command),
                (" ", Token::Plain),
                ("\"hi $", Token::Text),
                ("NAME", Token::Variable),
                ("!\"", Token::Text),
            ]
        );
        assert_eq!(tokens("$HOME"), [("$HOME", Token::Variable)]);
        assert_eq!(tokens("${A:-b}")[0], ("${A:-b}", Token::Variable));
    }

    #[test]
    fn keeps_strings_and_heredocs_open_across_lines() {
        assert_eq!(
            tokens("'a\nb' ls")[..2],
            [("'a", Token::Text), ("b'", Token::Text)]
        );
        let heredoc = tokens("cat <<'EOF'\nls -l\nEOF\nls");
        assert_eq!(
            heredoc,
            [
                ("cat", Token::Command),
                (" ", Token::Plain),
                ("<<'EOF'", Token::Text),
                ("ls -l", Token::Text),
                ("EOF", Token::Text),
                ("ls", Token::Command),
            ]
        );
    }

    #[test]
    fn survives_anything() {
        for source in [
            "$",
            "\"$",
            "\\",
            "<<",
            "<<<",
            "$(",
            "`",
            "'",
            "é=1",
            "$'\\n'",
            "\"$(echo \"x\")\"",
            "$((1+2))",
        ] {
            tokens(source);
        }
    }
}

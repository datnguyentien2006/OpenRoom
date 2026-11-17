//! A dependency-free argument and command-line tokenizer.
//!
//! The CLI takes no third-party crates, so both process arguments and REPL
//! lines are split the same way here: whitespace separates words, single or
//! double quotes group a word that contains spaces, and a backslash escapes the
//! next character.

use std::collections::BTreeMap;

/// Split a line into words, honouring quotes and backslash escapes.
///
/// A quote groups only when it opens a word *and* has a partner later on the
/// line; otherwise it is a literal character. That keeps a chat message like
/// `say 123 it's fine` intact instead of treating the apostrophe as an
/// unterminated quote that swallows the rest of the line.
pub fn tokenize(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' | '\'' => match closing_quote(&chars, i, c) {
                Some(end) => {
                    let mut j = i + 1;
                    while j < end {
                        // Inside double quotes a backslash escapes the next
                        // character, so a message can contain a quote.
                        if c == '"' && chars[j] == '\\' && j + 1 < end {
                            j += 1;
                        }
                        current.push(chars[j]);
                        j += 1;
                    }
                    started = true;
                    i = end;
                }
                None => {
                    current.push(c);
                    started = true;
                }
            },
            '\\' if i + 1 < chars.len() => {
                current.push(chars[i + 1]);
                started = true;
                i += 1;
            }
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
        i += 1;
    }
    if started {
        words.push(current);
    }
    words
}

/// The index of the quote that closes the one at `open`, if there is one. Inside
/// double quotes a backslash-escaped character is skipped, so `\"` does not end
/// the section.
fn closing_quote(chars: &[char], open: usize, quote: char) -> Option<usize> {
    let mut i = open + 1;
    while i < chars.len() {
        if quote == '"' && chars[i] == '\\' {
            i += 2;
            continue;
        }
        if chars[i] == quote {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// A parsed command: a verb, positional arguments and `--flags`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub command: String,
    pub positional: Vec<String>,
    /// Every flag occurrence, in order. A flag given more than once appears more
    /// than once here, so a caller can collect repetitions (`-c a -c b`).
    pub pairs: Vec<(String, String)>,
    /// The last value given for each flag, which is what most callers want.
    pub flags: BTreeMap<String, String>,
}

impl Args {
    /// Parse one command line. `None` for a blank line or a comment.
    pub fn parse(line: &str) -> Option<Args> {
        Args::from_words(tokenize(line))
    }

    /// Parse words that are already separated, as `std::env::args` gives them.
    /// This is what the binaries use: re-joining process arguments into a line
    /// would lose the quoting that kept an argument with spaces together.
    pub fn from_words(words: Vec<String>) -> Option<Args> {
        let mut words = words.into_iter();
        let command = words.next()?;
        let mut positional = Vec::new();
        let mut pairs = Vec::new();
        let mut flags = BTreeMap::new();
        let mut pending: Option<String> = None;

        for word in words {
            if let Some(name) = pending.take() {
                // `--a --b value` means `--a` is a bare switch, not a flag whose
                // value happens to be the next flag.
                if flag_name(&word).is_some() {
                    pairs.push((name.clone(), "true".to_string()));
                    flags.insert(name, "true".to_string());
                } else {
                    pairs.push((name.clone(), word.clone()));
                    flags.insert(name, word);
                    continue;
                }
            }
            if let Some(name) = flag_name(&word) {
                match name.split_once('=') {
                    Some((name, value)) => {
                        pairs.push((name.to_string(), value.to_string()));
                        flags.insert(name.to_string(), value.to_string());
                    }
                    None => pending = Some(name.to_string()),
                }
                continue;
            }
            positional.push(word);
        }
        // A trailing `--flag` with no value means "on".
        if let Some(name) = pending {
            pairs.push((name.clone(), "true".to_string()));
            flags.insert(name, "true".to_string());
        }
        if command.starts_with('#') {
            return None;
        }
        Some(Args {
            command,
            positional,
            pairs,
            flags,
        })
    }

    /// Every value given for `name`, in order.
    pub fn all(&self, name: &str) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// The value of `--name`, if given.
    pub fn flag(&self, name: &str) -> Option<&str> {
        self.flags.get(name).map(String::as_str)
    }

    /// Whether `--name` was given (with any value).
    pub fn has(&self, name: &str) -> bool {
        self.flags.contains_key(name)
    }

    /// Whether a boolean flag is set to a truthy value. `--name` alone is true,
    /// `--name off` and `--name no` are false, so both spellings work.
    pub fn bool_flag(&self, name: &str) -> Option<bool> {
        self.flags.get(name).map(|v| is_truthy(v))
    }

    /// The positional argument at `index`.
    pub fn get(&self, index: usize) -> Option<&str> {
        self.positional.get(index).map(String::as_str)
    }

    /// Everything from `index` on, joined by single spaces. Used for free text
    /// such as a chat message or a note body.
    pub fn rest_from(&self, index: usize) -> String {
        self.positional
            .iter()
            .skip(index)
            .cloned()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The number of positional arguments.
    pub fn len(&self) -> usize {
        self.positional.len()
    }

    pub fn is_empty(&self) -> bool {
        self.positional.is_empty()
    }
}

/// The name of a flag word, without its dashes. `--name`, `--name=value` and
/// `-c` all qualify; a bare `-` and a negative number do not.
fn flag_name(word: &str) -> Option<&str> {
    let name = word.strip_prefix("--").or_else(|| word.strip_prefix('-'))?;
    if name.is_empty() || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(name)
}

fn is_truthy(value: &str) -> bool {
    !matches!(
        value.to_ascii_lowercase().as_str(),
        "false" | "off" | "no" | "0" | ""
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_are_split_on_whitespace() {
        assert_eq!(tokenize("a b  c"), vec!["a", "b", "c"]);
        assert_eq!(tokenize("  leading"), vec!["leading"]);
        assert!(tokenize("   ").is_empty());
    }

    #[test]
    fn quotes_group_whole_phrases() {
        assert_eq!(
            tokenize(r#"say 123 "hello there" done"#),
            vec!["say", "123", "hello there", "done"]
        );
        assert_eq!(
            tokenize("note 'two words'"),
            vec!["note", "two words"]
        );
    }

    #[test]
    fn an_apostrophe_without_a_partner_is_literal() {
        assert_eq!(
            tokenize("say it's fine"),
            vec!["say", "it's", "fine"]
        );
    }

    #[test]
    fn escapes_let_a_quote_through() {
        assert_eq!(tokenize(r#"say "a \"b\" c""#), vec!["say", r#"a "b" c"#]);
    }

    #[test]
    fn flags_and_positionals_are_separated() {
        let args = Args::parse("join 123456789 --passcode abcd --name Ann").unwrap();
        assert_eq!(args.command, "join");
        assert_eq!(args.positional, vec!["123456789"]);
        assert_eq!(args.flag("passcode"), Some("abcd"));
        assert_eq!(args.flag("name"), Some("Ann"));
        assert!(!args.has("muted"));
    }

    #[test]
    fn a_bare_flag_is_true_and_can_be_negated_by_value() {
        let args = Args::parse("start Standup --waiting-room --chat off").unwrap();
        assert_eq!(args.bool_flag("waiting-room"), Some(true));
        assert_eq!(args.bool_flag("chat"), Some(false));
    }

    #[test]
    fn flag_equals_value_is_accepted() {
        let args = Args::parse("schedule x --minutes=30").unwrap();
        assert_eq!(args.flag("minutes"), Some("30"));
    }

    #[test]
    fn the_rest_is_free_text() {
        let args = Args::parse(r#"say 123 hello to "the team""#).unwrap();
        assert_eq!(args.get(0), Some("123"));
        assert_eq!(args.rest_from(1), "hello to the team");
    }

    #[test]
    fn a_comment_line_is_not_a_command() {
        assert!(Args::parse("   ").is_none());
        assert!(Args::parse("# just a note").is_none());
    }

    #[test]
    fn short_flags_work_and_repetitions_are_kept() {
        let args = Args::parse("zoom --addr h:1 -c whoami -c meetings").unwrap();
        assert_eq!(args.command, "zoom");
        assert_eq!(args.flag("addr"), Some("h:1"));
        assert_eq!(args.all("c"), vec!["whoami", "meetings"]);
        // Last value wins for the single-value accessor.
        assert_eq!(args.flag("c"), Some("meetings"));
    }

    #[test]
    fn a_flag_followed_by_another_flag_is_a_bare_switch() {
        let args = Args::parse("start Standup --waiting-room --chat off").unwrap();
        assert_eq!(args.bool_flag("waiting-room"), Some(true));
        assert_eq!(args.bool_flag("chat"), Some(false));
    }

    #[test]
    fn a_negative_number_is_a_positional_not_a_flag() {
        let args = Args::parse("move -5 10").unwrap();
        assert_eq!(args.positional, vec!["-5", "10"]);
        assert!(args.flags.is_empty());
    }
}

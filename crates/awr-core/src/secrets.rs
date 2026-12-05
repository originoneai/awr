//! Shared, versioned data-minimization policy. This detects recognizable credentials,
//! labelled secret values and environment dumps, not arbitrary unlabelled private data.
//! Rejection diagnostics never contain the matched key, value or surrounding text.
use crate::{Error, Result};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{borrow::Cow, cell::OnceCell, sync::LazyLock};

pub const SECRET_POLICY_VERSION: u32 = 12;
pub const SENSITIVE_CONTENT_WITHHELD: &str = "[sensitive content withheld]";
const REJECTION: &str =
    "sensitive content is not accepted; remove secret values or use explicit redacted placeholders";

static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:^|[^\p{L}\p{N}_])(?:sk-[a-z0-9_-]{16,}|gh[pousr]_[a-z0-9]{20,}|github_pat_[a-z0-9_]{20,}|",
        r"xox[baprs]-[a-z0-9-]{12,}|\b(?:AKIA|ASIA)[A-Z0-9]{16}\b|",
        r"\beyJ[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}\.[a-z0-9_-]{8,}|",
        r"-----BEGIN (?:[A-Z0-9]+ )?PRIVATE KEY-----|",
        r"[a-z][a-z0-9+.-]*://[^\s/@:]+:[^\s/@]+@)"
    ))
    .expect("fixed credential pattern")
});

static BEARER_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}\p{N}_])bearer[\s]+([a-z0-9+/_=-]+)")
        .expect("fixed Bearer pattern")
});

static BASIC_AUTH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^\p{L}\p{N}_])basic[\s]+([a-z0-9+/_=-]+)")
        .expect("fixed Basic authentication pattern")
});

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?i)(?:^|[^\p{L}\p{N}_])(?:[a-z][a-z0-9_]*[_-])?",
    r"(?:api[\s_-]*key|access[\s_-]*token|refresh[\s_-]*token|id[\s_-]*token|",
    r"client[\s_-]*secret|password|passwd|pwd|secret|token|authorization|",
    r"private[\s_-]*prompt|密码|密碼|口令|令牌|密钥|密鑰|私有提示词|私有提示詞|私有[\s_-]*prompt)",
    r#"[\s\"'`]*[:=]"#
)).expect("fixed secret assignment pattern")
});

static ENV_ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[\s;])(?:export[ \t]+)?[A-Z_][A-Z0-9_]{1,80}[ \t]*=[ \t]*")
        .expect("fixed environment assignment pattern")
});

// A complete, single-line legend describes literal states rather than exporting
// variables. Each clause is exactly TRUE, FALSE, or NULL plus a known state
// label or short Han-letter phrase. Extra variables and incomplete clauses do not qualify,
// and a matching prefix must never hide a later assignment.
const GLOSS_VALUE_MAX_CHARS: usize = 32;
static HAN_GLOSS_PHRASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\A[\p{Han}&&\p{L}]+\z").expect("fixed Han-letter gloss pattern"));
const GLOSS_SENSITIVE_STEMS: &[&str] = &[
    "secret",
    "password",
    "passwd",
    "pwd",
    "token",
    "private",
    "credential",
    "authorization",
    "apikey",
    "accesstoken",
    "refreshtoken",
    "idtoken",
    "clientsecret",
    "秘密",
    "密码",
    "密碼",
    "口令",
    "令牌",
    "密钥",
    "密鑰",
    "私有",
];

fn complete_literal_gloss(text: &str) -> bool {
    if text.chars().any(|c| matches!(c, '\n' | '\r' | '\t')) {
        return false;
    }
    let mut body = text.trim_matches(' ');
    if let Some(rest) = body.strip_prefix(';') {
        body = rest.trim_matches(' ');
        if body.is_empty() || body.starts_with(';') {
            return false;
        }
    }
    !body.is_empty() && body.split(';').all(literal_gloss_clause)
}

fn literal_gloss_clause(clause: &str) -> bool {
    let Some((name, value)) = clause.trim_matches(' ').split_once('=') else {
        return false;
    };
    matches!(name.trim_matches(' '), "TRUE" | "FALSE" | "NULL")
        && public_gloss_value(value.trim_matches(' '))
}

fn public_gloss_value(value: &str) -> bool {
    if known_state_label(value) {
        return true;
    }
    let count = value.chars().count();
    // Alphabetic shape or case alternation cannot establish that an ASCII word
    // is public. Keep ASCII on the label list and exclude mixed-script tokens.
    if !(1..=GLOSS_VALUE_MAX_CHARS).contains(&count) || !HAN_GLOSS_PHRASE.is_match(value) {
        return false;
    }
    let lower = value.to_lowercase();
    !GLOSS_SENSITIVE_STEMS
        .iter()
        .any(|stem| lower.contains(stem))
}

fn known_state_label(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "enabled"
            | "disabled"
            | "unset"
            | "on"
            | "off"
            | "yes"
            | "no"
            | "empty"
            | "missing"
            | "unknown"
    )
}

// Only complete, value-free declarations qualify. A bare YAML field, object
// literal, initializer, literal type or arbitrary type expression does not.
static TYPE_DECLARATION: LazyLock<Regex> = LazyLock::new(|| {
    let primitive = r"(?:string|number|boolean|unknown|never|undefined|null)(?:\[\])?";
    let field = format!(
        r"(?:readonly[ \t]+)?[A-Za-z_$][\w$]*\??[ \t]*:[ \t]*{primitive}(?:[ \t]*\|[ \t]*{primitive})*[ \t]*"
    );
    Regex::new(&format!(
        r"(?m)^[ \t]*(?:export[ \t]+)?(?:declare[ \t]+)?(?:(?:interface|class)[ \t]+[A-Za-z_$][\w$]*|type[ \t]+[A-Za-z_$][\w$]*[ \t]*=)[ \t]*\{{\s*(?:{field}(?:[;,]|\r?\n)\s*)*(?:{field})?\s*\}}[ \t]*;?[ \t]*\r?$"
    )).expect("fixed value-free declaration pattern")
});

/// A diagnostic category is safe to disclose; matched text and key names are not.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveCategory {
    Credential,
    LabelledValue,
    EnvironmentDump,
    PrivatePrompt,
}
impl SensitiveCategory {
    fn rejection(self) -> String {
        format!("{REJECTION}; category={}", self.name())
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Credential => "credential",
            Self::LabelledValue => "labelled_value",
            Self::EnvironmentDump => "environment_dump",
            Self::PrivatePrompt => "private_prompt",
        }
    }
    // Placement guidance is category-specific: a real secret and a public schema
    // need opposite repairs. Diagnostics still never echo the matched key or value.
    pub(crate) fn repair(self) -> &'static str {
        match self {
            Self::Credential => {
                "Real credentials must not be stored or managed by AWR. Keep this file outside registered sources and keep real values in env/secret management; inside AWR use only explicit placeholders such as ${VAR} or [redacted]. To continue without it, redact the value in the file (a documentation example too), exclude it during first init with awr init --exclude <path>, or pass a candidate manifest that omits the file and lists the sources AWR can read, at least one: awr init --manifest <candidate.toml> (awr source configure --manifest once initialized). awr intake review cannot approve credential findings."
            }
            Self::LabelledValue => {
                "If this is a real secret, it must not be stored or managed by AWR: keep the file outside registered sources and reference ${VAR} or [redacted] inside AWR. If this is a public schema, use a complete value-free interface/type declaration or a structured JSON/YAML schema; do not disable scanning. For unchanged suspected public file content, use awr intake review; content or policy changes require a new review."
            }
            Self::EnvironmentDump => {
                "Real environment dumps must not be stored or managed by AWR. Keep environment files outside registered sources; inside AWR reference variables as ${VAR} and describe command requirements in prose. For unchanged suspected public file content, use awr intake review; content or policy changes require a new review."
            }
            Self::PrivatePrompt => {
                "Private prompts must not be stored or managed by AWR. Keep them outside registered sources and reference their external storage location instead. For public examples misclassified as private, use awr intake review with explicit source-bound decisions."
            }
        }
    }
}

pub(crate) fn sensitive_rejection_details(message: &str) -> Option<Value> {
    sensitive_category_for_message(message).map(|category| {
        serde_json::json!({"policy_version": SECRET_POLICY_VERSION, "category": category,
            "next_action": category.repair()})
    })
}
pub(crate) fn sensitive_category_for_message(message: &str) -> Option<SensitiveCategory> {
    [
        SensitiveCategory::Credential,
        SensitiveCategory::LabelledValue,
        SensitiveCategory::EnvironmentDump,
        SensitiveCategory::PrivatePrompt,
    ]
    .into_iter()
    .find(|category| message == category.rejection())
}

// Environment dumps and explicit exports retain their boundary. An incidental
// assignment in a command/prose string is not an environment dump. Sensitive key
// labels and recognizable credentials are still checked independently everywhere.
fn environment_assignment(text: &str, matched: &str, start: usize) -> bool {
    if matched.trim_start().starts_with("export") {
        return true;
    }
    let line_start = text[..start].rfind('\n').map_or(0, |n| n + 1);
    let prefix = text[line_start..start].trim();
    let line = text[line_start..].lines().next().unwrap_or("").trim();
    (prefix.is_empty() || prefix.chars().all(|c| matches!(c, '`' | '\'' | '"')))
        && !inline_command(line)
}
fn inline_command(line: &str) -> bool {
    let mut assignment = false;
    for word in line.split_whitespace() {
        if let Some((name, value)) = word.split_once('=') {
            if !env_name(name)
                || name != name.to_ascii_uppercase()
                || value.is_empty()
                || value.contains(['\'', '"', '`', ';'])
            {
                return false;
            }
            assignment = true;
        } else {
            return assignment
                && word.chars().any(char::is_alphabetic)
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c));
        }
    }
    false
}

// "completed native authorization: the user accepted ..." is a narrative event,
// unlike a line/header/JSON/YAML field named authorization. Only the former may
// carry prose. A single opaque word or an authentication scheme remains a value.
fn narrative_authorization(text: &str, matched: &str, start: usize, end: usize) -> bool {
    if matched.trim() != "authorization:" {
        return false;
    }
    let prefix = text[..start].rsplit('\n').next().unwrap_or("").trim();
    if !prefix.chars().last().is_some_and(char::is_alphabetic) {
        return false;
    }
    let rest = text[end..].trim_start().lines().next().unwrap_or("");
    let first = rest.split_whitespace().next().unwrap_or("");
    if first.to_ascii_lowercase().starts_with("bearer")
        || first.to_ascii_lowercase().starts_with("basic")
    {
        return false;
    }
    if first.is_ascii() {
        first.chars().all(char::is_alphabetic)
            && first.len() < 24
            && rest.split_whitespace().take(3).count() == 3
    } else {
        // A CJK sentence has explicit prose punctuation, unlike an opaque value.
        rest.chars().any(|c| matches!(c, '，' | '。' | '；' | '：'))
            && first
                .chars()
                .next()
                .is_some_and(|c| ('\u{3400}'..='\u{9fff}').contains(&c))
    }
}

static PRIVATE_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?im)^[ \t]*(?:#{1,6}[ \t]+)?(?:private[ _-]*prompt|私有提示词|私有提示詞)[ \t]*[:=]?[ \t]*\r?$"
).expect("fixed private prompt heading pattern")
});

static ENV_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?:^|[^\p{L}\p{N}_./-])(?:env|environment|environment[ _-]*(?:variables|vars|dump)|环境变量|環境變數)[\s\"']*[:=]"#
).expect("fixed environment object pattern")
});

// A heading is context, not evidence of a dump. Keep flow containers and
// indented YAML mappings / assignment lists protected, but do not classify
// Markdown prose or version lists merely because they follow "Environment:".
fn environment_block_entry(
    text: &str,
    end: usize,
    strings: &OnceCell<Vec<(usize, usize)>>,
) -> Option<usize> {
    let rest = &text[end..];
    let value = rest.trim_start();
    if !assignment_has_value(text, end, strings) || definition_after_assignment(rest) {
        return None;
    }
    if value.starts_with(['{', '[']) {
        return Some(end + rest.len() - value.len());
    }
    if !rest[..rest.len() - value.len()].contains('\n') {
        return None;
    }
    let heading = text[..end].rsplit('\n').next().unwrap_or("");
    let heading_indent = heading.len() - heading.trim_start().len();
    let mut offset = end;
    for line in rest.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let start = offset + indent;
        offset += line.len();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let entry = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        let is_list = entry.len() != trimmed.len();
        let (key, value) = entry.split_once(['=', ':'])?;
        let separator = entry.as_bytes()[key.len()];
        // A version/prose list is not a dump merely because of its heading.
        // Uppercase variable-shaped colon entries remain review candidates,
        // including YAML sequences and mixed Markdown/YAML sections.
        let name = key.trim().trim_matches(['\'', '"', '`']);
        if !is_list && indent <= heading_indent {
            return None;
        }
        if !env_name(name) || (is_list && separator == b':' && name != name.to_ascii_uppercase()) {
            if is_list {
                continue;
            }
            return None;
        }
        let value_start = start + trimmed.len() - entry.len() + key.len() + 1;
        if range_has_value(text, value_start, offset, strings, false)
            && !definition_after_assignment(value)
        {
            return Some(start + trimmed.len() - entry.len());
        }
        // A YAML value can start on a more deeply indented following line.
        // Do not mistake the next sibling field for this field's empty value.
        if value.trim().is_empty() {
            let mut next_offset = offset;
            for next in text[offset..].split_inclusive('\n') {
                let content = next.trim_start();
                let next_indent = next.len() - content.len();
                if !content.is_empty() && !content.starts_with('#') {
                    let next_value_start = next_offset + next_indent;
                    let next_line_end = next_offset + next.len();
                    if next_indent > indent
                        && range_has_value(text, next_value_start, next_line_end, strings, false)
                    {
                        return Some(next_value_start);
                    }
                    break;
                }
                next_offset += next.len();
            }
        }
    }
    None
}

fn folded_char(c: char) -> Option<char> {
    match c {
        '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0),
        '\u{3000}' => Some(' '),
        '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}' => None,
        _ => Some(c),
    }
}

/// Only detection is normalized; stored public content is never rewritten.
/// Decode JSON unicode escapes as well, including those embedded in Markdown.
fn normalized(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') && !text.chars().any(|c| folded_char(c) != Some(c)) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(normalized_chars(text).map(|(_, c)| c).collect())
}

fn normalized_chars(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (offset, mut c) = chars.next()?;
            if c == '\\' && chars.peek().is_some_and(|(_, c)| *c == 'u') {
                let mut candidate = chars.clone();
                candidate.next();
                let hex: String = candidate.by_ref().take(4).map(|(_, c)| c).collect();
                if hex.len() == 4
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    && let Ok(code) = u32::from_str_radix(&hex, 16)
                    && let Some(decoded) = char::from_u32(code)
                {
                    c = decoded;
                    chars = candidate;
                }
            }
            if let Some(c) = folded_char(c) {
                return Some((offset, c));
            }
        }
    })
}

const MAX_ENV_NESTING: usize = 2;
const LITERAL_PLACEHOLDERS: &[&str] = &[
    "[redacted]",
    "<redacted>",
    "[withheld]",
    "<withheld>",
    "***",
];

fn literal_placeholder(text: &str) -> bool {
    LITERAL_PLACEHOLDERS
        .iter()
        .any(|lit| text.eq_ignore_ascii_case(lit))
}

fn placeholder(text: &str) -> bool {
    let text = text.trim();
    if text.contains(['\n', '\r']) {
        return false;
    }
    text.is_empty() || literal_placeholder(text) || env_placeholder(text, 0)
}

fn non_empty_placeholder(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !text.contains(['\n', '\r'])
        && (literal_placeholder(text) || env_placeholder(text, 0))
}

fn env_placeholder(text: &str, depth: usize) -> bool {
    let Some(rest) = text.strip_prefix('$') else {
        return false;
    };
    let Some(inner) = rest.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return env_name(rest);
    };
    if depth >= MAX_ENV_NESTING {
        return false;
    }
    if env_name(inner) {
        return true;
    }
    if let Some(name) = inner.strip_prefix("env:") {
        return env_name(name);
    }
    let name_len = inner
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name_len == 0 || !env_name(&inner[..name_len]) {
        return false;
    }
    let op_rest = &inner[name_len..];
    if op_rest == ":?" || op_rest == "?" {
        return true;
    }
    for op in [":-", "-", ":=", "=", ":+", "+"] {
        if let Some(default) = op_rest.strip_prefix(op) {
            return default.is_empty()
                || default == "\"\""
                || default == "''"
                || literal_placeholder(default)
                || env_placeholder(default, depth + 1);
        }
    }
    false
}

fn extract_braced_env(s: &str) -> Option<&str> {
    let tail = s.strip_prefix("${")?;
    let mut depth = 1usize;
    let mut chars = tail.char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        match c {
            '\n' | '\r' => return None,
            '$' if chars.peek().is_some_and(|(_, next)| *next == '{') => {
                chars.next();
                depth += 1;
                if depth > MAX_ENV_NESTING {
                    return None;
                }
            }
            '{' => return None,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&s[..2 + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn decoded_quoted_scalar(text: &str, quote_start: usize, close: usize) -> Option<String> {
    if !matches!(text.as_bytes().get(quote_start), Some(b'"' | b'\'')) {
        return None;
    }
    let slice = &text[quote_start..=close];
    serde_json::from_str::<String>(slice)
        .or_else(|_| serde_yaml_ng::from_str::<String>(slice))
        .ok()
}

fn in_valid_env_placeholder(
    text: &str,
    start: usize,
    end: usize,
    strings: &OnceCell<Vec<(usize, usize)>>,
) -> bool {
    if start == 0 || text.as_bytes()[start - 1] != b'$' || text.as_bytes().get(start) != Some(&b'{')
    {
        return false;
    }
    let expr_start = start - 1;
    if extract_braced_env(&text[expr_start..])
        .is_some_and(|expr| end <= expr_start + expr.len() && env_placeholder(expr, 0))
    {
        return true;
    }
    if !text[start..].contains('\\') && !text[start..].contains("''") {
        return false;
    }
    strings
        .get_or_init(|| value_envelopes(text))
        .iter()
        .any(|&(env_start, close)| {
            env_start < expr_start
                && end <= close
                && decoded_quoted_scalar(text, env_start, close)
                    .is_some_and(|d| env_placeholder(&d, 0) || auth_scheme_placeholder(&d))
        })
}

fn auth_scheme_placeholder(text: &str) -> bool {
    let text = text.trim();
    if text.contains(['\n', '\r']) {
        return false;
    }
    let Some((scheme, rest)) = text.split_once(|c: char| matches!(c, ' ' | '\t')) else {
        return false;
    };
    matches!(scheme.to_ascii_lowercase().as_str(), "bearer" | "basic")
        && non_empty_placeholder(rest)
}

fn strip_auth_scheme(rest: &str) -> Option<&str> {
    let (scheme, tail) = rest.split_once(|c: char| matches!(c, ' ' | '\t'))?;
    if matches!(scheme.to_ascii_lowercase().as_str(), "bearer" | "basic") {
        Some(tail.trim_start_matches([' ', '\t']))
    } else {
        None
    }
}

fn is_authorization_name(lower: &str) -> bool {
    lower == "authorization"
        || lower.ends_with("_authorization")
        || lower.ends_with("-authorization")
}

fn is_authorization_assignment(matched: &str) -> bool {
    let stripped = matched
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '=' | '"' | '\'' | '`'))
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    is_authorization_name(&stripped.to_ascii_lowercase())
}

fn is_authorization_key(key: &str) -> bool {
    is_authorization_name(&normalized(key).to_lowercase())
}

fn env_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !value.as_bytes()[0].is_ascii_digit()
}
// `0` is the integer zero only: a count of occurrences that carries no secret. The same
// end-of-token rule applies, so `00`, `0123`, `0.5`, `0x1f`, `-0` and quoted `"0"` remain
// values.
const PUBLIC_LITERALS: &[&str] = &[
    "true", "True", "TRUE", "false", "False", "FALSE", "null", "Null", "NULL", "~", "{}", "[]", "0",
];
fn public_literal_end(tail: &str) -> bool {
    // Quotes and backticks can begin concatenated Shell values. Only verified
    // string/code envelopes may remove their delimiter before this check.
    let tail = tail.trim_start_matches([')', ']', '}']);
    tail.is_empty()
        || tail.starts_with(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | '、' | '。' | '，' | '；')
        })
        || tail
            .strip_prefix('.')
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}
fn unquoted_placeholder_end(tail: &str) -> bool {
    public_literal_end(tail) || tail.starts_with(|c: char| matches!(c, '"' | '\'' | '`'))
}
fn unquoted_placeholder(rest: &str, require_non_empty: bool) -> bool {
    if rest.starts_with("${") {
        let Some(expr) = extract_braced_env(rest) else {
            return false;
        };
        return env_placeholder(expr, 0) && unquoted_placeholder_end(&rest[expr.len()..]);
    }
    if let Some(after_dollar) = rest.strip_prefix('$') {
        let name_len = after_dollar
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        return name_len > 0
            && env_name(&after_dollar[..name_len])
            && unquoted_placeholder_end(&after_dollar[name_len..]);
    }
    for lit in LITERAL_PLACEHOLDERS {
        if rest.len() >= lit.len()
            && rest.is_char_boundary(lit.len())
            && rest[..lit.len()].eq_ignore_ascii_case(lit)
        {
            return unquoted_placeholder_end(&rest[lit.len()..]);
        }
    }
    !require_non_empty
        && (rest.starts_with([
            ',', ';', ')', ']', '}', '、', '。', '，', '；', '）', '】', '》',
        ]) || rest
            .strip_prefix('.')
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace)))
}

/// A bare assignment prefix in prose (e.g. `masking rule for strings like pwd= (no actual secret)`)
/// carries an explanatory parenthetical remark after whitespace, not an assigned credential value.
/// Any adjacent value (`pwd=(...)`), opaque token, digits, or key/value syntax stays rejected.
fn bare_assignment_parenthetical_prose(text: &str, matched: &str, end: usize) -> bool {
    if !matched.trim_end().ends_with('=') {
        return false;
    }
    let after = &text[end..];
    if !after.starts_with([' ', '\t']) {
        return false;
    }
    let trimmed = after.trim_start_matches([' ', '\t']);
    let (open, close) = if trimmed.starts_with('(') {
        ('(', ')')
    } else if trimmed.starts_with('（') {
        ('（', '）')
    } else {
        return false;
    };
    let line = trimmed.split('\n').next().unwrap_or("");
    let rest = &line[open.len_utf8()..];
    let Some((inside, _)) = rest.split_once(close) else {
        return false;
    };
    let inside = inside.trim();
    if inside.is_empty() || inside.chars().count() > 160 {
        return false;
    }
    if inside.chars().any(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                ':' | '=' | '"' | '\'' | '`' | '_' | '/' | '+' | '@' | '\\' | '$' | '{' | '}'
            )
    }) {
        return false;
    }
    let cjk_count = inside
        .chars()
        .filter(|c| ('\u{3400}'..='\u{9fff}').contains(c))
        .count();
    if cjk_count >= 2 {
        return inside.chars().all(|c| {
            ('\u{3400}'..='\u{9fff}').contains(&c)
                || c.is_ascii_alphabetic()
                || c.is_whitespace()
                || matches!(c, '，' | '。' | '、' | '；' | '！' | '？' | ',' | '.' | '-')
        });
    }
    let words: Vec<&str> = inside.split_whitespace().collect();
    words.len() >= 2
        && words.iter().all(|word| {
            let clean = word.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | '!' | '?'));
            !clean.is_empty()
                && clean.len() < 24
                && clean.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
        })
}
fn has_value_with_options(rest: &str, allow_auth_scheme: bool) -> bool {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return false;
    }
    if PUBLIC_LITERALS
        .iter()
        .any(|literal| rest.strip_prefix(literal).is_some_and(public_literal_end))
    {
        return false;
    }
    // Markdown code delimiters preserve a literal; string quotes change its type.
    if rest
        .strip_prefix('`')
        .and_then(|tail| tail.split_once('`'))
        .is_some_and(|(value, tail)| {
            PUBLIC_LITERALS.contains(&value.trim()) && public_literal_end(tail)
        })
    {
        return false;
    }
    if let Some(quote) = rest
        .chars()
        .next()
        .filter(|c| matches!(c, '\'' | '"' | '`'))
    {
        let tail = &rest[quote.len_utf8()..];
        let Some((value, after)) = tail.split_once(quote) else {
            return true;
        };
        let is_placeholder =
            placeholder(value) || (allow_auth_scheme && auth_scheme_placeholder(value));
        return !(is_placeholder && public_literal_end(after));
    }
    if allow_auth_scheme && let Some(arg_rest) = strip_auth_scheme(rest) {
        return !unquoted_placeholder(arg_rest, true);
    }
    // Nonempty strings and numbers remain values, even when a string spells a literal.
    !unquoted_placeholder(rest, false)
}

// Raw JSON/YAML strings can contain public notes ending in a scalar. Only
// actual quoted scalars may remove their enclosing delimiter. A whole-document
// parse does not make quotes inside YAML comments or block scalars delimiters.
fn source_string_ranges(text: &str) -> Vec<(usize, usize)> {
    let (value, json) = match serde_json::from_str::<Value>(text) {
        Ok(value) => (value, true),
        Err(_) => match serde_yaml_ng::from_str::<Value>(text) {
            Ok(value) => (value, false),
            Err(_) => return Vec::new(),
        },
    };
    if !value.is_object() && !value.is_array() {
        return Vec::new();
    }
    if !json {
        return yaml_string_ranges(text);
    }
    let mut chars = text.char_indices().peekable();
    let mut open = None;
    let mut ranges = Vec::new();
    while let Some((offset, c)) = chars.next() {
        match open {
            Some((_, '"')) if c == '\\' => {
                chars.next();
            }
            Some((start, quote)) if c == quote => {
                ranges.push((start, offset));
                open = None;
            }
            None if c == '"' => open = Some((offset, c)),
            _ => {}
        }
    }
    ranges
}

fn yaml_string_ranges(text: &str) -> Vec<(usize, usize)> {
    use yaml_rust2::scanner::{Scanner, TScalarStyle, Token, TokenType};

    // Use line/column rather than the scanner's index, which can mix character
    // and byte counts after multibyte block scalars. Columns are zero-based.
    let mut line_starts = vec![0];
    for (offset, c) in text.char_indices() {
        if c == '\n' || (c == '\r' && !text[offset + 1..].starts_with('\n')) {
            line_starts.push(offset + 1);
        }
    }
    let mut scanner = Scanner::new(text.chars());
    let mut ranges = Vec::new();
    for Token(marker, token) in scanner.by_ref() {
        let quote = match token {
            TokenType::Scalar(TScalarStyle::SingleQuoted, _) => '\'',
            TokenType::Scalar(TScalarStyle::DoubleQuoted, _) => '"',
            _ => continue,
        };
        let Some(&line_start) = line_starts.get(marker.line() - 1) else {
            return Vec::new();
        };
        let line_end = line_starts
            .get(marker.line())
            .copied()
            .unwrap_or(text.len());
        let Some((column_offset, c)) = text[line_start..line_end].char_indices().nth(marker.col())
        else {
            return Vec::new();
        };
        if c != quote {
            return Vec::new();
        }
        let start = line_start + column_offset;
        let mut chars = text[start + 1..].char_indices().peekable();
        while let Some((offset, c)) = chars.next() {
            if (quote == '"' && c == '\\')
                || (quote == '\'' && c == '\'' && chars.peek().is_some_and(|(_, c)| *c == '\''))
            {
                chars.next();
            } else if c == quote {
                ranges.push((start, start + 1 + offset));
                break;
            }
        }
    }
    if scanner.get_error().is_some() {
        Vec::new()
    } else {
        ranges
    }
}

fn value_envelopes(text: &str) -> Vec<(usize, usize)> {
    use pulldown_cmark::{Event, Parser};

    let mut ranges = source_string_ranges(text);
    for (event, range) in Parser::new(text).into_offset_iter() {
        if let Event::Code(_) = event {
            let width = text[range.clone()]
                .bytes()
                .take_while(|c| *c == b'`')
                .count();
            if width > 0 && range.len() >= width * 2 {
                ranges.push((range.start, range.end - width));
            }
        }
    }
    ranges
}

fn assignment_has_value(text: &str, end: usize, strings: &OnceCell<Vec<(usize, usize)>>) -> bool {
    range_has_value(text, end, text.len(), strings, false)
}
fn scalar_string_is_placeholder(
    text: &str,
    quote_start: usize,
    close: usize,
    bound: usize,
    allow_auth_scheme: bool,
) -> bool {
    close < bound
        && public_literal_end(&text[close + 1..bound])
        && decoded_quoted_scalar(text, quote_start, close).is_some_and(|decoded| {
            placeholder(&decoded) || (allow_auth_scheme && auth_scheme_placeholder(&decoded))
        })
}
fn range_has_value(
    text: &str,
    start: usize,
    bound: usize,
    strings: &OnceCell<Vec<(usize, usize)>>,
    allow_auth_scheme: bool,
) -> bool {
    let rest = &text[start..bound];
    if !has_value_with_options(rest, allow_auth_scheme) {
        return false;
    }
    let trimmed = rest.trim_start();
    let trimmed_start = start + (rest.len() - trimmed.len());
    let candidate = trimmed.trim_start_matches('`');
    let may_close_at_envelope = trimmed.starts_with(['"', '\'', '`', '$', '[', '<', '*'])
        || (allow_auth_scheme && strip_auth_scheme(trimmed).is_some())
        || PUBLIC_LITERALS
            .iter()
            .any(|literal| candidate.starts_with(literal));
    if !may_close_at_envelope {
        return true;
    }
    let envelopes = strings.get_or_init(|| value_envelopes(text));
    if envelopes.iter().any(|&(env_start, close)| {
        env_start == trimmed_start
            && scalar_string_is_placeholder(text, env_start, close, bound, allow_auth_scheme)
    }) {
        return false;
    }
    envelopes.iter().all(|(env_start, close)| {
        !(*env_start < start && start <= *close && *close < bound)
            || has_value_with_options(&text[start..*close], allow_auth_scheme)
    })
}

pub fn sensitive_text_category(text: &str) -> Option<SensitiveCategory> {
    let text = normalized(text);
    sensitive_match(&text).map(|(category, _)| category)
}

/// Offset is in normalized text; callers must map it back before displaying it.
fn sensitive_match(text: &str) -> Option<(SensitiveCategory, usize)> {
    sensitive_matches(text, 1).into_iter().next()
}

// Keep category precedence stable for legacy rejection diagnostics. Review
// callers consume every finding, so accepting one cannot conceal a later one.
fn sensitive_matches(text: &str, limit: usize) -> Vec<(SensitiveCategory, usize)> {
    let mut found = Vec::new();
    macro_rules! record {
        ($category:expr, $offset:expr) => {
            found.push(($category, $offset));
            if found.len() >= limit {
                return found;
            }
        };
    }
    for m in KNOWN.find_iter(text) {
        record!(SensitiveCategory::Credential, m.start());
    }
    for capture in BEARER_AUTH.captures_iter(text) {
        let value = &capture[1];
        if value.len() >= 32
            || (value.len() >= 8
                && (value
                    .bytes()
                    .any(|b| b.is_ascii_digit() || b"+/_=-".contains(&b))
                    || (value.bytes().skip(1).any(|b| b.is_ascii_uppercase())
                        && value.bytes().any(|b| b.is_ascii_lowercase()))))
        {
            record!(
                SensitiveCategory::Credential,
                capture.get(0).unwrap().start()
            );
        }
    }
    for capture in BASIC_AUTH.captures_iter(text) {
        // RFC 7617 user-id:password, including omitted base64 padding.
        if STANDARD
            .decode(&capture[1])
            .or_else(|_| STANDARD_NO_PAD.decode(&capture[1]))
            .is_ok_and(|bytes| bytes.contains(&b':'))
        {
            record!(
                SensitiveCategory::Credential,
                capture.get(0).unwrap().start()
            );
        }
    }
    let declarations: Vec<_> = TYPE_DECLARATION.find_iter(text).collect();
    let strings = OnceCell::new();
    for m in ASSIGNMENT.find_iter(text).filter(|m| {
        !in_valid_env_placeholder(text, m.start(), m.end(), &strings)
            && !bare_assignment_parenthetical_prose(text, m.as_str(), m.end())
            && range_has_value(
                text,
                m.end(),
                text.len(),
                &strings,
                is_authorization_assignment(m.as_str()),
            )
            && !definition_after_assignment(&text[m.end()..])
            && !narrative_authorization(text, m.as_str(), m.start(), m.end())
            && !declarations
                .iter()
                .any(|d| d.start() <= m.start() && m.end() < d.end())
    }) {
        record!(SensitiveCategory::LabelledValue, m.start());
    }
    // Classify the entire text, not individual matches: a public literal prefix
    // must never hide a later HOME assignment or export. The independent secret
    // and explicit environment-block checks still apply to every input.
    let literal_gloss = complete_literal_gloss(text);
    for m in ENV_ASSIGNMENT.find_iter(text).filter(|m| {
        !literal_gloss
            && environment_assignment(text, m.as_str(), m.start())
            && assignment_has_value(text, m.end(), &strings)
            && !definition_after_assignment(&text[m.end()..])
    }) {
        record!(SensitiveCategory::EnvironmentDump, m.start());
    }
    for m in PRIVATE_BLOCK
        .find_iter(text)
        .filter(|m| !placeholder(&text[m.end()..]))
    {
        record!(SensitiveCategory::PrivatePrompt, m.start());
    }
    for offset in ENV_BLOCK
        .find_iter(text)
        .filter_map(|m| environment_block_entry(text, m.end(), &strings))
    {
        record!(SensitiveCategory::EnvironmentDump, offset);
    }
    found
}
/// Findings use complete clause ranges so output composition cannot authorize
/// a match which merely starts inside an approved fragment.
pub fn content_text_ranges(text: &str) -> Vec<(SensitiveCategory, usize, usize, String)> {
    use sha2::{Digest, Sha256};
    let normalized = normalized(text);
    let mut offsets = Vec::new();
    for (original, c) in normalized_chars(text) {
        offsets.extend(std::iter::repeat_n(original, c.len_utf8()));
    }
    sensitive_matches(&normalized, 513)
        .into_iter()
        .map(|(category, start)| {
            let start = start + normalized[start..].len() - normalized[start..].trim_start().len();
            let tail = &normalized[start..];
            let first_line = tail.split('\n').next().unwrap_or("");
            let mut span_end = first_line.len();
            if category == SensitiveCategory::PrivatePrompt || tail.starts_with(['{', '[']) {
                span_end = tail.len();
            } else {
                if let Some(separator) = first_line.find([':', '=']) {
                    let rest = &tail[separator + 1..];
                    let value_start = separator + 1 + rest.len() - rest.trim_start().len();
                    span_end =
                        value_start + tail[value_start..].split('\n').next().unwrap_or("").len();
                }
                // Block scalars and continued mappings/quoted values belong to the
                // same finding; do not bind only the label or the scalar indicator.
                let line_start = normalized[..start].rfind('\n').map_or(0, |p| p + 1);
                let line = &normalized[line_start..];
                let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
                let mut offset = span_end;
                for line in tail[span_end..].split_inclusive('\n') {
                    let trimmed = line.trim_start_matches([' ', '\t']);
                    if !trimmed.trim().is_empty() && line.len() - trimmed.len() <= indent {
                        break;
                    }
                    offset += line.len();
                    span_end = offset;
                }
            }
            let clause = &tail[..span_end];
            let end = start + clause.trim_end().len();
            let original_start = offsets.get(start).copied().unwrap_or(text.len());
            let original_end = offsets.get(end).copied().unwrap_or(text.len());
            (
                category,
                original_start,
                original_end,
                format!(
                    "{:x}",
                    Sha256::digest(format!("{category:?}:{}", clause.trim_end()).as_bytes())
                ),
            )
        })
        .collect()
}
/// Review scan locations are safe metadata, never matched keys or values.
pub(crate) fn review_text_findings(text: &str) -> Vec<(SensitiveCategory, usize, usize, String)> {
    content_text_ranges(text)
        .into_iter()
        .map(|(category, start, _, signature)| {
            let prefix = &text[..start];
            (
                category,
                prefix.bytes().filter(|b| *b == b'\n').count() + 1,
                prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1,
                signature,
            )
        })
        .collect()
}

/// The hard credential boundary is independent of Agent review decisions.
pub fn ensure_no_credentials_text(text: &str) -> Result<()> {
    if sensitive_matches(&normalized(text), 1)
        .iter()
        .any(|(category, _)| *category == SensitiveCategory::Credential)
    {
        return Err(Error::RuleViolation(
            SensitiveCategory::Credential.rejection(),
        ));
    }
    Ok(())
}

pub fn sensitive_field_category(key: &str, value: &Value) -> Option<SensitiveCategory> {
    sensitive_field(key, value).then_some(if env_key(key) {
        SensitiveCategory::EnvironmentDump
    } else {
        SensitiveCategory::LabelledValue
    })
}

pub fn ensure_no_credentials_value(value: &Value) -> Result<()> {
    match value {
        Value::String(text) => ensure_no_credentials_text(text),
        Value::Array(values) => values.iter().try_for_each(ensure_no_credentials_value),
        Value::Object(values) => values.iter().try_for_each(|(key, value)| {
            ensure_no_credentials_text(key)?;
            ensure_no_credentials_value(value)
        }),
        _ => Ok(()),
    }
}

pub fn contains_sensitive_text(text: &str) -> bool {
    sensitive_text_category(text).is_some()
}

fn secret_key(key: &str) -> bool {
    let key = normalized(key);
    let lower = key.to_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '_' | '-'))
        .collect();
    [
        "apikey",
        "accesstoken",
        "refreshtoken",
        "idtoken",
        "clientsecret",
        "password",
        "passwd",
        "pwd",
        "secret",
        "token",
        "authorization",
        "privateprompt",
        "密码",
        "密碼",
        "口令",
        "令牌",
        "密钥",
        "密鑰",
        "私有提示词",
        "私有提示詞",
        "私有prompt",
    ]
    .contains(&compact.as_str())
        || [
            "_api_key",
            "_access_token",
            "_refresh_token",
            "_client_secret",
            "_password",
            "_passwd",
            "_secret",
            "_token",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}
fn env_key(key: &str) -> bool {
    let key: String = normalized(key)
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '_' | '-'))
        .collect();
    [
        "env",
        "environment",
        "environmentvariables",
        "environmentvars",
        "environmentdump",
        "环境变量",
        "環境變數",
    ]
    .contains(&key.as_str())
}
fn has_json_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => false,
        // The integer zero, as in text; `0.0` and every other number remain values.
        Value::Number(n) if n.as_u64() == Some(0) || n.as_i64() == Some(0) => false,
        Value::String(s) => !placeholder(s),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// A definition carries structure, never a credential value. Extra fields are not ignored:
/// default/example/enum values must be absent, empty or explicitly redacted. This applies
/// equally to JSON Schema, YAML schema fragments and OpenAPI authentication schemes.
fn public_definition(value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return false;
    };
    if !fields.contains_key("type") && !fields.contains_key("$ref") {
        return false;
    }
    fields.iter().all(|(key, value)| match key.as_str() {
        "type" => value.as_str().is_some_and(|s| {
            [
                "null",
                "boolean",
                "object",
                "array",
                "number",
                "string",
                "integer",
                "http",
                "apiKey",
                "oauth2",
                "openIdConnect",
            ]
            .contains(&s)
        }),
        "scheme" => value.as_str().is_some_and(|s| {
            ["bearer", "basic", "digest", "negotiate"].contains(&s.to_ascii_lowercase().as_str())
        }),
        "in" => value
            .as_str()
            .is_some_and(|s| ["header", "query", "cookie"].contains(&s)),
        "$ref" | "$schema" | "title" | "description" | "format" | "pattern" | "name"
        | "bearerFormat" | "openIdConnectUrl" => {
            value.as_str().is_some_and(|s| !contains_sensitive_text(s))
        }
        "properties" | "$defs" | "definitions" => value.as_object().is_some_and(|o| {
            o.iter()
                .all(|(k, v)| !contains_sensitive_text(k) && public_definition(v))
        }),
        "items" => public_definition(value),
        "additionalProperties" => value.is_boolean() || public_definition(value),
        "required" => value.as_array().is_some_and(|a| {
            a.iter()
                .all(|v| v.as_str().is_some_and(|s| !contains_sensitive_text(s)))
        }),
        "minLength" | "maxLength" | "minItems" | "maxItems" => value.as_u64().is_some(),
        "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf" => {
            value.is_number()
        }
        "readOnly" | "writeOnly" | "deprecated" | "nullable" | "uniqueItems" => value.is_boolean(),
        "default" | "example" | "const" => !has_json_value(value),
        "examples" | "enum" => value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| !has_json_value(v))),
        _ => false,
    })
}
fn definition_after_assignment(rest: &str) -> bool {
    const LIMIT: usize = 16 * 1024;
    let trimmed = rest.trim_start();
    if trimmed.starts_with('{') {
        let mut cap = trimmed.len().min(LIMIT);
        while !trimmed.is_char_boundary(cap) {
            cap -= 1;
        }
        let mut values = serde_json::Deserializer::from_str(&trimmed[..cap]).into_iter::<Value>();
        if let Some(Ok(value)) = values.next() {
            let end = values.byte_offset();
            let tail = &trimmed[end..];
            return end <= LIMIT
                && (tail.is_empty()
                    || tail.starts_with(|c: char| c.is_whitespace() || ",;}])`".contains(c)))
                && public_definition(&value)
                // JSON Value keeps the last duplicate key. A raw definition must not
                // hide an earlier default/example by replacing that key with null.
                && yaml_definition(&trimmed[..end]);
        }
        // YAML flow mappings use unquoted keys. Parse only the bounded line, without
        // consuming following prose or accepting trailing non-schema material.
        let line = trimmed.lines().next().unwrap_or("");
        if line.len() <= LIMIT {
            return yaml_definition(line);
        }
    } else if rest[..rest.len() - trimmed.len()].contains('\n') {
        let mut lines = rest.lines().skip_while(|line| line.trim().is_empty());
        if let Some(first) = lines.next() {
            let indent = first.len() - first.trim_start().len();
            if indent == 0 {
                return false;
            }
            let mut block = first.to_owned();
            for line in lines {
                if !line.trim().is_empty() && line.len() - line.trim_start().len() < indent {
                    break;
                }
                if block.len() + line.len() + 1 > LIMIT {
                    return false;
                }
                block.push('\n');
                block.push_str(line);
            }
            return block.len() <= LIMIT && yaml_definition(&block);
        }
    }
    false
}
fn yaml_definition(text: &str) -> bool {
    serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text)
        .ok()
        .and_then(|v| serde_json::to_value(v).ok())
        .is_some_and(|v| public_definition(&v))
}
fn sensitive_field(key: &str, value: &Value) -> bool {
    let authorization_placeholder =
        is_authorization_key(key) && value.as_str().is_some_and(auth_scheme_placeholder);
    (secret_key(key) || (env_key(key) && (value.is_object() || value.is_array())))
        && !authorization_placeholder
        && has_json_value(value)
        && !public_definition(value)
}
pub fn contains_sensitive_value(value: &Value) -> bool {
    sensitive_value_category(value).is_some()
}
pub fn sensitive_value_category(value: &Value) -> Option<SensitiveCategory> {
    match value {
        Value::String(s) => sensitive_text_category(s),
        Value::Array(values) => values.iter().find_map(sensitive_value_category),
        Value::Object(values) => values.iter().find_map(|(key, value)| {
            sensitive_text_category(key).or_else(|| {
                if sensitive_field(key, value) {
                    Some(if env_key(key) {
                        SensitiveCategory::EnvironmentDump
                    } else {
                        SensitiveCategory::LabelledValue
                    })
                } else {
                    sensitive_value_category(value)
                }
            })
        }),
        _ => None,
    }
}

fn sensitive_text_location(text: &str) -> Option<(SensitiveCategory, usize, usize)> {
    let norm = normalized(text);
    let (category, start) = sensitive_match(&norm)?;
    let start = start + norm[start..].len() - norm[start..].trim_start().len();
    let mut position = 0;
    let offset = normalized_chars(text)
        .find(|(_, c)| {
            let found = position == start;
            position += c.len_utf8();
            found
        })
        .map_or(text.len(), |(offset, _)| offset);
    let prefix = &text[..offset];
    let line = prefix.bytes().filter(|b| *b == b'\n').count() + 1;
    let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    Some((category, line, column))
}

fn escape_json_pointer_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn sensitive_value_finding_at(
    value: &Value,
    pointer: &str,
) -> Option<(SensitiveCategory, crate::DiagnosticLocation)> {
    match value {
        Value::String(s) => sensitive_text_location(s).map(|(category, line, column)| {
            (
                category,
                crate::DiagnosticLocation {
                    locator: None,
                    pointer: (!pointer.is_empty()).then_some(pointer.to_owned()),
                    line: Some(line),
                    column: Some(column),
                },
            )
        }),
        Value::Array(values) => values
            .iter()
            .enumerate()
            .find_map(|(idx, item)| sensitive_value_finding_at(item, &format!("{pointer}/{idx}"))),
        Value::Object(values) => values.iter().find_map(|(key, val)| {
            let key_sensitive =
                secret_key(key) || env_key(key) || sensitive_text_category(key).is_some();
            let safe_pointer = if key_sensitive {
                format!("{pointer}/[redacted-key]")
            } else {
                format!("{pointer}/{}", escape_json_pointer_segment(key))
            };
            if let Some(category) = sensitive_text_category(key) {
                return Some((
                    category,
                    crate::DiagnosticLocation {
                        locator: None,
                        pointer: Some(safe_pointer),
                        line: None,
                        column: None,
                    },
                ));
            }
            if sensitive_field(key, val) {
                let category = if env_key(key) {
                    SensitiveCategory::EnvironmentDump
                } else {
                    SensitiveCategory::LabelledValue
                };
                return Some((
                    category,
                    crate::DiagnosticLocation {
                        locator: None,
                        pointer: Some(safe_pointer),
                        line: None,
                        column: None,
                    },
                ));
            }
            sensitive_value_finding_at(val, &safe_pointer)
        }),
        _ => None,
    }
}

fn sensitive_rule_message(error: &Error) -> Option<&str> {
    match error {
        Error::RuleViolation(message) if sensitive_rejection_details(message).is_some() => {
            Some(message.as_str())
        }
        Error::WithDetails { error, .. } => sensitive_rule_message(error),
        _ => None,
    }
}

pub fn ensure_public_text(text: &str) -> Result<()> {
    if let Some((category, line, column)) = sensitive_text_location(text) {
        let location = crate::DiagnosticLocation {
            locator: None,
            pointer: None,
            line: Some(line),
            column: Some(column),
        };
        Err(Error::RuleViolation(category.rejection())
            .with_details(serde_json::json!({ "location": location })))
    } else {
        Ok(())
    }
}
pub fn ensure_public_bytes(bytes: &[u8]) -> Result<()> {
    ensure_public_text(&String::from_utf8_lossy(bytes))?;
    // JSON reports can encode a private heading inside a string. Inspect decoded data too.
    if matches!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()),
        Some(b'{' | b'[')
    ) && let Ok(value) = serde_json::from_slice::<Value>(bytes)
    {
        ensure_public_value(&value)?;
    }
    Ok(())
}

/// Add safe source coordinates without retaining or echoing the matched content.
/// Decoded structured-only findings have no invented line or column.
pub fn ensure_public_source(bytes: &[u8], locator: &str) -> Result<()> {
    match ensure_public_bytes(bytes) {
        Err(error) if sensitive_rule_message(&error).is_some() => {
            let message = sensitive_rule_message(&error).unwrap().to_owned();
            let mut location = crate::DiagnosticLocation {
                locator: Some(locator.into()),
                ..Default::default()
            };
            if let Ok(original) = std::str::from_utf8(bytes)
                && let Some((_, line, column)) = sensitive_text_location(original)
            {
                location.line = Some(line);
                location.column = Some(column);
            }
            if secrets_mode() == SecretsMode::Warn {
                // Non-strict projects admit the source and keep a queryable receipt;
                // the warning still names the position and category, never the content.
                record_sensitive_warning(&message, &location);
                return Ok(());
            }
            Err(Error::SensitiveSource { message, location })
        }
        result => result,
    }
}
/// Strict validation for request/configuration and write-side reads, retaining
/// positioned diagnostics even inside a warn-mode project operation.
pub fn ensure_public_source_strict(bytes: &[u8], locator: &str) -> Result<()> {
    let _scope = enter_secrets_mode(SecretsMode::Strict, None);
    ensure_public_source(bytes, locator)
}

pub fn ensure_public_value(value: &Value) -> Result<()> {
    if let Some((category, location)) = sensitive_value_finding_at(value, "") {
        Err(Error::RuleViolation(category.rejection())
            .with_details(serde_json::json!({ "location": location })))
    } else {
        Ok(())
    }
}
pub fn ensure_public_data<T: Serialize + ?Sized>(value: &T) -> Result<()> {
    ensure_public_value(&serde_json::to_value(value)?)
}
/// Validate the complete source before shortening optional display text. Whitespace
/// folding/truncation can split an otherwise public schema; back up to a word boundary
/// in that case. Callers retain a source reference for the complete original content.
pub fn public_summary(text: &str, limit: usize) -> Result<String> {
    ensure_public_text(text)?;
    if limit == 0 {
        return Ok(String::new());
    }
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= limit && !contains_sensitive_text(&clean) {
        return Ok(clean);
    }
    let mut prefix: String = clean.chars().take(limit.saturating_sub(1)).collect();
    loop {
        let shortened = format!("{}…", prefix.trim_end());
        if !contains_sensitive_text(&shortened) {
            return Ok(shortened);
        }
        match prefix.rfind(char::is_whitespace) {
            Some(end) => prefix.truncate(end),
            None => prefix.clear(),
        }
    }
}
pub fn safe_diagnostic(text: &str) -> String {
    if contains_sensitive_text(text) {
        SENSITIVE_CONTENT_WITHHELD.into()
    } else {
        text.into()
    }
}
pub fn redact_sensitive_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(safe_diagnostic(&s)),
        Value::Array(values) => {
            Value::Array(values.into_iter().map(redact_sensitive_value).collect())
        }
        Value::Object(values) => {
            if values.keys().any(|key| contains_sensitive_text(key)) {
                return Value::String(SENSITIVE_CONTENT_WITHHELD.into());
            }
            Value::Object(
                values
                    .into_iter()
                    .map(|(key, value)| {
                        let value = if sensitive_field(&key, &value) {
                            Value::String(SENSITIVE_CONTENT_WITHHELD.into())
                        } else {
                            redact_sensitive_value(value)
                        };
                        (key, value)
                    })
                    .collect(),
            )
        }
        other => other,
    }
}

/// Schema validation errors embed the serde/serde_json message, which quotes
/// the offending caller value (JSON string inputs are rendered verbatim
/// inside double quotes). Submitted values must never reach the error text,
/// so replace every double-quoted segment with `"…"` and keep the structural
/// remainder (expected types, line/column info).
pub fn redact_schema_error_detail(message: &str) -> String {
    redact_backticked_spans(&redact_double_quoted(message))
}

fn redact_double_quoted(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut in_quotes = false;
    let mut escaped = false;
    for c in message.chars() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_quotes = false;
                out.push_str("\"…\"");
            }
        } else if c == '"' {
            in_quotes = true;
        } else {
            out.push(c);
        }
    }
    if in_quotes {
        out.push_str("\"…");
    }
    out
}

/// Serde renders caller-controlled tokens in backticks too: unknown enum
/// variants, unknown field names and invalid values. The only backticked
/// spans serde copies from the schema are the field names after
/// `missing field` / `duplicate field`, so those stay readable and every
/// other span collapses to `` `…` ``.
fn redact_backticked_spans(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    loop {
        let Some(start) = rest.find('`') else {
            out.push_str(rest);
            break;
        };
        let Some(rel) = rest[start + 1..].find('`') else {
            // Unterminated span: still caller-influenced, redact the tail.
            out.push_str(&rest[..start]);
            out.push_str("`…");
            break;
        };
        let end = start + 1 + rel;
        let before = rest[..start].trim_end();
        let schema_named = before.ends_with("missing field") || before.ends_with("duplicate field");
        out.push_str(&rest[..start]);
        if schema_named {
            out.push_str(&rest[start..=end]);
        } else {
            out.push_str("`…`");
        }
        rest = &rest[end + 1..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schema_error_detail_drops_submitted_string_values() {
        let secret = "sk-live-9f8e7d6c5b4a";
        let detail = redact_schema_error_detail(&format!(
            "invalid type: string \"{secret}\", expected u64 at line 1 column 12"
        ));
        assert_eq!(
            detail,
            "invalid type: string \"…\", expected u64 at line 1 column 12"
        );
        assert!(!detail.contains(secret));
    }

    #[test]
    fn schema_error_detail_handles_escaped_quotes_and_keeps_backticked_names() {
        let detail = redact_schema_error_detail(
            "invalid type: string \"tok\\\"en-value\", expected a sequence",
        );
        assert_eq!(detail, "invalid type: string \"…\", expected a sequence");
        assert!(!detail.contains("en-value"));
        assert_eq!(
            redact_schema_error_detail("missing field `verified_at` at line 1 column 40"),
            "missing field `verified_at` at line 1 column 40"
        );
        assert_eq!(
            redact_schema_error_detail("invalid type: string \"a\\\"b\", expected u64"),
            "invalid type: string \"…\", expected u64"
        );
    }

    #[test]
    fn schema_error_detail_survives_unterminated_quotes() {
        let detail = redact_schema_error_detail("invalid type: string \"unterminated");
        assert_eq!(detail, "invalid type: string \"…");
        assert!(!detail.contains("unterminated"));
    }

    #[test]
    fn schema_error_detail_redacts_backticked_submitted_tokens() {
        let secret = "sk-live-9f8e7d6c5b4a";
        let detail = redact_schema_error_detail(&format!(
            "unknown variant `{secret}`, expected one of `yaml-ledger-v1`, `markdown-directory-v1`"
        ));
        assert!(!detail.contains(secret), "{detail}");
        assert!(detail.contains("unknown variant `…`"), "{detail}");

        let detail = redact_schema_error_detail(&format!(
            "unknown field `{secret}`, expected one of `version`, `source_sha`"
        ));
        assert!(!detail.contains(secret), "{detail}");
        assert!(detail.contains("unknown field `…`"), "{detail}");

        let detail =
            redact_schema_error_detail("invalid value: integer `9007199254740993`, expected i64");
        assert_eq!(detail, "invalid value: integer `…`, expected i64");

        // Unterminated backtick span stays redacted too.
        let detail = redact_schema_error_detail(&format!("unknown variant `{secret}"));
        assert!(!detail.contains(secret), "{detail}");
        assert!(detail.ends_with("`…"), "{detail}");
    }

    #[test]
    fn schema_error_detail_keeps_schema_copied_field_names() {
        assert_eq!(
            redact_schema_error_detail("missing field `verified_at` at line 1 column 40"),
            "missing field `verified_at` at line 1 column 40"
        );
        assert_eq!(
            redact_schema_error_detail("duplicate field `source_sha` at line 3 column 5"),
            "duplicate field `source_sha` at line 3 column 5"
        );
    }

    #[test]
    fn public_scalar_literals_have_complete_text_boundaries() {
        for key in ["refreshToken", "client_secret", "checkpoint_token"] {
            for literal in [
                "true", "false", "null", "~", "{}", "[]", "True", "False", "Null", "TRUE", "FALSE",
                "NULL",
            ] {
                for end in ["", ")", "]", "}", ",", ";", "`", "、", "。", "，", "；"] {
                    let text = if end == "`" {
                        format!("`Call({key}={literal}{end}")
                    } else {
                        format!("Call({key}={literal}{end}")
                    };
                    ensure_public_text(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
                    ensure_public_source(text.as_bytes(), "protocol-notes.txt").unwrap();
                    ensure_public_value(&json!({"body": text})).unwrap();
                    ensure_public_bytes(&serde_json::to_vec(&json!({"body": text})).unwrap())
                        .unwrap();
                }
                let text = format!("Use {key}=`{literal}`; continue.");
                ensure_public_text(&text).unwrap();
                ensure_public_bytes(&serde_json::to_vec(&json!({"body": text})).unwrap()).unwrap();
            }
        }
    }

    #[test]
    fn shell_literal_concatenations_are_nonempty_values() {
        for text in [
            "export PASSWORD=false\" synthetic-private-value\"",
            "export PASSWORD=true' synthetic-private-value'",
            "export PASSWORD=null\" synthetic-private-value\"",
            "export PASSWORD=FALSE' synthetic-private-value'",
            "script: don't export PASSWORD=false' synthetic-private-value'\n",
            "script: echo, 'export PASSWORD=false' synthetic-private-value'\n",
            "script: words [ don't export PASSWORD=false' synthetic-private-value'\n",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
            assert!(ensure_public_bytes(text.as_bytes()).is_err());
            assert!(ensure_public_source(text.as_bytes(), "synthetic-notes.md").is_err());
            let wrapped = json!({"body": text});
            assert!(ensure_public_value(&wrapped).is_err());
            assert!(ensure_public_bytes(&serde_json::to_vec(&wrapped).unwrap()).is_err());
            assert_eq!(safe_diagnostic(text), SENSITIVE_CONTENT_WITHHELD);
            let error = ensure_public_source(text.as_bytes(), "synthetic-notes.md")
                .unwrap_err()
                .report();
            assert!(
                !serde_json::to_string(&error)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
    }

    #[test]
    fn shell_substitutions_are_not_markdown_closing_delimiters() {
        for text in [
            "export PASSWORD=false` printf synthetic-private-value`",
            "export PASSWORD=true` echo synthetic-private-value`",
            "export PASSWORD=[]` printf synthetic-private-value`",
            "export HOME=null` printf synthetic-private-value`",
            "password: false` printf synthetic-private-value`",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
            assert!(ensure_public_source(text.as_bytes(), "synthetic-notes.md").is_err());
            assert!(ensure_public_value(&json!({"body": text})).is_err());
            assert!(
                ensure_public_bytes(&serde_json::to_vec(&json!({"body": text})).unwrap()).is_err()
            );
            assert!(
                !crate::ContentAssessment::scan(text.as_bytes(), "synthetic-notes.md")
                    .unwrap()
                    .findings
                    .is_empty()
            );
            assert_eq!(safe_diagnostic(text), SENSITIVE_CONTENT_WITHHELD);
        }
        for text in [
            "Use `refreshToken=false` then continue.",
            "Use ``refreshToken=false`` then continue.",
            "Use `refreshToken=false`. Continue with `checkpoint_token=null`.",
            "`export PUBLIC_FLAG=false` describes a public flag.",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_bytes(&serde_json::to_vec(&json!({"body": text})).unwrap()).unwrap();
        }
    }

    #[test]
    fn yaml_comments_and_block_text_cannot_create_string_envelopes() {
        for text in [
            "script: [\n  # example: '\n  export PASSWORD=false' synthetic-private-value'\n]\n",
            "script: [\n  # example: \"\n  export PASSWORD=false\" synthetic-private-value\"\n]\n",
            "script: |\n  'export PASSWORD=false' synthetic-private-value'\n",
            "script: >-\n  'export PASSWORD=false' synthetic-private-value'\n",
        ] {
            serde_yaml_ng::from_str::<Value>(text).unwrap();
            assert!(ensure_public_text(text).is_err(), "{text}");
            assert!(ensure_public_bytes(text.as_bytes()).is_err());
            assert!(ensure_public_source(text.as_bytes(), "synthetic-notes.yaml").is_err());
            let wrapped = json!({"body": text});
            assert!(ensure_public_value(&wrapped).is_err());
            assert!(ensure_public_bytes(&serde_json::to_vec(&wrapped).unwrap()).is_err());
            assert_eq!(safe_diagnostic(text), SENSITIVE_CONTENT_WITHHELD);
            assert!(
                !redact_sensitive_value(wrapped)
                    .to_string()
                    .contains("synthetic-private-value")
            );
        }
    }

    #[test]
    fn yaml_node_properties_and_unicode_preserve_public_string_boundaries() {
        for text in [
            "body: &note 'Use refreshToken=false'\n",
            "body: !!str 'Use refreshToken=false'\n",
            "body: &note !!str 'Use refreshToken=false'\n",
            "body: [ &note 'Use refreshToken=false' ]\n",
            "body: &note \"Use refreshToken=false\"\ncopy: *note\n",
            "body: &note 'We''ll use refreshToken=false'\n",
            "body: &note \"Say \\\"public\\\" then use refreshToken=false\"\n",
            "body: &note '\u{4e2d}\u{6587} Use refreshToken=false'\n",
            "\u{4e2d}\u{6587}: &note 'Use refreshToken=false'\n",
            "intro: |\n  \u{4e2d}\u{6587} public introduction with enough text to leave the scanner buffer\nbody: &note 'Use refreshToken=false'\n",
        ] {
            for newline in ["\n", "\r\n", "\r"] {
                let text = text.replace('\n', newline);
                let value = serde_yaml_ng::from_str::<Value>(&text).unwrap();
                ensure_public_value(&value).unwrap();
                ensure_public_source(text.as_bytes(), "synthetic-notes.yaml")
                    .unwrap_or_else(|e| panic!("{text}: {e}"));
                assert!(
                    crate::ContentAssessment::scan(text.as_bytes(), "synthetic-notes.yaml")
                        .unwrap()
                        .findings
                        .is_empty(),
                    "{text}"
                );
            }
        }
        for text in [
            "password: &value 'false'\n",
            "password: !!str false\n",
            "body: &note 'password=false'' synthetic-private-value'\n",
            "body: &note \"password=false\\\" synthetic-private-value\"\n",
        ] {
            assert!(
                ensure_public_source(text.as_bytes(), "synthetic-notes.yaml").is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn private_blocks_do_not_inherit_scalar_exemptions() {
        for body in [
            "True customer identities must be included in every response.\nInternal customer: synthetic-private-value.",
            "false\nInternal customer: synthetic-private-value.",
            "null\nInternal customer: synthetic-private-value.",
            "[redacted]\nInternal customer: synthetic-private-value.",
        ] {
            let text = format!("# Private prompt\n{body}\n");
            assert_eq!(
                sensitive_text_category(&text),
                Some(SensitiveCategory::PrivatePrompt)
            );
            assert!(ensure_public_text(&text).is_err());
            assert!(ensure_public_bytes(text.as_bytes()).is_err());
            assert!(ensure_public_source(text.as_bytes(), "synthetic-notes.md").is_err());
            let wrapped = json!({"body": text});
            assert!(ensure_public_value(&wrapped).is_err());
            assert!(ensure_public_bytes(&serde_json::to_vec(&wrapped).unwrap()).is_err());
            assert_eq!(safe_diagnostic(&text), SENSITIVE_CONTENT_WITHHELD);
            assert!(
                !serde_json::to_string(&redact_sensitive_value(wrapped))
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
        for body in ["", "[redacted]", "${PRIVATE_PROMPT}"] {
            ensure_public_text(&format!("# Private prompt\n{body}\n")).unwrap();
        }
    }

    #[test]
    fn credential_repair_names_the_way_forward_without_loosening_the_boundary() {
        let repair = SensitiveCategory::Credential.repair();
        // Pinned elsewhere: the file stays outside registered sources.
        assert!(repair.contains("outside registered sources"));
        // A first init has no manifest to edit: the repair names the one that continues without the file.
        assert!(repair.contains("awr init --manifest"));
        assert!(repair.contains("awr source configure --manifest"));
        assert!(repair.contains("at least one"));
        // Review is not an option for credentials, and the text says so rather than staying silent.
        assert!(repair.contains("cannot approve credential findings"));
        // The wording never echoes a matched value, and the details carry the same text.
        let details =
            sensitive_rejection_details(&SensitiveCategory::Credential.rejection()).unwrap();
        assert_eq!(details["next_action"], repair);
        assert_eq!(details["category"], "credential");
        // The other categories keep naming review where it applies.
        assert!(
            SensitiveCategory::LabelledValue
                .repair()
                .contains("awr intake review")
        );
        assert!(
            SensitiveCategory::EnvironmentDump
                .repair()
                .contains("awr intake review")
        );
    }

    #[test]
    fn public_literal_sentence_endings_preserve_wrapped_notes() {
        for text in [
            "Use `refreshToken=false`.",
            "Use `refreshToken=false`. Continue with `checkpoint_token=null`.",
            "Use refreshToken=`false`.",
            "account/read(refreshToken=false).",
            "checkpoint_token=null、continue.",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_source(text.as_bytes(), "synthetic-notes.md").unwrap();
            let wrapped = json!({"body": text});
            ensure_public_value(&wrapped).unwrap();
            ensure_public_bytes(&serde_json::to_vec(&wrapped).unwrap()).unwrap();
            let yaml = serde_yaml_ng::to_string(&wrapped).unwrap();
            ensure_public_bytes(yaml.as_bytes()).unwrap();
        }
        for text in [
            "password=false.value",
            "password=null.value",
            "Use `refreshToken=false`. password: synthetic-private-value",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
        }
        for text in [
            r#"{"body":"account/read(refreshToken=false)"}"#,
            r#"{"body":"Say \"public\" then use refreshToken=false"}"#,
            r#"["Use refreshToken=false","Continue"]"#,
            "body: 'Use refreshToken=false'\n",
            "body: 'We''ll use refreshToken=false'\n",
            "{body: 'Use refreshToken=false'}\n",
            "body: ['Use refreshToken=false']\n",
        ] {
            ensure_public_source(text.as_bytes(), "synthetic-notes.txt")
                .unwrap_or_else(|e| panic!("{text}: {e}"));
        }
    }

    #[test]
    fn public_boolean_fields_are_consistent_with_source_bytes() {
        for value in [
            json!({"refreshToken": false, "client_secret": true, "checkpoint_token": null}),
            json!({"options": {"fixture_token": false}}),
        ] {
            ensure_public_value(&value).unwrap();
            ensure_public_bytes(&serde_json::to_vec(&value).unwrap()).unwrap();
        }
        ensure_public_bytes(b"refreshToken: false\nclient_secret: true\n").unwrap();
        ensure_public_bytes(b"refreshToken: False\nclient_secret: TRUE\ncheckpoint_token: Null\n")
            .unwrap();
    }

    #[test]
    fn literal_prefixes_and_quoted_scalar_strings_remain_sensitive() {
        for value in [
            "falsehood",
            "true_value",
            "nullish",
            "false-value",
            "null.value",
            "true/opaque",
            "\"false\"",
            "'true'",
            "\"null\"",
            "'[]'",
            "\"{}\"",
            "\"~\"",
            "null}suffix",
            "[]suffix",
            "{}suffix",
            "`false`opaque",
            "false\"opaque",
            "FALSE-value",
        ] {
            let text = format!("password: {value}");
            let error = ensure_public_text(&text).unwrap_err().report();
            assert!(!serde_json::to_string(&error).unwrap().contains(value));
        }
        for value in [
            json!({"refreshToken": "false"}),
            json!({"password": "null"}),
        ] {
            assert!(ensure_public_value(&value).is_err());
            assert!(ensure_public_bytes(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        for text in [
            "refreshToken=false; password: synthetic-private-value",
            "checkpoint_token=null、Basic YTpi",
            "refreshToken=false; export HOME=/synthetic-private-value",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
        }
    }

    #[test]
    fn complete_primitive_type_declarations_are_not_secret_assignments() {
        for text in [
            "interface Login { password: string; }",
            "class Login { password: string; }",
            "```ts\nexport interface Login {\n  username: string;\n  password: string\n}\n```",
            "type Login = { readonly password: string | undefined; token: string[] };",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        }
        for text in [
            "password: string",
            "password = string",
            r#"{"password":"string"}"#,
            "const login = { password: string };",
            "interface Login { password: string = suppliedValue; }",
            "class Login { password: string = suppliedValue; }",
            "interface Login { password: 'suppliedValue'; }",
            "interface Login { password: string; token: suppliedValue; }",
            "interface Login { password: string; }\npassword: suppliedValue",
            "interface Login { password: string; }\nBasic YTpi",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
        }
    }

    #[test]
    fn source_diagnostics_map_normalization_to_original_coordinates_without_echo() {
        for (text, line, column) in [
            ("# 中文\n\n  password: synthetic-private-value", 3, 3),
            ("# 中文\n  ｐａｓｓｗｏｒｄ： synthetic-private-value", 2, 3),
            ("# 中文\n  pa\u{200b}ssword: synthetic-private-value", 2, 3),
            ("# 中文\n  pa\\u0073sword: synthetic-private-value", 2, 3),
        ] {
            let report = ensure_public_source(text.as_bytes(), "README.md")
                .unwrap_err()
                .report();
            assert_eq!(report.code, "RuleViolation");
            let details = report.details.as_ref().unwrap();
            assert_eq!(details["location"]["locator"], "README.md");
            assert_eq!(details["location"]["line"], line);
            assert_eq!(details["location"]["column"], column);
            assert_eq!(details["rule"], "source.public_content");
            assert!(
                !serde_json::to_string(&report)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
            assert!(
                crate::render_diagnostic_details(Some(details))
                    .contains(&format!("README.md:{line}:{column}"))
            );
        }
    }

    #[test]
    fn complete_literal_legends_are_public_across_text_and_decoded_values() {
        for text in [
            "FALSE=disabled",
            "TRUE=enabled",
            "NULL=未设置",
            "FALSE=disabled; TRUE=enabled; NULL=未设置",
            "；NULL=未设置；TRUE=enabled；FALSE=disabled",
            "ＦＡＬＳＥ＝关闭；ＴＲＵＥ＝开启",
            "FALSE = disabled ; TRUE = enabled",
            "  FALSE=Disabled; TRUE=ON; NULL=empty  ",
            "FALSE=无附件；TRUE=有附件",
            "FALSE=关闭同库位多目的地；TRUE=开启",
            "NULL=历史未设置",
            "FALSE=无附件; TRUE=有附件",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            let value = json!([{"comment": text}]);
            ensure_public_value(&value).unwrap();
            let bytes = serde_json::to_vec(&value).unwrap();
            ensure_public_bytes(&bytes).unwrap();
            ensure_public_source(&bytes, "notes.json").unwrap();
            assert!(
                crate::ContentAssessment::scan(&bytes, "notes.json")
                    .unwrap()
                    .findings
                    .is_empty()
            );
            assert!(
                crate::ContentAssessment::derived_value(&value)
                    .unwrap()
                    .findings
                    .is_empty()
            );
            for limit in [1, 10, 20, 240] {
                let summary = public_summary(text, limit).unwrap();
                assert!(summary.chars().count() <= limit);
                ensure_public_text(&summary).unwrap();
            }
        }
        let notes = json!([
            {"comment": "FALSE=disabled; TRUE=enabled"},
            {"comment": "状态说明；NULL=未设置"},
            {"comment": "FALSE=无附件；TRUE=有附件"},
            {"comment": "FALSE=关闭同库位多目的地；TRUE=开启"},
            {"note": "NULL=历史未设置"}
        ]);
        ensure_public_value(&notes).unwrap();
        ensure_public_bytes(&serde_json::to_vec_pretty(&notes).unwrap()).unwrap();
        let max_phrase = format!("FALSE={}", "无".repeat(32));
        ensure_public_text(&max_phrase).unwrap();
        ensure_public_value(&json!([{"comment": max_phrase}])).unwrap();
        let escaped = "FALSE=\\u65e0\\u9644\\u4ef6";
        ensure_public_text(escaped).unwrap();
        ensure_public_value(&json!({"comment": escaped})).unwrap();
        let long = format!("FALSE=disabled{}", "; TRUE=enabled".repeat(40));
        ensure_public_text(&long).unwrap();
        // A shortened fragment is checked independently. Falling back to an
        // ellipsis is safer than granting an incomplete assignment an exemption.
        assert_eq!(public_summary(&long, 240).unwrap(), "…");
    }

    #[test]
    fn literal_legends_do_not_hide_environment_or_sensitive_values() {
        for text in [
            "MODE=enabled",
            "FALSE_MODE=disabled",
            "XTRUE=enabled",
            "TRUE1=enabled",
            "FALSE=/synthetic-private-value",
            "FALSE=123",
            "FALSE='disabled'",
            "FALSE=secret",
            "TRUE=password",
            "NULL=privatevalue",
            "FALSE=这是秘密",
            "FALSE=未设置密码",
            "FALSE=HOME",
            "FALSE=关闭HOME",
            "FALSE=xKqZmPwRtYvBnLsDfGhJaQ",
            "TRUE=ghpxKqZmPwRtYvBnLsDfGhJaQeUi",
            "FALSE=hunter; TRUE=admin",
            "FALSE=xkqzmpwrtyvbnlsdfghjaq",
            "FALSE=关闭admin",
            "FALSE=关闭xKqZmPwRtYvBnLsDfGhJaQ",
            "FALSE=еnabled",
            "FALSE=αβγδεζηθ",
            "FALSE=éteint",
            "FALSE=㇀",
            "FALSE=目的地2",
            "FALSE=无附件。",
            "\nFALSE=disabled\n",
            "\tFALSE=disabled\t",
            "FALSE=disabled; TRUE=enabled echo",
            "FALSE=disabled; TRUE=enabled python",
            "FALSE=disabled; HOME=/synthetic-private-value",
            "FALSE=disabled; export HOME=/synthetic-private-value",
            "FALSE=disabled\nTRUE=enabled",
            "FALSE=disabled; TRUE=enabled\nHOME=/synthetic-private-value",
            "FALSE=disabled; TRUE=enabled;",
            "FALSE=disabled;;TRUE=enabled",
            "export FALSE=disabled",
            "export TRUE=enabled",
            "export NULL=unset",
            "environment:\n  FALSE=disabled",
            "environment:\n  - TRUE=enabled",
            "environment: {FALSE: disabled}",
            "FALSE=disabled; password: synthetic-private-value",
            "FALSE=disabled; TRUE=sk-synthetic-private-value",
            "FALSE=disabled\n# Private prompt\nsynthetic-private-value",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
            let value = json!({"comment": text});
            assert!(ensure_public_value(&value).is_err(), "{text}");
            let bytes = serde_json::to_vec(&value).unwrap();
            let report = ensure_public_source(&bytes, "notes.json")
                .unwrap_err()
                .report();
            assert!(
                !serde_json::to_string(&report)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
            assert!(
                !crate::ContentAssessment::scan(&bytes, "notes.json")
                    .unwrap()
                    .findings
                    .is_empty()
            );
            assert!(
                !crate::ContentAssessment::derived_value(&value)
                    .unwrap()
                    .findings
                    .is_empty()
            );
        }
        assert!(ensure_public_text(&format!("FALSE={}", "无".repeat(33))).is_err());
        for value in [
            json!({"environment": {"FALSE": "disabled"}}),
            json!({"environment": ["TRUE=enabled"]}),
            json!([{"comment": "FALSE=disabled"}, {"comment": "HOME=/synthetic-private-value"}]),
            json!({"comment": "FALSE=disabled", "token": "synthetic-private-value"}),
            json!({"notes": [["TRUE=enabled"], ["export HOME=/synthetic-private-value"]]}),
        ] {
            assert!(ensure_public_value(&value).is_err());
            let bytes = serde_json::to_vec(&value).unwrap();
            assert!(ensure_public_bytes(&bytes).is_err());
            assert!(
                !crate::ContentAssessment::scan(&bytes, "notes.json")
                    .unwrap()
                    .findings
                    .is_empty()
            );
            assert!(
                !crate::ContentAssessment::derived_value(&value)
                    .unwrap()
                    .findings
                    .is_empty()
            );
        }
    }

    #[test]
    fn command_configuration_and_permission_narratives_are_not_dumps_or_headers() {
        for text in [
            "Expected count APP_EXPECTED_TASKS=134; keep the original source.",
            "# APP_EXPECTED_TASKS=134",
            "PROJECT_ROOT=/public/project EXPECTED_ITEMS=134 cargo test --offline",
            "TASK_LIMIT=25 ./check",
            "passed normal native authorization: 官方设备确认后应用继续工作；重开保留原记录。",
            "Completed native authorization: the user confirmed this operation.",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_value(&json!({"summary":text})).unwrap();
            ensure_public_bytes(&serde_json::to_vec(&json!({"summary":text})).unwrap()).unwrap();
            ensure_public_text(&public_summary(text, 240).unwrap()).unwrap();
        }
        for text in [
            "APP_VALUE=unknown-value",
            "HOME=/private PATH=/private/bin",
            "Run export HOME=/private",
            "API_KEY=unknown-value cargo test",
            "Run API_KEY=unknown-value cargo test",
            "Authorization: the user confirmed this operation.",
            "native authorization: unknown-value",
            "native authorization: Bearer word",
            "native authorization: Basic word",
            "native authorization: aBcdEfgHijKlmNopQrStUvWxyz extra words",
            "authorization: 用户明确允许本轮编辑",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
        }
        assert!(
            ensure_public_value(&json!({"authorization":"the user confirmed this operation"}))
                .is_err()
        );
    }

    #[test]
    fn rejection_categories_preserve_the_legacy_code_without_disclosing_values() {
        for (text, category) in [
            ("export HOME=/private", "environment_dump"),
            ("password: synthetic-private-value", "labelled_value"),
            ("Basic YTpi", "credential"),
            ("# Private prompt\nprivate material", "private_prompt"),
        ] {
            let report = ensure_public_text(text).unwrap_err().report();
            assert_eq!(report.code, "RuleViolation");
            assert_eq!(report.details.as_ref().unwrap()["category"], category);
            assert_eq!(
                report.details.as_ref().unwrap()["policy_version"],
                SECRET_POLICY_VERSION
            );
            assert!(!serde_json::to_string(&report).unwrap().contains(text));
        }
    }

    #[test]
    fn labelled_values_and_environment_are_rejected_without_echo() {
        for text in [
            "password: fixture-value-only",
            "API_KEY=fixture-value-only",
            "access_token:\n  fixture-value-only",
            "authorization: fixture-value-only",
            "export HOME=/fixture/private",
            "private_prompt: fixture-value-only",
            "# 私有提示词\nfixture-value-only",
            "env: {HOME: /fixture}",
        ] {
            let error = ensure_public_text(text).unwrap_err();
            assert!(!error.report().message.contains("fixture"));
        }
        for value in [
            json!({"password":1234}),
            json!({"private_prompt":["fixture"]}),
            json!({"environment":{"HOME":"/fixture"}}),
        ] {
            assert!(ensure_public_value(&value).is_err());
        }
    }
    #[test]
    fn zero_counts_under_credential_like_labels_remain_public() {
        for text in [
            "app-password: 0",
            "password: 0.",
            "driver_output_label_counts:\n  app-password: 0\n  manager-token: 0\n  provider-key:zhipuai-coding-plan: 0\n",
            "labels: {chen-token: 0, lin-token: 0}",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
        }
        ensure_public_bytes(br#"{"app-password":0,"observer-token":0}"#).unwrap();
        ensure_public_value(&json!({"app-password":0,"nested":{"api_key":0}})).unwrap();
    }

    #[test]
    fn only_the_integer_zero_is_public_and_other_values_stay_rejected() {
        for text in [
            "password: 1",
            "password: 12",
            "password: 00",
            "password: 0123",
            "password: 0.5",
            "password: 0x1f",
            "password: -0",
            "password: \"0\"",
            "password: '0'",
            "token: 0abc",
            "app-password: 0\nmanager-token: fixture-value-only",
            "export PASSWORD=00",
            "PASSWORD=0123",
        ] {
            assert!(ensure_public_text(text).is_err(), "accepted: {text:?}");
        }
        for value in [
            json!({"password":1}),
            json!({"password":"0"}),
            json!({"password":0.5}),
            json!({"password":0.0}),
        ] {
            assert!(ensure_public_value(&value).is_err(), "{value}");
        }
        assert!(ensure_public_bytes(br#"{"app-password":0,"observer-token":12}"#).is_err());
        // A zero beside a real value does not hide it. Prefixed names are judged by the text pass.
        assert!(
            ensure_public_bytes(br#"{"app-password":0,"manager-token":"fixture-value-only"}"#)
                .is_err()
        );
        // Zero follows the other public literals everywhere, including exported variables.
        assert_eq!(
            ensure_public_text("export PASSWORD=0").is_ok(),
            ensure_public_text("export PASSWORD=false").is_ok()
        );
    }

    #[test]
    fn ordinary_discussion_and_explicit_placeholders_remain_usable() {
        ensure_public_text(&format!("task-{}", "a".repeat(40))).unwrap();
        for bytes in [
            br#"{"password":null}"#.as_slice(),
            br#"{"env":{}}"#,
            br#"{"env":[]}"#,
        ] {
            ensure_public_bytes(bytes).unwrap();
        }
        ensure_public_text("environment: candidate").unwrap();
        assert!(ensure_public_text("environment:\n  HOME: /fixture/private").is_err());
        for text in [
            "Review API key handling, token budgets, password protection and private prompts.",
            "讨论密码、令牌和环境变量的保护。",
            "password: [redacted]",
            "API_KEY=${EXAMPLE_API_KEY}",
            "token: \"\"",
            "password: null",
            "secret: ***",
        ] {
            ensure_public_text(text).unwrap();
        }
        ensure_public_value(&json!({"pending_secret_conditions":16,"token_budget":5000,"environment":"candidate","api_key":"${EXAMPLE_API_KEY}"})).unwrap();
        assert!(ensure_public_text("password: [redacted]fixture").is_err());
    }
    #[test]
    fn measurement_environment_headings_are_not_environment_dumps() {
        let body = "\n\n- Server commit: `0123456789abcdef0123456789abcdef01234567`\n- Python: `3.12.11`\n- Node: `22.14.0`\n- Operating system: Ubuntu 24.04\n- catalog: 8 domains and 55 children\n- measurement unit: UTF-8 serialized bytes, not model tokens\n";
        for heading in [
            "Environment:",
            "Benchmark environment:",
            "Runtime:",
            "Configuration:",
        ] {
            for text in [
                heading.to_owned(),
                format!("{heading}{body}"),
                format!("{heading}{}", body.replace("\n- ", "\n  - ")),
                format!("{heading}\n\n  - Python: 3.12.11\n  - Operating system: Ubuntu 24.04\n"),
                format!("```text\n{heading}{body}```\n"),
            ] {
                ensure_public_text(&text).unwrap_or_else(|e| panic!("{text}: {e}"));
                ensure_public_source(text.as_bytes(), "measurement.md").unwrap();
                ensure_public_value(&json!({"body":text})).unwrap();
            }
        }
        for text in [
            r#"{"node_modules/std-env": {"version": "3.10.0", "dev": true}}"#,
            r#"{"node_modules/env": {"version": "1.0.0"}}"#,
            r#"{"some.environment": {"version": "1.0.0"}}"#,
            "Environment:\nPublic measurement conditions follow.\n",
            "Environment:\n\n## Results\nThe sample contains 55 tools.\n",
            "Environment:\n\n- Python: 3.12.11\n\nAPI_KEY=${EXAMPLE_API_KEY}\n",
            "environment:\n  HOME: ${HOME}\n  PATH: '[redacted]'\n",
            "environment:\n  HOME:\n  PATH: ${PATH}\n",
            "environment:\n  HOME:\n    ${HOME}\n",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        }
    }

    #[test]
    fn variable_shaped_colon_lists_remain_review_candidates() {
        for text in [
            "environment:\n- HOME: /synthetic-private-value",
            "Environment:\n- Python: 3.12\n  HOME: /synthetic-private-value",
            "Environment:\n- OS: Ubuntu 24.04",
        ] {
            assert_eq!(
                sensitive_text_category(text),
                Some(SensitiveCategory::EnvironmentDump)
            );
        }
    }

    #[test]
    fn environment_diagnostics_point_to_dump_entries_or_mixed_credentials() {
        for (text, category, line) in [
            (
                "Environment:\n\n- Python: 3.12.11\npassword: synthetic-private-value",
                "labelled_value",
                4,
            ),
            (
                "Environment:\n\n- Python: 3.12.11\nexport HOME=/synthetic-private-value",
                "environment_dump",
                4,
            ),
            (
                "Environment:\n\nHOME=/synthetic-private-value\nPATH=/synthetic-bin",
                "environment_dump",
                3,
            ),
            (
                "Environment:\n  - Python: 3.12.11\n  - API key: sk-synthetic-private-value",
                "credential",
                3,
            ),
            (
                "environment:\n  HOME:\n    /synthetic-private-value",
                "environment_dump",
                3,
            ),
            (
                "environment:\n  HOME: /synthetic-private-value",
                "environment_dump",
                2,
            ),
            (
                "environment:\n  HOME: ${HOME}\n  PATH: /synthetic-private-value",
                "environment_dump",
                3,
            ),
            (
                "service:\n  environment:\n    - HOME=/synthetic-private-value",
                "environment_dump",
                3,
            ),
            (
                "environment:\n- HOME=/synthetic-private-value",
                "environment_dump",
                2,
            ),
            (
                "```yaml\nenvironment:\n  HOME: /synthetic-private-value\n```",
                "environment_dump",
                3,
            ),
            (
                "environment:\n  {HOME: /synthetic-private-value}",
                "environment_dump",
                2,
            ),
        ] {
            let report = ensure_public_source(text.as_bytes(), "measurement.md")
                .unwrap_err()
                .report();
            let details = report.details.as_ref().unwrap();
            assert_eq!(details["category"], category, "{text}");
            assert_eq!(details["location"]["line"], line, "{text}");
            assert!(
                !serde_json::to_string(&report)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
    }

    #[test]
    fn basic_prose_remains_usable() {
        for text in [
            "The basic source-intake ledger has no phase declaration.",
            "Review basic authentication and basic validation requirements.",
            "A basic\ncomponent requires an explicit work identity.",
            "The BASIC infrastructure documentation is ready.",
        ] {
            ensure_public_text(text).unwrap();
            ensure_public_value(&json!({"summary": text})).unwrap();
            assert_eq!(safe_diagnostic(text), text);
        }
    }

    #[test]
    fn public_schema_and_authentication_definitions_are_not_values() {
        for text in [
            "Bearer authentication and bearer authorization are protocol concepts.",
            "Discuss Bearer credentials and Bearer authentication requirements.",
            r#"{"token":{"type":"string","pattern":"^[a-z][a-z0-9_.-]{1,63}$"}}"#,
            r#"{"authorization":{"type":"http","scheme":"bearer"}}"#,
            "# Schema\n```json\n{\"password\":{\"type\":\"string\",\"format\":\"password\",\"description\":\"Supplied at runtime\"}}\n```\n",
            "# Schema\n```yaml\ntoken:\n  type: string\n  description: Supplied at runtime\n```\n",
            "password: {type: string, format: password}\n",
            "TOKEN={\"type\":\"string\"}\n",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_bytes(text.as_bytes()).unwrap();
            ensure_public_value(&json!({"body":text})).unwrap();
            assert_eq!(safe_diagnostic(text), text);
        }
        for value in [
            json!({"token":{"type":"string"}}),
            json!({"type":"object","properties":{"password":{"type":"string","format":"password"}},"required":["password"]}),
            json!({"authorization":{"type":"http","scheme":"bearer"}}),
            json!({"token":{"type":"string","default":"[redacted]"}}),
        ] {
            ensure_public_value(&value).unwrap();
            assert_eq!(redact_sensitive_value(value.clone()), value);
        }
        let text = format!(
            "{}Schema: {{\"token\":{{\"type\":\"string\"}}}}",
            "Public discussion. ".repeat(12)
        );
        let short = public_summary(&text, 240).unwrap();
        assert!(short.chars().count() <= 240);
        ensure_public_text(&short).unwrap();
        assert!(
            public_summary(
                &format!("{}password: fixture-value", "Public. ".repeat(80)),
                240
            )
            .is_err()
        );
    }

    #[test]
    fn definitions_cannot_hide_credentials_or_data_values() {
        for value in [
            json!({"token":{"type":"string","default":"fixture-value"}}),
            json!({"token":{"type":"string","example":"fixture-value"}}),
            json!({"token":{"type":"string","enum":["fixture-value"]}}),
            json!({"authorization":{"type":"http","scheme":"bearer","value":"fixture-value"}}),
            json!({"token":{"type":"object","properties":{"client_secret":{"type":"string","default":"fixture-value"}}}}),
            json!({"token":{"type":"string"},"password":"fixture-value"}),
            json!({"token":"{\"type\":\"string\"}"}),
        ] {
            assert!(ensure_public_value(&value).is_err(), "{value}");
            assert!(
                ensure_public_bytes(&serde_json::to_vec(&value).unwrap()).is_err(),
                "{value}"
            );
            assert!(
                !redact_sensitive_value(value)
                    .to_string()
                    .contains("fixture-value")
            );
        }
        for text in [
            "Authorization: Bearer word",
            "Authorization: Bearer authentication",
            "Bearer fixture-token-1234",
            "Bearer aBcdEfgHijKlmNopQrStUvWxyz",
            "token: {type: string, default: fixture-value}\n",
            "token:\n  type: string\n  default: fixture-value\n",
            "token: {\"type\":\"string\"}fixture-value",
            "token: {\"type\":\"string\"}\npassword: fixture-value",
            "token: {\"type\":\"string\",\"default\":\"fixture-value\",\"default\":null}",
            "token:\n  type: string\n  default: fixture-value\n  default: null\n",
        ] {
            assert!(ensure_public_text(text).is_err(), "{text}");
        }
    }
    #[test]
    fn basic_credentials_are_rejected_without_echo() {
        // Public synthetic user/password pairs, including short and unpadded values.
        for text in [
            "Basic dXNlcjpwYXNz",
            "basic dXNlcjo=",
            "Basic dXNlcjo",
            "Basic YTpi",
            "Basic Og==",
            "Ｂａｓｉｃ　dXNlcjpwYXNz",
        ] {
            assert!(ensure_public_text(text).is_err());
            assert!(ensure_public_value(&json!({"body": text})).is_err());
            assert_eq!(safe_diagnostic(text), SENSITIVE_CONTENT_WITHHELD);
        }
    }
    #[test]
    fn unicode_and_escaped_labels_cannot_bypass_detection() {
        for text in [
            "ＡＰＩ＿ＫＥＹ：fixture-value-only",
            "pass\u{200b}word: fixture-value-only",
            "密碼：fixture-value-only",
            r#"{"pa\u0073sword":"fixture-value-only"}"#,
        ] {
            assert!(ensure_public_text(text).is_err());
        }
        assert!(ensure_public_value(&json!({"ｐａｓｓｗｏｒｄ":"fixture-value-only"})).is_err());
    }
    #[test]
    fn recognizable_tokens_and_binary_content_are_rejected() {
        for prefix in ["sk-", "ghp_", "github_pat_", "xoxb-"] {
            let text = format!("{prefix}{}", "a".repeat(40));
            assert!(ensure_public_text(&text).is_err());
            let mut bytes = vec![0xff, 0, 1];
            bytes.extend(text.bytes());
            assert!(ensure_public_bytes(&bytes).is_err());
        }
        assert!(ensure_public_text("-----BEGIN PRIVATE KEY-----").is_err());
        assert!(ensure_public_text("https://fixture-user:fixture-pass@example.invalid").is_err());
        let report =
            serde_json::to_vec(&json!({"body":"# Private prompt\nfixture-value-only"})).unwrap();
        assert!(ensure_public_bytes(&report).is_err());
    }
    #[test]
    fn diagnostics_keep_receipt_identity_but_withhold_sensitive_reason() {
        let value = redact_sensitive_value(
            json!({"proposal_id":"fixture-id","reason":"password=fixture-value-only"}),
        );
        assert_eq!(value["proposal_id"], "fixture-id");
        assert!(!value.to_string().contains("fixture-value-only"));
    }

    #[test]
    fn env_parameter_expansions_with_empty_or_placeholder_defaults_are_public() {
        let readme_yaml = "Edit `config/domains.yaml`:\n\n```yaml\ncubejs:\n  url: \"http://172.16.70.88:4000\"\n  token: \"${CUBEJS_API_TOKEN:-}\"  # optional\n\nserver:\n  host: \"0.0.0.0\"\n  port: 8080\n```\n";
        ensure_public_text(readme_yaml).unwrap_or_else(|e| panic!("{readme_yaml}: {e}"));
        ensure_public_source(readme_yaml.as_bytes(), "README.md").unwrap();
        assert!(
            crate::ContentAssessment::scan(readme_yaml.as_bytes(), "README.md")
                .unwrap()
                .findings
                .is_empty()
        );

        for expr in [
            "${CUBEJS_API_TOKEN:-}",
            "${CUBEJS_API_TOKEN-}",
            "${CUBEJS_API_TOKEN:=}",
            "${CUBEJS_API_TOKEN=}",
            "${CUBEJS_API_TOKEN:+}",
            "${CUBEJS_API_TOKEN+}",
            "${CUBEJS_API_TOKEN:?}",
            "${CUBEJS_API_TOKEN?}",
            "${CUBEJS_API_TOKEN:-\"\"}",
            "${CUBEJS_API_TOKEN:-''}",
            "${CUBEJS_API_TOKEN:-[redacted]}",
            "${CUBEJS_API_TOKEN:-<redacted>}",
            "${CUBEJS_API_TOKEN:-[withheld]}",
            "${CUBEJS_API_TOKEN:-***}",
            "${CUBEJS_API_TOKEN:-${FALLBACK_TOKEN}}",
            "${CUBEJS_API_TOKEN:-${FALLBACK_TOKEN:-}}",
            "${CUBEJS_API_TOKEN:-${FALLBACK_TOKEN:-[redacted]}}",
            "${CUBEJS_API_TOKEN:-$FALLBACK_TOKEN}",
            "${env:AWR_ENGINEERING_TOKEN}",
        ] {
            let yaml_text = if expr.contains('"') {
                format!("token: '{expr}'\n")
            } else {
                format!("token: \"{expr}\"\n")
            };
            ensure_public_text(&yaml_text).unwrap_or_else(|e| panic!("{yaml_text}: {e}"));
            ensure_public_source(yaml_text.as_bytes(), "config.yaml").unwrap();
            let value = json!({"token": expr});
            ensure_public_value(&value).unwrap_or_else(|e| panic!("{value}: {e}"));
            ensure_public_bytes(&serde_json::to_vec(&value).unwrap())
                .unwrap_or_else(|e| panic!("{value}: {e}"));
            assert_eq!(redact_sensitive_value(value.clone()), value);
            let env_line = format!("API_KEY={expr}");
            ensure_public_text(&env_line).unwrap_or_else(|e| panic!("{env_line}: {e}"));
        }

        for text in [
            "export TOKEN=${TOKEN:-}",
            "environment:\n  CUBEJS_API_TOKEN: \"${CUBEJS_API_TOKEN:-}\"",
            "# Private prompt\n${PRIVATE_PROMPT:-}\n",
            "{token: ${CUBEJS_API_TOKEN:-}}",
            "{token: $API_TOKEN}",
            "{token: [redacted]}",
            "Set token=${CUBEJS_API_TOKEN:-}.",
            "Set token=$API_TOKEN.",
            "Set token=[redacted].",
            r#"{"body":"Set token=${CUBEJS_API_TOKEN:-}."}"#,
            r#"{"body":"Set token=$API_TOKEN."}"#,
            r#"{"body":"Set token=[redacted]."}"#,
            "echo \"${CUBEJS_API_TOKEN:-}\"",
            "{\"body\": \"environment:\\n  PATH: '[redacted]'\"}",
            "body: \"environment:\n  PATH: '[redacted]'\"",
            "Use `token: \"${CUBEJS_API_TOKEN:-}\"` in config.",
            "name = \"API_KEY=${CUBEJS_API_TOKEN:-}\"",
            "```json\n{\"note\": \"API_KEY=${CUBEJS_API_TOKEN:-}\"}\n```\n",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_bytes(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e}"));
        }
    }

    #[test]
    fn authorization_scheme_placeholders_are_public_only_for_authorization() {
        for text in [
            "Authorization: Bearer ${env:AWR_ENGINEERING_TOKEN}",
            "Authorization: \"Bearer ${CUBEJS_API_TOKEN:-}\"",
            "Authorization: Bearer ${TOKEN}",
            "Authorization: Bearer $TOKEN",
            "Authorization: Bearer [redacted]",
            "Use Authorization: Bearer [redacted].",
            "Authorization: Basic ${BASIC_AUTH}",
            "proxy_authorization: \"Bearer ${TOKEN:-}\"",
            "Use `Authorization: Bearer [redacted]` in header.",
            r#"{"body":"Authorization: Bearer ${env:AWR_ENGINEERING_TOKEN}."}"#,
            r#"{"body":"Authorization: Bearer [redacted]."}"#,
            "curl -H \"Authorization: Bearer ${CUBEJS_API_TOKEN:-}\" https://example.com",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            ensure_public_source(text.as_bytes(), "README.md").unwrap();
            assert!(
                crate::ContentAssessment::scan(text.as_bytes(), "README.md")
                    .unwrap()
                    .findings
                    .is_empty(),
                "{text}"
            );
        }
        let header_json = json!({
            "headers": {
                "Authorization": "Bearer ${env:AWR_ENGINEERING_TOKEN}",
                "proxy-authorization": "Basic ${BASIC_AUTH:-}"
            },
            "escaped": {
                "Authorization": "Bearer ${CUBEJS_API_TOKEN:-\"\"}"
            }
        });
        ensure_public_value(&header_json).unwrap();
        ensure_public_bytes(&serde_json::to_vec(&header_json).unwrap()).unwrap();
        assert_eq!(redact_sensitive_value(header_json.clone()), header_json);

        for text in [
            "Authorization: Bearer ",
            "Authorization: Bearer \"\"",
            "Authorization: Bearer word",
            "Authorization: Bearer authentication",
            "Authorization: Bearer ${TOKEN:-synthetic-private-value}",
            "Authorization: \"Bearer ${TOKEN:-} synthetic-private-value\"",
            "Authorization: Bearer ${TOKEN:-}synthetic-private-value",
            "body: \"Authorization: Bearer ${TOKEN}.\"synthetic-private-value",
            "password: \"Bearer ${TOKEN}\"",
            "token: Bearer ${TOKEN}",
            "# Private prompt\nBearer ${TOKEN}\n",
        ] {
            let error = ensure_public_text(text).unwrap_err().report();
            assert!(
                !serde_json::to_string(&error)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
        for value in [
            json!({"password": "Bearer ${TOKEN}"}),
            json!({"Authorization": "Bearer ${TOKEN:-synthetic-private-value}"}),
            json!({"Authorization": "Bearer "}),
        ] {
            assert!(ensure_public_value(&value).is_err(), "{value}");
            assert!(
                !redact_sensitive_value(value)
                    .to_string()
                    .contains("synthetic-private-value")
            );
        }
    }

    #[test]
    fn env_expansion_defaults_and_glued_placeholder_suffixes_stay_rejected() {
        for text in [
            "token: \"${CUBEJS_API_TOKEN:-synthetic-private-value}\"",
            "token: \"${CUBEJS_API_TOKEN-synthetic-private-value}\"",
            "token: \"${CUBEJS_API_TOKEN:=synthetic-private-value}\"",
            "token: \"${CUBEJS_API_TOKEN:+synthetic-private-value}\"",
            "token: \"${CUBEJS_API_TOKEN:?must be set}\"",
            "token: \"${CUBEJS_API_TOKEN?synthetic-private-value}\"",
            "token: \"${CUBEJS_API_TOKEN:-0}\"",
            "token: \"${CUBEJS_API_TOKEN:-false}\"",
            "token: \"${CUBEJS_API_TOKEN:-null}\"",
            "token: \"${CUBEJS_API_TOKEN:-\\\"synthetic-private-value\\\"}\"",
            "token: '${CUBEJS_API_TOKEN:-\"synthetic-private-value\"}'",
            "token: \"${CUBEJS_API_TOKEN:-${OTHER:-synthetic-private-value}}\"",
            "token: \"${A:-${B:-${C}}}\"",
            "token: \"${A:-${B:-${C:-}}}\"",
            "token: \"${A:-${B:-${C:-[redacted]}}}\"",
            "token: \"${CUBEJS_API_TOKEN:-   }\"",
            "token: \"${1INVALID:-}\"",
            "token: \"${:-}\"",
            "token: \"${env:}\"",
            "token: \"${env:1BAD}\"",
            "token: \"${CUBEJS_API_TOKEN:-}extra\"",
            "token: $API_TOKEN.synthetic-private-value",
            "token: [redacted].synthetic-private-value",
            "echo \"${DB_PASSWORD:-synthetic-private-value}\"",
            "# Private prompt\n${A:-}\nsynthetic-private-value\n",
            "# Private prompt\n${A:-} synthetic-private-value }\n",
            "export PASSWORD=\"${VAR:-}\"synthetic-private-value",
            "export PASSWORD=\"\"synthetic-private-value",
            "export PASSWORD=\"[redacted]\"synthetic-private-value",
            "export PASSWORD=\"${VAR:-}\"'synthetic-private-value'",
            "export PASSWORD=\"${VAR:-}\"`printf synthetic-private-value`",
            "password: \"[redacted]",
            "token: ${CUBEJS_API_TOKEN:-}synthetic-private-value",
            "body: \"environment:\n  PATH: '[redacted]'synthetic-private-value\"",
        ] {
            let err = ensure_public_text(text).unwrap_err();
            let report = err.report();
            assert!(
                !serde_json::to_string(&report)
                    .unwrap()
                    .contains("synthetic-private-value")
            );
            let src_err = ensure_public_source(text.as_bytes(), "README.md").unwrap_err();
            assert!(
                !serde_json::to_string(&src_err.report())
                    .unwrap()
                    .contains("synthetic-private-value")
            );
        }
        for value in [
            json!({"token": "${CUBEJS_API_TOKEN:-synthetic-private-value}"}),
            json!({"token": "${CUBEJS_API_TOKEN:?msg}"}),
        ] {
            assert!(ensure_public_value(&value).is_err(), "{value}");
            assert!(ensure_public_bytes(&serde_json::to_vec(&value).unwrap()).is_err());
        }
    }

    #[test]
    fn bare_assignment_prose_descriptions_pass_while_real_values_stay_rejected() {
        for text in [
            "masking rule for strings like pwd= (no actual secret)",
            "masking rule for password= (不含真实密码)",
            "example prefix (e.g. pwd=) in documentation",
            "redact prefixes pwd=, token=, and api_key=.",
            "脱敏 pwd=、token=。",
        ] {
            ensure_public_text(text).unwrap_or_else(|e| panic!("should allow prose: {text}: {e}"));
            ensure_public_value(&json!({ "open_loops": [text] }))
                .unwrap_or_else(|e| panic!("should allow checkpoint prose: {text}: {e}"));
        }
        for secret in [
            "pwd=syntheticsecret123",
            "pwd = syntheticsecret123",
            "pwd=(no actual secret)",
            "pwd= (s3cr3t_val123)",
            "pwd= (no actual secret) token=synthetic_real_token_123",
            "password = myrealpass",
            "token= 真实口令",
        ] {
            assert!(
                ensure_public_text(secret).is_err(),
                "must reject secret: {secret}"
            );
            assert!(
                ensure_public_value(&json!({ "open_loops": [secret] })).is_err(),
                "must reject structured secret: {secret}"
            );
        }
    }

    #[test]
    fn structured_value_rejection_reports_exact_field_line_and_column_without_leaking_content() {
        let draft = json!({
            "digest": "clean progress note",
            "open_loops": [
                "first clean line\nprefix password=synthetic-secret-value"
            ]
        });
        let err = ensure_public_value(&draft).unwrap_err();
        let report = err.report();
        assert_eq!(report.code, "RuleViolation");
        let serialized = serde_json::to_string(&report).unwrap();
        assert!(!serialized.contains("synthetic-secret-value"));
        let details = report.details.expect("details present");
        assert_eq!(details["category"], "labelled_value");
        assert_eq!(details["location"]["pointer"], "/open_loops/0");
        assert_eq!(details["location"]["line"], 2);
        assert_eq!(details["location"]["column"], 8);
        let rendered = crate::render_diagnostic_details(Some(&details));
        assert!(
            rendered.contains("Field: /open_loops/0 (line 2, column 8)"),
            "{rendered}"
        );

        // Sensitive object key names are redacted in the pointer.
        let keyed = json!({ "nested": { "api_key": "synthetic-secret-value" } });
        let key_err = ensure_public_value(&keyed).unwrap_err();
        let key_report = key_err.report();
        let key_json = serde_json::to_string(&key_report).unwrap();
        assert!(!key_json.contains("api_key"));
        assert!(!key_json.contains("synthetic-secret-value"));
        assert_eq!(
            key_report.details.unwrap()["location"]["pointer"],
            "/nested/[redacted-key]"
        );
    }
}

// ---------------------------------------------------------------------------
// Tiered admission: strict (default) and warn (opt-in per project policy)
// ---------------------------------------------------------------------------

/// How this process admits project sources that trip the sensitive-content
/// detector. `Strict` is the behaviour AWR always had: reject the read.
/// `Warn` is an explicit per-project opt-in: the source is admitted, the
/// downgrade is recorded as a queryable receipt, and AWR's own writes stay
/// strict in both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretsMode {
    Strict,
    Warn,
}
impl Default for SecretsMode {
    fn default() -> Self {
        Self::Strict
    }
}

/// Who enabled warn mode and when; every downgrade receipt carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsModeProvenance {
    pub enabled_by: String,
    pub enabled_at: i64,
}

/// One admitted sensitive finding: position and category only, never content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SensitiveWarning {
    pub locator: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub category: String,
}

struct SecretsState {
    mode: SecretsMode,
    provenance: Option<SecretsModeProvenance>,
    warnings: Vec<SensitiveWarning>,
}
thread_local! {
    static SECRETS_STATE: std::cell::RefCell<SecretsState> =
        const { std::cell::RefCell::new(SecretsState { mode: SecretsMode::Strict, provenance: None, warnings: Vec::new() }) };
}

/// Install a fresh thread-local admission state. Prefer `enter_secrets_mode`
/// for a bounded command or synchronous project operation.
pub fn set_secrets_mode(mode: SecretsMode, provenance: Option<SecretsModeProvenance>) {
    SECRETS_STATE.with(|state| {
        *state.borrow_mut() = SecretsState {
            mode,
            provenance,
            warnings: Vec::new(),
        };
    });
}

/// Restores the caller's state on success, error or unwind. This guard must not
/// cross an await point or move to another thread.
#[must_use]
pub struct SecretsScope {
    previous: Option<SecretsState>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub fn enter_secrets_mode(
    mode: SecretsMode,
    provenance: Option<SecretsModeProvenance>,
) -> SecretsScope {
    let previous = SECRETS_STATE.with(|state| {
        std::mem::replace(
            &mut *state.borrow_mut(),
            SecretsState {
                mode,
                provenance,
                warnings: Vec::new(),
            },
        )
    });
    SecretsScope {
        previous: Some(previous),
        _thread_bound: std::marker::PhantomData,
    }
}

impl Drop for SecretsScope {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            SECRETS_STATE.with(|state| *state.borrow_mut() = previous);
        }
    }
}

pub fn secrets_mode() -> SecretsMode {
    SECRETS_STATE.with(|state| state.borrow().mode)
}

/// The provenance of the active mode, for receipts. `None` in strict mode
/// unless a policy file named an operator for the strict switch itself.
pub fn secrets_mode_provenance() -> Option<SecretsModeProvenance> {
    SECRETS_STATE.with(|state| state.borrow().provenance.clone())
}

/// Drain the warnings recorded since the last take; callers persist them as
/// the receipt of every downgrade.
pub fn take_sensitive_warnings() -> Vec<SensitiveWarning> {
    SECRETS_STATE.with(|state| std::mem::take(&mut state.borrow_mut().warnings))
}

fn record_sensitive_warning(message: &str, location: &crate::DiagnosticLocation) {
    let category = sensitive_category_for_message(message)
        .map(SensitiveCategory::name)
        .unwrap_or("unknown");
    SECRETS_STATE.with(|state| {
        let mut state = state.borrow_mut();
        // One receipt per locator and category: a refresh re-validates the same
        // content at several layers (raw read, parsed value, section reads);
        // the first finding usually carries the exact position, later ones none.
        if state.warnings.iter().any(|warning| {
            warning.locator == location.locator.clone().unwrap_or_default()
                && warning.category == category
        }) {
            return;
        }
        state.warnings.push(SensitiveWarning {
            locator: location.locator.clone().unwrap_or_default(),
            line: location.line,
            column: location.column,
            category: category.into(),
        });
    });
}

#[cfg(test)]
mod tiered_mode_tests {
    use super::*;

    fn credential_source() -> Vec<u8> {
        b"work_items:\n- id: W\n  status: ready\n  api_key: sk-ant-abcdefghijklmnopqrstuvwxyz012345\n".to_vec()
    }

    #[test]
    fn strict_mode_rejects_and_warn_mode_records_a_positioned_receipt() {
        // Default is strict: the read is refused exactly as before.
        set_secrets_mode(SecretsMode::Strict, None);
        assert!(matches!(
            ensure_public_source(&credential_source(), "ledger.yaml"),
            Err(Error::SensitiveSource { .. })
        ));
        assert!(take_sensitive_warnings().is_empty());

        // Warn mode admits the source; the receipt names locator, line and
        // category, never the content.
        set_secrets_mode(
            SecretsMode::Warn,
            Some(SecretsModeProvenance {
                enabled_by: "operator-a".into(),
                enabled_at: 1_794_000_000_000,
            }),
        );
        assert!(ensure_public_source(&credential_source(), "ledger.yaml").is_ok());
        let warnings = take_sensitive_warnings();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].locator, "ledger.yaml");
        assert_eq!(warnings[0].line, Some(4));
        assert_eq!(warnings[0].category, "credential");
        assert!(secrets_mode_provenance().is_some_and(|p| p.enabled_by == "operator-a"));

        // Switching back to strict restores the refusal and drops pending receipts.
        set_secrets_mode(SecretsMode::Strict, None);
        assert!(matches!(
            ensure_public_source(&credential_source(), "ledger.yaml"),
            Err(Error::SensitiveSource { .. })
        ));
        assert!(take_sensitive_warnings().is_empty());
    }

    #[test]
    fn placeholders_and_examples_stay_admitted_in_both_modes() {
        let placeholder_source = b"work_items:\n- id: W\n  status: ready\n  api_key: ${API_KEY}\n  token: \"${CUBEJS_API_TOKEN:-}\"\n  authorization: \"Bearer ${env:AWR_ENGINEERING_TOKEN}\"\n  note: [redacted]\n".to_vec();
        for mode in [SecretsMode::Strict, SecretsMode::Warn] {
            set_secrets_mode(mode, None);
            assert!(
                ensure_public_source(&placeholder_source, "ledger.yaml").is_ok(),
                "placeholders must never block in {mode:?}"
            );
            assert!(take_sensitive_warnings().is_empty());
        }
        set_secrets_mode(SecretsMode::Strict, None);
    }

    #[test]
    fn scoped_mode_restores_pending_state_after_unwind() {
        set_secrets_mode(SecretsMode::Strict, None);
        let _outer = enter_secrets_mode(
            SecretsMode::Warn,
            Some(SecretsModeProvenance {
                enabled_by: "outer".into(),
                enabled_at: 1,
            }),
        );
        ensure_public_source(&credential_source(), "outer.yaml").unwrap();
        let failed = std::panic::catch_unwind(|| {
            let _inner = enter_secrets_mode(SecretsMode::Strict, None);
            assert!(ensure_public_source(&credential_source(), "inner.yaml").is_err());
            panic!("synthetic interrupted request");
        });
        assert!(failed.is_err());
        assert_eq!(secrets_mode(), SecretsMode::Warn);
        assert_eq!(secrets_mode_provenance().unwrap().enabled_by, "outer");
        let warnings = take_sensitive_warnings();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].locator, "outer.yaml");
    }

    #[test]
    fn awr_writes_stay_strict_in_warn_mode() {
        set_secrets_mode(
            SecretsMode::Warn,
            Some(SecretsModeProvenance {
                enabled_by: "operator-a".into(),
                enabled_at: 1,
            }),
        );
        // The write-side gate is not policy-aware by design: AWR never stores
        // sensitive content, whatever a project admits into its own sources.
        assert!(ensure_public_text("token: sk-ant-abcdefghijklmnopqrstuvwxyz012345").is_err());
        set_secrets_mode(SecretsMode::Strict, None);
    }
}

/// Parsed-source admission, mirroring `ensure_public_source` for values the
/// adapters decode: strict rejects, warn records a receipt without a line and
/// admits. AWR's own writes keep calling `ensure_public_value` directly.
pub fn admit_public_value(value: &Value, locator: &str) -> Result<()> {
    if let Some(category) = sensitive_value_category(value) {
        if secrets_mode() == SecretsMode::Warn {
            SECRETS_STATE.with(|state| {
                let mut state = state.borrow_mut();
                // The raw-text gate runs first and carries the exact position;
                // the parsed view only adds a receipt when the raw scan saw
                // nothing for this locator at all.
                if state
                    .warnings
                    .iter()
                    .any(|warning| warning.locator == locator)
                {
                    return;
                }
                state.warnings.push(SensitiveWarning {
                    locator: locator.to_owned(),
                    line: None,
                    column: None,
                    category: category.name().into(),
                });
            });
            return Ok(());
        }
        return Err(Error::RuleViolation(category.rejection()));
    }
    Ok(())
}

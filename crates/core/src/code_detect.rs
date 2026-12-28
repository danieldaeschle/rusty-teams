use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use crate::{CODE_HEADER_MARK, CodeLanguage, code_language};

const MAX_SCAN_BYTES: usize = 4096;

/// Recognises the programming or markup language of a code block from its text.
/// Returns `None` when the text is too short or ambiguous to label with confidence.
pub fn detect_code_language(raw: &str) -> Option<&'static CodeLanguage> {
    let code: Cow<'_, str> = if raw.contains(CODE_HEADER_MARK) {
        Cow::Owned(raw.replace(CODE_HEADER_MARK, ""))
    } else {
        Cow::Borrowed(raw)
    };
    let trimmed = code.trim();
    if trimmed.chars().take(6).count() < 6 {
        return None;
    }
    let sample = sample_prefix(trimmed, MAX_SCAN_BYTES);
    let lower = sample.to_ascii_lowercase();

    if let Some(id) = detect_structural(sample, &lower) {
        return code_language(id);
    }

    let mut best: Option<(&'static str, u32)> = None;
    for &(id, rules) in LANGUAGE_RULES {
        let score = rules_score(rules, sample, &lower);
        if score >= MIN_SCORE && best.is_none_or(|(_, top)| score > top) {
            best = Some((id, score));
        }
    }

    // Extra structural cues for YAML and CSS/SCSS when keyword rules alone are sparse.
    let best = pick_higher(best, score_yaml(sample).map(|s| ("yaml", s)));
    let best = pick_higher(
        best,
        score_css(sample, &lower).map(|s| (css_or_scss(sample), s)),
    );

    best.map(|(id, _)| id)
        .or_else(|| detect_shape(sample, &lower))
        .and_then(code_language)
}

fn rules_score(rules: &[Rule], sample: &str, lower: &str) -> u32 {
    rules
        .iter()
        .filter(|&&(needle, case_sensitive, _)| {
            has_word(if case_sensitive { sample } else { lower }, needle)
        })
        .map(|&(_, _, weight)| weight)
        .sum()
}

fn word_score(id: &str, sample: &str, lower: &str) -> u32 {
    LANGUAGE_RULES
        .iter()
        .find(|(language, _)| *language == id)
        .map_or(0, |(_, rules)| rules_score(rules, sample, lower))
}

/// A needle that starts with a letter counts only at the start of a word, one with `^` only at
/// the start of a line: "outputs " is no `puts `, and prose has "interface" inside a sentence.
fn has_word(code: &str, needle: &str) -> bool {
    if let Some(needle) = needle.strip_prefix('^') {
        return code
            .lines()
            .any(|line| line.trim_start().starts_with(needle));
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let starts_word = needle.starts_with(word);
    code.match_indices(needle)
        .any(|(at, _)| !starts_word || !code[..at].ends_with(word))
}

/// For a block with too few words to go by, such as a single command.
fn detect_shape(sample: &str, lower: &str) -> Option<&'static str> {
    // Markup has sentences inside.
    let code = match sample.starts_with('<') {
        true => Cow::Borrowed(sample),
        false => Cow::Owned(without_sentences(sample)),
    };
    let mut best: Option<(&'static str, u32)> = None;
    for (id, shapes) in COMPILED_SHAPES.iter() {
        let shapes = shapes.iter().filter(|(shape, _)| shape.is_match(&code));
        let score: u32 = shapes.map(|(_, weight)| weight).sum();
        if score > 0 {
            best = pick_higher(best, Some((*id, score + word_score(id, sample, lower))));
        }
    }
    match best {
        Some(("css", _)) => Some(css_or_scss(sample)),
        Some((id, _)) => Some(id),
        None => is_xml_element(sample).then_some("xml"),
    }
}

/// Leaves out the lines that read like a sentence: "docker logs are in /var/log/docker".
fn without_sentences(code: &str) -> String {
    let lines: Vec<&str> = code.lines().filter(|line| !is_sentence(line)).collect();
    lines.join("\n")
}

fn is_sentence(line: &str) -> bool {
    let mut quote = None;
    let mut before = ' ';
    let unquoted: String = line
        .chars()
        .filter(|&c| {
            let apostrophe = c == '\'' && before.is_alphanumeric();
            before = c;
            match quote {
                Some(open) => {
                    if c == open {
                        quote = None;
                    }
                    false
                }
                None if matches!(c, '"' | '\'' | '`') && !apostrophe => {
                    quote = Some(c);
                    false
                }
                None => true,
            }
        })
        .collect();
    let punctuation = |c: char| matches!(c, ',' | '.' | '?' | '!' | ':');
    let mut words = unquoted.split_whitespace();
    let ends_like_one = words.clone().count() > 3
        && line.trim_end_matches(['.', '?', '!']).len() < line.len()
        && line
            .trim_end_matches(['.', '?', '!'])
            .ends_with(char::is_alphabetic);
    ends_like_one
        || words.any(|word| {
            let word = word.trim_matches(punctuation);
            word == "I"
                || word.ends_with("n't")
                || SENTENCE_WORDS.contains(&word.to_lowercase().as_str())
        })
}

/// Words that a command, a query or a statement does not have outside of its strings: English,
/// then a few frequent ones of German and Polish.
#[rustfmt::skip]
const SENTENCE_WORDS: &[&str] = &[
    "again", "are", "broke", "broken", "does", "fail", "failed", "fails", "gives", "hangs", "has", "is",
    "me", "must", "my", "not", "please", "returns", "says", "see", "shows", "since", "takes", "the",
    "to", "today", "tomorrow", "tonight", "was", "we", "were", "worked", "works", "yesterday", "you", "your",
    "bei", "geht", "nicht", "schlägt", "wird",
    "działa", "nie", "się",
];

/// One element with others in it, from the first character to the last:
/// `<note><to>Ann</to></note>`. A lone `<joke>ha</joke>` is a manner of writing.
fn is_xml_element(trimmed: &str) -> bool {
    let name_end = |c: char| c == '>' || c.is_whitespace();
    let Some((name, _)) = trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.split_once(name_end))
    else {
        return false;
    };
    name.starts_with(|c: char| c.is_alphabetic())
        && trimmed
            .strip_suffix('>')
            .and_then(|rest| rest.strip_suffix(name))
            .is_some_and(|rest| rest.ends_with("</") && rest.matches("</").count() > 1)
}

fn sample_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

const MIN_SCORE: u32 = 4;

fn pick_higher(
    current: Option<(&'static str, u32)>,
    candidate: Option<(&'static str, u32)>,
) -> Option<(&'static str, u32)> {
    match (current, candidate) {
        (Some((_, a)), Some((id, b))) if b > a && b >= MIN_SCORE => Some((id, b)),
        (None, Some((id, b))) if b >= MIN_SCORE => Some((id, b)),
        _ => current,
    }
}

fn detect_structural(trimmed: &str, lower: &str) -> Option<&'static str> {
    if let Some(first) = trimmed.lines().next()
        && let Some(shebang) = first.strip_prefix("#!")
    {
        let s = shebang.to_ascii_lowercase();
        for (needle, id) in [
            ("python", "python"),
            ("node", "javascript"),
            ("deno", "javascript"),
            ("bun", "javascript"),
            ("pwsh", "powershell"),
            ("powershell", "powershell"),
            ("ruby", "ruby"),
            ("perl", "perl"),
            ("php", "php"),
            ("bash", "bash"),
            ("zsh", "bash"),
            ("sh", "bash"),
        ] {
            if s.contains(needle) {
                return Some(id);
            }
        }
    }

    if trimmed.starts_with("<?php") || trimmed.starts_with("<?=") {
        return Some("php");
    }
    if trimmed.starts_with("<?xml ") || trimmed.starts_with("<?xml\n") {
        return Some("xml");
    }
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return Some("html");
    }
    if looks_like_http(trimmed) {
        return Some("http");
    }
    if trimmed.contains("\\documentclass") || trimmed.contains("\\begin{document}") {
        return Some("latex");
    }
    if looks_like_dockerfile(trimmed) {
        return Some("dockerFile");
    }
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && (trimmed.contains(':') || trimmed.contains(','))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
        || looks_like_long_json(trimmed)
    {
        return Some("json");
    }
    None
}

/// The sample of a long block ends in the middle, so it cannot be parsed.
fn looks_like_long_json(trimmed: &str) -> bool {
    let inner = trimmed.trim_start_matches(|c: char| c == '{' || c == '[' || c.is_whitespace());
    trimmed.len() + 8 > MAX_SCAN_BYTES
        && inner.len() < trimmed.len()
        && inner.starts_with('"')
        && trimmed.contains("\":")
}

fn looks_like_http(trimmed: &str) -> bool {
    let Some(first) = trimmed.lines().next() else {
        return false;
    };
    let is_request = [
        "GET ", "POST ", "PUT ", "DELETE ", "PATCH ", "HEAD ", "OPTIONS ",
    ]
    .iter()
    .any(|method| first.starts_with(method))
        && first.contains(" HTTP/");
    let is_response = first.starts_with("HTTP/1.") || first.starts_with("HTTP/2");
    (is_request || is_response) && trimmed.contains('\n')
}

fn looks_like_dockerfile(trimmed: &str) -> bool {
    let instructions = [
        "FROM ",
        "RUN ",
        "COPY ",
        "ADD ",
        "WORKDIR ",
        "ENV ",
        "EXPOSE ",
        "CMD ",
        "ENTRYPOINT ",
        "ARG ",
        "LABEL ",
    ];
    let mut hits = 0usize;
    let mut has_from = false;
    for line in trimmed.lines().map(str::trim_start) {
        if line.starts_with("FROM ") {
            has_from = true;
        }
        if instructions.iter().any(|kw| line.starts_with(kw)) {
            hits += 1;
        }
    }
    has_from && hits >= 2
}

fn score_yaml(trimmed: &str) -> Option<u32> {
    if trimmed.contains('{') || trimmed.contains('}') || trimmed.contains(';') {
        return None;
    }
    let mut kv_lines = 0u32;
    let mut list_lines = 0u32;
    let has_doc_start = trimmed.starts_with("---\n");
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') || l == "---" {
            continue;
        }
        if l.starts_with("- ") {
            list_lines += 1;
        } else if let Some((key, value)) = l.split_once(':')
            && !key.is_empty()
            && (value.is_empty() || value.starts_with(' '))
            && !key.contains(' ')
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
        {
            kv_lines += 1;
        }
    }
    let score = kv_lines * 2 + list_lines + if has_doc_start { 2 } else { 0 };
    (kv_lines >= 2 && score >= MIN_SCORE).then_some(score)
}

fn score_css(trimmed: &str, lower: &str) -> Option<u32> {
    if !trimmed.contains('{') || !trimmed.contains('}') || !trimmed.contains(';') {
        return None;
    }
    let props = [
        "color:",
        "background:",
        "background-color:",
        "display:",
        "margin:",
        "padding:",
        "font-size:",
        "border:",
        "width:",
        "height:",
        "@media ",
    ];
    let hits: u32 = props.iter().filter(|&&p| lower.contains(p)).count() as u32;
    (hits >= 2).then_some(hits * 2 + 2)
}

fn css_or_scss(trimmed: &str) -> &'static str {
    if trimmed.contains("@mixin ") || trimmed.contains("@include ") || trimmed.contains("$") {
        "scss"
    } else {
        "css"
    }
}

/// What one short line gives away by its shape, as `(pattern, weight)`. Sentences use the same
/// words ("docker is broken again"), so a pattern asks for what follows them in code. The first
/// language wins a tie.
const SHAPES: &[(&str, &[(&str, u32)])] = &[
    (
        "sql",
        &[
            (
                r"(?i)^\s*select\s+(distinct\s+)?(\*|\w+\([^)]*\))\s+from\s+\w",
                4,
            ),
            (
                r"(?m)^\s*(select|SELECT)\s+[\w.]+(\s*,\s*[\w.]+)+\s+(from|FROM)\s+[\w.]+\s*(;|$|(?i:where|limit|join)\b)",
                4,
            ),
            (
                r"(?m)^\s*(update|UPDATE)\s+[\w.]+\s+(set|SET)\s+[\w.]+\s*=",
                4,
            ),
        ],
    ),
    (
        "python",
        &[
            (
                r"(?m)^\s*(async\s+)?def\s+\w+\(.*\)\s*(->\s*[^:]+)?:\s*(#.*|[^=\n]*)$",
                4,
            ),
            (r"(?m)^\s*with\s+[\w.]+\(.*\)\s+as\s+\w+:\s*(#.*)?$", 5),
            (
                r"(?m)^from\s+[\w.]+\s+import\s+(\*|\(|\w+(\s+as\s+\w+)?(\s*,\s*\w+(\s+as\s+\w+)?)*\s*$)",
                4,
            ),
            (r"(?m)^import\s+[\w.]+\s+as\s+\w+\s*$", 4),
            (r"(?m)^import\s+[\w.]+\s*$", 1),
            (r"(?m)^\s*for\s+\w+(\s*,\s*\w+)*\s+in\s+.+:\s*$", 2),
            (r"(?m)^\s*try:\s*\n(.*\n)*?\s*(except|finally)\b.*:\s*$", 5),
        ],
    ),
    (
        "rust",
        &[(r"\bfn\s+\w+(<[^>]*>)?\([^)]*\)\s*(->\s*[^{;]+)?\{", 5)],
    ),
    (
        "typescript",
        &[
            (
                r"(?m)^\s*((export|default|async)\s+)*function\s*\w*\(\s*\w+\??:\s*\w",
                8,
            ),
            (
                r"(?m)^\s*(export\s+)?(const|let|var)\s+\w+\s*:\s*(string|number|boolean|any|unknown)(\[\])?\s*(=|;|$)",
                3,
            ),
        ],
    ),
    (
        "jsx",
        &[
            (r"<\w+[^>]*\s(className=|\w+=\{)", 10),
            (r"(?m)^\s*return\s*\(\s*<[A-Za-z>]", 6),
        ],
    ),
    (
        "powershell",
        &[
            (
                r"(?m)(^|\|)\s*(\$\w+\s*=\s*)?(Add|Clear|Convert(From|To)?|Copy|Export|ForEach|Format|Get|Import|Install|Invoke|Measure|Move|New|Out|Remove|Rename|Restart|Select|Set|Sort|Start|Stop|Test|Where|Write)-[A-Z][a-z]\w+\s*(\s-[A-Z]|\s\$|\{|\|\s*((Add|Clear|ConvertFrom|ConvertTo|Export|ForEach|Format|Group|Measure|Out|Remove|Restart|Select|Set|Sort|Start|Stop|Where|Write)-[A-Z]|%|\?))",
                4,
            ),
            (
                r"(?m)^\s*\$\w+\s*=\s*(Get|Import|Invoke|New|Read|Select|Start|Test)-[A-Z][a-z]\w+\s*;?\s*$",
                4,
            ),
        ],
    ),
    (
        "php",
        &[
            (r"\bfunction\s+\w+\s*\([^)]*\$\w", 8),
            (
                r"\b(public|private|protected)\s+(static\s+)?function\s+\w+\s*\(",
                5,
            ),
            (r"\bforeach\s*\(\s*\$[^)]*\sas\s+\$", 6),
            (r"\$[A-Za-z_]\w*->\w", 6),
            (r"(?m)^\s*\$[A-Za-z_]\w*\s*=[^=].*;\s*$", 4),
        ],
    ),
    (
        "javascript",
        &[
            (r"(?m)\bfunction\s*\w*\s*\([\w\s,{}=]*\)\s*\{\s*($|.*\})", 4),
            (
                r"(?m)^\s*(return\s+|((const|let|var)\s+)?[\w.]+\s*=\s*)?(document|window|JSON|Object)\.\w+\(.*[;{(,)]\s*$",
                4,
            ),
            (r"\b(const|let|var)\s.*=\s*(await\s+import|require)\(", 4),
            (
                r"\.(then|catch|map|filter|forEach|reduce|find|some|every|addEventListener)\((\s*[^\s,()]+,)?\s*(async\s+)?(\w+|\([\w\s,{}]*\))\s*=>",
                4,
            ),
        ],
    ),
    (
        "csharp",
        &[(
            r"\b(public|private|protected|internal)\s+[\w<>?\[\]]+\s+\w+\s*\{\s*get;",
            4,
        )],
    ),
    (
        "java",
        &[(r"(?m)^import\s+(static\s+)?javax?\.[\w.*]+;", 4)],
    ),
    (
        "c",
        &[(
            r"(?m)^\s*#include\s*<(assert|ctype|errno|math|pthread|signal|stdbool|stdint|stdio|stdlib|string|time|unistd)\.h>",
            4,
        )],
    ),
    (
        "bash",
        &[
            (
                r"(?m)(^(\$\s+)?|&&\s*)(git\s+(add|branch|checkout|clone|commit|diff|fetch|init|log|merge|pull|push|rebase|reset|stash|status|switch)|docker\s+(build|compose\s+\w+|exec|images|logs|ps|pull|push|run|stop)|(npm|yarn|pnpm|composer|bundle)\s+(ci|i|install|run|start|test|update)|cargo\s+(add|build|check|clippy|fmt|run|test)|(pip3?|brew)\s+install|(apt|apt-get|dnf)\s+(install|update|upgrade)|kubectl\s+(apply|delete|describe|exec|get|logs)|systemctl\s+(restart|start|status|stop))(\s*$|[ \t]*(&&|\||;)|([ \t]+\S+)*[ \t]+(-{1,2}\w|\.(\s|$)|\S*[/@=:]\S))",
                4,
            ),
            (
                r"(?m)^(\$\s+)?(npm\s+(i|install)|pip3?\s+install|(brew|apt|apt-get|dnf)\s+install|cargo\s+add)([ \t]+[\w@][\w@/.:=^~-]*)+\s*$",
                4,
            ),
            (
                r"(?m)^(\$\s+)?((git\s+(checkout|switch)|npm\s+run)\s+[\w@][\w/.:-]*|git\s+push\s+\w+\s+[\w/.-]+)\s*$",
                4,
            ),
            (
                r"(?m)^(\$\s+)?(cat|cd|chmod|chown|cp|curl|find|grep|ls|mkdir|mv|rm|rsync|scp|ssh|tail|tar|wget)\s+(-{1,2}\w|~|\.{0,2}/|https?://)",
                4,
            ),
            (
                r"(?m)^\s*((for\s+\w+\s+in|while|until)\s.*;\s*do|(if|elif)\s.*;\s*then)\s*$",
                4,
            ),
        ],
    ),
    (
        "html",
        &[(
            r"(?is)^<(a|article|b|body|button|div|em|footer|form|h[1-6]|head|header|html|i|img|input|label|li|main|nav|ol|p|script|section|select|span|strong|style|table|td|th|title|tr|ul)\b.*(</(a|article|b|body|button|div|em|footer|form|h[1-6]|head|header|html|i|img|input|label|li|main|nav|ol|p|script|section|select|span|strong|style|table|td|th|title|tr|ul)>|/>)",
            4,
        )],
    ),
    (
        "css",
        &[(
            r"(?m)^\s*([.#*:&\[][^\n{};=]*|(a|article|b|body|button|div|em|footer|form|h[1-6]|head|header|html|i|img|input|label|li|main|nav|ol|p|script|section|select|span|strong|style|table|td|th|title|tr|ul)\b[^\n{};=]*)\{\s*(align-[\w-]+|background(-\w+)?|border(-[\w-]+)?|bottom|color|cursor|display|flex(-\w+)?|font(-\w+)?|gap|grid(-[\w-]+)?|height|justify-[\w-]+|left|margin(-\w+)?|max-\w+|min-\w+|opacity|overflow(-\w+)?|padding(-\w+)?|position|right|text-[\w-]+|top|transform|transition|width|z-index)\s*:[^;{}]+[;}]",
            4,
        )],
    ),
];

type Shapes = Vec<(Regex, u32)>;

static COMPILED_SHAPES: LazyLock<Vec<(&str, Shapes)>> = LazyLock::new(|| {
    let compile = |&(shape, weight): &(&str, u32)| {
        let shape = Regex::new(shape).expect("a valid shape");
        (shape, weight)
    };
    SHAPES
        .iter()
        .map(|&(language, shapes)| (language, shapes.iter().map(compile).collect()))
        .collect()
});

/// `(needle, case_sensitive, weight)`
type Rule = (&'static str, bool, u32);

const LANGUAGE_RULES: &[(&str, &[Rule])] = &[
    (
        "rust",
        &[
            ("fn main(", true, 5),
            ("pub fn ", true, 4),
            ("pub struct ", true, 4),
            ("pub enum ", true, 4),
            ("let mut ", true, 3),
            ("^impl ", true, 3),
            ("println!(", true, 4),
            ("eprintln!(", true, 4),
            ("vec![", true, 4),
            ("#[derive(", true, 5),
            ("use std::", true, 4),
            ("-> Result<", true, 4),
            ("-> Option<", true, 4),
            ("match ", true, 2),
            ("::", true, 1),
        ],
    ),
    (
        "python",
        &[
            ("if __name__ == \"__main__\":", true, 6),
            ("if __name__ == '__main__':", true, 6),
            ("async def ", true, 5),
            ("def ", true, 3),
            ("from ", true, 1),
            (" import ", true, 2),
            ("elif ", true, 4),
            ("print(", true, 2),
            ("self.", true, 3),
            ("None", true, 1),
            ("True", true, 1),
            ("False", true, 1),
            ("@dataclass", true, 5),
            (":\n", true, 1),
        ],
    ),
    (
        "typescript",
        &[
            ("^interface ", true, 3),
            (": string", true, 3),
            (": number", true, 3),
            (": boolean", true, 3),
            (": Promise<", true, 4),
            ("readonly ", true, 2),
            ("as const", true, 4),
            ("export type ", true, 4),
            ("export interface ", true, 5),
            ("const ", true, 1),
            ("=>", true, 1),
        ],
    ),
    (
        "jsx",
        &[
            ("from 'react'", true, 5),
            ("from \"react\"", true, 5),
            ("className=", true, 4),
            ("useState(", true, 4),
            ("useEffect(", true, 4),
            ("return (", true, 1),
        ],
    ),
    (
        "javascript",
        &[
            ("console.log(", true, 4),
            ("module.exports", true, 5),
            ("export default ", true, 3),
            ("export function ", true, 3),
            ("async function ", true, 3),
            ("^function ", true, 3),
            ("^const ", true, 2),
            ("^let ", true, 2),
            ("=>", true, 2),
            ("===", true, 2),
            ("document.", true, 2),
            ("window.", true, 2),
        ],
    ),
    (
        "go",
        &[
            ("package main", true, 5),
            ("func main()", true, 5),
            ("func ", true, 3),
            ("fmt.Print", true, 4),
            (":=", true, 2),
            ("err != nil", true, 4),
            ("defer ", true, 3),
            ("go func(", true, 4),
        ],
    ),
    (
        "java",
        &[
            ("public static void main", true, 6),
            ("public class ", true, 4),
            ("System.out.print", true, 5),
            ("import java.", true, 5),
            ("@Override", true, 4),
            ("private final ", true, 3),
        ],
    ),
    (
        "csharp",
        &[
            ("using System;", true, 5),
            ("Console.Write", true, 5),
            ("^namespace ", true, 3),
            ("public async Task", true, 5),
            ("{ get; set; }", true, 5),
            ("var ", true, 1),
        ],
    ),
    (
        "cpp",
        &[
            ("#include <iostream>", true, 6),
            ("#include <vector>", true, 5),
            ("#include <string>", true, 5),
            ("std::", true, 4),
            ("cout <<", true, 4),
            ("nullptr", true, 3),
            ("template <", true, 4),
        ],
    ),
    (
        "c",
        &[
            ("#include <stdio.h>", true, 6),
            ("#include <stdlib.h>", true, 5),
            ("#include <stdint.h>", true, 5),
            ("printf(", true, 3),
            ("malloc(", true, 3),
            ("sizeof(", true, 2),
            ("int main(", true, 3),
        ],
    ),
    (
        "sql",
        &[
            ("^select ", false, 2),
            ("SELECT ", true, 1),
            (" from ", false, 1),
            ("^insert into ", false, 5),
            ("^update ", false, 1),
            (" set ", false, 1),
            ("delete from ", false, 5),
            ("create table ", false, 5),
            ("alter table ", false, 5),
            ("left join ", false, 4),
            ("inner join ", false, 4),
            ("group by ", false, 4),
            ("order by ", false, 4),
            (" where ", false, 2),
        ],
    ),
    (
        "bash",
        &[
            ("^echo ", true, 2),
            ("^export ", true, 2),
            ("[[ ", true, 3),
            (" ]]", true, 3),
            ("\nfi", true, 3),
            ("\ndone", true, 3),
            ("mkdir -p", true, 3),
            ("chmod ", true, 3),
            ("grep ", true, 2),
            ("^sudo ", true, 4),
            ("curl ", true, 2),
        ],
    ),
    (
        "powershell",
        &[
            ("write-host", false, 5),
            ("write-output", false, 5),
            ("get-childitem", false, 5),
            ("get-content", false, 5),
            ("$PSVersionTable", true, 5),
            ("[Parameter(", true, 5),
            (" -eq ", false, 3),
            (" -ne ", false, 3),
        ],
    ),
    (
        "html",
        &[
            ("<div", false, 3),
            ("</div>", false, 3),
            ("<span", false, 3),
            ("<p>", false, 2),
            ("</p>", false, 2),
            ("<a href=", false, 4),
            ("<body>", false, 4),
        ],
    ),
    (
        "kotlin",
        &[
            ("fun main(", true, 5),
            ("data class ", true, 5),
            ("sealed class ", true, 5),
            ("companion object", true, 5),
            ("^fun ", true, 3),
            ("^val ", true, 2),
            ("println(", true, 2),
        ],
    ),
    (
        "swift",
        &[
            ("import Foundation", true, 5),
            ("import SwiftUI", true, 5),
            ("guard let ", true, 5),
            ("if let ", true, 3),
            ("^struct ", true, 2),
            ("func ", true, 2),
            ("-> ", true, 2),
        ],
    ),
    (
        "ruby",
        &[
            ("^puts ", true, 3),
            ("attr_accessor", true, 5),
            ("elsif ", true, 4),
            ("def ", true, 2),
            ("\nend", true, 2),
            ("do |", true, 3),
        ],
    ),
    (
        "dart",
        &[
            ("import 'package:", true, 5),
            ("Widget build(", true, 5),
            ("StatelessWidget", true, 5),
            ("StatefulWidget", true, 5),
            ("void main()", true, 3),
        ],
    ),
    (
        "graphql",
        &[
            ("^query ", true, 3),
            ("^mutation ", true, 3),
            ("^fragment ", true, 3),
            ("ID!", true, 4),
            ("String!", true, 4),
        ],
    ),
    (
        "dos",
        &[
            ("@echo off", false, 6),
            ("setlocal", false, 4),
            ("%errorlevel%", false, 5),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::detect_code_language;

    fn detected_id(code: &str) -> Option<&'static str> {
        detect_code_language(code).map(|lang| lang.id)
    }

    #[test]
    fn recognises_common_programming_and_markup_languages() {
        assert_eq!(
            detected_id("fn main() {\n    let mut x = 1;\n    println!(\"{x}\");\n}"),
            Some("rust")
        );
        assert_eq!(
            detected_id(
                "def greet(name):\n    if name:\n        return f\"hi {name}\"\n    return None"
            ),
            Some("python")
        );
        assert_eq!(
            detected_id("const sum = (a, b) => {\n  console.log(a + b);\n  return a + b;\n};"),
            Some("javascript")
        );
        assert_eq!(
            detected_id("export interface User {\n  id: string;\n  age: number;\n}"),
            Some("typescript")
        );
        assert_eq!(
            detected_id("package main\nimport \"fmt\"\nfunc main() {\n\tfmt.Println(\"hi\")\n}"),
            Some("go")
        );
        assert_eq!(
            detected_id("SELECT id, name FROM users WHERE active = 1 ORDER BY name;"),
            Some("sql")
        );
        assert_eq!(
            detected_id("{\n  \"name\": \"rusty-teams\",\n  \"version\": 1\n}"),
            Some("json")
        );
        assert_eq!(
            detected_id("FROM rust:1.85\nWORKDIR /app\nCOPY . .\nRUN cargo build --release"),
            Some("dockerFile")
        );
        assert_eq!(
            detected_id("name: CI\non:\n  push:\n    branches: [main]"),
            Some("yaml")
        );
        assert_eq!(
            detected_id(".card {\n  display: flex;\n  color: red;\n  padding: 8px;\n}"),
            Some("css")
        );
        assert_eq!(
            detected_id("#!/usr/bin/env bash\necho \"hello\"\nmkdir -p out"),
            Some("bash")
        );
        assert_eq!(
            detected_id("<!DOCTYPE html>\n<html><body><p>Hello</p></body></html>"),
            Some("html")
        );
    }

    #[test]
    fn a_single_command_query_or_statement_is_enough() {
        for (code, language) in [
            ("select * from table", "sql"),
            ("select id, name from users", "sql"),
            ("update users set name = 'a' where id = 1", "sql"),
            ("def f(x):\n    return x", "python"),
            (
                "import os\nfor f in os.listdir('.'):\n    print(f)",
                "python",
            ),
            ("with open('a') as f:\n    data = f.read()", "python"),
            ("import numpy as np", "python"),
            ("fn add(a: i32, b: i32) -> i32 { a + b }", "rust"),
            ("function add(a, b) {\n  return a + b;\n}", "javascript"),
            ("document.querySelector('#a').remove();", "javascript"),
            ("const fs = require('fs');", "javascript"),
            ("fetch('/api').then(r => r.json())", "javascript"),
            ("function add(a: number) {\n  return a;\n}", "typescript"),
            (
                "const [a, setA] = useState(0);\nreturn (<div className=\"x\">{a}</div>);",
                "jsx",
            ),
            ("$user->name = 'x';", "php"),
            ("$users = User::where('active', true)->get();", "php"),
            (
                "public function index()\n{\n    return $this->repo->all();\n}",
                "php",
            ),
            ("foreach ($items as $item) {\n    echo $item;\n}", "php"),
            ("<ul>\n  <li>One</li>\n</ul>", "html"),
            ("<note><to>Ann</to></note>", "xml"),
            (".a { color: red; }", "css"),
            ("#include <string.h>\nint length(char *s);", "c"),
            ("docker compose up -d", "bash"),
            ("git pull && npm install", "bash"),
            ("curl -s https://example.com | jq .", "bash"),
            ("cd /var/www\nls -la", "bash"),
            ("for f in *.txt; do\n  echo \"$f\"\ndone", "bash"),
            ("Get-Process | Stop-Process", "powershell"),
            (
                "function getName(User $user) {\n    return $user->name;\n}",
                "php",
            ),
            ("$main: #333;\n.a { color: $main; }", "scss"),
            ("npm install react react-dom", "bash"),
            ("$p = Get-Process -Name code;", "powershell"),
            ("Get-Service | Where-Object Status", "powershell"),
            ("$p = Get-Process;", "powershell"),
            ("git push origin main", "bash"),
            ("try:\n    run()\nexcept ValueError:\n    pass", "python"),
            ("Remove-Item -Recurse build", "powershell"),
        ] {
            assert_eq!(detected_id(code), Some(language), "{code}");
        }
    }

    #[test]
    fn the_shape_of_one_line_does_not_overrule_the_words_of_a_block() {
        for (code, language) in [
            (
                "services:\n  web:\n    command: >\n      npm install --production",
                "yaml",
            ),
            (
                "#include <iostream>\n#include <math.h>\nint main() { return 0; }",
                "cpp",
            ),
            (
                "const el: number = document.getElementById('x').offsetWidth;",
                "typescript",
            ),
            ("@echo off\ngit pull\nnpm install", "dos"),
        ] {
            assert_eq!(detected_id(code), Some(language), "{code}");
        }
    }

    #[test]
    fn sentences_with_the_words_of_code_stay_plain() {
        for prose in [
            "git is a tool we use from time to time",
            "docker is broken again",
            "git push fails for me since today",
            "npm install does not work here",
            "cd is the old format",
            "Select red, blue from the menu",
            "Update the plan and set a date",
            "Test-Driven development is on the agenda",
            "for example:\nthe first floor",
            "The class starts at 9, import the list before:",
            "I < 3 you > all",
            "docker build failed on ci/main again",
            "docker logs are in /var/log/docker",
            "npm install fails",
            "curl -v doesn't work for me",
            "git push -f isn't allowed on this repo",
            "npm install schlägt fehl",
            "docker compose up -d nie startuje",
            "docker build times\nweb 4/7\napi 2/7",
            "Start-Date | End-Date | Owner",
            "Name | Check-In | Check-Out",
            "Get-Together",
            "JSON.parse() throws for me",
            "TypeError: x\n    at Object.render(/app/a.js:10:5)",
            "cost went from $10->12 today",
            "The mayor has a public function tonight",
            "Select * from the dropdown",
            "from Germany import costs are higher",
            "if missing:\nimport data",
            "the </div> is missing",
            "<joke>ha</joke>",
        ] {
            assert_eq!(detected_id(prose), None, "{prose}");
        }
    }

    #[test]
    fn leaves_short_or_plain_text_as_none() {
        assert_eq!(detected_id(""), None);
        assert_eq!(detected_id("hi"), None);
        assert_eq!(detected_id("hello world, just a note"), None);
        assert_eq!(detected_id("x = 1"), None);
        assert_eq!(detected_id("Please select an item from the list"), None);
        for prose in [
            "The interface is down, readonly mode is on",
            "let me check the function first",
            "It outputs def values and the query fragment is a mutation of it",
            "https://example.com/a\nhttps://example.com/b",
            "Meeting 12:30\nLunch 13:15",
            "export the data and echo it back to me",
        ] {
            assert_eq!(detected_id(prose), None, "{prose}");
        }
        assert_eq!(
            detected_id("Get-Content a.txt | Write-Host"),
            Some("powershell")
        );
        assert_eq!(detected_id("if %ERRORLEVEL% == 0 exit"), Some("dos"));
        assert_eq!(detected_id("True or False"), None);
        assert_eq!(detected_id("你好世界"), None);

        let rows = "  {\"id\": 1, \"name\": \"Ann\"},\n".repeat(300);
        let sample: String = format!("[\n{rows}]").chars().take(4100).collect();
        assert_eq!(detected_id(&sample), Some("json"));

        let large_rust = format!(
            "fn main() {{\n    println!(\"hi\");\n}}\n{}",
            "// a\n".repeat(1200)
        );
        assert_eq!(detected_id(&large_rust), Some("rust"));
    }
}

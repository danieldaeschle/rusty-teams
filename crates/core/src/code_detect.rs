use std::borrow::Cow;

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
        let score: u32 = rules
            .iter()
            .filter(|&&(needle, case_sensitive, _)| {
                has_word(if case_sensitive { sample } else { &lower }, needle)
            })
            .map(|&(_, _, weight)| weight)
            .sum();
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

    best.and_then(|(id, _)| code_language(id))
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

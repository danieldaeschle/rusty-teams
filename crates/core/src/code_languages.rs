/// A code block language as Teams offers it: the id its `language-*` class carries and the name shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeLanguage {
    pub id: &'static str,
    pub name: &'static str,
}

pub const PLAIN_LANGUAGE: &str = "plaintext";

const fn language(id: &'static str, name: &'static str) -> CodeLanguage {
    CodeLanguage { id, name }
}

/// Teams' code block picker, in its order, from the class map of its code block editor
/// (Teams web). Its Shell row sends `language-bash` like Bash, so it is left out here.
/// A new language is one row here, and a grammar in the app's highlighter if it gets colours.
pub const CODE_LANGUAGES: &[CodeLanguage] = &[
    language(PLAIN_LANGUAGE, "Plain Text"),
    language("bash", "Bash"),
    language("c", "C"),
    language("cpp", "C++"),
    language("csharp", "C#"),
    language("css", "CSS"),
    language("dart", "Dart"),
    language("dockerFile", "DockerFile"),
    language("dos", "DOS"),
    language("go", "Go"),
    language("graphql", "GraphQL"),
    language("html", "HTML"),
    language("http", "HTTP"),
    language("java", "Java"),
    language("javascript", "JavaScript"),
    language("json", "JSON"),
    language("jsp", "JSP"),
    language("jsx", "JSX"),
    language("kotlin", "Kotlin"),
    language("kql", "KQL"),
    language("latex", "LaTeX"),
    language("lisp", "Lisp"),
    language("markdown", "Markdown"),
    language("objectivec", "Objective-C"),
    language("octave", "Octave"),
    language("perl", "Perl"),
    language("php", "PHP"),
    language("powershell", "PowerShell"),
    language("python", "Python"),
    language("r", "R"),
    language("ruby", "Ruby"),
    language("rust", "Rust"),
    language("scala", "Scala"),
    language("scss", "SCSS"),
    language("sql", "SQL"),
    language("swift", "Swift"),
    language("typescript", "TypeScript"),
    language("vbnet", "VB.NET"),
    language("vbscript", "VBScript"),
    language("verilog", "Verilog"),
    language("vhdl", "VHDL"),
    language("xml", "XML"),
    language("yaml", "YAML"),
];

/// Short names people type after ``` that mean one of Teams' languages.
const ALIASES: &[(&str, &str)] = &[
    ("text", PLAIN_LANGUAGE),
    ("txt", PLAIN_LANGUAGE),
    ("sh", "bash"),
    ("shell", "bash"),
    ("zsh", "bash"),
    ("c++", "cpp"),
    ("cs", "csharp"),
    ("c#", "csharp"),
    ("docker", "dockerFile"),
    ("bat", "dos"),
    ("cmd", "dos"),
    ("golang", "go"),
    ("js", "javascript"),
    ("kt", "kotlin"),
    ("tex", "latex"),
    ("md", "markdown"),
    ("objc", "objectivec"),
    ("matlab", "octave"),
    ("ps1", "powershell"),
    ("py", "python"),
    ("rb", "ruby"),
    ("rs", "rust"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("vb", "vbnet"),
    ("svg", "xml"),
    ("yml", "yaml"),
];

/// Teams' language for an id or a common short name, in any case.
pub fn code_language(id: &str) -> Option<&'static CodeLanguage> {
    let id = ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(id))
        .map_or(id, |(_, target)| target);
    CODE_LANGUAGES
        .iter()
        .find(|language| language.id.eq_ignore_ascii_case(id))
}

/// Best-effort language id from Teams' list for an untagged code block; falls back to `plaintext`.
pub fn detect_code_language(code: &str) -> &'static str {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return PLAIN_LANGUAGE;
    }

    // 1. Shebang
    if let Some(first) = trimmed.lines().next().and_then(|l| l.strip_prefix("#!")) {
        let lower = first.to_ascii_lowercase();
        if lower.contains("python") {
            return "python";
        }
        if lower.contains("bash") || lower.contains("zsh") || lower.ends_with("/sh") || lower.contains(" sh") {
            return "bash";
        }
        if lower.contains("node") || lower.contains("deno") || lower.contains("bun") {
            return "javascript";
        }
        if lower.contains("ruby") {
            return "ruby";
        }
        if lower.contains("perl") {
            return "perl";
        }
        if lower.contains("php") {
            return "php";
        }
        if lower.contains("pwsh") || lower.contains("powershell") {
            return "powershell";
        }
    }

    // 2. Valid JSON object or array
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        return "json";
    }

    // 3. XML / HTML
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("<?xml") {
        return "xml";
    }
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return "html";
    }
    if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.contains("</") {
        let html_tags = ["<div", "<span", "<p>", "<p ", "<a ", "<table", "<pre", "<body", "<head", "<ul", "<ol", "<li"];
        if html_tags.iter().any(|tag| lower.contains(tag)) {
            return "html";
        }
        return "xml";
    }

    // 4. Dockerfile
    let has_from = trimmed.lines().any(|l| l.trim_start().starts_with("FROM "));
    let docker_instr = ["RUN ", "COPY ", "ADD ", "WORKDIR ", "ENV ", "ENTRYPOINT ", "CMD ", "EXPOSE ", "ARG "];
    if has_from
        && trimmed
            .lines()
            .any(|l| docker_instr.iter().any(|k| l.trim_start().starts_with(k)))
    {
        return "dockerFile";
    }

    // 5. SQL
    let upper = trimmed.to_ascii_uppercase();
    let has_select = upper.starts_with("SELECT ")
        || upper.starts_with("SELECT\n")
        || upper.starts_with("SELECT\r\n")
        || upper.contains(" SELECT ")
        || upper.contains("\nSELECT ");
    let has_from = upper.contains(" FROM ") || upper.contains("\nFROM ");
    let is_sql = (has_select && (has_from || trimmed.ends_with(';')))
        || upper.contains("INSERT INTO ")
        || (upper.contains("UPDATE ") && upper.contains("SET "))
        || upper.contains("DELETE FROM ")
        || upper.contains("CREATE TABLE ")
        || upper.contains("ALTER TABLE ")
        || upper.contains("DROP TABLE ");
    if is_sql {
        return "sql";
    }

    // 6. Rust
    if (trimmed.contains("fn ") && (trimmed.contains("->") || trimmed.contains("pub fn ") || trimmed.contains("println!(")))
        || trimmed.contains("#[derive(")
        || (trimmed.contains("impl ") && trimmed.contains("fn "))
        || (trimmed.contains("use ") && trimmed.contains("::") && trimmed.contains(';'))
    {
        return "rust";
    }

    // 7. Go
    if trimmed.contains("package ") && (trimmed.contains("func ") || trimmed.contains("import (")) {
        return "go";
    }

    // 8. Python
    if (trimmed.contains("def ") && trimmed.contains(':'))
        || (trimmed.contains("class ") && trimmed.contains(':'))
        || trimmed.contains("if __name__ == ")
        || (trimmed.contains("from ") && trimmed.contains(" import "))
    {
        return "python";
    }

    // 9. TypeScript / JavaScript
    let has_js_kw = trimmed.contains("const ")
        || trimmed.contains("function ")
        || trimmed.contains("export ")
        || trimmed.contains("=>");
    if has_js_kw
        && (trimmed.contains("interface ")
            || trimmed.contains(": string")
            || trimmed.contains(": number")
            || trimmed.contains(": boolean"))
    {
        return "typescript";
    }
    if has_js_kw
        && (trimmed.contains("console.log(")
            || trimmed.contains("require(")
            || trimmed.contains("=>")
            || trimmed.contains("function "))
    {
        return "javascript";
    }

    // 10. Bash / Shell
    let shell_prompt = trimmed.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("$ ") || t.starts_with("❯ ")
    });
    let shell_pipes = trimmed.contains(" | jq")
        || trimmed.contains(" | awk")
        || trimmed.contains(" | grep")
        || trimmed.contains(" | sort")
        || trimmed.contains(" | column")
        || trimmed.contains(" | sed");
    let shell_cmds = [
        "kubectl ",
        "docker ",
        "git ",
        "curl ",
        "sudo ",
        "systemctl ",
        "export ",
        "source ",
    ];
    let has_shell_cmd = trimmed.lines().any(|l| {
        let t = l.trim_start();
        shell_cmds.iter().any(|cmd| t.starts_with(cmd))
    });
    if shell_prompt || shell_pipes || has_shell_cmd {
        return "bash";
    }

    // 11. YAML
    if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
        return "yaml";
    }
    let yaml_lines = trimmed
        .lines()
        .filter(|l| {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') || t.ends_with(';') || t.contains("://") {
                return false;
            }
            if let Some((key, rest)) = t.split_once(':') {
                let key = key.trim_start_matches("- ").trim();
                !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
                    && (rest.is_empty() || rest.starts_with(' '))
            } else {
                false
            }
        })
        .count();
    if yaml_lines >= 2 {
        return "yaml";
    }

    PLAIN_LANGUAGE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_names_and_short_names_find_teams_languages() {
        assert_eq!(
            code_language("dockerfile").map(|l| l.id),
            Some("dockerFile")
        );
        assert_eq!(code_language("py").map(|l| l.name), Some("Python"));
        assert_eq!(code_language("SHELL").map(|l| l.name), Some("Bash"));
        assert_eq!(code_language("brainfuck"), None);
        assert!(ALIASES.iter().all(|(_, id)| code_language(id).is_some()));
    }

    #[test]
    fn detects_common_languages_and_defaults_to_plaintext() {
        assert_eq!(detect_code_language("hello world"), PLAIN_LANGUAGE);
        assert_eq!(detect_code_language("let a = 1;\n\u{2003}b"), PLAIN_LANGUAGE);
        assert_eq!(detect_code_language("#!/usr/bin/env bash\necho hi"), "bash");
        assert_eq!(detect_code_language("{\"a\": 1, \"b\": [2, 3]}"), "json");
        assert_eq!(
            detect_code_language("SELECT id, name FROM users WHERE active = true;"),
            "sql"
        );
        assert_eq!(detect_code_language("select clock_timestamp();"), "sql");
        assert_eq!(
            detect_code_language("# comment\n❯ . ~/.bash_profile\nsource .bash_profile"),
            "bash"
        );
        assert_eq!(
            detect_code_language("FROM alpine:3.20\nRUN apk add curl"),
            "dockerFile"
        );
        assert_eq!(
            detect_code_language("pub fn add(a: i32, b: i32) -> i32 { a + b }"),
            "rust"
        );
        assert_eq!(
            detect_code_language("package main\nfunc main() {}"),
            "go"
        );
        assert_eq!(
            detect_code_language("def greet(name):\n    return f'hi {name}'"),
            "python"
        );
        assert_eq!(
            detect_code_language("interface User { id: string }\nconst u = () => {};"),
            "typescript"
        );
        assert_eq!(
            detect_code_language("❯ rk get pods -n nvprd -o json | jq -r '.items[]'"),
            "bash"
        );
        assert_eq!(
            detect_code_language("apiVersion: v1\nkind: Pod\nmetadata:\n  name: web"),
            "yaml"
        );
        assert_eq!(detect_code_language("<div><p>hi</p></div>"), "html");
    }
}

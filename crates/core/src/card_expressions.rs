//! Adaptive Expressions evaluator and template expander for `Action.RunCommands`.

use std::collections::HashMap;

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommandsAction {
    pub commands: Vec<String>,
    pub on_failure: Vec<String>,
}

/// Runs `commands` sequentially against `data`. If any command fails, skips the remaining
/// commands and runs `on_failure` sequentially against `data`.
pub fn execute_run_commands(action: &RunCommandsAction, data: &mut Value) -> Result<(), String> {
    if !data.is_object() {
        *data = Value::Object(Map::new());
    }
    for command in &action.commands {
        if let Err(err) = eval_expression(command, data) {
            if action.on_failure.is_empty() {
                return Err(err);
            }
            for fallback in &action.on_failure {
                eval_expression(fallback, data)?;
            }
            return Ok(());
        }
    }
    Ok(())
}

/// Evaluates a single Adaptive Expression against mutable card `data`.
pub fn eval_expression(input: &str, data: &mut Value) -> Result<Value, String> {
    let tokens = tokenize(input)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_expr()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!("unexpected token at position {}", parser.pos));
    }
    eval_ast(&expr, data)
}

/// Expands `${...}` interpolations and `$when` conditions in a raw card JSON value against `data`.
pub fn expand_card_value(raw: &Value, data: &Value) -> Value {
    match raw {
        Value::Object(map) => {
            let obj_type = map.get("type").and_then(Value::as_str);
            let is_run_commands = obj_type == Some("Action.RunCommands");
            let is_show_card = obj_type == Some("Action.ShowCard");
            let is_numeric_or_bool_value = obj_type.is_some_and(|t| {
                matches!(
                    t,
                    "ProgressBar" | "Input.Number" | "Input.Toggle" | "Rating" | "Gauge"
                )
            });
            let mut out = Map::new();
            for (k, v) in map {
                if is_run_commands && (k == "commands" || k == "onFailure") {
                    out.insert(k.clone(), v.clone());
                    continue;
                }
                if is_show_card && k == "card" {
                    let mut child = v.clone();
                    if let Some(child_map) = child.as_object_mut()
                        && !child_map.contains_key("data")
                        && !child_map.contains_key("$data")
                        && !data.as_object().is_none_or(|m| m.is_empty())
                    {
                        child_map.insert("$inheritedData".to_owned(), data.clone());
                    }
                    out.insert(k.clone(), child);
                    continue;
                }
                if k == "$data" || k == "$when" || k == "$inheritedData" {
                    continue;
                }
                if (k == "isVisible" || k == "isEnabled")
                    && let Some(s) = v.as_str()
                    && let Some(inner) = single_interpolation(s)
                {
                    let mut scratch = data.clone();
                    if let Ok(val) = eval_expression(inner, &mut scratch) {
                        out.insert(k.clone(), Value::Bool(is_truthy(&val)));
                        continue;
                    }
                }
                let force_string =
                    matches!(
                        k.as_str(),
                        "text"
                            | "title"
                            | "altText"
                            | "placeholder"
                            | "label"
                            | "url"
                            | "fallbackText"
                            | "speak"
                            | "id"
                            | "verb"
                            | "tooltip"
                            | "code"
                            | "description"
                            | "popoverTitle"
                            | "errorMessage"
                            | "name"
                            | "style"
                            | "size"
                            | "color"
                            | "weight"
                            | "horizontalAlignment"
                            | "backgroundColor"
                            | "iconUrl"
                            | "poster"
                            | "associatedInputs"
                            | "mode"
                            | "elementId"
                            | "grid.area"
                            | "targetWidth"
                            | "spacing"
                            | "fontType"
                            | "websiteUrl"
                            | "contentUrl"
                    ) || (k == "value" && !is_numeric_or_bool_value && obj_type != Some("msteams"));
                if force_string && let Some(s) = v.as_str() {
                    out.insert(k.clone(), Value::String(expand_string(s, data)));
                    continue;
                }
                out.insert(k.clone(), expand_card_value(v, data));
            }
            if let Some(when_expr) = map.get("$when").and_then(Value::as_str) {
                let inner = single_interpolation(when_expr).unwrap_or(when_expr);
                let mut scratch = data.clone();
                if let Ok(val) = eval_expression(inner, &mut scratch)
                    && !is_truthy(&val)
                {
                    out.insert("isVisible".to_owned(), Value::Bool(false));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .filter(|item| {
                    let Some(when_expr) = item.get("$when").and_then(Value::as_str) else {
                        return true;
                    };
                    let inner = single_interpolation(when_expr).unwrap_or(when_expr);
                    let mut scratch = data.clone();
                    eval_expression(inner, &mut scratch).map_or(true, |v| is_truthy(&v))
                })
                .map(|item| expand_card_value(item, data))
                .collect(),
        ),
        Value::String(s) => {
            if let Some(inner) = single_interpolation(s) {
                let mut scratch = data.clone();
                if let Ok(val) = eval_expression(inner, &mut scratch) {
                    return val;
                }
            }
            Value::String(expand_string(s, data))
        }
        other => other.clone(),
    }
}

fn single_interpolation(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    let after = trimmed.strip_prefix("${")?;
    let end = find_matching_brace(after)?;
    (end + 1 == after.len()).then_some(&after[..end])
}

fn expand_string(input: &str, data: &Value) -> String {
    if !input.contains("${") {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = find_matching_brace(after) else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr_str = &after[..end];
        let mut scratch = data.clone();
        match eval_expression(expr_str, &mut scratch) {
            Ok(val) => out.push_str(&value_to_string(&val)),
            Err(_) => {
                out.push_str("${");
                out.push_str(expr_str);
                out.push('}');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in s.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Number(f64, bool),
    Str(String),
    Bool(bool),
    Null,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Dot,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Comma,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '\\' {
                    i += 1;
                    if i >= chars.len() {
                        return Err("unterminated escape".into());
                    }
                    let esc = match chars[i] {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        other => other,
                    };
                    s.push(esc);
                    i += 1;
                    continue;
                }
                if c == quote {
                    closed = true;
                    i += 1;
                    break;
                }
                s.push(c);
                i += 1;
            }
            if !closed {
                return Err("unterminated string literal".into());
            }
            tokens.push(Token::Str(s));
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            let mut is_float = false;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                if chars[i] == '.' {
                    if is_float {
                        break;
                    }
                    is_float = true;
                }
                i += 1;
            }
            let num_str: String = chars[start..i].iter().collect();
            let n: f64 = num_str
                .parse()
                .map_err(|_| format!("invalid number: {num_str}"))?;
            tokens.push(Token::Number(n, is_float));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let tok = match ident.as_str() {
                "true" => Token::Bool(true),
                "false" => Token::Bool(false),
                "null" => Token::Null,
                _ => Token::Ident(ident),
            };
            tokens.push(tok);
            continue;
        }
        let next = chars.get(i + 1).copied();
        let tok = match (ch, next) {
            ('=', Some('=')) => {
                i += 2;
                Token::Eq
            }
            ('!', Some('=')) => {
                i += 2;
                Token::Ne
            }
            ('<', Some('=')) => {
                i += 2;
                Token::Le
            }
            ('>', Some('=')) => {
                i += 2;
                Token::Ge
            }
            ('&', Some('&')) => {
                i += 2;
                Token::And
            }
            ('|', Some('|')) => {
                i += 2;
                Token::Or
            }
            ('=', _) => {
                i += 1;
                Token::Assign
            }
            ('<', _) => {
                i += 1;
                Token::Lt
            }
            ('>', _) => {
                i += 1;
                Token::Gt
            }
            ('!', _) => {
                i += 1;
                Token::Not
            }
            ('+', _) => {
                i += 1;
                Token::Plus
            }
            ('-', _) => {
                i += 1;
                Token::Minus
            }
            ('*', _) => {
                i += 1;
                Token::Star
            }
            ('/', _) => {
                i += 1;
                Token::Slash
            }
            ('%', _) => {
                i += 1;
                Token::Percent
            }
            ('.', _) => {
                i += 1;
                Token::Dot
            }
            ('[', _) => {
                i += 1;
                Token::LBracket
            }
            (']', _) => {
                i += 1;
                Token::RBracket
            }
            ('(', _) => {
                i += 1;
                Token::LParen
            }
            (')', _) => {
                i += 1;
                Token::RParen
            }
            (',', _) => {
                i += 1;
                Token::Comma
            }
            _ => return Err(format!("unexpected character: {ch}")),
        };
        tokens.push(tok);
    }
    Ok(tokens)
}

#[derive(Debug, Clone)]
enum Expr {
    Literal(Value),
    Ident(String),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Unary(UnaryOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Assign(Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy)]
enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

const MAX_EXPR_DEPTH: usize = 64;
const MAX_ARRAY_ASSIGN_LEN: usize = 10_000;

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(tok)
    }

    fn eat(&mut self, expected: &Token) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_EXPR_DEPTH {
            return Err("expression nesting limit exceeded".into());
        }
        Ok(())
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let res = self.parse_assign();
        self.depth -= 1;
        res
    }

    fn parse_assign(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_or()?;
        if self.eat(&Token::Assign) {
            self.enter_depth()?;
            let res = self.parse_assign();
            self.depth -= 1;
            let rhs = res?;
            Ok(Expr::Assign(Box::new(lhs), Box::new(rhs)))
        } else {
            Ok(lhs)
        }
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_and()?;
        let mut chain = 0usize;
        while self.eat(&Token::Or) {
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            let rhs = self.parse_and()?;
            expr = Expr::Binary(BinOp::Or, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_eq()?;
        let mut chain = 0usize;
        while self.eat(&Token::And) {
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            let rhs = self.parse_eq()?;
            expr = Expr::Binary(BinOp::And, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_eq(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_cmp()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Eq) => BinOp::Eq,
                Some(Token::Ne) => BinOp::Ne,
                _ => break,
            };
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            self.pos += 1;
            let rhs = self.parse_cmp()?;
            expr = Expr::Binary(op, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_add()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Lt) => BinOp::Lt,
                Some(Token::Le) => BinOp::Le,
                Some(Token::Gt) => BinOp::Gt,
                Some(Token::Ge) => BinOp::Ge,
                _ => break,
            };
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            self.pos += 1;
            let rhs = self.parse_add()?;
            expr = Expr::Binary(op, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_mul()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinOp::Add,
                Some(Token::Minus) => BinOp::Sub,
                _ => break,
            };
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            self.pos += 1;
            let rhs = self.parse_mul()?;
            expr = Expr::Binary(op, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_unary()?;
        let mut chain = 0usize;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinOp::Mul,
                Some(Token::Slash) => BinOp::Div,
                Some(Token::Percent) => BinOp::Mod,
                _ => break,
            };
            chain += 1;
            if self.depth + chain > MAX_EXPR_DEPTH {
                return Err("expression nesting limit exceeded".into());
            }
            self.pos += 1;
            let rhs = self.parse_unary()?;
            expr = Expr::Binary(op, Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Not) => {
                self.enter_depth()?;
                self.pos += 1;
                let res = self
                    .parse_unary()
                    .map(|e| Expr::Unary(UnaryOp::Not, Box::new(e)));
                self.depth -= 1;
                res
            }
            Some(Token::Minus) => {
                self.enter_depth()?;
                self.pos += 1;
                let res = self
                    .parse_unary()
                    .map(|e| Expr::Unary(UnaryOp::Neg, Box::new(e)));
                self.depth -= 1;
                res
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;
        let mut chain = 0usize;
        loop {
            if self.eat(&Token::Dot) {
                chain += 1;
                if self.depth + chain > MAX_EXPR_DEPTH {
                    return Err("expression nesting limit exceeded".into());
                }
                let Some(Token::Ident(name)) = self.next() else {
                    return Err("expected property name after '.'".into());
                };
                expr = Expr::Member(Box::new(expr), name);
            } else if self.eat(&Token::LBracket) {
                chain += 1;
                if self.depth + chain > MAX_EXPR_DEPTH {
                    return Err("expression nesting limit exceeded".into());
                }
                let index = self.parse_expr()?;
                if !self.eat(&Token::RBracket) {
                    return Err("expected ']'".into());
                }
                expr = Expr::Index(Box::new(expr), Box::new(index));
            } else if self.eat(&Token::LParen) {
                chain += 1;
                if self.depth + chain > MAX_EXPR_DEPTH {
                    return Err("expression nesting limit exceeded".into());
                }
                let Expr::Ident(name) = expr else {
                    return Err("function call target must be an identifier".into());
                };
                let mut args = Vec::new();
                if !self.eat(&Token::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if self.eat(&Token::RParen) {
                            break;
                        }
                        if !self.eat(&Token::Comma) {
                            return Err("expected ',' or ')' in argument list".into());
                        }
                    }
                }
                expr = Expr::Call(name, args);
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Null) => Ok(Expr::Literal(Value::Null)),
            Some(Token::Bool(b)) => Ok(Expr::Literal(Value::Bool(b))),
            Some(Token::Str(s)) => Ok(Expr::Literal(Value::String(s))),
            Some(Token::Number(n, is_float)) => {
                if !is_float && n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                    Ok(Expr::Literal(Value::Number((n as i64).into())))
                } else {
                    let num = serde_json::Number::from_f64(n)
                        .ok_or_else(|| "invalid floating-point number".to_owned())?;
                    Ok(Expr::Literal(Value::Number(num)))
                }
            }
            Some(Token::Ident(name)) => Ok(Expr::Ident(name)),
            Some(Token::LParen) => {
                let expr = self.parse_expr()?;
                if !self.eat(&Token::RParen) {
                    return Err("expected ')'".into());
                }
                Ok(expr)
            }
            _ => Err("expected expression".into()),
        }
    }
}

enum PathSegment {
    Key(String),
    Index(usize),
}

fn extract_path(expr: &Expr, data: &mut Value) -> Result<Vec<PathSegment>, String> {
    match expr {
        Expr::Ident(name) => {
            if name == "$data" || name == "$root" {
                Ok(Vec::new())
            } else {
                Ok(vec![PathSegment::Key(name.clone())])
            }
        }
        Expr::Member(base, key) => {
            let mut segs = extract_path(base, data)?;
            segs.push(PathSegment::Key(key.clone()));
            Ok(segs)
        }
        Expr::Index(base, idx_expr) => {
            let mut segs = extract_path(base, data)?;
            let idx_val = eval_ast(idx_expr, data)?;
            match idx_val {
                Value::String(k) => segs.push(PathSegment::Key(k)),
                Value::Number(n) => {
                    let i = n
                        .as_u64()
                        .ok_or_else(|| "array index must be a non-negative integer".to_owned())?;
                    let idx = usize::try_from(i)
                        .map_err(|_| "array index exceeds platform usize".to_owned())?;
                    segs.push(PathSegment::Index(idx));
                }
                _ => return Err("invalid index target".into()),
            }
            Ok(segs)
        }
        _ => Err("assignment target must be a variable or property path".into()),
    }
}

fn assign_at_path(data: &mut Value, path: &[PathSegment], value: Value) -> Result<(), String> {
    if path.is_empty() {
        *data = value;
        return Ok(());
    }
    let mut cursor = data;
    for (idx, seg) in path.iter().enumerate() {
        let is_last = idx + 1 == path.len();
        match seg {
            PathSegment::Key(key) => {
                if !cursor.is_object() {
                    *cursor = Value::Object(Map::new());
                }
                let map = cursor.as_object_mut().expect("ensured object");
                if is_last {
                    map.insert(key.clone(), value);
                    return Ok(());
                }
                cursor = map
                    .entry(key.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
            }
            PathSegment::Index(i) => {
                let Some(arr) = cursor.as_array_mut() else {
                    return Err("cannot index non-array in assignment".into());
                };
                if is_last {
                    if *i >= MAX_ARRAY_ASSIGN_LEN {
                        return Err(format!(
                            "array index {i} exceeds maximum size {MAX_ARRAY_ASSIGN_LEN}"
                        ));
                    }
                    if *i >= arr.len() {
                        arr.resize(*i + 1, Value::Null);
                    }
                    arr[*i] = value;
                    return Ok(());
                }
                if *i >= arr.len() {
                    return Err("array index out of bounds".into());
                }
                cursor = &mut arr[*i];
            }
        }
    }
    Ok(())
}

fn eval_ast(expr: &Expr, data: &mut Value) -> Result<Value, String> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Ident(name) => {
            if name == "$data" || name == "$root" {
                Ok(data.clone())
            } else {
                Ok(data.get(name).cloned().unwrap_or(Value::Null))
            }
        }
        Expr::Member(base, key) => {
            let target = eval_ast(base, data)?;
            Ok(target.get(key).cloned().unwrap_or(Value::Null))
        }
        Expr::Index(base, idx_expr) => {
            let target = eval_ast(base, data)?;
            let idx = eval_ast(idx_expr, data)?;
            match (target, idx) {
                (Value::Array(arr), Value::Number(n)) => Ok(n
                    .as_u64()
                    .and_then(|i| arr.get(i as usize).cloned())
                    .unwrap_or(Value::Null)),
                (Value::Object(map), Value::String(k)) => {
                    Ok(map.get(&k).cloned().unwrap_or(Value::Null))
                }
                _ => Ok(Value::Null),
            }
        }
        Expr::Assign(lhs, rhs) => {
            let path = extract_path(lhs, data)?;
            let val = eval_ast(rhs, data)?;
            assign_at_path(data, &path, val.clone())?;
            Ok(val)
        }
        Expr::Unary(op, inner) => {
            let v = eval_ast(inner, data)?;
            match op {
                UnaryOp::Not => Ok(Value::Bool(!is_truthy(&v))),
                UnaryOp::Neg => number_value(-as_f64(&v)?),
            }
        }
        Expr::Binary(op, lhs, rhs) => match op {
            BinOp::Or => {
                let l = eval_ast(lhs, data)?;
                if is_truthy(&l) {
                    Ok(Value::Bool(true))
                } else {
                    Ok(Value::Bool(is_truthy(&eval_ast(rhs, data)?)))
                }
            }
            BinOp::And => {
                let l = eval_ast(lhs, data)?;
                if !is_truthy(&l) {
                    Ok(Value::Bool(false))
                } else {
                    Ok(Value::Bool(is_truthy(&eval_ast(rhs, data)?)))
                }
            }
            _ => {
                let l = eval_ast(lhs, data)?;
                let r = eval_ast(rhs, data)?;
                eval_binary(*op, l, r)
            }
        },
        Expr::Call(name, args) => eval_call(name, args, data),
    }
}

fn eval_binary(op: BinOp, l: Value, r: Value) -> Result<Value, String> {
    match op {
        BinOp::Eq => Ok(Value::Bool(values_equal(&l, &r))),
        BinOp::Ne => Ok(Value::Bool(!values_equal(&l, &r))),
        BinOp::Lt => Ok(Value::Bool(compare_values(&l, &r)? < 0)),
        BinOp::Le => Ok(Value::Bool(compare_values(&l, &r)? <= 0)),
        BinOp::Gt => Ok(Value::Bool(compare_values(&l, &r)? > 0)),
        BinOp::Ge => Ok(Value::Bool(compare_values(&l, &r)? >= 0)),
        BinOp::Add => match (&l, &r) {
            (Value::String(a), _) => Ok(Value::String(format!("{a}{}", value_to_string(&r)))),
            (_, Value::String(b)) => Ok(Value::String(format!("{}{b}", value_to_string(&l)))),
            _ => number_value(as_f64(&l)? + as_f64(&r)?),
        },
        BinOp::Sub => number_value(as_f64(&l)? - as_f64(&r)?),
        BinOp::Mul => number_value(as_f64(&l)? * as_f64(&r)?),
        BinOp::Div => {
            let denom = as_f64(&r)?;
            if denom == 0.0 {
                return Err("division by zero".into());
            }
            number_value(as_f64(&l)? / denom)
        }
        BinOp::Mod => {
            let denom = as_f64(&r)?;
            if denom == 0.0 {
                return Err("division by zero".into());
            }
            number_value(as_f64(&l)? % denom)
        }
        BinOp::Or | BinOp::And => unreachable!(),
    }
}

fn eval_call(name: &str, args: &[Expr], data: &mut Value) -> Result<Value, String> {
    // Short-circuiting functions first.
    match name {
        "if" => {
            if args.len() != 3 {
                return Err("if() expects 3 arguments".into());
            }
            let cond = eval_ast(&args[0], data)?;
            return if is_truthy(&cond) {
                eval_ast(&args[1], data)
            } else {
                eval_ast(&args[2], data)
            };
        }
        "and" => {
            for arg in args {
                if !is_truthy(&eval_ast(arg, data)?) {
                    return Ok(Value::Bool(false));
                }
            }
            return Ok(Value::Bool(true));
        }
        "or" => {
            for arg in args {
                if is_truthy(&eval_ast(arg, data)?) {
                    return Ok(Value::Bool(true));
                }
            }
            return Ok(Value::Bool(false));
        }
        _ => {}
    }

    let mut vals = Vec::with_capacity(args.len());
    for arg in args {
        vals.push(eval_ast(arg, data)?);
    }

    match name {
        "throw" => {
            let msg = vals
                .first()
                .map(value_to_string)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "command failed".to_owned());
            Err(msg)
        }
        "not" => {
            let v = vals.first().ok_or("not() expects 1 argument")?;
            Ok(Value::Bool(!is_truthy(v)))
        }
        "equals" => {
            if vals.len() != 2 {
                return Err("equals() expects 2 arguments".into());
            }
            Ok(Value::Bool(values_equal(&vals[0], &vals[1])))
        }
        "exists" => Ok(Value::Bool(vals.first().is_some_and(|v| !v.is_null()))),
        "empty" => Ok(Value::Bool(match vals.first() {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            Some(Value::Object(m)) => m.is_empty(),
            _ => false,
        })),
        "coalesce" => Ok(vals
            .into_iter()
            .find(|v| !v.is_null())
            .unwrap_or(Value::Null)),
        "add" => {
            if vals.len() != 2 {
                return Err("add() expects 2 arguments".into());
            }
            number_value(as_f64(&vals[0])? + as_f64(&vals[1])?)
        }
        "sub" => {
            if vals.len() != 2 {
                return Err("sub() expects 2 arguments".into());
            }
            number_value(as_f64(&vals[0])? - as_f64(&vals[1])?)
        }
        "mul" => {
            if vals.len() != 2 {
                return Err("mul() expects 2 arguments".into());
            }
            number_value(as_f64(&vals[0])? * as_f64(&vals[1])?)
        }
        "div" => {
            if vals.len() != 2 {
                return Err("div() expects 2 arguments".into());
            }
            let d = as_f64(&vals[1])?;
            if d == 0.0 {
                return Err("division by zero".into());
            }
            number_value(as_f64(&vals[0])? / d)
        }
        "mod" => {
            if vals.len() != 2 {
                return Err("mod() expects 2 arguments".into());
            }
            let d = as_f64(&vals[1])?;
            if d == 0.0 {
                return Err("division by zero".into());
            }
            number_value(as_f64(&vals[0])? % d)
        }
        "min" => {
            let mut iter = vals.iter();
            let first = iter.next().ok_or("min() expects at least 1 argument")?;
            let mut best = as_f64(first)?;
            for v in iter {
                best = best.min(as_f64(v)?);
            }
            number_value(best)
        }
        "max" => {
            let mut iter = vals.iter();
            let first = iter.next().ok_or("max() expects at least 1 argument")?;
            let mut best = as_f64(first)?;
            for v in iter {
                best = best.max(as_f64(v)?);
            }
            number_value(best)
        }
        "count" | "length" => {
            let n = match vals.first() {
                Some(Value::String(s)) => s.chars().count(),
                Some(Value::Array(a)) => a.len(),
                Some(Value::Object(m)) => m.len(),
                _ => 0,
            };
            Ok(Value::Number((n as u64).into()))
        }
        "concat" => Ok(Value::String(
            vals.iter().map(value_to_string).collect::<String>(),
        )),
        "toLower" => Ok(Value::String(
            vals.first()
                .map(value_to_string)
                .unwrap_or_default()
                .to_lowercase(),
        )),
        "toUpper" => Ok(Value::String(
            vals.first()
                .map(value_to_string)
                .unwrap_or_default()
                .to_uppercase(),
        )),
        "trim" => Ok(Value::String(
            vals.first()
                .map(value_to_string)
                .unwrap_or_default()
                .trim()
                .to_owned(),
        )),
        "contains" => {
            if vals.len() != 2 {
                return Err("contains() expects 2 arguments".into());
            }
            Ok(Value::Bool(match &vals[0] {
                Value::String(s) => s.contains(&value_to_string(&vals[1])),
                Value::Array(a) => a.iter().any(|item| values_equal(item, &vals[1])),
                Value::Object(m) => m.contains_key(&value_to_string(&vals[1])),
                _ => false,
            }))
        }
        "startsWith" => {
            if vals.len() != 2 {
                return Err("startsWith() expects 2 arguments".into());
            }
            Ok(Value::Bool(
                value_to_string(&vals[0]).starts_with(&value_to_string(&vals[1])),
            ))
        }
        "endsWith" => {
            if vals.len() != 2 {
                return Err("endsWith() expects 2 arguments".into());
            }
            Ok(Value::Bool(
                value_to_string(&vals[0]).ends_with(&value_to_string(&vals[1])),
            ))
        }
        "replace" => {
            if vals.len() != 3 {
                return Err("replace() expects 3 arguments".into());
            }
            Ok(Value::String(value_to_string(&vals[0]).replace(
                &value_to_string(&vals[1]),
                &value_to_string(&vals[2]),
            )))
        }
        "split" => {
            if vals.len() != 2 {
                return Err("split() expects 2 arguments".into());
            }
            let parts = value_to_string(&vals[0])
                .split(&value_to_string(&vals[1]))
                .map(|s| Value::String(s.to_owned()))
                .collect();
            Ok(Value::Array(parts))
        }
        "join" => {
            if vals.len() != 2 {
                return Err("join() expects 2 arguments".into());
            }
            let sep = value_to_string(&vals[1]);
            let parts: Vec<String> = vals[0]
                .as_array()
                .map(|arr| arr.iter().map(value_to_string).collect())
                .unwrap_or_default();
            Ok(Value::String(parts.join(&sep)))
        }
        "string" => Ok(Value::String(
            vals.first().map(value_to_string).unwrap_or_default(),
        )),
        "int" => {
            let v = vals.first().ok_or("int() expects 1 argument")?;
            let n = match v {
                Value::Number(num) => num
                    .as_i64()
                    .or_else(|| num.as_f64().map(|f| f as i64))
                    .ok_or("invalid integer")?,
                Value::String(s) => s.trim().parse::<i64>().map_err(|_| "invalid integer")?,
                Value::Bool(b) => i64::from(*b),
                _ => return Err("cannot convert to int".into()),
            };
            Ok(Value::Number(n.into()))
        }
        "float" => {
            let v = vals.first().ok_or("float() expects 1 argument")?;
            number_value(as_f64(v)?)
        }
        "bool" => Ok(Value::Bool(vals.first().is_some_and(is_truthy))),
        "json" => {
            let s = vals.first().map(value_to_string).unwrap_or_default();
            serde_json::from_str(&s).map_err(|e| e.to_string())
        }
        "first" => Ok(vals
            .first()
            .and_then(Value::as_array)
            .and_then(|a| a.first().cloned())
            .unwrap_or(Value::Null)),
        "last" => Ok(vals
            .first()
            .and_then(Value::as_array)
            .and_then(|a| a.last().cloned())
            .unwrap_or(Value::Null)),
        "setProperty" | "addProperty" => {
            if vals.len() != 3 {
                return Err(format!("{name}() expects 3 arguments"));
            }
            let mut obj = vals[0].as_object().cloned().unwrap_or_default();
            obj.insert(value_to_string(&vals[1]), vals[2].clone());
            Ok(Value::Object(obj))
        }
        "removeProperty" => {
            if vals.len() != 2 {
                return Err("removeProperty() expects 2 arguments".into());
            }
            let mut obj = vals[0].as_object().cloned().unwrap_or_default();
            obj.remove(&value_to_string(&vals[1]));
            Ok(Value::Object(obj))
        }
        "createArray" => Ok(Value::Array(vals)),
        _ => Err(format!("unknown function: {name}")),
    }
}

pub fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn as_f64(v: &Value) -> Result<f64, String> {
    match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| "invalid number".to_owned()),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .map_err(|_| format!("not a number: {s}")),
        _ => Err("expected a number".into()),
    }
}

fn number_value(n: f64) -> Result<Value, String> {
    if !n.is_finite() {
        return Err("non-finite numeric result".into());
    }
    if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        Ok(Value::Number((n as i64).into()))
    } else {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .ok_or_else(|| "invalid number".to_owned())
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn compare_values(a: &Value, b: &Value) -> Result<i8, String> {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => {
            let x = as_f64(a)?;
            let y = as_f64(b)?;
            Ok(if x < y {
                -1
            } else if x > y {
                1
            } else {
                0
            })
        }
        (Value::String(x), Value::String(y)) => Ok(if x < y {
            -1
        } else if x > y {
            1
        } else {
            0
        }),
        _ => Err("cannot compare values".into()),
    }
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[allow(dead_code)]
fn _unused(_: HashMap<String, Value>) {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{RunCommandsAction, eval_expression, execute_run_commands, expand_card_value};

    #[test]
    fn evaluates_expressions_and_assigns_paths() {
        let mut data = json!({"count": 2, "user": {"name": "Ada"}});
        assert_eq!(eval_expression("count + 3", &mut data).unwrap(), json!(5));
        assert_eq!(
            eval_expression("count = count + 1", &mut data).unwrap(),
            json!(3)
        );
        assert_eq!(data["count"], json!(3));

        eval_expression("status.label = concat('Hello ', user.name)", &mut data).unwrap();
        assert_eq!(data["status"]["label"], json!("Hello Ada"));
    }

    #[test]
    fn skips_remaining_commands_and_runs_on_failure() {
        let mut data = json!({"step": 0, "failed": false});
        let action = RunCommandsAction {
            commands: vec!["step = 1".into(), "x = 1 / 0".into(), "step = 2".into()],
            on_failure: vec!["failed = true".into(), "reason = 'boom'".into()],
        };
        execute_run_commands(&action, &mut data).unwrap();
        assert_eq!(data["step"], json!(1));
        assert_eq!(data["failed"], json!(true));
        assert_eq!(data["reason"], json!("boom"));
    }

    #[test]
    fn expands_interpolations_and_keeps_run_commands_raw() {
        let raw = json!({
            "$data": {"count": 4, "show": true},
            "body": [
                {"type": "TextBlock", "text": "Count: ${count}", "isVisible": "${show}"},
                {"type": "TextBlock", "text": "Hidden", "$when": "${!show}"}
            ],
            "actions": [
                {
                    "type": "Action.RunCommands",
                    "title": "Add (${count})",
                    "commands": ["count = count + 1"],
                    "onFailure": "error = 'failed'"
                }
            ]
        });
        let expanded = expand_card_value(&raw, &raw["$data"]);
        assert_eq!(expanded["body"][0]["text"], json!("Count: 4"));
        assert_eq!(expanded["body"][0]["isVisible"], json!(true));
        assert_eq!(expanded["body"].as_array().unwrap().len(), 1);
        assert_eq!(expanded["actions"][0]["title"], json!("Add (4)"));
        assert_eq!(
            expanded["actions"][0]["commands"],
            json!(["count = count + 1"])
        );
    }

    #[test]
    fn rejects_deeply_nested_expressions_and_oversized_array_assignments() {
        let mut data = json!({"items": []});
        let deep_unary = format!("{}true", "!".repeat(80));
        assert!(eval_expression(&deep_unary, &mut data).is_err());

        let deep_add = std::iter::repeat_n("1", 80).collect::<Vec<_>>().join(" + ");
        assert!(eval_expression(&deep_add, &mut data).is_err());

        let deep_assign = format!("{}1", "x = ".repeat(80));
        assert!(eval_expression(&deep_assign, &mut data).is_err());

        assert!(eval_expression("items[1099511627776] = 0", &mut data).is_err());
    }

    #[test]
    fn preserves_value_types_for_numeric_and_data_bindings_while_keeping_text_strings() {
        let raw = json!({
            "type": "AdaptiveCard",
            "data": {"count": 2},
            "body": [
                {"type": "TextBlock", "text": "${count}"},
                {"type": "ProgressBar", "value": "${count}", "max": 5},
                {"type": "FactSet", "facts": [{"title": "N", "value": "${count}"}]},
                {"type": "CodeBlock", "code": "${count}"}
            ],
            "actions": [
                {"type": "Action.Submit", "title": "Send", "data": {"count": "${count}"}}
            ]
        });
        let expanded = expand_card_value(&raw, &raw["data"]);
        assert_eq!(expanded["body"][0]["text"], json!("2"));
        assert_eq!(expanded["body"][1]["value"], json!(2));
        assert_eq!(expanded["body"][2]["facts"][0]["value"], json!("2"));
        assert_eq!(expanded["body"][3]["code"], json!("2"));
        assert_eq!(expanded["actions"][0]["data"]["count"], json!(2));
    }
}

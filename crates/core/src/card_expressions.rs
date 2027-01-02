//! Adaptive Expressions evaluator for `Action.RunCommands`.

use serde_json::{Map, Value};

use crate::spans::Span;

const MAX_EXPR_DEPTH: usize = 64;
/// Bytes for all values of a run together.
const BUDGET: usize = 4 * 1024 * 1024;
const VALUE_SIZE: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommandsAction {
    pub commands: Vec<String>,
    pub on_failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandContext {
    pub inputs: Value,
    pub root: Value,
}

impl Default for CommandContext {
    fn default() -> Self {
        Self {
            inputs: Value::Object(Map::new()),
            root: Value::Object(Map::new()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawPropertyChange {
    pub id: String,
    pub property: String,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CardPropertyChange {
    ElementText { id: String, spans: Vec<Span> },
    Visible { id: String, visible: bool },
    ActionEnabled { id: String, enabled: bool },
    ActionTitle { id: String, title: String },
    ActionTooltip { id: String, tooltip: String },
}

struct ExecEnv<'a> {
    vars: Map<String, Value>,
    ctx: &'a CommandContext,
    changes: Vec<RawPropertyChange>,
    budget: usize,
}

impl ExecEnv<'_> {
    /// The commands come from somebody else, and a few that double a text would fill the memory.
    fn pay(&mut self, size: usize) -> Result<(), String> {
        self.budget = (self.budget.checked_sub(size)).ok_or("the values are too large")?;
        Ok(())
    }
}

fn size_of(value: &Value) -> usize {
    let inner = match value {
        Value::String(text) => text.len(),
        Value::Array(items) => items.iter().map(size_of).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| key.len() + size_of(item))
            .sum(),
        _ => 0,
    };
    inner + VALUE_SIZE
}

/// Runs the commands one after the other until one fails; `on_failure` runs then. What was
/// changed before stays, and a failure is only logged, as in Teams.
pub(crate) fn execute_run_commands(
    action: &RunCommandsAction,
    ctx: &CommandContext,
) -> Vec<RawPropertyChange> {
    let mut env = ExecEnv {
        vars: Map::new(),
        ctx,
        changes: Vec::new(),
        budget: BUDGET,
    };
    let commands = &action.commands;
    let failed = (commands.iter()).any(|command| !runs(command, &mut env));
    if let Some(on_failure) = action.on_failure.as_ref().filter(|_| failed) {
        env.budget = BUDGET;
        runs(on_failure, &mut env);
    }
    env.changes
}

fn runs(command: &str, env: &mut ExecEnv<'_>) -> bool {
    eval_command(command, env)
        // The error can hold what the user typed.
        .inspect_err(|_| log::warn!("a command of a card failed"))
        .is_ok()
}

fn eval_command(input: &str, env: &mut ExecEnv<'_>) -> Result<Value, String> {
    let tokens = tokenize(input)?;
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
        depth: 0,
    };
    let stmt = parser.parse_statement()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!("unexpected token at position {}", parser.pos));
    }
    match stmt {
        Statement::Bind(name, expr) => {
            let val = eval_ast(&expr, env)?;
            env.vars.insert(name, val.clone());
            Ok(val)
        }
        Statement::Expr(expr) => eval_ast(&expr, env),
    }
}

/// Evaluates a standalone expression against `ctx` (without `$var` bindings from prior commands).
#[cfg(test)]
pub fn eval_expression(input: &str, ctx: &CommandContext) -> Result<Value, String> {
    let mut env = ExecEnv {
        vars: Map::new(),
        ctx,
        changes: Vec::new(),
        budget: BUDGET,
    };
    eval_command(input, &mut env)
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Number(f64, bool),
    Str(String),
    Bool(bool),
    Null,
    Bind, // :=
    Plus,
    Minus,
    Star,
    Slash,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    In,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut tokens = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            let quote = ch;
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < bytes.len() {
                let c = input[i..].chars().next().expect("valid utf-8");
                if c == '\\' && i + 1 < bytes.len() {
                    i += 1;
                    let esc = input[i..].chars().next().expect("valid utf-8");
                    match esc {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '\'' => s.push('\''),
                        '"' => s.push('"'),
                        other => s.push(other),
                    }
                    i += esc.len_utf8();
                } else if c == quote {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    s.push(c);
                    i += c.len_utf8();
                }
            }
            if !closed {
                return Err("unterminated string literal".into());
            }
            tokens.push(Token::Str(s));
            continue;
        }
        if ch.is_ascii_digit() {
            let start = i;
            let mut has_dot = false;
            while i < bytes.len() {
                let c = bytes[i] as char;
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == '.' && !has_dot && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    has_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let num: f64 = input[start..i]
                .parse()
                .map_err(|_| format!("invalid number: {}", &input[start..i]))?;
            tokens.push(Token::Number(num, has_dot));
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' || ch == '$' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = bytes[i] as char;
                if c.is_ascii_alphanumeric() || c == '_' {
                    i += 1;
                } else {
                    break;
                }
            }
            let ident = &input[start..i];
            let tok = match ident {
                "true" => Token::Bool(true),
                "false" => Token::Bool(false),
                "null" => Token::Null,
                "in" => Token::In,
                _ => Token::Ident(ident.to_owned()),
            };
            tokens.push(tok);
            continue;
        }
        let two = input.get(i..i + 2);
        let tok = match two {
            Some(":=") => {
                i += 2;
                Token::Bind
            }
            Some("==") => {
                i += 2;
                Token::Eq
            }
            Some("!=") => {
                i += 2;
                Token::Ne
            }
            Some("<=") => {
                i += 2;
                Token::Le
            }
            Some(">=") => {
                i += 2;
                Token::Ge
            }
            Some("&&") => {
                i += 2;
                Token::And
            }
            Some("||") => {
                i += 2;
                Token::Or
            }
            _ => {
                i += 1;
                match ch {
                    '+' => Token::Plus,
                    '-' => Token::Minus,
                    '*' => Token::Star,
                    '/' => Token::Slash,
                    '<' => Token::Lt,
                    '>' => Token::Gt,
                    '(' => Token::LParen,
                    ')' => Token::RParen,
                    '[' => Token::LBracket,
                    ']' => Token::RBracket,
                    '.' => Token::Dot,
                    ',' => Token::Comma,
                    _ => return Err(format!("unexpected character: {ch}")),
                }
            }
        };
        tokens.push(tok);
    }
    Ok(tokens)
}

#[derive(Debug, Clone)]
enum Statement {
    Bind(String, Expr),
    Expr(Expr),
}

#[derive(Debug, Clone)]
enum Expr {
    Literal(Value),
    List(Vec<Expr>),
    Ident(String),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Neg(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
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
    In,
    Add,
    Sub,
    Mul,
    Div,
}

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

    fn parse_statement(&mut self) -> Result<Statement, String> {
        if let Some(Token::Ident(name)) = self.peek().cloned()
            && self.tokens.get(self.pos + 1) == Some(&Token::Bind)
        {
            self.pos += 2;
            let expr = self.parse_expr()?;
            return Ok(Statement::Bind(name, expr));
        }
        Ok(Statement::Expr(self.parse_expr()?))
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.enter_depth()?;
        let res = self.parse_or();
        self.depth -= 1;
        res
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
                Some(Token::In) => BinOp::In,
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
        if self.eat(&Token::Minus) {
            self.enter_depth()?;
            let res = self.parse_unary().map(|e| Expr::Neg(Box::new(e)));
            self.depth -= 1;
            res
        } else {
            self.parse_postfix()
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
            Some(Token::LBracket) => {
                let mut items = Vec::new();
                if !self.eat(&Token::RBracket) {
                    loop {
                        items.push(self.parse_expr()?);
                        if self.eat(&Token::RBracket) {
                            break;
                        }
                        if !self.eat(&Token::Comma) {
                            return Err("expected ',' or ']' in list literal".into());
                        }
                    }
                }
                Ok(Expr::List(items))
            }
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

fn eval_ast(expr: &Expr, env: &mut ExecEnv<'_>) -> Result<Value, String> {
    let value = eval_node(expr, env)?;
    env.pay(size_of(&value))?;
    Ok(value)
}

fn eval_node(expr: &Expr, env: &mut ExecEnv<'_>) -> Result<Value, String> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(eval_ast(item, env)?);
            }
            Ok(Value::Array(out))
        }
        Expr::Ident(name) => match name.as_str() {
            "$var" => Ok(Value::Object(env.vars.clone())),
            "$root" => Ok(env.ctx.root.clone()),
            _ => Ok(env.vars.get(name).cloned().unwrap_or(Value::Null)),
        },
        Expr::Member(base, key) => {
            let target = eval_ast(base, env)?;
            Ok(target.get(key).cloned().unwrap_or(Value::Null))
        }
        Expr::Index(base, idx_expr) => {
            let target = eval_ast(base, env)?;
            let idx = eval_ast(idx_expr, env)?;
            match (target, idx) {
                (Value::Array(arr), Value::Number(n)) => Ok(n
                    .as_u64()
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| arr.get(i).cloned())
                    .unwrap_or(Value::Null)),
                (Value::Object(map), Value::String(k)) => {
                    Ok(map.get(&k).cloned().unwrap_or(Value::Null))
                }
                _ => Ok(Value::Null),
            }
        }
        Expr::Neg(inner) => {
            let v = eval_ast(inner, env)?;
            number_value(-as_f64(&v)?)
        }
        Expr::Binary(op, lhs, rhs) => {
            if matches!(op, BinOp::And) {
                let l = eval_ast(lhs, env)?;
                if !is_truthy(&l) {
                    return Ok(Value::Bool(false));
                }
                let r = eval_ast(rhs, env)?;
                return Ok(Value::Bool(is_truthy(&r)));
            }
            if matches!(op, BinOp::Or) {
                let l = eval_ast(lhs, env)?;
                if is_truthy(&l) {
                    return Ok(Value::Bool(true));
                }
                let r = eval_ast(rhs, env)?;
                return Ok(Value::Bool(is_truthy(&r)));
            }
            let l = eval_ast(lhs, env)?;
            let r = eval_ast(rhs, env)?;
            match op {
                BinOp::Eq => Ok(Value::Bool(values_equal(&l, &r))),
                BinOp::Ne => Ok(Value::Bool(!values_equal(&l, &r))),
                BinOp::Lt => Ok(Value::Bool(compare_values(&l, &r)? < 0)),
                BinOp::Le => Ok(Value::Bool(compare_values(&l, &r)? <= 0)),
                BinOp::Gt => Ok(Value::Bool(compare_values(&l, &r)? > 0)),
                BinOp::Ge => Ok(Value::Bool(compare_values(&l, &r)? >= 0)),
                BinOp::In => Ok(Value::Bool(value_in(&l, &r))),
                BinOp::Add => match (&l, &r) {
                    (Value::String(a), _) | (_, Value::String(a)) => {
                        let _ = a;
                        Ok(Value::String(format!(
                            "{}{}",
                            value_to_string(&l),
                            value_to_string(&r)
                        )))
                    }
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
                BinOp::And | BinOp::Or => unreachable!(),
            }
        }
        Expr::Call(name, args) => eval_call(name, args, env),
    }
}

fn eval_call(name: &str, args: &[Expr], env: &mut ExecEnv<'_>) -> Result<Value, String> {
    if name == "if" {
        if args.len() != 3 {
            return Err("if() expects 3 arguments".into());
        }
        let cond = eval_ast(&args[0], env)?;
        return if is_truthy(&cond) {
            eval_ast(&args[1], env)
        } else {
            eval_ast(&args[2], env)
        };
    }
    if name == "and" {
        for arg in args {
            if !is_truthy(&eval_ast(arg, env)?) {
                return Ok(Value::Bool(false));
            }
        }
        return Ok(Value::Bool(true));
    }
    if name == "or" {
        for arg in args {
            if is_truthy(&eval_ast(arg, env)?) {
                return Ok(Value::Bool(true));
            }
        }
        return Ok(Value::Bool(false));
    }

    let mut vals = Vec::with_capacity(args.len());
    for arg in args {
        vals.push(eval_ast(arg, env)?);
    }

    match name {
        "getInputs" => {
            if !vals.is_empty() {
                return Err("getInputs() expects 0 arguments".into());
            }
            Ok(env.ctx.inputs.clone())
        }
        "setProperty" => {
            if vals.len() != 2 {
                return Err("setProperty() expects 2 arguments".into());
            }
            let target = value_to_string(&vals[0]);
            let is_name = |name: &str| {
                !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
            };
            if let Some((id, prop)) = target.split_once(':')
                && is_name(id)
                && is_name(prop)
            {
                env.changes.push(RawPropertyChange {
                    id: id.to_owned(),
                    property: prop.to_owned(),
                    value: vals[1].clone(),
                });
            }
            Ok(Value::Null)
        }
        "not" => {
            if vals.len() != 1 {
                return Err("not() expects 1 argument".into());
            }
            Ok(Value::Bool(!is_truthy(&vals[0])))
        }
        "equals" => {
            if vals.len() != 2 {
                return Err("equals() expects 2 arguments".into());
            }
            Ok(Value::Bool(values_equal(&vals[0], &vals[1])))
        }
        "exists" => {
            if vals.len() != 1 {
                return Err("exists() expects 1 argument".into());
            }
            Ok(Value::Bool(!vals[0].is_null()))
        }
        "empty" => {
            if vals.len() != 1 {
                return Err("empty() expects 1 argument".into());
            }
            let is_empty = match &vals[0] {
                Value::Null => true,
                Value::String(s) => s.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Object(m) => m.is_empty(),
                _ => false,
            };
            Ok(Value::Bool(is_empty))
        }
        "coalesce" => Ok(vals
            .into_iter()
            .find(|v| !v.is_null())
            .unwrap_or(Value::Null)),
        "add" => {
            let mut sum = 0.0;
            for v in &vals {
                sum += as_f64(v)?;
            }
            number_value(sum)
        }
        "sub" => {
            if vals.len() != 2 {
                return Err("sub() expects 2 arguments".into());
            }
            number_value(as_f64(&vals[0])? - as_f64(&vals[1])?)
        }
        "mul" => {
            let mut prod = 1.0;
            for v in &vals {
                prod *= as_f64(v)?;
            }
            number_value(prod)
        }
        "div" => {
            if vals.len() != 2 {
                return Err("div() expects 2 arguments".into());
            }
            let denom = as_f64(&vals[1])?;
            if denom == 0.0 {
                return Err("division by zero".into());
            }
            number_value(as_f64(&vals[0])? / denom)
        }
        "min" => {
            let first = vals.first().ok_or("min() expects at least 1 argument")?;
            let mut best = as_f64(first)?;
            for v in &vals[1..] {
                best = best.min(as_f64(v)?);
            }
            number_value(best)
        }
        "max" => {
            let first = vals.first().ok_or("max() expects at least 1 argument")?;
            let mut best = as_f64(first)?;
            for v in &vals[1..] {
                best = best.max(as_f64(v)?);
            }
            number_value(best)
        }
        "count" | "length" => {
            if vals.len() != 1 {
                return Err(format!("{name}() expects 1 argument"));
            }
            let len = match &vals[0] {
                Value::String(s) => s.chars().count(),
                Value::Array(a) => a.len(),
                Value::Object(m) => m.len(),
                _ => 0,
            };
            Ok(Value::Number((len as u64).into()))
        }
        "concat" => Ok(Value::String(
            vals.iter()
                .map(value_to_string)
                .collect::<Vec<_>>()
                .join(""),
        )),
        "toLower" => {
            if vals.len() != 1 {
                return Err("toLower() expects 1 argument".into());
            }
            Ok(Value::String(value_to_string(&vals[0]).to_lowercase()))
        }
        "toUpper" => {
            if vals.len() != 1 {
                return Err("toUpper() expects 1 argument".into());
            }
            Ok(Value::String(value_to_string(&vals[0]).to_uppercase()))
        }
        "trim" => {
            if vals.len() != 1 {
                return Err("trim() expects 1 argument".into());
            }
            Ok(Value::String(value_to_string(&vals[0]).trim().to_owned()))
        }
        "contains" => {
            if vals.len() != 2 {
                return Err("contains() expects 2 arguments".into());
            }
            let found = match &vals[0] {
                Value::String(s) => s.contains(&value_to_string(&vals[1])),
                Value::Array(a) => a.iter().any(|item| values_equal(item, &vals[1])),
                Value::Object(m) => m.contains_key(&value_to_string(&vals[1])),
                _ => false,
            };
            Ok(Value::Bool(found))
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
            let text = value_to_string(&vals[0]);
            let (from, to) = (value_to_string(&vals[1]), value_to_string(&vals[2]));
            env.pay(text.matches(&from).count().saturating_mul(to.len()))?;
            Ok(Value::String(text.replace(&from, &to)))
        }
        "split" => {
            if vals.len() != 2 {
                return Err("split() expects 2 arguments".into());
            }
            let s = value_to_string(&vals[0]);
            let delim = value_to_string(&vals[1]);
            Ok(Value::Array(
                s.split(&delim)
                    .map(|part| Value::String(part.to_owned()))
                    .collect(),
            ))
        }
        "join" => {
            if vals.len() != 2 {
                return Err("join() expects 2 arguments".into());
            }
            let Some(arr) = vals[0].as_array() else {
                return Err("join() expects an array as first argument".into());
            };
            let delim = value_to_string(&vals[1]);
            env.pay(arr.len().saturating_mul(delim.len()))?;
            let joined = arr
                .iter()
                .map(value_to_string)
                .collect::<Vec<_>>()
                .join(&delim);
            Ok(Value::String(joined))
        }
        "string" => {
            if vals.len() != 1 {
                return Err("string() expects 1 argument".into());
            }
            Ok(Value::String(value_to_string(&vals[0])))
        }
        "int" => {
            if vals.len() != 1 {
                return Err("int() expects 1 argument".into());
            }
            let n = as_f64(&vals[0])?.trunc();
            number_value(n)
        }
        "float" => {
            if vals.len() != 1 {
                return Err("float() expects 1 argument".into());
            }
            number_value(as_f64(&vals[0])?)
        }
        "bool" => {
            if vals.len() != 1 {
                return Err("bool() expects 1 argument".into());
            }
            Ok(Value::Bool(is_truthy(&vals[0])))
        }
        "json" => {
            if vals.len() != 1 {
                return Err("json() expects 1 argument".into());
            }
            let s = value_to_string(&vals[0]);
            serde_json::from_str(&s).map_err(|e| format!("invalid JSON: {e}"))
        }
        "first" => {
            if vals.len() != 1 {
                return Err("first() expects 1 argument".into());
            }
            match &vals[0] {
                Value::Array(a) => Ok(a.first().cloned().unwrap_or(Value::Null)),
                Value::String(s) => Ok(s
                    .chars()
                    .next()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null)),
                _ => Ok(Value::Null),
            }
        }
        "last" => {
            if vals.len() != 1 {
                return Err("last() expects 1 argument".into());
            }
            match &vals[0] {
                Value::Array(a) => Ok(a.last().cloned().unwrap_or(Value::Null)),
                Value::String(s) => Ok(s
                    .chars()
                    .next_back()
                    .map(|c| Value::String(c.to_string()))
                    .unwrap_or(Value::Null)),
                _ => Ok(Value::Null),
            }
        }
        "createArray" => Ok(Value::Array(vals)),
        "throw" => {
            let msg = vals
                .first()
                .map(value_to_string)
                .unwrap_or_else(|| "command failed".into());
            Err(msg)
        }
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

fn value_in(lhs: &Value, rhs: &Value) -> bool {
    match rhs {
        Value::Array(arr) => arr.iter().any(|item| values_equal(lhs, item)),
        Value::String(s) => s.contains(&value_to_string(lhs)),
        Value::Object(map) => map.contains_key(&value_to_string(lhs)),
        _ => false,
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
        (Value::String(x), Value::String(y)) => Ok(match x.cmp(y) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }),
        _ => Err("cannot compare incompatible types".into()),
    }
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn executes_bind_get_inputs_root_in_and_set_property() {
        let action = RunCommandsAction {
            commands: vec![
                "inputs := getInputs()".into(),
                "allowed := $root.contextType in ['chat', 'channel']".into(),
                "setProperty('greeting:text', 'Hello ' + $var.inputs.name)".into(),
                "setProperty('form:isVisible', false)".into(),
                "setProperty('submit:isEnabled', $var.allowed)".into(),
            ],
            on_failure: Some("setProperty('greeting:text', 'Failed')".into()),
        };
        let ctx = CommandContext {
            inputs: json!({"name": "Ada"}),
            root: json!({"contextId": "19:abc", "contextType": "chat", "appId": "app-1"}),
        };
        let changes = execute_run_commands(&action, &ctx);
        assert_eq!(
            changes,
            vec![
                RawPropertyChange {
                    id: "greeting".into(),
                    property: "text".into(),
                    value: json!("Hello Ada"),
                },
                RawPropertyChange {
                    id: "form".into(),
                    property: "isVisible".into(),
                    value: json!(false),
                },
                RawPropertyChange {
                    id: "submit".into(),
                    property: "isEnabled".into(),
                    value: json!(true),
                },
            ]
        );
    }

    #[test]
    fn skips_remaining_commands_and_runs_single_on_failure() {
        let action = RunCommandsAction {
            commands: vec![
                "setProperty('status:text', 'step 1')".into(),
                "throw('boom')".into(),
                "setProperty('status:text', 'step 2')".into(),
            ],
            on_failure: Some("setProperty('status:text', 'rolled back')".into()),
        };
        let changes = execute_run_commands(&action, &CommandContext::default());
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].value, json!("step 1"));
        assert_eq!(changes[1].value, json!("rolled back"));
    }

    #[test]
    fn a_text_that_doubles_again_and_again_ends_the_run() {
        let double = |with: &str| {
            let mut commands = vec!["text := 'some words'".to_owned()];
            commands.extend(std::iter::repeat_n(format!("text := {with}"), 60));
            commands.push("setProperty('status:text', 'done')".into());
            let action = RunCommandsAction {
                commands,
                on_failure: Some("setProperty('status:text', 'too large')".into()),
            };
            execute_run_commands(&action, &CommandContext::default())
        };
        for with in [
            "$var.text + $var.text",
            "concat($var.text, $var.text)",
            "replace($var.text, 'o', $var.text)",
            "join(split($var.text, ''), $var.text)",
            "[$var.text, $var.text]",
        ] {
            let changes = double(with);
            assert_eq!(changes.len(), 1, "{with}");
            assert_eq!(changes[0].value, json!("too large"), "{with}");
        }
        assert_eq!(double("$var.text")[0].value, json!("done"));
    }

    #[test]
    fn what_was_changed_before_a_failure_stays() {
        let action = RunCommandsAction {
            commands: vec![
                "setProperty('status:text', 'step 1')".into(),
                "throw('no')".into(),
                "setProperty('status:text', 'step 2')".into(),
            ],
            on_failure: None,
        };
        let changes = execute_run_commands(&action, &CommandContext::default());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].value, json!("step 1"));
    }

    #[test]
    fn rejects_disallowed_operators_and_deep_nesting() {
        let ctx = CommandContext::default();
        assert!(eval_expression("1 % 2", &ctx).is_err());
        assert!(eval_expression("!true", &ctx).is_err());
        assert!(eval_expression("x = 1", &ctx).is_err());
        let deep = std::iter::repeat_n("1", 80).collect::<Vec<_>>().join(" + ");
        assert!(eval_expression(&deep, &ctx).is_err());
    }
}

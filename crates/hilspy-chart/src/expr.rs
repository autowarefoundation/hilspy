//! The expressions and actions of a state chart, translated to C.
//!
//! The syntax is that of C and Rust expressions (`syn` parses it):
//! `SteeringCmd.Enable && speed < 5.0`, `after(0.5)`, `gear == "D"`; an
//! action is a list of statements, `speed = 0.0; count += 1;` and
//! `if cond { ... } else { ... }`. Only what is listed here is translated,
//! and every name is checked, so the C code holds nothing a chart wrote as is.

use syn::{BinOp, Expr, Lit, Member, Stmt, UnOp};

use crate::chart::{Causality, Item, Type};

/// What an expression evaluates to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ty {
    Bool,
    Int,
    Float,
    Enum(Vec<Item>),
    /// A string: the name of an item of the enumeration it meets.
    Text(String),
}

impl Ty {
    fn name(&self) -> &'static str {
        match self {
            Ty::Bool => "a boolean",
            Ty::Int => "an integer",
            Ty::Float => "a number",
            Ty::Enum(_) => "an enumeration",
            Ty::Text(_) => "a string",
        }
    }

    fn numeric(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }
}

/// A variable as expressions see it.
pub(crate) struct Variable {
    /// The C lvalue holding it.
    pub c: String,
    pub ty: Type,
    pub items: Vec<Item>,
    pub causality: Causality,
}

/// The names an expression may use.
pub(crate) trait Scope {
    fn variable(&self, name: &str) -> Option<Variable>;
    /// The C condition that the state is active.
    fn active(&self, state: &str) -> Option<String>;
    /// The C expression of the seconds since the state was entered; `None`
    /// where no state is meant.
    fn elapsed(&self) -> Option<String>;
    /// The C expression of the record ([`crate::chart::Checked::watched`])
    /// of a C condition, which every run of the chart takes.
    fn watch(&self, condition: String) -> String;
}

/// Inside `held()` and `rising()`: whichever state is active.
struct Anywhere<'a>(&'a dyn Scope);

impl Scope for Anywhere<'_> {
    fn variable(&self, name: &str) -> Option<Variable> {
        self.0.variable(name)
    }

    fn active(&self, state: &str) -> Option<String> {
        self.0.active(state)
    }

    fn elapsed(&self) -> Option<String> {
        None
    }

    fn watch(&self, condition: String) -> String {
        self.0.watch(condition)
    }
}

type Result<T> = std::result::Result<T, String>;
type Typed = (String, Ty);

/// A tolerance for durations, far below a step: ticks are multiples of a step
/// that need not be exact in binary.
const EARLY: &str = "1e-9";

/// Refuse what could exhaust the stack of the recursive parser.
fn bounded(source: &str) -> Result<()> {
    let mut depth = 0i32;
    let mut deepest = 0;
    for c in source.chars() {
        match c {
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth -= 1,
            _ => {}
        }
        deepest = deepest.max(depth);
    }
    if deepest > 32 || source.len() > 4000 {
        return Err("too long or too deeply nested; split it with local variables".into());
    }
    Ok(())
}

/// A guard: a boolean expression.
pub(crate) fn condition(source: &str, scope: &dyn Scope) -> Result<String> {
    bounded(source)?;
    let e: Expr = syn::parse_str(source).map_err(|e| syntax(source, &e))?;
    as_bool(expr(&e, scope)?)
}

/// Statements, as C statements.
pub(crate) fn action(source: &str, scope: &dyn Scope) -> Result<String> {
    use syn::parse::Parser;
    bounded(source)?;
    // The last statement needs no semicolon.
    let mut text = source.trim_end().to_owned();
    if !text.is_empty() && !text.ends_with([';', '}']) {
        text.push(';');
    }
    let stmts = syn::Block::parse_within
        .parse_str(&text)
        .map_err(|e| syntax(source, &e))?;
    statements(&stmts, scope)
}

fn syntax(source: &str, e: &syn::Error) -> String {
    let word = source
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find(|w| !w.is_empty() && !is_name(w) && w.starts_with(char::is_alphabetic));
    match word {
        Some(w) if !matches!(w, "if" | "else" | "true" | "false") => {
            format!("{w:?} is a reserved word")
        }
        _ => format!("syntax error: {e}"),
    }
}

/// Whether `s` can name a state or a part of a variable's name.
pub(crate) fn is_name(s: &str) -> bool {
    syn::parse_str::<syn::Ident>(s).is_ok_and(|i| i == s)
}

fn statements(stmts: &[Stmt], scope: &dyn Scope) -> Result<String> {
    let mut out = String::new();
    for s in stmts {
        match s {
            Stmt::Expr(e, _) => out.push_str(&statement(e, scope)?),
            _ => return Err("an action holds assignments and if statements only".into()),
        }
    }
    Ok(out)
}

fn statement(e: &Expr, scope: &dyn Scope) -> Result<String> {
    match e {
        Expr::Assign(a) => assign(&a.left, expr(&a.right, scope)?, scope),
        Expr::Binary(b) => {
            let op = match b.op {
                BinOp::AddAssign(_) => BinOp::Add(Default::default()),
                BinOp::SubAssign(_) => BinOp::Sub(Default::default()),
                BinOp::MulAssign(_) => BinOp::Mul(Default::default()),
                BinOp::DivAssign(_) => BinOp::Div(Default::default()),
                _ => return Err("an expression alone does nothing; assign it: x = ...".into()),
            };
            let value = binary(&op, expr(&b.left, scope)?, expr(&b.right, scope)?)?;
            assign(&b.left, value, scope)
        }
        Expr::If(i) => {
            let mut out = format!(
                "if ({}) {{ {} }}",
                as_bool(expr(&i.cond, scope)?)?,
                statements(&i.then_branch.stmts, scope)?
            );
            if let Some((_, e)) = &i.else_branch {
                out.push_str(&format!(" else {{ {} }}", statement(e, scope)?));
            }
            out.push(' ');
            Ok(out)
        }
        Expr::Block(b) => statements(&b.block.stmts, scope),
        _ => Err("an action holds assignments (x = ...) and if statements only".into()),
    }
}

fn assign(target: &Expr, value: Typed, scope: &dyn Scope) -> Result<String> {
    let name = variable_name(target).ok_or("only a variable can be assigned")?;
    let v = scope
        .variable(&name)
        .ok_or_else(|| format!("unknown variable {name}"))?;
    if !matches!(v.causality, Causality::Output | Causality::Local) {
        return Err(format!(
            "{name} is an {}: only outputs and locals can be assigned",
            match v.causality {
                Causality::Input => "input",
                _ => "unchangeable parameter",
            }
        ));
    }
    let (c, ty) = value;
    let c = match (&v.ty, ty) {
        (Type::Float64, Ty::Int | Ty::Float) => format!("(double)({c})"),
        (Type::Int32, Ty::Int) => format!("(int32_t)({c})"),
        (Type::Int32, Ty::Float) => {
            return Err(format!(
                "{name} is an integer; round the value with int(...)"
            ));
        }
        (Type::Boolean, Ty::Bool) => format!("({c})"),
        (Type::Enumeration, Ty::Enum(items)) if items == v.items => format!("({c})"),
        (Type::Enumeration, Ty::Text(t)) => item(&v.items, &t)?,
        (_, ty) => {
            return Err(format!("{name} cannot hold {}", ty.name()));
        }
    };
    Ok(format!("{} = {c}; ", v.c))
}

fn item(items: &[Item], name: &str) -> Result<String> {
    items
        .iter()
        .find(|i| i.name == name)
        .map(|i| format!("INT64_C({})", i.value))
        .ok_or_else(|| {
            let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
            format!("{name:?} is not one of {}", names.join(", "))
        })
}

/// `a` or `a.b.c`.
fn variable_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Path(p) if p.qself.is_none() => p.path.get_ident().map(ToString::to_string),
        Expr::Field(f) => match &f.member {
            Member::Named(m) => Some(format!("{}.{m}", variable_name(&f.base)?)),
            Member::Unnamed(_) => None,
        },
        Expr::Paren(p) => variable_name(&p.expr),
        _ => None,
    }
}

fn as_bool((c, ty): Typed) -> Result<String> {
    match ty {
        Ty::Bool => Ok(c),
        // A flag signal of a bus is 0 or 1.
        Ty::Int => Ok(format!("(({c}) != 0)")),
        ty => Err(format!("a condition is a boolean, not {}", ty.name())),
    }
}

fn expr(e: &Expr, scope: &dyn Scope) -> Result<Typed> {
    if let Some(name) = variable_name(e) {
        let v = scope
            .variable(&name)
            .ok_or_else(|| format!("unknown variable {name}"))?;
        return Ok(match v.ty {
            Type::Float64 => (v.c, Ty::Float),
            Type::Int32 => (format!("(int64_t){}", v.c), Ty::Int),
            Type::Boolean => (v.c, Ty::Bool),
            Type::Enumeration => (v.c, Ty::Enum(v.items)),
        });
    }
    match e {
        Expr::Paren(p) => expr(&p.expr, scope),
        Expr::Group(g) => expr(&g.expr, scope),
        Expr::Lit(l) => literal(&l.lit),
        Expr::Unary(u) => {
            let (c, ty) = expr(&u.expr, scope)?;
            match u.op {
                UnOp::Not(_) => Ok((format!("(!{})", as_bool((c, ty))?), Ty::Bool)),
                UnOp::Neg(_) if ty.numeric() => Ok((format!("(-({c}))"), ty)),
                _ => Err(format!("cannot negate {}", ty.name())),
            }
        }
        Expr::Binary(b) => binary(&b.op, expr(&b.left, scope)?, expr(&b.right, scope)?),
        Expr::Call(c) => {
            let name = variable_name(&c.func).ok_or("not a function name")?;
            call(&name, &c.args.iter().collect::<Vec<_>>(), scope)
        }
        Expr::If(i) => {
            let (Some(a), Some((_, b))) = (single(&i.then_branch), &i.else_branch) else {
                return Err("an if used as a value needs one value and an else".into());
            };
            let b = match &**b {
                Expr::Block(b) => single(&b.block).ok_or("else needs one value")?,
                other => other,
            };
            let cond = as_bool(expr(&i.cond, scope)?)?;
            let (a, b) = (expr(a, scope)?, expr(b, scope)?);
            let ty = match (&a.1, &b.1) {
                (x, y) if x == y && !matches!(x, Ty::Text(_)) => a.1.clone(),
                (x, y) if x.numeric() && y.numeric() => Ty::Float,
                (x, y) => {
                    return Err(format!("if gives {} or {}", x.name(), y.name()));
                }
            };
            Ok((format!("(({cond}) ? ({}) : ({}))", a.0, b.0), ty))
        }
        _ => Err("this kind of expression is not supported".into()),
    }
}

fn single(b: &syn::Block) -> Option<&Expr> {
    match b.stmts.as_slice() {
        [Stmt::Expr(e, None)] => Some(e),
        _ => None,
    }
}

fn literal(lit: &Lit) -> Result<Typed> {
    match lit {
        Lit::Bool(b) => Ok(((if b.value { "true" } else { "false" }).into(), Ty::Bool)),
        Lit::Int(i) if i.suffix().is_empty() => {
            let n: i64 = i.base10_parse().map_err(|e| e.to_string())?;
            Ok((format!("INT64_C({n})"), Ty::Int))
        }
        Lit::Float(f) if f.suffix().is_empty() => {
            let x: f64 = f.base10_parse().map_err(|e| e.to_string())?;
            if !x.is_finite() {
                return Err(format!("{f} is too large"));
            }
            Ok((format!("{x:?}"), Ty::Float))
        }
        Lit::Str(s) => Ok((String::new(), Ty::Text(s.value()))),
        _ => Err("this kind of literal is not supported".into()),
    }
}

fn binary(op: &BinOp, (a, ta): Typed, (b, tb): Typed) -> Result<Typed> {
    if let BinOp::And(_) | BinOp::Or(_) = op {
        let c = if matches!(op, BinOp::And(_)) {
            "&&"
        } else {
            "||"
        };
        let (a, b) = (as_bool((a, ta))?, as_bool((b, tb))?);
        return Ok((format!("({a} {c} {b})"), Ty::Bool));
    }
    if let BinOp::Eq(_) | BinOp::Ne(_) = op {
        let c = if matches!(op, BinOp::Eq(_)) {
            "=="
        } else {
            "!="
        };
        let (a, b) = match (&ta, &tb) {
            (Ty::Enum(items), Ty::Text(t)) => (a, item(items, t)?),
            (Ty::Text(t), Ty::Enum(items)) => (item(items, t)?, b),
            (x, y) if x.numeric() && y.numeric() => (a, b),
            (Ty::Bool, Ty::Bool | Ty::Int) | (Ty::Int, Ty::Bool) => (a, b),
            (Ty::Enum(x), Ty::Enum(y)) if x == y => (a, b),
            _ => return Err(format!("cannot compare {} with {}", ta.name(), tb.name())),
        };
        return Ok((format!("(({a}) {c} ({b}))"), Ty::Bool));
    }
    if !(ta.numeric() && tb.numeric()) {
        let ty = if ta.numeric() { tb } else { ta };
        return Err(format!("cannot calculate with {}", ty.name()));
    }
    let order = |c: &str| Ok((format!("(({a}) {c} ({b}))"), Ty::Bool));
    let ints = ta == Ty::Int && tb == Ty::Int;
    let ty = if ints { Ty::Int } else { Ty::Float };
    let arith = |c: &str| Ok((format!("(({a}) {c} ({b}))"), ty.clone()));
    match op {
        BinOp::Lt(_) => order("<"),
        BinOp::Le(_) => order("<="),
        BinOp::Gt(_) => order(">"),
        BinOp::Ge(_) => order(">="),
        BinOp::Add(_) => arith("+"),
        BinOp::Sub(_) => arith("-"),
        BinOp::Mul(_) => arith("*"),
        // Integer division by zero gives 0 instead of a crash.
        BinOp::Div(_) if ints => Ok((format!("h_div({a}, {b})"), ty)),
        BinOp::Div(_) => arith("/"),
        BinOp::Rem(_) if ints => Ok((format!("h_mod({a}, {b})"), ty)),
        BinOp::Rem(_) => Ok((format!("fmod({a}, {b})"), ty)),
        _ => Err("this operator is not supported".into()),
    }
}

fn call(name: &str, args: &[&Expr], scope: &dyn Scope) -> Result<Typed> {
    let count = |n: usize| {
        if args.len() == n {
            Ok(())
        } else {
            Err(format!(
                "{name}() takes {n} argument(s), not {}",
                args.len()
            ))
        }
    };
    if name == "active" {
        count(1)?;
        let state = variable_name(args[0]).ok_or("active() takes the name of a state")?;
        let c = scope
            .active(&state)
            .ok_or_else(|| format!("unknown state {state}"))?;
        return Ok((c, Ty::Bool));
    }
    let elapsed = || {
        scope.elapsed().ok_or_else(|| {
            format!("{name}() is about one state; held() and rising() watch in all of them")
        })
    };
    if name == "elapsed" {
        count(0)?;
        return Ok((elapsed()?, Ty::Float));
    }
    if name == "held" || name == "rising" {
        count(if name == "held" { 2 } else { 1 })?;
        let w = scope.watch(as_bool(expr(args[0], &Anywhere(scope))?)?);
        let c = match args.get(1) {
            None => format!("({w}.now && !{w}.before)"),
            Some(seconds) => match expr(seconds, scope)? {
                (s, ty) if ty.numeric() => {
                    format!("({w}.now && m->time - {w}.since >= ({s}) - {EARLY})")
                }
                (_, ty) => return Err(format!("held() takes seconds, not {}", ty.name())),
            },
        };
        return Ok((c, Ty::Bool));
    }
    if name == "time" {
        count(0)?;
        return Ok(("m->time".into(), Ty::Float));
    }
    let typed: Vec<Typed> = args.iter().map(|a| expr(a, scope)).collect::<Result<_>>()?;
    let number = |i: usize| match &typed[i].1 {
        t if t.numeric() => Ok(typed[i].0.as_str()),
        t => Err(format!("{name}() takes numbers, not {}", t.name())),
    };
    let all_int = typed.iter().all(|t| t.1 == Ty::Int);
    match name {
        "after" => {
            count(1)?;
            Ok((
                format!("({} >= ({}) - {EARLY})", elapsed()?, number(0)?),
                Ty::Bool,
            ))
        }
        "int" => {
            count(1)?;
            match &typed[0].1 {
                Ty::Bool | Ty::Int | Ty::Enum(_) => {
                    Ok((format!("(int64_t)({})", typed[0].0), Ty::Int))
                }
                _ => Ok((format!("h_int({})", number(0)?), Ty::Int)),
            }
        }
        "float" => {
            count(1)?;
            match &typed[0].1 {
                Ty::Bool => Ok((format!("(double)({})", typed[0].0), Ty::Float)),
                _ => Ok((format!("(double)({})", number(0)?), Ty::Float)),
            }
        }
        "min" | "max" => {
            count(2)?;
            let (a, b) = (number(0)?, number(1)?);
            if all_int {
                Ok((format!("h_{name}({a}, {b})"), Ty::Int))
            } else {
                Ok((format!("f{name}({a}, {b})"), Ty::Float))
            }
        }
        "clamp" => {
            count(3)?;
            let c = format!("fmin(fmax({}, {}), {})", number(0)?, number(1)?, number(2)?);
            if all_int {
                Ok((format!("h_int({c})"), Ty::Int))
            } else {
                Ok((c, Ty::Float))
            }
        }
        "abs" => {
            count(1)?;
            let a = number(0)?;
            if all_int {
                Ok((format!("h_abs({a})"), Ty::Int))
            } else {
                Ok((format!("fabs({a})"), Ty::Float))
            }
        }
        "sqrt" | "sin" | "cos" | "tan" | "atan" | "exp" | "log" | "floor" | "ceil" | "round" => {
            count(1)?;
            Ok((format!("{name}({})", number(0)?), Ty::Float))
        }
        "atan2" | "pow" => {
            count(2)?;
            Ok((format!("{name}({}, {})", number(0)?, number(1)?), Ty::Float))
        }
        _ => Err(format!("unknown function {name}()")),
    }
}

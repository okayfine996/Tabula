//! Local numeric expressions for sampled rows. Parsing uses the existing SQL
//! tokenizer, but no expression text is ever interpolated into a database query.
use anyhow::{Context, Result, bail, ensure};
use sqlparser::{
    ast::{
        BinaryOperator, Expr, Function, FunctionArg, FunctionArgExpr, FunctionArguments,
        UnaryOperator, Value,
    },
    dialect::GenericDialect,
    parser::Parser,
    tokenizer::{Token, Tokenizer, Whitespace},
};

use super::number;
use crate::{
    db::value::DbValue,
    i18n::{tf, tr},
};

const MAX_BYTES: usize = 512;
const MAX_DEPTH: usize = 16;

#[derive(Debug)]
enum Operation {
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Coalesce,
    NullIf,
    Round,
}

#[derive(Debug)]
enum Term {
    Column(usize),
    Number(f64),
    Negate(Box<Self>),
    Absolute(Box<Self>),
    Pair(Operation, Box<Self>, Box<Self>),
}

#[derive(Debug)]
pub(super) struct Formula(Term);

fn bound(v: f64) -> Result<f64> {
    ensure!(v.is_finite() && v.abs() <= 1e30, tr("计算值不能超过 10³⁰"));
    Ok(v)
}

impl Formula {
    pub(super) fn parse(text: &str, fields: &[String]) -> Result<Self> {
        ensure!(
            !text.trim().is_empty()
                && text.len() <= MAX_BYTES
                && !text.chars().any(char::is_control),
            tf!(
                "请输入 1 至 {MAX_BYTES} 字节的单行公式",
                "Enter a one-line formula of 1 to {MAX_BYTES} bytes"
            )
        );
        let dialect = GenericDialect {};
        let tokens = Tokenizer::new(&dialect, text)
            .tokenize()
            .context(tr("公式格式错误"))?;
        ensure!(
            tokens.len() <= 160
                && tokens.iter().all(|t| matches!(
                    t,
                    Token::Word(_)
                        | Token::Number(_, false)
                        | Token::Comma
                        | Token::Plus
                        | Token::Minus
                        | Token::Mul
                        | Token::Div
                        | Token::Mod
                        | Token::LParen
                        | Token::RParen
                        | Token::Whitespace(Whitespace::Space)
                )),
            tr("公式只接受列名、数字、括号和算术运算")
        );
        let mut parser = Parser::new(&dialect)
            .with_recursion_limit(32)
            .with_tokens(tokens);
        let expr = parser.parse_expr().context(tr("无法解析公式"))?;
        ensure!(
            parser.peek_token().token == Token::EOF,
            tr("公式末尾包含多余内容")
        );
        Ok(Self(Term::bind(&expr, fields, 0)?))
    }

    pub(super) fn evaluate(&self, row: &[DbValue]) -> Result<DbValue> {
        Ok(self.0.eval(row)?.map_or(DbValue::Null, DbValue::Float))
    }
}

impl Term {
    fn bind(expr: &Expr, fields: &[String], depth: usize) -> Result<Self> {
        ensure!(depth < MAX_DEPTH, tr("公式嵌套过深"));
        let child = |e: &Expr| Self::bind(e, fields, depth + 1).map(Box::new);
        Ok(match expr {
            Expr::Identifier(id) => {
                let mut candidates = fields.iter().enumerate().filter(|(_, name)| {
                    if id.quote_style.is_some() {
                        **name == id.value
                    } else {
                        name.eq_ignore_ascii_case(&id.value)
                    }
                });
                let (index, _) = candidates.next().with_context(|| {
                    tf!(
                        "公式找不到列 {}",
                        "The formula refers to unknown column {}",
                        id.value
                    )
                })?;
                ensure!(
                    candidates.next().is_none(),
                    tf!(
                        "列 {} 有多个匹配项，请使用别名",
                        "Column {} has several matches. Use aliases",
                        id.value
                    )
                );
                Self::Column(index)
            }
            Expr::Value(v) => {
                let Value::Number(n, false) = &v.value else {
                    bail!(tr("公式只接受数值常量"))
                };
                Self::Number(bound(n.parse().context(tr("无效数值"))?)?)
            }
            Expr::Nested(e)
            | Expr::UnaryOp {
                op: UnaryOperator::Plus,
                expr: e,
            } => Self::bind(e, fields, depth + 1)?,
            Expr::UnaryOp {
                op: UnaryOperator::Minus,
                expr: e,
            } => Self::Negate(child(e)?),
            Expr::BinaryOp { left, op, right } => {
                let operation = match op {
                    BinaryOperator::Plus => Operation::Add,
                    BinaryOperator::Minus => Operation::Subtract,
                    BinaryOperator::Multiply => Operation::Multiply,
                    BinaryOperator::Divide => Operation::Divide,
                    BinaryOperator::Modulo => Operation::Modulo,
                    _ => bail!(tr("只支持加减乘除和取余")),
                };
                Self::Pair(operation, child(left)?, child(right)?)
            }
            Expr::Function(f) => Self::function(f, fields, depth + 1)?,
            _ => bail!(tr("只支持数值计算，请检查列名和运算符")),
        })
    }

    fn function(f: &Function, fields: &[String], depth: usize) -> Result<Self> {
        ensure!(
            f.name.0.len() == 1
                && f.filter.is_none()
                && f.over.is_none()
                && f.null_treatment.is_none()
                && f.within_group.is_empty()
                && !f.uses_odbc_syntax
                && matches!(&f.parameters, FunctionArguments::None),
            tr("公式不支持窗口、聚合或筛选子句")
        );
        let name = f
            .name
            .0
            .first()
            .and_then(|n| n.as_ident())
            .context(tr("函数名称无效"))?;
        let FunctionArguments::List(args) = &f.args else {
            bail!(tr("函数参数无效"))
        };
        ensure!(
            args.clauses.is_empty() && args.duplicate_treatment.is_none(),
            tr("函数参数只接受数值表达式")
        );
        let bind = |arg: &FunctionArg| -> Result<Box<Self>> {
            let FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) = arg else {
                bail!(tr("函数参数应为表达式"))
            };
            Self::bind(expr, fields, depth).map(Box::new)
        };
        Ok(
            match (
                name.value.to_ascii_uppercase().as_str(),
                args.args.as_slice(),
            ) {
                ("ABS", [v]) => Self::Absolute(bind(v)?),
                ("COALESCE", [a, b]) => Self::Pair(Operation::Coalesce, bind(a)?, bind(b)?),
                ("NULLIF", [a, b]) => Self::Pair(Operation::NullIf, bind(a)?, bind(b)?),
                ("ROUND", [a]) => {
                    Self::Pair(Operation::Round, bind(a)?, Box::new(Self::Number(0.)))
                }
                ("ROUND", [a, b]) => Self::Pair(Operation::Round, bind(a)?, bind(b)?),
                _ => bail!(tr("支持 ABS(x)、ROUND(x, n)、COALESCE(x, y)、NULLIF(x, y)")),
            },
        )
    }

    fn eval(&self, row: &[DbValue]) -> Result<Option<f64>> {
        let result = match self {
            Self::Column(ix) => match row.get(*ix).context(tr("记录缺少计算列"))? {
                DbValue::Null => return Ok(None),
                v => number(v).context(tr("计算字段需要数值列"))?,
            },
            Self::Number(v) => *v,
            Self::Negate(a) => return Ok(a.eval(row)?.map(|x| -x)),
            Self::Absolute(a) => return Ok(a.eval(row)?.map(f64::abs)),
            Self::Pair(Operation::Coalesce, a, b) => {
                return match a.eval(row)? {
                    Some(v) => Ok(Some(v)),
                    None => b.eval(row),
                };
            }
            Self::Pair(op, a, b) => {
                let Some(x) = a.eval(row)? else {
                    return Ok(None);
                };
                let rhs = b.eval(row)?;
                if matches!(op, Operation::NullIf) {
                    return Ok((rhs != Some(x)).then_some(x));
                }
                let Some(y) = rhs else { return Ok(None) };
                match op {
                    Operation::Add => x + y,
                    Operation::Subtract => x - y,
                    Operation::Multiply => x * y,
                    Operation::Divide | Operation::Modulo if y == 0. => return Ok(None),
                    Operation::Divide => x / y,
                    Operation::Modulo => x % y,
                    Operation::Round => {
                        ensure!(
                            y.fract() == 0. && (-12.0..=12.0).contains(&y),
                            tr("ROUND 精度需为 -12 至 12 的整数")
                        );
                        let scale = 10_f64.powi(y as i32);
                        (x * scale).round() / scale
                    }
                    Operation::Coalesce | Operation::NullIf => bail!(tr("无效的函数参数")),
                }
            }
        };
        bound(result).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_evaluate_bounded_local_formulas_and_preserve_nulls() -> Result<()> {
        let fields = ["amount", "cost", "net qty"].map(str::to_owned);
        let row = [DbValue::Int(25), DbValue::Float(9.5), DbValue::Null];
        let eval = |s: &str| Formula::parse(s, &fields)?.evaluate(&row);
        assert_eq!(
            eval("ROUND(100 * (Amount - cost) / amount, 2)")?,
            DbValue::Float(62.)
        );
        assert_eq!(
            eval("ABS(-1 + COALESCE(\"net qty\",3))")?,
            DbValue::Float(2.)
        );
        assert_eq!(eval("NULLIF(amount,25)")?, DbValue::Null);
        assert_eq!(eval("amount / 0")?, DbValue::Null);
        assert_eq!(eval("100 % 11")?, DbValue::Float(1.));
        for s in [
            "",
            "amount;",
            "amount -- x",
            "SELECT 1",
            "amount alias",
            "(SELECT 1)",
            "amount > cost",
            "SUM(amount)",
            "ABS(1,2)",
            "cost+bad",
            "ROUND(1,50)",
            "1e50",
            "NULL",
        ] {
            assert!(eval(s).is_err(), "{s}");
        }
        assert!(eval(&"1+".repeat(300)).is_err());
        assert!(eval(&format!("{}1{}", "(".repeat(28), ")".repeat(28))).is_err());
        Ok(())
    }
}
